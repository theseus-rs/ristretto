//! Implements the JVM `invokedynamic` instruction and its resolution process.
//!
//! # Overview
//!
//! The `invokedynamic` instruction enables dynamic method invocation in the JVM, supporting
//! features such as lambda expressions, method references, and dynamic language implementations.
//! Unlike other invocation instructions, `invokedynamic` does not statically link to a method at
//! compile time. Instead, it uses a *bootstrap method* to resolve the call site at runtime,
//! allowing for flexible and efficient dynamic dispatch.
//!
//! # Resolution Process
//!
//! The resolution of an `invokedynamic` call site involves several steps:
//!
//! 1. **Instruction Decoding:** The JVM reads the `invokedynamic` instruction and extracts its
//!    constant pool index.
//! 2. **Bootstrap Method Lookup:** The constant pool entry provides a reference to a bootstrap
//!    method and the method signature for the call site.
//! 3. **Argument Preparation:** The JVM prepares arguments for the bootstrap method, including a
//!    `MethodHandles.Lookup` object, the method name, the method type, and any additional static
//!    arguments.
//! 4. **Bootstrap Method Invocation:** The bootstrap method is invoked to produce a `CallSite`
//!    object, which encapsulates the
//!    target method handle for the call site.
//! 5. **Call Site Caching:** The resolved `CallSite` is cached
//!    for efficient subsequent invocations.
//! 6. **Dynamic Invocation:** The target method handle is invoked with the runtime arguments.
//!
//! ## Step 1: Instruction Encounter and Validation
//!
//! 1.1 JVM encounters invokedynamic instruction during bytecode execution
//!
//! 1.2 Extract the constant pool index from the instruction operand;
//!     occurs when the `ClassFile` is read and `Instruction::Invokedynamic` is created
//!
//! 1.3 Resolve the `CONSTANT_InvokeDynamic_info` entry at that index
//!
//! 1.4 Validate that the entry contains: (e.g. `ClassFile.verify()`, also occurs at runtime)
//!   - `bootstrap_method_attr_index` (points to `BootstrapMethods` attribute)
//!   - `name_and_type_index` (method name and descriptor)
//!
//! ## Step 2: Bootstrap Method Resolution
//!
//! 2.1 Use `bootstrap_method_attr_index` to locate the specific bootstrap method entry
//!
//! 2.2 The bootstrap method entry contains:
//!   - `bootstrap_method_ref` (`CONSTANT_MethodHandle_info` index)
//!   - `num_bootstrap_arguments` (count of static arguments)
//!   - `bootstrap_arguments[]` (array of constant pool indices)
//!
//! 2.3 Extract method name from `name_and_type_index`:
//!   - Resolve `CONSTANT_NameAndType_info` entry
//!   - Extract UTF8 string for method name
//!
//! ## Step 3: Argument Preparation
//!
//! 3.1 Create MethodHandles.Lookup object:
//!   - Set lookup class to the class containing the invokedynamic instruction
//!
//! 3.2 Create `MethodType` from method descriptor:
//!   - Parse method descriptor string (e.g., "(Ljava/lang/String;I)V")
//!   - Resolve all parameter and return types
//!   - Construct `MethodType` object with resolved types
//!
//! 3.3 Resolve the `bootstrap_method_ref` to get the actual `MethodHandle`
//!
//! 3.4 Prepare additional static arguments:
//!   - For each `bootstrap_arguments[i]`:
//!     - Resolve constant pool entry at that index
//!     - Convert to appropriate Java object based on constant type:
//!       * `CONSTANT_String` -> `String`
//!       * `CONSTANT_Class` -> `Class<?>`
//!       * `CONSTANT_Integer` -> `Integer`
//!       * `CONSTANT_Long` -> `Long`
//!       * `CONSTANT_Float` -> `Float`
//!       * `CONSTANT_Double` -> `Double`
//!       * `CONSTANT_MethodHandle` -> `MethodHandle`
//!       * `CONSTANT_MethodType` -> `MethodType`
//!
//! ## Step 4: Bootstrap Method Invocation
//!
//! 4.1 Construct argument array for bootstrap method:
//!   ```text
//!   Object[] args = {
//!       lookupObject,           // MethodHandles.Lookup
//!       methodName,             // String
//!       methodType,             // MethodType
//!       staticArg1,             // First additional argument (if any)
//!       staticArg2,             // Second additional argument (if any)
//!       ...                     // Remaining static arguments
//!   }
//!   ```
//!
//! 4.2 Invoke the bootstrap handle through `MethodHandle.invokeWithArguments`.
//!
//! 4.3 Validate the returned `CallSite`:
//!   - Must not be null
//!   - For `CallSite`: `CallSite.type()` must exactly match the expected `MethodType`
//!   - If validation fails, throw `BootstrapMethodError`
//!
//! ## Step 5: Call Site Linkage and Caching
//!
//! 5.1 Extract target `MethodHandle`:
//!   - If the result is a `CallSite`: `MethodHandle` target = `callSite.getTarget()`;
//!
//! 5.2 Validate target `MethodHandle`:
//!   - Must not be null
//!   - For `CallSite` results: `target.type()` must exactly match expected `MethodType`
//!   - If validation fails, throw `BootstrapMethodError`
//!
//! 5.3 Create call site cache entry:
//!   - Store result indexed by class identity and invokedynamic instruction index
//!   - Mark call site as resolved
//!   - Subsequent invocations use the cached result
//!
//! ## Step 6: Method Invocation
//!
//! 6.1 Prepare for actual method invocation:
//!   - Parse the method descriptor to determine argument count and types
//!   - Pop runtime arguments from the operand stack
//!
//! 6.2 Execute the target method:
//!   - Resolve the target via the `MethodHandle`'s `LambdaForm` vmentry or `MemberName` member
//!   - Pass runtime arguments from the current stack frame
//!   - Handle return value according to method descriptor
//!
//! # References
//!
//! - [JVMS §6.5.invokedynamic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokedynamic)
//! - [JVMS §4.7.23](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.23)

use crate::JavaError::BootstrapMethodError;
use crate::call_site_cache::{
    CallSiteKey, DirectConstructorPlan, ResolvedCallSite, TrivialCtorFieldStore,
};
use crate::flat_fast;
use crate::frame::{ExecutionResult, Frame};
use crate::local_variables::FrameValue;
use crate::operand_stack::OperandStack;
use crate::thread::Thread;
use crate::{JavaObject, Result};
use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, Constant, ConstantPool, FieldAccessFlags, FieldType, JavaStr,
    ReferenceKind,
};
use ristretto_classloader::{Class, ClassLoaderType, FlatFieldKind, GcObject, Reference, Value};
use ristretto_intrinsics::call_method_handle_target;
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::{
    LookupModeFlags, MemberNameFlags, check_method_access,
};
use ristretto_types::Assignable;
use std::sync::Arc;
use tracing::debug;

/// **Step 1.3** Resolve the `CONSTANT_InvokeDynamic_info` entry at that index
///
/// Extracts bootstrap method information from the constant pool for dynamic invocation.
///
/// This function retrieves the bootstrap method attribute index and name/type index from the
/// constant pool entry referenced by `method_index`.
///
/// # Errors
///
/// Returns an error if the constant pool entry is not a valid `InvokeDynamic` entry or if the
/// bootstrap method attribute index or name/type index cannot be retrieved.
fn get_bootstrap_method_attribute_name_and_type(
    constant_pool: &ConstantPool<'_>,
    method_index: u16,
) -> Result<(u16, u16)> {
    if let Constant::InvokeDynamic {
        bootstrap_method_attr_index,
        name_and_type_index,
    } = constant_pool.try_get(method_index)?
    {
        Ok((*bootstrap_method_attr_index, *name_and_type_index))
    } else {
        Err(BootstrapMethodError(format!(
            "Invalid constant pool index for invokedynamic: {method_index}"
        ))
        .into())
    }
}

/// **Step 2.1** Use `bootstrap_method_attr_index` to locate the specific bootstrap method entry
///
/// Get the bootstrap method definition for the specified class.
///
/// This function retrieves a specific `BootstrapMethod` from the class's bootstrap methods
/// attribute using the provided index. Bootstrap methods are used in the Java Virtual Machine
/// to support dynamic invocation through the `invokedynamic` instruction.
///
/// # Errors
///
/// Returns an error if the bootstrap method attribute index is invalid or if the bootstrap method
/// cannot be found in the class's attributes.
fn get_bootstrap_method_attribute(
    class: &Class,
    class_file: &ristretto_classfile::ClassFile<'static>,
    bootstrap_method_attr_index: u16,
) -> Result<BootstrapMethod> {
    // Step 1.4 Validate that the entry contains:
    //     - bootstrap_method_attr_index (points to BootstrapMethods attribute)
    class_file
        .attributes
        .iter()
        .find_map(|attribute| {
            if let Attribute::BootstrapMethods { methods, .. } = attribute {
                methods.get(bootstrap_method_attr_index as usize).cloned()
            } else {
                None
            }
        })
        .ok_or_else(|| {
            BootstrapMethodError(format!(
                "No bootstrap methods found for class {} at index {}",
                class.name(),
                bootstrap_method_attr_index
            ))
            .into()
        })
}

// A loader's ClassNotFoundException is the cause of NoClassDefFoundError
// when a symbolic class reference is resolved for a bootstrap.
pub(super) async fn resolve_bootstrap_class(
    thread: &Thread,
    caller: &Arc<Class>,
    name: &JavaStr,
) -> Result<Arc<Class>> {
    let cause = match thread.load_referenced_class(caller, name).await {
        Ok(class) => {
            super::method_resolver::check_class_access(thread, caller, &class).await?;
            return Ok(class);
        }
        Err(crate::Error::ClassLoaderError(ristretto_classloader::Error::ClassNotFound(
            message,
        ))) => {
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
            if !thread
                .class("java/lang/ClassNotFoundException")
                .await?
                .is_assignable_from(thread, &class)
                .await?
            {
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

/// **For Step 3.2** Resolves a Java class object corresponding to a field type.
///
/// This function takes an optional `FieldType` and returns the Java class object (as a `Value`)
/// that represents that type in the JVM. For primitive types and arrays, this returns the
/// corresponding class objects (like `java.lang.Integer.TYPE` for `int`). For reference types, it
/// loads the class for the specified type.
///
/// # Errors
///
/// Returns an error if the class cannot be resolved or if the field type is invalid.
async fn get_field_type_class_arc(
    thread: &Thread,
    caller: &Arc<Class>,
    field_type: Option<FieldType>,
) -> Result<Arc<Class>> {
    if let Some(FieldType::Base(base)) = field_type {
        return thread.class(base.class_name()).await;
    }
    let Some(field_type) = field_type else {
        return thread.class("void").await;
    };
    let class_name = field_type.class_name();
    // Per JVM spec §5.4.3.5, resolving field/method types for method handles and
    // method types should NOT trigger class initialization.
    let class_name_java = JavaStr::cow_from_str(&class_name);
    resolve_bootstrap_class(thread, caller, &class_name_java).await
}

async fn get_field_type_class(
    thread: &Thread,
    caller: &Arc<Class>,
    field_type: Option<FieldType>,
) -> Result<Value> {
    let class = get_field_type_class_arc(thread, caller, field_type).await?;
    class.to_object(thread).await
}

/// Resolves all parameter and return types of a signature-polymorphic descriptor into
/// [`ristretto_types::CallSiteSignature`] without loading `java.lang.invoke.MethodType`.
pub(super) async fn resolve_call_site_signature(
    thread: &Thread,
    caller: &Arc<Class>,
    method_descriptor: &str,
) -> Result<Arc<ristretto_types::CallSiteSignature>> {
    let method_descriptor = JavaStr::cow_from_str(method_descriptor);
    let (argument_types, return_type) = FieldType::parse_method_descriptor(&method_descriptor)?;
    let return_class = get_field_type_class_arc(thread, caller, return_type).await?;
    let mut param_classes = Vec::with_capacity(argument_types.len());
    for arg_type in argument_types {
        param_classes.push(get_field_type_class_arc(thread, caller, Some(arg_type)).await?);
    }
    Ok(Arc::new(ristretto_types::CallSiteSignature {
        return_type: return_class,
        parameter_types: param_classes.into_boxed_slice(),
    }))
}

/// **Step 3.2** Create `MethodType` from method descriptor:
///   - Parse method descriptor string (e.g., "(Ljava/lang/String;I)V")
///   - Resolve all parameter and return types
///   - Construct `MethodType` object with resolved types
///
/// Constructs a `java.lang.invoke.MethodType` object from a method descriptor string.
///
/// This function parses the provided method descriptor into its constituent parts (argument types
/// and return type), creates `Class` objects for each type, and then invokes the appropriate
/// `MethodType.methodType()` factory method to create a `MethodType` instance.
///
/// # Errors
///
/// Returns an error if the method descriptor is invalid or if any of the field types cannot be
/// resolved.
/// Returns `true` when `class` is a primitive or a `PUBLIC`, non-array class loaded by the
/// bootstrap loader from an unconditionally-exported `java.base` package (guaranteed accessible
/// from every module/caller and never shadowable by custom loaders per `ClassLoader.preDefineClass`).
fn is_unconditionally_accessible_bootstrap_class(class: &Class) -> bool {
    if class.is_primitive() {
        return true;
    }
    if class.is_array() || class.is_unloadable() {
        return false;
    }
    if !class
        .class_file()
        .access_flags
        .contains(ClassAccessFlags::PUBLIC)
    {
        return false;
    }
    let is_bootstrap = class
        .class_loader()
        .ok()
        .flatten()
        .is_none_or(|loader| loader.loader_type() == Some(ClassLoaderType::Bootstrap));
    if !is_bootstrap {
        return false;
    }
    matches!(
        class.name().rsplit_once('/').map(|(pkg, _)| pkg),
        Some(
            "java/lang"
                | "java/lang/invoke"
                | "java/lang/reflect"
                | "java/lang/runtime"
                | "java/util"
                | "java/util/function"
                | "java/util/stream"
                | "java/util/regex"
                | "java/util/concurrent"
                | "java/io"
                | "java/math"
                | "java/time"
                | "java/time/format"
                | "java/time/temporal"
        )
    )
}

fn is_permanent_bootstrap_array_type(ft: &FieldType) -> bool {
    match ft {
        FieldType::Base(_) => true,
        FieldType::Object(name) => matches!(
            name.as_bytes(),
            b"java/lang/Object"
                | b"java/lang/String"
                | b"java/lang/Class"
                | b"java/lang/invoke/MethodHandle"
                | b"java/lang/invoke/MethodType"
                | b"java/lang/invoke/MethodHandles$Lookup"
                | b"java/lang/invoke/CallSite"
        ),
        FieldType::Array(inner) => is_permanent_bootstrap_array_type(inner),
    }
}

fn is_cacheable_method_type_part(ft: Option<&FieldType>, resolved: &Class) -> bool {
    match ft {
        None | Some(FieldType::Base(_)) => true,
        Some(FieldType::Object(_)) => is_unconditionally_accessible_bootstrap_class(resolved),
        Some(arr @ FieldType::Array(_)) => is_permanent_bootstrap_array_type(arr),
    }
}

pub(super) async fn get_method_type(
    thread: &Thread,
    caller: &Arc<Class>,
    method_descriptor: &str,
) -> Result<Value> {
    let vm = thread.vm()?;
    if let Some(cached) = vm
        .call_site_cache()
        .get_bootstrap_method_type(method_descriptor)
    {
        return Ok(cached);
    }

    let method_descriptor_java = JavaStr::cow_from_str(method_descriptor);
    let (argument_types, return_type) =
        FieldType::parse_method_descriptor(&method_descriptor_java)?;
    let return_cls = get_field_type_class_arc(thread, caller, return_type.clone()).await?;
    let mut cacheable = is_cacheable_method_type_part(return_type.as_ref(), &return_cls);
    let return_class = return_cls.to_object(thread).await?;

    let method_type_class = thread.class("java.lang.invoke.MethodType").await?;
    let result = if argument_types.is_empty() {
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_class])
            .await?
    } else if argument_types.len() == 1 {
        let first_ft = argument_types.into_iter().next();
        let first_cls = get_field_type_class_arc(thread, caller, first_ft.clone()).await?;
        cacheable &= is_cacheable_method_type_part(first_ft.as_ref(), &first_cls);
        let first_argument = first_cls.to_object(thread).await?;
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_class, first_argument])
            .await?
    } else {
        let first_ft = argument_types.first().cloned();
        let first_cls = get_field_type_class_arc(thread, caller, first_ft.clone()).await?;
        cacheable &= is_cacheable_method_type_part(first_ft.as_ref(), &first_cls);
        let first_argument = first_cls.to_object(thread).await?;
        let mut argument_classes: Vec<Value> = Vec::with_capacity(argument_types.len() - 1);
        for argument_type in argument_types.iter().skip(1) {
            let arg_cls =
                get_field_type_class_arc(thread, caller, Some(argument_type.clone())).await?;
            cacheable &= is_cacheable_method_type_part(Some(argument_type), &arg_cls);
            argument_classes.push(arg_cls.to_object(thread).await?);
        }
        let class_array = thread.class("[Ljava/lang/Class;").await?;
        let reference_array = Reference::try_from((class_array, argument_classes))?;
        let arguments =
            Value::try_new_object_async(vm.garbage_collector(), reference_array).await?;

        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        let arguments = vec![return_class, first_argument, arguments];
        thread
            .try_execute(&method_type_class, &method, &arguments)
            .await?
    };

    if cacheable {
        vm.call_site_cache()
            .insert_bootstrap_method_type(method_descriptor.to_owned(), result.clone());
    }
    Ok(result)
}

/// Resolve the symbolic member before loading the classes in its descriptor.
#[expect(
    clippy::too_many_lines,
    reason = "handles all JVMS §5.4.3.5 CONSTANT_MethodHandle reference kinds and BSM caching"
)]
async fn link_method_handle(
    thread: &Arc<Thread>,
    caller: &Arc<Class>,
    class_file: &ristretto_classfile::ClassFile<'static>,
    index: u16,
) -> Result<Value> {
    let pool = &class_file.constant_pool;
    let (reference_kind, reference_index) = pool.try_get_method_handle(index)?;
    let target = pool.try_get(*reference_index)?;
    let (class_index, name_and_type_index) = match target {
        Constant::FieldRef {
            class_index,
            name_and_type_index,
        }
        | Constant::MethodRef {
            class_index,
            name_and_type_index,
        }
        | Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index),
        _ => {
            return Err(
                ristretto_classfile::Error::InvalidConstantPoolIndexType(*reference_index).into(),
            );
        }
    };
    let owner_name = pool.try_get_class(class_index)?;
    let (name_index, descriptor_index) = pool.try_get_name_and_type(name_and_type_index)?;
    let member_name = pool.try_get_utf8(*name_index)?;
    let descriptor = pool.try_get_utf8(*descriptor_index)?;
    let name = member_name.to_str_lossy();

    // Fast path: reuse cached immutable public static non-`@CallerSensitive` bootstrap handles
    // (such as `LambdaMetafactory.metafactory`, `StringConcatFactory.makeConcatWithConstants`,
    // `ObjectMethods.bootstrap`, `SwitchBootstraps.*`) across caller classes.
    if *reference_kind == ReferenceKind::InvokeStatic
        && matches!(target, Constant::MethodRef { .. })
    {
        let owner_str = owner_name.to_str_lossy();
        let desc_str = descriptor.to_str_lossy();
        if let Some(cached) = thread
            .vm()?
            .call_site_cache()
            .get_bootstrap_method_handle(&owner_str, &name, &desc_str)
        {
            return Ok(cached);
        }
    }

    let owner = if owner_name.as_bytes() == caller.name().as_bytes() {
        caller.clone()
    } else {
        resolve_bootstrap_class(thread, caller, owner_name).await?
    };
    let mut cacheable_bsm_key: Option<(String, String, String)> = None;
    let member_type = if matches!(target, Constant::FieldRef { .. }) {
        let ty = FieldType::parse_java_str(descriptor)?;
        owner
            .resolve_field(&name, Some(&ty))?
            .ok_or_else(|| crate::JavaError::NoSuchFieldError(name.into_owned()))?;
        get_field_type_class(thread, caller, Some(ty)).await?
    } else {
        let descriptor = descriptor.to_str_lossy();
        if matches!(target, Constant::InterfaceMethodRef { .. }) != owner.is_interface() {
            return Err(
                crate::JavaError::IncompatibleClassChangeError(owner.name().to_owned()).into(),
            );
        }
        let resolved = super::method_resolver::resolve_symbolic_method(
            &owner,
            &name,
            &descriptor,
            thread.vm()?.method_registry(),
        )?;
        if !check_method_access(
            &**thread,
            Some(caller),
            &resolved.declaring_class,
            *resolved.method.access_flags(),
            LookupModeFlags::PRIVATE,
        )
        .await?
        {
            return Err(crate::JavaError::IllegalAccessError(format!(
                "{}.{}{}",
                owner.name(),
                name,
                descriptor
            ))
            .into());
        }
        if *reference_kind == ReferenceKind::InvokeStatic
            && matches!(target, Constant::MethodRef { .. })
            && resolved.method.is_public()
            && resolved.method.is_static()
            && is_unconditionally_accessible_bootstrap_class(&owner)
            && (owner.name().starts_with("java/lang/invoke/")
                || owner.name().starts_with("java/lang/runtime/"))
            && !method_is_caller_sensitive(&resolved.declaring_class, &resolved.method)
        {
            cacheable_bsm_key = Some((
                owner.name().to_owned(),
                name.into_owned(),
                descriptor.to_string(),
            ));
        }
        get_method_type(thread, caller, &descriptor).await?
    };
    // A bootstrap handle is a symbolic reference of the class containing the constant.
    // The JDK linker applies that class's lookup privileges and special-caller semantics.
    let member_name_val = thread
        .vm()?
        .string_pool()
        .intern_java_str(thread, member_name)
        .await?;
    let caller_obj = caller.to_object(thread).await?;
    let owner_obj = if Arc::ptr_eq(caller, &owner) {
        caller_obj.clone()
    } else {
        owner.to_object(thread).await?
    };
    let handle = thread.try_invoke(
        "java/lang/invoke/MethodHandleNatives",
        "linkMethodHandleConstant(Ljava/lang/Class;ILjava/lang/Class;Ljava/lang/String;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
        &[caller_obj, Value::Int(i32::from(reference_kind.kind())),
          owner_obj, member_name_val, member_type],
    ).await?;
    if let Some((owner_k, name_k, desc_k)) = cacheable_bsm_key {
        thread
            .vm()?
            .call_site_cache()
            .insert_bootstrap_method_handle(owner_k, name_k, desc_k, handle.clone());
    }
    Ok(handle)
}

fn method_is_caller_sensitive(
    declaring_class: &Class,
    method: &ristretto_classloader::Method,
) -> bool {
    let class_file = method
        .class_file()
        .cloned()
        .unwrap_or_else(|| declaring_class.current_class_file());
    let cp = &class_file.constant_pool;
    for attr in &method.definition().attributes {
        let (Attribute::RuntimeVisibleAnnotations { annotations, .. }
        | Attribute::RuntimeInvisibleAnnotations { annotations, .. }) = attr
        else {
            continue;
        };
        for ann in annotations {
            if let Ok(ann_type) = cp.try_get_utf8(ann.type_index)
                && (ann_type == "Ljdk/internal/reflect/CallerSensitive;"
                    || ann_type == "Lsun/reflect/CallerSensitive;")
            {
                return true;
            }
        }
    }
    false
}

/// **Step 3.4** Prepare additional static arguments:
///   - For each `bootstrap_arguments[i]`:
///     - Resolve constant pool entry at that index
///     - Convert to appropriate Java object based on constant type:
///       * `CONSTANT_String` -> `String`
///       * `CONSTANT_Class` -> `Class<?>`
///       * `CONSTANT_Integer` -> `Integer`
///       * `CONSTANT_Long` -> `Long`
///       * `CONSTANT_Float` -> `Float`
///       * `CONSTANT_Double` -> `Double`
///       * `CONSTANT_MethodHandle` -> `MethodHandle`
///       * `CONSTANT_MethodType` -> `MethodType`
///
/// Appends bootstrap method static arguments to the arguments vector for invokedynamic resolution.
///
/// In the JVM specification, bootstrap methods can have additional static arguments that are stored
/// in the constant pool. This function resolves those arguments from the constant pool and creates
/// arguments vector.
///
/// # Errors
///
/// Returns an error if any of the constant pool entries are invalid or if the conversion to Java
/// objects fails.
async fn resolve_static_bootstrap_arguments(
    thread: &Arc<Thread>,
    caller: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    bootstrap_method: &BootstrapMethod,
    resolving: &[u16],
) -> Result<Vec<Value>> {
    let constant_pool = &class_file.constant_pool;
    let mut arguments = Vec::with_capacity(bootstrap_method.arguments.len());
    for argument in &bootstrap_method.arguments {
        if let Some(patched) = caller.constant_pool_patch(*argument)? {
            arguments.push(patched);
            continue;
        }
        let constant = constant_pool.try_get(*argument)?;
        match constant {
            Constant::Integer(value) => {
                arguments.push(value.to_object(thread).await?);
            }
            Constant::Float(value) => {
                arguments.push(value.to_object(thread).await?);
            }
            Constant::Long(value) => {
                arguments.push(value.to_object(thread).await?);
            }
            Constant::Double(value) => {
                arguments.push(value.to_object(thread).await?);
            }
            Constant::String(value) => {
                let string = constant_pool.try_get_utf8(*value)?;
                let value = thread
                    .vm()?
                    .string_pool()
                    .intern_java_str(thread, string)
                    .await?;
                arguments.push(value);
            }
            Constant::Class(class_index) => {
                let class_name = constant_pool.try_get_utf8(*class_index)?;
                // Per JVM spec §5.4.3.1, class resolution should NOT trigger initialization
                let class = resolve_bootstrap_class(thread, caller, class_name).await?;
                let class_object = class.to_object(thread).await?;
                arguments.push(class_object);
            }
            Constant::Dynamic { .. } => {
                let value = Box::pin(resolve_dynamic_constant_in_class_file(
                    thread, caller, class_file, *argument, resolving,
                ))
                .await?;
                // Apply the JDK bootstrap argument boxing rule, including its
                // cached small Integers. Other wrapper and reference identities survive.
                let argument = thread
                    .try_invoke(
                        "java/lang/invoke/BootstrapMethodInvoker",
                        "maybeReBox(Ljava/lang/Object;)Ljava/lang/Object;",
                        &[value],
                    )
                    .await?;
                arguments.push(argument);
            }
            Constant::MethodType(descriptor_index) => {
                let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
                let s = descriptor.to_str_lossy();
                let method_type = get_method_type(thread, caller, &s).await?;
                arguments.push(method_type);
            }
            Constant::MethodHandle { .. } => {
                arguments.push(
                    resolve_method_handle_in_class_file(thread, caller, class_file, *argument)
                        .await?,
                );
            }
            _ => {
                return Err(BootstrapMethodError(format!(
                    "Invalid bootstrap argument type at constant pool index {} (tag: {})",
                    argument,
                    constant.tag()
                ))
                .into());
            }
        }
    }
    Ok(arguments)
}

