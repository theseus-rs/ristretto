use super::{ALL_UNNAMED, AccessCheckResult, DefinedModule, ModuleSystem};
use crate::configuration::{ConfigurationBuilder, ModuleExport, ModuleOpens};
use crate::{ModuleRead, Result};
use ristretto_classfile::{JAVA_8, JAVA_21};
use ristretto_classloader::Value;
use ristretto_classloader::module::{ModuleFinder, ModuleFinderChain};
use std::path::PathBuf;
use std::sync::Arc;

#[test]
fn test_new_module_system() {
    let module_system = ModuleSystem::empty();
    assert!(!module_system.is_exported("java.base", "java/lang", "my.module"));
    assert!(!module_system.is_opened("java.base", "java/lang", "my.module"));
    assert!(!module_system.can_read("my.module", "java.sql"));
}

// WASIp3 does not implement `std::env::temp_dir`, which `tempfile::tempdir` requires.
#[cfg(not(target_os = "wasi"))]
#[tokio::test]
async fn test_classpath_configuration_is_reused() {
    let configuration = ConfigurationBuilder::new().build().unwrap();
    let java_home = tempfile::tempdir().unwrap();
    let first = ModuleSystem::new(&configuration, java_home.path(), JAVA_21.java())
        .await
        .unwrap();
    let second = ModuleSystem::new(&configuration, java_home.path(), JAVA_21.java())
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        &first.resolved_configuration_arc(),
        &second.resolved_configuration_arc()
    ));
}

#[test]
fn test_add_export() {
    let module_system = ModuleSystem::empty();
    module_system.add_export("java.base", "java/lang", Some("my.module"));

    assert!(module_system.is_exported("java.base", "java/lang", "my.module"));
    assert!(!module_system.is_exported("java.base", "java/lang", "other.module"));
}

#[test]
fn test_add_export_to_all() {
    let module_system = ModuleSystem::empty();
    module_system.add_export_to_all("java.base", "java/lang");

    // Should be exported to any module
    assert!(module_system.is_exported("java.base", "java/lang", "my.module"));
    assert!(module_system.is_exported("java.base", "java/lang", "other.module"));
}

#[test]
fn test_add_export_to_all_unnamed() {
    let module_system = ModuleSystem::empty();
    module_system.add_export_to_all_unnamed("java.base", "java/lang");

    assert!(module_system.is_exported("java.base", "java/lang", ALL_UNNAMED));
    // Other modules should not have access
    assert!(!module_system.is_exported("java.base", "java/lang", "my.module"));
}

#[test]
fn test_add_opens() {
    let module_system = ModuleSystem::empty();
    module_system.add_opens("java.base", "java/lang", Some("my.module"));

    assert!(module_system.is_opened("java.base", "java/lang", "my.module"));
    assert!(!module_system.is_opened("java.base", "java/lang", "other.module"));
}

#[test]
fn test_add_opens_to_all() {
    let module_system = ModuleSystem::empty();
    module_system.add_opens_to_all("java.base", "java/lang");

    assert!(module_system.is_opened("java.base", "java/lang", "my.module"));
    assert!(module_system.is_opened("java.base", "java/lang", "other.module"));
}

#[test]
fn test_add_opens_to_all_unnamed() {
    let module_system = ModuleSystem::empty();
    module_system.add_opens_to_all_unnamed("java.base", "java/lang");

    assert!(module_system.is_opened("java.base", "java/lang", ALL_UNNAMED));
    assert!(!module_system.is_opened("java.base", "java/lang", "my.module"));
}

#[test]
fn test_open_module() {
    let module_system = ModuleSystem::empty();
    let mut open_module = DefinedModule::new("my.open.module".to_string(), true);
    open_module.packages.insert("my/pkg".to_string());
    module_system.define_module(open_module);

    // Open module should have all packages opened
    assert!(module_system.is_opened("my.open.module", "my/pkg", "any.module"));
    assert!(module_system.is_opened("my.open.module", "other/pkg", "any.module"));
}

#[test]
fn test_add_read() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "java.sql");

    assert!(module_system.can_read("my.module", "java.sql"));
    assert!(!module_system.can_read("my.module", "java.xml"));
}

#[test]
fn test_can_read_same_module() {
    let module_system = ModuleSystem::empty();
    // Same module can always read itself
    assert!(module_system.can_read("my.module", "my.module"));
}

#[test]
fn test_can_read_java_base() {
    let module_system = ModuleSystem::empty();
    // java.base is implicitly readable by all
    assert!(module_system.can_read("my.module", "java.base"));
}

