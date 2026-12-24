use super::{call_method_handle_target, invoke_handle};
use crate::bounds;
use crate::java::lang::class::get_class_name;
use crate::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_classfile::{FieldType, JavaStr, MethodAccessFlags, ReferenceKind};
use ristretto_classloader::Value;
use ristretto_macros::async_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

/// Interpret a `LambdaForm` by executing its names array.
/// This is an alternative to dispatching through Holder methods, which avoids the argument layout
/// issues that occur with compiled `LambdaForm`s.
#[async_method]
pub(super) async fn interpret_lambda_form<T: Thread + 'static>(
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

    // Extract function information before resolving arguments so wrapper constants are only
    // unboxed when the target parameter expects a primitive type.
    let (intrinsic_name, member, resolved_handle, param_is_primitive) = {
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
        let has_boxed_wrapper = args_elements.iter().any(is_boxed_primitive_wrapper);
        let param_is_primitive = if has_boxed_wrapper {
            named_function_param_is_primitive(
                &function,
                &member,
                resolved_handle.as_ref(),
                intrinsic_name.as_deref(),
                type_val_opt.as_ref(),
            )
        } else {
            None
        };
        (intrinsic_name, member, resolved_handle, param_is_primitive)
    };

    // Resolve each argument; if it's a Name, look it up in values.
    let mut resolved_args: Vec<Value> = Vec::with_capacity(args_elements.len());
    for (arg_index, arg_val) in args_elements.iter().enumerate() {
        let expects_primitive = param_is_primitive
            .as_ref()
            .and_then(|flags| flags.get(arg_index))
            .copied()
            .unwrap_or(false);
        let resolved = resolve_lambda_form_argument(arg_val, values, expects_primitive)?;
        resolved_args.push(resolved);
    }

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
            .unwrap_or_else(Value::null)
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

/// Returns `true` if `value` is a `java.lang.Class` mirror representing a primitive type.
pub(super) fn is_primitive_class_mirror(value: &Value) -> bool {
    let Ok(class_obj) = value.as_object_ref() else {
        return false;
    };
    get_class_name(&class_obj).is_ok_and(|name| {
        matches!(
            name.as_str(),
            "boolean" | "byte" | "char" | "short" | "int" | "long" | "float" | "double"
        )
    })
}

/// Extract per-parameter primitive flags from a `java.lang.invoke.MethodType`.
pub(super) fn method_type_param_is_primitive(method_type: &Value) -> Option<Vec<bool>> {
    let mt_ref = method_type.as_object_ref().ok()?;
    if mt_ref.class().name() != "java/lang/invoke/MethodType" {
        return None;
    }
    let ptypes = mt_ref.value("ptypes").ok()?;
    if ptypes.is_null() {
        return Some(Vec::new());
    }
    let elements = get_object_array_elements(&ptypes).ok()?;
    Some(elements.iter().map(is_primitive_class_mirror).collect())
}

/// Extract per-parameter primitive flags from a `java.lang.invoke.MemberName`, matching
/// `MemberName.getInvocationType()`.
pub(super) fn member_name_param_is_primitive(member: &Value) -> Option<Vec<bool>> {
    let member_ref = member.as_object_ref().ok()?;
    let flags = member_ref.value("flags").ok()?.as_i32().ok()?;
    let is_field = (flags & MemberNameFlags::IS_FIELD.bits()) != 0;
    let is_constructor = (flags & MemberNameFlags::IS_CONSTRUCTOR.bits()) != 0;
    let is_static = (flags & i32::from(MethodAccessFlags::STATIC.bits())) != 0;
    let ref_kind_bits = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let ref_kind = u8::try_from(ref_kind_bits)
        .ok()
        .and_then(|v| ReferenceKind::try_from(v).ok());

    let member_type = member_ref.value("type").ok().filter(|v| !v.is_null());
    let member_descriptor = member_ref
        .value("descriptor")
        .ok()
        .filter(|v| !v.is_null())
        .and_then(|v| v.as_string().ok());

    if is_field {
        let field_is_primitive = if let Some(type_val) = &member_type {
            if get_object_class_name(type_val).as_deref() == Some("java/lang/String") {
                type_val
                    .as_string()
                    .ok()
                    .and_then(|desc| FieldType::parse(&desc).ok())
                    .is_some_and(|ft| matches!(ft, FieldType::Base(_)))
            } else {
                is_primitive_class_mirror(type_val)
            }
        } else if let Some(desc) = &member_descriptor {
            FieldType::parse(desc).is_ok_and(|ft| matches!(ft, FieldType::Base(_)))
        } else {
            return None;
        };

        return match ref_kind {
            Some(ReferenceKind::GetStatic) => Some(Vec::new()),
            Some(ReferenceKind::PutStatic) => Some(vec![field_is_primitive]),
            Some(ReferenceKind::GetField) => Some(vec![false]),
            Some(ReferenceKind::PutField) => Some(vec![false, field_is_primitive]),
            _ => None,
        };
    }

    let mut params = if let Some(type_val) = &member_type {
        if let Some(ptypes) = method_type_param_is_primitive(type_val) {
            ptypes
        } else if get_object_class_name(type_val).as_deref() == Some("java/lang/String") {
            let desc = type_val.as_string().ok()?;
            let (parsed_params, _) =
                FieldType::parse_method_descriptor(&JavaStr::cow_from_str(&desc)).ok()?;
            parsed_params
                .iter()
                .map(|ft| matches!(ft, FieldType::Base(_)))
                .collect()
        } else if let Ok(elements) = get_object_array_elements(type_val) {
            // OpenJDK lazily stores either `Object[] { rtype, ptypes[] }` or `Class[] { rtype, p0, ... }`.
            if elements.len() == 2
                && let Some(second) = elements.get(1)
                && let Ok(ptypes) = get_object_array_elements(second)
            {
                ptypes.iter().map(is_primitive_class_mirror).collect()
            } else if !elements.is_empty() {
                elements
                    .iter()
                    .skip(1)
                    .map(is_primitive_class_mirror)
                    .collect()
            } else {
                return None;
            }
        } else {
            return None;
        }
    } else if let Some(desc) = &member_descriptor {
        let (parsed_params, _) =
            FieldType::parse_method_descriptor(&JavaStr::cow_from_str(desc)).ok()?;
        parsed_params
            .iter()
            .map(|ft| matches!(ft, FieldType::Base(_)))
            .collect()
    } else {
        return None;
    };

    // Match MemberName.getInvocationType(): non-static methods and non-NewInvokeSpecial
    // constructors take the declaring class receiver as parameter 0 (always a reference).
    let is_new_invoke_special =
        is_constructor && matches!(ref_kind, Some(ReferenceKind::NewInvokeSpecial));
    if !is_new_invoke_special && !is_static {
        params.insert(0, false);
    }

    Some(params)
}