pub(super) async fn resolve_method_handle_in_class_file(
    thread: &Arc<Thread>,
    caller: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    index: u16,
) -> Result<Value> {
    cached_constant(thread, caller, Some(class_file), index, || {
        link_method_handle(thread, caller, class_file, index)
    })
    .await
}

pub(super) async fn resolve_dynamic_constant_in_class_file(
    thread: &Arc<Thread>,
    caller: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    index: u16,
    resolving: &[u16],
) -> Result<Value> {
    cached_constant(thread, caller, Some(class_file), index, || {
        Box::pin(resolve_dynamic_constant_uncached(
            thread, caller, class_file, index, resolving,
        ))
    })
    .await
}

/// Publish a dynamic constant or method handle (including linkage failures) once per CP entry.
async fn cached_constant<F: Future<Output = Result<Value>>>(
    thread: &Arc<Thread>,
    caller: &Arc<Class>,
    class_file: Option<&Arc<ristretto_classfile::ClassFile<'static>>>,
    index: u16,
    resolve: impl FnOnce() -> F,
) -> Result<Value> {
    let entries = thread
        .vm()?
        .resolved_constants
        .for_class_file(caller, class_file);
    let Some(entry) = entries.get(index) else {
        return Err(crate::Error::InvalidConstantIndex(index));
    };
    if let Some(cached) = entry.get() {
        return match cached.as_ref() {
            Ok(value) => value
                .to_value()
                .ok_or_else(|| crate::Error::InternalError("Collected cached constant".into())),
            Err(cause) => Err(crate::Error::Throwable(
                cause.to_value().unwrap_or(Value::Object(None)),
            )),
        };
    }
    let unrooted = caller.is_unloadable();
    let resolved = match resolve().await {
        Ok(value) => Ok(ristretto_classloader::ClassHeapValue::from_value(
            unrooted, value,
        )),
        Err(error) => {
            let cause = super::convert_error_to_throwable(thread, error).await?;
            let linkage_error = thread.class("java/lang/LinkageError").await?;
            let class = cause.as_object_ref()?.class().clone();
            if !linkage_error
                .is_assignable_from(thread.as_ref(), &class)
                .await?
            {
                return Err(crate::Error::Throwable(cause));
            }
            Err(ristretto_classloader::ClassHeapValue::from_value(
                unrooted, cause,
            ))
        }
    };
    match entry.get_or_init(|| Box::new(resolved)).as_ref() {
        Ok(value) => value
            .to_value()
            .ok_or_else(|| crate::Error::InternalError("Collected cached constant".into())),
        Err(cause) => Err(crate::Error::Throwable(
            cause.to_value().unwrap_or(Value::Object(None)),
        )),
    }
}

async fn resolve_dynamic_constant_uncached(
    thread: &Arc<Thread>,
    caller: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    index: u16,
    resolving: &[u16],
) -> Result<Value> {
    if resolving.contains(&index) {
        return Err(
            crate::JavaError::StackOverflowError("Circular dynamic constant".to_owned()).into(),
        );
    }
    let pool = &class_file.constant_pool;
    let Constant::Dynamic {
        bootstrap_method_attr_index,
        name_and_type_index,
    } = pool.try_get(index)?
    else {
        return Err(crate::Error::InvalidConstantIndex(index));
    };
    let bootstrap =
        get_bootstrap_method_attribute(caller, class_file, *bootstrap_method_attr_index)?;
    let handle = resolve_method_handle_in_class_file(
        thread,
        caller,
        class_file,
        bootstrap.bootstrap_method_ref,
    )
    .await?;
    let (name, descriptor) = pool.try_get_name_and_type(*name_and_type_index)?;
    let name = thread
        .vm()?
        .string_pool()
        .intern_java_str(thread, pool.try_get_utf8(*name)?)
        .await?;
    let ty = FieldType::parse_java_str(pool.try_get_utf8(*descriptor)?)?;
    let mirror = get_field_type_class(thread, caller, Some(ty)).await?;
    let mut path = resolving.to_vec();
    path.push(index);
    let values =
        resolve_static_bootstrap_arguments(thread, caller, class_file, &bootstrap, &path).await?;
    let array = Reference::try_from((thread.class("[Ljava/lang/Object;").await?, values))?;
    let arguments = Value::try_new_object_async(thread.vm()?.garbage_collector(), array).await?;
    thread.try_invoke("java/lang/invoke/MethodHandleNatives",
        "linkDynamicConstantImpl(Ljava/lang/Class;Ljava/lang/invoke/MethodHandle;Ljava/lang/String;Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/Object;",
        &[caller.to_object(thread).await?, handle, name, mirror, arguments]).await
}

/// **Step 4.1 / 4.2 / 4.3** Resolves the call site object for an invokedynamic instruction.
///
/// This function implements the bootstrap method resolution and call site linking process as
/// specified in the JVM specification for the invokedynamic instruction. It:
///
/// 1. Extracts bootstrap method information from the constant pool
/// 2. Resolves the bootstrap method reference into a method handle
/// 3. Creates the necessary arguments for the bootstrap method:
///    - The caller's lookup object (with appropriate access rights)
///    - The method name for the dynamic call site
///    - The method type for the dynamic call site
///    - Any additional static arguments from the constant pool
/// 4. Invokes the bootstrap method to obtain and return a call site object
///
/// # Errors
///
/// Returns an error if any of the following conditions are met:
/// - The bootstrap method cannot be found or resolved
/// - The method name or descriptor cannot be resolved
/// - The bootstrap method invocation fails
/// - Recursive call site resolution is detected
///
/// # References
///
/// - [JVMS §4.7.23](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.23)
/// - [JVMS §5.4.3.6](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.4.3.6)
async fn resolve_call_site(frame: &Frame, method_index: u16) -> Result<ResolvedCallSite> {
    let thread = frame.thread()?;
    let class_file = frame.class_file_arc();
    resolve_call_site_for_class_file(
        &thread,
        frame.class(),
        frame.method(),
        &class_file,
        frame.program_counter(),
        method_index,
    )
    .await
}

/// Resolves and caches the `CallSite` for an `invokedynamic` site identified by
/// `(current_class, current_method, bci)` using the exact `ClassFile` version of that frame.
///
/// `bci` is the raw JVM bytecode byte offset (matching `Frame::program_counter()` and `fast_jit`),
/// **not** a decoded instruction index.
pub(crate) async fn resolve_call_site_for_class_file(
    thread: &Arc<Thread>,
    current_class: &Arc<Class>,
    current_method: &Arc<ristretto_classloader::Method>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    bci: usize,
    method_index: u16,
) -> Result<ResolvedCallSite> {
    let key = CallSiteKey::new(current_class.clone(), current_method.clone(), bci);
    thread
        .vm()?
        .call_site_cache()
        .resolve_site_with_cache(thread, key, || {
            Box::pin(resolve_call_site_uncached_for_class_file(
                thread,
                current_class,
                class_file,
                method_index,
            ))
        })
        .await
}

/// Internal function that performs the actual call site resolution without caching.
#[expect(
    clippy::too_many_lines,
    reason = "performs full JVMS invokedynamic bootstrap resolution, linkage error wrapping, and ConstantCallSite constant extraction"
)]
async fn resolve_call_site_uncached_for_class_file(
    thread: &Arc<Thread>,
    current_class: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    method_index: u16,
) -> Result<ResolvedCallSite> {
    let constant_pool = &class_file.constant_pool;

    // Get the bootstrap method attribute name and type
    let (bootstrap_method_attr_index, name_and_type_index) =
        get_bootstrap_method_attribute_name_and_type(constant_pool, method_index)?;
    // 1.4 Validate that the entry contains:
    //     - name_and_type_index (method name and descriptor)
    let (bootstrap_method_attr_name_index, bootstrap_method_attr_descriptor_index) =
        constant_pool.try_get_name_and_type(name_and_type_index)?;
    let bootstrap_method_attr_name =
        constant_pool.try_get_utf8(*bootstrap_method_attr_name_index)?;
    let bootstrap_method_attr_descriptor_java =
        constant_pool.try_get_utf8(*bootstrap_method_attr_descriptor_index)?;
    let bootstrap_method_attr_descriptor = bootstrap_method_attr_descriptor_java.to_str_lossy();

    // Get the bootstrap method
    let bootstrap_method_attribute =
        get_bootstrap_method_attribute(current_class, class_file, bootstrap_method_attr_index)?;

    // 2.2 The bootstrap method entry contains:
    //     - bootstrap_method_ref (CONSTANT_MethodHandle_info index)
    //     - num_bootstrap_arguments (count of static arguments)
    //     - bootstrap_arguments[] (array of constant pool indices)
    let handle = resolve_method_handle_in_class_file(
        thread,
        current_class,
        class_file,
        bootstrap_method_attribute.bootstrap_method_ref,
    )
    .await?;

    // 3.2 Prepare method name and method type for the invokedynamic call site
    let method_name = thread
        .vm()?
        .string_pool()
        .intern_java_str(thread, bootstrap_method_attr_name)
        .await?;
    let method_type =
        get_method_type(thread, current_class, &bootstrap_method_attr_descriptor).await?;

    // 3.4 Resolve static arguments
    let static_arguments = resolve_static_bootstrap_arguments(
        thread,
        current_class,
        class_file,
        &bootstrap_method_attribute,
        &[],
    )
    .await?;

    let vm = thread.vm()?;
    let caller_lookup = if let Some(cached) = vm.call_site_cache().get_lookup(current_class) {
        cached
    } else {
        let lookup_class = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let lookup = thread
            .try_invoke(
                lookup_class.name(),
                "in(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandles$Lookup;",
                &[
                    lookup_class.static_value("IMPL_LOOKUP")?,
                    current_class.to_object(thread).await?,
                ],
            )
            .await?;
        vm.call_site_cache()
            .insert_lookup(current_class, lookup.clone());
        lookup
    };
    let mut raw_arguments = Vec::with_capacity(3 + static_arguments.len());
    raw_arguments.push(caller_lookup);
    raw_arguments.push(method_name);
    raw_arguments.push(method_type.clone());
    raw_arguments.extend(static_arguments);

    match Box::pin(invoke_call_site_bootstrap(
        thread,
        handle,
        raw_arguments,
        method_type,
    ))
    .await
    {
        Ok(site) => {
            if let Ok((param_types, ret_type)) =
                FieldType::parse_method_descriptor(bootstrap_method_attr_descriptor_java)
            {
                if let Some(value) =
                    try_extract_constant_call_site_value(&site, &param_types, ret_type.as_ref())
                {
                    return Ok(ResolvedCallSite::ConstantValue {
                        call_site: site,
                        value,
                    });
                }
                if let Some(plan) = Box::pin(try_extract_direct_constructor_plan(
                    thread,
                    current_class,
                    &site,
                    &param_types,
                    ret_type.as_ref(),
                ))
                .await?
                {
                    return Ok(ResolvedCallSite::DirectConstructor {
                        call_site: site,
                        plan,
                    });
                }
            }
            Ok(ResolvedCallSite::JavaCallSite(site))
        }
        Err(error) => {
            let cause = super::convert_error_to_throwable(thread, error).await?;
            let class = cause.as_object_ref()?.class().clone();
            let pass_through_class =
                if thread.vm()?.java_class_file_version() <= &ristretto_classfile::JAVA_8 {
                    "java/lang/BootstrapMethodError"
                } else {
                    "java/lang/Error"
                };
            if thread
                .class(pass_through_class)
                .await?
                .is_assignable_from(thread.as_ref(), &class)
                .await?
            {
                return Err(crate::Error::Throwable(cause));
            }
            let wrapped = thread
                .object(
                    "java/lang/BootstrapMethodError",
                    "Ljava/lang/String;Ljava/lang/Throwable;",
                    &[
                        "CallSite bootstrap method initialization exception"
                            .to_object(thread)
                            .await?,
                        cause,
                    ],
                )
                .await?;
            Err(crate::Error::Throwable(wrapped))
        }
    }
}

/// Extracts the immutable constant return value of a frozen standard `ConstantCallSite` whose
/// target is a pure 0-argument `BoundMethodHandle` constant (`constant_*` / `identity_*`).
pub(crate) fn try_extract_constant_value(
    target_mh: &Value,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> Option<Value> {
    if !param_types.is_empty() {
        return None;
    }
    let rt = ret_type?;
    let mh_obj = target_mh.as_object_ref().ok()?;
    let mh_class = mh_obj.class().name();
    let form = mh_obj.value("form").ok().filter(|v| !v.is_null())?;
    let form_ref = form.as_object_ref().ok()?;
    if form_ref.value("arity").ok().and_then(|v| v.as_i32().ok()) != Some(1) {
        return None;
    }
    let vmentry = form_ref.value("vmentry").ok().filter(|v| !v.is_null())?;
    let vmentry_name = vmentry
        .as_object_ref()
        .ok()?
        .value("name")
        .ok()?
        .as_string()
        .ok()?;

    let (expected_species, field_name) = match (vmentry_name.as_str(), rt) {
        ("constant_L" | "identity_L", FieldType::Object(_) | FieldType::Array(_)) => {
            ("java/lang/invoke/BoundMethodHandle$Species_L", "argL0")
        }
        (
            "constant_I" | "identity_I",
            FieldType::Base(
                BaseType::Boolean
                | BaseType::Byte
                | BaseType::Char
                | BaseType::Short
                | BaseType::Int,
            ),
        ) => ("java/lang/invoke/BoundMethodHandle$Species_I", "argI0"),
        ("constant_J" | "identity_J", FieldType::Base(BaseType::Long)) => {
            ("java/lang/invoke/BoundMethodHandle$Species_J", "argJ0")
        }
        ("constant_F" | "identity_F", FieldType::Base(BaseType::Float)) => {
            ("java/lang/invoke/BoundMethodHandle$Species_F", "argF0")
        }
        ("constant_D" | "identity_D", FieldType::Base(BaseType::Double)) => {
            ("java/lang/invoke/BoundMethodHandle$Species_D", "argD0")
        }
        _ => return None,
    };
    if mh_class != expected_species {
        return None;
    }
    let val = mh_obj.value(field_name).ok()?;
    match (rt, &val) {
        (FieldType::Base(BaseType::Boolean), Value::Int(v)) => Some(Value::Int(v & 1)),
        (FieldType::Base(BaseType::Byte), Value::Int(v)) => Some(Value::Int((v << 24) >> 24)),
        (FieldType::Base(BaseType::Char), Value::Int(v)) => Some(Value::Int(v & 0xFFFF)),
        (FieldType::Base(BaseType::Short), Value::Int(v)) => Some(Value::Int((v << 16) >> 16)),
        (FieldType::Base(BaseType::Int), Value::Int(_))
        | (FieldType::Base(BaseType::Long), Value::Long(_))
        | (FieldType::Base(BaseType::Float), Value::Float(_))
        | (FieldType::Base(BaseType::Double), Value::Double(_))
        | (FieldType::Object(_) | FieldType::Array(_), Value::Object(_)) => Some(val),
        _ => None,
    }
}

fn try_extract_constant_call_site_value(
    site: &Value,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> Option<Value> {
    if !param_types.is_empty() {
        return None;
    }
    let obj = site.as_object_ref().ok()?;
    if obj.class().name() != "java/lang/invoke/ConstantCallSite" {
        return None;
    }
    let is_frozen = obj
        .value("isFrozen")
        .ok()
        .and_then(|v| v.as_bool().ok())
        .unwrap_or(false);
    if !is_frozen {
        return None;
    }
    let target = obj.value("target").ok().filter(|v| !v.is_null())?;
    try_extract_constant_value(&target, param_types, ret_type)
}

fn is_mh_holder_class(name: &str) -> bool {
    matches!(
        name,
        "java/lang/invoke/DirectMethodHandle$Holder"
            | "java/lang/invoke/DelegatingMethodHandle$Holder"
            | "java/lang/invoke/Invokers$Holder"
            | "java/lang/invoke/LambdaForm$Holder"
            | "java/lang/invoke/MethodHandle"
    ) || name.starts_with("java/lang/invoke/LambdaForm$")
}

fn extract_method_type_ptypes(mt: &Value) -> Option<Vec<Value>> {
    let mt_obj = mt.as_object_ref().ok()?;
    if mt_obj.class().name() != "java/lang/invoke/MethodType" {
        return None;
    }
    let ptypes = mt_obj.value("ptypes").ok()?;
    if ptypes.is_null() {
        return None;
    }
    let pref = ptypes.as_reference().ok()?;
    let (_, elems) = pref.as_class_vec_ref().ok()?;
    Some(elems)
}

fn extract_member_ptype_mirrors(member: &Value) -> Option<Vec<Value>> {
    let m_obj = member.as_object_ref().ok()?;
    let mtype = m_obj.value("type").ok()?;
    if mtype.is_null() {
        return None;
    }
    extract_method_type_ptypes(&mtype)
}

fn is_aload_0(ins: &Instruction) -> bool {
    matches!(ins, Instruction::Aload_0 | Instruction::Aload(0))
}

fn param_load_slot(ins: &Instruction) -> Option<(u16, u8)> {
    // Returns (local_slot, category): 0=Ref, 1=Int, 2=Long, 3=Float, 4=Double
    match *ins {
        Instruction::Aload_1 => Some((1, 0)),
        Instruction::Aload_2 => Some((2, 0)),
        Instruction::Aload_3 => Some((3, 0)),
        Instruction::Aload(s) => Some((u16::from(s), 0)),
        Instruction::Aload_w(s) => Some((s, 0)),
        Instruction::Iload_1 => Some((1, 1)),
        Instruction::Iload_2 => Some((2, 1)),
        Instruction::Iload_3 => Some((3, 1)),
        Instruction::Iload(s) => Some((u16::from(s), 1)),
        Instruction::Iload_w(s) => Some((s, 1)),
        Instruction::Lload_1 => Some((1, 2)),
        Instruction::Lload_2 => Some((2, 2)),
        Instruction::Lload_3 => Some((3, 2)),
        Instruction::Lload(s) => Some((u16::from(s), 2)),
        Instruction::Lload_w(s) => Some((s, 2)),
        Instruction::Fload_1 => Some((1, 3)),
        Instruction::Fload_2 => Some((2, 3)),
        Instruction::Fload_3 => Some((3, 3)),
        Instruction::Fload(s) => Some((u16::from(s), 3)),
        Instruction::Fload_w(s) => Some((s, 3)),
        Instruction::Dload_1 => Some((1, 4)),
        Instruction::Dload_2 => Some((2, 4)),
        Instruction::Dload_3 => Some((3, 4)),
        Instruction::Dload(s) => Some((u16::from(s), 4)),
        Instruction::Dload_w(s) => Some((s, 4)),
        _ => None,
    }
}

const fn field_kind_load_cat(kind: FlatFieldKind) -> u8 {
    match kind {
        FlatFieldKind::Reference => 0,
        FlatFieldKind::Boolean
        | FlatFieldKind::Byte
        | FlatFieldKind::Char
        | FlatFieldKind::Short
        | FlatFieldKind::Int => 1,
        FlatFieldKind::Long => 2,
        FlatFieldKind::Float => 3,
        FlatFieldKind::Double => 4,
    }
}

const fn field_type_load_cat(ft: &FieldType) -> u8 {
    match ft {
        FieldType::Object(_) | FieldType::Array(_) => 0,
        FieldType::Base(BaseType::Long) => 2,
        FieldType::Base(BaseType::Float) => 3,
        FieldType::Base(BaseType::Double) => 4,
        FieldType::Base(_) => 1,
    }
}

/// Checks if `ctor_method` on `target_class` is a pure `Object`-subclass field initializer
/// consisting strictly of one `aload_0; invokespecial java/lang/Object.<init>()V` and zero-or-more
/// `aload_0; <load param>; putfield <own instance field>` triples, ending in `return`, with no
/// exception handlers, branches, or other calls.
fn analyze_trivial_constructor(
    target_class: &Arc<Class>,
    ctor_method: &ristretto_classloader::Method,
    ctor_params: &[FieldType],
) -> Option<Arc<[TrivialCtorFieldStore]>> {
    if !ctor_method.exception_table().is_empty()
        || ctor_method
            .access_flags()
            .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
        || ctor_method.is_native()
        || target_class.declares_finalizer()
    {
        return None;
    }
    let parent = target_class.parent().ok()??;
    if parent.name() != "java/lang/Object" {
        return None;
    }
    let code = ctor_method.code();
    if code.len() < 3 || !matches!(code.last(), Some(Instruction::Return)) {
        return None;
    }

    // Map local slot -> (param_index, load_category) starting at slot 1 (slot 0 is `this`).
    let mut slot_map: Vec<(u16, u16, u8)> = Vec::with_capacity(ctor_params.len());
    let mut slot = 1u16;
    for (idx, ft) in ctor_params.iter().enumerate() {
        let p_idx = u16::try_from(idx).ok()?;
        let cat = field_type_load_cat(ft);
        slot_map.push((slot, p_idx, cat));
        let width = if matches!(ft, FieldType::Base(BaseType::Long | BaseType::Double)) {
            2
        } else {
            1
        };
        slot = slot.checked_add(width)?;
    }

    let cf = ctor_method
        .class_file()
        .cloned()
        .unwrap_or_else(|| target_class.current_class_file());
    let cp = &cf.constant_pool;
    let body = code.get(..code.len() - 1)?;
    let mut pos = 0usize;
    let mut saw_super_init = false;
    let mut stores: Vec<TrivialCtorFieldStore> = Vec::with_capacity(ctor_params.len());

    while pos < body.len() {
        if !is_aload_0(body.get(pos)?) {
            return None;
        }
        if let Some(Instruction::Invokespecial(mref_cp)) = body.get(pos + 1) {
            if saw_super_init {
                return None;
            }
            let (cls_idx, nat_idx) = cp.try_get_method_ref(*mref_cp).ok()?;
            let cls_name = cp.try_get_class(*cls_idx).ok()?;
            let (m_name_idx, m_desc_idx) = cp.try_get_name_and_type(*nat_idx).ok()?;
            let m_name = cp.try_get_utf8(*m_name_idx).ok()?;
            let m_desc = cp.try_get_utf8(*m_desc_idx).ok()?;
            if cls_name.as_str() != Some("java/lang/Object")
                || m_name.as_str() != Some("<init>")
                || m_desc.as_str() != Some("()V")
            {
                return None;
            }
            saw_super_init = true;
            pos += 2;
            continue;
        }
        let (load_slot, load_cat) = param_load_slot(body.get(pos + 1)?)?;
        let &(_, param_index, param_cat) = slot_map.iter().find(|&&(s, _, _)| s == load_slot)?;
        if param_cat != load_cat {
            return None;
        }
        let Instruction::Putfield(fref_cp) = *body.get(pos + 2)? else {
            return None;
        };
        let (f_cls_idx, f_nat_idx) = cp.try_get_field_ref(fref_cp).ok()?;
        let f_cls_name = cp.try_get_class(*f_cls_idx).ok()?;
        if f_cls_name.as_str() != Some(target_class.name()) {
            return None;
        }
        let (f_name_idx, f_desc_idx) = cp.try_get_name_and_type(*f_nat_idx).ok()?;
        let f_name = cp.try_get_utf8(*f_name_idx).ok()?;
        let f_desc = cp.try_get_utf8(*f_desc_idx).ok()?;
        let field = target_class.declared_field(f_name.as_str()?).ok()?;
        if field.access_flags().contains(FieldAccessFlags::STATIC)
            || field.field_type().descriptor() != f_desc.as_str()?
        {
            return None;
        }
        let f_slot = target_class.field_storage_slot(&field).ok()?;
        let (byte_offset, kind) = target_class.field_byte_offset(f_slot).ok()?;
        if field_kind_load_cat(kind) != load_cat {
            return None;
        }
        let is_volatile = field.access_flags().contains(FieldAccessFlags::VOLATILE);
        stores.push(TrivialCtorFieldStore {
            param_index,
            byte_offset,
            kind,
            is_volatile,
        });
        pos += 3;
    }

    saw_super_init.then(|| Arc::from(stores))
}

#[expect(
    clippy::too_many_lines,
    reason = "validates frozen ConstantCallSite DirectMethodHandle$Constructor target, signature, layout, and trivial stores"
)]
async fn try_extract_direct_constructor_plan(
    thread: &Arc<Thread>,
    caller_class: &Arc<Class>,
    site: &Value,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> Result<Option<Arc<DirectConstructorPlan>>> {
    if param_types.is_empty() || !matches!(ret_type, Some(FieldType::Object(_))) {
        return Ok(None);
    }
    let Ok(param_count) = u16::try_from(param_types.len()) else {
        return Ok(None);
    };
    let (instance_class_val, init_member, mh_ptype_mirrors) = {
        let Ok(site_obj) = site.as_object_ref() else {
            return Ok(None);
        };
        if site_obj.class().name() != "java/lang/invoke/ConstantCallSite" {
            return Ok(None);
        }
        if !site_obj
            .value("isFrozen")
            .ok()
            .and_then(|v| v.as_bool().ok())
            .unwrap_or(false)
        {
            return Ok(None);
        }
        let Ok(target_mh) = site_obj.value("target") else {
            return Ok(None);
        };
        if target_mh.is_null() {
            return Ok(None);
        }
        let Ok(mh_obj) = target_mh.as_object_ref() else {
            return Ok(None);
        };
        if mh_obj.class().name() != "java/lang/invoke/DirectMethodHandle$Constructor" {
            return Ok(None);
        }
        let Ok(ic) = mh_obj.value("instanceClass") else {
            return Ok(None);
        };
        let Ok(im) = mh_obj.value("initMethod") else {
            return Ok(None);
        };
        if ic.is_null() || im.is_null() {
            return Ok(None);
        }
        let mh_ptypes = mh_obj
            .value("type")
            .ok()
            .and_then(|mt| extract_method_type_ptypes(&mt));
        (ic, im, mh_ptypes)
    };

    let Ok(target_class) =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &instance_class_val)
            .await
    else {
        return Ok(None);
    };
    if target_class.is_unloadable()
        || target_class.declares_finalizer()
        || is_mh_holder_class(target_class.name())
        || super::check_new_target(&target_class).is_err()
    {
        return Ok(None);
    }
    let layout = target_class.instance_layout()?;
    let alloc_size = layout.instance_size;
    if layout.reference_kind.is_some()
        || (alloc_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
    {
        return Ok(None);
    }

    let (init_clazz_val, init_name, member_descriptor) = {
        let Ok(im_obj) = init_member.as_object_ref() else {
            return Ok(None);
        };
        let Ok(clazz) = im_obj.value("clazz") else {
            return Ok(None);
        };
        let Ok(name) = im_obj.value("name").and_then(|v| v.as_string()) else {
            return Ok(None);
        };
        let Some(desc) = bsm_member_descriptor_sync(&im_obj) else {
            return Ok(None);
        };
        (clazz, name, desc)
    };
    if init_name != "<init>" {
        return Ok(None);
    }
    let Ok(init_class) =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &init_clazz_val)
            .await
    else {
        return Ok(None);
    };
    if !Arc::ptr_eq(&init_class, &target_class) {
        return Ok(None);
    }

    let member_desc_java = JavaStr::cow_from_str(&member_descriptor);
    let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&member_desc_java) else {
        return Ok(None);
    };
    if m_ret.is_some() || m_params.len() != param_types.len() {
        return Ok(None);
    }
    let init_ptype_mirrors = extract_member_ptype_mirrors(&init_member);
    for (idx, (mp, ip)) in m_params.iter().zip(param_types.iter()).enumerate() {
        let mp_mirror = init_ptype_mirrors.as_ref().and_then(|m| m.get(idx));
        let ip_mirror = mh_ptype_mirrors.as_ref().and_then(|m| m.get(idx));
        if mp == ip {
            if matches!(mp, FieldType::Base(_)) {
                continue;
            }
            if matches!(mp, FieldType::Object(n) if n.as_str() == Some("java/lang/Object")) {
                continue;
            }
            if let (Some(Value::Object(Some(a))), Some(Value::Object(Some(b)))) =
                (mp_mirror, ip_mirror)
                && a.header_ptr() == b.header_ptr()
            {
                continue;
            }
        }
        let (
            FieldType::Object(_) | FieldType::Array(_),
            FieldType::Object(_) | FieldType::Array(_),
        ) = (mp, ip)
        else {
            return Ok(None);
        };
        let mp_name = match mp {
            FieldType::Object(n) => n.to_str_lossy().into_owned(),
            FieldType::Array(_) => mp.descriptor(),
            FieldType::Base(_) => return Ok(None),
        };
        if mp_name != "java/lang/Object" {
            let ip_name = match ip {
                FieldType::Object(n) => n.to_str_lossy().into_owned(),
                FieldType::Array(_) => ip.descriptor(),
                FieldType::Base(_) => return Ok(None),
            };
            let mp_cls = if let Some(m) = mp_mirror
                && !m.is_null()
            {
                ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, m)
                    .await
                    .ok()
            } else {
                let j = JavaStr::cow_from_str(&mp_name);
                thread.load_referenced_class(&target_class, &j).await.ok()
            };
            let ip_cls = if let Some(m) = ip_mirror
                && !m.is_null()
            {
                ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, m)
                    .await
                    .ok()
            } else {
                let j = JavaStr::cow_from_str(&ip_name);
                thread.load_referenced_class(caller_class, &j).await.ok()
            };
            let (Some(mp_cls), Some(ip_cls)) = (mp_cls, ip_cls) else {
                return Ok(None);
            };
            if !Arc::ptr_eq(&mp_cls, &ip_cls)
                && !mp_cls.is_assignable_from(&**thread, &ip_cls).await?
            {
                return Ok(None);
            }
        }
    }

    let Ok(resolved) = target_class.resolve_method("<init>", &member_descriptor) else {
        return Ok(None);
    };
    if resolved.method.is_static()
        || resolved.method.is_native()
        || resolved
            .method
            .access_flags()
            .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
        || !Arc::ptr_eq(&resolved.declaring_class, &target_class)
    {
        return Ok(None);
    }
    let vm = thread.vm()?;
    if vm.method_registry().has_any_entry(
        target_class.name(),
        resolved.method.name(),
        resolved.method.descriptor(),
    ) {
        return Ok(None);
    }
    let type_id = target_class.gc_type_id(vm.garbage_collector())?;
    if type_id == 0 {
        return Ok(None);
    }
    let trivial_stores = analyze_trivial_constructor(&target_class, &resolved.method, &m_params);
    let freeze_final_fields = target_class.has_final_instance_fields();
    Ok(Some(Arc::new(DirectConstructorPlan {
        target_class,
        ctor_method: resolved.method,
        type_id,
        alloc_size,
        param_count,
        freeze_final_fields,
        trivial_stores,
    })))
}

