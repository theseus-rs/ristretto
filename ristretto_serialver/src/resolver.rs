//! Pure-Rust, WebAssembly-compatible class hierarchy resolver for `serialVersionUID`.

use crate::error::{Error, Result};
use crate::suid::{
    compute_array_serial_version_uid, compute_default_serial_version_uid,
    effective_class_modifiers, explicit_serial_version_uid, format_declaration, format_output,
    is_record_class,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, JavaStr};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};

const MAX_ARRAY_DIMENSIONS: usize = 255;

/// Source of raw JVM `.class` file bytes for hierarchy resolution.
pub trait ClassProvider {
    /// Look up raw `.class` bytes by JVM internal name (for example, `"java/lang/String"` or
    /// `"com/example/Outer$Inner"`).
    ///
    /// Returns `Ok(Some(bytes))` if the class exists, `Ok(None)` if not found, or an error if the
    /// underlying storage cannot be read.
    ///
    /// # Errors
    ///
    /// Returns an error if reading from the backing store fails.
    fn load_class_bytes(&self, internal_name: &str) -> Result<Option<Vec<u8>>>;
}

impl<P: ClassProvider + ?Sized> ClassProvider for &P {
    fn load_class_bytes(&self, internal_name: &str) -> Result<Option<Vec<u8>>> {
        (**self).load_class_bytes(internal_name)
    }
}

impl<P: ClassProvider + ?Sized> ClassProvider for Box<P> {
    fn load_class_bytes(&self, internal_name: &str) -> Result<Option<Vec<u8>>> {
        (**self).load_class_bytes(internal_name)
    }
}

/// Pure-Rust, zero-filesystem [`ClassProvider`] backed by an in-memory map of class bytes.
#[derive(Clone, Debug, Default)]
pub struct InMemoryClassProvider {
    classes: HashMap<String, Vec<u8>>,
}

impl InMemoryClassProvider {
    /// Creates an empty in-memory class provider.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts raw `.class` bytes under a binary (`com.example.Foo`) or internal
    /// (`com/example/Foo`) class name.
    pub fn insert(&mut self, class_name: &str, bytes: Vec<u8>) {
        let internal = if class_name.contains('/') {
            class_name.to_string()
        } else {
            class_name.replace('.', "/")
        };
        self.classes.insert(internal, bytes);
    }

    /// Parses raw `.class` bytes to determine its internal class name and inserts it into the
    /// provider, returning the binary class name (using `.` separators).
    ///
    /// # Errors
    ///
    /// Returns [`Error::ClassFile`] if `bytes` is not a valid class file.
    pub fn insert_class_bytes(&mut self, bytes: Vec<u8>) -> Result<String> {
        let class_file = ClassFile::from_slice(&bytes)?;
        let internal = class_file.class_name()?.to_str_lossy().into_owned();
        let binary = internal.replace('/', ".");
        self.classes.insert(internal, bytes);
        Ok(binary)
    }

    /// Builds an [`InMemoryClassProvider`] from `(class_name, class_bytes)` pairs.
    #[must_use]
    pub fn from_class_bytes(classes: &[(&str, &[u8])]) -> Self {
        let mut provider = Self::new();
        for &(name, bytes) in classes {
            provider.insert(name, bytes.to_vec());
        }
        provider
    }

    /// Builds an [`InMemoryClassProvider`] by parsing the class name from each `.class` byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ClassFile`] if any byte slice fails to parse.
    pub fn from_raw_classes(classes: &[&[u8]]) -> Result<Self> {
        let mut provider = Self::new();
        for &bytes in classes {
            let _ = provider.insert_class_bytes(bytes.to_vec())?;
        }
        Ok(provider)
    }

    /// Returns the number of classes stored in this provider.
    #[must_use]
    pub fn len(&self) -> usize {
        self.classes.len()
    }

    /// Returns `true` if no classes are stored in this provider.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }
}

impl ClassProvider for InMemoryClassProvider {
    fn load_class_bytes(&self, internal_name: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.classes.get(internal_name).cloned())
    }
}

