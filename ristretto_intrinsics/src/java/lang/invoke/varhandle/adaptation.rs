use super::mode::values_equal;
use crate::java::lang::class::get_class_name;
use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::ClassCastException;
use ristretto_types::method_resolution::receiver_class;
use ristretto_types::{Assignable, Parameters, Result, Thread};
use std::sync::Arc;

pub(super) fn wrapper(primitive: &str) -> Option<(&'static str, char)> {
    Some(match primitive {
        "boolean" => ("Boolean", 'Z'),
        "byte" => ("Byte", 'B'),
        "char" => ("Character", 'C'),
        "short" => ("Short", 'S'),
        "int" => ("Integer", 'I'),
        "long" => ("Long", 'J'),
        "float" => ("Float", 'F'),
        "double" => ("Double", 'D'),
        _ => return None,
    })
}

#[expect(
    clippy::cast_precision_loss,
    reason = "JVM widening rounds to the target precision"
)]
fn widen_primitive(value: Value, target: &str) -> Result<Value> {
    match (value, target) {
        (Value::Int(n), "byte" | "short" | "char" | "int" | "boolean") => Ok(Value::Int(n)),
        (Value::Int(n), "long") => Ok(Value::Long(i64::from(n))),
        (Value::Int(n), "float") => Ok(Value::Float(n as f32)),
        (Value::Int(n), "double") => Ok(Value::Double(f64::from(n))),
        (Value::Long(n), "float") => Ok(Value::Float(n as f32)),
        (Value::Long(n), "double") => Ok(Value::Double(n as f64)),
        (Value::Float(n), "double") => Ok(Value::Double(f64::from(n))),
        (value, _) => Err(InternalError(format!(
            "Invalid widening from {value} to {target}"
        ))),
    }
}

pub(super) async fn adapt_value<T: Thread + 'static>(
    thread: &T,
    source: &Value,
    target: &Value,
    value: Option<Value>,
) -> Result<Option<Value>> {
    if values_equal(source, target) {
        return Ok(value);
    }
    let source_name = get_class_name(&*source.as_object_ref()?)?;
    let target_name = get_class_name(&*target.as_object_ref()?)?;
    if target_name == "void" {
        return Ok(None);
    }
    let Some(mut value) = value else {
        return Ok(Some(match target_name.as_str() {
            "float" => Value::Float(0.0),
            "double" => Value::Double(0.0),
            "long" => Value::Long(0),
            name if wrapper(name).is_some() => Value::Int(0),
            _ => Value::Object(None),
        }));
    };
    if let Some((name, descriptor)) = wrapper(&source_name) {
        if wrapper(&target_name).is_some() {
            // MethodType.isConvertibleTo already checked the Java widening rules.
            return Ok(Some(widen_primitive(value, &target_name)?));
        }
        value = thread
            .try_invoke(
                &format!("java/lang/{name}"),
                &format!("valueOf({descriptor})Ljava/lang/{name};"),
                &[value],
            )
            .await?;
    }
    if let Some((name, descriptor)) = wrapper(&target_name) {
        let value = thread
            .try_invoke(
                "sun/invoke/util/ValueConversions",
                &format!("unbox{name}(Ljava/lang/Object;Z){descriptor}"),
                &[value, Value::from(false)],
            )
            .await?;
        return Ok(Some(value));
    }
    if !value.is_null() {
        let source = receiver_class(thread, &value).await?;
        let target = crate::java::lang::class::get_class_no_init(thread, target).await?;
        if !target.is_assignable_from(thread, &source).await? {
            return Err(ClassCastException {
                source_class_name: source.name().replace('/', "."),
                target_class_name: target.name().replace('/', "."),
            }
            .into());
        }
    }
    Ok(Some(value))
}

pub(super) fn signature(method_type: &Value) -> Result<(Vec<Value>, Value)> {
    let object = method_type.as_object_ref()?;
    let params = object.value("ptypes")?;
    let array = params.as_reference()?;
    Ok((array.as_class_vec_ref()?.1, object.value("rtype")?))
}

