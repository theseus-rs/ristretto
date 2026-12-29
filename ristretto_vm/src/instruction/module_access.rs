//! Module access checking utilities for bytecode instructions.
//!
//! This module provides helper functions to enforce JPMS module boundaries
//! when accessing classes, fields, and methods.
//!
//! # JPMS Access Rules
//!
//! For a class in module A to access a public type in module B:
//! 1. Module A must read module B (`requires` or implicitly via `java.base`)
//! 2. Module B must export the package containing the type to module A (or unqualified)
//!
//! For deep reflection (accessing private members):
//! 1. All of the above
//! 2. Module B must open the package to module A (or be an open module)
//!
//! # Special Cases
//!
//! - **Unnamed module**: Code on the classpath is in the unnamed module, which can read
//!   all named modules and can access any exported package.
//! - **Same module**: Access within the same module is always allowed.
//! - **`java.base`**: All named modules implicitly read `java.base`.

use super::method_resolver::is_magic_accessor;
use crate::Result;
use crate::frame::Frame;
use crate::module_system::AccessCheckResult;
use ristretto_classfile::JAVA_9;
use ristretto_classloader::Class;
use std::sync::Arc;

/// Checks if access from the current frame's class to a target class is allowed.
///
/// This implements JPMS access checking at the bytecode instruction level.
/// For access to be allowed:
/// - The source module must read the target module
/// - The target module must export the package containing the class
///
/// # Arguments
///
/// * `frame` - The current execution frame
/// * `target_class` - The class being accessed
///
/// # Errors
///
/// Returns an `IllegalAccessError` if module access is denied.
#[inline]
pub(crate) fn check_class_access(frame: &Frame, target_class: &Arc<Class>) -> Result<()> {
    let source_class = frame.class();

    if is_magic_accessor(source_class) {
        return Ok(());
    }

    // Unwrap array classes to their innermost non-array element class (primitive arrays are always accessible)
    let target_class = if target_class.is_array() {
        let Some(base) = target_class.array_base_class() else {
            return Ok(());
        };
        base
    } else {
        target_class
    };

    // Primitive types and same class always have access
    if target_class.is_primitive() || Arc::ptr_eq(source_class, target_class) {
        return Ok(());
    }

    // Get module names (None = unnamed module)
    let source_module = source_class.module_name().ok().flatten();
    let target_module = target_class.module_name().ok().flatten();

    // Same module always has access
    if source_module == target_module {
        return Ok(());
    }

    // Get VM for version and access checking
    let thread = frame.thread()?;
    let vm = thread.vm()?;
    if !should_enforce_access(vm.java_major_version()) {
        return Ok(());
    }

    vm.module_system().require_access(
        source_module.as_deref(),
        target_module.as_deref(),
        target_class.name(),
    )
}

/// Checks if reflective access from the current frame's class to a target class is allowed.
///
/// This is used for deep reflection (accessing non-public members).
/// For reflection access to be allowed:
/// - The source module must read the target module
/// - The target module must open the package containing the class
///
/// # Arguments
///
/// * `frame` - The current execution frame
/// * `target_class` - The class being reflectively accessed
///
/// # Errors
///
/// Returns an `InaccessibleObjectException` if reflection access is denied.
#[inline]
pub(crate) fn check_reflection_access(frame: &Frame, target_class: &Arc<Class>) -> Result<()> {
    let source_class = frame.class();

    // Unwrap array classes to their innermost non-array element class
    let target_class = if target_class.is_array() {
        let Some(base) = target_class.array_base_class() else {
            return Ok(());
        };
        base
    } else {
        target_class
    };

    // Primitive types and same class always have access
    if target_class.is_primitive() || Arc::ptr_eq(source_class, target_class) {
        return Ok(());
    }

    // Get module names (None = unnamed module)
    let source_module = source_class.module_name().ok().flatten();
    let target_module = target_class.module_name().ok().flatten();

    // Same module always has access
    if source_module == target_module {
        return Ok(());
    }

    // Get VM for version and access checking
    let thread = frame.thread()?;
    let vm = thread.vm()?;
    if !should_enforce_access(vm.java_major_version()) {
        return Ok(());
    }

    vm.module_system().require_reflection_access(
        source_module.as_deref(),
        target_module.as_deref(),
        target_class.name(),
    )
}

