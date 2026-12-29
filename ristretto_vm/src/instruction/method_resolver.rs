//! Method resolution with JPMS access checking.
//!
//! This module provides unified method resolution that enforces JPMS access rules at resolution
//! time, not at each invocation. This is compliant with the JVM specification where access checks
//! happen during symbolic resolution of constant pool method refs.
//!
//! # Architecture
//!
//! All invoke instructions (`invokestatic`, `invokevirtual`, `invokespecial`, `invokeinterface`)
//! use a shared resolution path that:
//!
//! ```text
//! ┌────────────────┐     ┌──────────────────────┐     ┌─────────────────┐
//! │  invoke*       │────▶│ resolve_method_ref() │────▶│ MethodRefCache  │
//! │  instruction   │     │   (unified)          │     │   (cached)      │
//! └────────────────┘     └────────┬─────────────┘     └─────────────────┘
//!                                 │
//!                                 ▼ (cache miss)
//!                        ┌──────────────────────┐
//!                        │ 1. Load class        │
//!                        │ 2. JPMS check        │
//!                        │ 3. Member access     │
//!                        │ 4. Method lookup     │
//!                        │ 5. Cache result      │
//!                        └──────────────────────┘
//! ```
//!
//! # JPMS Access Check Order
//!
//! When resolving a method reference:
//! 1. Resolve the declaring class (class loading)
//! 2. **JPMS gate**: Check that caller module reads target module
//! 3. **JPMS gate**: Check that target module exports the package
//! 4. Java member access check (public/protected/package/private)
//! 5. Method lookup in class hierarchy
//! 6. Cache the resolved method

use crate::Result;
use crate::Thread;
use crate::frame::Frame;
use crate::java_object::JavaObject;
use crate::method_ref_cache::{InvokeKind, MethodRefError, MethodRefErrorKind, ResolvedMethodRef};
use crate::module_system::{ALL_UNNAMED, AccessCheckResult, ModuleSystem};
use ristretto_classfile::{ClassAccessFlags, Constant, FieldType, JavaStr, MethodAccessFlags};
use ristretto_classloader::{Class, Method, ResolvedMethod};
use std::sync::Arc;

/// Resolves a method reference from the constant pool with JPMS access checking and caching.
///
/// This is the unified entry point for all invoke instruction resolution. It:
/// 1. Checks the method ref cache for a previously resolved method
/// 2. On cache miss, performs full resolution with JPMS access checks
/// 3. Shares the successfully resolved record with future invocations
///
/// # Arguments
///
/// * `frame` - The current execution frame
/// * `method_index` - Constant pool index of the method reference
/// * `invoke_kind` - The type of invocation (static, virtual, special, interface)
///
/// # Returns
///
/// An `Arc<ResolvedMethodRef>` containing the resolved method and declaring class.
///
/// # Errors
///
/// Returns an error if:
/// - JPMS access is denied (`IllegalAccessError`)
/// - The method is not found (`NoSuchMethodError`)
/// - Class/interface mismatch (`IncompatibleClassChangeError`)
pub async fn resolve_method_ref(
    frame: &Frame,
    method_index: u16,
    invoke_kind: InvokeKind,
) -> Result<Arc<ResolvedMethodRef>> {
    let thread = frame.thread()?;
    resolve_method_ref_for_class_file(
        &thread,
        frame.class(),
        frame.method_class_file(),
        method_index,
        invoke_kind,
    )
    .await
}

/// Resolves a method reference on behalf of `caller_class` using its current class file.
pub async fn resolve_method_ref_for_class(
    thread: &Arc<Thread>,
    caller_class: &Arc<Class>,
    method_index: u16,
    invoke_kind: InvokeKind,
) -> Result<Arc<ResolvedMethodRef>> {
    if caller_class.redefinition_version() == 0 {
        resolve_method_ref_for_class_file(thread, caller_class, None, method_index, invoke_kind)
            .await
    } else {
        let cf = caller_class.current_class_file();
        resolve_method_ref_for_class_file(
            thread,
            caller_class,
            Some(&cf),
            method_index,
            invoke_kind,
        )
        .await
    }
}