fn read_standard_call_site_target(site: &Value) -> Option<Value> {
    let obj = site.as_object_ref().ok()?;
    match obj.class().name() {
        "java/lang/invoke/ConstantCallSite" => {
            let frozen = obj
                .value("isFrozen")
                .ok()
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(false);
            frozen
                .then(|| obj.value("target").ok())
                .flatten()
                .filter(|v| !v.is_null())
        }
        "java/lang/invoke/MutableCallSite" => obj.value("target").ok().filter(|v| !v.is_null()),
        "java/lang/invoke/VolatileCallSite" => {
            let slot = obj.class().object_field_offset("target").ok()?;
            obj.value_at_slot_ordered(slot, std::sync::atomic::Ordering::SeqCst)
                .ok()
                .filter(|v| !v.is_null())
        }
        _ => None,
    }
}

/// Reads `CallSite.target` directly for standard JDK `CallSite` implementations, falling back to
/// `CallSite.getTarget()` for custom `CallSite` subclasses or unfrozen `ConstantCallSite`.
async fn get_call_site_target(thread: &Arc<Thread>, call_site: &Value) -> Result<Value> {
    if let Some(target) = read_standard_call_site_target(call_site) {
        return Ok(target);
    }
    thread
        .try_invoke(
            "java/lang/invoke/CallSite",
            "getTarget()Ljava/lang/invoke/MethodHandle;",
            std::slice::from_ref(call_site),
        )
        .await
}

fn bsm_member_descriptor_sync(
    member: &ristretto_classloader::FlatObjectView<'_>,
) -> Option<String> {
    if let Ok(mtype) = member.value("type")
        && !mtype.is_null()
    {
        if let Ok(s) = mtype.as_string() {
            return Some(s);
        }
        if let Ok(mt) = mtype.as_object_ref()
            && mt.class().name() == "java/lang/invoke/MethodType"
        {
            if let Ok(cached) = mt.value("methodDescriptor")
                && !cached.is_null()
                && let Ok(s) = cached.as_string()
            {
                return Some(s);
            }
            let rtype = mt.value("rtype").ok()?;
            let rname = rtype
                .as_object_ref()
                .ok()?
                .value("name")
                .ok()?
                .as_string()
                .ok()?;
            let mut desc = String::with_capacity(64);
            desc.push('(');
            if let Ok(ptypes) = mt.value("ptypes")
                && !ptypes.is_null()
                && let Ok(pref) = ptypes.as_reference()
                && let Ok((_, elems)) = pref.as_class_vec_ref()
            {
                for elem in elems {
                    let pname = elem
                        .as_object_ref()
                        .ok()?
                        .value("name")
                        .ok()?
                        .as_string()
                        .ok()?;
                    desc.push_str(&Class::convert_to_descriptor(&pname));
                }
            }
            desc.push(')');
            desc.push_str(&Class::convert_to_descriptor(&rname));
            return Some(desc);
        }
    }
    member.value("descriptor").ok()?.as_string().ok()
}

/// Fast-path direct static invocation for standard `DirectMethodHandle` (and `AsVarargsCollector`
/// wrapping one) bootstrap methods, bypassing `MethodHandle.invokeWithArguments`'s
/// `genericMethodType`/`spreadInvoker`/`asType` adapter overhead while preserving exact JVM
/// assignability, varargs packing, and exception semantics.
#[expect(
    clippy::too_many_lines,
    reason = "validates direct static BSM target, checks reference assignability, packs varargs, and invokes directly"
)]
async fn try_invoke_direct_static_bsm(
    thread: &Arc<Thread>,
    handle: &Value,
    raw_args: &[Value],
) -> Result<Option<Value>> {
    let (inner_handle, is_varargs) = {
        let Ok(obj) = handle.as_object_ref() else {
            return Ok(None);
        };
        if obj.class().name() == "java/lang/invoke/MethodHandleImpl$AsVarargsCollector" {
            let Ok(target) = obj.value("target") else {
                return Ok(None);
            };
            if target.is_null() {
                return Ok(None);
            }
            (target, true)
        } else {
            (handle.clone(), false)
        }
    };

    let (clazz_val, bsm_name, bsm_desc, flags) = {
        let Ok(obj) = inner_handle.as_object_ref() else {
            return Ok(None);
        };
        if obj.class().name() != "java/lang/invoke/DirectMethodHandle" {
            return Ok(None);
        }
        let Ok(member_val) = obj.value("member") else {
            return Ok(None);
        };
        if member_val.is_null() {
            return Ok(None);
        }
        let Ok(member) = member_val.as_object_ref() else {
            return Ok(None);
        };
        let Ok(clazz) = member.value("clazz") else {
            return Ok(None);
        };
        let Ok(name) = member.value("name").and_then(|v| v.as_string()) else {
            return Ok(None);
        };
        let Some(desc) = bsm_member_descriptor_sync(&member) else {
            return Ok(None);
        };
        let Ok(flags) = member.value("flags").and_then(|v| v.as_i32()) else {
            return Ok(None);
        };
        (clazz, name, desc, flags)
    };

    let ref_kind_bits = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let Ok(ref_kind_byte) = u8::try_from(ref_kind_bits) else {
        return Ok(None);
    };
    let Ok(ref_kind) = ReferenceKind::try_from(ref_kind_byte) else {
        return Ok(None);
    };
    if ref_kind != ReferenceKind::InvokeStatic {
        return Ok(None);
    }

    let Ok(bsm_class) =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &clazz_val).await
    else {
        return Ok(None);
    };
    let Ok(resolved) = bsm_class.resolve_method(&bsm_name, &bsm_desc) else {
        return Ok(None);
    };
    if !resolved.method.is_static()
        || !matches!(
            resolved.method.return_type(),
            Some(FieldType::Object(_) | FieldType::Array(_))
        )
    {
        return Ok(None);
    }
    let param_types = resolved.method.parameters();

    // Extract the exact `Class<?>` mirrors from `inner_handle`'s `MethodType.ptypes` so
    // assignability checks and varargs array construction respect the BSM's defining loader
    // rather than resolving by string name against the system class loader.
    let ptype_mirrors: Vec<Value> = {
        let Ok(obj) = inner_handle.as_object_ref() else {
            return Ok(None);
        };
        let Ok(mt_val) = obj.value("type") else {
            return Ok(None);
        };
        if mt_val.is_null() {
            return Ok(None);
        }
        let Ok(mt_obj) = mt_val.as_object_ref() else {
            return Ok(None);
        };
        let Ok(ptypes_val) = mt_obj.value("ptypes") else {
            return Ok(None);
        };
        let Ok(ptypes_ref) = ptypes_val.as_reference() else {
            return Ok(None);
        };
        let Ok((_, mirrors)) = ptypes_ref.as_class_vec_ref() else {
            return Ok(None);
        };
        mirrors
    };
    if ptype_mirrors.len() != param_types.len() {
        return Ok(None);
    }
    let mut param_classes: Vec<Arc<Class>> = Vec::with_capacity(ptype_mirrors.len());
    for mirror in &ptype_mirrors {
        let Ok(cls) =
            ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, mirror).await
        else {
            return Ok(None);
        };
        param_classes.push(cls);
    }

    let is_ref_arg_assignable =
        |arg: &Value, expected_cls: &Arc<Class>| -> Option<Option<Arc<Class>>> {
            if expected_cls.is_primitive() {
                return None;
            }
            if arg.is_null() || expected_cls.name() == "java/lang/Object" {
                return Some(None);
            }
            let arg_cls = match arg {
                Value::Object(Some(gc_obj)) => gc_obj.object_class().ok()?,
                _ => return None,
            };
            if Arc::ptr_eq(&arg_cls, expected_cls) {
                return Some(None);
            }
            Some(Some(arg_cls))
        };

    let direct_args = if is_varargs {
        let Some((last_cls, fixed_classes)) = param_classes.split_last() else {
            return Ok(None);
        };
        if !last_cls.is_array() {
            return Ok(None);
        }
        let Ok(elem_cls) = thread.array_component_class(last_cls).await else {
            return Ok(None);
        };
        if elem_cls.is_primitive() {
            return Ok(None);
        }
        let fixed_count = fixed_classes.len();
        let (Some(fixed_slice), Some(trailing_slice)) =
            (raw_args.get(..fixed_count), raw_args.get(fixed_count..))
        else {
            return Ok(None);
        };
        // Single trailing null or array argument may pass directly as the varargs array in
        // `AsVarargsCollector`; defer that edge case to `invokeWithArguments`.
        if raw_args.len() == param_classes.len()
            && let Some(last_arg) = raw_args.last()
            && (last_arg.is_null()
                || last_arg
                    .as_reference()
                    .is_ok_and(|r| !matches!(&*r, ristretto_classloader::FlatReference::Object(_))))
        {
            return Ok(None);
        }
        for (arg, expected_cls) in fixed_slice.iter().zip(fixed_classes.iter()) {
            let Some(need_check) = is_ref_arg_assignable(arg, expected_cls) else {
                return Ok(None);
            };
            if let Some(arg_cls) = need_check
                && !expected_cls.is_assignable_from(&**thread, &arg_cls).await?
            {
                return Ok(None);
            }
        }
        if elem_cls.name() != "java/lang/Object" && !trailing_slice.is_empty() {
            for arg in trailing_slice {
                let Some(need_check) = is_ref_arg_assignable(arg, &elem_cls) else {
                    return Ok(None);
                };
                if let Some(arg_cls) = need_check
                    && !elem_cls.is_assignable_from(&**thread, &arg_cls).await?
                {
                    return Ok(None);
                }
            }
        }
        let array_ref = Reference::try_from((last_cls.clone(), trailing_slice.to_vec()))?;
        let packed =
            Value::try_new_object_async(thread.vm()?.garbage_collector(), array_ref).await?;
        let mut args = Vec::with_capacity(fixed_count + 1);
        args.extend_from_slice(fixed_slice);
        args.push(packed);
        args
    } else {
        if raw_args.len() != param_classes.len() {
            return Ok(None);
        }
        for (arg, expected_cls) in raw_args.iter().zip(param_classes.iter()) {
            let Some(need_check) = is_ref_arg_assignable(arg, expected_cls) else {
                return Ok(None);
            };
            if let Some(arg_cls) = need_check
                && !expected_cls.is_assignable_from(&**thread, &arg_cls).await?
            {
                return Ok(None);
            }
        }
        raw_args.to_vec()
    };

    if !resolved.declaring_class.is_initialized()? {
        thread.initialize_class(&resolved.declaring_class).await?;
    }
    let result = thread
        .try_execute(&resolved.declaring_class, &resolved.method, &direct_args)
        .await?;
    Ok(Some(result))
}

/// Invoke the bootstrap and check the target before publishing the call site.
async fn invoke_call_site_bootstrap(
    thread: &Arc<Thread>,
    handle: Value,
    raw_arguments: Vec<Value>,
    expected_type: Value,
) -> Result<Value> {
    let site = if let Some(direct) = Box::pin(try_invoke_direct_static_bsm(
        thread,
        &handle,
        &raw_arguments,
    ))
    .await?
    {
        direct
    } else {
        let array =
            Reference::try_from((thread.class("[Ljava/lang/Object;").await?, raw_arguments))?;
        let arguments =
            Value::try_new_object_async(thread.vm()?.garbage_collector(), array).await?;
        thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "invokeWithArguments([Ljava/lang/Object;)Ljava/lang/Object;",
                &[handle, arguments],
            )
            .await?
    };

    let site_is_call_site = if site.is_null() {
        false
    } else if let Ok(site_cls) = site.as_object_ref().map(|o| o.class().clone()) {
        if matches!(
            site_cls.name(),
            "java/lang/invoke/ConstantCallSite"
                | "java/lang/invoke/MutableCallSite"
                | "java/lang/invoke/VolatileCallSite"
        ) {
            true
        } else {
            let call_site = thread.class("java/lang/invoke/CallSite").await?;
            call_site.is_assignable_from(&**thread, &site_cls).await?
        }
    } else {
        false
    };
    if !site_is_call_site {
        let cause = thread
            .object(
                "java/lang/ClassCastException",
                "Ljava/lang/String;",
                &["CallSite bootstrap method failed to produce an instance of CallSite"],
            )
            .await?;
        return Err(crate::Error::Throwable(cause));
    }
    let target = get_call_site_target(thread, &site).await?;
    let direct_type = target
        .as_object_ref()
        .ok()
        .and_then(|obj| obj.value("type").ok())
        .filter(|ty| !ty.is_null());
    let actual_type = if let Some(ty) = direct_type {
        ty
    } else {
        thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "type()Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&target),
            )
            .await?
    };
    let matches = match (&actual_type, &expected_type) {
        (Value::Object(Some(a)), Value::Object(Some(b))) if a.ptr_eq(b) => true,
        _ => thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "equals(Ljava/lang/Object;)Z",
                &[actual_type, expected_type],
            )
            .await?
            .as_bool()?,
    };
    if !matches {
        return Err(crate::JavaError::WrongMethodTypeException(
            "CallSite target does not match the invokedynamic method type".into(),
        )
        .into());
    }
    Ok(site)
}

