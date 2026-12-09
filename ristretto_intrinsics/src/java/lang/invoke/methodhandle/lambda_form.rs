use super::{call_method_handle_target, invoke_handle};
use crate::bounds;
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
pub(super) fn resolve_lambda_form_argument(arg_val: &Value, values: &[Value]) -> Result<Value> {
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
