//! JPMS module descriptor representation, package-to-module index, export/internal API
//! classification, and transitive reads reduction (`--list-reduced-deps` / `--print-module-deps`).

use crate::descriptor::internal_to_binary;
use crate::error::Result;
use crate::jdk::{BUILTIN_JDK25_MODULES, is_unsupported_jdk_module};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::{Attribute, ModuleAccessFlags, RequiresFlags};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// A single `requires` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "represents the four JVMS RequiresFlags bits directly"
)]
pub struct ModuleRequires {
    /// Required module name.
    pub module: String,
    /// Whether `requires transitive` is set.
    pub is_transitive: bool,
    /// Whether `requires static` is set.
    pub is_static: bool,
    /// Whether `ACC_MANDATED` is set (e.g., `java.base`).
    pub is_mandated: bool,
    /// Whether `ACC_SYNTHETIC` is set.
    pub is_synthetic: bool,
    /// Optional recorded compile-time version string.
    pub version: Option<String>,
}

/// An `exports` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleExport {
    /// Exported package name (dot-separated).
    pub package: String,
    /// Target module names for qualified exports; empty for unqualified exports.
    pub targets: Vec<String>,
}

/// An `opens` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleOpens {
    /// Opened package name (dot-separated).
    pub package: String,
    /// Target module names for qualified opens; empty for unqualified opens.
    pub targets: Vec<String>,
}

/// A `provides ... with ...` service directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleProvides {
    /// Binary name of the service interface/class.
    pub service: String,
    /// Binary names of the provider implementation classes.
    pub implementations: Vec<String>,
}

/// Parsed JPMS module descriptor (`module-info.class`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModuleDescriptor {
    /// Module name (e.g., `java.sql`).
    pub name: String,
    /// Whether the module is declared `open`.
    pub is_open: bool,
    /// Optional module version.
    pub version: Option<String>,
    /// Declared `requires` directives.
    pub requires: Vec<ModuleRequires>,
    /// Declared `exports` directives.
    pub exports: Vec<ModuleExport>,
    /// Declared `opens` directives.
    pub opens: Vec<ModuleOpens>,
    /// Service interfaces declared via `uses`.
    pub uses: Vec<String>,
    /// Service implementations declared via `provides`.
    pub provides: Vec<ModuleProvides>,
    /// Complete set of packages contained in this module (from `ModulePackages`, exports, opens).
    pub packages: BTreeSet<String>,
    /// Optional main class from `ModuleMainClass`.
    pub main_class: Option<String>,
    /// Whether this module belongs to the JDK system image.
    pub is_system: bool,
    /// Optional location URI or filesystem path (e.g., `jrt:/java.sql`).
    pub location: Option<String>,
}