/// Resolves a method reference on behalf of `caller_class` against an explicit `ClassFile`
/// version (shared by interpreter frames and fast JIT compiled owners).
pub async fn resolve_method_ref_for_class_file(
    thread: &Arc<Thread>,
    caller_class: &Arc<Class>,
    class_file: Option<&Arc<ristretto_classfile::ClassFile<'static>>>,
    method_index: u16,
    invoke_kind: InvokeKind,
) -> Result<Arc<ResolvedMethodRef>> {
    let vm = thread.vm()?;
    let refs = vm
        .method_ref_cache()
        .for_class_file(caller_class, class_file);
    let Some(entry) = refs.get(method_index) else {
        return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(method_index).into());
    };
    if let Some(resolved) = entry.get(invoke_kind) {
        return Ok(resolved.clone());
    }

    // Cache miss; perform resolution
    let constant_pool =
        class_file.map_or_else(|| caller_class.constant_pool(), |cf| &cf.constant_pool);
    let constant = constant_pool.try_get(method_index)?;

    // Parse the constant pool entry
    let (class_index, name_and_type_index, is_interface_method) = match constant {
        Constant::MethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index, false),
        Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index, true),
        _ => {
            return Err(
                ristretto_classfile::Error::InvalidConstantPoolIndexType(method_index).into(),
            );
        }
    };

    // Get class name, load and check class accessibility (JVMS §5.4.3.1 / §5.4.4)
    let class_name = constant_pool.try_get_class(class_index)?;
    let target_class = resolve_symbolic_class(thread, caller_class, class_name).await?;
    let class_name = class_name.to_str_lossy();

    // Validate class vs interface for the invoke kind
    validate_class_kind(&target_class, invoke_kind, is_interface_method, &class_name)?;
    // Get method name and descriptor
    let (name_index, descriptor_index) =
        constant_pool.try_get_name_and_type(name_and_type_index)?;
    let method_name = constant_pool.try_get_utf8(*name_index)?;
    let method_name = method_name.to_str_lossy();
    let method_descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
    let method_descriptor = method_descriptor.to_str_lossy();

    let vm = thread.vm()?;
    let registry = vm.method_registry();
    let ResolvedMethod {
        declaring_class: resolved_class,
        method,
    } = resolve_symbolic_method(&target_class, &method_name, &method_descriptor, registry)?;

    // Check member accessibility (JVMS §5.4.4)
    check_method_access(
        thread,
        caller_class,
        &target_class,
        &resolved_class,
        &method,
    )
    .await?;

    // Validate method properties for the invoke kind
    validate_method_for_invoke(&method, &method_name, &method_descriptor, invoke_kind)?;

    // Enforce JVMS §5.4.3.3 / §5.3.4 loading constraints between caller and declaring loaders
    // for all reference types in the method descriptor.
    enforce_method_loading_constraints(caller_class, &resolved_class, &method)?;

    // Cache the successful resolution
    // For polymorphic methods, we must use the call site descriptor from the constant pool, not the
    // method's declared descriptor, as each call site may have a different signature.
    let intrinsic = registry.bind(resolved_class.name(), &method)?;
    let mut resolved_ref = ResolvedMethodRef::new(
        target_class,
        resolved_class,
        method,
        invoke_kind,
        &method_descriptor,
        intrinsic,
    );
    if invoke_kind == InvokeKind::Virtual && resolved_ref.is_polymorphic {
        match (
            resolved_ref.declaring_class.name(),
            resolved_ref.method.name(),
        ) {
            ("java/lang/invoke/VarHandle", _) => {
                resolved_ref.call_site_signature = Some(
                    super::resolve_call_site_signature(thread, caller_class, &method_descriptor)
                        .await?,
                );
            }
            ("java/lang/invoke/MethodHandle", "invoke" | "invokeExact") => {
                let site_type =
                    super::get_method_type(thread, caller_class, &method_descriptor).await?;
                resolved_ref.call_site_type =
                    Some(ristretto_classloader::ClassHeapValue::from_value(
                        caller_class.is_unloadable(),
                        site_type,
                    ));
            }
            _ => {}
        }
    }
    Ok(entry.store(Arc::new(resolved_ref)))
}

/// Resolve a class or interface member, including VM-provided method-handle holder entries.
pub(super) fn resolve_symbolic_method(
    class: &Arc<Class>,
    name: &str,
    descriptor: &str,
    registry: &crate::intrinsic_methods::MethodRegistry,
) -> Result<ResolvedMethod> {
    match class.resolve_method(name, descriptor) {
        Ok(target) => Ok(target),
        Err(_)
            if is_holder_class_for_resolution(class.name())
                && registry.method(class.name(), name, descriptor).is_some() =>
        {
            Ok(ResolvedMethod {
                declaring_class: class.clone(),
                method: create_synthetic_intrinsic_method(class.name(), name, descriptor)?,
            })
        }
        Err(error) => Err(error.into()),
    }
}

/// Validates that the class kind matches the invoke kind.
fn validate_class_kind(
    target_class: &Arc<Class>,
    invoke_kind: InvokeKind,
    is_interface_method: bool,
    class_name: &str,
) -> Result<()> {
    use crate::JavaError::IncompatibleClassChangeError;

    match invoke_kind {
        InvokeKind::Static => {
            // invokestatic with InterfaceMethodRef requires interface
            if is_interface_method && !target_class.is_interface() {
                return Err(IncompatibleClassChangeError(
                    ["Expected interface, found class: ", class_name].concat(),
                )
                .into());
            }
            // invokestatic with MethodRef requires non-interface
            if !is_interface_method && target_class.is_interface() {
                return Err(IncompatibleClassChangeError(
                    ["Expected class, found interface: ", class_name].concat(),
                )
                .into());
            }
        }
        InvokeKind::Interface => {
            if !is_interface_method || !target_class.is_interface() {
                return Err(IncompatibleClassChangeError(
                    [class_name, " is not an interface"].concat(),
                )
                .into());
            }
        }
        InvokeKind::Virtual => {
            if is_interface_method || target_class.is_interface() {
                return Err(IncompatibleClassChangeError(
                    ["Expected class method reference: ", class_name].concat(),
                )
                .into());
            }
        }
        InvokeKind::Special => {
            if is_interface_method != target_class.is_interface() {
                return Err(IncompatibleClassChangeError(
                    ["Class/interface method reference mismatch: ", class_name].concat(),
                )
                .into());
            }
        }
    }

    Ok(())
}