/// How a class's `serialVersionUID` was determined.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SerialVersionSource {
    /// Explicitly declared via a `static final` `serialVersionUID` field.
    Explicit,
    /// `java.lang.Enum` or an enum subclass (`0L` per Java Object Serialization Spec).
    Enum,
    /// Serializable Java `record` class without an explicit `serialVersionUID` (`0L`).
    Record,
    /// Computed using the §4.6 SHA-1 default `serialVersionUID` algorithm.
    Computed,
    /// Computed for a JVM array type (for example, `[I` or `[Ljava.lang.String;`).
    Array,
}

/// Resolved `serialVersionUID` result for a requested class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SerialVersionInfo {
    /// The class name as originally requested by the caller.
    pub requested_name: String,
    /// The resolved JVM binary class name (using `.` package separators and `$` for nested types).
    pub class_name: String,
    /// The resolved `serialVersionUID`.
    pub serial_version_uid: i64,
    /// How `serial_version_uid` was determined.
    pub source: SerialVersionSource,
}

impl SerialVersionInfo {
    /// Formats the Java field declaration for this result.
    #[must_use]
    pub fn format_declaration(&self) -> String {
        format_declaration(self.serial_version_uid)
    }

    /// Formats the complete `OpenJDK` 25 `serialver` output line using `requested_name`.
    #[must_use]
    pub fn format_output(&self) -> String {
        format_output(&self.requested_name, self.serial_version_uid)
    }
}

/// Hierarchy-aware `serialVersionUID` resolver.
///
/// Resolves classes via a [`ClassProvider`], verifies `java.io.Serializable` conformance across
/// superclasses and superinterfaces, handles `enum` and `record` rules, array types, and `OpenJDK`
/// nested-class `.` to `$` lookup fallback, and caches parsed [`ClassFile`] instances across
/// lookups.
#[derive(Debug)]
pub struct SerialVerResolver<P> {
    provider: P,
    cache: RefCell<HashMap<String, Option<ClassFile<'static>>>>,
}

impl<P: ClassProvider> SerialVerResolver<P> {
    /// Creates a new resolver backed by `provider`.
    #[must_use]
    pub fn new(provider: P) -> Self {
        Self {
            provider,
            cache: RefCell::new(HashMap::new()),
        }
    }

    /// Returns a reference to the underlying [`ClassProvider`].
    #[must_use]
    pub fn provider(&self) -> &P {
        &self.provider
    }

    /// Resolves `class_name` and returns its [`SerialVersionInfo`].
    ///
    /// Matches `OpenJDK` `sun.tools.serialver.SerialVer.serialSyntax`:
    /// - If `class_name` contains `$`, it is resolved directly without `.` to `$` substitution.
    /// - Otherwise, if direct resolution fails with [`Error::ClassNotFound`], the rightmost `.`
    ///   is iteratively replaced with `$` until a matching nested class is found or no `.`
    ///   remains.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ClassNotFound`] if the class cannot be found, [`Error::NotSerializable`]
    /// if the class does not implement `java.io.Serializable`, [`Error::MissingSupertype`] if a
    /// required superclass or superinterface is missing, or [`Error::ClassFile`] / [`Error::Io`] /
    /// [`Error::Archive`] on loading failures.
    pub fn resolve(&self, class_name: &str) -> Result<SerialVersionInfo> {
        if class_name.contains('$') {
            return self.resolve_exact(class_name, class_name);
        }

        match self.resolve_exact(class_name, class_name) {
            Err(Error::ClassNotFound(_)) => {}
            other => return other,
        }

        let mut candidate = class_name.to_string();
        while let Some(dot_pos) = candidate.rfind('.') {
            candidate.replace_range(dot_pos..=dot_pos, "$");
            match self.resolve_exact(class_name, &candidate) {
                Err(Error::ClassNotFound(_)) => {}
                other => return other,
            }
        }

        Err(Error::ClassNotFound(class_name.to_string()))
    }

