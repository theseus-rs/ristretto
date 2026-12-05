use crate::bounds;
use crate::java::lang::class::get_class_name;
use crate::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_classfile::ReferenceKind;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classfile::{CONSTRUCTOR_NAME, JAVA_17, JavaStr};
use ristretto_classloader::{Class, Object, ResolvedMethod, Value};
use ristretto_macros::async_method;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{JavaObject, method_resolution};
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use tracing::debug;

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.invoke([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn invoke<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_handle(thread, parameters, "invoke").await
}

/// Preserve the argument vector through `LambdaForm` dispatch. Its leading `MethodHandle` is
/// already the receiver expected by the entry point; only the direct-member fallback removes it.
async fn invoke_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
    operation: &str,
) -> Result<Option<Value>> {
    let call_site_type = parameters.call_site_type.take();
    let mut arguments = parameters.into_vec();
    let handle = arguments
        .first_mut()
        .ok_or_else(|| InternalError(format!("{operation} requires a method handle")))?;
    if let Some(site) = call_site_type {
        let actual = handle.as_object_ref()?.value("type")?;
        if !matches!((&actual, &site), (Value::Object(Some(a)), Value::Object(Some(b))) if a.ptr_eq(b))
        {
            if operation == "invokeExact" {
                return Err(ristretto_types::JavaError::WrongMethodTypeException(
                    "Expected exact MethodHandle type".into(),
                )
                .into());
            }
            *handle = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandle",
                    "asType(Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                    &[handle.clone(), site],
                )
                .await?;
        }
    }
    let (form, member) = {
        let handle = handle.as_object_ref()?;
        (handle.value("form").ok(), handle.value("member").ok())
    };

    if let Some(form) = form.filter(|value| !value.is_null()) {
        let entry = form.as_object_ref()?.value("vmentry").ok();
        if let Some(entry) = entry.filter(|value| !value.is_null()) {
            return call_method_handle_target(thread, &entry, arguments)
                .await
                .map(Some);
        }
    }

    if let Some(member) = member.filter(|value| !value.is_null()) {
        arguments.remove(0);
        return call_method_handle_target(thread, &member, arguments)
            .await
            .map(Some);
    }

    Err(InternalError(
        "MethodHandle has neither vmentry nor member".to_string(),
    ))
}

/// Interpret a `LambdaForm` by executing its names array.
/// This is an alternative to dispatching through Holder methods, which avoids the argument layout
/// issues that occur with compiled `LambdaForm`s.
#[async_method]
async fn interpret_lambda_form<T: Thread + 'static>(
    thread: Arc<T>,
    form: &Value,
    input_args: Vec<Value>,
) -> Result<Value> {
    let (arity, result_index, names_elements) = {
        let form_ref = form.as_object_ref()?;
        let arity = usize::try_from(form_ref.value("arity")?.as_i32()?)?;
        let result_index = form_ref.value("result")?.as_i32()?;
        let names = form_ref.value("names")?;
        let names_elements = get_object_array_elements(&names)?;
        (arity, result_index, names_elements)
    };

    // Create the values array initialized with input arguments
    let mut values: Vec<Value> = Vec::with_capacity(names_elements.len());

    // First `arity` entries are the input arguments
    for (i, arg) in input_args.into_iter().enumerate() {
        if i >= arity {
            break;
        }
        values.push(arg);
    }

    // Pad with nulls if we don't have enough input arguments
    while values.len() < arity {
        values.push(Value::Object(None));
    }

    // Execute each Name beyond the input parameters
    for name in names_elements.iter().skip(arity) {
        if name.is_null() {
            values.push(Value::Object(None));
            continue;
        }

        let result = match interpret_name(thread.clone(), name, &values).await {
            Ok(v) => v,
            Err(e) => {
                return Err(e);
            }
        };
        values.push(result);
    }

    // Return the result
    if result_index < 0 {
        Ok(Value::Object(None))
    } else {
        let result_idx = usize::try_from(result_index)?;
        if result_idx < values.len() {
            Ok(bounds::index(&values, result_idx, "LambdaForm result")?.clone())
        } else {
            Err(InternalError(format!(
                "LambdaForm result index {} out of bounds (values len={})",
                result_index,
                values.len()
            )))
        }
    }
}

/// Interpret a single `Name` from a `LambdaForm`'s names array.
#[async_method]
async fn interpret_name<T: Thread + 'static>(
    thread: Arc<T>,
    name: &Value,
    values: &[Value],
) -> Result<Value> {
    let (args_elements, function, type_val_opt) = {
        let name_ref = name.as_object_ref()?;
        let args = name_ref.value("arguments")?;
        let args_elements = get_object_array_elements(&args)?;
        let function = name_ref.value("function")?;
        let type_val_opt = name_ref.value("type").ok();
        (args_elements, function, type_val_opt)
    };

    // Resolve each argument; if it's a Name, look it up in values
    let mut resolved_args: Vec<Value> = Vec::with_capacity(args_elements.len());
    for arg_val in &args_elements {
        let resolved = resolve_lambda_form_argument(arg_val, values)?;
        resolved_args.push(resolved);
    }

    // Extract function information
    let (intrinsic_name, member, resolved_handle) = {
        let function_ref = function.as_object_ref()?;

        // Check for intrinsic operations first by enum name (ordinals differ across JDKs;
        // e.g. on Java 11, ordinal 1 is GUARD_WITH_CATCH while IDENTITY is ordinal 8).
        let intrinsic_name = if let Ok(intrinsic_name_val) = function_ref.value("intrinsicName")
            && !intrinsic_name_val.is_null()
        {
            intrinsic_name_val
                .as_object_ref()
                .and_then(|obj| obj.value("name"))
                .and_then(|v| v.as_string())
                .ok()
        } else {
            None
        };

        let member = function_ref.value("member")?;
        let resolved_handle = function_ref.value("resolvedHandle").ok();
        (intrinsic_name, member, resolved_handle)
    };

    // Handle intrinsic operations
    if let Some(intrinsic) = &intrinsic_name {
        match intrinsic.as_str() {
            "IDENTITY" => {
                if let Some(arg) = resolved_args.first() {
                    return Ok(arg.clone());
                }
                return Ok(Value::Object(None));
            }
            "ZERO" => {
                if let Some(type_val) = &type_val_opt
                    && !type_val.is_null()
                {
                    return Ok(get_zero_value(type_val));
                }
                return Ok(Value::Object(None));
            }
            // NONE and other intrinsics; fall through to regular dispatch
            _ => {}
        }
    }

    // Invoke via `member` if present; otherwise fall back to `resolvedHandle` (used by
    // NamedFunction(MethodHandle) constructors on Java 8/11 such as asCollector/spreadInvoker).
    let result = if !member.is_null() {
        call_method_handle_target(thread.clone(), &member, resolved_args).await?
    } else if let Some(handle) = resolved_handle.filter(|v| !v.is_null()) {
        let mut call_args = Vec::with_capacity(resolved_args.len() + 1);
        call_args.push(handle);
        call_args.extend(resolved_args);
        invoke_handle(thread.clone(), Parameters::new(call_args), "invokeBasic")
            .await?
            .unwrap_or(Value::Object(None))
    } else {
        return Err(InternalError(
            "NamedFunction has neither member nor resolvedHandle - cannot invoke".to_string(),
        ));
    };

    // Check if we need to box the result based on the Name's expected type
    if let Some(type_val) = &type_val_opt {
        let expected_object = is_object_type(type_val);
        if expected_object && is_primitive(&result) {
            // Box the primitive result
            return box_primitive(&thread, result).await;
        }
    }

    Ok(result)
}

/// Get elements from an object array Value
fn get_object_array_elements(value: &Value) -> Result<Vec<Value>> {
    let ref_guard = value.as_reference()?;
    let (_, elements) = ref_guard.as_class_vec_ref()?;
    Ok(elements)
}