#[test]
fn test_define_module() {
    let module_system = ModuleSystem::empty();
    let mut defined_module = DefinedModule::new("my.module".to_string(), false);
    defined_module.version = Some("1.0".to_string());
    defined_module.location = Some("/path/to/module.jar".to_string());
    defined_module.packages.insert("my/pkg".to_string());
    module_system.define_module(defined_module);

    let retrieved = module_system.get_module("my.module");
    assert!(retrieved.is_some());
    let retrieved_module = retrieved.unwrap();
    assert_eq!(retrieved_module.name, "my.module");
    assert!(!retrieved_module.is_open);
    assert_eq!(retrieved_module.version, Some("1.0".to_string()));
    assert!(retrieved_module.packages.contains("my/pkg"));
}

#[test]
fn test_get_module_not_found() {
    let module_system = ModuleSystem::empty();
    assert!(module_system.get_module("nonexistent").is_none());
}

#[test]
fn test_get_all_exports() {
    let module_system = ModuleSystem::empty();
    module_system.add_export("java.base", "java/lang", Some("my.module"));
    module_system.add_export("java.sql", "java/sql", Some("my.module"));

    let exports = module_system.get_all_exports();
    assert_eq!(exports.len(), 2);
    assert!(exports.contains_key("java.base"));
    assert!(exports.contains_key("java.sql"));
}

#[test]
fn test_get_all_opens() {
    let module_system = ModuleSystem::empty();
    module_system.add_opens("java.base", "java/lang", Some("my.module"));

    let opens = module_system.get_all_opens();
    assert_eq!(opens.len(), 1);
}

#[test]
fn test_get_all_reads() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "java.sql");
    module_system.add_read("my.module", "java.xml");

    let reads = module_system.get_all_reads();
    assert_eq!(reads.len(), 1);
    assert!(reads.get("my.module").unwrap().contains("java.sql"));
    assert!(reads.get("my.module").unwrap().contains("java.xml"));
}

#[test]
fn test_default() {
    let module_system = ModuleSystem::default();
    assert!(module_system.get_all_exports().is_empty());
}

#[test]
fn test_access_check_result_allowed() {
    let result = AccessCheckResult::Allowed;
    assert!(result.is_allowed());
    assert!(!result.is_denied());
    assert!(result.denial_reason().is_none());
    assert_eq!(format!("{result}"), "access allowed");
}

#[test]
fn test_access_check_result_not_readable() {
    let result = AccessCheckResult::NotReadable;
    assert!(!result.is_allowed());
    assert!(result.is_denied());
    let denial_message = result.denial_reason();
    assert!(denial_message.is_some());
    assert!(denial_message.unwrap().contains("does not read"));
    assert_eq!(format!("{result}"), "module not readable");
}

#[test]
fn test_access_check_result_not_exported() {
    let result = AccessCheckResult::NotExported;
    assert!(!result.is_allowed());
    assert!(result.is_denied());
    let denial_message = result.denial_reason();
    assert!(denial_message.is_some());
    assert!(denial_message.unwrap().contains("not exported"));
    assert_eq!(format!("{result}"), "package not exported");
}

#[test]
fn test_access_check_result_not_opened() {
    let result = AccessCheckResult::NotOpened;
    assert!(!result.is_allowed());
    assert!(result.is_denied());
    let denial_message = result.denial_reason();
    assert!(denial_message.is_some());
    assert!(denial_message.unwrap().contains("not opened"));
    assert_eq!(format!("{result}"), "package not opened for reflection");
}

#[test]
fn test_check_dynamic_access_same_module() {
    let module_system = ModuleSystem::empty();
    // Same module access is always allowed
    let result = module_system.check_dynamic_access("my.module", "my.module", "my/pkg");
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_dynamic_access_not_readable() {
    let module_system = ModuleSystem::empty();
    // Module doesn't read the other module
    let result = module_system.check_dynamic_access("my.module", "other.module", "other/pkg");
    assert_eq!(result, AccessCheckResult::NotReadable);
}

#[test]
fn test_check_dynamic_access_reads_but_not_exported() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    // Module reads but package is not exported
    let result = module_system.check_dynamic_access("my.module", "other.module", "other/internal");
    assert_eq!(result, AccessCheckResult::NotExported);
}