/// Checks module access for a class by name.
///
/// This is used when we don't have the target class loaded yet (e.g., during class loading).
///
/// # Arguments
///
/// * `frame` - The current execution frame
/// * `target_class_name` - The name of the class being accessed (internal format)
/// * `target_module` - The module containing the target class, if known
///
/// # Errors
///
/// Returns an `IllegalAccessError` if module access is denied.
#[inline]
pub(crate) fn check_class_access_by_name(
    frame: &Frame,
    target_class_name: &str,
    target_module: Option<&str>,
) -> Result<()> {
    let source_class = frame.class();
    if is_magic_accessor(source_class) {
        return Ok(());
    }
    let source_module = source_class.module_name().ok().flatten();

    // Same module always has access
    if source_module.as_deref() == target_module {
        return Ok(());
    }

    // Get VM for version and access checking
    let thread = frame.thread()?;
    let vm = thread.vm()?;
    if !should_enforce_access(vm.java_major_version()) {
        return Ok(());
    }

    vm.module_system()
        .require_access(source_module.as_deref(), target_module, target_class_name)
}

/// Checks module reflection access for a class by name.
///
/// # Arguments
///
/// * `frame` - The current execution frame
/// * `target_class_name` - The name of the class being accessed (internal format)
/// * `target_module` - The module containing the target class, if known
///
/// # Errors
///
/// Returns an `InaccessibleObjectException` if reflection access is denied.
#[inline]
pub(crate) fn check_reflection_access_by_name(
    frame: &Frame,
    target_class_name: &str,
    target_module: Option<&str>,
) -> Result<()> {
    let source_class = frame.class();
    let source_module = source_class.module_name().ok().flatten();

    // Same module always has access
    if source_module.as_deref() == target_module {
        return Ok(());
    }

    // Get VM for version and access checking
    let thread = frame.thread()?;
    let vm = thread.vm()?;
    if !should_enforce_access(vm.java_major_version()) {
        return Ok(());
    }

    vm.module_system().require_reflection_access(
        source_module.as_deref(),
        target_module,
        target_class_name,
    )
}

/// Converts an access check result to an appropriate error.
///
/// # Arguments
///
/// * `result` - The access check result
/// * `source_module` - The module requesting access
/// * `target_module` - The module being accessed
/// * `target_class` - The class being accessed
///
/// # Returns
///
/// An appropriate error for the access denial.
#[must_use]
pub fn access_denied_error(
    result: AccessCheckResult,
    source_module: Option<&str>,
    target_module: Option<&str>,
    target_class: &str,
) -> crate::Error {
    use crate::JavaError::{IllegalAccessError, InaccessibleObjectException};
    use crate::module_system::{ALL_UNNAMED, ModuleSystem};

    let from = source_module.unwrap_or(ALL_UNNAMED);
    let to = target_module.unwrap_or(ALL_UNNAMED);
    let error_msg = ModuleSystem::illegal_access_error(from, to, target_class, result);

    match result {
        AccessCheckResult::NotOpened => InaccessibleObjectException(error_msg).into(),
        _ => IllegalAccessError(error_msg).into(),
    }
}