    fn resolve_exact(&self, requested_name: &str, binary_name: &str) -> Result<SerialVersionInfo> {
        if binary_name.starts_with('[') {
            return self.resolve_array(requested_name, binary_name);
        }

        if !is_valid_binary_class_name(binary_name) {
            return Err(Error::ClassNotFound(requested_name.to_string()));
        }

        let internal_name = binary_name.replace('.', "/");
        let Some(class_file) = self.load_class(&internal_name)? else {
            return Err(Error::ClassNotFound(requested_name.to_string()));
        };

        let hierarchy = self.inspect_hierarchy(&internal_name, &class_file)?;
        if !hierarchy.is_serializable {
            if let Some(missing) = hierarchy.first_missing {
                return Err(Error::MissingSupertype {
                    class_name: requested_name.to_string(),
                    missing: missing.replace('/', "."),
                });
            }
            return Err(Error::NotSerializable(requested_name.to_string()));
        }

        if hierarchy.is_enum {
            return Ok(SerialVersionInfo {
                requested_name: requested_name.to_string(),
                class_name: binary_name.to_string(),
                serial_version_uid: 0,
                source: SerialVersionSource::Enum,
            });
        }

        if let Some(uid) = explicit_serial_version_uid(&class_file)? {
            return Ok(SerialVersionInfo {
                requested_name: requested_name.to_string(),
                class_name: binary_name.to_string(),
                serial_version_uid: uid,
                source: SerialVersionSource::Explicit,
            });
        }

        if is_record_class(&class_file) {
            return Ok(SerialVersionInfo {
                requested_name: requested_name.to_string(),
                class_name: binary_name.to_string(),
                serial_version_uid: 0,
                source: SerialVersionSource::Record,
            });
        }

        let uid = compute_default_serial_version_uid(&class_file)?;
        Ok(SerialVersionInfo {
            requested_name: requested_name.to_string(),
            class_name: binary_name.to_string(),
            serial_version_uid: uid,
            source: SerialVersionSource::Computed,
        })
    }

    fn resolve_array(&self, requested_name: &str, binary_name: &str) -> Result<SerialVersionInfo> {
        let dims = binary_name.bytes().take_while(|&b| b == b'[').count();
        if dims == 0 || dims > MAX_ARRAY_DIMENSIONS {
            return Err(Error::ClassNotFound(requested_name.to_string()));
        }

        let Some(element) = binary_name.get(dims..) else {
            return Err(Error::ClassNotFound(requested_name.to_string()));
        };

        let element_modifiers = match element {
            "B" | "C" | "D" | "F" | "I" | "J" | "S" | "Z" => ClassAccessFlags::PUBLIC.bits(),
            _ => {
                let Some(elem_binary) = element.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
                else {
                    return Err(Error::ClassNotFound(requested_name.to_string()));
                };
                if !is_valid_binary_class_name(elem_binary) {
                    return Err(Error::ClassNotFound(requested_name.to_string()));
                }
                let elem_internal = elem_binary.replace('.', "/");
                let Some(elem_cf) = self.load_class(&elem_internal)? else {
                    return Err(Error::ClassNotFound(requested_name.to_string()));
                };
                effective_class_modifiers(&elem_cf)
            }
        };

        let uid = compute_array_serial_version_uid(binary_name, element_modifiers)?;
        Ok(SerialVersionInfo {
            requested_name: requested_name.to_string(),
            class_name: binary_name.to_string(),
            serial_version_uid: uid,
            source: SerialVersionSource::Array,
        })
    }