/// Determine for each parameter index of a `LambdaForm$NamedFunction` whether the target
/// parameter expects a primitive type (as opposed to an `Object` / reference type).
pub(super) fn named_function_param_is_primitive(
    function: &Value,
    member: &Value,
    resolved_handle: Option<&Value>,
    intrinsic_name: Option<&str>,
    name_type: Option<&Value>,
) -> Option<Vec<bool>> {
    if let Ok(function_ref) = function.as_object_ref()
        && let Ok(fn_type) = function_ref.value("type")
        && !fn_type.is_null()
        && let Some(params) = method_type_param_is_primitive(&fn_type)
    {
        return Some(params);
    }

    if let Some(handle) = resolved_handle.filter(|v| !v.is_null())
        && let Ok(handle_ref) = handle.as_object_ref()
        && let Ok(handle_type) = handle_ref.value("type")
        && !handle_type.is_null()
        && let Some(params) = method_type_param_is_primitive(&handle_type)
    {
        return Some(params);
    }

    if !member.is_null()
        && let Some(params) = member_name_param_is_primitive(member)
    {
        return Some(params);
    }

    if intrinsic_name == Some("IDENTITY")
        && let Some(type_val) = name_type.filter(|v| !v.is_null())
    {
        return Some(vec![is_primitive_basic_type(type_val)]);
    }

    None
}

/// Check if a `BasicType` value indicates a primitive type (`I_TYPE`=1..=`D_TYPE`=4).
pub(super) fn is_primitive_basic_type(type_val: &Value) -> bool {
    if let Ok(basic_type) = type_val.as_i32() {
        return matches!(basic_type, 1..=4);
    }
    if let Ok(obj_ref) = type_val.as_object_ref()
        && obj_ref.class().name() == "java/lang/invoke/LambdaForm$BasicType"
        && let Ok(ordinal) = obj_ref.value("ordinal").and_then(|v| v.as_i32())
    {
        return matches!(ordinal, 1..=4);
    }
    false
}

fn is_boxed_primitive_wrapper(value: &Value) -> bool {
    let Ok(obj_ref) = value.as_object_ref() else {
        return false;
    };
    matches!(
        obj_ref.class().name(),
        "java/lang/Integer"
            | "java/lang/Boolean"
            | "java/lang/Byte"
            | "java/lang/Short"
            | "java/lang/Character"
            | "java/lang/Long"
            | "java/lang/Float"
            | "java/lang/Double"
    )
}

/// Resolve a `LambdaForm` argument; if it's a `Name`, look up its value.
/// Wrapper constants in `Name.arguments` are only unboxed when `expects_primitive` is `true`,
/// preserving boxed objects (such as `Integer` or `Boolean`) for `Object` / reference parameters.
pub(super) fn resolve_lambda_form_argument(
    arg_val: &Value,
    values: &[Value],
    expects_primitive: bool,
) -> Result<Value> {
    if arg_val.is_null() {
        return Ok(arg_val.clone());
    }

    if let Ok(arg_ref) = arg_val.as_object_ref() {
        let name = arg_ref.class().name();
        if name == "java/lang/invoke/LambdaForm$Name" {
            let index = usize::try_from(arg_ref.value("index")?.as_i32()?)?;
            return Ok(bounds::index(values, index, "LambdaForm name")?.clone());
        }
        if expects_primitive {
            drop(arg_ref);
            return unbox_if_wrapper(arg_val);
        }
    }

    Ok(arg_val.clone())
}

/// Get the class name of an object Value, or None if not an object
pub(super) fn get_object_class_name(value: &Value) -> Option<String> {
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
pub(super) fn get_zero_value(type_val: &Value) -> Value {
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
pub(super) fn is_object_type(type_val: &Value) -> bool {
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
pub(super) async fn box_primitive<T: Thread + 'static>(thread: &T, value: Value) -> Result<Value> {
    match value {
        Value::Int(v) => v.to_object(thread).await,
        Value::Long(v) => v.to_object(thread).await,
        Value::Float(v) => v.to_object(thread).await,
        Value::Double(v) => v.to_object(thread).await,
        other => Ok(other), // Not a primitive, return as-is
    }
}
