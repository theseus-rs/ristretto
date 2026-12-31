use super::{get_array_element, illegal_argument, not_an_array, to_array_index};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{BorrowedReturn, BorrowedValue, FlatReference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

/// Extract a value from an array reference at the given index. Returns the raw `Value` and
/// an optional `(class, method)` pair describing the boxing wrapper to invoke. When boxing
/// is `None`, the value is already an object reference and can be returned directly.
fn extract_array_element(
    reference: &FlatReference<'_>,
    index: i32,
) -> Result<(Value, Option<(&'static str, &'static str)>)> {
    match reference {
        FlatReference::BooleanArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::from(v != 0),
                Some(("java.lang.Boolean", "valueOf(Z)Ljava/lang/Boolean;")),
            ))
        }
        FlatReference::ByteArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::Int(i32::from(v)),
                Some(("java.lang.Byte", "valueOf(B)Ljava/lang/Byte;")),
            ))
        }
        FlatReference::CharArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::Int(i32::from(v)),
                Some(("java.lang.Character", "valueOf(C)Ljava/lang/Character;")),
            ))
        }
        FlatReference::FloatArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::Float(v),
                Some(("java.lang.Float", "valueOf(F)Ljava/lang/Float;")),
            ))
        }
        FlatReference::DoubleArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::Double(v),
                Some(("java.lang.Double", "valueOf(D)Ljava/lang/Double;")),
            ))
        }
        FlatReference::ShortArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::Int(i32::from(v)),
                Some(("java.lang.Short", "valueOf(S)Ljava/lang/Short;")),
            ))
        }
        FlatReference::IntArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::Int(v),
                Some(("java.lang.Integer", "valueOf(I)Ljava/lang/Integer;")),
            ))
        }
        FlatReference::LongArray(array) => {
            let v = get_array_element(array, index)?;
            Ok((
                Value::Long(v),
                Some(("java.lang.Long", "valueOf(J)Ljava/lang/Long;")),
            ))
        }
        FlatReference::Array(object_array) => {
            let idx = to_array_index(index, object_array.len())?;
            let Some(val) = object_array.get(idx) else {
                return Err(ArrayIndexOutOfBoundsException {
                    index,
                    length: object_array.len(),
                }
                .into());
            };
            Ok((val, None))
        }
        FlatReference::Object(_) => Err(not_an_array()),
    }
}

#[intrinsic_method(
    "java/lang/reflect/Array.get(Ljava/lang/Object;I)Ljava/lang/Object;",
    Any
)]
pub async fn get<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };

    // Per JVM spec, Array.get returns Object; primitive values must be boxed.
    let (raw, boxing) = {
        let guard = reference.as_reference()?;
        extract_array_element(&guard, index)?
    };

    // Box primitive values; object values pass through directly
    let value = if let Some((class, method)) = boxing {
        thread.try_invoke(class, method, &[raw]).await?
    } else {
        raw
    };
    Ok(Some(value))
}

#[intrinsic_method("java/lang/reflect/Array.getBoolean(Ljava/lang/Object;I)Z", Any)]
pub fn get_boolean<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::BooleanArray(array) => {
            let v = get_array_element(array, index)?;
            Value::from(v)
        }
        FlatReference::ByteArray(_)
        | FlatReference::CharArray(_)
        | FlatReference::ShortArray(_)
        | FlatReference::IntArray(_)
        | FlatReference::LongArray(_)
        | FlatReference::FloatArray(_)
        | FlatReference::DoubleArray(_)
        | FlatReference::Array(_) => return Err(illegal_argument("boolean")),
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}

#[intrinsic_method("java/lang/reflect/Array.getByte(Ljava/lang/Object;I)B", Any)]
pub fn get_byte<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::ByteArray(array) => {
            let v = get_array_element(array, index)?;
            Value::Int(i32::from(v))
        }
        FlatReference::BooleanArray(_)
        | FlatReference::CharArray(_)
        | FlatReference::ShortArray(_)
        | FlatReference::IntArray(_)
        | FlatReference::LongArray(_)
        | FlatReference::FloatArray(_)
        | FlatReference::DoubleArray(_)
        | FlatReference::Array(_) => return Err(illegal_argument("byte")),
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}

#[intrinsic_method("java/lang/reflect/Array.getChar(Ljava/lang/Object;I)C", Any)]
pub fn get_char<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::CharArray(array) => {
            let v = get_array_element(array, index)?;
            Value::Int(i32::from(v))
        }
        FlatReference::BooleanArray(_)
        | FlatReference::ByteArray(_)
        | FlatReference::ShortArray(_)
        | FlatReference::IntArray(_)
        | FlatReference::LongArray(_)
        | FlatReference::FloatArray(_)
        | FlatReference::DoubleArray(_)
        | FlatReference::Array(_) => return Err(illegal_argument("char")),
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}

#[intrinsic_method("java/lang/reflect/Array.getDouble(Ljava/lang/Object;I)D", Any)]
pub fn get_double<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::DoubleArray(array) => Value::Double(get_array_element(array, index)?),
        FlatReference::FloatArray(array) => {
            Value::Double(f64::from(get_array_element(array, index)?))
        }
        FlatReference::LongArray(array) => {
            #[expect(clippy::cast_precision_loss)]
            let v = get_array_element(array, index)? as f64;
            Value::Double(v)
        }
        FlatReference::IntArray(array) => {
            Value::Double(f64::from(get_array_element(array, index)?))
        }
        FlatReference::ShortArray(array) => {
            Value::Double(f64::from(get_array_element(array, index)?))
        }
        FlatReference::CharArray(array) => {
            Value::Double(f64::from(get_array_element(array, index)?))
        }
        FlatReference::ByteArray(array) => {
            Value::Double(f64::from(get_array_element(array, index)?))
        }
        FlatReference::BooleanArray(_) | FlatReference::Array(_) => {
            return Err(illegal_argument("double"));
        }
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}

