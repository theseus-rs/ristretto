use super::{illegal_argument, not_an_array, set_array_element, to_array_index};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InvalidOperand;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

/// Represents an unboxed Java primitive value extracted from a wrapper object.
enum PrimitiveValue {
    Boolean(bool),
    Byte(i8),
    Char(char),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
}

/// Unbox a Java wrapper object (Boolean, Byte, Character, Short, Integer, Long, Float, Double)
/// into its primitive value. Also handles raw VM values (Int, Long, Float, Double) for
/// internal callers.
fn unbox_value(value: &Value) -> Result<PrimitiveValue> {
    match value {
        Value::Int(v) => Ok(PrimitiveValue::Int(*v)),
        Value::Long(v) => Ok(PrimitiveValue::Long(*v)),
        Value::Float(v) => Ok(PrimitiveValue::Float(*v)),
        Value::Double(v) => Ok(PrimitiveValue::Double(*v)),
        Value::Object(Some(reference)) => {
            let guard = reference.as_reference()?;
            let object = guard.as_object_ref()?;
            let class_name = object.class().name();
            match class_name {
                "java/lang/Boolean" => Ok(PrimitiveValue::Boolean(object.as_bool()?)),
                "java/lang/Byte" => Ok(PrimitiveValue::Byte(object.as_i8()?)),
                "java/lang/Character" => Ok(PrimitiveValue::Char(object.as_char()?)),
                "java/lang/Short" => Ok(PrimitiveValue::Short(object.as_i16()?)),
                "java/lang/Integer" => Ok(PrimitiveValue::Int(object.as_i32()?)),
                "java/lang/Long" => Ok(PrimitiveValue::Long(object.as_i64()?)),
                "java/lang/Float" => Ok(PrimitiveValue::Float(object.as_f32()?)),
                "java/lang/Double" => Ok(PrimitiveValue::Double(object.as_f64()?)),
                _ => Err(illegal_argument("primitive wrapper")),
            }
        }
        _ => Err(illegal_argument("primitive wrapper")),
    }
}

/// Set an unboxed primitive value into a primitive array, applying JLS §5.1.2 widening
/// conversions as needed.
fn set_primitive_to_array(
    array_ref: &mut FlatReferenceMut<'_>,
    index: i32,
    pv: &PrimitiveValue,
) -> Result<()> {
    match array_ref {
        FlatReferenceMut::BooleanArray(array) => match pv {
            PrimitiveValue::Boolean(v) => set_array_element(array, index, i8::from(*v)),
            _ => Err(illegal_argument("boolean")),
        },
        FlatReferenceMut::ByteArray(array) => match pv {
            PrimitiveValue::Byte(v) => set_array_element(array, index, *v),
            _ => Err(illegal_argument("byte")),
        },
        FlatReferenceMut::CharArray(array) => match pv {
            PrimitiveValue::Char(v) => set_array_element(array, index, *v as u16),
            _ => Err(illegal_argument("char")),
        },
        FlatReferenceMut::ShortArray(array) => match pv {
            PrimitiveValue::Byte(v) => set_array_element(array, index, i16::from(*v)),
            PrimitiveValue::Short(v) => set_array_element(array, index, *v),
            _ => Err(illegal_argument("short")),
        },
        FlatReferenceMut::IntArray(array) => match pv {
            PrimitiveValue::Byte(v) => set_array_element(array, index, i32::from(*v)),
            PrimitiveValue::Char(v) => set_array_element(array, index, i32::from(*v as u16)),
            PrimitiveValue::Short(v) => set_array_element(array, index, i32::from(*v)),
            PrimitiveValue::Int(v) => set_array_element(array, index, *v),
            _ => Err(illegal_argument("int")),
        },
        FlatReferenceMut::LongArray(array) => match pv {
            PrimitiveValue::Byte(v) => set_array_element(array, index, i64::from(*v)),
            PrimitiveValue::Char(v) => set_array_element(array, index, i64::from(*v as u16)),
            PrimitiveValue::Short(v) => set_array_element(array, index, i64::from(*v)),
            PrimitiveValue::Int(v) => set_array_element(array, index, i64::from(*v)),
            PrimitiveValue::Long(v) => set_array_element(array, index, *v),
            _ => Err(illegal_argument("long")),
        },
        #[expect(clippy::cast_precision_loss)]
        FlatReferenceMut::FloatArray(array) => match pv {
            PrimitiveValue::Byte(v) => set_array_element(array, index, f32::from(*v)),
            PrimitiveValue::Char(v) => set_array_element(array, index, f32::from(*v as u16)),
            PrimitiveValue::Short(v) => set_array_element(array, index, f32::from(*v)),
            PrimitiveValue::Int(v) => set_array_element(array, index, *v as f32),
            PrimitiveValue::Long(v) => set_array_element(array, index, *v as f32),
            PrimitiveValue::Float(v) => set_array_element(array, index, *v),
            _ => Err(illegal_argument("float")),
        },
        #[expect(clippy::cast_precision_loss)]
        FlatReferenceMut::DoubleArray(array) => match pv {
            PrimitiveValue::Byte(v) => set_array_element(array, index, f64::from(*v)),
            PrimitiveValue::Char(v) => set_array_element(array, index, f64::from(*v as u16)),
            PrimitiveValue::Short(v) => set_array_element(array, index, f64::from(*v)),
            PrimitiveValue::Int(v) => set_array_element(array, index, f64::from(*v)),
            PrimitiveValue::Long(v) => set_array_element(array, index, *v as f64),
            PrimitiveValue::Float(v) => set_array_element(array, index, f64::from(*v)),
            PrimitiveValue::Double(v) => set_array_element(array, index, *v),
            PrimitiveValue::Boolean(_) => Err(illegal_argument("double")),
        },
        _ => Err(not_an_array()),
    }
}

