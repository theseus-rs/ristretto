//! Lightweight JPMS module descriptor parsing, automatic module name derivation, and module
//! graph resolution for `--module-path` and `--add-modules`.

use crate::descriptor::internal_to_binary;
use crate::error::{Error, Result};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::{Attribute, RequiresFlags};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Special `--add-modules` token selecting all observable modules on `--module-path`.
pub const ALL_MODULE_PATH: &str = "ALL-MODULE-PATH";

/// Sorted list of standard `OpenJDK` 25 system module names.
///
/// Used as the parent system configuration when resolving `--module-path` / `--add-modules`
/// without requiring a host JDK installation.
const BUILTIN_SYSTEM_MODULES: &[&str] = &[
    "java.base",
    "java.compiler",
    "java.datatransfer",
    "java.desktop",
    "java.instrument",
    "java.logging",
    "java.management",
    "java.management.rmi",
    "java.naming",
    "java.net.http",
    "java.prefs",
    "java.rmi",
    "java.scripting",
    "java.se",
    "java.security.jgss",
    "java.security.sasl",
    "java.smartcardio",
    "java.sql",
    "java.sql.rowset",
    "java.transaction.xa",
    "java.xml",
    "java.xml.crypto",
    "jdk.accessibility",
    "jdk.attach",
    "jdk.charsets",
    "jdk.compiler",
    "jdk.crypto.cryptoki",
    "jdk.crypto.ec",
    "jdk.crypto.mscapi",
    "jdk.dynalink",
    "jdk.editpad",
    "jdk.graal.compiler",
    "jdk.graal.compiler.management",
    "jdk.hotspot.agent",
    "jdk.httpserver",
    "jdk.incubator.vector",
    "jdk.internal.ed",
    "jdk.internal.jvmstat",
    "jdk.internal.le",
    "jdk.internal.md",
    "jdk.internal.opt",
    "jdk.internal.vm.ci",
    "jdk.jartool",
    "jdk.javadoc",
    "jdk.jcmd",
    "jdk.jconsole",
    "jdk.jdeps",
    "jdk.jdi",
    "jdk.jdwp.agent",
    "jdk.jfr",
    "jdk.jlink",
    "jdk.jpackage",
    "jdk.jshell",
    "jdk.jsobject",
    "jdk.jstatd",
    "jdk.localedata",
    "jdk.management",
    "jdk.management.agent",
    "jdk.management.jfr",
    "jdk.naming.dns",
    "jdk.naming.rmi",
    "jdk.net",
    "jdk.nio.mapmode",
    "jdk.sctp",
    "jdk.security.auth",
    "jdk.security.jgss",
    "jdk.unsupported",
    "jdk.unsupported.desktop",
    "jdk.xml.dom",
    "jdk.zipfs",
];

/// Return `true` if `module_name` is a standard `OpenJDK` 25 system module.
#[must_use]
pub fn is_system_module(module_name: &str) -> bool {
    BUILTIN_SYSTEM_MODULES.binary_search(&module_name).is_ok()
}

/// A single `requires` directive extracted from `module-info.class`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleRequires {
    /// Required module name.
    pub module: String,
    /// Whether `requires static` (`ACC_STATIC_PHASE`) is set.
    pub is_static: bool,
    /// Whether `requires transitive` (`ACC_TRANSITIVE`) is set.
    pub is_transitive: bool,
}

/// Lightweight JPMS module descriptor used for `--module-path` resolution.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModuleDescriptor {
    /// Module name (declared in `module-info.class`, `Automatic-Module-Name`, or derived from JAR
    /// filename).
    pub name: String,
    /// Whether this is an automatic module (no `module-info.class`).
    pub is_automatic: bool,
    /// Declared `requires` directives.
    pub requires: Vec<ModuleRequires>,
    /// Service interfaces declared via `uses`.
    pub uses: BTreeSet<String>,
    /// Service interfaces provided via `provides` or `META-INF/services/`.
    pub provides: BTreeSet<String>,
}

impl ModuleDescriptor {
    /// Parse a [`ModuleDescriptor`] from a `module-info.class` [`ClassFile`].
    ///
    /// Returns `Ok(None)` if the class file does not contain a `Module` attribute.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ClassFile`] if referenced constant-pool entries are invalid.
    pub fn from_class_file(class_file: &ClassFile<'_>) -> Result<Option<Self>> {
        let cp = &class_file.constant_pool;

        for attr in &class_file.attributes {
            let Attribute::Module { module, .. } = attr else {
                continue;
            };
            let name = cp
                .try_get_module(module.module_name_index)?
                .to_str_lossy()
                .into_owned();

            let mut requires = Vec::with_capacity(module.requires.len());
            for req in &module.requires {
                let req_name = cp.try_get_module(req.index)?.to_str_lossy().into_owned();
                requires.push(ModuleRequires {
                    module: req_name,
                    is_static: req.flags.contains(RequiresFlags::STATIC_PHASE),
                    is_transitive: req.flags.contains(RequiresFlags::TRANSITIVE),
                });
            }

            let mut uses = BTreeSet::new();
            for &use_idx in &module.uses {
                uses.insert(internal_to_binary(
                    &cp.try_get_class(use_idx)?.to_str_lossy(),
                ));
            }

            let mut provides = BTreeSet::new();
            for prov in &module.provides {
                provides.insert(internal_to_binary(
                    &cp.try_get_class(prov.index)?.to_str_lossy(),
                ));
            }

            return Ok(Some(Self {
                name,
                is_automatic: false,
                requires,
                uses,
                provides,
            }));
        }

        Ok(None)
    }
}