#[intrinsic_method("java/lang/reflect/Array.getFloat(Ljava/lang/Object;I)F", Any)]
pub fn get_float<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::FloatArray(array) => Value::Float(get_array_element(array, index)?),
        FlatReference::LongArray(array) => {
            #[expect(clippy::cast_precision_loss)]
            let v = get_array_element(array, index)? as f32;
            Value::Float(v)
        }
        FlatReference::IntArray(array) => {
            #[expect(clippy::cast_precision_loss)]
            let v = get_array_element(array, index)? as f32;
            Value::Float(v)
        }
        FlatReference::ShortArray(array) => {
            Value::Float(f32::from(get_array_element(array, index)?))
        }
        FlatReference::CharArray(array) => {
            Value::Float(f32::from(get_array_element(array, index)?))
        }
        FlatReference::ByteArray(array) => {
            Value::Float(f32::from(get_array_element(array, index)?))
        }
        FlatReference::BooleanArray(_)
        | FlatReference::DoubleArray(_)
        | FlatReference::Array(_) => {
            return Err(illegal_argument("float"));
        }
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}

#[intrinsic_method("java/lang/reflect/Array.getInt(Ljava/lang/Object;I)I", Any)]
pub fn get_int<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::IntArray(array) => Value::Int(get_array_element(array, index)?),
        FlatReference::ShortArray(array) => Value::Int(i32::from(get_array_element(array, index)?)),
        FlatReference::CharArray(array) => Value::Int(i32::from(get_array_element(array, index)?)),
        FlatReference::ByteArray(array) => Value::Int(i32::from(get_array_element(array, index)?)),
        FlatReference::BooleanArray(_)
        | FlatReference::LongArray(_)
        | FlatReference::FloatArray(_)
        | FlatReference::DoubleArray(_)
        | FlatReference::Array(_) => return Err(illegal_argument("int")),
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}

/// Zero-refcount fast path for `java/lang/reflect/Array.getLength(Ljava/lang/Object;)I`.
///
/// # Errors
/// Returns an error if the array length overflows `i32`.
pub fn get_length_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(array))] = *args else {
        return Ok(None);
    };
    if (ristretto_gc::TYPE_ID_BOOLEAN_ARRAY..=ristretto_gc::TYPE_ID_DOUBLE_ARRAY)
        .contains(&array.type_id())
        || array.is_reference_array()
    {
        let length = i32::try_from(array.array_length())?;
        return Ok(Some(BorrowedReturn::Int(length)));
    }
    Ok(None)
}

#[intrinsic_method(
    "java/lang/reflect/Array.getLength(Ljava/lang/Object;)I",
    Any,
    fast_sync = get_length_fast
)]
pub fn get_length<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(array) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = array.as_reference()?;
    let length = match &guard {
        FlatReference::BooleanArray(array) | FlatReference::ByteArray(array) => array.len(),
        FlatReference::CharArray(array) => array.len(),
        FlatReference::FloatArray(array) => array.len(),
        FlatReference::DoubleArray(array) => array.len(),
        FlatReference::ShortArray(array) => array.len(),
        FlatReference::IntArray(array) => array.len(),
        FlatReference::LongArray(array) => array.len(),
        FlatReference::Array(object_array) => object_array.len(),
        FlatReference::Object(_) => {
            return Err(not_an_array());
        }
    };
    let length = i32::try_from(length)?;
    Ok(Some(Value::Int(length)))
}

#[intrinsic_method("java/lang/reflect/Array.getLong(Ljava/lang/Object;I)J", Any)]
pub fn get_long<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::LongArray(array) => Value::Long(get_array_element(array, index)?),
        FlatReference::IntArray(array) => Value::Long(i64::from(get_array_element(array, index)?)),
        FlatReference::ShortArray(array) => {
            Value::Long(i64::from(get_array_element(array, index)?))
        }
        FlatReference::CharArray(array) => Value::Long(i64::from(get_array_element(array, index)?)),
        FlatReference::ByteArray(array) => Value::Long(i64::from(get_array_element(array, index)?)),
        FlatReference::BooleanArray(_)
        | FlatReference::FloatArray(_)
        | FlatReference::DoubleArray(_)
        | FlatReference::Array(_) => return Err(illegal_argument("long")),
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}

#[intrinsic_method("java/lang/reflect/Array.getShort(Ljava/lang/Object;I)S", Any)]
pub fn get_short<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let guard = reference.as_reference()?;
    let value = match &guard {
        FlatReference::ShortArray(array) => Value::Int(i32::from(get_array_element(array, index)?)),
        FlatReference::ByteArray(array) => Value::Int(i32::from(get_array_element(array, index)?)),
        FlatReference::BooleanArray(_)
        | FlatReference::CharArray(_)
        | FlatReference::IntArray(_)
        | FlatReference::LongArray(_)
        | FlatReference::FloatArray(_)
        | FlatReference::DoubleArray(_)
        | FlatReference::Array(_) => return Err(illegal_argument("short")),
        FlatReference::Object(_) => return Err(not_an_array()),
    };
    Ok(Some(value))
}