/// Resolve a `LambdaForm` argument; if it's a `Name`, look up its value
fn resolve_lambda_form_argument(arg_val: &Value, values: &[Value]) -> Result<Value> {
    if arg_val.is_null() {
        return Ok(arg_val.clone());
    }

    // Check if this is a Name (index reference to earlier value)
    let class_name = get_object_class_name(arg_val);

    if let Some(name) = class_name {
        if name == "java/lang/invoke/LambdaForm$Name" {
            // It's a Name; get its index and look up the value
            let arg_ref = arg_val.as_object_ref()?;
            let index = usize::try_from(arg_ref.value("index")?.as_i32()?)?;
            return Ok(bounds::index(values, index, "LambdaForm name")?.clone());
        }
        // It's a constant value; unbox if needed
        return unbox_if_wrapper(arg_val);
    }

    Ok(arg_val.clone())
}

/// Get the class name of an object Value, or None if not an object
fn get_object_class_name(value: &Value) -> Option<String> {
    value
        .as_object_ref()
        .ok()
        .map(|obj| obj.class().name().to_string())
}

/// Unbox a primitive wrapper to its value
fn unbox_if_wrapper(value: &Value) -> Result<Value> {
    let Ok(obj_ref) = value.as_object_ref() else {
        return Ok(value.clone());
    };

    let class_name = obj_ref.class().name();

    match class_name {
        "java/lang/Integer"
        | "java/lang/Boolean"
        | "java/lang/Byte"
        | "java/lang/Short"
        | "java/lang/Character" => {
            let v = obj_ref.value("value")?.as_i32()?;
            Ok(Value::Int(v))
        }
        "java/lang/Long" => {
            let v = obj_ref.value("value")?.as_i64()?;
            Ok(Value::Long(v))
        }
        "java/lang/Float" => {
            let v = obj_ref.value("value")?.as_f32()?;
            Ok(Value::Float(v))
        }
        "java/lang/Double" => {
            let v = obj_ref.value("value")?.as_f64()?;
            Ok(Value::Double(v))
        }
        _ => Ok(value.clone()),
    }
}

/// Get a zero value for the given type.
/// Used by the `ZERO` intrinsic in `LambdaForm` interpretation.
fn get_zero_value(type_val: &Value) -> Value {
    // The type field in Name is a BasicType byte
    // BasicType: L=0 (object), I=1 (int), J=2 (long), F=3 (float), D=4 (double), V=5 (void)
    if let Ok(basic_type) = type_val.as_i32() {
        return match basic_type {
            1 => Value::Int(0),      // I_TYPE = int
            2 => Value::Long(0),     // J_TYPE = long
            3 => Value::Float(0.0),  // F_TYPE = float
            4 => Value::Double(0.0), // D_TYPE = double
            // L_TYPE (0), V_TYPE (5), and others default to null
            _ => Value::Object(None),
        };
    }

    // Try to get BasicType from its ordinal if it's an enum
    if let Ok(obj_ref) = type_val.as_object_ref()
        && obj_ref.class().name() == "java/lang/invoke/LambdaForm$BasicType"
        && let Ok(ordinal) = obj_ref.value("ordinal").and_then(|v| v.as_i32())
    {
        return match ordinal {
            1 => Value::Int(0),      // I_TYPE
            2 => Value::Long(0),     // J_TYPE
            3 => Value::Float(0.0),  // F_TYPE
            4 => Value::Double(0.0), // D_TYPE
            // L_TYPE (0), V_TYPE (5), and others default to null
            _ => Value::Object(None),
        };
    }

    // Default to null object
    Value::Object(None)
}

/// Check if a `BasicType` value indicates an object type (`L_TYPE` = 0).
fn is_object_type(type_val: &Value) -> bool {
    // BasicType: L_TYPE=0 (object), I_TYPE=1 (int), J_TYPE=2 (long), etc.
    if let Ok(basic_type) = type_val.as_i32() {
        return basic_type == 0; // L_TYPE
    }

    // Try to get BasicType from its ordinal if it's an enum
    if let Ok(obj_ref) = type_val.as_object_ref()
        && obj_ref.class().name() == "java/lang/invoke/LambdaForm$BasicType"
        && let Ok(ordinal) = obj_ref.value("ordinal").and_then(|v| v.as_i32())
    {
        return ordinal == 0; // L_TYPE
    }

    false
}

/// Check if a Value is a primitive type.
fn is_primitive(value: &Value) -> bool {
    matches!(
        value,
        Value::Int(_) | Value::Long(_) | Value::Float(_) | Value::Double(_)
    )
}

/// Box a primitive value into its wrapper object.
async fn box_primitive<T: Thread + 'static>(thread: &T, value: Value) -> Result<Value> {
    match value {
        Value::Int(v) => v.to_object(thread).await,
        Value::Long(v) => v.to_object(thread).await,
        Value::Float(v) => v.to_object(thread).await,
        Value::Double(v) => v.to_object(thread).await,
        other => Ok(other), // Not a primitive, return as-is
    }
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.invokeBasic([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn invoke_basic<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_handle(thread, parameters, "invokeBasic").await
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.invokeExact([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn invoke_exact<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_handle(thread, parameters, "invokeExact").await
}

/// Finds a method in the class hierarchy, starting with the target class and falling back
/// to the receiver's class hierarchy if not found.
///
/// This is needed for lambda methods where MemberName.clazz may be Object but the actual
/// lambda method is defined in an interface (like Function.andThen).
async fn find_method_in_hierarchy<T: Thread + 'static>(
    thread: &Arc<T>,
    target_class: &Arc<Class>,
    receiver: &Value,
    method_name: &str,
    method_descriptor: &str,
) -> Result<ResolvedMethod> {
    let receiver_class = method_resolution::receiver_class(thread.as_ref(), receiver).await?;
    let target = target_class
        .resolve_method(method_name, method_descriptor)
        .or_else(|error| {
            // Synthetic lambda MemberNames may initially refer to Object.
            if method_name.starts_with("lambda$") && target_class.name() == "java/lang/Object" {
                receiver_class.resolve_method(method_name, method_descriptor)
            } else {
                Err(error)
            }
        })?;
    Ok(receiver_class.select_concrete_method(&target)?)
}

/// Searches for a method in a class's hierarchy, including interfaces.
fn search_class_hierarchy_for_method(
    class: &Arc<Class>,
    method_name: &str,
    method_descriptor: &str,
) -> Result<Option<ResolvedMethod>> {
    // Check the class itself
    if let Ok(method) = class.try_get_method(method_name, method_descriptor) {
        return Ok(Some(ResolvedMethod {
            declaring_class: class.clone(),
            method,
        }));
    }

    // Check interfaces
    if let Ok(interfaces) = class.interfaces() {
        for interface in interfaces {
            if let Ok(method) = interface.try_get_method(method_name, method_descriptor) {
                return Ok(Some(ResolvedMethod {
                    declaring_class: interface.clone(),
                    method,
                }));
            }
            // Recursively check super-interfaces
            if let Some(result) =
                search_class_hierarchy_for_method(&interface, method_name, method_descriptor)?
            {
                return Ok(Some(result));
            }
        }
    }

    // Check parent class
    if let Ok(Some(parent)) = class.parent()
        && let Some(result) =
            search_class_hierarchy_for_method(&parent, method_name, method_descriptor)?
    {
        return Ok(Some(result));
    }

    Ok(None)
}

/// Finds a static lambda method by searching the class hierarchy of the first argument.
///
/// This is used when a static lambda method (like those in interface default methods)
/// cannot be found on the specified target class.
fn find_static_lambda_method<T: Thread + 'static>(
    _thread: &Arc<T>,
    arguments: &[Value],
    method_name: &str,
    method_descriptor: &str,
) -> Option<ResolvedMethod> {
    // For static lambda methods, the first argument is often the captured 'this'
    // which is the interface instance. Search its class hierarchy.
    for arg in arguments {
        if let Ok(arg_obj) = arg.as_object_ref() {
            let arg_class = arg_obj.class().clone();
            if let Ok(Some(result)) =
                search_class_hierarchy_for_method(&arg_class, method_name, method_descriptor)
            {
                return Some(result);
            }
        }
    }
    None
}

/// `MethodType` is immutable, and the JDK caches its descriptor after the first request.
/// Reuse that value for every kind of method-handle target, retaining Java's implementation
/// for an empty cache or a JDK without the cache field. No class-loader or receiver is cached.
async fn method_type_descriptor<T: Thread + 'static>(
    thread: &Arc<T>,
    method_type: &Value,
) -> Result<String> {
    let cached = method_type.as_object_ref()?.value("methodDescriptor").ok();
    if let Some(descriptor) = cached.filter(|value| !value.is_null()) {
        return Ok(descriptor.as_string()?);
    }
    thread
        .invoke(
            "java.lang.invoke.MethodType",
            "toMethodDescriptorString()Ljava/lang/String;",
            std::slice::from_ref(method_type),
        )
        .await?
        .ok_or_else(|| InternalError("Invalid MethodType".to_string()))?
        .as_string()
        .map_err(Into::into)
}

