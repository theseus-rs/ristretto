//! Class hierarchy resolution for inherited method/field lookup and override detection.

use crate::catalog::DeprecatedCatalog;
use crate::error::Result;
use crate::hierarchy_data::BUILTIN_HIERARCHY_DATA;
use crate::model::DeprecatedEntry;
use ristretto_classfile::{ClassAccessFlags, ClassFile};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

/// Lightweight class hierarchy summary extracted from a `.class` file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClassSummary {
    /// JVM internal class name (e.g., `com/example/SubClass`).
    pub internal_name: String,
    /// Direct superclass internal name (`None` for `java/lang/Object`).
    pub super_class: Option<String>,
    /// Directly implemented/extended interface internal names.
    pub interfaces: Vec<String>,
    /// Declared `(name, descriptor)` method signatures.
    pub methods: HashSet<(String, String)>,
    /// Declared field names.
    pub fields: HashSet<String>,
}

impl ClassSummary {
    /// Extract a [`ClassSummary`] from a parsed [`ClassFile`].
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `this_class` cannot be resolved.
    pub fn from_class_file(class_file: &ClassFile<'_>) -> Result<Self> {
        let cp = &class_file.constant_pool;
        let internal_name = class_file.class_name()?.to_str_lossy().into_owned();
        let super_class = if class_file.super_class != 0 {
            cp.try_get_class(class_file.super_class)
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
        } else {
            None
        };
        let mut interfaces = Vec::with_capacity(class_file.interfaces.len());
        for &iface_idx in &class_file.interfaces {
            if let Ok(iface) = cp.try_get_class(iface_idx) {
                interfaces.push(iface.to_str_lossy().into_owned());
            }
        }
        let mut methods = HashSet::with_capacity(class_file.methods.len());
        for method in &class_file.methods {
            if let Ok(name) = cp.try_get_utf8(method.name_index)
                && let Ok(desc) = cp.try_get_utf8(method.descriptor_index)
            {
                methods.insert((
                    name.to_str_lossy().into_owned(),
                    desc.to_str_lossy().into_owned(),
                ));
            }
        }
        let mut fields = HashSet::with_capacity(class_file.fields.len());
        for field in &class_file.fields {
            if let Ok(name) = cp.try_get_utf8(field.name_index) {
                fields.insert(name.to_str_lossy().into_owned());
            }
        }
        Ok(Self {
            internal_name,
            super_class,
            interfaces,
            methods,
            fields,
        })
    }

    /// Parse raw `.class` bytes into a [`ClassSummary`].
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `bytes` is not a valid class file.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let class_file = ClassFile::from_slice(bytes)?;
        if class_file.access_flags.contains(ClassAccessFlags::MODULE) {
            return Ok(Self {
                internal_name: "module-info".to_string(),
                ..Self::default()
            });
        }
        Self::from_class_file(&class_file)
    }
}

/// External class lookup backend used by [`HierarchyResolver`] (for example, classpath JARs,
/// directories, and a host JDK `lib/modules` `JImage`).
pub trait ClassProvider {
    /// Load hierarchy metadata for `internal_name` (e.g., `java/util/Date`), or return `None` if
    /// the class cannot be located.
    fn load_class(&mut self, internal_name: &str) -> Option<ClassSummary>;

    /// Return `true` if this provider can resolve arbitrary system JDK classes (such as a mounted
    /// `lib/modules` `JImage`).
    fn has_system_jdk(&self) -> bool {
        false
    }
}

/// Resolves superclasses, superinterfaces, inherited methods, and inherited fields during
/// deprecation scanning.
pub struct HierarchyResolver {
    cache: HashMap<String, Option<ClassSummary>>,
    builtin: HashMap<String, ClassSummary>,
    provider: Option<Box<dyn ClassProvider>>,
    missing: Vec<String>,
    reported_missing: HashSet<String>,
}