/// Enforces JVMS §5.3.4 / §5.4.3.3 loading constraints between `caller` and `declaring`
/// class loaders for every reference type appearing in `method`'s descriptor.
fn enforce_method_loading_constraints(
    caller: &Arc<Class>,
    declaring: &Arc<Class>,
    method: &Method,
) -> Result<()> {
    caller.constrain_method_signature(declaring, method)?;
    Ok(())
}

/// Validates that the method has appropriate properties for the invoke kind.
fn validate_method_for_invoke(
    method: &Method,
    method_name: &str,
    method_descriptor: &str,
    invoke_kind: InvokeKind,
) -> Result<()> {
    use crate::JavaError::IncompatibleClassChangeError;

    match invoke_kind {
        InvokeKind::Static => {
            if !method.is_static() {
                return Err(IncompatibleClassChangeError(
                    ["Method ", method_name, method_descriptor, " is not static"].concat(),
                )
                .into());
            }
        }
        InvokeKind::Virtual | InvokeKind::Interface | InvokeKind::Special => {
            if method.is_static() {
                return Err(IncompatibleClassChangeError(
                    ["Method ", method_name, method_descriptor, " is static"].concat(),
                )
                .into());
            }
        }
    }

    Ok(())
}

/// Resolves a symbolic class or interface reference per JVMS §5.4.3.1 and §5.4.4.
///
/// Maps class-loading failures (`ClassNotFoundException` / `ClassNotFound`) to
/// `NoClassDefFoundError` with the original `ClassNotFoundException` as cause, and
/// checks class and module accessibility (unwrapping array types to their base element).
pub(crate) async fn resolve_symbolic_class(
    thread: &Thread,
    caller: &Arc<Class>,
    name: &JavaStr,
) -> Result<Arc<Class>> {
    let cause = match thread.load_referenced_class(caller, name).await {
        Ok(class) => {
            check_class_access(thread, caller, &class).await?;
            return Ok(class);
        }
        Err(crate::Error::ClassLoaderError(ristretto_classloader::Error::ClassNotFound(
            message,
        ))) => {
            if matches!(
                name.as_bytes(),
                b"java/lang/NoClassDefFoundError" | b"java/lang/ClassNotFoundException"
            ) {
                return Err(crate::JavaError::NoClassDefFoundError(message).into());
            }
            super::convert_error_to_throwable(
                thread,
                crate::JavaError::ClassNotFoundException(message).into(),
            )
            .await?
        }
        Err(error @ crate::Error::JavaError(crate::JavaError::ClassNotFoundException(_))) => {
            super::convert_error_to_throwable(thread, error).await?
        }
        Err(crate::Error::Throwable(cause)) => {
            let class = cause.as_object_ref()?.class().clone();
            if !is_class_not_found_exception(&class)? {
                return Err(crate::Error::Throwable(cause));
            }
            cause
        }
        Err(error) => return Err(error),
    };
    let error = thread
        .object(
            "java/lang/NoClassDefFoundError",
            "Ljava/lang/String;",
            &[name.to_object(thread).await?],
        )
        .await?;
    let error = thread
        .try_invoke(
            "java/lang/Throwable",
            "initCause(Ljava/lang/Throwable;)Ljava/lang/Throwable;",
            &[error, cause],
        )
        .await?;
    Err(crate::Error::Throwable(error))
}

fn is_class_not_found_exception(class: &Arc<Class>) -> Result<bool> {
    let mut current = Some(class.clone());
    while let Some(candidate) = current {
        if candidate.name() == "java/lang/ClassNotFoundException" {
            return Ok(true);
        }
        current = candidate.parent()?;
    }
    Ok(false)
}

#[inline]
pub(super) fn is_magic_accessor(class: &Arc<Class>) -> bool {
    class.is_magic_accessor()
}

/// Checks class and JPMS accessibility from `caller` to `target_class` per JVMS §5.4.4.
/// Array classes inherit the accessibility of their innermost element type.
pub(super) async fn check_class_access(
    thread: &Thread,
    caller: &Arc<Class>,
    target_class: &Arc<Class>,
) -> Result<()> {
    if is_magic_accessor(caller) {
        return Ok(());
    }
    let mut element = target_class.clone();
    while element.is_array() {
        element = thread.array_component_class(&element).await?;
    }
    if element.is_primitive() || Arc::ptr_eq(caller, &element) {
        return Ok(());
    }
    check_jpms_access_for_class(thread, caller, &element)?;
    if !element
        .class_file()
        .access_flags
        .contains(ClassAccessFlags::PUBLIC)
        && !caller.same_runtime_package(&element)?
    {
        return Err(crate::JavaError::IllegalAccessError(
            [caller.name(), " cannot access ", element.name()].concat(),
        )
        .into());
    }
    Ok(())
}

fn is_subclass_or_same(class: &Arc<Class>, parent: &Arc<Class>) -> Result<bool> {
    let mut current = Some(class.clone());
    while let Some(candidate) = current {
        if Arc::ptr_eq(&candidate, parent) {
            return Ok(true);
        }
        current = candidate.parent()?;
    }
    Ok(false)
}