/// Helper: Actually invokes the target referenced by a `MethodHandle`.
#[expect(clippy::too_many_lines)]
#[async_method]
pub async fn call_method_handle_target<T: Thread + 'static>(
    thread: Arc<T>,
    member: &Value,
    mut arguments: Vec<Value>,
) -> Result<Value> {
    let (member_class, member_type, member_name, member_descriptor, flags) = {
        let member = member.as_object_ref()?;
        let class = member.value("clazz")?;
        let member_type = member.value("type");
        let member_name = member.value("name")?.as_string()?;
        let member_descriptor = member.value("descriptor");
        let flags = member.value("flags")?.as_i32()?;
        (class, member_type, member_name, member_descriptor, flags)
    };
    let target_class_name = {
        let target_class_object = member_class.as_object_ref()?;
        get_class_name(&target_class_object)?
    };

    // Handle Holder classes and LambdaForm classes specially; these are synthetic entry points
    // that may have dynamically generated methods not present in the pre-compiled class files.
    // We use the LambdaForm interpreter to dispatch these methods.
    if is_holder_class(&target_class_name) {
        debug!(
            "call_method_handle_target: dispatching to holder method {target_class_name}::{member_name}"
        );
        return dispatch_holder_method(thread, &member_name, arguments).await;
    }

    debug!("call_method_handle_target: NOT a holder class: {target_class_name}");

    let target_class = match crate::java::lang::class::get_class(&*thread, &member_class).await {
        Ok(c) => c,
        Err(e) => {
            debug!(
                "call_method_handle_target: Failed to load class '{}': {:?}",
                target_class_name, e
            );
            return Err(e);
        }
    };

    debug!(
        "call_method_handle_target: target_class={}, member_name={}, args={}",
        target_class_name,
        member_name,
        arguments.len()
    );

    // Get flags to determine the kind of member and operation
    let reference_kind_value = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let reference_kind_value = u8::try_from(reference_kind_value)?;
    let reference_kind = ReferenceKind::try_from(reference_kind_value)?;

    if matches!(
        reference_kind,
        ReferenceKind::GetField
            | ReferenceKind::PutField
            | ReferenceKind::GetStatic
            | ReferenceKind::PutStatic
    ) {
        let slot = usize::try_from(
            super::methodhandlenatives::member_field_offset(&*thread, member).await?,
        )?;
        return match reference_kind {
            ReferenceKind::GetStatic => Ok(target_class.static_value(slot)?),
            ReferenceKind::PutStatic => {
                target_class.set_static_value(
                    slot,
                    bounds::index(&arguments, 0, "static field value")?.clone(),
                )?;
                Ok(Value::Object(None))
            }
            _ => {
                let receiver = bounds::index(&arguments, 0, "field receiver")?;
                if receiver.is_null() {
                    return Err(NullPointerException(Some(format!(
                        "Null receiver for {target_class_name}.{member_name}"
                    )))
                    .into());
                }
                if reference_kind == ReferenceKind::GetField {
                    Ok(receiver.as_object_ref()?.value(slot)?)
                } else {
                    receiver
                        .as_object_mut()?
                        .set_value(slot, bounds::index(&arguments, 1, "field value")?.clone())?;
                    Ok(Value::Object(None))
                }
            }
        };
    }

    let member_descriptor = if let Ok(type_val) = &member_type {
        let type_class = get_object_class_name(type_val);

        if let Some(class_name) = type_class {
            if class_name == "java/lang/invoke/MethodType" {
                method_type_descriptor(&thread, type_val).await?
            } else {
                // Unknown type; try to use descriptor field
                if let Ok(descriptor) = member_descriptor.and_then(|value| value.as_string()) {
                    descriptor
                } else {
                    return Err(InternalError(
                        ["MemberName has unknown type class: ", &class_name].concat(),
                    ));
                }
            }
        } else if let Ok(descriptor) = member_descriptor.and_then(|value| value.as_string()) {
            descriptor
        } else {
            return Err(InternalError(
                "MemberName missing type/descriptor".to_string(),
            ));
        }
    } else if let Ok(descriptor) = member_descriptor.and_then(|value| value.as_string()) {
        descriptor
    } else {
        return Err(InternalError(
            "MemberName missing type/descriptor".to_string(),
        ));
    };

    debug!(
        "call_method_handle_target: class={}, name={}, descriptor={}, kind={:?}, args={}",
        target_class_name,
        member_name,
        member_descriptor,
        reference_kind,
        arguments.len()
    );

    match reference_kind {
        ReferenceKind::InvokeVirtual | ReferenceKind::InvokeInterface => {
            if arguments.is_empty() {
                return Err(InternalError(
                    [
                        "InvokeVirtual/Interface requires receiver: ",
                        &target_class_name,
                        ".",
                        &member_name,
                        &member_descriptor,
                    ]
                    .concat(),
                ));
            }
            let receiver = arguments.remove(0);

            // Check for null receiver; this is a NullPointerException
            if receiver.is_null() {
                return Err(NullPointerException(Some(
                    [
                        "Cannot invoke virtual method ",
                        &target_class_name,
                        ".",
                        &member_name,
                        &member_descriptor,
                        " on null",
                    ]
                    .concat(),
                ))
                .into());
            }

            // Try to find method on target class first, then on receiver's class if not found
            // This handles lambda methods where MemberName.clazz may be Object but the
            // lambda method is defined on the actual interface/class
            let target = find_method_in_hierarchy(
                &thread,
                &target_class,
                &receiver,
                &member_name,
                &member_descriptor,
            )
            .await?;

            let mut call_arguments = vec![receiver];
            call_arguments.extend(arguments);
            let result = thread
                .execute(&target.declaring_class, &target.method, &call_arguments)
                .await?;
            // For void methods, return null; otherwise return the result
            Ok(result.unwrap_or(Value::Object(None)))
        }
        ReferenceKind::InvokeStatic => {
            // For static methods (including static lambda methods), try the target class first
            // If not found and it's a lambda method, try to find it in arguments' class hierarchy
            let target = match target_class.resolve_method(&member_name, &member_descriptor) {
                Ok(target) => target,
                Err(_) if member_name.starts_with("lambda$") => {
                    // For lambda methods, try to find in argument's class hierarchy
                    find_static_lambda_method(&thread, &arguments, &member_name, &member_descriptor)
                        .ok_or_else(|| {
                            InternalError(
                                [
                                    "Static lambda method not found: ",
                                    &target_class_name,
                                    ".",
                                    &member_name,
                                    &member_descriptor,
                                ]
                                .concat(),
                            )
                        })?
                }
                Err(e) => return Err(e.into()),
            };
            let result = thread
                .execute(&target.declaring_class, &target.method, &arguments)
                .await?;
            Ok(result.unwrap_or(Value::Object(None)))
        }
        ReferenceKind::InvokeSpecial | ReferenceKind::NewInvokeSpecial => {
            invoke_special(
                thread,
                target_class,
                member_name,
                member_descriptor,
                arguments,
                matches!(reference_kind, ReferenceKind::NewInvokeSpecial),
            )
            .await
        }
        _ => Err(InternalError(format!(
            "Unexpected method reference kind {reference_kind}"
        ))),
    }
}