#[test]
fn test_check_dynamic_access_allowed_with_export() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_export("other.module", "other/api", Some("my.module"));
    // Module reads and package is exported
    let result = module_system.check_dynamic_access("my.module", "other.module", "other/api");
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_dynamic_access_java_base_always_readable() {
    let module_system = ModuleSystem::empty();
    module_system.add_export_to_all("java.base", "java/lang");
    // java.base is implicitly readable by all modules
    let result = module_system.check_dynamic_access("my.module", "java.base", "java/lang");
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_dynamic_access_unnamed_module_exported() {
    let module_system = ModuleSystem::empty();
    module_system.add_export("java.base", "java/lang", Some(ALL_UNNAMED));
    // Unnamed module can access if package is exported to ALL-UNNAMED
    let result = module_system.check_dynamic_access(ALL_UNNAMED, "java.base", "java/lang");
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_dynamic_access_unnamed_module_not_exported() {
    let module_system = ModuleSystem::empty();
    // Unnamed module cannot access non-exported packages
    let result = module_system.check_dynamic_access(ALL_UNNAMED, "java.base", "java/lang/internal");
    assert_eq!(result, AccessCheckResult::NotExported);
}

#[test]
fn test_check_dynamic_reflection_access_same_module() {
    let module_system = ModuleSystem::empty();
    // Same module reflection is always allowed
    let result = module_system.check_dynamic_reflection_access("my.module", "my.module", "my/pkg");
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_dynamic_reflection_access_not_readable() {
    let module_system = ModuleSystem::empty();
    // Module doesn't read the other module
    let result =
        module_system.check_dynamic_reflection_access("my.module", "other.module", "other/pkg");
    assert_eq!(result, AccessCheckResult::NotReadable);
}

#[test]
fn test_check_dynamic_reflection_access_not_opened() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_export("other.module", "other/api", Some("my.module"));
    // Module reads and package is exported, but not opened
    let result =
        module_system.check_dynamic_reflection_access("my.module", "other.module", "other/api");
    assert_eq!(result, AccessCheckResult::NotOpened);
}

#[test]
fn test_check_dynamic_reflection_access_allowed_with_opens() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_opens("other.module", "other/internal", Some("my.module"));
    // Module reads and package is opened
    let result = module_system.check_dynamic_reflection_access(
        "my.module",
        "other.module",
        "other/internal",
    );
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_dynamic_reflection_access_open_module() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "open.module");
    let open_module = DefinedModule::new("open.module".to_string(), true);
    module_system.define_module(open_module);
    // Open module has all packages opened
    let result =
        module_system.check_dynamic_reflection_access("my.module", "open.module", "any/pkg");
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_reflection_unnamed_module_opened() {
    let module_system = ModuleSystem::empty();
    module_system.add_opens("java.base", "java/lang", Some(ALL_UNNAMED));
    // Unnamed module can reflect if package is opened to ALL-UNNAMED
    let result =
        module_system.check_dynamic_reflection_access(ALL_UNNAMED, "java.base", "java/lang");
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_check_reflection_unnamed_module_not_opened() {
    let module_system = ModuleSystem::empty();
    // Unnamed module cannot reflect on non-opened packages
    let result =
        module_system.check_dynamic_reflection_access(ALL_UNNAMED, "java.base", "java/lang");
    assert_eq!(result, AccessCheckResult::NotOpened);
}

#[test]
fn test_package_from_class_name() {
    assert_eq!(
        ModuleSystem::package_from_class_name("java/lang/String"),
        "java/lang"
    );
    assert_eq!(
        ModuleSystem::package_from_class_name("com/example/MyClass"),
        "com/example"
    );
    assert_eq!(ModuleSystem::package_from_class_name("MyClass"), "");
    assert_eq!(ModuleSystem::package_from_class_name("a/b/c/D"), "a/b/c");
}

#[test]
fn test_illegal_access_error_not_readable() {
    let error_message = ModuleSystem::illegal_access_error(
        "my.module",
        "other.module",
        "other/internal/Secret",
        AccessCheckResult::NotReadable,
    );
    assert!(error_message.contains("my.module"));
    assert!(error_message.contains("other.module"));
    assert!(error_message.contains("does not read"));
}

#[test]
fn test_illegal_access_error_not_exported() {
    let error_message = ModuleSystem::illegal_access_error(
        "my.module",
        "other.module",
        "other/internal/Secret",
        AccessCheckResult::NotExported,
    );
    assert!(error_message.contains("my.module"));
    assert!(error_message.contains("other.module"));
    assert!(error_message.contains("does not export"));
}

#[test]
fn test_illegal_access_error_not_opened() {
    let error_message = ModuleSystem::illegal_access_error(
        "my.module",
        "other.module",
        "other/internal/Secret",
        AccessCheckResult::NotOpened,
    );
    assert!(error_message.contains("does not \"opens"));
}

#[test]
fn test_illegal_access_error_unnamed_module() {
    let error_message = ModuleSystem::illegal_access_error(
        ALL_UNNAMED,
        "java.base",
        "java/lang/internal/Secret",
        AccessCheckResult::NotExported,
    );
    assert!(error_message.contains("unnamed module"));
    assert!(error_message.contains("java.base"));
}

#[tokio::test]
async fn test_module_system_new_with_add_exports() {
    let configuration = ConfigurationBuilder::new()
        .add_export(ModuleExport::new("java.base", "java.lang", "my.module"))
        .add_export(ModuleExport::new("java.sql", "java.sql", "ALL-UNNAMED"))
        .build()
        .unwrap();

    let module_system = ModuleSystem::new(&configuration, &PathBuf::new(), JAVA_21.java()).await;
    assert!(module_system.is_ok());

    let module_system = module_system.unwrap();

    // Verify the resolved configuration contains the add_exports
    let add_exports = module_system.resolved_configuration().add_exports();
    assert!(add_exports.contains_key("java.base"));
    assert!(add_exports.contains_key("java.sql"));

    // Verify specific export targets
    let java_base_exports = add_exports.get("java.base").unwrap();
    assert!(
        java_base_exports
            .get("java.lang")
            .unwrap()
            .contains("my.module")
    );

    let java_sql_exports = add_exports.get("java.sql").unwrap();
    assert!(
        java_sql_exports
            .get("java.sql")
            .unwrap()
            .contains("ALL-UNNAMED")
    );
}

#[tokio::test]
async fn test_module_system_new_with_add_opens() {
    let configuration = ConfigurationBuilder::new()
        .add_opens(ModuleOpens::new(
            "java.base",
            "java.lang.reflect",
            "my.module",
        ))
        .add_opens(ModuleOpens::new("java.base", "sun.reflect", "ALL-UNNAMED"))
        .build()
        .unwrap();

    let module_system = ModuleSystem::new(&configuration, &PathBuf::new(), JAVA_21.java()).await;
    assert!(module_system.is_ok());

    let module_system = module_system.unwrap();

    // Verify the resolved configuration contains the add_opens
    let add_opens = module_system.resolved_configuration().add_opens();
    assert!(add_opens.contains_key("java.base"));

    // Verify specific opens targets
    let java_base_opens = add_opens.get("java.base").unwrap();
    assert!(
        java_base_opens
            .get("java.lang.reflect")
            .unwrap()
            .contains("my.module")
    );
    assert!(
        java_base_opens
            .get("sun.reflect")
            .unwrap()
            .contains("ALL-UNNAMED")
    );
}

#[tokio::test]
async fn test_module_system_new_java8_fallback() {
    let configuration = ConfigurationBuilder::new().build().unwrap();

    // Java 8 should use fallback configuration
    let module_system = ModuleSystem::new(&configuration, &PathBuf::new(), JAVA_8.java()).await;
    assert!(module_system.is_ok());

    let module_system = module_system.unwrap();
    // Fallback configuration should be empty (no resolved modules)
    assert!(module_system.resolved_configuration().is_empty());
}

#[tokio::test]
async fn test_module_system_check_access() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_export("other.module", "other/api", Some("my.module"));

    // Should allow access when reads + exports are set
    let result = module_system.check_access(
        Some("my.module"),
        Some("other.module"),
        "other/api/SomeClass",
    );
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[tokio::test]
async fn test_module_system_check_reflection_access() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_opens("other.module", "other/internal", Some("my.module"));

    // Should allow reflection access when reads + opens are set
    let result = module_system.check_reflection_access(
        Some("my.module"),
        Some("other.module"),
        "other/internal/Secret",
    );
    assert_eq!(result, AccessCheckResult::Allowed);
}

#[test]
fn test_reflection_into_unnamed_module() {
    let module_system = ModuleSystem::empty();
    for target in [None, Some(ALL_UNNAMED)] {
        assert_eq!(
            module_system.check_reflection_access(Some("java.base"), target, "example/Lambda"),
            AccessCheckResult::Allowed,
        );
    }
    assert!(
        module_system
            .check_reflection_access(Some("java.base"), Some("closed.module"), "example/Secret")
            .is_denied()
    );
}

#[test]
fn test_resolved_configuration_getter() {
    let module_system = ModuleSystem::empty();
    let config = module_system.resolved_configuration();
    assert!(config.is_empty());
    let first = module_system.resolved_configuration_arc();
    let second = module_system.resolved_configuration_arc();
    assert!(Arc::ptr_eq(&first, &second));
}

#[tokio::test]
async fn test_create_module_system_with_add_reads() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .add_read(ModuleRead::new("my.module", "java.sql"))
        .build()?;

    let module_system = ModuleSystem::new(&configuration, &PathBuf::new(), JAVA_21.java()).await?;
    assert!(module_system.can_read("my.module", "java.sql"));
    assert!(!module_system.can_read("my.module", "java.xml"));
    Ok(())
}