// Use the JDK atomic accessor for subword operands. Verified bytecode can pass any JVM int,
// and the accessor narrows the expected value, replacement and witness at different stages.
pub(super) fn has_subword_operand(method_type: &Value) -> Result<bool> {
    let parameters = method_type.as_object_ref()?.value("ptypes")?;
    let parameters = parameters.as_reference()?;
    let (_, types) = parameters.as_class_vec_ref()?;
    let value_type = types
        .last()
        .ok_or_else(|| InternalError("Missing atomic operand type".into()))?;
    Ok(matches!(
        get_class_name(&*value_type.as_object_ref()?)?.as_str(),
        "boolean" | "byte" | "short" | "char"
    ))
}

/// Direct access methods erase reference types but retain each primitive type.
pub(super) fn same_erasure(first: &Value, second: &Value) -> Result<bool> {
    if values_equal(first, second) {
        return Ok(true);
    }
    let is_reference = |mirror: &Value| -> Result<bool> {
        let name = get_class_name(&*mirror.as_object_ref()?)?;
        Ok(name != "void" && wrapper(&name).is_none())
    };
    Ok(is_reference(first)? && is_reference(second)?)
}

pub(super) fn same_parameter_erasure(sources: &[Value], targets: &[Value]) -> Result<bool> {
    for (source, target) in sources.iter().zip(targets) {
        if !same_erasure(source, target)? {
            return Ok(false);
        }
    }
    Ok(sources.len() == targets.len())
}

/// Convert operands before accessing storage. When several conversions are needed,
/// an asType adapter on an argument collector runs the filters in JDK order.
pub(super) async fn adapt_operands<T: Thread + 'static>(
    thread: &Arc<T>,
    site: &Value,
    sources: &[Value],
    target_type: &Value,
    targets: &[Value],
    operands: &mut [Value],
) -> Result<()> {
    let mut conversions = operands
        .iter_mut()
        .zip(sources)
        .zip(targets)
        .filter(|((_, source), target)| !values_equal(source, target));
    let Some(((operand, source), target)) = conversions.next() else {
        return Ok(());
    };
    if conversions.next().is_none() {
        *operand = adapt_value(&**thread, source, target, Some(operand.clone()))
            .await?
            .ok_or_else(|| InternalError("Void argument".into()))?;
        return Ok(());
    }
    let collector = thread
        .try_invoke(
            "java/lang/invoke/MethodHandleImpl",
            "varargsArray(I)Ljava/lang/invoke/MethodHandle;",
            &[Value::Int(i32::try_from(operands.len())?)],
        )
        .await?;
    let array_class = collector
        .as_object_ref()?
        .value("type")?
        .as_object_ref()?
        .value("rtype")?;
    let collector_type = async |ty: &Value| {
        thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "changeReturnType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[ty.clone(), array_class.clone()],
            )
            .await
    };
    let collector = thread
        .try_invoke(
            "java/lang/invoke/MethodHandle",
            "asType(Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[collector, collector_type(target_type).await?],
        )
        .await?;
    let mut invocation = Parameters::default();
    invocation.push(collector);
    for arg in operands.iter() {
        invocation.push(arg.clone());
    }
    invocation.call_site_type = Some(collector_type(site).await?);
    let collected = crate::java::lang::invoke::methodhandle::invoke(thread.clone(), invocation)
        .await?
        .ok_or_else(|| InternalError("Argument collector returned void".into()))?;
    let (_, values) = collected.as_class_vec_ref()?;
    for ((arg, ty), value) in operands.iter_mut().zip(targets).zip(values.iter()) {
        *arg = if wrapper(&get_class_name(&*ty.as_object_ref()?)?).is_some() {
            value.as_object_ref()?.value("value")?
        } else {
            value.clone()
        };
    }
    Ok(())
}