impl ModuleDescriptor {
    /// Parse a [`ModuleDescriptor`] from a `module-info.class` [`ClassFile`].
    ///
    /// Returns `Ok(None)` if the class file does not contain a `Module` attribute.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if constant pool entries referenced by the module
    /// attributes are invalid.
    #[expect(
        clippy::too_many_lines,
        reason = "parses all five JVMS Module attribute tables plus ModulePackages and ModuleMainClass"
    )]
    pub fn from_class_file(class_file: &ClassFile<'_>) -> Result<Option<Self>> {
        let cp = &class_file.constant_pool;
        let mut descriptor: Option<Self> = None;
        let mut packages = BTreeSet::new();
        let mut main_class = None;

        for attr in &class_file.attributes {
            match attr {
                Attribute::Module { module, .. } => {
                    let name = cp
                        .try_get_module(module.module_name_index)?
                        .to_str_lossy()
                        .into_owned();
                    let version = if module.version_index != 0 {
                        Some(
                            cp.try_get_utf8(module.version_index)?
                                .to_str_lossy()
                                .into_owned(),
                        )
                    } else {
                        None
                    };
                    let mut requires = Vec::with_capacity(module.requires.len());
                    for req in &module.requires {
                        let req_name = cp.try_get_module(req.index)?.to_str_lossy().into_owned();
                        let req_version = if req.version_index != 0 {
                            Some(
                                cp.try_get_utf8(req.version_index)?
                                    .to_str_lossy()
                                    .into_owned(),
                            )
                        } else {
                            None
                        };
                        requires.push(ModuleRequires {
                            module: req_name,
                            is_transitive: req.flags.contains(RequiresFlags::TRANSITIVE),
                            is_static: req.flags.contains(RequiresFlags::STATIC_PHASE),
                            is_mandated: req.flags.contains(RequiresFlags::MANDATED),
                            is_synthetic: req.flags.contains(RequiresFlags::SYNTHETIC),
                            version: req_version,
                        });
                    }
                    let mut exports = Vec::with_capacity(module.exports.len());
                    for exp in &module.exports {
                        let pkg =
                            internal_to_binary(&cp.try_get_package(exp.index)?.to_str_lossy());
                        packages.insert(pkg.clone());
                        let mut targets = Vec::with_capacity(exp.to_index.len());
                        for &target_idx in &exp.to_index {
                            targets
                                .push(cp.try_get_module(target_idx)?.to_str_lossy().into_owned());
                        }
                        exports.push(ModuleExport {
                            package: pkg,
                            targets,
                        });
                    }
                    let mut opens = Vec::with_capacity(module.opens.len());
                    for open in &module.opens {
                        let pkg =
                            internal_to_binary(&cp.try_get_package(open.index)?.to_str_lossy());
                        packages.insert(pkg.clone());
                        let mut targets = Vec::with_capacity(open.to_index.len());
                        for &target_idx in &open.to_index {
                            targets
                                .push(cp.try_get_module(target_idx)?.to_str_lossy().into_owned());
                        }
                        opens.push(ModuleOpens {
                            package: pkg,
                            targets,
                        });
                    }
                    let mut uses = Vec::with_capacity(module.uses.len());
                    for &use_idx in &module.uses {
                        uses.push(internal_to_binary(
                            &cp.try_get_class(use_idx)?.to_str_lossy(),
                        ));
                    }
                    let mut provides = Vec::with_capacity(module.provides.len());
                    for prov in &module.provides {
                        let service =
                            internal_to_binary(&cp.try_get_class(prov.index)?.to_str_lossy());
                        let mut implementations = Vec::with_capacity(prov.with_index.len());
                        for &impl_idx in &prov.with_index {
                            implementations.push(internal_to_binary(
                                &cp.try_get_class(impl_idx)?.to_str_lossy(),
                            ));
                        }
                        provides.push(ModuleProvides {
                            service,
                            implementations,
                        });
                    }
                    descriptor = Some(Self {
                        name,
                        is_open: module.flags.contains(ModuleAccessFlags::OPEN),
                        version,
                        requires,
                        exports,
                        opens,
                        uses,
                        provides,
                        packages: BTreeSet::new(),
                        main_class: None,
                        is_system: false,
                        location: None,
                    });
                }
                Attribute::ModulePackages {
                    package_indexes, ..
                } => {
                    for &pkg_idx in package_indexes {
                        if let Ok(pkg) = cp.try_get_package(pkg_idx) {
                            packages.insert(internal_to_binary(&pkg.to_str_lossy()));
                        }
                    }
                }
                Attribute::ModuleMainClass {
                    main_class_index, ..
                } => {
                    if let Ok(cls) = cp.try_get_class(*main_class_index) {
                        main_class = Some(internal_to_binary(&cls.to_str_lossy()));
                    }
                }
                _ => {}
            }
        }

        if let Some(mut desc) = descriptor {
            desc.packages = packages;
            desc.main_class = main_class;
            Ok(Some(desc))
        } else {
            Ok(None)
        }
    }

    /// Return whether `package` is unconditionally exported by this module.
    #[must_use]
    pub fn is_unconditionally_exported(&self, package: &str) -> bool {
        self.exports
            .iter()
            .any(|exp| exp.package == package && exp.targets.is_empty())
    }

    /// Return whether `package` is exported to `caller_module` (either unconditionally or
    /// qualified to `caller_module`).
    #[must_use]
    pub fn is_exported_to(&self, package: &str, caller_module: Option<&str>) -> bool {
        self.exports.iter().any(|exp| {
            exp.package == package
                && (exp.targets.is_empty()
                    || caller_module.is_some_and(|caller| exp.targets.iter().any(|t| t == caller)))
        })
    }
}

/// Index of known JPMS modules, package ownership, export visibility, and transitive requires.
///
/// Can be constructed purely in-memory via [`ModuleIndex::builtin_jdk`] (for WebAssembly and
/// standalone callers) or populated dynamically from a real JDK `lib/modules` `JImage` and
/// `--module-path` / `--upgrade-module-path`.
#[derive(Clone, Debug, Default)]
pub struct ModuleIndex {
    modules: BTreeMap<String, ModuleDescriptor>,
    package_to_module: BTreeMap<String, String>,
}