impl fmt::Debug for HierarchyResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HierarchyResolver")
            .field("cached_classes", &self.cache.len())
            .field("builtin_classes", &self.builtin.len())
            .field("has_provider", &self.provider.is_some())
            .field("missing", &self.missing)
            .finish_non_exhaustive()
    }
}

impl Default for HierarchyResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl HierarchyResolver {
    /// Create a resolver backed by the built-in offline JDK hierarchy table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cache: HashMap::new(),
            builtin: parse_builtin_hierarchy(),
            provider: None,
            missing: Vec::new(),
            reported_missing: HashSet::new(),
        }
    }

    /// Create a resolver backed by an external [`ClassProvider`] (e.g., classpath + `JImage`) in
    /// addition to the built-in offline JDK fallback table.
    #[must_use]
    pub fn with_provider(provider: Box<dyn ClassProvider>) -> Self {
        Self {
            cache: HashMap::new(),
            builtin: parse_builtin_hierarchy(),
            provider: Some(provider),
            missing: Vec::new(),
            reported_missing: HashSet::new(),
        }
    }

    /// Register a parsed [`ClassFile`] directly into the resolver cache so subclasses and callers
    /// can resolve against it without filesystem lookups.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `this_class` cannot be resolved.
    pub fn register_class_file(&mut self, class_file: &ClassFile<'_>) -> Result<()> {
        if class_file.access_flags.contains(ClassAccessFlags::MODULE) {
            return Ok(());
        }
        let summary = ClassSummary::from_class_file(class_file)?;
        self.cache
            .insert(summary.internal_name.clone(), Some(summary));
        Ok(())
    }

    /// Parse raw `.class` bytes and register their hierarchy metadata.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `bytes` cannot be parsed.
    pub fn register_class_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let class_file = ClassFile::from_slice(bytes)?;
        self.register_class_file(&class_file)
    }

    /// Register a pre-built [`ClassSummary`].
    pub fn register_summary(&mut self, summary: ClassSummary) {
        self.cache
            .insert(summary.internal_name.clone(), Some(summary));
    }

    /// Return all unresolved class internal names encountered so far, in discovery order (each
    /// reported at most once).
    #[must_use]
    pub fn missing_classes(&self) -> &[String] {
        &self.missing
    }

    /// Drain and return any newly encountered unresolved class names since the last call.
    pub fn take_new_missing(&mut self, start_idx: usize) -> Vec<String> {
        self.missing.get(start_idx..).unwrap_or(&[]).to_vec()
    }

    /// Look up hierarchy metadata for `internal_name`, recording it as missing if it cannot be
    /// resolved anywhere.
    pub fn get_summary(&mut self, internal_name: &str) -> Option<ClassSummary> {
        if let Some(cached) = self.cache.get(internal_name) {
            return cached.clone();
        }

        let loaded = self
            .provider
            .as_mut()
            .and_then(|p| p.load_class(internal_name))
            .or_else(|| self.builtin.get(internal_name).cloned());

        if let Some(summary) = loaded {
            self.cache
                .insert(internal_name.to_string(), Some(summary.clone()));
            return Some(summary);
        }

        let has_jdk = self
            .provider
            .as_deref()
            .is_some_and(ClassProvider::has_system_jdk);

        // In offline/WASM mode without a mounted JDK JImage, standard JDK classes outside the
        // deprecated ancestor closure cannot declare or inherit any deprecated API except
        // `java/lang/Object::finalize()`, so synthesize an `Object`-extending stub instead of
        // reporting false missing-class errors for `java/lang/String`, etc.
        if !has_jdk && is_standard_jdk_internal(internal_name) {
            let stub = ClassSummary {
                internal_name: internal_name.to_string(),
                super_class: (internal_name != "java/lang/Object")
                    .then(|| "java/lang/Object".to_string()),
                interfaces: Vec::new(),
                methods: HashSet::new(),
                fields: HashSet::new(),
            };
            self.cache
                .insert(internal_name.to_string(), Some(stub.clone()));
            return Some(stub);
        }

        self.cache.insert(internal_name.to_string(), None);
        self.record_missing(internal_name);
        None
    }

    /// Resolve whether a `Methodref` or `InterfaceMethodref` targeting `(receiver, name,
    /// descriptor)` invokes a deprecated method (either directly on `receiver` or inherited from a
    /// superclass or superinterface).
    pub fn resolve_method_call(
        &mut self,
        receiver: &str,
        name: &str,
        descriptor: &str,
        catalog: &DeprecatedCatalog,
        for_removal: bool,
    ) -> Option<DeprecatedEntry> {
        // Fast path: direct hit in the deprecated catalog (handles constructors and direct calls
        // without even needing to load the class file).
        if let Some(entry) = catalog.find_method(receiver, name, descriptor, false) {
            return (!for_removal || entry.for_removal).then(|| entry.clone());
        }

        // Constructors are never inherited across superclasses.
        if name == "<init>" {
            return None;
        }

        // Array receiver types (e.g., `[Ljava/lang/Object;.clone()`) resolve on `java/lang/Object`.
        let start = if receiver.starts_with('[') {
            "java/lang/Object"
        } else {
            receiver
        };

        let key = (name.to_string(), descriptor.to_string());
        let mut visited_classes = HashSet::new();
        let mut iface_queue = VecDeque::new();
        let mut cur = Some(start.to_string());

        // 1. Walk receiver and superclass chain (JVMS §5.4.3.3).
        while let Some(cls) = cur {
            if !visited_classes.insert(cls.clone()) {
                break;
            }
            if let Some(entry) = catalog.find_method(&cls, name, descriptor, false) {
                return (!for_removal || entry.for_removal).then(|| entry.clone());
            }
            let summary = self.get_summary(&cls)?;
            if summary.methods.contains(&key) {
                return None;
            }
            for iface in summary.interfaces {
                iface_queue.push_back(iface);
            }
            cur = summary.super_class;
        }

        // 2. Search superinterfaces (JVMS §5.4.3.3 / §5.4.3.4).
        self.search_interfaces_for_method(iface_queue, name, descriptor, catalog, for_removal)
    }

    /// Resolve whether a method `(name, descriptor)` declared on a class with direct superclass
    /// `super_class` and direct interfaces `interfaces` overrides a deprecated method.
    pub fn resolve_method_override(
        &mut self,
        super_class: Option<&str>,
        interfaces: &[String],
        name: &str,
        descriptor: &str,
        catalog: &DeprecatedCatalog,
        for_removal: bool,
    ) -> Option<DeprecatedEntry> {
        let key = (name.to_string(), descriptor.to_string());
        let mut visited_classes = HashSet::new();
        let mut iface_queue = VecDeque::new();
        for iface in interfaces {
            iface_queue.push_back(iface.clone());
        }

        // 1. Walk superclass chain, stopping at the first superclass that declares `(name, desc)`.
        let mut cur = super_class.map(str::to_string);
        while let Some(cls) = cur {
            if !visited_classes.insert(cls.clone()) {
                break;
            }
            if let Some(entry) = catalog.find_method(&cls, name, descriptor, false) {
                return (!for_removal || entry.for_removal).then(|| entry.clone());
            }
            let Some(summary) = self.get_summary(&cls) else {
                break;
            };
            if summary.methods.contains(&key) {
                // An intermediate superclass overrides/redeclares the method without deprecation.
                return None;
            }
            for iface in summary.interfaces {
                iface_queue.push_back(iface);
            }
            cur = summary.super_class;
        }

        // 2. Walk superinterfaces (BFS).
        self.search_interfaces_for_method(iface_queue, name, descriptor, catalog, for_removal)
    }

    /// Resolve whether a `Fieldref` targeting `(receiver, field_name)` accesses a deprecated field
    /// (directly on `receiver` or inherited from a superinterface or superclass, per JVMS §5.4.3.2).
    pub fn resolve_field_access(
        &mut self,
        receiver: &str,
        field_name: &str,
        catalog: &DeprecatedCatalog,
        for_removal: bool,
    ) -> Option<DeprecatedEntry> {
        if let Some(entry) = catalog.find_field(receiver, field_name, false) {
            return (!for_removal || entry.for_removal).then(|| entry.clone());
        }

        let mut visited = HashSet::new();
        let mut stack = vec![receiver.to_string()];
        while let Some(cls) = stack.pop() {
            if !visited.insert(cls.clone()) {
                continue;
            }
            if let Some(entry) = catalog.find_field(&cls, field_name, false) {
                return (!for_removal || entry.for_removal).then(|| entry.clone());
            }
            let Some(summary) = self.get_summary(&cls) else {
                continue;
            };
            if summary.fields.contains(field_name) {
                return None;
            }
            // Push superclass first so superinterfaces are popped/searched before superclass
            // (JVMS §5.4.3.2).
            if let Some(sup) = summary.super_class {
                stack.push(sup);
            }
            for iface in summary.interfaces.into_iter().rev() {
                stack.push(iface);
            }
        }
        None
    }

    fn search_interfaces_for_method(
        &mut self,
        mut queue: VecDeque<String>,
        name: &str,
        descriptor: &str,
        catalog: &DeprecatedCatalog,
        for_removal: bool,
    ) -> Option<DeprecatedEntry> {
        let key = (name.to_string(), descriptor.to_string());
        let mut visited = HashSet::new();
        while let Some(iface) = queue.pop_front() {
            if !visited.insert(iface.clone()) {
                continue;
            }
            if let Some(entry) = catalog.find_method(&iface, name, descriptor, false) {
                return (!for_removal || entry.for_removal).then(|| entry.clone());
            }
            let Some(summary) = self.get_summary(&iface) else {
                continue;
            };
            if summary.methods.contains(&key) {
                continue;
            }
            for parent in summary.interfaces {
                queue.push_back(parent);
            }
        }
        None
    }

    fn record_missing(&mut self, internal_name: &str) {
        if self.reported_missing.insert(internal_name.to_string()) {
            self.missing.push(internal_name.to_string());
        }
    }
}