/// Checks method member accessibility per JVMS §5.4.4.
async fn check_method_access(
    thread: &Thread,
    caller: &Arc<Class>,
    target_class: &Arc<Class>,
    declaring_class: &Arc<Class>,
    method: &Method,
) -> Result<()> {
    if is_magic_accessor(caller) {
        return Ok(());
    }
    let flags = method.access_flags();
    if Arc::ptr_eq(caller, declaring_class) || flags.contains(MethodAccessFlags::PUBLIC) {
        return Ok(());
    }
    // JLS §10.7 / JVMS §5.4.4: clone() on an array type is public.
    if target_class.is_array()
        && declaring_class.name() == "java/lang/Object"
        && method.name() == "clone"
        && method.descriptor() == "()Ljava/lang/Object;"
    {
        return Ok(());
    }
    if flags.contains(MethodAccessFlags::PRIVATE) {
        if ristretto_types::method_resolution::are_nestmates(thread, caller, declaring_class)
            .await?
        {
            return Ok(());
        }
    } else if caller.same_runtime_package(declaring_class)?
        || (flags.contains(MethodAccessFlags::PROTECTED)
            && is_subclass_or_same(caller, declaring_class)?
            && (method.is_static()
                || is_subclass_or_same(target_class, caller)?
                || is_subclass_or_same(caller, target_class)?))
    {
        return Ok(());
    }
    Err(crate::JavaError::IllegalAccessError(
        [
            caller.name(),
            " cannot access method ",
            declaring_class.name(),
            ".",
            method.name(),
            method.descriptor(),
        ]
        .concat(),
    )
    .into())
}

/// Checks JPMS access from the caller to the target class.
///
/// This implements the JPMS gate that must be passed before member access checks.
/// Access checking is skipped for same-class or same-module access.
///
/// # Errors
///
/// Returns `IllegalAccessError` if:
/// - The caller module does not read the target module
/// - The target module does not export the package containing the class
pub fn check_jpms_access(frame: &Frame, target_class: &Arc<Class>) -> Result<()> {
    let thread = frame.thread()?;
    check_jpms_access_for_class(&thread, frame.class(), target_class)
}

/// Checks JPMS access from `caller_class` to `target_class`.
pub(crate) fn check_jpms_access_for_class(
    thread: &Thread,
    caller_class: &Arc<Class>,
    target_class: &Arc<Class>,
) -> Result<()> {
    let vm = thread.vm()?;
    check_jpms_access_for_class_vm(&vm, caller_class, target_class)
}