impl ModuleIndex {
    /// Create an empty [`ModuleIndex`].
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Create a [`ModuleIndex`] populated with the built-in `OpenJDK` standard module graph
    /// and exported/internal package tables (pure Rust, zero filesystem access, WASM-compatible).
    #[must_use]
    pub fn builtin_jdk() -> Self {
        let mut index = Self::empty();
        for spec in BUILTIN_JDK25_MODULES {
            let mut requires = Vec::new();
            if spec.name != "java.base" {
                requires.push(ModuleRequires {
                    module: "java.base".to_string(),
                    is_transitive: spec.name == "java.se",
                    is_static: false,
                    is_mandated: true,
                    is_synthetic: false,
                    version: None,
                });
            }
            for &req in spec.requires_transitive {
                requires.push(ModuleRequires {
                    module: req.to_string(),
                    is_transitive: true,
                    is_static: false,
                    is_mandated: false,
                    is_synthetic: false,
                    version: None,
                });
            }
            for &req in spec.requires_plain {
                requires.push(ModuleRequires {
                    module: req.to_string(),
                    is_transitive: false,
                    is_static: false,
                    is_mandated: false,
                    is_synthetic: false,
                    version: None,
                });
            }
            let mut exports = Vec::with_capacity(spec.exported_packages.len());
            let mut packages = BTreeSet::new();
            for &pkg in spec.exported_packages {
                packages.insert(pkg.to_string());
                exports.push(ModuleExport {
                    package: pkg.to_string(),
                    targets: Vec::new(),
                });
            }
            for &pkg in spec.internal_packages {
                packages.insert(pkg.to_string());
            }
            index.register_module(ModuleDescriptor {
                name: spec.name.to_string(),
                is_open: false,
                version: Some("25".to_string()),
                requires,
                exports,
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
                packages,
                main_class: None,
                is_system: true,
                location: Some(format!("jrt:/{}", spec.name)),
            });
        }
        index
    }

    /// Register or replace a module descriptor in the index.
    ///
    /// If a module with the same name already exists (for instance via `--upgrade-module-path`),
    /// its previous package mappings are replaced.
    pub fn register_module(&mut self, descriptor: ModuleDescriptor) {
        if let Some(previous) = self.modules.get(&descriptor.name) {
            for pkg in &previous.packages {
                if self.package_to_module.get(pkg) == Some(&descriptor.name) {
                    self.package_to_module.remove(pkg);
                }
            }
        }
        for pkg in &descriptor.packages {
            self.package_to_module
                .insert(pkg.clone(), descriptor.name.clone());
        }
        self.modules.insert(descriptor.name.clone(), descriptor);
    }

    /// Look up a module descriptor by name.
    #[must_use]
    pub fn get_module(&self, module_name: &str) -> Option<&ModuleDescriptor> {
        self.modules.get(module_name)
    }

    /// Iterate over all registered module descriptors in sorted order.
    pub fn modules(&self) -> impl Iterator<Item = &ModuleDescriptor> {
        self.modules.values()
    }

    /// Return the owning module name for a dot-separated package name, if known.
    #[must_use]
    pub fn package_owner(&self, package: &str) -> Option<&str> {
        self.package_to_module.get(package).map(String::as_str)
    }

    /// Return whether `package` in a JDK system module is classified by `jdeps` as a JDK internal
    /// API when referenced from `caller_module` (`None` for the unnamed module / classpath).
    ///
    /// Matches `OpenJDK` semantics:
    /// - Any package in a system module that is not exported to `caller_module` is JDK internal.
    /// - Packages in `jdk.unsupported` / `jdk.unsupported.desktop` (such as `sun.misc` and
    ///   `sun.reflect`) are always flagged as JDK internal APIs.
    #[must_use]
    pub fn is_jdk_internal(&self, package: &str, caller_module: Option<&str>) -> bool {
        let Some(owner_name) = self.package_to_module.get(package) else {
            return false;
        };
        let Some(owner) = self.modules.get(owner_name) else {
            return false;
        };
        if !owner.is_system {
            return false;
        }
        if caller_module == Some(owner.name.as_str()) {
            return false;
        }
        if is_unsupported_jdk_module(&owner.name) {
            return true;
        }
        !owner.is_exported_to(package, caller_module)
    }