fn is_standard_jdk_internal(internal_name: &str) -> bool {
    internal_name.starts_with("java/")
        || internal_name.starts_with("javax/")
        || internal_name.starts_with("jdk/")
        || internal_name.starts_with("sun/")
        || internal_name.starts_with("com/sun/")
        || internal_name.starts_with("org/w3c/")
        || internal_name.starts_with("org/xml/")
        || internal_name.starts_with("org/ietf/")
}

fn parse_builtin_hierarchy() -> HashMap<String, ClassSummary> {
    let mut map = HashMap::new();
    for line in BUILTIN_HIERARCHY_DATA.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('|');
        let Some(owner) = parts.next() else {
            continue;
        };
        let super_str = parts.next().unwrap_or("");
        let ifaces_str = parts.next().unwrap_or("");
        let methods_str = parts.next().unwrap_or("");
        let fields_str = parts.next().unwrap_or("");

        let super_class = (!super_str.is_empty()).then(|| super_str.to_string());
        let interfaces = if ifaces_str.is_empty() {
            Vec::new()
        } else {
            ifaces_str.split(',').map(str::to_string).collect()
        };
        let mut methods = HashSet::new();
        if !methods_str.is_empty() {
            for item in methods_str.split(',') {
                if let Some(paren) = item.find('(')
                    && let (Some(name), Some(desc)) = (item.get(..paren), item.get(paren..))
                {
                    methods.insert((name.to_string(), desc.to_string()));
                }
            }
        }
        let fields: HashSet<String> = if fields_str.is_empty() {
            HashSet::new()
        } else {
            fields_str.split(',').map(str::to_string).collect()
        };

        map.insert(
            owner.to_string(),
            ClassSummary {
                internal_name: owner.to_string(),
                super_class,
                interfaces,
                methods,
                fields,
            },
        );
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builtin_hierarchy_resolves_overrides_and_inherited_members() {
        let catalog = DeprecatedCatalog::for_release(25).unwrap();
        let mut resolver = HierarchyResolver::new();

        // Subclass of java/util/Date overriding getYear()I
        let entry = resolver
            .resolve_method_override(
                Some("java/util/Date"),
                &[],
                "getYear",
                "()I",
                &catalog,
                false,
            )
            .unwrap();
        assert_eq!(entry.owner, "java/util/Date");
        assert_eq!(entry.name, "getYear");

        // Subclass of java/util/Date overriding finalize()V (inherited from java/lang/Object)
        let fin = resolver
            .resolve_method_override(
                Some("java/util/Date"),
                &[],
                "finalize",
                "()V",
                &catalog,
                true,
            )
            .unwrap();
        assert_eq!(fin.owner, "java/lang/Object");
        assert!(fin.for_removal);

        // Intermediate class redeclaring getYear()I stops override propagation
        resolver.register_summary(ClassSummary {
            internal_name: "p/MidDate".to_string(),
            super_class: Some("java/util/Date".to_string()),
            interfaces: Vec::new(),
            methods: HashSet::from([("getYear".to_string(), "()I".to_string())]),
            fields: HashSet::new(),
        });
        assert!(
            resolver
                .resolve_method_override(Some("p/MidDate"), &[], "getYear", "()I", &catalog, false)
                .is_none()
        );
        // But getMonth()I is NOT declared on MidDate, so it propagates to java/util/Date
        let month = resolver
            .resolve_method_override(Some("p/MidDate"), &[], "getMonth", "()I", &catalog, false)
            .unwrap();
        assert_eq!(month.owner, "java/util/Date");
        assert_eq!(month.name, "getMonth");

        // Inherited deprecated field on subclass of TableColumn
        resolver.register_summary(ClassSummary {
            internal_name: "p/SubCol".to_string(),
            super_class: Some("javax/swing/table/TableColumn".to_string()),
            interfaces: Vec::new(),
            methods: HashSet::new(),
            fields: HashSet::new(),
        });
        let field = resolver
            .resolve_field_access("p/SubCol", "resizedPostingDisableCount", &catalog, false)
            .unwrap();
        assert_eq!(field.owner, "javax/swing/table/TableColumn");
        assert_eq!(field.name, "resizedPostingDisableCount");
    }

    #[test]
    fn test_missing_class_recorded_once() {
        let catalog = DeprecatedCatalog::for_release(25).unwrap();
        let mut resolver = HierarchyResolver::new();

        assert!(
            resolver
                .resolve_method_call("p/Unknown", "foo", "()V", &catalog, false)
                .is_none()
        );
        assert!(
            resolver
                .resolve_method_call("p/Unknown", "bar", "()V", &catalog, false)
                .is_none()
        );
        assert_eq!(resolver.missing_classes(), &["p/Unknown".to_string()]);
    }

    struct MapProvider {
        classes: HashMap<String, ClassSummary>,
    }

    impl ClassProvider for MapProvider {
        fn load_class(&mut self, internal_name: &str) -> Option<ClassSummary> {
            self.classes.get(internal_name).cloned()
        }
    }

    #[test]
    fn test_class_summary_and_resolver_lifecycle() {
        use ristretto_classfile::{
            BaseType, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_21, Method,
            MethodAccessFlags,
        };

        // Module-info ClassSummary via from_bytes
        let mut module_pool = ConstantPool::default();
        let mod_cls = module_pool.add_class("module-info").unwrap();
        let module_file = ClassFile {
            version: JAVA_21,
            constant_pool: module_pool,
            access_flags: ClassAccessFlags::MODULE,
            this_class: mod_cls,
            super_class: 0,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut mod_bytes = Vec::new();
        module_file.to_bytes(&mut mod_bytes).unwrap();
        let mod_summary = ClassSummary::from_bytes(&mod_bytes).unwrap();
        assert_eq!(mod_summary.internal_name, "module-info");

        // In-memory ClassFile with super_class=0 and invalid interface/method/field CP indexes
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("p/BadRefs").unwrap();
        let bad_cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: 0,
            interfaces: vec![999],
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: 999,
                descriptor_index: 999,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            }],
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: 999,
                descriptor_index: 999,
                attributes: Vec::new(),
            }],
            attributes: Vec::new(),
            code_source_url: None,
        };
        let bad_summary = ClassSummary::from_class_file(&bad_cf).unwrap();
        assert_eq!(bad_summary.internal_name, "p/BadRefs");
        assert!(bad_summary.super_class.is_none());
        assert_eq!(bad_summary.interfaces, Vec::<String>::new());
        assert!(bad_summary.methods.is_empty());
        assert!(bad_summary.fields.is_empty());

        // Default, Debug, register_class_bytes, default has_system_jdk, offline JDK stubs
        let mut default_resolver = HierarchyResolver::default();
        assert_ne!(format!("{default_resolver:?}"), "");
        assert!(default_resolver.register_class_bytes(&mod_bytes).is_ok());
        assert!(default_resolver.register_class_bytes(b"corrupt").is_err());

        // Provider using default has_system_jdk() -> false
        let provider = MapProvider {
            classes: HashMap::new(),
        };
        let mut resolver = HierarchyResolver::with_provider(Box::new(provider));
        assert_ne!(format!("{resolver:?}"), "");
        for jdk_cls in [
            "java/lang/String",
            "javax/sql/DataSource",
            "jdk/internal/Dummy",
            "sun/misc/Dummy",
            "com/sun/net/Dummy",
            "org/w3c/dom/Node",
            "org/xml/sax/Attributes",
            "org/ietf/jgss/Oid",
        ] {
            let stub = resolver.get_summary(jdk_cls).unwrap();
            assert_eq!(stub.internal_name, jdk_cls);
            assert_eq!(stub.super_class.as_deref(), Some("java/lang/Object"));
        }

        // Duplicate record_missing is idempotent
        resolver.record_missing("p/DupMiss");
        resolver.record_missing("p/DupMiss");
        assert_eq!(resolver.missing_classes(), &["p/DupMiss".to_string()]);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "tests superclass/interface cycles, inherited calls, diamond interfaces, and field lookup"
    )]
    fn test_cycles_inherited_calls_interfaces_and_field_resolution() {
        let catalog = DeprecatedCatalog::for_release(25).unwrap();
        let mut resolver = HierarchyResolver::new();

        // Superclass cycle: p/CycA -> p/CycB -> p/CycA
        resolver.register_summary(ClassSummary {
            internal_name: "p/CycA".to_string(),
            super_class: Some("p/CycB".to_string()),
            interfaces: Vec::new(),
            methods: HashSet::new(),
            fields: HashSet::new(),
        });
        resolver.register_summary(ClassSummary {
            internal_name: "p/CycB".to_string(),
            super_class: Some("p/CycA".to_string()),
            interfaces: Vec::new(),
            methods: HashSet::new(),
            fields: HashSet::new(),
        });
        assert!(
            resolver
                .resolve_method_call("p/CycA", "nope", "()V", &catalog, false)
                .is_none()
        );
        assert!(
            resolver
                .resolve_method_override(Some("p/CycA"), &[], "nope", "()V", &catalog, false)
                .is_none()
        );
        assert!(
            resolver
                .resolve_field_access("p/CycA", "NOPE", &catalog, false)
                .is_none()
        );

        // Inherited method call on superclass (for_removal=false & true) + constructor + array receiver
        resolver.register_summary(ClassSummary {
            internal_name: "p/SubDate".to_string(),
            super_class: Some("java/util/Date".to_string()),
            interfaces: Vec::new(),
            methods: HashSet::new(),
            fields: HashSet::new(),
        });
        let inherited = resolver
            .resolve_method_call("p/SubDate", "getYear", "()I", &catalog, false)
            .unwrap();
        assert_eq!(inherited.owner, "java/util/Date");
        assert!(
            resolver
                .resolve_method_call("p/SubDate", "getYear", "()I", &catalog, true)
                .is_none()
        );
        assert!(
            resolver
                .resolve_method_call("p/SubDate", "<init>", "()V", &catalog, false)
                .is_none()
        );
        let arr_fin = resolver
            .resolve_method_call("[Ljava/lang/String;", "finalize", "()V", &catalog, true)
            .unwrap();
        assert_eq!(arr_fin.owner, "java/lang/Object");

        // Multi-level & diamond interface lookup + missing interface + redeclaring interface
        resolver.register_summary(ClassSummary {
            internal_name: "p/SubSsl".to_string(),
            super_class: Some("java/lang/Object".to_string()),
            interfaces: vec!["p/MidSsl1".to_string(), "p/MidSsl2".to_string()],
            methods: HashSet::new(),
            fields: HashSet::new(),
        });
        resolver.register_summary(ClassSummary {
            internal_name: "p/MidSsl1".to_string(),
            super_class: None,
            interfaces: vec![
                "p/MissingIface".to_string(),
                "javax/net/ssl/SSLSession".to_string(),
            ],
            methods: HashSet::new(),
            fields: HashSet::new(),
        });
        resolver.register_summary(ClassSummary {
            internal_name: "p/MidSsl2".to_string(),
            super_class: None,
            interfaces: vec!["p/MidSsl1".to_string()],
            methods: HashSet::from([("other".to_string(), "()V".to_string())]),
            fields: HashSet::new(),
        });
        let via_iface = resolver
            .resolve_method_call(
                "p/SubSsl",
                "getPeerCertificateChain",
                "()[Ljavax/security/cert/X509Certificate;",
                &catalog,
                true,
            )
            .unwrap();
        assert_eq!(via_iface.owner, "javax/net/ssl/SSLSession");

        // Diamond miss traverses visited set, redeclared method in interface, and missing interface
        assert!(
            resolver
                .resolve_method_call("p/SubSsl", "other", "()V", &catalog, false)
                .is_none()
        );

        // Field resolution with unknown class, super_class=None, and interfaces
        assert!(
            resolver
                .resolve_field_access("p/UnknownOwner", "FIELD", &catalog, false)
                .is_none()
        );
        let mut custom = DeprecatedCatalog::empty();
        custom.add_entry(DeprecatedEntry::new_field(
            "p/ConstIface",
            "OLD",
            "I",
            "1.0",
            false,
        ));
        resolver.register_summary(ClassSummary {
            internal_name: "p/RootIface".to_string(),
            super_class: None,
            interfaces: vec!["p/ConstIface".to_string()],
            methods: HashSet::new(),
            fields: HashSet::new(),
        });
        resolver.register_summary(ClassSummary {
            internal_name: "p/ConstIface".to_string(),
            super_class: None,
            interfaces: Vec::new(),
            methods: HashSet::new(),
            fields: HashSet::from(["OLD".to_string()]),
        });
        let iface_field = resolver
            .resolve_field_access("p/RootIface", "OLD", &custom, false)
            .unwrap();
        assert_eq!(iface_field.owner, "p/ConstIface");
        assert!(
            resolver
                .resolve_field_access("p/RootIface", "MISSING", &custom, false)
                .is_none()
        );
    }
}