#[tokio::test]
async fn test_create_module_system_with_add_exports() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .add_export(ModuleExport::new("java.base", "java.lang", "my.module"))
        .build()?;

    let module_system = ModuleSystem::new(&configuration, &PathBuf::new(), JAVA_21.java()).await?;
    assert!(module_system.is_exported("java.base", "java.lang", "my.module"));
    assert!(!module_system.is_exported("java.base", "java.lang", "other.module"));
    Ok(())
}

#[tokio::test]
async fn test_create_module_system_with_add_opens() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .add_opens(ModuleOpens::new(
            "java.base",
            "java.lang.reflect",
            "my.module",
        ))
        .build()?;

    let module_system = ModuleSystem::new(&configuration, &PathBuf::new(), JAVA_21.java()).await?;
    assert!(module_system.is_opened("java.base", "java.lang.reflect", "my.module"));
    assert!(!module_system.is_opened("java.base", "java.lang.reflect", "other.module"));
    Ok(())
}

#[tokio::test]
async fn test_create_module_system_combined() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .add_read(ModuleRead::new("my.module", "java.sql"))
        .add_read(ModuleRead::new("my.module", "java.xml"))
        .add_export(ModuleExport::new("java.base", "java.lang", "ALL-UNNAMED"))
        .add_opens(ModuleOpens::new(
            "java.base",
            "java.lang.reflect",
            "ALL-UNNAMED",
        ))
        .build()?;

    let module_system = ModuleSystem::new(&configuration, &PathBuf::new(), JAVA_21.java()).await?;

    // Check reads
    assert!(module_system.can_read("my.module", "java.sql"));
    assert!(module_system.can_read("my.module", "java.xml"));

    // Check exports
    assert!(module_system.is_exported("java.base", "java.lang", "ALL-UNNAMED"));

    // Check opens
    assert!(module_system.is_opened("java.base", "java.lang.reflect", "ALL-UNNAMED"));

    Ok(())
}