    /// Return whether `package` is NOT exported by `module_name` to `caller_module`.
    ///
    /// Used by `--list-deps` / `--list-reduced-deps` to format unexported packages as
    /// `<module>/<package>` (e.g., `java.base/sun.security.x509`), while keeping exported
    /// unsupported modules like `jdk.unsupported` formatted as `<module>`.
    #[must_use]
    pub fn is_package_encapsulated(
        &self,
        module_name: &str,
        package: &str,
        caller_module: Option<&str>,
    ) -> bool {
        let Some(owner) = self.modules.get(module_name) else {
            return false;
        };
        if caller_module == Some(module_name) {
            return false;
        }
        !owner.is_exported_to(package, caller_module)
    }

    /// Compute the set of all modules implied by `module_name` via `requires transitive` edges
    /// (excluding `module_name` itself).
    #[must_use]
    pub fn transitive_closure(&self, module_name: &str) -> BTreeSet<String> {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        if let Some(desc) = self.modules.get(module_name) {
            for req in &desc.requires {
                if req.is_transitive
                    && req.module != module_name
                    && visited.insert(req.module.clone())
                {
                    queue.push_back(req.module.clone());
                }
            }
        }
        while let Some(current) = queue.pop_front() {
            if let Some(desc) = self.modules.get(&current) {
                for req in &desc.requires {
                    if req.is_transitive
                        && req.module != module_name
                        && visited.insert(req.module.clone())
                    {
                        queue.push_back(req.module.clone());
                    }
                }
            }
        }
        visited
    }

    /// Reduce a set of module dependencies by removing edges implied through `requires transitive`.
    ///
    /// If module `M1` is in `modules` and `M1` transitively requires `M2` (`requires transitive`),
    /// then `M2` is implied and removed from the reduced set.
    #[must_use]
    pub fn reduce_modules(&self, modules: &BTreeSet<String>) -> BTreeSet<String> {
        let mut implied = BTreeSet::new();
        for module in modules {
            for trans in self.transitive_closure(module) {
                if modules.contains(&trans) && trans != *module {
                    implied.insert(trans);
                }
            }
        }
        modules
            .iter()
            .filter(|m| !implied.contains(*m))
            .cloned()
            .collect()
    }
}

/// Derive a JPMS automatic module name from a JAR filename or explicit
/// `Automatic-Module-Name` manifest entry, per `java.lang.module.ModuleFinder`.
#[must_use]
pub fn derive_automatic_module_name(
    jar_filename: &str,
    manifest_automatic_module_name: Option<&str>,
) -> String {
    if let Some(explicit) = manifest_automatic_module_name {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let stem = jar_filename
        .strip_suffix(".jar")
        .or_else(|| jar_filename.strip_suffix(".JAR"))
        .or_else(|| jar_filename.strip_suffix(".jmod"))
        .unwrap_or(jar_filename);

    // Strip trailing `-<version>` where version begins with a digit.
    let base = strip_jar_version_suffix(stem);

    // Replace runs of non-alphanumeric characters with `.`, collapsing and trimming dots.
    let mut out = String::with_capacity(base.len());
    let mut last_dot = true;
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dot = false;
        } else if !last_dot {
            out.push('.');
            last_dot = true;
        }
    }
    while out.ends_with('.') {
        out.pop();
    }
    if out.is_empty() {
        "unnamed".to_string()
    } else {
        out
    }
}