/// Checks JPMS access from `caller_class` to `target_class` using an already-borrowed [`crate::VM`].
pub(crate) fn check_jpms_access_for_class_vm(
    vm: &crate::VM,
    caller_class: &Arc<Class>,
    target_class: &Arc<Class>,
) -> Result<()> {
    // Generated reflective accessors bypass normal access checks
    if is_magic_accessor(caller_class) {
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

    // Primitive types, same class, or same module (lock-free fast path for java.base) always have access.
    if target_class.is_primitive()
        || Arc::ptr_eq(caller_class, target_class)
        || caller_class.same_module(target_class)
    {
        return Ok(());
    }

    // Get module names without allocating Strings.
    let caller_module = caller_class.module_name_arc().ok().flatten();
    let target_module = target_class.module_name_arc().ok().flatten();

    if !should_enforce_jpms_access(vm.java_major_version()) {
        return Ok(());
    }

    // Perform combined static + dynamic JPMS check
    let result = vm.module_system().check_access(
        caller_module.as_deref(),
        target_module.as_deref(),
        target_class.name(),
    );

    if result.is_allowed() {
        return Ok(());
    }

    // Generate appropriate error
    let from = caller_module.as_deref().unwrap_or(ALL_UNNAMED);
    let to = target_module.as_deref().unwrap_or(ALL_UNNAMED);
    let error_msg = ModuleSystem::illegal_access_error(from, to, target_class.name(), result);

    Err(crate::JavaError::IllegalAccessError(error_msg).into())
}

/// Synchronously resolves an already-loaded, already-linked symbolic class reference when class
/// and JPMS access checks succeed without needing class loading, custom Java loaders,
/// `SecurityManager` callbacks, or error construction.
///
/// Returns `None` on any miss or failure so the caller falls back cleanly to async
/// [`resolve_symbolic_class`].
pub(crate) fn try_resolve_symbolic_class_sync(
    vm: &crate::VM,
    caller: &Arc<Class>,
    name: &JavaStr,
) -> Option<Arc<Class>> {
    if caller.java_name() == name && caller.is_linked() {
        return Some(caller.clone());
    }
    if matches!(
        name.as_bytes(),
        b"boolean"
            | b"byte"
            | b"char"
            | b"double"
            | b"float"
            | b"int"
            | b"long"
            | b"short"
            | b"void"
    ) {
        return None;
    }

    let target = match caller.class_loader().ok()? {
        Some(loader) => match loader.loader_type() {
            Some(
                ristretto_classloader::ClassLoaderType::Bootstrap
                | ristretto_classloader::ClassLoaderType::Platform,
            ) => loader.find_loaded_or_delegated_sync(name)?.ok()?,
            Some(ristretto_classloader::ClassLoaderType::System) => {
                if vm.has_active_security_manager_sync() {
                    return None;
                }
                loader.find_loaded_or_delegated_sync(name)?.ok()?
            }
            None => return None,
        },
        None => vm
            .try_read_class_loader()?
            .find_loaded_or_delegated_sync(name)?
            .ok()?,
    };

    if !target.is_linked() {
        return None;
    }

    // Synchronous class and JPMS access check matching `check_class_access`.
    if !is_magic_accessor(caller) {
        let element = if target.is_array() {
            let Some(base) = target.array_base_class() else {
                // Primitive array element is always accessible.
                return Some(target);
            };
            if !base.is_linked() {
                return None;
            }
            base
        } else {
            &target
        };
        if !element.is_primitive() && !Arc::ptr_eq(caller, element) {
            check_jpms_access_for_class_vm(vm, caller, element).ok()?;
            if !element
                .class_file()
                .access_flags
                .contains(ClassAccessFlags::PUBLIC)
                && !caller.same_runtime_package(element).ok()?
            {
                return None;
            }
        }
    }

    Some(target)
}

/// Synchronously resolves a constant-pool method reference when the referenced class is already
/// loaded/linked and access checks succeed without async nestmate or `MethodType` resolution.
///
/// Returns `None` on any miss or failure so the caller falls back cleanly to async
/// [`resolve_method_ref`].
pub(crate) fn try_resolve_method_ref_sync(
    vm: &crate::VM,
    caller: &Arc<Class>,
    class_file: &ristretto_classfile::ClassFile<'static>,
    entry: &crate::method_ref_cache::MethodRefEntry,
    method_index: u16,
    invoke_kind: InvokeKind,
) -> Option<Arc<ResolvedMethodRef>> {
    if let Some(resolved) = entry.get(invoke_kind) {
        return Some(resolved.clone());
    }
    let constant_pool = &class_file.constant_pool;
    let constant = constant_pool.get(method_index)?;
    let (class_index, name_and_type_index, is_interface_method) = match constant {
        Constant::MethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index, false),
        Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index, true),
        _ => return None,
    };

    let class_name_java = constant_pool.try_get_class(class_index).ok()?;
    let target_class = try_resolve_symbolic_class_sync(vm, caller, class_name_java)?;
    let class_name = class_name_java.to_str_lossy();
    validate_class_kind(&target_class, invoke_kind, is_interface_method, &class_name).ok()?;

    let (name_index, descriptor_index) = constant_pool
        .try_get_name_and_type(name_and_type_index)
        .ok()?;
    let method_name = constant_pool.try_get_utf8(*name_index).ok()?.to_str_lossy();
    let method_descriptor = constant_pool
        .try_get_utf8(*descriptor_index)
        .ok()?
        .to_str_lossy();

    let registry = vm.method_registry();
    let ResolvedMethod {
        declaring_class: resolved_class,
        method,
    } = resolve_symbolic_method(&target_class, &method_name, &method_descriptor, registry).ok()?;

    // Synchronous member access check matching `check_method_access` (private cross-class
    // nestmates and errors fall back to async).
    if !is_magic_accessor(caller) {
        let flags = method.access_flags();
        let allowed = Arc::ptr_eq(caller, &resolved_class)
            || flags.contains(MethodAccessFlags::PUBLIC)
            || (target_class.is_array()
                && resolved_class.name() == "java/lang/Object"
                && method.name() == "clone"
                && method.descriptor() == "()Ljava/lang/Object;")
            || (!flags.contains(MethodAccessFlags::PRIVATE)
                && (caller.same_runtime_package(&resolved_class).ok()?
                    || (flags.contains(MethodAccessFlags::PROTECTED)
                        && is_subclass_or_same(caller, &resolved_class).ok()?
                        && (method.is_static()
                            || is_subclass_or_same(&target_class, caller).ok()?
                            || is_subclass_or_same(caller, &target_class).ok()?))));
        if !allowed {
            return None;
        }
    }

    validate_method_for_invoke(&method, &method_name, &method_descriptor, invoke_kind).ok()?;
    enforce_method_loading_constraints(caller, &resolved_class, &method).ok()?;

    let intrinsic = registry.bind(resolved_class.name(), &method).ok()?;
    let resolved_ref = ResolvedMethodRef::new(
        target_class,
        resolved_class,
        method,
        invoke_kind,
        &method_descriptor,
        intrinsic,
    );
    if invoke_kind == InvokeKind::Virtual
        && resolved_ref.is_polymorphic
        && matches!(
            (
                resolved_ref.declaring_class.name(),
                resolved_ref.method.name()
            ),
            ("java/lang/invoke/VarHandle", _)
                | ("java/lang/invoke/MethodHandle", "invoke" | "invokeExact")
        )
    {
        return None;
    }

    Some(entry.store(Arc::new(resolved_ref)))
}

/// Determines whether JPMS access enforcement applies for the given Java major version.
///
/// Java 8 and earlier do not have JPMS; Java 9+ enforces strong encapsulation across all modules.
#[inline]
const fn should_enforce_jpms_access(java_major_version: u16) -> bool {
    java_major_version >= ristretto_classfile::JAVA_9.java()
}

