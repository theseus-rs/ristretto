//! Registry of `@jdk.internal.javac.Restricted` JDK methods per Java release.
//!
//! Matches `OpenJDK` 25's `ct.sym` / `lib/modules` restricted API tables:
//! - Releases `8..=21`: no restricted methods (only `native` method declarations are flagged).
//! - Releases `22..=23`: the 10 finalized Foreign Function & Memory (JEP 454) and
//!   `ModuleLayer.Controller` restricted methods.
//! - Releases `24..=25`: all 14 restricted methods, adding JNI library loading (`System.load`,
//!   `System.loadLibrary`, `Runtime.load`, `Runtime.loadLibrary` from JEP 472).

use crate::error::Result;
use crate::model::MethodRef;
use crate::release::{DEFAULT_RELEASE, validate_release_number};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::Attribute;
use std::collections::BTreeSet;

/// Annotation descriptor emitted on `@Restricted` methods in `lib/modules` class files.
pub const RESTRICTED_ANNOTATION_DESCRIPTOR: &str = "Ljdk/internal/javac/Restricted;";

/// Synthetic annotation descriptor emitted on `@Restricted` methods in `OpenJDK` `ct.sym` `.sig`
/// files (checked by `com.sun.tools.jnativescan.NativeMethodFinder`).
pub const CT_SYM_RESTRICTED_ANNOTATION_DESCRIPTOR: &str =
    "Ljdk/internal/javac/Restricted+Annotation;";

/// Static entry describing one built-in restricted JDK method and the release in which it became
/// restricted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BuiltinRestrictedMethod {
    since_release: u16,
    owner_internal: &'static str,
    name: &'static str,
    descriptor: &'static str,
}

/// Complete, verified list of `@jdk.internal.javac.Restricted` methods in `OpenJDK` 8–25.
const BUILTIN_RESTRICTED_METHODS: &[BuiltinRestrictedMethod] = &[
    // Restricted since Java 22 (JEP 454: Foreign Function & Memory API)
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/ModuleLayer$Controller",
        name: "enableNativeAccess",
        descriptor: "(Ljava/lang/Module;)Ljava/lang/ModuleLayer$Controller;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/AddressLayout",
        name: "withTargetLayout",
        descriptor: "(Ljava/lang/foreign/MemoryLayout;)Ljava/lang/foreign/AddressLayout;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/Linker",
        name: "downcallHandle",
        descriptor: "(Ljava/lang/foreign/FunctionDescriptor;[Ljava/lang/foreign/Linker$Option;)Ljava/lang/invoke/MethodHandle;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/Linker",
        name: "downcallHandle",
        descriptor: "(Ljava/lang/foreign/MemorySegment;Ljava/lang/foreign/FunctionDescriptor;[Ljava/lang/foreign/Linker$Option;)Ljava/lang/invoke/MethodHandle;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/Linker",
        name: "upcallStub",
        descriptor: "(Ljava/lang/invoke/MethodHandle;Ljava/lang/foreign/FunctionDescriptor;Ljava/lang/foreign/Arena;[Ljava/lang/foreign/Linker$Option;)Ljava/lang/foreign/MemorySegment;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/MemorySegment",
        name: "reinterpret",
        descriptor: "(J)Ljava/lang/foreign/MemorySegment;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/MemorySegment",
        name: "reinterpret",
        descriptor: "(Ljava/lang/foreign/Arena;Ljava/util/function/Consumer;)Ljava/lang/foreign/MemorySegment;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/MemorySegment",
        name: "reinterpret",
        descriptor: "(JLjava/lang/foreign/Arena;Ljava/util/function/Consumer;)Ljava/lang/foreign/MemorySegment;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/SymbolLookup",
        name: "libraryLookup",
        descriptor: "(Ljava/lang/String;Ljava/lang/foreign/Arena;)Ljava/lang/foreign/SymbolLookup;",
    },
    BuiltinRestrictedMethod {
        since_release: 22,
        owner_internal: "java/lang/foreign/SymbolLookup",
        name: "libraryLookup",
        descriptor: "(Ljava/nio/file/Path;Ljava/lang/foreign/Arena;)Ljava/lang/foreign/SymbolLookup;",
    },
    // Restricted since Java 24 (JEP 472: Prepare to Restrict the Use of JNI)
    BuiltinRestrictedMethod {
        since_release: 24,
        owner_internal: "java/lang/Runtime",
        name: "load",
        descriptor: "(Ljava/lang/String;)V",
    },
    BuiltinRestrictedMethod {
        since_release: 24,
        owner_internal: "java/lang/Runtime",
        name: "loadLibrary",
        descriptor: "(Ljava/lang/String;)V",
    },
    BuiltinRestrictedMethod {
        since_release: 24,
        owner_internal: "java/lang/System",
        name: "load",
        descriptor: "(Ljava/lang/String;)V",
    },
    BuiltinRestrictedMethod {
        since_release: 24,
        owner_internal: "java/lang/System",
        name: "loadLibrary",
        descriptor: "(Ljava/lang/String;)V",
    },
];