fn strip_jar_version_suffix(stem: &str) -> &str {
    let bytes = stem.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'-'
            && let Some(&next) = bytes.get(idx + 1)
            && next.is_ascii_digit()
        {
            return stem.get(..idx).unwrap_or(stem);
        }
    }
    stem
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builtin_jdk_index_and_reduction() {
        let index = ModuleIndex::builtin_jdk();
        assert_eq!(index.package_owner("java.lang"), Some("java.base"));
        assert_eq!(index.package_owner("java.sql"), Some("java.sql"));
        assert_eq!(index.package_owner("sun.misc"), Some("jdk.unsupported"));
        assert_eq!(index.package_owner("sun.security.x509"), Some("java.base"));

        assert!(!index.is_jdk_internal("java.lang", None));
        assert!(index.is_jdk_internal("sun.misc", None));
        assert!(index.is_jdk_internal("sun.security.x509", None));

        assert!(!index.is_package_encapsulated("jdk.unsupported", "sun.misc", None));
        assert!(index.is_package_encapsulated("java.base", "sun.security.x509", None));

        let deps = BTreeSet::from([
            "java.base".to_string(),
            "java.logging".to_string(),
            "java.sql".to_string(),
            "java.xml".to_string(),
        ]);
        let reduced = index.reduce_modules(&deps);
        assert_eq!(
            reduced,
            BTreeSet::from(["java.base".to_string(), "java.sql".to_string()])
        );
    }

    #[test]
    fn test_derive_automatic_module_name() {
        assert_eq!(
            derive_automatic_module_name("foo-bar-1.2.3.jar", None),
            "foo.bar"
        );
        assert_eq!(derive_automatic_module_name("mylib.jar", None), "mylib");
        assert_eq!(
            derive_automatic_module_name("ignored-1.0.jar", Some("com.example.custom")),
            "com.example.custom"
        );
        assert_eq!(
            derive_automatic_module_name("UPPER-1.0.JAR", Some("   ")),
            "UPPER"
        );
        assert_eq!(
            derive_automatic_module_name("sample-mod.jmod", None),
            "sample.mod"
        );
        assert_eq!(
            derive_automatic_module_name("foo--bar_.jar", None),
            "foo.bar"
        );
        assert_eq!(derive_automatic_module_name("---.jar", None), "unnamed");
    }

    #[test]
    fn test_module_descriptor_none_on_regular_class() {
        use ristretto_classfile::{ClassAccessFlags, ConstantPool, JAVA_25};

        let mut pool = ConstantPool::default();
        let plain_this = pool.add_class("com/example/Plain").unwrap();
        let class_file = ClassFile {
            version: JAVA_25,
            constant_pool: pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: plain_this,
            ..ClassFile::default()
        };
        assert_eq!(
            ModuleDescriptor::from_class_file(&class_file).unwrap(),
            None
        );
    }

    #[test]
    fn test_module_descriptor_from_class_file_and_exports() {
        use ristretto_classfile::attributes::{
            Exports, ExportsFlags, ModuleAttribute, Opens, OpensFlags, Provides, Requires,
        };
        use ristretto_classfile::{ClassAccessFlags, ConstantPool, JAVA_25};

        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("module-info").unwrap();
        let mod_attr = cp.add_utf8("Module").unwrap();
        let mod_pkgs_attr = cp.add_utf8("ModulePackages").unwrap();
        let mod_main_attr = cp.add_utf8("ModuleMainClass").unwrap();
        let mod_name = cp.add_module("demo.full").unwrap();
        let mod_ver = cp.add_utf8("1.2.3").unwrap();
        let req_mod = cp.add_module("java.sql").unwrap();
        let req_ver = cp.add_utf8("25").unwrap();
        let exp_pkg = cp.add_package("demo/api").unwrap();
        let qual_pkg = cp.add_package("demo/friend").unwrap();
        let friend_mod = cp.add_module("demo.consumer").unwrap();
        let open_pkg = cp.add_package("demo/reflect").unwrap();
        let extra_pkg = cp.add_package("demo/extra").unwrap();
        let uses_cls = cp.add_class("demo/api/Spi").unwrap();
        let impl_cls = cp.add_class("demo/extra/SpiImpl").unwrap();
        let main_cls = cp.add_class("demo/api/Main").unwrap();

        let mod_cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class,
            attributes: vec![
                Attribute::Module {
                    name_index: mod_attr,
                    module: Box::new(ModuleAttribute {
                        module_name_index: mod_name,
                        flags: ModuleAccessFlags::OPEN,
                        version_index: mod_ver,
                        requires: vec![Requires {
                            index: req_mod,
                            flags: RequiresFlags::TRANSITIVE | RequiresFlags::STATIC_PHASE,
                            version_index: req_ver,
                        }],
                        exports: vec![
                            Exports {
                                index: exp_pkg,
                                flags: ExportsFlags::empty(),
                                to_index: Vec::new(),
                            },
                            Exports {
                                index: qual_pkg,
                                flags: ExportsFlags::empty(),
                                to_index: vec![friend_mod],
                            },
                        ],
                        opens: vec![Opens {
                            index: open_pkg,
                            flags: OpensFlags::empty(),
                            to_index: vec![friend_mod],
                        }],
                        uses: vec![uses_cls],
                        provides: vec![Provides {
                            index: uses_cls,
                            with_index: vec![impl_cls],
                        }],
                    }),
                },
                Attribute::ModulePackages {
                    name_index: mod_pkgs_attr,
                    package_indexes: vec![extra_pkg, 0],
                },
                Attribute::ModuleMainClass {
                    name_index: mod_main_attr,
                    main_class_index: main_cls,
                },
                Attribute::ModuleMainClass {
                    name_index: mod_main_attr,
                    main_class_index: 0,
                },
            ],
            ..ClassFile::default()
        };

        let desc = ModuleDescriptor::from_class_file(&mod_cf)
            .unwrap()
            .expect("expected module descriptor");
        assert_eq!(desc.name, "demo.full");
        assert!(desc.is_open);
        assert_eq!(desc.version.as_deref(), Some("1.2.3"));
        assert_eq!(desc.requires.len(), 1);
        assert_eq!(desc.opens.len(), 1);
        assert_eq!(desc.uses, vec!["demo.api.Spi"]);
        assert_eq!(desc.provides.len(), 1);
        assert!(desc.packages.contains("demo.extra"));
        assert_eq!(desc.main_class.as_deref(), Some("demo.api.Main"));
        assert!(desc.is_unconditionally_exported("demo.api"));
        assert!(!desc.is_unconditionally_exported("demo.friend"));
        assert!(desc.is_exported_to("demo.friend", Some("demo.consumer")));
        assert!(!desc.is_exported_to("demo.friend", Some("other.mod")));
        assert!(!desc.is_exported_to("demo.friend", None));
    }

    #[test]
    fn test_module_index_re_registration_encapsulation_and_transitive_closure() {
        let mut index = ModuleIndex::builtin_jdk();
        assert!(index.modules().count() > 10);

        // Re-registration after another module claims an overlapping package
        index.register_module(ModuleDescriptor {
            name: "app.a".to_string(),
            packages: BTreeSet::from(["shared.pkg".to_string(), "only.a".to_string()]),
            requires: vec![ModuleRequires {
                module: "app.b".to_string(),
                is_transitive: true,
                is_static: false,
                is_mandated: false,
                is_synthetic: false,
                version: None,
            }],
            ..ModuleDescriptor::default()
        });
        index.register_module(ModuleDescriptor {
            name: "app.b".to_string(),
            packages: BTreeSet::from(["shared.pkg".to_string()]),
            requires: vec![ModuleRequires {
                module: "app.c".to_string(),
                is_transitive: true,
                is_static: false,
                is_mandated: false,
                is_synthetic: false,
                version: None,
            }],
            ..ModuleDescriptor::default()
        });
        index.register_module(ModuleDescriptor {
            name: "app.c".to_string(),
            requires: vec![ModuleRequires {
                module: "app.a".to_string(),
                is_transitive: true,
                is_static: false,
                is_mandated: false,
                is_synthetic: false,
                version: None,
            }],
            ..ModuleDescriptor::default()
        });
        // Re-register app.a: shared.pkg now owned by app.b, only.a removed
        index.register_module(ModuleDescriptor {
            name: "app.a".to_string(),
            packages: BTreeSet::from(["new.a".to_string()]),
            requires: vec![ModuleRequires {
                module: "app.b".to_string(),
                is_transitive: true,
                is_static: false,
                is_mandated: false,
                is_synthetic: false,
                version: None,
            }],
            ..ModuleDescriptor::default()
        });
        assert_eq!(index.package_owner("shared.pkg"), Some("app.b"));
        assert_eq!(index.package_owner("only.a"), None);
        assert_eq!(index.package_owner("new.a"), Some("app.a"));

        // is_jdk_internal edge cases
        assert!(!index.is_jdk_internal("unknown.pkg", None));
        assert!(!index.is_jdk_internal("new.a", None));
        assert!(!index.is_jdk_internal("sun.security.x509", Some("java.base")));

        // is_package_encapsulated edge cases
        assert!(!index.is_package_encapsulated("no.such.mod", "p", None));
        assert!(!index.is_package_encapsulated(
            "java.base",
            "sun.security.x509",
            Some("java.base")
        ));

        // Multi-hop and cyclic transitive closure
        let closure = index.transitive_closure("app.a");
        assert_eq!(
            closure,
            BTreeSet::from(["app.b".to_string(), "app.c".to_string()])
        );
        let rowset_closure = index.transitive_closure("java.sql.rowset");
        assert!(rowset_closure.contains("java.sql"));
        assert!(rowset_closure.contains("java.xml"));
    }
}