/// Determines whether JPMS access enforcement applies for the given Java major version.
///
/// Java 8 and earlier do not have JPMS; Java 9+ enforces strong encapsulation across all modules.
#[inline]
const fn should_enforce_access(java_major_version: u16) -> bool {
    java_major_version >= JAVA_9.java()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module_system::ALL_UNNAMED;

    #[tokio::test]
    async fn test_check_class_access_same_class() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let class = frame.class().clone();
        // Same class access should always be allowed
        check_class_access(&frame, &class)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_reflection_access_same_class() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let class = frame.class().clone();
        // Same class reflection should always be allowed
        check_reflection_access(&frame, &class)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_class_access_java_lang_object() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let object_class = thread.class("java/lang/Object").await?;
        // Access to java.lang.Object should be allowed (exported from java.base)
        check_class_access(&frame, &object_class)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_reflection_access_java_lang_object_denied_when_unopened() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let object_class = thread.class("java/lang/Object").await?;
        // java.base exports java.lang but does not open it to unnamed modules
        let result = check_reflection_access(&frame, &object_class);
        assert!(result.is_err());
        let error_str = format!("{result:?}");
        assert!(error_str.contains("InaccessibleObjectException"));
        Ok(())
    }

    #[tokio::test]
    async fn test_check_class_access_by_name_same_module() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        // Same module (both unnamed) should be allowed
        check_class_access_by_name(&frame, "com/example/MyClass", None)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_reflection_access_by_name_same_module() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        // Same module (both unnamed) should be allowed
        check_reflection_access_by_name(&frame, "com/example/MyClass", None)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_class_access_to_system_module() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let string_class = thread.class("java/lang/String").await?;
        // Access to java.lang.String should be allowed (system module, exported)
        check_class_access(&frame, &string_class)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_class_access_multiple_system_classes() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;

        // Test various system classes
        let classes = ["java/lang/Integer", "java/util/ArrayList", "java/io/File"];

        for class_name in &classes {
            let class = thread.class(class_name).await?;
            check_class_access(&frame, &class)?;
        }
        Ok(())
    }

    #[test]
    fn test_should_enforce_access_by_java_version() {
        assert!(!should_enforce_access(8));
        assert!(should_enforce_access(9));
        assert!(should_enforce_access(11));
        assert!(should_enforce_access(17));
        assert!(should_enforce_access(21));
        assert!(should_enforce_access(25));
    }

    #[test]
    fn test_access_denied_error_not_readable() {
        let error = access_denied_error(
            AccessCheckResult::NotReadable,
            Some("my.app"),
            Some("other.app"),
            "other/internal/Secret",
        );
        let error_str = format!("{error:?}");
        assert!(error_str.contains("IllegalAccessError"));
    }

    #[test]
    fn test_access_denied_error_not_exported() {
        let error = access_denied_error(
            AccessCheckResult::NotExported,
            Some("my.app"),
            Some("other.app"),
            "other/internal/Secret",
        );
        let error_str = format!("{error:?}");
        assert!(error_str.contains("IllegalAccessError"));
    }

    #[test]
    fn test_access_denied_error_not_opened() {
        let error = access_denied_error(
            AccessCheckResult::NotOpened,
            Some("my.app"),
            Some("other.app"),
            "other/internal/Secret",
        );
        let error_str = format!("{error:?}");
        assert!(error_str.contains("InaccessibleObjectException"));
    }

    #[test]
    fn test_access_denied_error_unnamed_module() {
        let error = access_denied_error(
            AccessCheckResult::NotExported,
            None,
            Some("java.base"),
            "java/lang/internal/Secret",
        );
        let error_str = format!("{error:?}");
        assert!(error_str.contains("unnamed module") || error_str.contains(ALL_UNNAMED));
    }

    #[tokio::test]
    async fn test_check_class_access_unnamed_to_unexported_system_internal_denied() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let unsafe_class = thread.class("jdk/internal/misc/Unsafe").await?;
        let result = check_class_access(&frame, &unsafe_class);
        assert!(result.is_err());
        let error_str = format!("{result:?}");
        assert!(error_str.contains("IllegalAccessError"));
        assert!(error_str.contains("jdk.internal.misc"));
        Ok(())
    }

    #[tokio::test]
    async fn test_check_class_access_unnamed_to_unexported_with_add_exports_allowed() -> Result<()>
    {
        use crate::configuration::{ConfigurationBuilder, ModuleExport};
        use crate::{Thread, VM};

        let config = ConfigurationBuilder::new()
            .add_export(ModuleExport::new(
                "java.base",
                "jdk.internal.misc",
                ALL_UNNAMED,
            ))
            .build()?;
        let vm = VM::new(config).await?;
        let thread = Thread::new(&Arc::downgrade(&vm), 1);
        let caller = thread.class("java/lang/Object").await?;
        let mut constants = ristretto_classfile::ConstantPool::default();
        let this_class = constants.add_class("UnnamedCaller")?;
        let super_class = constants.add_class("java/lang/Object")?;
        let unnamed_class = Class::from(
            None,
            ristretto_classfile::ClassFile {
                access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
                this_class,
                super_class,
                constant_pool: constants,
                ..Default::default()
            },
        )?;
        let method = caller.try_get_method("<init>", "()V")?;
        let frame = Frame::new(&Arc::downgrade(&thread), &unnamed_class, &method);
        let unsafe_class = thread.class("jdk/internal/misc/Unsafe").await?;
        check_class_access(&frame, &unsafe_class)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_class_access_array_inherits_element_module() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let unsafe_array = thread.class("[Ljdk/internal/misc/Unsafe;").await?;
        assert!(check_class_access(&frame, &unsafe_array).is_err());
        let primitive_array = thread.class("[I").await?;
        check_class_access(&frame, &primitive_array)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_class_access_named_to_unnamed_requires_reads() -> Result<()> {
        let (vm, thread, _frame) = crate::test::frame().await?;
        let object_class = thread.class("java/lang/Object").await?;
        let method = object_class.try_get_method("<init>", "()V")?;

        let mut constants_named = ristretto_classfile::ConstantPool::default();
        let this_named = constants_named.add_class("app/NamedCaller")?;
        let super_named = constants_named.add_class("java/lang/Object")?;
        let named_class = Class::from(
            None,
            ristretto_classfile::ClassFile {
                access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
                this_class: this_named,
                super_class: super_named,
                constant_pool: constants_named,
                ..Default::default()
            },
        )?;
        named_class.set_module_name(Some("app.mod".to_string()))?;

        let mut constants_unnamed = ristretto_classfile::ConstantPool::default();
        let this_unnamed = constants_unnamed.add_class("cp/UnnamedTarget")?;
        let super_unnamed = constants_unnamed.add_class("java/lang/Object")?;
        let unnamed_target = Class::from(
            None,
            ristretto_classfile::ClassFile {
                access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
                this_class: this_unnamed,
                super_class: super_unnamed,
                constant_pool: constants_unnamed,
                ..Default::default()
            },
        )?;

        let frame = Frame::new(&Arc::downgrade(&thread), &named_class, &method);
        let denied = check_class_access(&frame, &unnamed_target);
        assert!(denied.is_err());
        assert!(format!("{denied:?}").contains("does not read unnamed module"));

        vm.module_system().add_read("app.mod", ALL_UNNAMED);
        check_class_access(&frame, &unnamed_target)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_check_reflection_access_arrays_and_enforcement() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let primitive_array = thread.class("[I").await?;
        check_reflection_access(&frame, &primitive_array)?;
        let string_array = thread.class("[Ljava/lang/String;").await?;
        assert!(check_reflection_access(&frame, &string_array).is_err());
        let unsafe_array = thread.class("[Ljdk/internal/misc/Unsafe;").await?;
        assert!(check_reflection_access(&frame, &unsafe_array).is_err());
        check_reflection_access(&frame, frame.class())?;

        // Exercise check_class_access_by_name and check_reflection_access_by_name across modules
        check_class_access_by_name(&frame, "java/lang/String", Some("java.base"))?;
        assert!(
            check_class_access_by_name(&frame, "jdk/internal/misc/Unsafe", Some("java.base"))
                .is_err()
        );
        assert!(
            check_reflection_access_by_name(&frame, "java/lang/Object", Some("java.base")).is_err()
        );
        Ok(())
    }
}
