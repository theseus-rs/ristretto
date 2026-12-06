use super::LookupModeFlags;
use crate::java::lang::class::get_class_no_init;
use ristretto_classfile::{FieldAccessFlags, FieldType, MethodAccessFlags};
use ristretto_classloader::{Class, Value};
use ristretto_types::JavaError::LinkageError;
use ristretto_types::method_resolution::are_nestmates;
use ristretto_types::{Result, Thread, VM};
use std::sync::Arc;

pub(super) async fn check_type_aliases<T: Thread + 'static>(
    thread: &T,
    defc: &Arc<Class>,
    mirrors: &[Value],
    kind: &str,
) -> Result<()> {
    let loader = thread.vm()?.class_loader().read().await.clone();
    let defc_loader = defc.class_loader()?;
    for mirror in mirrors {
        if mirror.is_null() {
            continue;
        }
        let mut element = get_class_no_init(thread, mirror).await?;
        while element.is_array() {
            if let Some(base) = element.array_base_class() {
                element = base.clone();
                break;
            }
            let Some(component) = loader.array_component_class(&element).await? else {
                break;
            };
            element = component;
        }
        if element.is_primitive() || element.is_hidden() {
            continue;
        }
        if let (Some(elem_loader), Some(target_loader)) = (element.class_loader()?, &defc_loader)
            && Arc::ptr_eq(&elem_loader, target_loader)
        {
            continue;
        }
        let visible = thread
            .load_referenced_class(defc, element.java_name())
            .await
            .is_ok_and(|loaded| Arc::ptr_eq(&loaded, &element));
        if !visible {
            return Err(LinkageError(format!(
                "bad {kind} type alias: class {} not visible from class {}",
                element.name(),
                defc.name()
            ))
            .into());
        }
    }
    Ok(())
}

pub(super) fn constrain_descriptor_types<'a>(
    caller: Option<&Arc<Class>>,
    declaring: &Arc<Class>,
    lookup_mode_flags: LookupModeFlags,
    types: impl IntoIterator<Item = &'a FieldType>,
) -> Result<()> {
    if let Some(caller) = caller
        && !lookup_mode_flags.contains(LookupModeFlags::TRUSTED)
        && let (Some(source), Some(target)) = (caller.class_loader()?, declaring.class_loader()?)
        && !Arc::ptr_eq(&source, &target)
    {
        for ty in types {
            let mut component = ty;
            while let FieldType::Array(inner) = component {
                component = inner;
            }
            if let FieldType::Object(name) = component {
                source.constrain(&target, name)?;
            }
        }
    }
    Ok(())
}

/// Returns true if `caller` is permitted to access a method of `declaring` with the given access
/// flags.
///
/// # Errors
/// Returns an error if access flags cannot be evaluated.
///
/// # References
///
/// - [JLS §6.6](https://docs.oracle.com/javase/specs/jls/se25/html/jls-6.html#jls-6.6)
pub async fn check_method_access<T: Thread>(
    thread: &T,
    caller: Option<&Arc<Class>>,
    declaring: &Arc<Class>,
    method_access_flags: MethodAccessFlags,
    lookup_mode_flags: LookupModeFlags,
) -> Result<bool> {
    if lookup_mode_flags.contains(LookupModeFlags::TRUSTED) {
        return Ok(true);
    }

    // 1. PUBLIC: accessible everywhere
    if method_access_flags.contains(MethodAccessFlags::PUBLIC) {
        return Ok(true);
    }

    let Some(caller) = caller else {
        return Ok(false);
    };

    // 2. PRIVATE: accessible only from the same class or nestmates (Java 11+)
    if method_access_flags.contains(MethodAccessFlags::PRIVATE) {
        if Arc::ptr_eq(caller, declaring) {
            return Ok(true);
        }
        // Check nestmate access (Java 11+ feature)
        if lookup_mode_flags.contains(LookupModeFlags::PRIVATE)
            && are_nestmates(thread, caller, declaring).await?
        {
            return Ok(true);
        }
        return Ok(false);
    }

    // 3. PROTECTED: accessible to subclasses (and package; Java's rules)
    if method_access_flags.contains(MethodAccessFlags::PROTECTED) {
        if caller.same_runtime_package(declaring)? || caller.is_subclass_of(declaring)? {
            return Ok(true);
        }
        return Ok(false);
    }

    // 4. PACKAGE-PRIVATE (default): accessible to same-package classes only
    // If not public/private/protected, then it's package-private
    if caller.same_runtime_package(declaring)? {
        return Ok(true);
    }

    // Not accessible
    Ok(false)
}

/// Returns true if `caller` is permitted to access a field of `declaring` with the given access
/// flags.
///
/// # Errors
/// Returns an error if access flags cannot be evaluated.
///
/// # References
///
/// - [JLS §6.6](https://docs.oracle.com/javase/specs/jls/se25/html/jls-6.html#jls-6.6)
pub async fn check_field_access<T: Thread>(
    thread: &T,
    caller: Option<Arc<Class>>,
    declaring: &Arc<Class>,
    field_access_flags: FieldAccessFlags,
    lookup_mode_flags: LookupModeFlags,
) -> Result<bool> {
    if lookup_mode_flags.contains(LookupModeFlags::TRUSTED) {
        return Ok(true);
    }

    // 1. PUBLIC: accessible everywhere
    if field_access_flags.contains(FieldAccessFlags::PUBLIC) {
        return Ok(true);
    }

    let Some(caller) = &caller else {
        return Ok(false);
    };

    // 2. PRIVATE: accessible only from the same class or nestmates (Java 11+)
    if field_access_flags.contains(FieldAccessFlags::PRIVATE) {
        if Arc::ptr_eq(caller, declaring) {
            return Ok(true);
        }
        // Check nestmate access (Java 11+ feature)
        if lookup_mode_flags.contains(LookupModeFlags::PRIVATE)
            && are_nestmates(thread, caller, declaring).await?
        {
            return Ok(true);
        }
        return Ok(false);
    }

    // 3. PROTECTED: accessible to subclasses (and package; Java's rules)
    if field_access_flags.contains(FieldAccessFlags::PROTECTED) {
        if caller.same_runtime_package(declaring)? || caller.is_subclass_of(declaring)? {
            return Ok(true);
        }
        return Ok(false);
    }

    // 4. PACKAGE-PRIVATE (default): accessible to same-package classes only
    // If not public/private/protected, then it's package-private
    if caller.same_runtime_package(declaring)? {
        return Ok(true);
    }

    // Not accessible
    Ok(false)
}