#[intrinsic_method(
    "java/lang/reflect/Array.set(Ljava/lang/Object;ILjava/lang/Object;)V",
    Any
)]
pub fn set<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::Array(object_array) => {
            let Value::Object(value) = value else {
                return Err(InvalidOperand {
                    expected: "reference".to_string(),
                    actual: format!("{value:?}"),
                });
            };
            let idx = to_array_index(index, object_array.len())?;
            if idx >= object_array.len() {
                return Err(ArrayIndexOutOfBoundsException {
                    index,
                    length: object_array.len(),
                }
                .into());
            }
            object_array.set(idx, Value::Object(value))?;
        }
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
        array_ref => {
            let pv = unbox_value(&value)?;
            set_primitive_to_array(array_ref, index, &pv)?;
        }
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setBoolean(Ljava/lang/Object;IZ)V", Any)]
pub fn set_boolean<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = i8::try_from(parameters.pop_int()?)?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::BooleanArray(array) => {
            set_array_element(array, index, value)?;
        }
        FlatReferenceMut::ByteArray(_)
        | FlatReferenceMut::CharArray(_)
        | FlatReferenceMut::ShortArray(_)
        | FlatReferenceMut::IntArray(_)
        | FlatReferenceMut::LongArray(_)
        | FlatReferenceMut::FloatArray(_)
        | FlatReferenceMut::DoubleArray(_)
        | FlatReferenceMut::Array(_) => return Err(illegal_argument("boolean")),
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setByte(Ljava/lang/Object;IB)V", Any)]
pub fn set_byte<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = i8::try_from(parameters.pop_int()?)?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::ByteArray(array) => set_array_element(array, index, value)?,
        FlatReferenceMut::ShortArray(array) => set_array_element(array, index, i16::from(value))?,
        FlatReferenceMut::IntArray(array) => set_array_element(array, index, i32::from(value))?,
        FlatReferenceMut::LongArray(array) => set_array_element(array, index, i64::from(value))?,
        FlatReferenceMut::FloatArray(array) => set_array_element(array, index, f32::from(value))?,
        FlatReferenceMut::DoubleArray(array) => set_array_element(array, index, f64::from(value))?,
        FlatReferenceMut::BooleanArray(_)
        | FlatReferenceMut::CharArray(_)
        | FlatReferenceMut::Array(_) => {
            return Err(illegal_argument("byte"));
        }
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setChar(Ljava/lang/Object;IC)V", Any)]
pub fn set_char<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = u16::try_from(parameters.pop_int()?)?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::CharArray(array) => set_array_element(array, index, value)?,
        FlatReferenceMut::IntArray(array) => set_array_element(array, index, i32::from(value))?,
        FlatReferenceMut::LongArray(array) => set_array_element(array, index, i64::from(value))?,
        FlatReferenceMut::FloatArray(array) => set_array_element(array, index, f32::from(value))?,
        FlatReferenceMut::DoubleArray(array) => set_array_element(array, index, f64::from(value))?,
        FlatReferenceMut::BooleanArray(_)
        | FlatReferenceMut::ByteArray(_)
        | FlatReferenceMut::ShortArray(_)
        | FlatReferenceMut::Array(_) => return Err(illegal_argument("char")),
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setDouble(Ljava/lang/Object;ID)V", Any)]
pub fn set_double<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_double()?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::DoubleArray(array) => set_array_element(array, index, value)?,
        FlatReferenceMut::BooleanArray(_)
        | FlatReferenceMut::ByteArray(_)
        | FlatReferenceMut::CharArray(_)
        | FlatReferenceMut::ShortArray(_)
        | FlatReferenceMut::IntArray(_)
        | FlatReferenceMut::LongArray(_)
        | FlatReferenceMut::FloatArray(_)
        | FlatReferenceMut::Array(_) => return Err(illegal_argument("double")),
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setFloat(Ljava/lang/Object;IF)V", Any)]
pub fn set_float<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_float()?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::FloatArray(array) => set_array_element(array, index, value)?,
        FlatReferenceMut::DoubleArray(array) => set_array_element(array, index, f64::from(value))?,
        FlatReferenceMut::BooleanArray(_)
        | FlatReferenceMut::ByteArray(_)
        | FlatReferenceMut::CharArray(_)
        | FlatReferenceMut::ShortArray(_)
        | FlatReferenceMut::IntArray(_)
        | FlatReferenceMut::LongArray(_)
        | FlatReferenceMut::Array(_) => return Err(illegal_argument("float")),
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setInt(Ljava/lang/Object;II)V", Any)]
pub fn set_int<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::IntArray(array) => set_array_element(array, index, value)?,
        FlatReferenceMut::LongArray(array) => set_array_element(array, index, i64::from(value))?,
        FlatReferenceMut::FloatArray(array) => {
            #[expect(clippy::cast_precision_loss)]
            let v = value as f32;
            set_array_element(array, index, v)?;
        }
        FlatReferenceMut::DoubleArray(array) => set_array_element(array, index, f64::from(value))?,
        FlatReferenceMut::BooleanArray(_)
        | FlatReferenceMut::ByteArray(_)
        | FlatReferenceMut::CharArray(_)
        | FlatReferenceMut::ShortArray(_)
        | FlatReferenceMut::Array(_) => return Err(illegal_argument("int")),
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setLong(Ljava/lang/Object;IJ)V", Any)]
pub fn set_long<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_long()?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::LongArray(array) => set_array_element(array, index, value)?,
        FlatReferenceMut::FloatArray(array) => {
            #[expect(clippy::cast_precision_loss)]
            let v = value as f32;
            set_array_element(array, index, v)?;
        }
        FlatReferenceMut::DoubleArray(array) => {
            #[expect(clippy::cast_precision_loss)]
            let v = value as f64;
            set_array_element(array, index, v)?;
        }
        FlatReferenceMut::BooleanArray(_)
        | FlatReferenceMut::ByteArray(_)
        | FlatReferenceMut::CharArray(_)
        | FlatReferenceMut::ShortArray(_)
        | FlatReferenceMut::IntArray(_)
        | FlatReferenceMut::Array(_) => return Err(illegal_argument("long")),
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}

#[intrinsic_method("java/lang/reflect/Array.setShort(Ljava/lang/Object;IS)V", Any)]
pub fn set_short<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = i16::try_from(parameters.pop_int()?)?;
    let index = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("array cannot be null".to_string())).into());
    };
    let mut guard = reference.as_reference_mut()?;
    match &mut guard {
        FlatReferenceMut::ShortArray(array) => set_array_element(array, index, value)?,
        FlatReferenceMut::IntArray(array) => set_array_element(array, index, i32::from(value))?,
        FlatReferenceMut::LongArray(array) => set_array_element(array, index, i64::from(value))?,
        FlatReferenceMut::FloatArray(array) => set_array_element(array, index, f32::from(value))?,
        FlatReferenceMut::DoubleArray(array) => set_array_element(array, index, f64::from(value))?,
        FlatReferenceMut::BooleanArray(_)
        | FlatReferenceMut::ByteArray(_)
        | FlatReferenceMut::CharArray(_)
        | FlatReferenceMut::Array(_) => return Err(illegal_argument("short")),
        FlatReferenceMut::Object(_) => return Err(not_an_array()),
    }
    Ok(None)
}