/// Creates a cached JPMS access error.
#[must_use]
pub fn create_jpms_error(
    result: AccessCheckResult,
    caller_module: Option<&str>,
    target_module: Option<&str>,
    target_class: &str,
) -> MethodRefError {
    let from = caller_module.unwrap_or(ALL_UNNAMED);
    let to = target_module.unwrap_or(ALL_UNNAMED);
    let message = ModuleSystem::illegal_access_error(from, to, target_class, result);

    let kind = match result {
        AccessCheckResult::NotReadable => MethodRefErrorKind::ModuleNotReadable,
        // Both NotExported and NotOpened are treated as access denial for method resolution
        AccessCheckResult::NotExported | AccessCheckResult::NotOpened => {
            MethodRefErrorKind::PackageNotExported
        }
        AccessCheckResult::Allowed => MethodRefErrorKind::InternalError, // should not happen
    };

    MethodRefError::new(kind, message)
}

/// Checks if a class is a holder class for method resolution purposes. These classes have
/// dynamically generated methods that don't exist in the class file but are provided by intrinsics.
fn is_holder_class_for_resolution(class_name: &str) -> bool {
    // Class names may be in either format: java.lang.invoke.X or java/lang/invoke/X
    let normalized = class_name.replace('.', "/");

    // Exact matches for holder classes whose methods are dynamically generated
    // by the JDK at runtime and don't exist in class files. These class names
    // are part of the JDK's internal bootstrap machinery and are the standard
    // way to identify them (consistent with HotSpot's approach).
    matches!(
        normalized.as_str(),
        "java/lang/invoke/DirectMethodHandle$Holder"
            | "java/lang/invoke/DelegatingMethodHandle$Holder"
            | "java/lang/invoke/Invokers$Holder"
            | "java/lang/invoke/LambdaForm$Holder"
            | "java/lang/invoke/VarHandleGuards"
    ) || normalized.starts_with("java/lang/invoke/LambdaForm$")
}