#[test]
fn test_require_access_same_module_success() {
    let module_system = ModuleSystem::empty();
    // Same module access is always allowed
    let result =
        module_system.require_access(Some("my.module"), Some("my.module"), "my/pkg/MyClass");
    assert!(result.is_ok());
}

#[test]
fn test_require_access_with_export_success() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_export("other.module", "other/api", Some("my.module"));

    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/api/SomeClass",
    );
    assert!(result.is_ok());
}

#[test]
fn test_require_access_not_readable_failure() {
    let module_system = ModuleSystem::empty();
    // Module doesn't read the other module; should fail
    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/pkg/SomeClass",
    );
    assert!(result.is_err());
    let error = result.unwrap_err();
    let error_msg = error.to_string();
    assert!(error_msg.contains("does not read"));
}

#[test]
fn test_require_access_not_exported_failure() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    // Package is not exported; should fail
    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/internal/Secret",
    );
    assert!(result.is_err());
    let error = result.unwrap_err();
    let error_msg = error.to_string();
    assert!(error_msg.contains("does not export"));
}

#[test]
fn test_require_access_unnamed_to_named_module_success() {
    let module_system = ModuleSystem::empty();
    module_system.add_export_to_all_unnamed("java.base", "java/lang");

    // Unnamed module accessing exported package
    let result = module_system.require_access(None, Some("java.base"), "java/lang/String");
    assert!(result.is_ok());
}

#[test]
fn test_require_access_unnamed_to_named_module_failure() {
    let module_system = ModuleSystem::empty();
    // Package not exported to unnamed
    let result = module_system.require_access(None, Some("java.base"), "java/lang/internal/Secret");
    assert!(result.is_err());
}

#[test]
fn test_require_access_both_unnamed_success() {
    let module_system = ModuleSystem::empty();
    // Both modules are unnamed; should always succeed
    let result = module_system.require_access(None, None, "com/example/MyClass");
    assert!(result.is_ok());
}