/// Set of restricted JDK methods checked when scanning bytecode invocations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestrictedMethods {
    methods: BTreeSet<MethodRef>,
}

impl Default for RestrictedMethods {
    fn default() -> Self {
        Self::jdk25()
    }
}

impl RestrictedMethods {
    /// Create an empty restricted-method registry.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            methods: BTreeSet::new(),
        }
    }

    /// Return the built-in restricted method set for `OpenJDK` 25 (all 14 restricted methods).
    #[must_use]
    pub fn jdk25() -> Self {
        Self::from_release_unchecked(DEFAULT_RELEASE)
    }

    /// Return the built-in restricted method set for a specific Java feature release (`8..=25`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::UnsupportedRelease`] if `release` is outside `8..=25`.
    pub fn for_release(release: u16) -> Result<Self> {
        let validated = validate_release_number(u32::from(release))?;
        Ok(Self::from_release_unchecked(validated))
    }

    fn from_release_unchecked(release: u16) -> Self {
        let mut methods = BTreeSet::new();
        for entry in BUILTIN_RESTRICTED_METHODS {
            if release >= entry.since_release {
                methods.insert(MethodRef::from_internal(
                    entry.owner_internal,
                    entry.name,
                    entry.descriptor,
                ));
            }
        }
        Self { methods }
    }

    /// Insert a restricted method into this registry. Returns `true` if newly inserted.
    pub fn insert(&mut self, method: MethodRef) -> bool {
        self.methods.insert(method)
    }

    /// Builder-style helper that inserts `method` and returns `self`.
    #[must_use]
    pub fn with_method(mut self, method: MethodRef) -> Self {
        self.methods.insert(method);
        self
    }

    /// Scan a parsed [`ClassFile`] for methods annotated with `@jdk.internal.javac.Restricted`
    /// (matching both runtime `.class` and `ct.sym` `.sig` annotation descriptors) and add them
    /// to this registry.
    ///
    /// Returns the number of newly inserted restricted methods.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if required constant-pool entries cannot be resolved.
    pub fn add_from_class_file(&mut self, class_file: &ClassFile<'_>) -> Result<usize> {
        let cp = &class_file.constant_pool;
        let owner_internal = class_file.class_name()?.to_str_lossy();
        let mut added = 0;

        for method in &class_file.methods {
            let mut is_restricted = false;
            for attr in &method.attributes {
                let (Attribute::RuntimeVisibleAnnotations { annotations, .. }
                | Attribute::RuntimeInvisibleAnnotations { annotations, .. }) = attr
                else {
                    continue;
                };
                for annotation in annotations {
                    let desc = cp.try_get_utf8(annotation.type_index)?.to_str_lossy();
                    if desc.as_ref() == RESTRICTED_ANNOTATION_DESCRIPTOR
                        || desc.as_ref() == CT_SYM_RESTRICTED_ANNOTATION_DESCRIPTOR
                    {
                        is_restricted = true;
                        break;
                    }
                }
                if is_restricted {
                    break;
                }
            }

            if is_restricted {
                let name = cp.try_get_utf8(method.name_index)?.to_str_lossy();
                let descriptor = cp.try_get_utf8(method.descriptor_index)?.to_str_lossy();
                if self.insert(MethodRef::from_internal(
                    owner_internal.as_ref(),
                    name.as_ref(),
                    descriptor.as_ref(),
                )) {
                    added += 1;
                }
            }
        }

        Ok(added)
    }

    /// Return `true` if `method` is in this restricted-method registry.
    #[must_use]
    pub fn is_restricted(&self, method: &MethodRef) -> bool {
        self.methods.contains(method)
    }

    /// Return `true` if `(owner, name, descriptor)` matches a restricted method.
    ///
    /// `owner` may be either internal slash-separated (`java/lang/System`) or binary dot-separated
    /// (`java.lang.System`).
    #[must_use]
    pub fn contains(&self, owner: &str, name: &str, descriptor: &str) -> bool {
        self.methods
            .contains(&MethodRef::new(owner, name, descriptor))
    }

    /// Iterate over all restricted methods in deterministic sorted order.
    pub fn iter(&self) -> impl Iterator<Item = &MethodRef> {
        self.methods.iter()
    }

    /// Return the number of restricted methods in this registry.
    #[must_use]
    pub fn len(&self) -> usize {
        self.methods.len()
    }

    /// Return `true` if this registry contains no restricted methods.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.methods.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_release_tables_counts_and_contents() {
        for rel in [8, 9, 11, 17, 21] {
            let table = RestrictedMethods::for_release(rel).unwrap();
            assert!(
                table.is_empty(),
                "release {rel} should have no restricted methods"
            );
        }

        for rel in [22, 23] {
            let table = RestrictedMethods::for_release(rel).unwrap();
            assert_eq!(
                table.len(),
                10,
                "release {rel} should have 10 restricted methods"
            );
            assert!(table.contains(
                "java/lang/foreign/Linker",
                "downcallHandle",
                "(Ljava/lang/foreign/FunctionDescriptor;[Ljava/lang/foreign/Linker$Option;)Ljava/lang/invoke/MethodHandle;",
            ));
            assert!(!table.contains("java/lang/System", "loadLibrary", "(Ljava/lang/String;)V"));
            assert!(!table.contains("java/lang/Runtime", "load", "(Ljava/lang/String;)V"));
        }

        for rel in [24, 25] {
            let table = RestrictedMethods::for_release(rel).unwrap();
            assert_eq!(
                table.len(),
                14,
                "release {rel} should have 14 restricted methods"
            );
            assert!(table.contains("java/lang/System", "load", "(Ljava/lang/String;)V"));
            assert!(table.contains("java/lang/System", "loadLibrary", "(Ljava/lang/String;)V"));
            assert!(table.contains("java/lang/Runtime", "load", "(Ljava/lang/String;)V"));
            assert!(table.contains("java/lang/Runtime", "loadLibrary", "(Ljava/lang/String;)V"));
            assert!(table.contains(
                "java.lang.ModuleLayer$Controller",
                "enableNativeAccess",
                "(Ljava/lang/Module;)Ljava/lang/ModuleLayer$Controller;",
            ));
        }

        assert!(RestrictedMethods::for_release(7).is_err());
        assert!(RestrictedMethods::for_release(26).is_err());
    }

    #[test]
    fn test_custom_registry_and_annotation_extraction() {
        use ristretto_classfile::attributes::Annotation;
        use ristretto_classfile::{
            ClassAccessFlags, ConstantPool, JAVA_25, Method, MethodAccessFlags,
        };

        let default_reg = RestrictedMethods::default();
        assert_eq!(default_reg, RestrictedMethods::jdk25());
        assert_eq!(default_reg.iter().count(), 14);

        let custom = RestrictedMethods::empty().with_method(MethodRef::new(
            "com.example.Native",
            "unsafeCall",
            "()V",
        ));
        assert_eq!(custom.len(), 1);
        assert!(custom.contains("com/example/Native", "unsafeCall", "()V"));
        assert!(!custom.contains("java/lang/System", "loadLibrary", "(Ljava/lang/String;)V"));

        // Exercise RuntimeInvisibleAnnotations, non-restricted annotation, and duplicate insert
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("com/example/Gate").unwrap();
        let super_cls = cp.add_class("java/lang/Object").unwrap();
        let ria_name = cp.add_utf8("RuntimeInvisibleAnnotations").unwrap();
        let dep_desc = cp.add_utf8("Ljava/lang/Deprecated;").unwrap();
        let res_desc = cp.add_utf8(RESTRICTED_ANNOTATION_DESCRIPTOR).unwrap();
        let m_name = cp.add_utf8("call").unwrap();
        let m_desc = cp.add_utf8("()V").unwrap();
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: vec![Attribute::RuntimeInvisibleAnnotations {
                    name_index: ria_name,
                    annotations: vec![
                        Annotation {
                            type_index: dep_desc,
                            elements: Vec::new(),
                        },
                        Annotation {
                            type_index: res_desc,
                            elements: Vec::new(),
                        },
                    ],
                }],
            }],
            ..ClassFile::default()
        };
        let mut reg = RestrictedMethods::empty();
        assert_eq!(reg.add_from_class_file(&cf).unwrap(), 1);
        assert_eq!(reg.add_from_class_file(&cf).unwrap(), 0);
    }
}