/// Creates a synthetic native method for an intrinsic that doesn't have a class file entry.
/// This is used for holder class methods that are dynamically generated.
fn create_synthetic_intrinsic_method(
    _class_name: &str,
    method_name: &str,
    method_descriptor: &str,
) -> Result<Arc<Method>> {
    use ristretto_classfile::MethodAccessFlags;

    // Create a synthetic method definition
    let definition = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC
            | MethodAccessFlags::STATIC
            | MethodAccessFlags::NATIVE,
        name_index: 0,       // Not used for synthetic methods
        descriptor_index: 0, // Not used for synthetic methods
        attributes: Vec::new(),
    };

    // Parse the method descriptor
    let method_descriptor = JavaStr::cow_from_str(method_descriptor);
    let (parameters, return_type) = FieldType::parse_method_descriptor(&method_descriptor)?;

    // Create the method directly
    let method = Method::new_synthetic(
        definition,
        method_name.to_string(),
        method_descriptor.to_string(),
        parameters,
        return_type,
    );

    Ok(Arc::new(method))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VM;

    #[tokio::test]
    async fn test_resolution_caches_intrinsics_misses_and_declaring_class() -> Result<()> {
        use crate::intrinsic_methods::BoundIntrinsic;
        use crate::{IntrinsicMethod, Thread};
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};

        let vm = VM::default().await?;
        let thread = Thread::new(&Arc::downgrade(&vm), 1);
        let mut constants = ConstantPool::default();
        let this_class = constants.add_class("IntrinsicBindingTest")?;
        let super_class = constants.add_class("java/lang/Object")?;
        let float = constants.add_class("java/lang/Float")?;
        let string = constants.add_class("java/lang/String")?;
        let list = constants.add_class("java/util/ArrayList")?;
        let sync = constants.add_method_ref(float, "floatToRawIntBits", "(F)I")?;
        let missing = constants.add_method_ref(string, "trim", "()Ljava/lang/String;")?;
        let inherited = constants.add_method_ref(list, "getClass", "()Ljava/lang/Class;")?;
        let caller = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                constant_pool: constants,
                ..Default::default()
            },
        )?;
        let method = create_synthetic_intrinsic_method("IntrinsicBindingTest", "call", "()V")?;
        let frame = Frame::new(&Arc::downgrade(&thread), &caller, &method);
        let first = resolve_method_ref(&frame, sync, InvokeKind::Static).await?;
        assert!(matches!(
            first.intrinsic,
            Some(BoundIntrinsic::Builtin(IntrinsicMethod::SyncFast { .. }))
        ));
        let second = resolve_method_ref(&frame, sync, InvokeKind::Static).await?;
        assert!(Arc::ptr_eq(&first, &second));
        // A successful static resolution must not bypass validation for a different opcode.
        assert!(
            resolve_method_ref(&frame, sync, InvokeKind::Virtual)
                .await
                .is_err()
        );
        let first = resolve_method_ref(&frame, missing, InvokeKind::Virtual).await?;
        assert!(first.intrinsic.is_none());
        let second = resolve_method_ref(&frame, missing, InvokeKind::Virtual).await?;
        assert!(Arc::ptr_eq(&first, &second));
        let inherited = resolve_method_ref(&frame, inherited, InvokeKind::Virtual).await?;
        assert_eq!(inherited.declaring_class.name(), "java/lang/Object");
        assert!(matches!(
            inherited.intrinsic,
            Some(BoundIntrinsic::Builtin(IntrinsicMethod::AsyncFast { .. }))
        ));
        Ok(())
    }

    #[test]
    fn test_should_enforce_jpms_access_by_java_version() {
        assert!(!should_enforce_jpms_access(8));
        assert!(should_enforce_jpms_access(9));
        assert!(should_enforce_jpms_access(11));
        assert!(should_enforce_jpms_access(17));
        assert!(should_enforce_jpms_access(21));
        assert!(should_enforce_jpms_access(25));
    }

    #[test]
    fn test_create_jpms_error_not_readable() {
        let error = create_jpms_error(
            AccessCheckResult::NotReadable,
            Some("my.app"),
            Some("other.app"),
            "other/api/Service",
        );
        assert_eq!(error.kind, MethodRefErrorKind::ModuleNotReadable);
        assert!(error.message.contains("does not read"));
    }

    #[test]
    fn test_create_jpms_error_not_exported() {
        let error = create_jpms_error(
            AccessCheckResult::NotExported,
            Some("my.app"),
            Some("other.app"),
            "other/internal/Secret",
        );
        assert_eq!(error.kind, MethodRefErrorKind::PackageNotExported);
        assert!(error.message.contains("does not export"));
    }

    #[tokio::test]
    async fn test_lookup_method_found_in_class() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.lang.String").await?;
        let resolved = class.resolve_method("length", "()I")?;
        assert_eq!(resolved.declaring_class.name(), "java/lang/String");
        assert_eq!(resolved.method.name(), "length");
        Ok(())
    }

    #[tokio::test]
    async fn test_lookup_method_found_in_superclass() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.util.ArrayList").await?;
        // toString is defined in AbstractCollection
        let resolved = class.resolve_method("toString", "()Ljava/lang/String;")?;
        assert_eq!(
            resolved.declaring_class.name(),
            "java/util/AbstractCollection"
        );
        assert_eq!(resolved.method.name(), "toString");
        Ok(())
    }

    #[tokio::test]
    async fn test_lookup_method_not_found() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.lang.String").await?;
        let result = class.resolve_method("nonExistentMethod", "()V");
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_validate_class_kind_static_with_class() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.lang.String").await?;
        // Non-interface class with MethodRef (not InterfaceMethodRef)
        let result = validate_class_kind(&class, InvokeKind::Static, false, "java/lang/String");
        assert!(result.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn test_validate_class_kind_interface_requires_interface() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.lang.String").await?;
        // invokeinterface requires an interface
        let result = validate_class_kind(&class, InvokeKind::Interface, true, "java/lang/String");
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_validate_method_for_invoke_static() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.lang.Integer").await?;

        // valueOf is static
        if let Some(method) = class.method("valueOf", "(I)Ljava/lang/Integer;") {
            let result = validate_method_for_invoke(
                &method,
                "valueOf",
                "(I)Ljava/lang/Integer;",
                InvokeKind::Static,
            );
            assert!(result.is_ok());
        }

        // intValue is not static
        if let Some(method) = class.method("intValue", "()I") {
            let result = validate_method_for_invoke(&method, "intValue", "()I", InvokeKind::Static);
            assert!(result.is_err());
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_validate_method_for_invoke_virtual() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.lang.Integer").await?;

        // intValue is not static; good for virtual
        if let Some(method) = class.method("intValue", "()I") {
            let result =
                validate_method_for_invoke(&method, "intValue", "()I", InvokeKind::Virtual);
            assert!(result.is_ok());
        }

        // valueOf is static; bad for virtual
        if let Some(method) = class.method("valueOf", "(I)Ljava/lang/Integer;") {
            let result = validate_method_for_invoke(
                &method,
                "valueOf",
                "(I)Ljava/lang/Integer;",
                InvokeKind::Virtual,
            );
            assert!(result.is_err());
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_check_jpms_access_for_class_enforces_system_internals() -> Result<()> {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};

        let vm = VM::default().await?;
        let thread = Thread::new(&Arc::downgrade(&vm), 1);

        let mut cp_unnamed = ConstantPool::default();
        let this_u = cp_unnamed.add_class("UnnamedCaller")?;
        let super_u = cp_unnamed.add_class("java/lang/Object")?;
        let unnamed_caller = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: this_u,
                super_class: super_u,
                constant_pool: cp_unnamed,
                ..Default::default()
            },
        )?;

        let mut cp_named = ConstantPool::default();
        let this_n = cp_named.add_class("app/NamedCaller")?;
        let super_n = cp_named.add_class("java/lang/Object")?;
        let named_caller = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: this_n,
                super_class: super_n,
                constant_pool: cp_named,
                ..Default::default()
            },
        )?;
        named_caller.set_module_name(Some("app.mod".to_string()))?;

        let string_class = thread.class("java/lang/String").await?;
        let unsafe_class = thread.class("jdk/internal/misc/Unsafe").await?;

        // Exported java.base class is allowed for both unnamed and named callers
        check_jpms_access_for_class(&thread, &unnamed_caller, &string_class)?;
        check_jpms_access_for_class(&thread, &named_caller, &string_class)?;

        // Unexported java.base internal class is denied for both unnamed and named callers
        assert!(check_jpms_access_for_class(&thread, &unnamed_caller, &unsafe_class).is_err());
        assert!(check_jpms_access_for_class(&thread, &named_caller, &unsafe_class).is_err());

        // Dynamic export using dotted package notation (as passed by Module.addExports0) grants access
        vm.module_system()
            .add_export("java.base", "jdk.internal.misc", Some("app.mod"));
        check_jpms_access_for_class(&thread, &named_caller, &unsafe_class)?;
        assert!(check_jpms_access_for_class(&thread, &unnamed_caller, &unsafe_class).is_err());

        vm.module_system()
            .add_export_to_all_unnamed("java.base", "jdk.internal.misc");
        check_jpms_access_for_class(&thread, &unnamed_caller, &unsafe_class)?;
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises validate_class_kind, check_jpms_access, check_class_access, check_method_access, and is_class_not_found_exception"
    )]
    #[tokio::test]
    async fn test_method_resolver_error_paths_and_validate_class_kind() -> Result<()> {
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, JAVA_21, Method, MethodAccessFlags,
        };
        use ristretto_classloader::Class;
        let (_vm, thread, frame) = crate::test::frame().await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let cs_cls = thread.class("java/lang/CharSequence").await?;

        // Invalid CP index & wrong CP tag via resolve_method_ref_for_class
        assert!(
            resolve_method_ref_for_class(&thread, frame.class(), 999, InvokeKind::Static)
                .await
                .is_err()
        );
        assert!(
            resolve_method_ref_for_class(&thread, frame.class(), 1, InvokeKind::Static)
                .await
                .is_err()
        );

        // validate_class_kind: every IncompatibleClassChangeError mismatch arm
        assert!(
            validate_class_kind(&obj_cls, InvokeKind::Static, true, "java/lang/Object").is_err()
        );
        assert!(
            validate_class_kind(&cs_cls, InvokeKind::Static, false, "java/lang/CharSequence")
                .is_err()
        );
        assert!(
            validate_class_kind(&obj_cls, InvokeKind::Interface, true, "java/lang/Object").is_err()
        );
        assert!(
            validate_class_kind(
                &cs_cls,
                InvokeKind::Virtual,
                false,
                "java/lang/CharSequence"
            )
            .is_err()
        );
        assert!(
            validate_class_kind(&obj_cls, InvokeKind::Special, true, "java/lang/Object").is_err()
        );
        assert!(
            validate_class_kind(
                &cs_cls,
                InvokeKind::Special,
                false,
                "java/lang/CharSequence"
            )
            .is_err()
        );

        // check_jpms_access with primitive array, reference array, and normal class
        let prim_arr = thread.class("[I").await?;
        let str_arr = thread.class("[Ljava/lang/String;").await?;
        check_jpms_access(&frame, &prim_arr)?;
        check_jpms_access(&frame, &str_arr)?;
        check_jpms_access(&frame, &obj_cls)?;

        // `check_class_access` & `check_method_access` cross-package private/package-private/protected
        // violations -> IllegalAccessError!
        let make_cls = |name: &str,
                        cflags: ClassAccessFlags,
                        mflags: MethodAccessFlags|
         -> Result<Arc<Class>> {
            let mut cp = ConstantPool::default();
            let this_c = cp.add_class(name)?;
            let super_c = cp.add_class("java/lang/Object")?;
            let mn = cp.add_utf8("secret")?;
            let md = cp.add_utf8("()V")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_21,
                    access_flags: cflags,
                    constant_pool: cp,
                    this_class: this_c,
                    super_class: super_c,
                    methods: vec![Method {
                        access_flags: mflags,
                        name_index: mn,
                        descriptor_index: md,
                        attributes: Vec::new(),
                    }],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(obj_cls.clone()))?;
            cls.finalize_field_layout()?;
            Ok(cls)
        };
        let pkg_a_caller = make_cls(
            "pkg/a/Caller",
            ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            MethodAccessFlags::PUBLIC,
        )?;
        let pkg_b_hidden = make_cls(
            "pkg/b/Hidden",
            ClassAccessFlags::SUPER, // package-private!
            MethodAccessFlags::PUBLIC,
        )?;
        let pkg_b_priv_m = make_cls(
            "pkg/b/PrivMethod",
            ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            MethodAccessFlags::PRIVATE,
        )?;
        let pkg_b_pkg_m = make_cls(
            "pkg/b/PkgMethod",
            ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            MethodAccessFlags::empty(), // package-private!
        )?;
        let pkg_b_prot_m = make_cls(
            "pkg/b/ProtMethod",
            ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            MethodAccessFlags::PROTECTED,
        )?;
        assert!(
            check_class_access(&thread, &pkg_a_caller, &pkg_b_hidden)
                .await
                .is_err()
        );
        assert!(
            check_class_access(&thread, &pkg_a_caller, &pkg_b_priv_m)
                .await
                .is_ok()
        );
        for target in [&pkg_b_priv_m, &pkg_b_pkg_m, &pkg_b_prot_m] {
            let m = target.try_get_method("secret", "()V")?;
            assert!(
                check_method_access(&thread, &pkg_a_caller, target, target, &m)
                    .await
                    .is_err()
            );
        }

        // `is_class_not_found_exception` on CNFE vs non-CNFE Throwable class.
        let cnfe_cls = thread.class("java/lang/ClassNotFoundException").await?;
        assert!(is_class_not_found_exception(&cnfe_cls)?);
        let npe_cls = thread.class("java/lang/NullPointerException").await?;
        assert!(!is_class_not_found_exception(&npe_cls)?);
        Ok(())
    }
}