#[test]
fn test_require_access_to_java_base_success() {
    let module_system = ModuleSystem::empty();
    module_system.add_export_to_all("java.base", "java/lang");

    // java.base is implicitly readable by all modules
    let result =
        module_system.require_access(Some("my.module"), Some("java.base"), "java/lang/String");
    assert!(result.is_ok());
}

#[test]
fn test_require_access_export_to_all_success() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_export_to_all("other.module", "other/public");

    // Export to ALL should allow any module
    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/public/PublicClass",
    );
    assert!(result.is_ok());
}

#[test]
fn test_require_access_wrong_target_module_failure() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    // Export only to different.module, not my.module
    module_system.add_export("other.module", "other/api", Some("different.module"));

    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/api/SomeClass",
    );
    assert!(result.is_err());
}

#[test]
fn test_require_access_multiple_packages_partial_export() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_export("other.module", "other/api", Some("my.module"));
    // other/internal is NOT exported

    // Should succeed for exported package
    let result1 = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/api/PublicClass",
    );
    assert!(result1.is_ok());

    // Should fail for non-exported package
    let result2 = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/internal/InternalClass",
    );
    assert!(result2.is_err());
}

#[test]
fn test_require_access_default_package_class() {
    let module_system = ModuleSystem::empty();
    // Class in default package (no slash in name)
    let result = module_system.require_access(None, None, "DefaultPackageClass");
    assert!(result.is_ok());
}

#[test]
fn test_require_access_deeply_nested_package() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    module_system.add_export(
        "other.module",
        "com/example/deep/nested/api",
        Some("my.module"),
    );

    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "com/example/deep/nested/api/DeepClass",
    );
    assert!(result.is_ok());
}

#[test]
fn test_require_access_error_message_contains_module_names() {
    let module_system = ModuleSystem::empty();
    let result = module_system.require_access(
        Some("requesting.module"),
        Some("target.module"),
        "target/pkg/TargetClass",
    );
    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    assert!(error_msg.contains("requesting.module"));
    assert!(error_msg.contains("target.module"));
}

#[test]
fn test_require_access_error_message_contains_class_name() {
    let module_system = ModuleSystem::empty();
    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "com/example/MyClass",
    );
    assert!(result.is_err());
    let error_msg = result.unwrap_err().to_string();
    // Class name should be in dot format in error message
    assert!(error_msg.contains("com.example.MyClass"));
}

#[test]
fn test_require_access_opened_package_requires_export_for_regular_access() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("my.module", "other.module");
    // Only opened, not explicitly exported
    module_system.add_opens("other.module", "other/internal", Some("my.module"));

    // Opens does NOT imply export for regular (non-reflection) access
    // Regular access requires explicit export
    let result = module_system.require_access(
        Some("my.module"),
        Some("other.module"),
        "other/internal/InternalClass",
    );
    // This should fail because opened packages are only for reflection access
    assert!(result.is_err());
}

#[test]
fn test_require_access_unnamed_module_cannot_normal_access_opened_package() {
    let module_system = ModuleSystem::empty();
    // Open package to all unnamed (opens grants reflection, not normal access)
    module_system.add_opens_to_all_unnamed("java.base", "java/lang/internal");

    // Normal access to an opened-but-not-exported package must fail per JPMS spec
    let result = module_system.require_access(None, Some("java.base"), "java/lang/internal/Unsafe");
    assert!(result.is_err());
}