/// Helper: Invokes a special method (constructor, private method, or super call).
///
/// # Errors
///
/// Returns an error if the method cannot be found or executed.
async fn invoke_special<T: Thread + 'static>(
    thread: Arc<T>,
    target_class: Arc<Class>,
    method_name: String,
    method_descriptor: String,
    mut arguments: Vec<Value>,
    is_constructor: bool,
) -> Result<Value> {
    // For constructor invocations (<init> methods):
    // - NewInvokeSpecial (is_constructor=true): Always allocate + invoke
    // - InvokeSpecial with <init>: If arguments is empty, treat as NewInvokeSpecial
    //   This handles the case where MethodHandle machinery uses InvokeSpecial for constructors
    let is_constructor_invocation =
        is_constructor || (method_name == CONSTRUCTOR_NAME && arguments.is_empty());

    if is_constructor_invocation {
        // Allocate object and invoke constructor
        let after_open = method_descriptor
            .split_once('(')
            .map_or(method_descriptor.as_str(), |(_, rest)| rest);
        let descriptor = after_open
            .rsplit_once(')')
            .map_or(after_open, |(params, _)| params);

        if let Some(allocation_class_name) = object_return_class_name(&method_descriptor)
            && allocation_class_name != target_class.name()
        {
            let allocation_class = thread
                .load_referenced_class(
                    &target_class,
                    &JavaStr::cow_from_str(&allocation_class_name),
                )
                .await?;
            let allocation_class = thread.resolve_class(&allocation_class, true).await?;
            if is_same_or_subclass_of(&allocation_class, &target_class)? {
                let instance = Value::try_from_object_async(
                    thread.vm()?.garbage_collector(),
                    Object::new_in_async(thread.vm()?.garbage_collector(), allocation_class)
                        .await?,
                )
                .await?;
                let constructor_descriptor = ["(", descriptor, ")V"].concat();
                let method = target_class.try_get_method(&method_name, &constructor_descriptor)?;
                let mut call_arguments = vec![instance.clone()];
                call_arguments.extend(arguments);
                thread
                    .execute(&target_class, &method, &call_arguments)
                    .await?;
                return Ok(instance);
            }
        }

        let instance = thread
            .object(target_class.name(), descriptor, arguments.as_slice())
            .await?;
        Ok(instance)
    } else if method_name == CONSTRUCTOR_NAME {
        // InvokeSpecial with <init> and a receiver; complete initialization of existing object
        let receiver = arguments.remove(0);
        let method = target_class.try_get_method(method_name, method_descriptor)?;
        let mut call_arguments = vec![receiver.clone()];
        call_arguments.extend(arguments);
        thread
            .execute(&target_class, &method, &call_arguments)
            .await?;
        Ok(receiver)
    } else {
        // Regular special invocation (private methods, super calls)
        if arguments.is_empty() {
            let class_name = target_class.name();
            return Err(InternalError(
                [
                    "InvokeSpecial requires receiver: ",
                    class_name,
                    ".",
                    &method_name,
                    &method_descriptor,
                ]
                .concat(),
            ));
        }
        let receiver = arguments.remove(0);
        if receiver.is_null() {
            return Err(NullPointerException(None).into());
        }
        let target = target_class.resolve_method(&method_name, &method_descriptor)?;
        let target = target_class.select_special_method(&target_class, &target)?;
        let mut call_arguments = vec![receiver];
        call_arguments.extend(arguments);
        let result = thread
            .execute(&target.declaring_class, &target.method, &call_arguments)
            .await?;
        Ok(result.unwrap_or(Value::Object(None)))
    }
}

fn object_return_class_name(method_descriptor: &str) -> Option<String> {
    let return_descriptor = method_descriptor.rsplit_once(')')?.1;
    let return_descriptor = return_descriptor.strip_prefix('L')?;
    let class_name = return_descriptor.strip_suffix(';')?;
    Some(class_name.to_string())
}

fn direct_constructor_instance_class(method_handle: &Value) -> Result<Option<Value>> {
    let method_handle = method_handle.as_object_ref()?;
    if method_handle.class().name() != "java/lang/invoke/DirectMethodHandle$Constructor" {
        return Ok(None);
    }
    let Ok(instance_class) = method_handle.value("instanceClass") else {
        return Ok(None);
    };
    if instance_class.is_null() {
        return Ok(None);
    }
    Ok(Some(instance_class))
}

fn method_handle_return_class(method_handle: &Value) -> Result<Option<Value>> {
    let method_handle = method_handle.as_object_ref()?;
    let Ok(method_type) = method_handle.value("type") else {
        return Ok(None);
    };
    if method_type.is_null() {
        return Ok(None);
    }
    let method_type = method_type.as_object_ref()?;
    let Ok(return_type) = method_type.value("rtype") else {
        return Ok(None);
    };
    if return_type.is_null() {
        return Ok(None);
    }
    Ok(Some(return_type))
}

fn is_same_or_subclass_of(class: &Arc<Class>, target_class: &Class) -> Result<bool> {
    if std::ptr::eq(class.as_ref(), target_class) {
        return Ok(true);
    }
    let mut parent = class.parent()?;
    while let Some(parent_class) = parent {
        if std::ptr::eq(parent_class.as_ref(), target_class) {
            return Ok(true);
        }
        parent = parent_class.parent()?;
    }
    Ok(false)
}

/// Checks if a class is a Holder class or similar class used for `LambdaForm` entry points.
/// These classes have dynamically generated methods that don't have real bytecode.
fn is_holder_class(class_name: &str) -> bool {
    // Class names may be in either format: java.lang.invoke.X or java/lang/invoke/X
    let normalized = class_name.replace('.', "/");

    // Exact matches
    if matches!(
        normalized.as_str(),
        "java/lang/invoke/DirectMethodHandle$Holder"
            | "java/lang/invoke/DelegatingMethodHandle$Holder"
            | "java/lang/invoke/Invokers$Holder"
            | "java/lang/invoke/LambdaForm$Holder"
            | "java/lang/invoke/VarHandleGuards"
    ) {
        return true;
    }

    // Pattern matches for dynamically generated LambdaForm classes
    // These include LambdaForm$MH, LambdaForm$DMH, LambdaForm$BMH, etc.
    if normalized.starts_with("java/lang/invoke/LambdaForm$") {
        return true;
    }

    false
}