/// Executes the `invokedynamic` JVM instruction for dynamic method invocation.
///
/// The `invokedynamic` instruction is how Java supports dynamic languages and lambda
/// expressions. Unlike other invoke instructions, it does not statically link to a specific method
/// implementation. Instead, it:
///
/// 1. Resolves a call site object through a bootstrap method specified in the class file
/// 2. Dynamically links the call site to a target method implementation
/// 3. Executes the linked method with arguments from the operand stack
/// 4. Caches the linking for subsequent invocations of the same call site
///
/// This instruction enables several Java language features:
/// - Lambda expressions and method references
/// - Dynamic language support on the JVM
/// - Improved performance for interface method invocation
/// - Efficient implementation of functional interfaces
///
/// # Errors
///
/// Returns an error if the call site cannot be resolved, if the bootstrap method fails, or if the
/// target method handle cannot be invoked.
///
/// # References
///
/// - [JVMS §6.5.invokedynamic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokedynamic)
#[inline]
pub(crate) async fn invokedynamic(
    frame: &Frame,
    stack: &mut OperandStack,
    method_index: u16,
) -> Result<ExecutionResult> {
    let thread = frame.thread()?;
    let current_class = frame.class();

    debug!(
        "invokedynamic: Starting for class '{}' at CP index {}",
        current_class.name(),
        method_index
    );

    // Step 1: Resolve the call site (this may be cached on subsequent calls)
    let call_site = match resolve_call_site(frame, method_index).await? {
        ResolvedCallSite::ConstantValue { value, .. } => {
            stack.push(value)?;
            return Ok(ExecutionResult::Continue);
        }
        ResolvedCallSite::DirectConstructor { plan, .. } => {
            let parameters = stack.drain_last(usize::from(plan.param_count));
            if !plan.target_class.is_initialized()? {
                thread.initialize_class(&plan.target_class).await?;
            }
            let vm = thread.vm()?;
            let gc = vm.garbage_collector();
            let new_obj = GcObject::try_new_instance_async(gc, &plan.target_class).await?;
            let can_use_trivial = !cfg!(feature = "execution-profile")
                && !crate::jvmti::any_field_watches_active()
                && plan.target_class.redefinition_version() == 0;
            if can_use_trivial && let Some(stores) = &plan.trivial_stores {
                let href = new_obj.heap_ref();
                let mut all_ok = true;
                for store in stores.iter() {
                    if let Some(arg_val) = parameters.get(usize::from(store.param_index)) {
                        let fv = FrameValue::from_value(arg_val);
                        if flat_fast::write_field(
                            gc,
                            href,
                            store.byte_offset,
                            store.kind,
                            fv,
                            store.is_volatile,
                            false,
                        )
                        .is_err()
                        {
                            all_ok = false;
                            break;
                        }
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok {
                    if plan.freeze_final_fields {
                        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
                    }
                    stack.push(Value::Object(Some(new_obj)))?;
                    return Ok(ExecutionResult::Continue);
                }
            }
            let new_val = Value::Object(Some(new_obj));
            let mut ctor_args = Vec::with_capacity(parameters.len() + 1);
            ctor_args.push(new_val.clone());
            ctor_args.extend(parameters);
            let _ = thread
                .execute(&plan.target_class, &plan.ctor_method, &ctor_args)
                .await?;
            stack.push(new_val)?;
            return Ok(ExecutionResult::Continue);
        }
        ResolvedCallSite::JavaCallSite(call_site) => call_site,
    };
    let target_method_handle = get_call_site_target(&thread, &call_site).await?;

    // Step 3: Get the method type to determine argument count and types
    let constant_pool = frame.constant_pool();
    let (_, name_and_type_index) =
        get_bootstrap_method_attribute_name_and_type(constant_pool, method_index)?;
    let (_, bootstrap_method_attr_descriptor_index) =
        constant_pool.try_get_name_and_type(name_and_type_index)?;
    let method_descriptor = constant_pool.try_get_utf8(*bootstrap_method_attr_descriptor_index)?;

    // Parse the method descriptor to determine argument count
    let (argument_types, return_type) = FieldType::parse_method_descriptor(method_descriptor)?;

    // Step 4: Get parameters from the operand stack
    let parameters = stack.drain_last(argument_types.len());

    // Step 5: Invoke the target MethodHandle
    let result = invoke_method_handle_for_indy(&thread, &target_method_handle, parameters).await?;

    // Step 6: Handle the return value based on the method descriptor
    if let Some(_return_type) = return_type {
        // Method has a return value; push it onto the operand stack
        stack.push(result)?;
    }

    Ok(ExecutionResult::Continue)
}

/// Invokes a resolved `CallSite` target `MethodHandle` with `parameters` via its `LambdaForm`
/// `vmentry` or direct `MemberName` member (shared by both the interpreter and Fast-JIT).
pub(crate) async fn invoke_method_handle_for_indy(
    thread: &Arc<Thread>,
    target_method_handle: &Value,
    mut parameters: Vec<Value>,
) -> Result<Value> {
    // Try to get the LambdaForm's vmentry first
    let (form, member) = {
        let mh_ref = target_method_handle.as_object_ref()?;
        let form = mh_ref.value("form").ok();
        let member = mh_ref.value("member").ok();
        (form, member)
    };

    if let Some(form_val) = &form
        && !form_val.is_null()
    {
        let vmentry = {
            let form_ref = form_val.as_object_ref()?;
            form_ref.value("vmentry").ok()
        };

        if let Some(vmentry_val) = &vmentry
            && !vmentry_val.is_null()
        {
            // Prepend the MethodHandle to parameters for LambdaForm invocation
            parameters.insert(0, target_method_handle.clone());
            call_method_handle_target(thread.clone(), vmentry_val, parameters).await
        } else if let Some(member_val) = &member
            && !member_val.is_null()
        {
            call_method_handle_target(thread.clone(), member_val, parameters).await
        } else {
            Err(
                BootstrapMethodError("MethodHandle has neither vmentry nor member".to_string())
                    .into(),
            )
        }
    } else if let Some(member_val) = &member
        && !member_val.is_null()
    {
        call_method_handle_target(thread.clone(), member_val, parameters).await
    } else {
        Err(BootstrapMethodError("MethodHandle has neither vmentry nor member".to_string()).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::Instruction;
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, Field, FieldAccessFlags, JAVA_7, Method, MethodAccessFlags,
        ReferenceKind,
    };

    #[tokio::test]
    async fn cache_linkage_errors_from_bootstrap_handles_and_arguments() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("MissingBootstrapCaller")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let method = pool.add_method_ref(super_class, "absentBootstrap", "()Ljava/lang/Object;")?;
        let missing_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, method)?;
        let bootstraps = pool.add_class("java/lang/invoke/ConstantBootstraps")?;
        let cast = pool.add_method_ref(bootstraps, "explicitCast",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/Object;")?;
        let cast = pool.add_method_handle(ReferenceKind::InvokeStatic, cast)?;
        let name_index = pool.add_utf8("BootstrapMethods")?;
        let bad_bootstrap = pool.add_dynamic(0, "badBootstrap", "I")?;
        let bad_argument = pool.add_dynamic(1, "badArgument", "I")?;
        let caller = Class::from(
            None,
            ClassFile {
                this_class,
                super_class,
                constant_pool: pool,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index,
                    methods: vec![
                        BootstrapMethod {
                            bootstrap_method_ref: missing_handle,
                            arguments: vec![],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: cast,
                            arguments: vec![missing_handle],
                        },
                    ],
                }],
                ..Default::default()
            },
        )?;
        thread.register_class(caller.clone()).await?;
        let entries = vm.resolved_constants.for_class(&caller);
        for index in [bad_bootstrap, bad_argument] {
            let cf = caller.current_class_file();
            let error = resolve_dynamic_constant_in_class_file(&thread, &caller, &cf, index, &[])
                .await
                .unwrap_err();
            let crate::Error::Throwable(cause) = error else {
                panic!("unexpected error: {error}")
            };
            assert_eq!(
                cause.as_object_ref()?.class().name(),
                "java/lang/NoSuchMethodError"
            );
            assert!(matches!(
                entries
                    .get(index)
                    .and_then(|entry| entry.get())
                    .map(Box::as_ref),
                Some(Err(_))
            ));
        }
        Ok(())
    }

    async fn call_site_target(thread: &Arc<Thread>, call_site: &ResolvedCallSite) -> Result<Value> {
        let ResolvedCallSite::JavaCallSite(call_site) = call_site else {
            return Err(crate::Error::InternalError(
                "expected JavaCallSite in test helper".to_owned(),
            ));
        };
        thread
            .try_invoke(
                "java/lang/invoke/CallSite",
                "getTarget()Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(call_site),
            )
            .await
    }

    async fn register_test_class(
        thread: &Arc<Thread>,
        class_file: ClassFile<'static>,
    ) -> Result<Arc<Class>> {
        let class = Class::from(None, class_file)?;
        class.set_parent(Some(thread.class("java/lang/Object").await?))?;
        thread.register_class(class.clone()).await?;
        Ok(class)
    }

    fn make_method(
        pool: &mut ConstantPool<'static>,
        access_flags: MethodAccessFlags,
        name: &str,
        descriptor: &str,
        max_stack: u16,
        max_locals: u16,
        code: Vec<Instruction>,
    ) -> Result<Method> {
        let code_attr_name = pool.add_utf8("Code")?;
        let name_index = pool.add_utf8(name)?;
        let descriptor_index = pool.add_utf8(descriptor)?;
        Ok(Method {
            access_flags,
            name_index,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_attr_name,
                max_stack,
                max_locals,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    }

    #[tokio::test]
    async fn unified_string_concat_handles_all_primitives_objects_null_and_char_array() -> Result<()>
    {
        let (vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("UnifiedConcatTestHost")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let bsm_owner = pool.add_class("java/lang/invoke/StringConcatFactory")?;
        let bsm_mref = pool.add_method_ref(
            bsm_owner,
            "makeConcatWithConstants",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let recipe = pool.add_string(
            "[\u{0002}] \u{0001},\u{0001},\u{0001},\u{0001},\u{0001},\u{0001},\u{0001},\u{0001},\u{0001},\u{0001},\u{0001} (\u{0002})",
        )?;
        let c1 = pool.add_string("HDR")?;
        let c2 = pool.add_integer(42)?;
        let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;
        let desc = "(ZBSCIJFDLjava/lang/String;Ljava/lang/Object;[C)Ljava/lang/String;";
        let indy_idx = pool.add_invoke_dynamic(0, "makeConcatWithConstants", desc)?;
        let host = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr_name,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: bsm_handle,
                        arguments: vec![recipe, c1, c2],
                    }],
                }],
                ..Default::default()
            },
        )
        .await?;

        let cf = host.current_class_file();
        let site = resolve_call_site_uncached_for_class_file(&thread, &host, &cf, indy_idx).await?;
        let target = call_site_target(&thread, &site).await?;

        let chars = Value::new_object(vm.garbage_collector(), Reference::from(vec!['a', 'b']));
        let hello = "hi".to_object(&thread).await?;
        let out = invoke_method_handle_for_indy(
            &thread,
            &target,
            vec![
                Value::from(true),
                Value::Int(-7),
                Value::Int(300),
                Value::Int(i32::from(b'Z')),
                Value::Int(123_456),
                Value::Long(9_000_000_000),
                Value::Float(1.5),
                Value::Double(2.25),
                hello,
                Value::Object(None),
                chars,
            ],
        )
        .await?
        .as_string()?;

        assert!(
            out.starts_with("[HDR] true,-7,300,Z,123456,9000000000,1.5,2.25,hi,null,[C@")
                && out.ends_with(" (42)"),
            "unexpected concat result: {out}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn unified_string_concat_make_concat_and_bootstrap_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("UnifiedConcatSimpleHost")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let bsm_owner = pool.add_class("java/lang/invoke/StringConcatFactory")?;
        let make_concat_mref = pool.add_method_ref(
            bsm_owner,
            "makeConcat",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?;
        let make_concat_handle =
            pool.add_method_handle(ReferenceKind::InvokeStatic, make_concat_mref)?;
        let make_const_mref = pool.add_method_ref(
            bsm_owner,
            "makeConcatWithConstants",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
        )?;
        let make_const_handle =
            pool.add_method_handle(ReferenceKind::InvokeStatic, make_const_mref)?;
        let bad_recipe = pool.add_string("\u{0001}")?;
        let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;
        let desc = "(Ljava/lang/String;I)Ljava/lang/String;";
        let ok_indy = pool.add_invoke_dynamic(0, "makeConcat", desc)?;
        let bad_indy = pool.add_invoke_dynamic(1, "makeConcatWithConstants", desc)?;
        let dummy_method = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "dummy",
            "()V",
            0,
            0,
            vec![Instruction::Return],
        )?;
        let host = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                methods: vec![dummy_method],
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr_name,
                    methods: vec![
                        BootstrapMethod {
                            bootstrap_method_ref: make_concat_handle,
                            arguments: Vec::new(),
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: make_const_handle,
                            arguments: vec![bad_recipe],
                        },
                    ],
                }],
                ..Default::default()
            },
        )
        .await?;

        let cf = host.current_class_file();
        let method = host.try_get_method("dummy", "()V")?;
        let site =
            resolve_call_site_for_class_file(&thread, &host, &method, &cf, 0, ok_indy).await?;
        let target = call_site_target(&thread, &site).await?;
        let null_and_num = invoke_method_handle_for_indy(
            &thread,
            &target,
            vec![Value::Object(None), Value::Int(99)],
        )
        .await?
        .as_string()?;
        assert_eq!(null_and_num, "null99");

        // Mismatched recipe placeholder count must throw BootstrapMethodError and cache the
        // failure for subsequent resolutions of the same call site (JVMS §5.4.3).
        for _ in 0..2 {
            let err = resolve_call_site_for_class_file(&thread, &host, &method, &cf, 5, bad_indy)
                .await
                .unwrap_err();
            let crate::Error::Throwable(throwable) = err else {
                panic!("expected Throwable BootstrapMethodError, got {err}");
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                "java/lang/BootstrapMethodError"
            );
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises equals, hashCode, toString, float/double edge cases, and non-final class through JDK ObjectMethods.bootstrap"
    )]
    #[tokio::test]
    async fn unified_object_methods_equals_hash_code_and_to_string_semantics() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("UnifiedRecordPoint")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let field_specs = [
            ("id", "I"),
            ("flag", "Z"),
            ("score", "F"),
            ("weight", "D"),
            ("label", "Ljava/lang/String;"),
        ];
        let mut fields = Vec::with_capacity(field_specs.len());
        let mut getter_handles = Vec::with_capacity(field_specs.len());
        for (fname, fdesc) in field_specs {
            let name_index = pool.add_utf8(fname)?;
            let descriptor_index = pool.add_utf8(fdesc)?;
            fields.push(Field {
                access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::FINAL,
                name_index,
                descriptor_index,
                field_type: FieldType::parse(fdesc)?,
                attributes: Vec::new(),
            });
            let fref = pool.add_field_ref(this_class, fname, fdesc)?;
            getter_handles.push(pool.add_method_handle(ReferenceKind::GetField, fref)?);
        }
        let bsm_owner = pool.add_class("java/lang/runtime/ObjectMethods")?;
        let bsm_mref = pool.add_method_ref(
            bsm_owner,
            "bootstrap",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/TypeDescriptor;Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/invoke/MethodHandle;)Ljava/lang/Object;",
        )?;
        let bsm_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let names_str = pool.add_string("id;flag;score;weight;label")?;
        let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;
        let mut bsm_args = vec![this_class, names_str];
        bsm_args.extend(getter_handles);
        let eq_indy =
            pool.add_invoke_dynamic(0, "equals", "(LUnifiedRecordPoint;Ljava/lang/Object;)Z")?;
        let hc_indy = pool.add_invoke_dynamic(0, "hashCode", "(LUnifiedRecordPoint;)I")?;
        let ts_indy =
            pool.add_invoke_dynamic(0, "toString", "(LUnifiedRecordPoint;)Ljava/lang/String;")?;

        let record_class = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::SUPER
                    | ClassAccessFlags::FINAL,
                this_class,
                super_class,
                fields,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr_name,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: bsm_handle,
                        arguments: bsm_args,
                    }],
                }],
                ..Default::default()
            },
        )
        .await?;

        let cf = record_class.current_class_file();
        let eq_site =
            resolve_call_site_uncached_for_class_file(&thread, &record_class, &cf, eq_indy).await?;
        let eq_target = call_site_target(&thread, &eq_site).await?;
        let hc_site =
            resolve_call_site_uncached_for_class_file(&thread, &record_class, &cf, hc_indy).await?;
        let hc_target = call_site_target(&thread, &hc_site).await?;
        let ts_site =
            resolve_call_site_uncached_for_class_file(&thread, &record_class, &cf, ts_indy).await?;
        let ts_target = call_site_target(&thread, &ts_site).await?;

        let make_instance =
            |id: i32, flag: bool, score: f32, weight: f64, label: Value| -> Result<Value> {
                let mut obj = ristretto_classloader::Object::new(record_class.clone())?;
                obj.set_value("id", Value::Int(id))?;
                obj.set_value("flag", Value::from(flag))?;
                obj.set_value("score", Value::Float(score))?;
                obj.set_value("weight", Value::Double(weight))?;
                obj.set_value("label", label)?;
                Ok(Value::new_object(
                    vm.garbage_collector(),
                    Reference::Object(obj),
                ))
            };

        let a = make_instance(7, true, f32::NAN, -0.0, "ok".to_object(&thread).await?)?;
        let b = make_instance(7, true, f32::NAN, -0.0, "ok".to_object(&thread).await?)?;
        let c = make_instance(7, true, f32::NAN, 0.0, "ok".to_object(&thread).await?)?;
        let d = make_instance(7, true, f32::NAN, -0.0, Value::Object(None))?;

        // NaN == NaN is true; -0.0 == +0.0 is false; null and wrong type are false.
        assert!(
            invoke_method_handle_for_indy(&thread, &eq_target, vec![a.clone(), b.clone()])
                .await?
                .as_bool()?
        );
        assert!(
            !invoke_method_handle_for_indy(&thread, &eq_target, vec![a.clone(), c])
                .await?
                .as_bool()?
        );
        assert!(
            !invoke_method_handle_for_indy(&thread, &eq_target, vec![a.clone(), d.clone()])
                .await?
                .as_bool()?
        );
        assert!(
            !invoke_method_handle_for_indy(
                &thread,
                &eq_target,
                vec![a.clone(), Value::Object(None)]
            )
            .await?
            .as_bool()?
        );
        assert!(
            !invoke_method_handle_for_indy(
                &thread,
                &eq_target,
                vec![a.clone(), "not-a-record".to_object(&thread).await?]
            )
            .await?
            .as_bool()?
        );

        let ha = invoke_method_handle_for_indy(&thread, &hc_target, vec![a.clone()])
            .await?
            .as_i32()?;
        let hb = invoke_method_handle_for_indy(&thread, &hc_target, vec![b])
            .await?
            .as_i32()?;
        assert_eq!(ha, hb);

        let ts = invoke_method_handle_for_indy(&thread, &ts_target, vec![d])
            .await?
            .as_string()?;
        assert_eq!(
            ts,
            "UnifiedRecordPoint[id=7, flag=true, score=NaN, weight=-0.0, label=null]"
        );

        // Non-final class must also work seamlessly through JDK ObjectMethods.bootstrap.
        let mut nf_pool = ConstantPool::default();
        let nf_this = nf_pool.add_class("UnifiedNonFinalObj")?;
        let nf_super = nf_pool.add_class("java/lang/Object")?;
        let nf_bsm_owner = nf_pool.add_class("java/lang/runtime/ObjectMethods")?;
        let nf_bsm_mref = nf_pool.add_method_ref(
            nf_bsm_owner,
            "bootstrap",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/TypeDescriptor;Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/invoke/MethodHandle;)Ljava/lang/Object;",
        )?;
        let nf_bsm_handle = nf_pool.add_method_handle(ReferenceKind::InvokeStatic, nf_bsm_mref)?;
        let nf_empty = nf_pool.add_string("")?;
        let nf_bsm_attr = nf_pool.add_utf8("BootstrapMethods")?;
        let nf_eq_indy =
            nf_pool.add_invoke_dynamic(0, "equals", "(LUnifiedNonFinalObj;Ljava/lang/Object;)Z")?;
        let non_final = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: nf_pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: nf_this,
                super_class: nf_super,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: nf_bsm_attr,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: nf_bsm_handle,
                        arguments: vec![nf_this, nf_empty],
                    }],
                }],
                ..Default::default()
            },
        )
        .await?;
        let nf_cf = non_final.current_class_file();
        let nf_site =
            resolve_call_site_uncached_for_class_file(&thread, &non_final, &nf_cf, nf_eq_indy)
                .await?;
        let nf_target = call_site_target(&thread, &nf_site).await?;
        let nf_inst = Value::new_object(
            vm.garbage_collector(),
            Reference::Object(ristretto_classloader::Object::new(non_final)?),
        );
        assert!(
            invoke_method_handle_for_indy(
                &thread,
                &nf_target,
                vec![nf_inst.clone(), nf_inst.clone()]
            )
            .await?
            .as_bool()?
        );
        assert!(
            !invoke_method_handle_for_indy(&thread, &nf_target, vec![nf_inst, Value::Object(None)])
                .await?
                .as_bool()?
        );
        Ok(())
    }

    #[tokio::test]
    async fn unified_object_methods_empty_record() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("UnifiedEmptyRecord")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let bsm_owner = pool.add_class("java/lang/runtime/ObjectMethods")?;
        let bsm_mref = pool.add_method_ref(
            bsm_owner,
            "bootstrap",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/TypeDescriptor;Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/invoke/MethodHandle;)Ljava/lang/Object;",
        )?;
        let bsm_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let empty_names = pool.add_string("")?;
        let bsm_attr = pool.add_utf8("BootstrapMethods")?;
        let hc_indy = pool.add_invoke_dynamic(0, "hashCode", "(LUnifiedEmptyRecord;)I")?;
        let ts_indy =
            pool.add_invoke_dynamic(0, "toString", "(LUnifiedEmptyRecord;)Ljava/lang/String;")?;

        let empty_class = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::SUPER
                    | ClassAccessFlags::FINAL,
                this_class,
                super_class,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: bsm_handle,
                        arguments: vec![this_class, empty_names],
                    }],
                }],
                ..Default::default()
            },
        )
        .await?;

        let cf = empty_class.current_class_file();
        let hc_site =
            resolve_call_site_uncached_for_class_file(&thread, &empty_class, &cf, hc_indy).await?;
        let hc_target = call_site_target(&thread, &hc_site).await?;
        let ts_site =
            resolve_call_site_uncached_for_class_file(&thread, &empty_class, &cf, ts_indy).await?;
        let ts_target = call_site_target(&thread, &ts_site).await?;

        let inst = Value::new_object(
            vm.garbage_collector(),
            Reference::Object(ristretto_classloader::Object::new(empty_class)?),
        );
        assert_eq!(
            invoke_method_handle_for_indy(&thread, &hc_target, vec![inst.clone()])
                .await?
                .as_i32()?,
            0
        );
        assert_eq!(
            invoke_method_handle_for_indy(&thread, &ts_target, vec![inst])
                .await?
                .as_string()?,
            "UnifiedEmptyRecord[]"
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "builds hot bytecode loops exercising unified StringConcatFactory and LambdaMetafactory under Fast-JIT"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn unified_string_concat_and_lambda_metafactory_hot_jit_loops() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("UnifiedHotIndyLoops")?;
        let super_class = pool.add_class("java/lang/Object")?;

        // BSM 0: StringConcatFactory.makeConcatWithConstants("k=\u{0001}:\u{0001}")
        let scf_owner = pool.add_class("java/lang/invoke/StringConcatFactory")?;
        let scf_mref = pool.add_method_ref(
            scf_owner,
            "makeConcatWithConstants",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
        )?;
        let scf_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, scf_mref)?;
        let recipe = pool.add_string("k=\u{0001}:\u{0001}")?;

        // BSM 1 & 2: LambdaMetafactory.metafactory for stateless and capturing IntUnaryOperator
        let lmf_owner = pool.add_class("java/lang/invoke/LambdaMetafactory")?;
        let lmf_mref = pool.add_method_ref(
            lmf_owner,
            "metafactory",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?;
        let lmf_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, lmf_mref)?;
        let sam_mt = pool.add_method_type("(I)I")?;
        let stateless_impl_mref = pool.add_method_ref(this_class, "statelessImpl", "(I)I")?;
        let stateless_impl_mh =
            pool.add_method_handle(ReferenceKind::InvokeStatic, stateless_impl_mref)?;
        let capturing_impl_mref = pool.add_method_ref(this_class, "capturingImpl", "(II)I")?;
        let capturing_impl_mh =
            pool.add_method_handle(ReferenceKind::InvokeStatic, capturing_impl_mref)?;

        let str_ok = pool.add_string("ok")?;
        let str_cls = pool.add_class("java/lang/String")?;
        let str_len_mref = pool.add_method_ref(str_cls, "length", "()I")?;
        let iuo_cls = pool.add_class("java/util/function/IntUnaryOperator")?;
        let apply_iref = pool.add_interface_method_ref(iuo_cls, "applyAsInt", "(I)I")?;

        let concat_indy = pool.add_invoke_dynamic(
            0,
            "makeConcatWithConstants",
            "(Ljava/lang/String;I)Ljava/lang/String;",
        )?;
        let stateless_indy =
            pool.add_invoke_dynamic(1, "applyAsInt", "()Ljava/util/function/IntUnaryOperator;")?;
        let capturing_indy =
            pool.add_invoke_dynamic(2, "applyAsInt", "(I)Ljava/util/function/IntUnaryOperator;")?;
        let bsm_attr = pool.add_utf8("BootstrapMethods")?;

        // static int statelessImpl(int x) { return x * 3 + 1; }
        let stateless_impl = make_method(
            &mut pool,
            MethodAccessFlags::PRIVATE | MethodAccessFlags::STATIC,
            "statelessImpl",
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Iconst_3,
                Instruction::Imul,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;

        // static int capturingImpl(int k, int x) { return x + k; }
        let capturing_impl = make_method(
            &mut pool,
            MethodAccessFlags::PRIVATE | MethodAccessFlags::STATIC,
            "capturingImpl",
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iload_1,
                Instruction::Iload_0,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;

        // static int runConcat(int n):
        //   int acc = 0;
        //   for (int i = 0; i < n; i++) {
        //       String s = (i & 1) == 0 ? null : "ok";
        //       acc += ("k=" + s + ":" + i).length();
        //   }
        //   return acc;
        // Byte offsets:
        //  0: iconst_0 (1)
        //  1: istore_1 (1)          // acc = 0
        //  2: iconst_0 (1)
        //  3: istore_2 (1)          // i = 0
        //  4: iload_2 (1)           // loop header
        //  5: iload_0 (1)
        //  6: if_icmpge +33 -> 39   // 6 + 33 = 39
        //  9: iload_2 (1)
        // 10: iconst_1 (1)
        // 11: iand (1)
        // 12: ifne +7 -> 19         // 12 + 7 = 19
        // 15: aconst_null (1)
        // 16: goto +6 -> 22         // 16 + 6 = 22
        // 19: ldc_w str_ok (3)
        // 22: iload_2 (1)
        // 23: invokedynamic concat_indy (5)
        // 28: invokevirtual String.length (3)
        // 31: iload_1 (1)
        // 32: iadd (1)
        // 33: istore_1 (1)
        // 34: iinc 2, 1 (3)
        // 37: goto -33 -> 4         // 37 - 33 = 4
        // 40? Wait: 37 + 3 = 40! So if_icmpge at 6 must jump +34 -> 40!
        let run_concat = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "runConcat",
            "(I)I",
            3,
            3,
            vec![
                Instruction::Iconst_0,
                Instruction::Istore_1,
                Instruction::Iconst_0,
                Instruction::Istore_2,
                Instruction::Iload_2,
                Instruction::Iload_0,
                Instruction::If_icmpge(34),
                Instruction::Iload_2,
                Instruction::Iconst_1,
                Instruction::Iand,
                Instruction::Ifne(7),
                Instruction::Aconst_null,
                Instruction::Goto(6),
                Instruction::Ldc_w(str_ok),
                Instruction::Iload_2,
                Instruction::Invokedynamic(concat_indy),
                Instruction::Invokevirtual(str_len_mref),
                Instruction::Iload_1,
                Instruction::Iadd,
                Instruction::Istore_1,
                Instruction::Iinc(2, 1),
                Instruction::Goto(-33),
                Instruction::Iload_1,
                Instruction::Ireturn,
            ],
        )?;

        // static int runLambdas(int n):
        //   int acc = 0;
        //   for (int i = 0; i < n; i++) {
        //       IntUnaryOperator f1 = x -> x * 3 + 1;
        //       IntUnaryOperator f2 = x -> x + (i & 7);
        //       acc += f1.applyAsInt(i) + f2.applyAsInt(i);
        //   }
        //   return acc;
        // Byte offsets:
        //  0: iconst_0 (1)
        //  1: istore_1 (1)
        //  2: iconst_0 (1)
        //  3: istore_2 (1)
        //  4: iload_2 (1)           // loop header
        //  5: iload_0 (1)
        //  6: if_icmpge +37 -> 43   // 6 + 37 = 43
        //  9: invokedynamic stateless_indy (5)
        // 14: iload_2 (1)
        // 15: invokeinterface applyAsInt (5)
        // 20: iload_2 (1)
        // 21: bipush 7 (2)
        // 23: iand (1)
        // 24: invokedynamic capturing_indy (5)
        // 29: iload_2 (1)
        // 30: invokeinterface applyAsInt (5)
        // 35: iadd (1)
        // 36: iload_1 (1)
        // 37: iadd (1)
        // 38: istore_1 (1)
        // 39: iinc 2, 1 (3)
        // 42: goto -38 -> 4         // 42 - 38 = 4
        // 45: iload_1 (1)           // 6 + 39 = 45!
        // 46: ireturn (1)
        let run_lambdas = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "runLambdas",
            "(I)I",
            4,
            3,
            vec![
                Instruction::Iconst_0,
                Instruction::Istore_1,
                Instruction::Iconst_0,
                Instruction::Istore_2,
                Instruction::Iload_2,
                Instruction::Iload_0,
                Instruction::If_icmpge(39),
                Instruction::Invokedynamic(stateless_indy),
                Instruction::Iload_2,
                Instruction::Invokeinterface(apply_iref, 2),
                Instruction::Iload_2,
                Instruction::Bipush(7),
                Instruction::Iand,
                Instruction::Invokedynamic(capturing_indy),
                Instruction::Iload_2,
                Instruction::Invokeinterface(apply_iref, 2),
                Instruction::Iadd,
                Instruction::Iload_1,
                Instruction::Iadd,
                Instruction::Istore_1,
                Instruction::Iinc(2, 1),
                Instruction::Goto(-38),
                Instruction::Iload_1,
                Instruction::Ireturn,
            ],
        )?;

        let cls = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                methods: vec![stateless_impl, capturing_impl, run_concat, run_lambdas],
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr,
                    methods: vec![
                        BootstrapMethod {
                            bootstrap_method_ref: scf_handle,
                            arguments: vec![recipe],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: lmf_handle,
                            arguments: vec![sam_mt, stateless_impl_mh, sam_mt],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: lmf_handle,
                            arguments: vec![sam_mt, capturing_impl_mh, sam_mt],
                        },
                    ],
                }],
                ..Default::default()
            },
        )
        .await?;

        let n = 4_000i32;
        let expected_concat: i32 = (0..n)
            .map(|i| {
                let s = if (i & 1) == 0 { "null" } else { "ok" };
                i32::try_from(format!("k={s}:{i}").len()).unwrap_or(0)
            })
            .sum();
        let expected_lambdas: i32 = (0..n).fold(0i32, |acc, i| {
            let f1 = i.wrapping_mul(3).wrapping_add(1);
            let f2 = i.wrapping_add(i & 7);
            acc.wrapping_add(f1.wrapping_add(f2))
        });

        let concat_method = cls.try_get_method("runConcat", "(I)I")?;
        let lambda_method = cls.try_get_method("runLambdas", "(I)I")?;
        for _ in 0..3 {
            let got_concat = thread
                .execute(&cls, &concat_method, &[Value::Int(n)])
                .await?
                .expect("expected int")
                .as_i32()?;
            assert_eq!(got_concat, expected_concat);

            let got_lambdas = thread
                .execute(&cls, &lambda_method, &[Value::Int(n)])
                .await?
                .expect("expected int")
                .as_i32()?;
            assert_eq!(got_lambdas, expected_lambdas);
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises MethodHandles combinators and MutableCallSite.setTarget() immediate visibility under Fast-JIT"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn unified_method_handle_combinators_and_mutable_call_site_jit() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("UnifiedMhCombinatorTest")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let mh_cls = pool.add_class("java/lang/invoke/MethodHandle")?;
        let invoke_exact_mref = pool.add_method_ref(mh_cls, "invokeExact", "(I)I")?;

        // static int addMul(int mul, int add, int x) { return x * mul + add; }
        let add_mul = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "addMul",
            "(III)I",
            2,
            3,
            vec![
                Instruction::Iload_2,
                Instruction::Iload_0,
                Instruction::Imul,
                Instruction::Iload_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;
        // static int dbl(int x) { return x + x; }
        let dbl = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "dbl",
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_0,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;
        // static boolean isEven(int x) { return (x & 1) == 0; }
        // 0: iload_0 (1), 1: iconst_1 (1), 2: iand (1), 3: ifne +5 -> 8, 6: iconst_1 (1), 7: ireturn (1), 8: iconst_0 (1), 9: ireturn (1)
        let is_even = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "isEven",
            "(I)Z",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Iconst_1,
                Instruction::Iand,
                Instruction::Ifne(5),
                Instruction::Iconst_1,
                Instruction::Ireturn,
                Instruction::Iconst_0,
                Instruction::Ireturn,
            ],
        )?;
        // static int runLoop(MethodHandle mh, int n):
        //   int acc = 0;
        //   for (int i = 0; i < n; i++) acc += (int) mh.invokeExact(i);
        //   return acc;
        //  0: iconst_0 (1), 1: istore_2 (1), 2: iconst_0 (1), 3: istore_3 (1)
        //  4: iload_3 (1), 5: iload_1 (1), 6: if_icmpge +18 -> 24
        //  9: aload_0 (1), 10: iload_3 (1), 11: invokevirtual MethodHandle.invokeExact (3)
        // 14: iload_2 (1), 15: iadd (1), 16: istore_2 (1)
        // 17: iinc 3, 1 (3), 20: goto -16 -> 4 (3)
        // 23: iload_2 (1), 24: ireturn (1) -> if_icmpge at 6 jumps +17 -> 23!
        let run_loop = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "runLoop",
            "(Ljava/lang/invoke/MethodHandle;I)I",
            3,
            4,
            vec![
                Instruction::Iconst_0,
                Instruction::Istore_2,
                Instruction::Iconst_0,
                Instruction::Istore_3,
                Instruction::Iload_3,
                Instruction::Iload_1,
                Instruction::If_icmpge(17),
                Instruction::Aload_0,
                Instruction::Iload_3,
                Instruction::Invokevirtual(invoke_exact_mref),
                Instruction::Iload_2,
                Instruction::Iadd,
                Instruction::Istore_2,
                Instruction::Iinc(3, 1),
                Instruction::Goto(-16),
                Instruction::Iload_2,
                Instruction::Ireturn,
            ],
        )?;

        let cls = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                methods: vec![add_mul, dbl, is_even, run_loop],
                ..Default::default()
            },
        )
        .await?;

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let cls_mirror = cls.to_object(&thread).await?;

        let mt_iii = get_method_type(&thread, &cls, "(III)I").await?;
        let mt_ii = get_method_type(&thread, &cls, "(I)I").await?;
        let mt_int_bool = get_method_type(&thread, &cls, "(I)Z").await?;

        let mh_add_mul = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), cls_mirror.clone(), "addMul".to_object(&thread).await?, mt_iii],
            )
            .await?;
        let mh_dbl = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), cls_mirror.clone(), "dbl".to_object(&thread).await?, mt_ii],
            )
            .await?;
        let mh_is_even = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, cls_mirror, "isEven".to_object(&thread).await?, mt_int_bool],
            )
            .await?;

        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let mh_arr_cls = thread.class("[Ljava/lang/invoke/MethodHandle;").await?;

        // bind1(x) = addMul(2, 1, x) = 2x + 1
        let bind1_args = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::try_from((
                obj_arr_cls.clone(),
                vec![
                    2i32.to_object(&thread).await?,
                    1i32.to_object(&thread).await?,
                ],
            ))?,
        );
        let mh_bind1 = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[mh_add_mul.clone(), Value::Int(0), bind1_args],
            )
            .await?;

        // bind2(x) = addMul(3, 5, x) = 3x + 5
        let bind2_args = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::try_from((
                obj_arr_cls,
                vec![
                    3i32.to_object(&thread).await?,
                    5i32.to_object(&thread).await?,
                ],
            ))?,
        );
        let mh_bind2 = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[mh_add_mul, Value::Int(0), bind2_args],
            )
            .await?;

        // filtered(x) = bind1(dbl(x)) = 4x + 1
        let filter_arr = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::try_from((mh_arr_cls, vec![mh_dbl]))?,
        );
        let mh_filtered = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "filterArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/MethodHandle;",
                &[mh_bind1.clone(), Value::Int(0), filter_arr],
            )
            .await?;

        // guarded(x) = isEven(x) ? bind1(x) : filtered(x)
        let mh_guarded = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "guardWithTest(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/MethodHandle;",
                &[mh_is_even, mh_bind1.clone(), mh_filtered.clone()],
            )
            .await?;

        // MutableCallSite initially targeting mh_bind1, later swapped to mh_bind2.
        let mcs = thread
            .object(
                "java/lang/invoke/MutableCallSite",
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&mh_bind1),
            )
            .await?;
        let mcs_invoker = thread
            .try_invoke(
                "java/lang/invoke/CallSite",
                "dynamicInvoker()Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&mcs),
            )
            .await?;

        let run_loop_method =
            cls.try_get_method("runLoop", "(Ljava/lang/invoke/MethodHandle;I)I")?;
        let n = 500i32;

        let expected_bind1: i32 = (0..n).map(|x| x * 2 + 1).sum();
        let expected_bind2: i32 = (0..n).map(|x| x * 3 + 5).sum();
        let expected_filtered: i32 = (0..n).map(|x| (x * 2) * 2 + 1).sum();
        let expected_guarded: i32 = (0..n)
            .map(|x| if (x & 1) == 0 { x * 2 + 1 } else { x * 4 + 1 })
            .sum();

        for (mh, expected) in [
            (&mh_bind1, expected_bind1),
            (&mh_filtered, expected_filtered),
            (&mh_guarded, expected_guarded),
            (&mcs_invoker, expected_bind1),
        ] {
            for _ in 0..3 {
                let got = thread
                    .execute(&cls, &run_loop_method, &[mh.clone(), Value::Int(n)])
                    .await?
                    .expect("expected int")
                    .as_i32()?;
                assert_eq!(got, expected);
            }
        }

        // Flip MutableCallSite target after runLoop has been compiled and cached!
        thread
            .invoke(
                "java/lang/invoke/MutableCallSite",
                "setTarget(Ljava/lang/invoke/MethodHandle;)V",
                &[mcs, mh_bind2],
            )
            .await?;
        let after_swap = thread
            .execute(&cls, &run_loop_method, &[mcs_invoker, Value::Int(n)])
            .await?
            .expect("expected int")
            .as_i32()?;
        assert_eq!(
            after_swap, expected_bind2,
            "MutableCallSite.setTarget() must be immediately visible after JIT compilation"
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "tests direct-static BSM varargs single-array forwarding and non-CallSite BSM return error wrapping"
    )]
    #[tokio::test]
    async fn direct_static_bsm_varargs_single_array_and_non_callsite_return() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("DirectStaticBsmEdgeHost")?;
        let super_class = pool.add_class("java/lang/Object")?;

        // static CallSite varargsBsm(Lookup l, String n, MethodType t, Object... args):
        // returns ConstantCallSite wrapping MethodHandles.constant(int.class, args.length)
        let mh_cls = pool.add_class("java/lang/invoke/MethodHandles")?;
        let integer_cls = pool.add_class("java/lang/Integer")?;
        let int_type_fref = pool.add_field_ref(integer_cls, "TYPE", "Ljava/lang/Class;")?;
        let int_value_of = pool.add_method_ref(integer_cls, "valueOf", "(I)Ljava/lang/Integer;")?;
        let mh_constant = pool.add_method_ref(
            mh_cls,
            "constant",
            "(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
        )?;
        let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
        let ccs_init =
            pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
        let varargs_bsm = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC | MethodAccessFlags::VARARGS,
            "varargsBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
            5,
            4,
            vec![
                Instruction::New(ccs_cls),
                Instruction::Dup,
                Instruction::Getstatic(int_type_fref),
                Instruction::Aload_3,
                Instruction::Arraylength,
                Instruction::Invokestatic(int_value_of),
                Instruction::Invokestatic(mh_constant),
                Instruction::Invokespecial(ccs_init),
                Instruction::Areturn,
            ],
        )?;

        // static int primitiveBsm(Lookup l, String n, MethodType t) { return 42; }
        let primitive_bsm = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "primitiveBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)I",
            1,
            3,
            vec![Instruction::Bipush(42), Instruction::Ireturn],
        )?;

        // static Object[] arrayBsm(Lookup l, String n, MethodType t) { return new Object[0]; }
        let array_bsm = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "arrayBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)[Ljava/lang/Object;",
            1,
            3,
            vec![
                Instruction::Iconst_0,
                Instruction::Anewarray(super_class),
                Instruction::Areturn,
            ],
        )?;

        let cls = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                methods: vec![varargs_bsm, primitive_bsm, array_bsm],
                ..Default::default()
            },
        )
        .await?;

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let cls_mirror = cls.to_object(&thread).await?;
        let mt_i = get_method_type(&thread, &cls, "()I").await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;

        // 1. Varargs BSM with a single trailing Object[] of length 3: must NOT double-wrap into Object[][]{arr}!
        let mt_varargs = get_method_type(
            &thread,
            &cls,
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
        )
        .await?;
        let mh_varargs = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    cls_mirror.clone(),
                    "varargsBsm".to_object(&thread).await?,
                    mt_varargs,
                ],
            )
            .await?;
        // 1a. Varargs BSM with 3 separate trailing args takes the direct-static fast path (length 3).
        let fast_args = vec![
            impl_lookup.clone(),
            "test".to_object(&thread).await?,
            mt_i.clone(),
            "a".to_object(&thread).await?,
            "b".to_object(&thread).await?,
            "c".to_object(&thread).await?,
        ];
        let fast_site = try_invoke_direct_static_bsm(&thread, &mh_varargs, &fast_args)
            .await?
            .expect("3 separate varargs should take direct-static fast path");
        let fast_target = get_call_site_target(&thread, &fast_site).await?;
        assert_eq!(
            invoke_method_handle_for_indy(&thread, &fast_target, Vec::new())
                .await?
                .as_i32()?,
            3
        );

        // 1b. Single trailing Object[] to varargs BSM must defer out of the direct fast path to
        // `MethodHandle.invokeWithArguments` so JDK varargs-collector semantics match exactly
        // (`invokeWithArguments` uses `genericMethodType(4)`, collecting the single Object arg into
        // a 1-element `Object[]`).
        let three_elem_arr = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((
                obj_arr_cls,
                vec![
                    "a".to_object(&thread).await?,
                    "b".to_object(&thread).await?,
                    "c".to_object(&thread).await?,
                ],
            ))?,
        );
        let single_array_args = vec![
            impl_lookup.clone(),
            "test".to_object(&thread).await?,
            mt_i.clone(),
            three_elem_arr,
        ];
        assert!(
            try_invoke_direct_static_bsm(&thread, &mh_varargs, &single_array_args)
                .await?
                .is_none(),
            "single trailing array argument to varargs BSM must defer to invokeWithArguments"
        );
        let site = invoke_call_site_bootstrap(&thread, mh_varargs, single_array_args, mt_i.clone())
            .await?;
        let target = get_call_site_target(&thread, &site).await?;
        let observed_len = invoke_method_handle_for_indy(&thread, &target, Vec::new())
            .await?
            .as_i32()?;
        assert_eq!(
            observed_len, 1,
            "deferred varargs BSM must match MethodHandle.invokeWithArguments semantics"
        );

        // 2. BSM returning primitive int or Object[] must fail with ClassCastException (not InternalError).
        for (bsm_name, bsm_desc) in [
            (
                "primitiveBsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)I",
            ),
            (
                "arrayBsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)[Ljava/lang/Object;",
            ),
        ] {
            let bad_type = get_method_type(&thread, &cls, bsm_desc).await?;
            let bad_handle = thread
                .try_invoke(
                    lookup_cls.name(),
                    "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                    &[
                        impl_lookup.clone(),
                        cls_mirror.clone(),
                        bsm_name.to_object(&thread).await?,
                        bad_type,
                    ],
                )
                .await?;
            let err = invoke_call_site_bootstrap(
                &thread,
                bad_handle,
                vec![
                    impl_lookup.clone(),
                    "bad".to_object(&thread).await?,
                    mt_i.clone(),
                ],
                mt_i.clone(),
            )
            .await
            .unwrap_err();
            let crate::Error::Throwable(throwable) = err else {
                panic!("expected Throwable ClassCastException for {bsm_name}, got {err}");
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                "java/lang/ClassCastException",
                "non-CallSite BSM {bsm_name} must throw ClassCastException"
            );
        }
        Ok(())
    }

    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    #[expect(
        clippy::too_many_lines,
        reason = "constructs genuine and spoofed BoundMethodHandle dynamic invokers and verifies CallSite extraction"
    )]
    #[tokio::test]
    async fn dynamic_invoker_extraction_accepts_real_and_rejects_spoofed_bound_getter() -> Result<()>
    {
        let (vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("DynInvokerVerifyHost")?;
        let super_class = pool.add_class("java/lang/Object")?;

        // static int spoofTarget(MethodType mt, MethodHandle getTarget, int x) { return x + 77; }
        let spoof_target = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "spoofTarget",
            "(Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;I)I",
            2,
            3,
            vec![
                Instruction::Iload_2,
                Instruction::Bipush(77),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;
        // static int realTarget(int x) { return x + 1; }
        let real_target = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "realTarget",
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;

        let cls = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                methods: vec![spoof_target, real_target],
                ..Default::default()
            },
        )
        .await?;

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let host_mirror = cls.to_object(&thread).await?;
        let call_site_cls = thread.class("java/lang/invoke/CallSite").await?;
        let call_site_mirror = call_site_cls.to_object(&thread).await?;

        let mt_ii = get_method_type(&thread, &cls, "(I)I").await?;
        let mh_real = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    host_mirror.clone(),
                    "realTarget".to_object(&thread).await?,
                    mt_ii.clone(),
                ],
            )
            .await?;

        let mcs = thread
            .object(
                "java/lang/invoke/MutableCallSite",
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&mh_real),
            )
            .await?;
        let real_invoker = thread
            .try_invoke(
                "java/lang/invoke/CallSite",
                "dynamicInvoker()Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&mcs),
            )
            .await?;
        assert!(
            crate::fast_jit::mh_compile::try_extract_dynamic_invoker_call_site(&real_invoker)
                .is_some(),
            "genuine MutableCallSite.dynamicInvoker() must be recognized"
        );

        // Spoofed BoundMethodHandle binding `(cs.type(), cs.getTarget.bindTo(mcs))` to an arbitrary method!
        let mt_get_target =
            get_method_type(&thread, &cls, "()Ljava/lang/invoke/MethodHandle;").await?;
        let mh_get_target = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    call_site_mirror,
                    "getTarget".to_object(&thread).await?,
                    mt_get_target,
                ],
            )
            .await?;
        let bound_get_target = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "bindTo(Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[mh_get_target, mcs],
            )
            .await?;
        let mt_spoof = get_method_type(
            &thread,
            &cls,
            "(Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;I)I",
        )
        .await?;
        let mh_spoof_target = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    host_mirror,
                    "spoofTarget".to_object(&thread).await?,
                    mt_spoof,
                ],
            )
            .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let insert_args = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((obj_arr_cls, vec![mt_ii, bound_get_target]))?,
        );
        let spoofed = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[mh_spoof_target, Value::Int(0), insert_args],
            )
            .await?;
        assert!(
            crate::fast_jit::mh_compile::try_extract_dynamic_invoker_call_site(&spoofed).is_none(),
            "arbitrary BMH binding (MethodType, bound getTarget) must NOT be misidentified as CallSite.dynamicInvoker()"
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "compiles a throwing MethodHandle combinator thunk under Fast-JIT and inspects exception stack frames"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn mh_thunk_frames_omitted_from_exception_stack_trace() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("MhThunkStackTraceHost")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let ise_cls = pool.add_class("java/lang/IllegalStateException")?;
        let ise_init = pool.add_method_ref(ise_cls, "<init>", "()V")?;
        let mh_cls = pool.add_class("java/lang/invoke/MethodHandle")?;
        let invoke_exact_mref = pool.add_method_ref(mh_cls, "invokeExact", "(I)I")?;

        // static int maybeThrow(int k, int x): if (x < 0) throw new IllegalStateException(); return x + k;
        // 0: iload_1 (1), 1: ifge +11 -> 12 (3), 4: new ise (3), 7: dup (1), 8: invokespecial (3), 11: athrow (1)
        // 12: iload_1 (1), 13: iload_0 (1), 14: iadd (1), 15: ireturn (1)
        let maybe_throw = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "maybeThrow",
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iload_1,
                Instruction::Ifge(11),
                Instruction::New(ise_cls),
                Instruction::Dup,
                Instruction::Invokespecial(ise_init),
                Instruction::Athrow,
                Instruction::Iload_1,
                Instruction::Iload_0,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;
        // static int callOnce(MethodHandle mh, int x) { return (int) mh.invokeExact(x); }
        let call_once = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "callOnce",
            "(Ljava/lang/invoke/MethodHandle;I)I",
            2,
            2,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(invoke_exact_mref),
                Instruction::Ireturn,
            ],
        )?;

        let cls = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class,
                super_class,
                methods: vec![maybe_throw, call_once],
                ..Default::default()
            },
        )
        .await?;

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let cls_mirror = cls.to_object(&thread).await?;
        let mt_iii = get_method_type(&thread, &cls, "(II)I").await?;
        let mh_target = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    cls_mirror,
                    "maybeThrow".to_object(&thread).await?,
                    mt_iii,
                ],
            )
            .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let bound_args = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((obj_arr_cls, vec![5i32.to_object(&thread).await?]))?,
        );
        let mh_bound = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[mh_target, Value::Int(0), bound_args],
            )
            .await?;

        let call_once_method =
            cls.try_get_method("callOnce", "(Ljava/lang/invoke/MethodHandle;I)I")?;
        // Warm up past JIT + MH_FAST compilation threshold.
        for i in 0..1_200i32 {
            let v = thread
                .execute(&cls, &call_once_method, &[mh_bound.clone(), Value::Int(i)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, i + 5);
        }

        // Trigger IllegalStateException through the compiled synthetic MH thunk.
        let err = thread
            .execute(&cls, &call_once_method, &[mh_bound, Value::Int(-1)])
            .await
            .unwrap_err();
        let crate::Error::Throwable(throwable) = err else {
            panic!("expected Throwable IllegalStateException, got {err}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/IllegalStateException"
        );
        let trace_val = thread
            .try_invoke(
                "java/lang/Throwable",
                "getStackTrace()[Ljava/lang/StackTraceElement;",
                std::slice::from_ref(&throwable),
            )
            .await?;
        let frames: Vec<String> = {
            let trace_ref = trace_val.as_reference()?;
            let (_, elems) = trace_ref.as_class_vec_ref()?;
            let mut out = Vec::with_capacity(elems.len());
            for elem in elems {
                let obj = elem.as_object_ref()?;
                let mname = obj.value("methodName")?.as_string()?;
                out.push(mname);
            }
            out
        };
        assert!(
            frames.iter().any(|m| m == "maybeThrow"),
            "expected maybeThrow in stack trace: {frames:?}"
        );
        assert!(
            !frames
                .iter()
                .any(|m| m.contains("mh_thunk") || m.contains("MhThunk")),
            "synthetic MH thunk frame must not leak into Java stack traces: {frames:?}"
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "defines same-named final classes in two URLClassLoaders and verifies invokedynamic MethodHandle combinator cast enforcement under Fast-JIT"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn mh_combinator_cross_loader_same_name_final_class_does_not_elide_cast() -> Result<()> {
        use ristretto_classfile::{BaseType, Field, FieldAccessFlags, FieldType};
        use ristretto_classloader::Object;
        use ristretto_types::ClassRegistry;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let url_arr_cls = thread.class("[Ljava/net/URL;").await?;
        let empty_urls =
            Value::new_object(gc, Reference::try_from((url_arr_cls, Vec::<Value>::new()))?);
        let first_loader = thread
            .object(
                "java/net/URLClassLoader",
                "[Ljava/net/URL;",
                std::slice::from_ref(&empty_urls),
            )
            .await?;
        let second_loader = thread
            .object(
                "java/net/URLClassLoader",
                "[Ljava/net/URL;",
                std::slice::from_ref(&empty_urls),
            )
            .await?;

        let define_in_loader = |loader: Value, java_name: &'static str, cf: ClassFile<'static>| {
            let thr = thread.clone();
            let vm_ref = vm.clone();
            async move {
                let mut bytes = Vec::new();
                cf.to_bytes(&mut bytes)?;
                let len = i32::try_from(bytes.len())
                    .map_err(|e| crate::Error::InternalError(e.to_string()))?;
                let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
                let byte_arr =
                    Value::new_object(vm_ref.garbage_collector(), Reference::from(signed));
                let mirror = thr
                    .try_invoke(
                        "java/lang/ClassLoader",
                        "defineClass(Ljava/lang/String;[BII)Ljava/lang/Class;",
                        &[
                            loader,
                            java_name.to_object(&thr).await?,
                            byte_arr,
                            Value::Int(0),
                            Value::Int(len),
                        ],
                    )
                    .await?;
                let cls = ClassRegistry::for_vm(&*vm_ref)?
                    .class(&mirror)
                    .ok_or_else(|| {
                        crate::Error::InternalError(format!("missing registered class {java_name}"))
                    })?;
                Ok::<(Arc<Class>, Value), crate::Error>((cls, mirror))
            }
        };

        // Loader 1: `public final class CrossLoaderBox { public int val; public int tag() { return val + 100; } }`
        let (first_box, first_box_mirror) = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("CrossLoaderBox")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let val_name = pool.add_utf8("val")?;
            let int_desc = pool.add_utf8("I")?;
            let val_fref = pool.add_field_ref(this_cls, "val", "I")?;
            let tag_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC,
                "tag",
                "()I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Getfield(val_fref),
                    Instruction::Bipush(100),
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
            )?;
            define_in_loader(
                first_loader.clone(),
                "CrossLoaderBox",
                ClassFile {
                    version: JAVA_7,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::FINAL
                        | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: val_name,
                        descriptor_index: int_desc,
                        field_type: FieldType::Base(BaseType::Int),
                        attributes: Vec::new(),
                    }],
                    methods: vec![tag_method],
                    ..Default::default()
                },
            )
            .await?
        };

        // Loader 1 caller using `invokedynamic` with a `ConstantCallSite` holding `TARGET`.
        let (first_caller, _) = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("CrossLoaderCaller")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let target_name = pool.add_utf8("TARGET")?;
            let mh_desc = pool.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
            let target_fref =
                pool.add_field_ref(this_cls, "TARGET", "Ljava/lang/invoke/MethodHandle;")?;
            let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
            let ccs_init =
                pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
            let bsm_mref = pool.add_method_ref(
                this_cls,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
            let indy_idx = pool.add_invoke_dynamic(0, "bridge", "(LCrossLoaderBox;)I")?;
            let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;

            let bsm_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                3,
                3,
                vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Getstatic(target_fref),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
            )?;
            let call_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "call",
                "(LCrossLoaderBox;)I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokedynamic(indy_idx),
                    Instruction::Ireturn,
                ],
            )?;
            define_in_loader(
                first_loader.clone(),
                "CrossLoaderCaller",
                ClassFile {
                    version: JAVA_7,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![Field {
                        access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                        name_index: target_name,
                        descriptor_index: mh_desc,
                        field_type: FieldType::Object(
                            JavaStr::cow_from_str("java/lang/invoke/MethodHandle").into_owned(),
                        ),
                        attributes: Vec::new(),
                    }],
                    methods: vec![bsm_method, call_method],
                    attributes: vec![Attribute::BootstrapMethods {
                        name_index: bsm_attr_name,
                        methods: vec![BootstrapMethod {
                            bootstrap_method_ref: bsm_handle,
                            arguments: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )
            .await?
        };

        // Loader 2: `public final class CrossLoaderBox { public long pad; public int val; public int tag() { return val + 200; } }`
        let (second_box, second_box_mirror) = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("CrossLoaderBox")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let pad_name = pool.add_utf8("pad")?;
            let long_desc = pool.add_utf8("J")?;
            let val_name = pool.add_utf8("val")?;
            let int_desc = pool.add_utf8("I")?;
            let val_fref = pool.add_field_ref(this_cls, "val", "I")?;
            let tag_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC,
                "tag",
                "()I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Getfield(val_fref),
                    Instruction::Sipush(200),
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
            )?;
            define_in_loader(
                second_loader.clone(),
                "CrossLoaderBox",
                ClassFile {
                    version: JAVA_7,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::FINAL
                        | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: pad_name,
                            descriptor_index: long_desc,
                            field_type: FieldType::Base(BaseType::Long),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: val_name,
                            descriptor_index: int_desc,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                    ],
                    methods: vec![tag_method],
                    ..Default::default()
                },
            )
            .await?
        };
        assert!(!Arc::ptr_eq(&first_box, &second_box));

        // Loader 2 consumer: `public static int readTag(CrossLoaderBox b) { return b == null ? 0 : b.tag(); }`
        let (_second_consumer, consumer_mirror) = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("CrossLoaderConsumer")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let box_cls = pool.add_class("CrossLoaderBox")?;
            let tag_mref = pool.add_method_ref(box_cls, "tag", "()I")?;
            // 0: aload_0 (1), 1: ifnonnull +5 -> 6 (3), 4: iconst_0 (1), 5: ireturn (1)
            // 6: aload_0 (1), 7: invokevirtual tag (3), 10: ireturn (1)
            let read_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "readTag",
                "(LCrossLoaderBox;)I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Ifnonnull(5),
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(tag_mref),
                    Instruction::Ireturn,
                ],
            )?;
            define_in_loader(
                second_loader.clone(),
                "CrossLoaderConsumer",
                ClassFile {
                    version: JAVA_7,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![read_method],
                    ..Default::default()
                },
            )
            .await?
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;

        let mt_second = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[int_mirror.clone(), second_box_mirror],
            )
            .await?;
        let mt_first = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[int_mirror, first_box_mirror],
            )
            .await?;
        let mh_read = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    consumer_mirror,
                    "readTag".to_object(&thread).await?,
                    mt_second,
                ],
            )
            .await?;
        // Bridge `(L1/CrossLoaderBox;)I` -> `Class.cast(L2/CrossLoaderBox)` -> `L2/CrossLoaderConsumer.readTag`.
        let mh_bridge = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "explicitCastArguments(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[mh_read, mt_first],
            )
            .await?;

        first_caller.set_static_value("TARGET", mh_bridge)?;
        let call_method = first_caller.try_get_method("call", "(LCrossLoaderBox;)I")?;
        // Warm up with `null` past Fast-JIT + MH thunk compilation so the synthetic thunk
        // compiles with parameter descriptor `(LCrossLoaderBox;)I` and `checkcast L2/CrossLoaderBox`.
        for _ in 0..1_200 {
            let res = thread
                .execute(&first_caller, &call_method, &[Value::Object(None)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(res, 0);
        }

        // Now pass a live instance of `L1/CrossLoaderBox`; the cast to `L2/CrossLoaderBox`
        // must NOT be elided and must throw `ClassCastException`.
        let mut raw_obj = Object::new_in_async(gc, first_box.clone()).await?;
        raw_obj.set_value("val", Value::Int(7))?;
        let first_instance = Value::try_from_object_async(gc, raw_obj).await?;
        let err = thread
            .execute(&first_caller, &call_method, &[first_instance])
            .await
            .unwrap_err();
        let crate::Error::Throwable(throwable) = err else {
            panic!("expected Throwable ClassCastException, got {err}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/ClassCastException",
            "cross-loader same-name final class cast inside MH thunk must not be elided"
        );
        let _ = (first_loader, second_loader);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "defines interface default method, implementor, and verifier-legal Object receiver caller to test DirectMethodHandle$Special checkReceiver under Fast-JIT"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn direct_mh_special_interface_enforces_check_receiver() -> Result<()> {
        use ristretto_classfile::JAVA_8;
        let (vm, thread) = crate::test::thread().await?;
        let object_cls = thread.class("java/lang/Object").await?;

        // Interface `SpecialIfaceHost` with `default int ping() { return 42; }`
        let iface = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("SpecialIfaceHost")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let ping = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC,
                "ping",
                "()I",
                1,
                1,
                vec![Instruction::Bipush(42), Instruction::Ireturn],
            )?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::INTERFACE
                        | ClassAccessFlags::ABSTRACT,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![ping],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // Concrete implementor `SpecialIfaceImpl implements SpecialIfaceHost`
        let impl_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("SpecialIfaceImpl")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let iface_idx = pool.add_class("SpecialIfaceHost")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    interfaces: vec![iface_idx],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.set_interfaces(vec![iface.clone()])?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // Caller passing an `Object` slot to `MethodHandle.invokeExact(LSpecialIfaceHost;)I`
        // (valid per JVMS §4.10.1.2 because interface types verify as `java/lang/Object`).
        let caller = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("SpecialIfaceCaller")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let mh_cls = pool.add_class("java/lang/invoke/MethodHandle")?;
            let invoke_exact_mref =
                pool.add_method_ref(mh_cls, "invokeExact", "(LSpecialIfaceHost;)I")?;
            let call_special = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callSpecial",
                "(Ljava/lang/invoke/MethodHandle;Ljava/lang/Object;)I",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Invokevirtual(invoke_exact_mref),
                    Instruction::Ireturn,
                ],
            )?;
            register_test_class(
                &thread,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![call_special],
                    ..Default::default()
                },
            )
            .await?
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let iface_mirror = iface.to_object(&thread).await?;
        let mt_i = get_method_type(&thread, &caller, "()I").await?;
        let dmh_special = thread
            .try_invoke(
                lookup_cls.name(),
                "findSpecial(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    iface_mirror.clone(),
                    "ping".to_object(&thread).await?,
                    mt_i,
                    iface_mirror,
                ],
            )
            .await?;
        assert_eq!(
            dmh_special.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Special"
        );

        let good_impl = Value::try_from_object_async(
            vm.garbage_collector(),
            ristretto_classloader::Object::new_in_async(vm.garbage_collector(), impl_cls).await?,
        )
        .await?;
        let call_method = caller.try_get_method(
            "callSpecial",
            "(Ljava/lang/invoke/MethodHandle;Ljava/lang/Object;)I",
        )?;

        // Warm up past Fast-JIT + MH_FAST lowering threshold with a valid implementing receiver.
        for _ in 0..1_200 {
            let v = thread
                .execute(
                    &caller,
                    &call_method,
                    &[dmh_special.clone(), good_impl.clone()],
                )
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, 42);
        }

        // Now pass a plain `java/lang/Object` (does NOT implement `SpecialIfaceHost`);
        // `DirectMethodHandle$Special.checkReceiver` MUST throw `IncompatibleClassChangeError`.
        let bad_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let err = thread
            .execute(&caller, &call_method, &[dmh_special.clone(), bad_obj])
            .await
            .unwrap_err();
        let crate::Error::Throwable(throwable) = err else {
            panic!("expected Throwable IncompatibleClassChangeError, got {err}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/IncompatibleClassChangeError",
            "interface DirectMethodHandle$Special must enforce checkReceiver on non-implementing object"
        );

        // Null receiver must throw NullPointerException.
        let npe_err = thread
            .execute(&caller, &call_method, &[dmh_special, Value::Object(None)])
            .await
            .unwrap_err();
        let crate::Error::Throwable(npe) = npe_err else {
            panic!("expected Throwable NullPointerException, got {npe_err}");
        };
        assert_eq!(
            npe.as_object_ref()?.class().name(),
            "java/lang/NullPointerException"
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "verifies polymorphic CallIc::MH_FAST saturation for >4 distinct BoundMethodHandles and >32 MutableCallSite.setTarget() updates"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn poly_mh_fast_saturation_stops_recompiling_and_leaking_thunks() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("PolyMhFastSaturation")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let mh_cls = pool.add_class("java/lang/invoke/MethodHandle")?;
            let invoke_exact_mref = pool.add_method_ref(mh_cls, "invokeExact", "(I)I")?;
            let add_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "add",
                "(II)I",
                2,
                2,
                vec![
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
            )?;
            let call_poly = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callPoly",
                "(Ljava/lang/invoke/MethodHandle;I)I",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Iload_1,
                    Instruction::Invokevirtual(invoke_exact_mref),
                    Instruction::Ireturn,
                ],
            )?;
            let call_dyn = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callDyn",
                "(Ljava/lang/invoke/MethodHandle;I)I",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Iload_1,
                    Instruction::Invokevirtual(invoke_exact_mref),
                    Instruction::Ireturn,
                ],
            )?;
            register_test_class(
                &thread,
                ClassFile {
                    version: JAVA_7,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![add_method, call_poly, call_dyn],
                    ..Default::default()
                },
            )
            .await?
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let cls_mirror = cls.to_object(&thread).await?;
        let mt_iii = get_method_type(&thread, &cls, "(II)I").await?;
        let mh_add = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    cls_mirror,
                    "add".to_object(&thread).await?,
                    mt_iii,
                ],
            )
            .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;

        let make_bmh = |k: i32| {
            let thr = thread.clone();
            let base = mh_add.clone();
            let arr_cls = obj_arr_cls.clone();
            async move {
                let bound_args = Value::new_object(
                    gc,
                    Reference::try_from((arr_cls, vec![k.to_object(&thr).await?]))?,
                );
                thr.try_invoke(
                    "java/lang/invoke/MethodHandles",
                    "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                    &[base, Value::Int(0), bound_args],
                )
                .await
            }
        };

        // Part A: More than MH_DISPATCH_ENTRIES (4) distinct BoundMethodHandles at one site.
        let handles = [
            make_bmh(1).await?,
            make_bmh(2).await?,
            make_bmh(3).await?,
            make_bmh(4).await?,
            make_bmh(5).await?,
            make_bmh(6).await?,
        ];
        let [h1, h2, h3, h4, h5, h6] = &handles;
        let call_poly = cls.try_get_method("callPoly", "(Ljava/lang/invoke/MethodHandle;I)I")?;
        let retired_initial = vm
            .compiler()
            .map_or(0, crate::jit::Compiler::retired_fast_functions_len);
        // Warm up past Fast-JIT + MH_FAST threshold and fill all 4 dispatch slots.
        for i in 0..1_200i32 {
            let v = thread
                .execute(&cls, &call_poly, &[h1.clone(), Value::Int(i)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, i + 1);
        }
        for (h, k) in [(h2, 2i32), (h3, 3i32), (h4, 4i32)] {
            let v = thread
                .execute(&cls, &call_poly, &[h.clone(), Value::Int(10)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, 10 + k);
        }
        let retired_after_fill = vm
            .compiler()
            .map_or(0, crate::jit::Compiler::retired_fast_functions_len);
        if let Some(compiler) = vm.compiler() {
            assert!(
                compiler.lookup_fast_compiled(&call_poly).is_some(),
                "callPoly should be Fast-JIT compiled"
            );
            assert!(
                retired_after_fill > retired_initial,
                "first 4 BoundMethodHandles should compile synthetic thunks into MH_FAST"
            );
        }
        // Invoking a 5th and 6th distinct BoundMethodHandle repeatedly must NOT compile new
        // thunks or grow `retired_fast_functions`.
        for iter in 0..100i32 {
            let v5 = thread
                .execute(&cls, &call_poly, &[h5.clone(), Value::Int(iter)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v5, iter + 5);
            let v6 = thread
                .execute(&cls, &call_poly, &[h6.clone(), Value::Int(iter)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v6, iter + 6);
        }
        let retired_after_overflow = vm
            .compiler()
            .map_or(0, crate::jit::Compiler::retired_fast_functions_len);
        assert!(
            retired_after_overflow.saturating_sub(retired_after_fill) < 20,
            "saturated CallIc::MH_FAST (>4 BoundMethodHandles) must not recompile or leak thunks (before={retired_after_fill}, after={retired_after_overflow})"
        );

        // Part B: MutableCallSite.dynamicInvoker() updated more than 32 times.
        let mcs = thread
            .object(
                "java/lang/invoke/MutableCallSite",
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(h1),
            )
            .await?;
        let dyn_invoker = thread
            .try_invoke(
                "java/lang/invoke/CallSite",
                "dynamicInvoker()Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&mcs),
            )
            .await?;
        let call_dyn = cls.try_get_method("callDyn", "(Ljava/lang/invoke/MethodHandle;I)I")?;
        for i in 0..1_200i32 {
            let v = thread
                .execute(&cls, &call_dyn, &[dyn_invoker.clone(), Value::Int(i)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, i + 1);
        }
        // Saturate the 32-update limit on this site.
        for step in 2..=34i32 {
            let next_target = make_bmh(step).await?;
            let _ = thread
                .invoke(
                    "java/lang/invoke/MutableCallSite",
                    "setTarget(Ljava/lang/invoke/MethodHandle;)V",
                    &[mcs.clone(), next_target],
                )
                .await?;
            let v = thread
                .execute(&cls, &call_dyn, &[dyn_invoker.clone(), Value::Int(10)])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, 10 + step);
        }
        let retired_after_32_updates = vm
            .compiler()
            .map_or(0, crate::jit::Compiler::retired_fast_functions_len);
        if let Some(compiler) = vm.compiler() {
            assert!(
                compiler.lookup_fast_compiled(&call_dyn).is_some(),
                "callDyn should be Fast-JIT compiled"
            );
            assert!(
                retired_after_32_updates > retired_after_overflow,
                "first 32 MutableCallSite target updates should compile synthetic thunks"
            );
        }
        // Perform 20 more setTarget() changes and repeated invocations; must stay flat.
        for step in 35..=54i32 {
            let next_target = make_bmh(step).await?;
            let _ = thread
                .invoke(
                    "java/lang/invoke/MutableCallSite",
                    "setTarget(Ljava/lang/invoke/MethodHandle;)V",
                    &[mcs.clone(), next_target],
                )
                .await?;
            for iter in 0..10i32 {
                let v = thread
                    .execute(&cls, &call_dyn, &[dyn_invoker.clone(), Value::Int(iter)])
                    .await?
                    .expect("int")
                    .as_i32()?;
                assert_eq!(v, iter + step);
            }
        }
        let retired_after_54_updates = vm
            .compiler()
            .map_or(0, crate::jit::Compiler::retired_fast_functions_len);
        assert!(
            retired_after_54_updates.saturating_sub(retired_after_32_updates) < 20,
            "saturated MutableCallSite.dynamicInvoker() (>32 updates) must not recompile or leak thunks (before={retired_after_32_updates}, after={retired_after_54_updates})"
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "defines single-implementor interface and Fast-JIT invokeExact/invokedynamic callers to verify DirectMethodHandle$Interface checkReceiver under CHA"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn direct_mh_interface_enforces_check_receiver_under_cha_single_implementor() -> Result<()>
    {
        use ristretto_classfile::{BaseType, Field, FieldAccessFlags, FieldType, JAVA_8};
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        // Interface `DmhIfaceChaTarget` with abstract `int readVal()`.
        let iface = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("DmhIfaceChaTarget")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let mname = pool.add_utf8("readVal")?;
            let mdesc = pool.add_utf8("()I")?;
            let read_val = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                name_index: mname,
                descriptor_index: mdesc,
                attributes: Vec::new(),
            };
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::INTERFACE
                        | ClassAccessFlags::ABSTRACT,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![read_val],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // Unique concrete implementor with instance fields so unchecked CHA devirtualization
        // on a plain `java/lang/Object` would read out of bounds.
        let impl_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("DmhIfaceChaImpl")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let iface_idx = pool.add_class("DmhIfaceChaTarget")?;
            let pad_name = pool.add_utf8("pad")?;
            let long_desc = pool.add_utf8("J")?;
            let val_name = pool.add_utf8("val")?;
            let int_desc = pool.add_utf8("I")?;
            let val_fref = pool.add_field_ref(this_cls, "val", "I")?;
            let read_val = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC,
                "readVal",
                "()I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Getfield(val_fref),
                    Instruction::Bipush(10),
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
            )?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    interfaces: vec![iface_idx],
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: pad_name,
                            descriptor_index: long_desc,
                            field_type: FieldType::Base(BaseType::Long),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: val_name,
                            descriptor_index: int_desc,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                    ],
                    methods: vec![read_val],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls))?;
            cls.set_interfaces(vec![iface.clone()])?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // Caller exercising both `MethodHandle.invokeExact` (MH_FAST) and `invokedynamic`
        // (ConstantCallSite) with verifier-legal `Object` receiver passed to interface slot.
        let caller = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("DmhIfaceChaCaller")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let mh_cls = pool.add_class("java/lang/invoke/MethodHandle")?;
            let target_name = pool.add_utf8("TARGET")?;
            let mh_desc = pool.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
            let target_fref =
                pool.add_field_ref(this_cls, "TARGET", "Ljava/lang/invoke/MethodHandle;")?;
            let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
            let ccs_init =
                pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
            let bsm_mref = pool.add_method_ref(
                this_cls,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
            let indy_idx = pool.add_invoke_dynamic(0, "read", "(LDmhIfaceChaTarget;)I")?;
            let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;
            let invoke_exact_mref =
                pool.add_method_ref(mh_cls, "invokeExact", "(LDmhIfaceChaTarget;)I")?;

            let bsm_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                3,
                3,
                vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Getstatic(target_fref),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
            )?;
            let call_exact = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callExact",
                "(Ljava/lang/invoke/MethodHandle;Ljava/lang/Object;)I",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Invokevirtual(invoke_exact_mref),
                    Instruction::Ireturn,
                ],
            )?;
            let call_indy = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callIndy",
                "(Ljava/lang/Object;)I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokedynamic(indy_idx),
                    Instruction::Ireturn,
                ],
            )?;
            register_test_class(
                &thread,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![Field {
                        access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                        name_index: target_name,
                        descriptor_index: mh_desc,
                        field_type: FieldType::Object(
                            JavaStr::cow_from_str("java/lang/invoke/MethodHandle").into_owned(),
                        ),
                        attributes: Vec::new(),
                    }],
                    methods: vec![bsm_method, call_exact, call_indy],
                    attributes: vec![Attribute::BootstrapMethods {
                        name_index: bsm_attr_name,
                        methods: vec![BootstrapMethod {
                            bootstrap_method_ref: bsm_handle,
                            arguments: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )
            .await?
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let iface_mirror = iface.to_object(&thread).await?;
        let mt_i = get_method_type(&thread, &caller, "()I").await?;
        let dmh_iface = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    iface_mirror,
                    "readVal".to_object(&thread).await?,
                    mt_i,
                ],
            )
            .await?;
        assert_eq!(
            dmh_iface.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Interface"
        );
        caller.set_static_value("TARGET", dmh_iface.clone())?;

        let mut raw_impl = Object::new_in_async(gc, impl_cls).await?;
        raw_impl.set_value("val", Value::Int(32))?;
        let good_impl = Value::try_from_object_async(gc, raw_impl).await?;

        let call_exact = caller.try_get_method(
            "callExact",
            "(Ljava/lang/invoke/MethodHandle;Ljava/lang/Object;)I",
        )?;
        let call_indy = caller.try_get_method("callIndy", "(Ljava/lang/Object;)I")?;

        // Warm up past Fast-JIT + MH thunk + CHA single-implementor devirtualization.
        for _ in 0..1_200 {
            let v1 = thread
                .execute(
                    &caller,
                    &call_exact,
                    &[dmh_iface.clone(), good_impl.clone()],
                )
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v1, 42);
            let v2 = thread
                .execute(&caller, &call_indy, std::slice::from_ref(&good_impl))
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v2, 42);
        }
        if let Some(compiler) = vm.compiler() {
            assert!(
                compiler.lookup_fast_compiled(&call_exact).is_some(),
                "callExact should be Fast-JIT compiled"
            );
            assert!(
                compiler.lookup_fast_compiled(&call_indy).is_some(),
                "callIndy should be Fast-JIT compiled"
            );
        }

        // Plain `java/lang/Object` does NOT implement `DmhIfaceChaTarget`: both paths MUST throw
        // `IncompatibleClassChangeError` instead of executing CHA-devirtualized `DmhIfaceChaImpl.readVal`.
        let bad_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        for (label, res) in [
            (
                "invokeExact",
                thread
                    .execute(&caller, &call_exact, &[dmh_iface.clone(), bad_obj.clone()])
                    .await,
            ),
            (
                "invokedynamic",
                thread
                    .execute(&caller, &call_indy, std::slice::from_ref(&bad_obj))
                    .await,
            ),
        ] {
            let err = res.unwrap_err();
            let crate::Error::Throwable(throwable) = err else {
                panic!("{label}: expected Throwable IncompatibleClassChangeError, got {err}");
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                "java/lang/IncompatibleClassChangeError",
                "{label}: DirectMethodHandle$Interface must enforce checkReceiver under CHA"
            );
        }

        // Null receiver MUST throw NullPointerException on both paths.
        for (label, res) in [
            (
                "invokeExact",
                thread
                    .execute(&caller, &call_exact, &[dmh_iface, Value::Object(None)])
                    .await,
            ),
            (
                "invokedynamic",
                thread
                    .execute(&caller, &call_indy, &[Value::Object(None)])
                    .await,
            ),
        ] {
            let err = res.unwrap_err();
            let crate::Error::Throwable(throwable) = err else {
                panic!("{label}: expected Throwable NullPointerException, got {err}");
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                "java/lang/NullPointerException",
                "{label}: DirectMethodHandle$Interface must throw NPE on null"
            );
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "defines conflicting default interfaces, final implementor, and abstract target to verify Fast-JIT MethodHandle selection errors"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn fast_jit_mh_conflicting_defaults_and_abstract_throw_linkage_errors() -> Result<()> {
        use ristretto_classfile::{Field, FieldAccessFlags, FieldType, JAVA_8};
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        let make_default_iface = |name: &'static str, ret_val: i8| {
            let thr = thread.clone();
            let obj = object_cls.clone();
            async move {
                let mut pool = ConstantPool::default();
                let this_cls = pool.add_class(name)?;
                let super_cls = pool.add_class("java/lang/Object")?;
                let m = make_method(
                    &mut pool,
                    MethodAccessFlags::PUBLIC,
                    "conflict",
                    "()I",
                    1,
                    1,
                    vec![Instruction::Bipush(ret_val), Instruction::Ireturn],
                )?;
                let cls = Class::from(
                    None,
                    ClassFile {
                        version: JAVA_8,
                        constant_pool: pool,
                        access_flags: ClassAccessFlags::PUBLIC
                            | ClassAccessFlags::INTERFACE
                            | ClassAccessFlags::ABSTRACT,
                        this_class: this_cls,
                        super_class: super_cls,
                        methods: vec![m],
                        ..Default::default()
                    },
                )?;
                cls.set_parent(Some(obj))?;
                cls.finalize_field_layout()?;
                thr.register_class(cls.clone()).await?;
                Ok::<Arc<Class>, crate::Error>(cls)
            }
        };

        let iface_a = make_default_iface("ConflictDefaultIfaceA", 11).await?;
        let iface_b = make_default_iface("ConflictDefaultIfaceB", 22).await?;
        let abstract_iface = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("AbstractOnlyIface")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let mname = pool.add_utf8("missing")?;
            let mdesc = pool.add_utf8("()I")?;
            let abs_m = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                name_index: mname,
                descriptor_index: mdesc,
                attributes: Vec::new(),
            };
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::INTERFACE
                        | ClassAccessFlags::ABSTRACT,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![abs_m],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // Final class implementing conflicting defaults (A, B) and unimplemented abstract method,
        // plus a normal `ok()I` method used to warm up the Fast-JIT caller.
        let final_impl = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("ConflictFinalImpl")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let a_idx = pool.add_class("ConflictDefaultIfaceA")?;
            let b_idx = pool.add_class("ConflictDefaultIfaceB")?;
            let c_idx = pool.add_class("AbstractOnlyIface")?;
            let ok_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC,
                "ok",
                "()I",
                1,
                1,
                vec![Instruction::Bipush(99), Instruction::Ireturn],
            )?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::FINAL
                        | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    interfaces: vec![a_idx, b_idx, c_idx],
                    methods: vec![ok_method],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls))?;
            cls.set_interfaces(vec![iface_a, iface_b, abstract_iface])?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // Caller with Fast-JIT compiled `invokeExact` and `invokedynamic` sites.
        let caller = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("ConflictCaller")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let mh_cls = pool.add_class("java/lang/invoke/MethodHandle")?;
            let invoke_exact_mref =
                pool.add_method_ref(mh_cls, "invokeExact", "(LConflictFinalImpl;)I")?;
            let target_special_name = pool.add_utf8("TARGET_SPECIAL")?;
            let target_virtual_name = pool.add_utf8("TARGET_VIRTUAL")?;
            let mh_desc = pool.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
            let target_special_fref = pool.add_field_ref(
                this_cls,
                "TARGET_SPECIAL",
                "Ljava/lang/invoke/MethodHandle;",
            )?;
            let target_virtual_fref = pool.add_field_ref(
                this_cls,
                "TARGET_VIRTUAL",
                "Ljava/lang/invoke/MethodHandle;",
            )?;
            let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
            let ccs_init =
                pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
            let bsm_special_mref = pool.add_method_ref(
                this_cls,
                "bsmSpecial",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_virtual_mref = pool.add_method_ref(
                this_cls,
                "bsmVirtual",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_special_h =
                pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_special_mref)?;
            let bsm_virtual_h =
                pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_virtual_mref)?;
            let indy_special_idx = pool.add_invoke_dynamic(0, "sp", "(LConflictFinalImpl;)I")?;
            let indy_virtual_idx = pool.add_invoke_dynamic(1, "vt", "(LConflictFinalImpl;)I")?;
            let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;

            let bsm_special = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsmSpecial",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                3,
                3,
                vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Getstatic(target_special_fref),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
            )?;
            let bsm_virtual = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsmVirtual",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                3,
                3,
                vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Getstatic(target_virtual_fref),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
            )?;
            let call_exact = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callExact",
                "(Ljava/lang/invoke/MethodHandle;LConflictFinalImpl;)I",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Invokevirtual(invoke_exact_mref),
                    Instruction::Ireturn,
                ],
            )?;
            let call_indy_special = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callIndySpecial",
                "(LConflictFinalImpl;)I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokedynamic(indy_special_idx),
                    Instruction::Ireturn,
                ],
            )?;
            let call_indy_virtual = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callIndyVirtual",
                "(LConflictFinalImpl;)I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokedynamic(indy_virtual_idx),
                    Instruction::Ireturn,
                ],
            )?;
            let mh_ft = FieldType::Object(
                JavaStr::cow_from_str("java/lang/invoke/MethodHandle").into_owned(),
            );
            register_test_class(
                &thread,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                            name_index: target_special_name,
                            descriptor_index: mh_desc,
                            field_type: mh_ft.clone(),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                            name_index: target_virtual_name,
                            descriptor_index: mh_desc,
                            field_type: mh_ft,
                            attributes: Vec::new(),
                        },
                    ],
                    methods: vec![
                        bsm_special,
                        bsm_virtual,
                        call_exact,
                        call_indy_special,
                        call_indy_virtual,
                    ],
                    attributes: vec![Attribute::BootstrapMethods {
                        name_index: bsm_attr_name,
                        methods: vec![
                            BootstrapMethod {
                                bootstrap_method_ref: bsm_special_h,
                                arguments: Vec::new(),
                            },
                            BootstrapMethod {
                                bootstrap_method_ref: bsm_virtual_h,
                                arguments: Vec::new(),
                            },
                        ],
                    }],
                    ..Default::default()
                },
            )
            .await?
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let impl_mirror = final_impl.to_object(&thread).await?;
        let mt_i = get_method_type(&thread, &caller, "()I").await?;

        let mh_ok = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    impl_mirror.clone(),
                    "ok".to_object(&thread).await?,
                    mt_i.clone(),
                ],
            )
            .await?;
        let mh_conflict_special = thread
            .try_invoke(
                lookup_cls.name(),
                "findSpecial(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    impl_mirror.clone(),
                    "conflict".to_object(&thread).await?,
                    mt_i.clone(),
                    impl_mirror.clone(),
                ],
            )
            .await?;
        let mh_conflict_virtual = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    impl_mirror.clone(),
                    "conflict".to_object(&thread).await?,
                    mt_i.clone(),
                ],
            )
            .await?;
        let mh_abstract_special = thread
            .try_invoke(
                lookup_cls.name(),
                "findSpecial(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    impl_mirror.clone(),
                    "missing".to_object(&thread).await?,
                    mt_i.clone(),
                    impl_mirror.clone(),
                ],
            )
            .await?;
        let mh_abstract_virtual = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    impl_mirror,
                    "missing".to_object(&thread).await?,
                    mt_i,
                ],
            )
            .await?;

        caller.set_static_value("TARGET_SPECIAL", mh_conflict_special.clone())?;
        caller.set_static_value("TARGET_VIRTUAL", mh_conflict_virtual.clone())?;

        let instance =
            Value::try_from_object_async(gc, Object::new_in_async(gc, final_impl).await?).await?;
        let call_exact = caller.try_get_method(
            "callExact",
            "(Ljava/lang/invoke/MethodHandle;LConflictFinalImpl;)I",
        )?;
        let call_indy_special =
            caller.try_get_method("callIndySpecial", "(LConflictFinalImpl;)I")?;
        // Helper class in `java/lang/invoke` with the same defining loader as `MethodHandle` so
        // package-private `MethodHandle.linkToSpecial` is accessible under JVMS access checks and
        // executes directly through Fast-JIT's `linkToSpecial` path.
        let link_caller = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("java/lang/invoke/ConflictLinkSpecialCaller")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let mh_cls = pool.add_class("java/lang/invoke/MethodHandle")?;
            let link_to_special_mref = pool.add_method_ref(
                mh_cls,
                "linkToSpecial",
                "(LConflictFinalImpl;Ljava/lang/Object;)I",
            )?;
            let call_link_special = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callLinkSpecial",
                "(LConflictFinalImpl;Ljava/lang/Object;)I",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Invokestatic(link_to_special_mref),
                    Instruction::Ireturn,
                ],
            )?;
            let mh_boot_cls = thread.class("java/lang/invoke/MethodHandle").await?;
            let boot_loader = mh_boot_cls.class_loader()?.as_ref().map(Arc::downgrade);
            let cls = Class::from(
                boot_loader,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![call_link_special],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        let call_indy_virtual =
            caller.try_get_method("callIndyVirtual", "(LConflictFinalImpl;)I")?;
        let call_link_special = link_caller.try_get_method(
            "callLinkSpecial",
            "(LConflictFinalImpl;Ljava/lang/Object;)I",
        )?;

        // Warm up `callExact` into Fast-JIT with `mh_ok`.
        for _ in 0..1_200 {
            let v = thread
                .execute(&caller, &call_exact, &[mh_ok.clone(), instance.clone()])
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, 99);
        }

        // Also eagerly compile the indy and linkToSpecial callers so they execute under Fast-JIT.
        if let Some(compiler) = vm.compiler() {
            let _ = compiler
                .compile_fast_eager(&vm, &thread, &caller, &call_indy_special)
                .await;
            let _ = compiler
                .compile_fast_eager(&vm, &thread, &caller, &call_indy_virtual)
                .await;
            let _ = compiler
                .compile_fast_eager(&vm, &thread, &link_caller, &call_link_special)
                .await;
        }

        // Verify `linkToSpecial` works for a valid non-conflicting MemberName, then verify
        // conflicting-default and abstract MemberNames throw the exact JVM linkage errors.
        let ok_member = mh_ok.as_object_ref()?.value("member")?;
        let ok_res = thread
            .execute(
                &link_caller,
                &call_link_special,
                &[instance.clone(), ok_member],
            )
            .await?
            .expect("int")
            .as_i32()?;
        assert_eq!(ok_res, 99);

        let conflict_special_member = mh_conflict_special.as_object_ref()?.value("member")?;
        for _ in 0..5 {
            let err = thread
                .execute(
                    &link_caller,
                    &call_link_special,
                    &[instance.clone(), conflict_special_member.clone()],
                )
                .await
                .unwrap_err();
            let crate::Error::Throwable(t) = err else {
                panic!("linkToSpecial conflict: expected IncompatibleClassChangeError, got {err}");
            };
            assert_eq!(
                t.as_object_ref()?.class().name(),
                "java/lang/IncompatibleClassChangeError",
                "linkToSpecial must throw IncompatibleClassChangeError for conflicting defaults"
            );
        }
        let abstract_special_member = mh_abstract_special.as_object_ref()?.value("member")?;
        for _ in 0..5 {
            let err = thread
                .execute(
                    &link_caller,
                    &call_link_special,
                    &[instance.clone(), abstract_special_member.clone()],
                )
                .await
                .unwrap_err();
            let crate::Error::Throwable(t) = err else {
                panic!("linkToSpecial abstract: expected AbstractMethodError, got {err}");
            };
            assert_eq!(
                t.as_object_ref()?.class().name(),
                "java/lang/AbstractMethodError",
                "linkToSpecial must throw AbstractMethodError for abstract targets"
            );
        }

        // Conflicting default methods MUST throw `IncompatibleClassChangeError` on every call.
        for (label, mh) in [
            ("invokeExact InvokeSpecial", &mh_conflict_special),
            ("invokeExact final InvokeVirtual", &mh_conflict_virtual),
        ] {
            for _ in 0..5 {
                let err = thread
                    .execute(&caller, &call_exact, &[mh.clone(), instance.clone()])
                    .await
                    .unwrap_err();
                let crate::Error::Throwable(t) = err else {
                    panic!("{label}: expected IncompatibleClassChangeError, got {err}");
                };
                assert_eq!(
                    t.as_object_ref()?.class().name(),
                    "java/lang/IncompatibleClassChangeError",
                    "{label} must throw IncompatibleClassChangeError for conflicting defaults"
                );
            }
        }
        for (label, method) in [
            ("invokedynamic InvokeSpecial", &call_indy_special),
            ("invokedynamic final InvokeVirtual", &call_indy_virtual),
        ] {
            for _ in 0..5 {
                let err = thread
                    .execute(&caller, method, std::slice::from_ref(&instance))
                    .await
                    .unwrap_err();
                let crate::Error::Throwable(t) = err else {
                    panic!("{label}: expected IncompatibleClassChangeError, got {err}");
                };
                assert_eq!(
                    t.as_object_ref()?.class().name(),
                    "java/lang/IncompatibleClassChangeError",
                    "{label} must throw IncompatibleClassChangeError for conflicting defaults"
                );
            }
        }

        // Unimplemented abstract methods MUST throw `AbstractMethodError` under Fast-JIT.
        for (label, mh) in [
            ("abstract InvokeSpecial", &mh_abstract_special),
            ("abstract final InvokeVirtual", &mh_abstract_virtual),
        ] {
            for _ in 0..5 {
                let err = thread
                    .execute(&caller, &call_exact, &[mh.clone(), instance.clone()])
                    .await
                    .unwrap_err();
                let crate::Error::Throwable(t) = err else {
                    panic!("{label}: expected AbstractMethodError, got {err}");
                };
                assert_eq!(
                    t.as_object_ref()?.class().name(),
                    "java/lang/AbstractMethodError",
                    "{label} must throw AbstractMethodError"
                );
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "verifies IndyIc::SLOW_ONLY and DIRECT_RECEIVER_FAST null-receiver paths do not repeatedly recompile or leak thunks"
    )]
    #[cfg_attr(
        not(target_family = "wasm"),
        tokio::test(flavor = "multi_thread", worker_threads = 2)
    )]
    #[cfg_attr(target_family = "wasm", tokio::test)]
    async fn indy_slow_only_and_direct_receiver_null_do_not_recompile_thunks() -> Result<()> {
        use ristretto_classfile::{Field, FieldAccessFlags, FieldType};
        use ristretto_jit::fast::IndyIc;
        use ristretto_types::ClassRegistry;
        use std::sync::atomic::Ordering;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // Part A: Regular caller with a frozen ConstantCallSite targeting a BoundMethodHandle
        // synthetic thunk whose IndyIc is in `SLOW_ONLY`, plus a `DIRECT_RECEIVER_FAST` site
        // targeting `String.length()I`.
        let caller = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("IndySlowOnlyCaller")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let target_bmh_name = pool.add_utf8("TARGET_BMH")?;
            let target_len_name = pool.add_utf8("TARGET_LEN")?;
            let mh_desc = pool.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
            let target_bmh_fref =
                pool.add_field_ref(this_cls, "TARGET_BMH", "Ljava/lang/invoke/MethodHandle;")?;
            let target_len_fref =
                pool.add_field_ref(this_cls, "TARGET_LEN", "Ljava/lang/invoke/MethodHandle;")?;
            let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
            let ccs_init =
                pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
            let bsm_bmh_mref = pool.add_method_ref(
                this_cls,
                "bsmBmh",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_len_mref = pool.add_method_ref(
                this_cls,
                "bsmLen",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_bmh_h = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_bmh_mref)?;
            let bsm_len_h = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_len_mref)?;
            let indy_bmh = pool.add_invoke_dynamic(0, "bmh", "(I)I")?;
            let indy_len = pool.add_invoke_dynamic(1, "len", "(Ljava/lang/String;)I")?;
            let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;

            let add_method = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "add",
                "(II)I",
                2,
                2,
                vec![
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
            )?;
            let bsm_bmh = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsmBmh",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                3,
                3,
                vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Getstatic(target_bmh_fref),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
            )?;
            let bsm_len = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsmLen",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                3,
                3,
                vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Getstatic(target_len_fref),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
            )?;
            let call_bmh = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callBmh",
                "(I)I",
                2,
                1,
                vec![
                    Instruction::Iload_0,
                    Instruction::Invokedynamic(indy_bmh),
                    Instruction::Ireturn,
                ],
            )?;
            let call_len = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "callLen",
                "(Ljava/lang/String;)I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokedynamic(indy_len),
                    Instruction::Ireturn,
                ],
            )?;
            let mh_ft = FieldType::Object(
                JavaStr::cow_from_str("java/lang/invoke/MethodHandle").into_owned(),
            );
            register_test_class(
                &thread,
                ClassFile {
                    version: JAVA_7,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                            name_index: target_bmh_name,
                            descriptor_index: mh_desc,
                            field_type: mh_ft.clone(),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                            name_index: target_len_name,
                            descriptor_index: mh_desc,
                            field_type: mh_ft,
                            attributes: Vec::new(),
                        },
                    ],
                    methods: vec![add_method, bsm_bmh, bsm_len, call_bmh, call_len],
                    attributes: vec![Attribute::BootstrapMethods {
                        name_index: bsm_attr_name,
                        methods: vec![
                            BootstrapMethod {
                                bootstrap_method_ref: bsm_bmh_h,
                                arguments: Vec::new(),
                            },
                            BootstrapMethod {
                                bootstrap_method_ref: bsm_len_h,
                                arguments: Vec::new(),
                            },
                        ],
                    }],
                    ..Default::default()
                },
            )
            .await?
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let caller_mirror = caller.to_object(&thread).await?;
        let mt_iii = get_method_type(&thread, &caller, "(II)I").await?;
        let mh_add = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    caller_mirror,
                    "add".to_object(&thread).await?,
                    mt_iii,
                ],
            )
            .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let bound_args = Value::new_object(
            gc,
            Reference::try_from((obj_arr_cls.clone(), vec![7i32.to_object(&thread).await?]))?,
        );
        let mh_bmh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[mh_add, Value::Int(0), bound_args],
            )
            .await?;
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let mt_i = get_method_type(&thread, &caller, "()I").await?;
        let mh_len = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    str_mirror,
                    "length".to_object(&thread).await?,
                    mt_i,
                ],
            )
            .await?;

        caller.set_static_value("TARGET_BMH", mh_bmh)?;
        caller.set_static_value("TARGET_LEN", mh_len)?;

        let call_bmh = caller.try_get_method("callBmh", "(I)I")?;
        let call_len = caller.try_get_method("callLen", "(Ljava/lang/String;)I")?;

        if let Some(compiler) = vm.compiler() {
            // Compile `callBmh` eagerly and force its IndyIc into `SLOW_ONLY` (mirroring a
            // site rejected by FastCompiler or wasm32); subsequent calls must NOT recompile or
            // push new synthetic thunks into `retired_fast_functions`.
            let bmh_fn = compiler
                .compile_fast_eager(&vm, &thread, &caller, &call_bmh)
                .await
                .expect("compiled callBmh");
            let bmh_ic = bmh_fn.ic_table().indys.first().expect("bmh IndyIc");
            bmh_ic.state.store(IndyIc::SLOW_ONLY, Ordering::Release);

            // Warm one iteration first so target `add` and the BSM are already linked before
            // snapshotting `retired_fast_functions_len` (subsequent SLOW_ONLY calls must not
            // recompile synthetic thunks).
            let _ = thread.execute(&caller, &call_bmh, &[Value::Int(0)]).await?;
            let add_m = caller.try_get_method("add", "(II)I")?;
            let _ = compiler
                .compile_fast_eager(&vm, &thread, &caller, &add_m)
                .await;

            let retired_before = compiler.retired_fast_functions_len();
            for i in 0..50i32 {
                let v = thread
                    .execute(&caller, &call_bmh, &[Value::Int(i)])
                    .await?
                    .expect("int")
                    .as_i32()?;
                assert_eq!(v, i + 7);
            }
            assert_eq!(bmh_ic.state_value(), IndyIc::SLOW_ONLY);
            assert!(
                compiler
                    .retired_fast_functions_len()
                    .saturating_sub(retired_before)
                    <= 4,
                "IndyIc::SLOW_ONLY must not recompile synthetic thunks on repeated calls"
            );

            // Compile `callLen`, populate `DIRECT_RECEIVER_FAST`, then hammer with `null`.
            let len_fn = compiler
                .compile_fast_eager(&vm, &thread, &caller, &call_len)
                .await
                .expect("compiled callLen");
            let hello = "hello".to_object(&thread).await?;
            let v = thread
                .execute(&caller, &call_len, std::slice::from_ref(&hello))
                .await?
                .expect("int")
                .as_i32()?;
            assert_eq!(v, 5);
            let len_ic = len_fn.ic_table().indys.first().expect("len IndyIc");
            assert_eq!(len_ic.state_value(), IndyIc::DIRECT_RECEIVER_FAST);

            // Warm null-receiver calls past the JIT threshold so any one-time JDK exception-class
            // JIT compilation settles before snapshotting `retired_fast_functions_len()`.
            for _ in 0..20 {
                let first_err = thread
                    .execute(&caller, &call_len, &[Value::Object(None)])
                    .await
                    .unwrap_err();
                let crate::Error::Throwable(first_t) = first_err else {
                    panic!("expected NullPointerException, got {first_err}");
                };
                assert_eq!(
                    first_t.as_object_ref()?.class().name(),
                    "java/lang/NullPointerException"
                );
            }

            let retired_before_null = compiler.retired_fast_functions_len();
            for _ in 0..20 {
                let err = thread
                    .execute(&caller, &call_len, &[Value::Object(None)])
                    .await
                    .unwrap_err();
                let crate::Error::Throwable(t) = err else {
                    panic!("expected NullPointerException, got {err}");
                };
                assert_eq!(
                    t.as_object_ref()?.class().name(),
                    "java/lang/NullPointerException"
                );
            }
            assert_eq!(len_ic.state_value(), IndyIc::DIRECT_RECEIVER_FAST);
            assert!(
                compiler
                    .retired_fast_functions_len()
                    .saturating_sub(retired_before_null)
                    <= 4,
                "DIRECT_RECEIVER_FAST null-receiver slow path must not recompile or corrupt IndyIc"
            );
        }

        // Part B: Natural `IndyIc::SLOW_ONLY` transition on an unloadable caller with a
        // `ConstantCallSite` whose synthetic thunk carries a `const_objects` root.
        let url_arr_cls = thread.class("[Ljava/net/URL;").await?;
        let empty_urls =
            Value::new_object(gc, Reference::try_from((url_arr_cls, Vec::<Value>::new()))?);
        let custom_loader = thread
            .object(
                "java/net/URLClassLoader",
                "[Ljava/net/URL;",
                std::slice::from_ref(&empty_urls),
            )
            .await?;
        let unloadable_caller = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("UnloadableSlowOnlyCaller")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let target_name = pool.add_utf8("TARGET")?;
            let mh_desc = pool.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
            let target_fref =
                pool.add_field_ref(this_cls, "TARGET", "Ljava/lang/invoke/MethodHandle;")?;
            let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
            let ccs_init =
                pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
            let bsm_mref = pool.add_method_ref(
                this_cls,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_h = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
            let indy_idx =
                pool.add_invoke_dynamic(0, "concat", "(Ljava/lang/String;)Ljava/lang/String;")?;
            let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;
            let bsm = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                3,
                3,
                vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Getstatic(target_fref),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
            )?;
            let call = make_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "call",
                "(Ljava/lang/String;)Ljava/lang/String;",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokedynamic(indy_idx),
                    Instruction::Areturn,
                ],
            )?;
            let cf = ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: super_cls,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                    name_index: target_name,
                    descriptor_index: mh_desc,
                    field_type: FieldType::Object(
                        JavaStr::cow_from_str("java/lang/invoke/MethodHandle").into_owned(),
                    ),
                    attributes: Vec::new(),
                }],
                methods: vec![bsm, call],
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr_name,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: bsm_h,
                        arguments: Vec::new(),
                    }],
                }],
                ..Default::default()
            };
            let mut bytes = Vec::new();
            cf.to_bytes(&mut bytes)?;
            let len = i32::try_from(bytes.len())
                .map_err(|e| crate::Error::InternalError(e.to_string()))?;
            let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
            let byte_arr = Value::new_object(gc, Reference::from(signed));
            let mirror = thread
                .try_invoke(
                    "java/lang/ClassLoader",
                    "defineClass(Ljava/lang/String;[BII)Ljava/lang/Class;",
                    &[
                        custom_loader.clone(),
                        "UnloadableSlowOnlyCaller".to_object(&thread).await?,
                        byte_arr,
                        Value::Int(0),
                        Value::Int(len),
                    ],
                )
                .await?;
            ClassRegistry::for_vm(&*vm)?.class(&mirror).ok_or_else(|| {
                crate::Error::InternalError("missing unloadable caller".to_owned())
            })?
        };
        assert!(unloadable_caller.is_unloadable());

        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let mt_ss = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[str_mirror.clone(), str_mirror.clone()],
            )
            .await?;
        let mh_concat = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    str_mirror,
                    "concat".to_object(&thread).await?,
                    mt_ss,
                ],
            )
            .await?;
        let prefix_args = Value::new_object(
            gc,
            Reference::try_from((obj_arr_cls, vec!["pre:".to_object(&thread).await?]))?,
        );
        let mh_bound_str = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[mh_concat, Value::Int(0), prefix_args],
            )
            .await?;
        unloadable_caller.set_static_value("TARGET", mh_bound_str)?;

        let unl_call =
            unloadable_caller.try_get_method("call", "(Ljava/lang/String;)Ljava/lang/String;")?;
        if let Some(compiler) = vm.compiler() {
            let unl_fn = compiler
                .compile_fast_eager(&vm, &thread, &unloadable_caller, &unl_call)
                .await
                .expect("compiled unloadable call");
            let arg = "ok".to_object(&thread).await?;
            // First call lowers the BMH thunk, registers `const_objects` via `unloadable_ic_refs`
            // (`ClassHeapValue::Unrooted`) so custom-loader class unloading stays sound, and caches
            // `IndyIc::DIRECT_FAST` without recompiling thunks on subsequent calls.
            let first = thread
                .execute(&unloadable_caller, &unl_call, std::slice::from_ref(&arg))
                .await?
                .expect("string")
                .as_string()?;
            assert_eq!(first, "pre:ok");
            let unl_ic = unl_fn.ic_table().indys.first().expect("unloadable IndyIc");
            assert_eq!(unl_ic.state_value(), IndyIc::DIRECT_STATIC_FAST);

            // Warm past the JDK helper Tier-1/Tier-2 threshold so steady-state retirement count is stable.
            for _ in 0..25 {
                let res = thread
                    .execute(&unloadable_caller, &unl_call, std::slice::from_ref(&arg))
                    .await?
                    .expect("string")
                    .as_string()?;
                assert_eq!(res, "pre:ok");
            }
            let retired_before = compiler.retired_fast_functions_len();
            for _ in 0..50 {
                let res = thread
                    .execute(&unloadable_caller, &unl_call, std::slice::from_ref(&arg))
                    .await?
                    .expect("string")
                    .as_string()?;
                assert_eq!(res, "pre:ok");
            }
            assert_eq!(unl_ic.state_value(), IndyIc::DIRECT_STATIC_FAST);
            assert!(
                compiler
                    .retired_fast_functions_len()
                    .saturating_sub(retired_before)
                    <= 4,
                "unloadable IndyIc must not recompile synthetic thunks on repeated calls"
            );
        }
        let _ = custom_loader;
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises all bsm_member_descriptor_sync and try_invoke_direct_static_bsm branches"
    )]
    #[tokio::test]
    async fn bsm_member_descriptor_sync_and_direct_static_bsm_paths() -> Result<()> {
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_8,
            JavaStr,
        };
        use ristretto_classloader::{Class, Object, Reference};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        // Synthetic MemberName holder with `type` + `descriptor` to test all branches of
        // `bsm_member_descriptor_sync`.
        let holder_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("BsmDescHolder")?;
            let obj_cls_ref = pool.add_class("java/lang/Object")?;
            let f_type = pool.add_utf8("type")?;
            let d_obj = pool.add_utf8("Ljava/lang/Object;")?;
            let f_desc = pool.add_utf8("descriptor")?;
            let d_str = pool.add_utf8("Ljava/lang/String;")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: obj_cls_ref,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_type,
                            descriptor_index: d_obj,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/Object").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_desc,
                            descriptor_index: d_str,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/String").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                    ],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls))?;
            cls.finalize_field_layout()?;
            cls
        };
        let make_holder = |t: Value, d: Value| -> Result<Value> {
            let mut o = Object::new(holder_cls.clone())?;
            o.set_value("type", t)?;
            o.set_value("descriptor", d)?;
            Ok(Value::new_object(gc, Reference::Object(o)))
        };

        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let obj_mirror = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;

        // 1. String type
        let s_desc = "(I)Ljava/lang/String;".to_object(&thread).await?;
        let h_str = make_holder(s_desc.clone(), Value::Object(None))?;
        assert_eq!(
            bsm_member_descriptor_sync(&*h_str.as_object_ref()?).as_deref(),
            Some("(I)Ljava/lang/String;")
        );

        // 2. MethodType with uncached methodDescriptor (rebuilds from ptypes + rtype)
        let mt = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[str_mirror.clone(), obj_mirror.clone()],
            )
            .await?;
        mt.as_object_mut()?
            .set_value("methodDescriptor", Value::Object(None))?;
        let h_mt = make_holder(mt.clone(), Value::Object(None))?;
        assert_eq!(
            bsm_member_descriptor_sync(&*h_mt.as_object_ref()?).as_deref(),
            Some("(Ljava/lang/Object;)Ljava/lang/String;")
        );

        // 3. Null type falls back to `descriptor` field; both null -> None.
        let h_fallback = make_holder(Value::Object(None), s_desc)?;
        assert_eq!(
            bsm_member_descriptor_sync(&*h_fallback.as_object_ref()?).as_deref(),
            Some("(I)Ljava/lang/String;")
        );
        let h_none = make_holder(Value::Object(None), Value::Object(None))?;
        assert_eq!(bsm_member_descriptor_sync(&*h_none.as_object_ref()?), None);

        // 4. try_invoke_direct_static_bsm: non-DirectMethodHandle, non-static, and valid static call.
        assert!(
            try_invoke_direct_static_bsm(&thread, &Value::Object(None), &[])
                .await?
                .is_none()
        );
        let id_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&obj_mirror),
            )
            .await?;
        assert!(
            try_invoke_direct_static_bsm(&thread, &id_mh, &[])
                .await?
                .is_none()
        );

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let mt_virt = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        let virt_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    str_mirror.clone(),
                    "length".to_object(&thread).await?,
                    mt_virt,
                ],
            )
            .await?;
        assert!(
            try_invoke_direct_static_bsm(&thread, &virt_mh, &[])
                .await?
                .is_none()
        );

        // Direct static BSM: String.valueOf(Object) -> String
        let static_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    str_mirror,
                    "valueOf".to_object(&thread).await?,
                    mt,
                ],
            )
            .await?;
        let arg_s = "hello".to_object(&thread).await?;
        let direct_res = try_invoke_direct_static_bsm(&thread, &static_mh, &[arg_s]).await?;
        assert_eq!(direct_res.expect("result").as_string()?, "hello");
        // Wrong arg count returns None cleanly (defers to invokeWithArguments).
        assert!(
            try_invoke_direct_static_bsm(&thread, &static_mh, &[])
                .await?
                .is_none()
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_indy_param_load_slots_bsm_errors_and_bootstrap_class_resolution() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // 1. All param_load_slot arms
        let load_cases = [
            (Instruction::Aload_1, Some((1, 0))),
            (Instruction::Aload_2, Some((2, 0))),
            (Instruction::Aload_3, Some((3, 0))),
            (Instruction::Aload(4), Some((4, 0))),
            (Instruction::Aload_w(5), Some((5, 0))),
            (Instruction::Iload_1, Some((1, 1))),
            (Instruction::Iload_2, Some((2, 1))),
            (Instruction::Iload_3, Some((3, 1))),
            (Instruction::Iload(4), Some((4, 1))),
            (Instruction::Iload_w(5), Some((5, 1))),
            (Instruction::Lload_1, Some((1, 2))),
            (Instruction::Lload_2, Some((2, 2))),
            (Instruction::Lload_3, Some((3, 2))),
            (Instruction::Lload(4), Some((4, 2))),
            (Instruction::Lload_w(5), Some((5, 2))),
            (Instruction::Fload_1, Some((1, 3))),
            (Instruction::Fload_2, Some((2, 3))),
            (Instruction::Fload_3, Some((3, 3))),
            (Instruction::Fload(4), Some((4, 3))),
            (Instruction::Fload_w(5), Some((5, 3))),
            (Instruction::Dload_1, Some((1, 4))),
            (Instruction::Dload_2, Some((2, 4))),
            (Instruction::Dload_3, Some((3, 4))),
            (Instruction::Dload(4), Some((4, 4))),
            (Instruction::Dload_w(5), Some((5, 4))),
            (Instruction::Nop, None),
        ];
        for (ins, expected) in load_cases {
            assert_eq!(param_load_slot(&ins), expected);
        }

        // 2. field_kind_load_cat and field_type_load_cat
        assert_eq!(field_kind_load_cat(FlatFieldKind::Reference), 0);
        assert_eq!(field_kind_load_cat(FlatFieldKind::Boolean), 1);
        assert_eq!(field_kind_load_cat(FlatFieldKind::Long), 2);
        assert_eq!(field_kind_load_cat(FlatFieldKind::Float), 3);
        assert_eq!(field_kind_load_cat(FlatFieldKind::Double), 4);
        assert_eq!(
            field_type_load_cat(&FieldType::Object(ristretto_classfile::JavaString::from(
                "java/lang/Object"
            ))),
            0
        );
        assert_eq!(field_type_load_cat(&FieldType::Base(BaseType::Int)), 1);
        assert_eq!(field_type_load_cat(&FieldType::Base(BaseType::Long)), 2);
        assert_eq!(field_type_load_cat(&FieldType::Base(BaseType::Float)), 3);
        assert_eq!(field_type_load_cat(&FieldType::Base(BaseType::Double)), 4);

        // 3. get_bootstrap_method_attribute_name_and_type & get_bootstrap_method_attribute errors
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("IndyErrHost")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let utf8_idx = cp.add_utf8("notIndy")?;
        let cls = Class::from(
            None,
            ClassFile {
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                ..Default::default()
            },
        )?;
        let cf = cls.current_class_file();
        assert!(get_bootstrap_method_attribute_name_and_type(&cf.constant_pool, utf8_idx).is_err());
        assert!(get_bootstrap_method_attribute(&cls, &cf, 0).is_err());

        // 4. resolve_bootstrap_class ClassNotFound -> Throwable(NoClassDefFoundError) & accessible predicates
        let missing = JavaStr::try_from_str("com/missing/NoSuchBootstrapClass")?;
        assert!(matches!(
            resolve_bootstrap_class(&thread, &cls, missing).await,
            Err(crate::Error::Throwable(_))
        ));
        let int_prim = thread.class("int").await?;
        let int_arr = thread.class("[I").await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        assert!(is_unconditionally_accessible_bootstrap_class(&int_prim));
        assert!(!is_unconditionally_accessible_bootstrap_class(&int_arr));
        assert!(is_unconditionally_accessible_bootstrap_class(&obj_cls));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises IndyIc DIRECT_RECEIVER_FAST null-receiver and SLOW_ONLY under Fast-JIT"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn indy_slow_only_and_direct_receiver_null_under_jit() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, BootstrapMethod};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_8,
            MethodAccessFlags, ReferenceKind,
        };
        use ristretto_jit::fast::IndyIc;
        use std::sync::atomic::Ordering;

        let (vm, thread) = crate::test::thread().await?;
        assert!(vm.is_jit_enabled(), "multi-thread test must enable JIT");
        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;

        // Build a synthetic class with two `invokedynamic` call sites backed by ConstantCallSite:
        // 1) `callLen(String)I` -> String::length (DIRECT_RECEIVER_FAST + null receiver NPE)
        // 2) `callSlow(String)I` -> forced into IndyIc::SLOW_ONLY
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("DirectRecvNullJitHost")?;
        let obj_cls = pool.add_class("java/lang/Object")?;
        let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
        let ccs_init =
            pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
        let mh_fref = pool.add_field_ref(this_cls, "TARGET", "Ljava/lang/invoke/MethodHandle;")?;
        let target_name = pool.add_utf8("TARGET")?;
        let target_desc = pool.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
        let bsm_mref = pool.add_method_ref(
            this_cls,
            "bsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_h = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let indy_len = pool.add_invoke_dynamic(0, "len", "(Ljava/lang/String;)I")?;
        let indy_slow = pool.add_invoke_dynamic(0, "slow", "(Ljava/lang/String;)I")?;
        let bsm_attr = pool.add_utf8("BootstrapMethods")?;

        let bsm_m = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "bsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            4,
            3,
            vec![
                Instruction::New(ccs_cls),
                Instruction::Dup,
                Instruction::Getstatic(mh_fref),
                Instruction::Invokespecial(ccs_init),
                Instruction::Areturn,
            ],
        )?;
        let call_len_m = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "callLen",
            "(Ljava/lang/String;)I",
            4,
            1,
            vec![
                Instruction::Aload_0,
                Instruction::Invokedynamic(indy_len),
                Instruction::Ireturn,
            ],
        )?;
        let call_slow_m = make_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "callSlow",
            "(Ljava/lang/String;)I",
            4,
            1,
            vec![
                Instruction::Aload_0,
                Instruction::Invokedynamic(indy_slow),
                Instruction::Ireturn,
            ],
        )?;
        let host = register_test_class(
            &thread,
            ClassFile {
                version: JAVA_8,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: obj_cls,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                    name_index: target_name,
                    descriptor_index: target_desc,
                    field_type: FieldType::parse("Ljava/lang/invoke/MethodHandle;")?,
                    attributes: Vec::new(),
                }],
                methods: vec![bsm_m, call_len_m, call_slow_m],
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: bsm_h,
                        arguments: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )
        .await?;

        let mt_len = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        let len_handle = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    str_mirror,
                    "length".to_object(&thread).await?,
                    mt_len,
                ],
            )
            .await?;
        host.set_static_value("TARGET", len_handle)?;
        let call_len = host.try_get_method("callLen", "(Ljava/lang/String;)I")?;
        let call_slow = host.try_get_method("callSlow", "(Ljava/lang/String;)I")?;

        if let Some(compiler) = vm.compiler() {
            let compiled = compiler
                .compile_fast_eager(&vm, &thread, &host, &call_len)
                .await
                .expect("compiled direct recv host");
            let hi = "hello".to_object(&thread).await?;
            assert_eq!(
                thread
                    .execute(&host, &call_len, std::slice::from_ref(&hi))
                    .await?,
                Some(Value::Int(5))
            );
            let ic = compiled.ic_table().indys.first().expect("IndyIc");
            assert_eq!(ic.state_value(), IndyIc::DIRECT_RECEIVER_FAST);

            // Passing null receiver into DIRECT_RECEIVER_FAST must throw NullPointerException
            // without transitioning to SLOW_ONLY.
            for _ in 0..5 {
                let err = thread
                    .execute(&host, &call_len, &[Value::Object(None)])
                    .await
                    .expect_err("null receiver must throw NPE");
                let crate::Error::Throwable(exc) = err else {
                    panic!("expected Throwable NPE, got {err}");
                };
                assert_eq!(
                    exc.as_object_ref()?.class().name(),
                    "java/lang/NullPointerException"
                );
            }
            assert_eq!(ic.state_value(), IndyIc::DIRECT_RECEIVER_FAST);

            // Exercise IndyIc::SLOW_ONLY steady-state dispatch under Fast-JIT.
            let slow_fn = compiler
                .compile_fast_eager(&vm, &thread, &host, &call_slow)
                .await
                .expect("compiled slow host");
            let slow_ic = slow_fn.ic_table().indys.first().expect("slow IndyIc");
            slow_ic.state.store(IndyIc::SLOW_ONLY, Ordering::Release);
            for _ in 0..10 {
                assert_eq!(
                    thread
                        .execute(&host, &call_slow, std::slice::from_ref(&hi))
                        .await?,
                    Some(Value::Int(5))
                );
            }
            assert_eq!(slow_ic.state_value(), IndyIc::SLOW_ONLY);
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        clippy::similar_names,
        reason = "exercises resolve_static_bootstrap_arguments, try_extract_direct_constructor_plan, VolatileCallSite, custom CallSite, WrongMethodType, and invoke_method_handle_for_indy"
    )]
    #[tokio::test]
    async fn indy_bsm_args_ctor_plan_callsites_and_error_paths() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, BootstrapMethod};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_17,
            JavaStr, MethodAccessFlags, ReferenceKind,
        };
        use ristretto_classloader::{Class, Object, Reference};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        // 1. resolve_static_bootstrap_arguments covering Float, Long, Double, Dynamic (condy),
        //    and invalid tag error.
        let bsm_args_cls = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("IndyStaticArgsHost")?;
            let super_cls = cp.add_class("java/lang/Object")?;
            let f_idx = cp.add_float(1.5f32)?;
            let l_idx = cp.add_long(99i64)?;
            let d_idx = cp.add_double(2.25f64)?;
            let bad_utf8 = cp.add_utf8("notABsmArg")?;
            let cb_cls = cp.add_class("java/lang/invoke/ConstantBootstraps")?;
            let null_const_mref = cp.add_method_ref(
                cb_cls,
                "nullConstant",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/Object;",
            )?;
            let null_const_mh =
                cp.add_method_handle(ReferenceKind::InvokeStatic, null_const_mref)?;
            let dyn_idx = cp.add_dynamic(0, "_", "Ljava/lang/Object;")?;
            let bsm_attr = cp.add_utf8("BootstrapMethods")?;
            let cf = ClassFile {
                version: JAVA_17,
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: super_cls,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr,
                    methods: vec![
                        BootstrapMethod {
                            bootstrap_method_ref: null_const_mh,
                            arguments: Vec::new(),
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: null_const_mh,
                            arguments: vec![f_idx, l_idx, d_idx, dyn_idx],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: null_const_mh,
                            arguments: vec![bad_utf8],
                        },
                    ],
                }],
                ..Default::default()
            };
            let cls = Class::from(None, cf)?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };
        let cf = bsm_args_cls.current_class_file();
        let bsm_ok = get_bootstrap_method_attribute(&bsm_args_cls, &cf, 1)?;
        let resolved_args =
            resolve_static_bootstrap_arguments(&thread, &bsm_args_cls, &cf, &bsm_ok, &[]).await?;
        assert_eq!(resolved_args.len(), 4);
        assert!(resolved_args.get(3).is_some_and(Value::is_null));

        let bsm_bad = get_bootstrap_method_attribute(&bsm_args_cls, &cf, 2)?;
        assert!(
            resolve_static_bootstrap_arguments(&thread, &bsm_args_cls, &cf, &bsm_bad, &[])
                .await
                .is_err()
        );

        // 2. Non-trivial constructor class taking (CharSequence, [Ljava/lang/Object;, I) ->
        //    exercises `try_extract_direct_constructor_plan` subtype/array checks + `invokedynamic`
        //    DirectConstructor execution path!
        let target_cls = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("IndyNonTrivialCtorBox")?;
            let super_cls = cp.add_class("java/lang/Object")?;
            let obj_init = cp.add_method_ref(super_cls, "<init>", "()V")?;
            let f_cs = cp.add_utf8("cs")?;
            let d_cs = cp.add_utf8("Ljava/lang/CharSequence;")?;
            let f_arr = cp.add_utf8("arr")?;
            let d_arr = cp.add_utf8("[Ljava/lang/Object;")?;
            let f_num = cp.add_utf8("num")?;
            let d_num = cp.add_utf8("I")?;
            let fr_cs = cp.add_field_ref(this_cls, "cs", "Ljava/lang/CharSequence;")?;
            let fr_arr = cp.add_field_ref(this_cls, "arr", "[Ljava/lang/Object;")?;
            let fr_num = cp.add_field_ref(this_cls, "num", "I")?;
            // Extra `Iinc` ensures `analyze_trivial_constructor` returns None, forcing
            // `try_extract_direct_constructor_plan` + DirectConstructor exec path!
            let init_m = make_method(
                &mut cp,
                MethodAccessFlags::PUBLIC,
                "<init>",
                "(Ljava/lang/CharSequence;[Ljava/lang/Object;I)V",
                4,
                4,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokespecial(obj_init),
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Putfield(fr_cs),
                    Instruction::Aload_0,
                    Instruction::Aload_2,
                    Instruction::Putfield(fr_arr),
                    Instruction::Iinc(3, 1),
                    Instruction::Aload_0,
                    Instruction::Iload_3,
                    Instruction::Putfield(fr_num),
                    Instruction::Return,
                ],
            )?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_17,
                    constant_pool: cp,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_cs,
                            descriptor_index: d_cs,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/CharSequence").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_arr,
                            descriptor_index: d_arr,
                            field_type: FieldType::Array(Box::new(FieldType::Object(
                                JavaStr::cow_from_str("java/lang/Object").into_owned(),
                            ))),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_num,
                            descriptor_index: d_num,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                    ],
                    methods: vec![init_m],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let target_mirror = target_cls.to_object(&thread).await?;
        let ctor_mt = get_method_type(
            &thread,
            &target_cls,
            "(Ljava/lang/CharSequence;[Ljava/lang/Object;I)V",
        )
        .await?;
        let ctor_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), target_mirror, ctor_mt],
            )
            .await?;
        let ccs = thread
            .object(
                "java/lang/invoke/ConstantCallSite",
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&ctor_mh),
            )
            .await?;

        // Call-site descriptor narrows `CharSequence` -> `String` and `[Object` -> `[String`!
        let str_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/String").into_owned());
        let str_arr_ft = FieldType::Array(Box::new(str_ft.clone()));
        let int_ft = FieldType::Base(BaseType::Int);
        let box_ft = FieldType::Object(JavaStr::cow_from_str("IndyNonTrivialCtorBox").into_owned());
        let integer_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/Integer").into_owned());
        let plan = try_extract_direct_constructor_plan(
            &thread,
            &bsm_args_cls,
            &ccs,
            &[str_ft.clone(), str_arr_ft.clone(), int_ft.clone()],
            Some(&box_ft),
        )
        .await?;
        assert!(plan.is_some());
        // Mismatched arity / primitive / void return return None cleanly.
        assert!(
            try_extract_direct_constructor_plan(
                &thread,
                &bsm_args_cls,
                &ccs,
                &[str_ft, str_arr_ft.clone(), int_ft.clone()],
                None,
            )
            .await?
            .is_none()
        );
        assert!(
            try_extract_direct_constructor_plan(
                &thread,
                &bsm_args_cls,
                &ccs,
                &[int_ft.clone(), int_ft.clone(), int_ft.clone()],
                Some(&box_ft),
            )
            .await?
            .is_none()
        );
        assert!(
            try_extract_direct_constructor_plan(
                &thread,
                &bsm_args_cls,
                &ccs,
                &[integer_ft, str_arr_ft],
                Some(&box_ft),
            )
            .await?
            .is_none()
        );

        // 3. VolatileCallSite & custom CallSite subclass (`get_call_site_target` fallback)
        let vcs = thread
            .object(
                "java/lang/invoke/VolatileCallSite",
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&ctor_mh),
            )
            .await?;
        assert!(read_standard_call_site_target(&vcs).is_some());
        let vcs_target = get_call_site_target(&thread, &vcs).await?;
        assert!(!vcs_target.is_null());

        let mcs_cls = thread.class("java/lang/invoke/MutableCallSite").await?;
        let custom_cs_cls = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("IndyCustomCallSite")?;
            let super_cls = cp.add_class("java/lang/invoke/MutableCallSite")?;
            let super_init =
                cp.add_method_ref(super_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
            let init_m = make_method(
                &mut cp,
                MethodAccessFlags::PUBLIC,
                "<init>",
                "(Ljava/lang/invoke/MethodHandle;)V",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Invokespecial(super_init),
                    Instruction::Return,
                ],
            )?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_17,
                    constant_pool: cp,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![init_m],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(mcs_cls))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };
        let custom_cs = thread
            .object(
                custom_cs_cls.name(),
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&ctor_mh),
            )
            .await?;
        assert!(read_standard_call_site_target(&custom_cs).is_none());
        let custom_target = get_call_site_target(&thread, &custom_cs).await?;
        assert!(!custom_target.is_null());

        // 4. Direct invokedynamic execution of DirectConstructor + WrongMethodTypeException BSM
        let runner_cls = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("IndyDirectCtorRunner")?;
            let super_cls = cp.add_class("java/lang/Object")?;
            let f_cs = cp.add_utf8("CS")?;
            let d_cs = cp.add_utf8("Ljava/lang/invoke/CallSite;")?;
            let fr_cs = cp.add_field_ref(this_cls, "CS", "Ljava/lang/invoke/CallSite;")?;
            let bsm_mref = cp.add_method_ref(
                this_cls,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_mh = cp.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
            let indy_ctor = cp.add_invoke_dynamic(
                0,
                "make",
                "(Ljava/lang/CharSequence;[Ljava/lang/Object;I)LIndyNonTrivialCtorBox;",
            )?;
            let indy_bad_mt = cp.add_invoke_dynamic(0, "badType", "(I)I")?;
            let bsm_attr = cp.add_utf8("BootstrapMethods")?;
            let bsm_m = make_method(
                &mut cp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "bsm",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                2,
                3,
                vec![Instruction::Getstatic(fr_cs), Instruction::Areturn],
            )?;
            let make_m = make_method(
                &mut cp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "makeBox",
                "(Ljava/lang/String;[Ljava/lang/String;I)LIndyNonTrivialCtorBox;",
                4,
                3,
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Iload_2,
                    Instruction::Invokedynamic(indy_ctor),
                    Instruction::Areturn,
                ],
            )?;
            let bad_m = make_method(
                &mut cp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "badCall",
                "(I)I",
                2,
                1,
                vec![
                    Instruction::Iload_0,
                    Instruction::Invokedynamic(indy_bad_mt),
                    Instruction::Ireturn,
                ],
            )?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_17,
                    constant_pool: cp,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![Field {
                        access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                        name_index: f_cs,
                        descriptor_index: d_cs,
                        field_type: FieldType::Object(
                            JavaStr::cow_from_str("java/lang/invoke/CallSite").into_owned(),
                        ),
                        attributes: Vec::new(),
                    }],
                    methods: vec![bsm_m, make_m, bad_m],
                    attributes: vec![Attribute::BootstrapMethods {
                        name_index: bsm_attr,
                        methods: vec![BootstrapMethod {
                            bootstrap_method_ref: bsm_mh,
                            arguments: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };
        runner_cls.set_static_value("CS", ccs)?;
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let str_arr = Value::new_object(
            gc,
            Reference::try_from((str_arr_cls, vec!["a".to_object(&thread).await?]))?,
        );
        let make_m = runner_cls.try_get_method(
            "makeBox",
            "(Ljava/lang/String;[Ljava/lang/String;I)LIndyNonTrivialCtorBox;",
        )?;
        let box_val = thread
            .execute(
                &runner_cls,
                &make_m,
                &["hi".to_object(&thread).await?, str_arr, Value::Int(41)],
            )
            .await?
            .expect("box");
        assert_eq!(box_val.as_object_ref()?.value("num")?.as_i32()?, 42);

        // Wrong MethodType from BSM -> WrongMethodTypeException / BootstrapMethodError
        let bad_m = runner_cls.try_get_method("badCall", "(I)I")?;
        assert!(
            thread
                .execute(&runner_cls, &bad_m, &[Value::Int(1)])
                .await
                .is_err()
        );

        // 5. invoke_method_handle_for_indy with synthetic holder (missing vmentry & member -> error)
        let fake_mh_cls = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("IndyFakeMh")?;
            let super_cls = cp.add_class("java/lang/Object")?;
            let f_form = cp.add_utf8("form")?;
            let f_member = cp.add_utf8("member")?;
            let d_obj = cp.add_utf8("Ljava/lang/Object;")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_17,
                    constant_pool: cp,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_form,
                            descriptor_index: d_obj,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/Object").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_member,
                            descriptor_index: d_obj,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/Object").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                    ],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls))?;
            cls.finalize_field_layout()?;
            cls
        };
        let empty_fake =
            Value::new_object(gc, Reference::Object(Object::new(fake_mh_cls.clone())?));
        assert!(
            invoke_method_handle_for_indy(&thread, &empty_fake, Vec::new())
                .await
                .is_err()
        );
        // Synthetic MH with `member` populated (no `form`) calls `call_method_handle_target`.
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let mt_len = get_method_type(&thread, &bsm_args_cls, "()I").await?;
        let len_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    str_mirror,
                    "length".to_object(&thread).await?,
                    mt_len,
                ],
            )
            .await?;
        let real_member = len_mh.as_object_ref()?.value("member")?;
        let mut fake_with_member = Object::new(fake_mh_cls)?;
        fake_with_member.set_value("member", real_member)?;
        let fake_val = Value::new_object(gc, Reference::Object(fake_with_member));
        let len_res = invoke_method_handle_for_indy(
            &thread,
            &fake_val,
            vec!["abcd".to_object(&thread).await?],
        )
        .await?;
        assert_eq!(len_res, Value::Int(4));

        Ok(())
    }
}