    fn inspect_hierarchy(
        &self,
        internal_name: &str,
        class_file: &ClassFile<'_>,
    ) -> Result<HierarchySummary> {
        let mut is_serializable = matches!(
            internal_name,
            "java/io/Serializable" | "java/io/Externalizable" | "java/lang/Enum"
        );
        let mut is_enum = internal_name == "java/lang/Enum"
            || class_file.access_flags.contains(ClassAccessFlags::ENUM);
        let mut first_missing: Option<String> = None;

        // First walk the superclass chain so we detect `Enum.class.isAssignableFrom(cl)` even for
        // anonymous enum-constant subclasses (`MyEnum$1 extends MyEnum extends java.lang.Enum`).
        let mut super_visited = HashSet::new();
        super_visited.insert(internal_name.to_string());
        let mut next_super = super_class_name(class_file)?;
        while let Some(super_name) = next_super {
            if !super_visited.insert(super_name.clone()) {
                break;
            }
            if super_name == "java/lang/Enum" {
                is_enum = true;
                is_serializable = true;
                break;
            }
            if super_name == "java/lang/Object" || super_name == "java/lang/Record" {
                break;
            }
            if let Some(super_cf) = self.load_class(&super_name)? {
                if super_cf.access_flags.contains(ClassAccessFlags::ENUM) {
                    is_enum = true;
                    is_serializable = true;
                }
                next_super = super_class_name(&super_cf)?;
            } else {
                if first_missing.is_none() {
                    first_missing = Some(super_name);
                }
                break;
            }
        }

        if is_serializable {
            return Ok(HierarchySummary {
                is_serializable: true,
                is_enum,
                first_missing: None,
            });
        }

        // BFS over superclasses and superinterfaces to check `Serializable.class.isAssignableFrom`.
        let mut visited = HashSet::new();
        visited.insert(internal_name.to_string());
        let mut queue = VecDeque::new();
        enqueue_direct_supertypes(class_file, &mut visited, &mut queue)?;

        while let Some(ancestor) = queue.pop_front() {
            if matches!(
                ancestor.as_str(),
                "java/io/Serializable" | "java/io/Externalizable" | "java/lang/Enum"
            ) {
                return Ok(HierarchySummary {
                    is_serializable: true,
                    is_enum,
                    first_missing: None,
                });
            }
            if matches!(ancestor.as_str(), "java/lang/Object" | "java/lang/Record") {
                continue;
            }
            if let Some(anc_cf) = self.load_class(&ancestor)? {
                enqueue_direct_supertypes(&anc_cf, &mut visited, &mut queue)?;
            } else if first_missing.is_none() {
                first_missing = Some(ancestor);
            }
        }

        Ok(HierarchySummary {
            is_serializable: false,
            is_enum,
            first_missing,
        })
    }

    fn load_class(&self, internal_name: &str) -> Result<Option<ClassFile<'static>>> {
        if let Some(cached) = self.cache.borrow().get(internal_name) {
            return Ok(cached.clone());
        }

        let Some(bytes) = self.provider.load_class_bytes(internal_name)? else {
            self.cache
                .borrow_mut()
                .insert(internal_name.to_string(), None);
            return Ok(None);
        };

        let class_file = ClassFile::from_bytes(&bytes)?;
        let expected_mutf8 = JavaStr::cow_from_str(internal_name);
        if class_file.class_name()?.as_bytes() != expected_mutf8.as_bytes() {
            // Guards against wrong-case matches on case-insensitive filesystems (macOS/Windows).
            self.cache
                .borrow_mut()
                .insert(internal_name.to_string(), None);
            return Ok(None);
        }

        self.cache
            .borrow_mut()
            .insert(internal_name.to_string(), Some(class_file.clone()));
        Ok(Some(class_file))
    }
}

struct HierarchySummary {
    is_serializable: bool,
    is_enum: bool,
    first_missing: Option<String>,
}

fn super_class_name(class_file: &ClassFile<'_>) -> Result<Option<String>> {
    if class_file.super_class == 0 {
        return Ok(None);
    }
    let name = class_file
        .constant_pool
        .try_get_class(class_file.super_class)?;
    Ok(Some(name.to_str_lossy().into_owned()))
}

fn enqueue_direct_supertypes(
    class_file: &ClassFile<'_>,
    visited: &mut HashSet<String>,
    queue: &mut VecDeque<String>,
) -> Result<()> {
    if let Some(super_name) = super_class_name(class_file)?
        && visited.insert(super_name.clone())
    {
        queue.push_back(super_name);
    }
    for &iface_idx in &class_file.interfaces {
        let iface = class_file
            .constant_pool
            .try_get_class(iface_idx)?
            .to_str_lossy()
            .into_owned();
        if visited.insert(iface.clone()) {
            queue.push_back(iface);
        }
    }
    Ok(())
}

fn is_valid_binary_class_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('[')
        && !name.contains(';')
}