/// Dispatches a Holder method call to the actual target.
///
/// Holder methods are entry points for `LambdaForms`. The first argument is typically
/// the `MethodHandle` itself, which contains the actual target in its `member` field.
///
/// `depth` is used to prevent infinite recursion in complex method handle chains.
#[expect(clippy::too_many_lines)]
#[async_method]
async fn dispatch_holder_method_internal<T: Thread + 'static>(
    thread: Arc<T>,
    method_name: &str,
    mut arguments: Vec<Value>,
    depth: usize,
) -> Result<Value> {
    const MAX_DEPTH: usize = 50;
    if depth > MAX_DEPTH {
        return Err(InternalError(format!(
            "Maximum method handle chain depth ({MAX_DEPTH}) exceeded for {method_name}"
        )));
    }

    debug!(
        "dispatch_holder_method: method_name={}, args={}, depth={}",
        method_name,
        arguments.len(),
        depth
    );

    // The first argument should be the MethodHandle
    if arguments.is_empty() {
        return Err(InternalError(
            [
                "Holder method ",
                method_name,
                " requires at least a MethodHandle argument",
            ]
            .concat(),
        ));
    }

    let method_handle = arguments.remove(0);

    // For constant_* methods, extract the constant from the MethodHandle's bound arguments.
    // When used as a vmentry, the first arg is the carrier BoundMethodHandle whose LambdaForm's
    // vmentry is constant_* itself - its bound field contains the constant. When called from
    // LambdaForm interpretation with a BoundMethodHandle that IS the constant value (not a
    // carrier), we must return it as-is. We distinguish by checking whether the BMH's own
    // form vmentry is a constant_* method.
    if method_name.starts_with("constant_") {
        let extracted = {
            if let Ok(mh_obj) = method_handle.as_object_ref() {
                let mh_class = mh_obj.class().name().to_string();
                if mh_class.starts_with("java/lang/invoke/BoundMethodHandle") {
                    // Check if this BMH is a constant-carrier (its own vmentry is constant_*)
                    let is_constant_carrier = mh_obj
                        .value("form")
                        .ok()
                        .filter(|f| !f.is_null())
                        .and_then(|form| {
                            let form_ref = form.as_object_ref().ok()?;
                            let vmentry =
                                form_ref.value("vmentry").ok().filter(|v| !v.is_null())?;
                            let vmentry_ref = vmentry.as_object_ref().ok()?;
                            let name = vmentry_ref.value("name").ok()?.as_string().ok()?;
                            Some(name.starts_with("constant_"))
                        })
                        .unwrap_or(false);

                    if is_constant_carrier {
                        let field = match method_name {
                            "constant_I" => "argI0",
                            "constant_J" => "argJ0",
                            "constant_F" => "argF0",
                            "constant_D" => "argD0",
                            _ => "argL0",
                        };
                        mh_obj.value(field).ok()
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(value) = extracted {
            return Ok(value);
        }
        // Not a constant-carrier BMH; the value IS the constant
        return Ok(method_handle);
    }

    // For newInvokeSpecial, we need to create a new instance and invoke the constructor
    // The MethodHandle contains the constructor target
    if method_name == "newInvokeSpecial" {
        let (mh_class, member_info, form_opt) = {
            let mh_ref = method_handle.as_object_ref()?;
            let mh_class = mh_ref.class().name().to_string();

            // Get the member info
            let member_info = if let Ok(member) = mh_ref.value("member")
                && !member.is_null()
            {
                let member_ref = member.as_object_ref()?;
                let member_clazz = member_ref.value("clazz").ok();
                let target_class_name = if let Some(clazz) = &member_clazz
                    && !clazz.is_null()
                {
                    clazz
                        .as_object_ref()
                        .ok()
                        .and_then(|c| get_class_name(&c).ok())
                } else {
                    None
                };
                Some((member.clone(), target_class_name))
            } else {
                None
            };

            let form_opt = mh_ref.value("form").ok().filter(|v| !v.is_null());

            (mh_class, member_info, form_opt)
        };

        debug!("newInvokeSpecial: mh_class={}", mh_class);

        // Check if member points to a real constructor
        if let Some((member, target_class_name)) = member_info
            && let Some(class_name) = &target_class_name
        {
            if is_holder_class(class_name) {
                debug!("newInvokeSpecial: member points to holder class, skipping");
            } else {
                let mirror = member.as_object_ref()?.value("clazz")?;
                let target_class = crate::java::lang::class::get_class(&*thread, &mirror).await?;
                let allocation_mirror = direct_constructor_instance_class(&method_handle)?
                    .or(method_handle_return_class(&method_handle)?);
                if let Some(allocation_mirror) = allocation_mirror {
                    let allocation_class =
                        crate::java::lang::class::get_class(&*thread, &allocation_mirror).await?;
                    let can_initialize_with_target_constructor =
                        is_same_or_subclass_of(&allocation_class, &target_class)?;
                    if !can_initialize_with_target_constructor {
                        return call_method_handle_target(thread, &member, arguments).await;
                    }
                    let instance = Value::try_from_object_async(
                        thread.vm()?.garbage_collector(),
                        Object::new_in_async(thread.vm()?.garbage_collector(), allocation_class)
                            .await?,
                    )
                    .await?;

                    let member_type = {
                        let member_ref = member.as_object_ref()?;
                        member_ref.value("type").ok()
                    };
                    let method_descriptor = if let Some(type_value) = member_type
                        && get_object_class_name(&type_value).as_deref()
                            == Some("java/lang/invoke/MethodType")
                    {
                        let descriptor = method_type_descriptor(&thread, &type_value).await?;
                        if let Some((params, _)) = descriptor.rsplit_once(')') {
                            [params, ")V"].concat()
                        } else {
                            [descriptor.as_str(), "V"].concat()
                        }
                    } else {
                        "()V".to_string()
                    };

                    let method =
                        target_class.try_get_method(CONSTRUCTOR_NAME, &method_descriptor)?;
                    let mut call_arguments = vec![instance.clone()];
                    call_arguments.extend(arguments);
                    thread
                        .execute(&target_class, &method, &call_arguments)
                        .await?;
                    return Ok(instance);
                }
                // The member points to a real constructor; use it
                return call_method_handle_target(thread, &member, arguments).await;
            }
        }

        // For DirectMethodHandle$Constructor, the target is in the form's names
        if let Some(form) = form_opt {
            debug!("newInvokeSpecial: has form, trying LambdaForm interpretation");
            let mut input_args = Vec::with_capacity(arguments.len() + 1);
            input_args.push(method_handle.clone());
            input_args.extend(arguments.clone());

            // Try LambdaForm interpretation; this should handle newInvokeSpecial correctly
            match interpret_lambda_form(thread.clone(), &form, input_args).await {
                Ok(result) => return Ok(result),
                Err(
                    error @ (ristretto_types::Error::Throwable(_)
                    | ristretto_types::Error::JavaError(_)
                    | ristretto_types::Error::Exit(_)
                    | ristretto_types::Error::ContinuationYield
                    | ristretto_types::Error::ContinuationPreempt { .. }),
                ) => return Err(error),
                Err(e) => {
                    debug!(
                        "newInvokeSpecial: LambdaForm interpretation failed: {:?}",
                        e
                    );
                }
            }
        }

        debug!("newInvokeSpecial: falling through to default handling");
    }

    // Handle special cases where the "MethodHandle" might not be a proper MethodHandle
    // This can happen with dynamically generated holder methods
    let is_object = method_handle.as_object_ref().is_ok();
    if !is_object {
        // Not an object; might be a primitive value or null
        debug!(
            "dispatch_holder_method: first arg is not an object for {}",
            method_name
        );
        return Ok(method_handle);
    }

    let mh_class = method_handle.as_object_ref()?.class().name().to_string();

    // Try to use LambdaForm interpretation first
    // This properly handles the argument layout that compiled LambdaForms expect
    // Extract form before await
    let form_opt = {
        let mh_ref = method_handle.as_object_ref()?;
        mh_ref.value("form").ok().filter(|v| !v.is_null())
    };

    if let Some(form) = form_opt {
        // Build input args: [MethodHandle, ...remaining_arguments]
        let mut input_args = Vec::with_capacity(arguments.len() + 1);
        input_args.push(method_handle.clone());
        input_args.extend(arguments.clone());

        match interpret_lambda_form(thread.clone(), &form, input_args).await {
            Ok(result) => {
                return Ok(result);
            }
            Err(e) => {
                // If the error is a Java exception (Throwable/JavaError) or VM control-flow
                // signal (Exit, ContinuationYield, ContinuationPreempt), propagate it rather than
                // falling through to the fallback path. The fallback can corrupt arguments
                // by prepending BMH carrier objects as method arguments. Only VM internal
                // errors should trigger the fallback dispatch.
                if matches!(
                    e,
                    ristretto_types::Error::Throwable(_)
                        | ristretto_types::Error::JavaError(_)
                        | ristretto_types::Error::Exit(_)
                        | ristretto_types::Error::ContinuationYield
                        | ristretto_types::Error::ContinuationPreempt { .. }
                ) {
                    return Err(e);
                }
                // Fall through to direct dispatch for VM internal errors only
            }
        }
    }

    // Fallback: For DirectMethodHandle, use the member directly
    if mh_class == "java/lang/invoke/DirectMethodHandle"
        || mh_class.starts_with("java/lang/invoke/DirectMethodHandle$")
    {
        // Extract member before await
        let member_opt = {
            let mh_ref = method_handle.as_object_ref()?;
            mh_ref.value("member").ok().filter(|v| !v.is_null())
        };

        if let Some(member) = member_opt {
            return call_method_handle_target(thread, &member, arguments).await;
        }
    }

    // Navigate through the MethodHandle chain to find the ultimate target and collect bound arguments
    let handle_class = thread.class("java/lang/invoke/MethodHandle").await?;
    let (target_member, mut bound_args) =
        extract_target_and_bound_args(&method_handle, &handle_class, depth, MAX_DEPTH)?;

    // For NewInvokeSpecial, the bound args from the MH chain are internal state (carriers,
    // constant values), NOT constructor arguments. The original `arguments` already contain
    // the actual constructor parameters. Only prepend bound args for other reference kinds
    // where they represent real method arguments (e.g., a bound receiver for InvokeVirtual).
    let is_new_invoke_special = target_member
        .as_object_ref()
        .ok()
        .and_then(|m| m.value("flags").ok())
        .and_then(|f| f.as_i32().ok())
        .is_some_and(|flags| {
            let ref_kind = (flags
                & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
                    << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
                >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
            u8::try_from(ref_kind)
                .ok()
                .and_then(|v| ReferenceKind::try_from(v).ok())
                .is_some_and(|k| matches!(k, ReferenceKind::NewInvokeSpecial))
        });

    if is_new_invoke_special {
        // For constructors, only pass the actual arguments
        call_method_handle_target(thread, &target_member, arguments).await
    } else {
        // For other reference kinds, prepend bound arguments
        bound_args.append(&mut arguments);
        let result = call_method_handle_target(thread, &target_member, bound_args).await?;
        Ok(result)
    }
}

/// Extract the ultimate target `MemberName` and all bound arguments from a `MethodHandle` chain.
///
/// This recursively traverses `BoundMethodHandle` wrappers to find the `DirectMethodHandle`
/// at the bottom and collect all bound arguments along the way.
fn extract_target_and_bound_args(
    method_handle: &Value,
    handle_class: &Class,
    depth: usize,
    max_depth: usize,
) -> Result<(Value, Vec<Value>)> {
    if depth > max_depth {
        return Err(InternalError(
            "Maximum depth exceeded in MethodHandle chain".to_string(),
        ));
    }

    let mh_ref = method_handle.as_object_ref()?;

    // First check if this MethodHandle has a direct member field (DirectMethodHandle)
    if let Ok(member) = mh_ref.value("member")
        && !member.is_null()
    {
        return Ok((member, Vec::new()));
    }

    let mh_class_name = mh_ref.class().name();
    let mut bound_args = Vec::new();
    if mh_class_name.starts_with("java/lang/invoke/BoundMethodHandle") {
        let mut target = None;
        // Species fields are declared in capture order. Their numeric suffix spans all
        // types, so a long following two references is argJ2.
        for field in mh_ref.class().object_fields() {
            let name = field.name();
            if !name.starts_with("arg") {
                continue;
            }
            let argument = mh_ref.value(name)?;
            if name == "argL0"
                && let Ok(inner) = argument.as_object_ref()
                && inner.class().is_subclass_of(handle_class)?
            {
                let (inner_target, captures) =
                    extract_target_and_bound_args(&argument, handle_class, depth + 1, max_depth)?;
                target = Some(inner_target);
                bound_args = captures;
            } else {
                bound_args.push(argument);
            }
        }
        if let Some(target) = target {
            return Ok((target, bound_args));
        }
    }

    if let Ok(form) = mh_ref.value("form")
        && !form.is_null()
        && let Ok(vmentry) = form.as_object_ref()?.value("vmentry")
        && !vmentry.is_null()
    {
        return Ok((vmentry, bound_args));
    }

    Err(InternalError(
        [
            "Could not find target in MethodHandle of class ",
            mh_class_name,
        ]
        .concat(),
    ))
}

/// Wrapper for `dispatch_holder_method_internal` that starts with depth=0.
///
/// # Errors
/// Returns an error if the method dispatch fails.
pub async fn dispatch_holder_method<T: Thread + 'static>(
    thread: Arc<T>,
    method_name: &str,
    arguments: Vec<Value>,
) -> Result<Value> {
    dispatch_holder_method_internal(thread, method_name, arguments, 0).await
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToInterface([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_interface<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let member = arguments
        .pop()
        .ok_or(InternalError("Missing MemberName".to_string()))?;
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToNative([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn link_to_native<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The trailing parameter is either a `jdk.internal.foreign.abi.NativeEntryPoint` (FFM
    // downcall) or a `java.lang.invoke.MemberName` (legacy fallback).
    let mut arguments: Vec<Value> = parameters.into_vec();
    let trailing = arguments.pop().ok_or(InternalError(
        "Missing NativeEntryPoint or MemberName".to_string(),
    ))?;

    let trailing_class_name = trailing
        .as_object_ref()
        .ok()
        .map(|obj| obj.class().name().to_string());
    if trailing_class_name.as_deref() == Some("jdk/internal/foreign/abi/NativeEntryPoint") {
        let stub_handle = trailing
            .as_object_ref()?
            .value("downcallStubAddress")?
            .as_i64()?;
        let vm = thread.vm()?;
        let stub =
            crate::jdk::internal::foreign::abi::nativeentrypoint::downcall_stubs(vm.as_ref())?
                .get(stub_handle)
                .ok_or_else(|| {
                    InternalError(format!(
                        "Invalid or freed NativeEntryPoint downcall stub handle: {stub_handle}"
                    ))
                })?;
        return crate::jdk::internal::foreign::abi::native_call::invoke_downcall(
            &thread, &stub, &arguments,
        );
    }

    // JDK 17 incubating `NativeMethodHandle` passes `(fallbackMH, args..., jdk/internal/invoke/NativeEntryPoint)`.
    // Matching HotSpot's interpreter, invoke the leading fallback MethodHandle (`ProgrammableInvoker.invokeMoves`).
    if trailing_class_name.as_deref() == Some("jdk/internal/invoke/NativeEntryPoint") {
        return invoke_handle(thread, Parameters::new(arguments), "invokeBasic").await;
    }

    let result = call_method_handle_target(thread, &trailing, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToSpecial([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_special<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let member = arguments
        .pop()
        .ok_or(InternalError("Missing MemberName".to_string()))?;
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToStatic([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_static<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let member = arguments
        .pop()
        .ok_or(InternalError("Missing MemberName".to_string()))?;
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToVirtual([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_virtual<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let member = arguments
        .pop()
        .ok_or(InternalError("Missing MemberName".to_string()))?;
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_17,
        JavaString,
    };
    use ristretto_classloader::Object;
    use ristretto_classloader::Reference;
    use ristretto_types::VM;

    /// Helper function to create a minimal `MemberName` object for testing
    async fn create_test_member_name<T: Thread + 'static>(
        thread: &T,
        class_name: &str,
        member_name: &str,
        descriptor: &str,
        reference_kind: ReferenceKind,
    ) -> Result<Value> {
        let member_class = thread.class("java/lang/invoke/MemberName").await?;
        let member = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::Object(Object::new(member_class)?),
        );

        // Set up the MemberName fields
        let class_name_string = class_name.replace('/', ".");
        let class_object = thread
            .invoke(
                "java/lang/Class",
                "forName(Ljava/lang/String;)Ljava/lang/Class;",
                &[class_name_string.to_object(thread).await?],
            )
            .await?
            .unwrap_or(Value::Object(None));

        // Create a MethodType from the descriptor
        let method_type = thread
            .invoke(
                "java/lang/invoke/MethodType",
                "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
                &[descriptor.to_object(thread).await?, Value::Object(None)],
            )
            .await?
            .unwrap_or(Value::Object(None));

        let name = member_name.to_object(thread).await?;
        {
            let mut object = member.as_object_mut()?;
            object.set_value("clazz", class_object)?;
            object.set_value("name", name)?;
            object.set_value("type", method_type)?;

            // Calculate flags with reference kind and IS_METHOD flag
            let mut flags =
                i32::from(reference_kind.kind()) << MemberNameFlags::REFERENCE_KIND_SHIFT.bits();

            // Set IS_METHOD flag for method invocations
            if matches!(
                reference_kind,
                ReferenceKind::InvokeVirtual
                    | ReferenceKind::InvokeStatic
                    | ReferenceKind::InvokeSpecial
                    | ReferenceKind::InvokeInterface
            ) {
                flags |= MemberNameFlags::IS_METHOD.bits();
            }
            object.set_value("flags", Value::Int(flags))?;
        }

        Ok(member)
    }

    /// Helper function to register a mock `MethodHandle` class with a "member" field
    async fn register_method_handle_class<T: Thread + 'static>(thread: &T) -> Result<Arc<Class>> {
        let class_name = "java/lang/invoke/MethodHandle";
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class(class_name)?;
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let member_name_index = constant_pool.add_utf8("member")?;
        let member_descriptor_index = constant_pool.add_utf8("Ljava/lang/invoke/MemberName;")?;

        let field = Field {
            access_flags: FieldAccessFlags::PUBLIC,
            name_index: member_name_index,
            descriptor_index: member_descriptor_index,
            field_type: FieldType::Object(JavaString::from("java/lang/invoke/MemberName")),
            attributes: vec![],
        };

        let class_file = ClassFile {
            version: JAVA_17,
            constant_pool,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::ABSTRACT,
            this_class,
            super_class,
            fields: vec![field],
            ..Default::default()
        };

        let vm = thread.vm()?;
        let class_loader = vm.class_loader().read().await.clone();
        let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
        class_loader.register(class.clone()).await?;
        Ok(class)
    }

    #[tokio::test]
    async fn test_invoke() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let member = create_test_member_name(
            &thread,
            "java/lang/Integer",
            "valueOf",
            "(Ljava/lang/String;)Ljava/lang/Integer;",
            ReferenceKind::InvokeStatic,
        )
        .await?;

        let mh_class = register_method_handle_class(&thread).await?;
        let method_handle = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::Object(Object::new(mh_class)?),
        );
        method_handle.as_object_mut()?.set_value("member", member)?;

        let arg = "42".to_object(&thread).await?;

        // For signature polymorphic methods, push method_handle first, then individual arguments
        let mut parameters = Parameters::default();
        parameters.push(method_handle);
        parameters.push(arg);

        let result = invoke(thread, parameters).await;
        assert!(result.is_ok(), "invoke failed: {result:?}");
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_basic() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let member = create_test_member_name(
            &thread,
            "java/lang/Integer",
            "valueOf",
            "(Ljava/lang/String;)Ljava/lang/Integer;",
            ReferenceKind::InvokeStatic,
        )
        .await?;

        let mh_class = register_method_handle_class(&thread).await?;
        let method_handle = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::Object(Object::new(mh_class)?),
        );
        method_handle.as_object_mut()?.set_value("member", member)?;

        let arg = "42".to_object(&thread).await?;

        // For signature polymorphic methods, push method_handle first, then individual arguments
        let mut parameters = Parameters::default();
        parameters.push(method_handle);
        parameters.push(arg);

        let result = invoke_basic(thread, parameters).await;
        assert!(result.is_ok(), "invoke_basic failed: {result:?}");
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_exact() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let member = create_test_member_name(
            &thread,
            "java/lang/String",
            "valueOf",
            "(Ljava/lang/Object;)Ljava/lang/String;",
            ReferenceKind::InvokeStatic,
        )
        .await?;

        let mh_class = register_method_handle_class(&thread).await?;
        let method_handle = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::Object(Object::new(mh_class)?),
        );
        method_handle.as_object_mut()?.set_value("member", member)?;

        let args_class = thread.class("[Ljava/lang/Object;").await?;
        let int_object = thread
            .object("java/lang/Integer", "I", &[Value::Int(42)])
            .await?;
        let args = vec![int_object];
        let reference = Reference::try_from((args_class, args))?;
        let arguments = Value::new_object(thread.vm()?.garbage_collector(), reference);

        let mut parameters = Parameters::default();
        parameters.push(method_handle);
        parameters.push(arguments);

        let result = invoke_exact(thread, parameters).await;
        assert!(result.is_ok(), "invoke_exact failed: {result:?}");
        Ok(())
    }

    #[tokio::test]
    async fn test_link_to_static() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let member = create_test_member_name(
            &thread,
            "java/lang/Integer",
            "valueOf",
            "(I)Ljava/lang/Integer;",
            ReferenceKind::InvokeStatic,
        )
        .await?;

        let mut parameters = Parameters::default();
        parameters.push(Value::Int(42));
        parameters.push(member);

        let result = link_to_static(thread, parameters).await;
        assert!(result.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn test_link_to_virtual() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let string_object = "test".to_object(&thread).await?;

        let member = create_test_member_name(
            &thread,
            "java/lang/String",
            "toString",
            "()Ljava/lang/String;",
            ReferenceKind::InvokeVirtual,
        )
        .await?;

        let mut parameters = Parameters::default();
        parameters.push(string_object);
        parameters.push(member);

        let result = link_to_virtual(thread, parameters).await;
        assert!(result.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn test_link_to_interface() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let empty_values: &[Value] = &[];
        let list_object = thread
            .object("java/util/ArrayList", "", empty_values)
            .await?;

        let member = create_test_member_name(
            &thread,
            "java/util/ArrayList",
            "size",
            "()I",
            ReferenceKind::InvokeVirtual,
        )
        .await?;

        let mut parameters = Parameters::default();
        parameters.push(list_object);
        parameters.push(member);

        let result = link_to_interface(thread, parameters).await;
        assert!(result.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn test_link_to_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let member = create_test_member_name(
            &thread,
            "java/lang/Integer",
            "valueOf",
            "(I)Ljava/lang/Integer;",
            ReferenceKind::InvokeStatic,
        )
        .await?;

        let mut parameters = Parameters::default();
        parameters.push(Value::Int(42));
        parameters.push(member);

        let result = link_to_native(thread, parameters).await;
        assert!(result.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn static_lambda_targets_resolve_through_a_captured_interface() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let predicate_class = thread.class("java/util/function/Predicate").await?;
        let signature = "(Ljava/lang/Object;Ljava/lang/Object;)Z";
        let implementation = predicate_class
            .methods()
            .into_iter()
            .find(|method| {
                method.is_static()
                    && method.name().starts_with("lambda$isEqual")
                    && method.descriptor() == signature
            })
            .expect("Predicate.isEqual lambda implementation");
        let value = "sample".to_object(&thread).await?;
        let predicate = thread
            .try_invoke(
                "java/util/function/Predicate",
                "isEqual(Ljava/lang/Object;)Ljava/util/function/Predicate;",
                std::slice::from_ref(&value),
            )
            .await?;
        let member = create_test_member_name(
            &thread,
            "java/lang/Object",
            implementation.name(),
            signature,
            ReferenceKind::InvokeStatic,
        )
        .await?;
        for (arguments, expected) in [
            (vec![predicate.clone(), predicate.clone()], true),
            (vec![value.clone(), predicate], false),
        ] {
            assert_eq!(
                call_method_handle_target(thread.clone(), &member, arguments).await?,
                Value::from(expected)
            );
        }
        let missing = call_method_handle_target(thread, &member, vec![value.clone(), value]).await;
        assert!(
            matches!(missing, Err(InternalError(message)) if message.contains("Static lambda method not found"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn lambda_form_zeros_match_their_basic_types() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread
            .class("java/lang/invoke/LambdaForm$BasicType")
            .await?;
        for (name, ordinal, zero) in [
            ("L_TYPE", 0, Value::Object(None)),
            ("I_TYPE", 1, Value::Int(0)),
            ("J_TYPE", 2, Value::Long(0)),
            ("F_TYPE", 3, Value::Float(0.0)),
            ("D_TYPE", 4, Value::Double(0.0)),
            ("V_TYPE", 5, Value::Object(None)),
        ] {
            for basic_type in [Value::Int(ordinal), class.static_value(name)?] {
                assert_eq!(get_zero_value(&basic_type), zero, "{name}");
                assert_eq!(is_object_type(&basic_type), name == "L_TYPE", "{name}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn lambda_form_constant_arguments_retain_their_primitive_values() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for (value, wrapper) in [
            (Value::Int(-120), "java/lang/Integer"),
            (Value::Long(i64::MAX - 1), "java/lang/Long"),
            (Value::Float(-1.5), "java/lang/Float"),
            (Value::Double(1.0 / 16.0), "java/lang/Double"),
        ] {
            let boxed = box_primitive(&thread, value.clone()).await?;
            assert_eq!(get_object_class_name(&boxed).as_deref(), Some(wrapper));
            assert_eq!(resolve_lambda_form_argument(&boxed, &[])?, value);
        }
        for value in [Value::Object(None), "reference".to_object(&thread).await?] {
            assert_eq!(box_primitive(&thread, value.clone()).await?, value);
            assert_eq!(resolve_lambda_form_argument(&value, &[])?, value);
        }
        Ok(())
    }

    #[tokio::test]
    async fn resolved_field_handles_read_and_write_the_declaring_storage() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let lookup = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?
            .static_value("IMPL_LOOKUP")?;
        let simple = thread.class("Simple").await?.to_object(&thread).await?;
        let int_type = thread
            .class("java/lang/Integer")
            .await?
            .static_value("TYPE")?;
        let receiver = thread.object("Simple", "", &[] as &[Value]).await?;
        for (field, getter, setter, args) in [
            (
                "publicValue",
                "findGetter",
                "findSetter",
                vec![receiver.clone()],
            ),
            ("ANSWER", "findStaticGetter", "findStaticSetter", Vec::new()),
        ] {
            let lookup_args = [
                lookup.clone(),
                simple.clone(),
                field.to_object(&thread).await?,
                int_type.clone(),
            ];
            let signature = "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;";
            let read = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandles$Lookup",
                    &format!("{getter}{signature}"),
                    &lookup_args,
                )
                .await?;
            let write = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandles$Lookup",
                    &format!("{setter}{signature}"),
                    &lookup_args,
                )
                .await?;
            let read = read.as_object_ref()?.value("member")?;
            let write = write.as_object_ref()?.value("member")?;
            let mut assignment = args.clone();
            assignment.push(Value::Int(73));
            assert!(
                call_method_handle_target(thread.clone(), &write, assignment)
                    .await?
                    .is_null()
            );
            assert_eq!(
                call_method_handle_target(thread.clone(), &read, args).await?,
                Value::Int(73)
            );
        }
        assert_eq!(
            thread
                .try_invoke("Simple", "getPublicValue()I", &[receiver])
                .await?,
            Value::Int(73)
        );
        assert_eq!(
            thread
                .try_invoke("Simple", "getAnswer()I", &[] as &[Value])
                .await?,
            Value::Int(73)
        );
        Ok(())
    }

    #[tokio::test]
    async fn constructor_members_initialize_the_requested_instance() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let name = "java/lang/Exception";
        let message = "from constructor".to_object(&thread).await?;
        // A serialization constructor can allocate a subclass and run only its parent's initializer.
        for (descriptor, expected) in [
            ("(Ljava/lang/String;)V", name),
            (
                "(Ljava/lang/String;)Ljava/lang/RuntimeException;",
                "java/lang/RuntimeException",
            ),
        ] {
            let member = create_test_member_name(
                &thread,
                name,
                "<init>",
                descriptor,
                ReferenceKind::NewInvokeSpecial,
            )
            .await?;
            let object =
                call_method_handle_target(thread.clone(), &member, vec![message.clone()]).await?;
            assert_eq!(object.as_object_ref()?.class().name(), expected);
            assert_eq!(
                thread
                    .try_invoke(
                        "java/lang/Throwable",
                        "getMessage()Ljava/lang/String;",
                        &[object]
                    )
                    .await?
                    .as_string()?,
                "from constructor"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_constructor_class_helpers() -> Result<()> {
        assert_eq!(
            Some("java/lang/String".to_string()),
            object_return_class_name("(I)Ljava/lang/String;")
        );
        assert_eq!(None, object_return_class_name("(I)V"));
        assert_eq!(None, object_return_class_name("invalid"));

        let (_vm, thread) = crate::test::thread().await?;
        let object_class = thread.class("java/lang/Object").await?;
        let string_class = thread.class("java/lang/String").await?;
        assert!(is_same_or_subclass_of(&string_class, &object_class)?);
        assert!(is_same_or_subclass_of(&string_class, &string_class)?);
        assert!(!is_same_or_subclass_of(&object_class, &string_class)?);

        let vm = thread.vm()?;
        let collector = vm.garbage_collector();
        let object = Value::new_object(collector, Reference::Object(Object::new(object_class)?));
        assert_eq!(None, direct_constructor_instance_class(&object)?);
        assert_eq!(None, method_handle_return_class(&object)?);

        let constructor_class = thread
            .class("java/lang/invoke/DirectMethodHandle$Constructor")
            .await?;
        let constructor = Value::new_object(
            collector,
            Reference::Object(Object::new(constructor_class)?),
        );
        assert_eq!(None, direct_constructor_instance_class(&constructor)?);

        let method_handle_class = thread.class("java/lang/invoke/MethodHandle").await?;
        let method_handle = Value::new_object(
            collector,
            Reference::Object(Object::new(method_handle_class)?),
        );
        assert_eq!(None, method_handle_return_class(&method_handle)?);
        Ok(())
    }

    #[tokio::test]
    async fn bound_array_fill_preserves_null_and_mixed_primitive_arguments() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let lookup = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
                &[] as &[Value],
            )
            .await?;
        let fill_type = thread.try_invoke(
            "java/lang/invoke/MethodType",
            "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
            &["([JIIJ)V".to_object(&thread).await?, Value::Object(None)],
        ).await?;
        let fill = thread.try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[lookup, thread.class("java/util/Arrays").await?.to_object(&thread).await?,
                "fill".to_object(&thread).await?, fill_type],
        ).await?;
        let values = vec![
            Value::Object(None),
            thread
                .object("java/lang/Integer", "I", &[Value::Int(1)])
                .await?,
            thread
                .object("java/lang/Integer", "I", &[Value::Int(3)])
                .await?,
            thread
                .object("java/lang/Long", "J", &[Value::Long(141)])
                .await?,
        ];
        let arguments = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::try_from((thread.class("[Ljava/lang/Object;").await?, values))?,
        );
        let bound = thread.try_invoke(
            "java/lang/invoke/MethodHandles",
            "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
            &[fill.clone(), Value::Int(0), arguments],
        ).await?;
        let handle_class = thread.class("java/lang/invoke/MethodHandle").await?;
        let (target, captured) = extract_target_and_bound_args(&bound, &handle_class, 0, 10)?;
        assert_eq!(target, fill.as_object_ref()?.value("member")?);
        assert_eq!(
            captured,
            [
                Value::Object(None),
                Value::Int(1),
                Value::Int(3),
                Value::Long(141)
            ]
        );
        assert!(
            matches!(extract_target_and_bound_args(&bound, &handle_class, 0, 0), Err(InternalError(message)) if message.contains("Maximum depth"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_exact_propagates_system_exit_through_bound_method_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let lookup = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
                &[] as &[Value],
            )
            .await?;
        let system_class = thread
            .class("java/lang/System")
            .await?
            .to_object(&thread)
            .await?;
        let exit_name = "exit".to_object(&thread).await?;
        let void_class = thread.class("void").await?.to_object(&thread).await?;
        let int_class = thread.class("int").await?.to_object(&thread).await?;
        let exit_type = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[void_class, int_class],
            )
            .await?;
        let exit_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles$Lookup",
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[lookup, system_class, exit_name, exit_type],
            )
            .await?;
        let object_array_class = thread.class("[Ljava/lang/Object;").await?;
        let boxed_code = thread
            .object("java/lang/Integer", "I", &[Value::Int(13)])
            .await?;
        let bound_args = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::try_from((object_array_class, vec![boxed_code]))?,
        );
        let bound_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[exit_mh, Value::Int(0), bound_args],
            )
            .await?;

        let result = invoke_exact(thread, Parameters::new(vec![bound_mh])).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::Exit(13))),
            "expected Error::Exit(13), got {result:?}"
        );
        Ok(())
    }
}