#[test]
fn test_require_reflection_access_unnamed_module_can_access_opened_package() {
    let module_system = ModuleSystem::empty();
    // Open package to all unnamed
    module_system.add_opens_to_all_unnamed("java.base", "java/lang/internal");

    // Reflection access to an opened package should succeed
    let result = module_system.require_reflection_access(
        None,
        Some("java.base"),
        "java/lang/internal/Unsafe",
    );
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_boot_layer_add_reads_all_unnamed() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .java_version(ristretto_classloader::JAVA_21_VERSION)
        .add_read(ModuleRead::new("java.base", "ALL-UNNAMED"))
        .build()?;
    let vm = crate::VM::new(configuration).await?;
    let boot_layer = vm
        .try_invoke(
            "java.lang.ModuleLayer",
            "boot()Ljava/lang/ModuleLayer;",
            &[] as &[Value],
        )
        .await?;
    let system_loader = vm
        .try_invoke(
            "java.lang.ClassLoader",
            "getSystemClassLoader()Ljava/lang/ClassLoader;",
            &[] as &[Value],
        )
        .await?;
    let unnamed = vm
        .try_invoke(
            "java.lang.ClassLoader",
            "getUnnamedModule()Ljava/lang/Module;",
            std::slice::from_ref(&system_loader),
        )
        .await?;

    let java_base_name = vm
        .object("java.lang.String", "Ljava/lang/String;", &["java.base"])
        .await?;
    let java_base_opt = vm
        .try_invoke(
            "java.lang.ModuleLayer",
            "findModule(Ljava/lang/String;)Ljava/util/Optional;",
            &[boot_layer.clone(), java_base_name],
        )
        .await?;
    let java_base = vm
        .try_invoke(
            "java.util.Optional",
            "orElseThrow()Ljava/lang/Object;",
            std::slice::from_ref(&java_base_opt),
        )
        .await?;
    let base_can_read_unnamed = vm
        .try_invoke(
            "java.lang.Module",
            "canRead(Ljava/lang/Module;)Z",
            &[java_base, unnamed.clone()],
        )
        .await?
        .as_bool()?;
    assert!(
        base_can_read_unnamed,
        "java.base should read unnamed module when configured with --add-reads java.base=ALL-UNNAMED"
    );

    let java_logging_name = vm
        .object("java.lang.String", "Ljava/lang/String;", &["java.logging"])
        .await?;
    let java_logging_opt = vm
        .try_invoke(
            "java.lang.ModuleLayer",
            "findModule(Ljava/lang/String;)Ljava/util/Optional;",
            &[boot_layer, java_logging_name],
        )
        .await?;
    let java_logging = vm
        .try_invoke(
            "java.util.Optional",
            "orElseThrow()Ljava/lang/Object;",
            std::slice::from_ref(&java_logging_opt),
        )
        .await?;
    let logging_can_read_unnamed = vm
        .try_invoke(
            "java.lang.Module",
            "canRead(Ljava/lang/Module;)Z",
            &[java_logging, unnamed],
        )
        .await?
        .as_bool()?;
    assert!(
        !logging_can_read_unnamed,
        "java.logging should not read unnamed module without --add-reads"
    );
    Ok(())
}

#[test]
fn test_classpath_add_modules_preserves_default_root_modules() {
    use ristretto_classloader::module::{Exports, ModuleDescriptor, ModuleReference};

    struct InMemoryFinder(Vec<ModuleReference>);
    impl ModuleFinder for InMemoryFinder {
        fn find(&self, name: &str) -> Option<ModuleReference> {
            self.0.iter().find(|r| r.name() == name).cloned()
        }
        fn find_all(&self) -> Vec<ModuleReference> {
            self.0.clone()
        }
    }

    let mut base = ModuleDescriptor::new("java.base".to_string());
    base.exports.push(Exports {
        package: "java/lang".to_string(),
        targets: None,
    });
    let mut logging = ModuleDescriptor::new("java.logging".to_string());
    logging.exports.push(Exports {
        package: "java/util/logging".to_string(),
        targets: None,
    });
    let mut vector = ModuleDescriptor::new("jdk.incubator.vector".to_string());
    vector.exports.push(Exports {
        package: "jdk/incubator/vector".to_string(),
        targets: None,
    });

    let mut finder = ModuleFinderChain::new();
    finder.add(Box::new(InMemoryFinder(vec![
        ModuleReference::system(base),
        ModuleReference::system(logging),
        ModuleReference::system(vector),
    ])));

    let config = ConfigurationBuilder::new()
        .add_module("jdk.incubator.vector")
        .build()
        .expect("config");
    let roots = ModuleSystem::determine_root_modules(&config, &finder);
    assert!(roots.contains(&"java.base".to_string()));
    assert!(roots.contains(&"jdk.incubator.vector".to_string()));
    assert!(roots.contains(&"java.logging".to_string()));
}

#[test]
fn test_named_to_unnamed_requires_read_edge() {
    let module_system = ModuleSystem::empty();

    assert_eq!(
        module_system.check_access(Some("app.mod"), None, "cp/Helper"),
        AccessCheckResult::NotReadable
    );

    module_system.add_read("app.mod", ALL_UNNAMED);

    assert_eq!(
        module_system.check_access(Some("app.mod"), None, "cp/Helper"),
        AccessCheckResult::Allowed
    );
}