/// Derive a JPMS automatic module name from a JAR filename or explicit `Automatic-Module-Name`
/// manifest attribute, per `java.lang.module.ModuleFinder`.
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
        .unwrap_or(jar_filename);

    let base = strip_jar_version_suffix(stem);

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

/// Resolve the set of non-system modules to scan from `--module-path` given `--add-modules`
/// roots, matching `OpenJDK` `Configuration.resolveAndBind` with the system modules as the parent
/// configuration.
///
/// System modules requested directly or transitively are satisfied by the parent configuration and
/// are NOT included in the returned list (matching `OpenJDK` 25 `JNativeScanTask`).
///
/// # Errors
///
/// Returns [`Error::ModuleNotFound`] if any requested root module or non-static dependency is
/// neither a system module nor present in `available`.
pub fn resolve_modules(
    available: &BTreeMap<String, ModuleDescriptor>,
    root_modules: &[String],
) -> Result<Vec<String>> {
    let effective_roots: Vec<String> = if root_modules.iter().any(|m| m == ALL_MODULE_PATH) {
        available.keys().cloned().collect()
    } else {
        root_modules.to_vec()
    };

    let mut resolved: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, Option<String>)> = VecDeque::new();
    for root in effective_roots {
        queue.push_back((root, None));
    }

    let mut has_automatic = false;

    loop {
        while let Some((mod_name, required_by)) = queue.pop_front() {
            if is_system_module(&mod_name) {
                continue;
            }
            if resolved.contains(&mod_name) {
                continue;
            }
            let Some(desc) = available.get(&mod_name) else {
                let message = match required_by {
                    Some(parent) => format!("Module {mod_name} not found, required by {parent}"),
                    None => format!("Module {mod_name} not found"),
                };
                return Err(Error::ModuleNotFound(message));
            };

            resolved.insert(mod_name.clone());
            if desc.is_automatic {
                has_automatic = true;
            }

            for req in &desc.requires {
                if !req.is_static {
                    queue.push_back((req.module.clone(), Some(mod_name.clone())));
                }
            }
        }

        // Per JPMS Resolver semantics, resolving any automatic module pulls in all observable
        // automatic modules on the module path.
        if has_automatic {
            for (name, desc) in available {
                if desc.is_automatic && !resolved.contains(name) {
                    queue.push_back((name.clone(), None));
                }
            }
            if !queue.is_empty() {
                continue;
            }
        }

        // Service binding (`resolveAndBind`): bind modules providing services used by any
        // currently resolved module.
        let mut used_services: BTreeSet<&str> = BTreeSet::new();
        for name in &resolved {
            if let Some(desc) = available.get(name) {
                for service in &desc.uses {
                    used_services.insert(service.as_str());
                }
            }
        }

        if !used_services.is_empty() {
            for (name, desc) in available {
                if !resolved.contains(name)
                    && desc
                        .provides
                        .iter()
                        .any(|svc| used_services.contains(svc.as_str()))
                {
                    queue.push_back((name.clone(), None));
                }
            }
        }

        if queue.is_empty() {
            break;
        }
    }

    Ok(resolved.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_system_modules_sorted_and_lookup() {
        assert!(BUILTIN_SYSTEM_MODULES.is_sorted());
        assert!(is_system_module("java.base"));
        assert!(is_system_module("jdk.jdeps"));
        assert!(is_system_module("jdk.unsupported"));
        assert!(!is_system_module("com.example.app"));
    }

    #[test]
    fn test_derive_automatic_module_name() {
        assert_eq!(
            derive_automatic_module_name("auto-dep-1.2.jar", None),
            "auto.dep"
        );
        assert_eq!(
            derive_automatic_module_name("foo_bar-2.0.1-SNAPSHOT.jar", None),
            "foo.bar"
        );
        assert_eq!(
            derive_automatic_module_name("something-1.0.jar", Some("custom.auto.mod")),
            "custom.auto.mod"
        );
        assert_eq!(
            derive_automatic_module_name("PLAIN.JAR", Some("   ")),
            "PLAIN"
        );
        assert_eq!(
            derive_automatic_module_name("foo--bar_.jar", None),
            "foo.bar"
        );
        assert_eq!(derive_automatic_module_name("---.jar", None), "unnamed");
    }

    #[test]
    fn test_module_descriptor_uses_provides_and_none() {
        use ristretto_classfile::attributes::{
            ModuleAccessFlags, ModuleAttribute, Provides, Requires,
        };
        use ristretto_classfile::{ClassAccessFlags, ConstantPool, JAVA_25};

        // Regular class file without Module attribute -> Ok(None)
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

        // module-info with SourceFile (skipped), requires, uses, and provides
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("module-info").unwrap();
        let sf_attr = cp.add_utf8("SourceFile").unwrap();
        let sf_val = cp.add_utf8("module-info.java").unwrap();
        let mod_attr = cp.add_utf8("Module").unwrap();
        let mod_name = cp.add_module("com.full").unwrap();
        let req_mod = cp.add_module("java.base").unwrap();
        let spi_cls = cp.add_class("com/spi/Service").unwrap();
        let impl_cls = cp.add_class("com/full/ServiceImpl").unwrap();
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class: this_cls,
            attributes: vec![
                Attribute::SourceFile {
                    name_index: sf_attr,
                    source_file_index: sf_val,
                },
                Attribute::Module {
                    name_index: mod_attr,
                    module: Box::new(ModuleAttribute {
                        module_name_index: mod_name,
                        flags: ModuleAccessFlags::empty(),
                        version_index: 0,
                        requires: vec![Requires {
                            index: req_mod,
                            flags: RequiresFlags::MANDATED,
                            version_index: 0,
                        }],
                        exports: Vec::new(),
                        opens: Vec::new(),
                        uses: vec![spi_cls],
                        provides: vec![Provides {
                            index: spi_cls,
                            with_index: vec![impl_cls],
                        }],
                    }),
                },
            ],
            ..ClassFile::default()
        };
        let desc = ModuleDescriptor::from_class_file(&cf).unwrap().unwrap();
        assert_eq!(desc.name, "com.full");
        assert!(desc.uses.contains("com.spi.Service"));
        assert!(desc.provides.contains("com.spi.Service"));
    }

    #[test]
    fn test_resolve_modules_transitive_and_service_binding() {
        let mut available = BTreeMap::new();
        available.insert(
            "com.app".to_string(),
            ModuleDescriptor {
                name: "com.app".to_string(),
                is_automatic: false,
                requires: vec![
                    ModuleRequires {
                        module: "java.base".to_string(),
                        is_static: false,
                        is_transitive: false,
                    },
                    ModuleRequires {
                        module: "com.lib".to_string(),
                        is_static: false,
                        is_transitive: false,
                    },
                    ModuleRequires {
                        module: "com.optional".to_string(),
                        is_static: true,
                        is_transitive: false,
                    },
                ],
                uses: BTreeSet::from(["com.spi.Service".to_string()]),
                provides: BTreeSet::new(),
            },
        );
        available.insert(
            "com.lib".to_string(),
            ModuleDescriptor {
                name: "com.lib".to_string(),
                ..ModuleDescriptor::default()
            },
        );
        available.insert(
            "com.provider".to_string(),
            ModuleDescriptor {
                name: "com.provider".to_string(),
                provides: BTreeSet::from(["com.spi.Service".to_string()]),
                ..ModuleDescriptor::default()
            },
        );
        available.insert(
            "com.unused".to_string(),
            ModuleDescriptor {
                name: "com.unused".to_string(),
                provides: BTreeSet::from(["com.spi.Other".to_string()]),
                ..ModuleDescriptor::default()
            },
        );

        let resolved = resolve_modules(&available, &["com.app".to_string()]).unwrap();
        assert_eq!(resolved, vec!["com.app", "com.lib", "com.provider"]);

        let all = resolve_modules(&available, &[ALL_MODULE_PATH.to_string()]).unwrap();
        assert_eq!(
            all,
            vec!["com.app", "com.lib", "com.provider", "com.unused"]
        );

        let sys_only = resolve_modules(&available, &["java.base".to_string()]).unwrap();
        assert_eq!(sys_only, Vec::<String>::new());

        let missing = resolve_modules(&available, &["no.such.mod".to_string()]).unwrap_err();
        assert!(matches!(missing, Error::ModuleNotFound(_)));
    }

    #[test]
    fn test_resolve_modules_missing_dep_and_automatic_expansion() {
        let mut available = BTreeMap::new();
        available.insert(
            "com.broken".to_string(),
            ModuleDescriptor {
                name: "com.broken".to_string(),
                requires: vec![ModuleRequires {
                    module: "com.missing.dep".to_string(),
                    is_static: false,
                    is_transitive: false,
                }],
                ..ModuleDescriptor::default()
            },
        );
        let missing_dep = resolve_modules(&available, &["com.broken".to_string()]).unwrap_err();
        assert!(
            matches!(missing_dep, Error::ModuleNotFound(msg) if msg.contains("required by com.broken"))
        );

        let mut auto_map = BTreeMap::new();
        auto_map.insert(
            "auto.one".to_string(),
            ModuleDescriptor {
                name: "auto.one".to_string(),
                is_automatic: true,
                ..ModuleDescriptor::default()
            },
        );
        auto_map.insert(
            "auto.two".to_string(),
            ModuleDescriptor {
                name: "auto.two".to_string(),
                is_automatic: true,
                ..ModuleDescriptor::default()
            },
        );
        let auto_resolved = resolve_modules(&auto_map, &["auto.one".to_string()]).unwrap();
        assert_eq!(auto_resolved, vec!["auto.one", "auto.two"]);
    }
}