#[test]
fn test_dotted_package_export_and_opens_match_internal_class_names() {
    let module_system = ModuleSystem::empty();
    module_system.add_read("app.mod", "lib.mod");
    module_system.add_export("lib.mod", "lib.internal", Some("app.mod"));
    module_system.add_opens("lib.mod", "lib.secret", Some("app.mod"));
    module_system.add_export_to_all_unnamed("lib.mod", "lib.internal");

    assert_eq!(
        module_system.check_access(Some("app.mod"), Some("lib.mod"), "lib/internal/Util"),
        AccessCheckResult::Allowed
    );
    assert_eq!(
        module_system.check_access(None, Some("lib.mod"), "lib/internal/Util"),
        AccessCheckResult::Allowed
    );
    assert_eq!(
        module_system.check_reflection_access(
            Some("app.mod"),
            Some("lib.mod"),
            "lib/secret/Hidden"
        ),
        AccessCheckResult::Allowed
    );
}

#[test]
fn test_unnamed_and_dynamic_package_notation_lookup() {
    let system = ModuleSystem::empty();
    assert!(system.is_exported(ALL_UNNAMED, "any/pkg", "mod.b"));
    assert!(system.is_opened(ALL_UNNAMED, "any/pkg", "mod.b"));

    system.add_export_to_all("mod.a", "com.example.dotted");
    system.add_export("mod.a", "com/example/slashed", Some("mod.b"));
    system.add_opens_to_all("mod.a", "com.example.dotted");
    system.add_opens("mod.a", "com/example/slashed", Some("mod.b"));

    assert!(system.is_exported("mod.a", "com/example/dotted", "mod.c"));
    assert!(system.is_exported("mod.a", "com.example.slashed", "mod.b"));
    assert!(!system.is_exported("mod.a", "single", "mod.b"));

    assert!(system.is_opened("mod.a", "com/example/dotted", "mod.c"));
    assert!(system.is_opened("mod.a", "com.example.slashed", "mod.b"));
    assert!(!system.is_opened("mod.a", "single", "mod.b"));
}

#[test]
fn test_java_base_unqualified_exports_table_sorted_and_sound() {
    use super::{JAVA_BASE_UNQUALIFIED_EXPORTS, is_java_base_unqualified_export};

    assert!(
        JAVA_BASE_UNQUALIFIED_EXPORTS
            .windows(2)
            .all(|pair| matches!(pair, [a, b] if a < b)),
        "JAVA_BASE_UNQUALIFIED_EXPORTS must be strictly sorted for binary_search"
    );
    assert!(is_java_base_unqualified_export("java/lang"));
    assert!(is_java_base_unqualified_export("java.util"));
    assert!(!is_java_base_unqualified_export(
        "java/lang/foreign/snippets"
    ));
    assert!(!is_java_base_unqualified_export("jdk/internal/misc"));
    assert!(!is_java_base_unqualified_export("sun/misc"));
}

#[tokio::test]
async fn test_lazy_system_module_resolution_access_and_parity() -> Result<()> {
    use super::JAVA_BASE_UNQUALIFIED_EXPORTS;

    let (java_home, java_version, _) =
        ristretto_classloader::runtime::default_class_loader().await?;
    let major: u16 = java_version
        .split('.')
        .next()
        .unwrap_or("0")
        .parse()
        .unwrap_or(0);
    if major <= 8 {
        return Ok(());
    }
    let config = ConfigurationBuilder::new().build()?;
    let system = ModuleSystem::new(&config, &java_home, major).await?;
    assert!(system.is_standard_system_only());
    assert_eq!(
        system.check_access(None, Some("java.base"), "java/lang/String"),
        AccessCheckResult::Allowed
    );
    // Internal package access must still be denied (materializing configuration on demand).
    assert_eq!(
        system.check_access(None, Some("java.base"), "jdk/internal/misc/Unsafe"),
        AccessCheckResult::NotExported
    );
    assert!(system.is_resolved_materialized());
    // Deep reflection on non-open java.base package must be denied.
    assert_eq!(
        system.check_reflection_access(None, Some("java.base"), "java/lang/String"),
        AccessCheckResult::NotOpened
    );

    // Every java.base package listed in JAVA_BASE_UNQUALIFIED_EXPORTS that exists in this JDK
    // must indeed be unconditionally exported by java.base.
    let resolved = system.resolved_configuration();
    if let Some(java_base) = resolved.get("java.base") {
        let desc = java_base.descriptor();
        for &pkg in JAVA_BASE_UNQUALIFIED_EXPORTS {
            let dot_pkg = pkg.replace('/', ".");
            if desc.packages.contains(pkg) || desc.packages.contains(&dot_pkg) {
                assert!(
                    resolved.exports("java.base", pkg, ALL_UNNAMED),
                    "expected java.base to unqualified-export {pkg}"
                );
            }
        }
    }
    Ok(())
}
