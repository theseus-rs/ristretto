use super::{
    REFERENCE_SIZE, STATIC_FIELD_OFFSET_MASK, checked_field_word, read_field_as,
    store_instance_field_word,
};
use crate::bounds;
use crate::foreign_memory;
use crate::java::lang::class::get_class_no_init;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{BaseType, JAVA_11};
use ristretto_classloader::{FlatReference, FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[expect(clippy::too_many_lines)]
async fn get_reference_type<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
    base_type: Option<BaseType>,
) -> Result<Option<Value>> {
    let offset_long = parameters.pop_long()?;
    let Some(reference) = parameters.pop_reference()? else {
        let Some(base_type) = base_type else {
            return Err(NullPointerException(Some(
                "getReferenceType: Invalid reference".to_string(),
            ))
            .into());
        };
        // Null base object: try to read from native memory first.
        // Fall back to returning a default zero value if address is not in
        // any managed allocation.
        let vm = thread.vm()?;
        let native_mem = vm.native_memory();
        let value = match base_type {
            BaseType::Boolean | BaseType::Byte => {
                foreign_memory::read_i8(native_mem, offset_long)?.map(|v| Value::Int(i32::from(v)))
            }
            BaseType::Char => foreign_memory::read_i16(native_mem, offset_long)?.map(|v| {
                #[expect(clippy::cast_sign_loss)]
                Value::Int(i32::from(v as u16))
            }),
            BaseType::Short => {
                foreign_memory::read_i16(native_mem, offset_long)?.map(|v| Value::Int(i32::from(v)))
            }
            BaseType::Int => foreign_memory::read_i32(native_mem, offset_long)?.map(Value::Int),
            BaseType::Long => foreign_memory::read_i64(native_mem, offset_long)?.map(Value::Long),
            BaseType::Float => foreign_memory::read_f32(native_mem, offset_long)?.map(Value::Float),
            BaseType::Double => {
                foreign_memory::read_f64(native_mem, offset_long)?.map(Value::Double)
            }
        };
        if let Some(value) = value {
            return Ok(Some(value));
        }
        // Address not in native memory; return the offset as value
        // (backward-compatible behavior for JDK internal calls)
        let value = match base_type {
            BaseType::Boolean
            | BaseType::Byte
            | BaseType::Char
            | BaseType::Int
            | BaseType::Short => Value::Int(i32::try_from(offset_long)?),
            BaseType::Long => Value::Long(offset_long),
            BaseType::Float => Value::Float(0.0),
            BaseType::Double => Value::Double(0.0),
        };
        return Ok(Some(value));
    };

    let is_static = offset_long & STATIC_FIELD_OFFSET_MASK != 0;
    let offset = usize::try_from(offset_long & !STATIC_FIELD_OFFSET_MASK)?;

    if is_static {
        let mirror = Value::Object(Some(reference.clone()));
        let class = get_class_no_init(&*thread, &mirror).await?;
        Ok(Some(read_field_as(class.static_value(offset)?, base_type)))
    } else {
        let guard = reference.as_reference()?;
        match &guard {
            FlatReference::Array(object_array) => {
                let offset = offset / REFERENCE_SIZE;
                let Some(value) = object_array.get(offset) else {
                    return Err(ArrayIndexOutOfBoundsException {
                        index: i32::try_from(offset)?,
                        length: object_array.len(),
                    }
                    .into());
                };
                Ok(Some(value))
            }
            FlatReference::Object(object) => {
                let class = object.class();
                let value = object.value(offset).map_err(|error| {
                    InternalError(format!(
                        "Unsafe get field failed for {} offset {offset}: {error}",
                        class.name()
                    ))
                })?;
                Ok(Some(read_field_as(value, base_type)))
            }
            primitive_array => {
                let Some(array) = primitive_array.as_bytes() else {
                    return Err(InternalError(
                        "getReferenceType: Invalid primitive array type".to_string(),
                    ));
                };

                let Some(base_type) = base_type else {
                    return Err(InternalError(
                        "getReferenceType: Invalid base type".to_string(),
                    ));
                };

                // Check bounds and zero-fill if index is short
                let required_bytes = match base_type {
                    BaseType::Boolean | BaseType::Byte => 1,
                    BaseType::Char | BaseType::Short => 2,
                    BaseType::Int | BaseType::Float => 4,
                    BaseType::Long | BaseType::Double => 8,
                };

                // If offset is beyond the array, throw proper Java exception
                if offset >= array.len() {
                    return Err(ArrayIndexOutOfBoundsException {
                        index: i32::try_from(offset)?,
                        length: array.len(),
                    }
                    .into());
                }

                // Create a zero-filled buffer and copy available bytes
                let mut buffer = [0u8; 8];
                let slice = bounds::range_from(array, offset.., "getReferenceType")?;
                let available_bytes = slice.len().min(required_bytes);
                let buffer_prefix =
                    bounds::range_to_mut(&mut buffer, ..available_bytes, "getReferenceType")?;
                let slice_prefix = bounds::range_to(slice, ..available_bytes, "getReferenceType")?;
                buffer_prefix.copy_from_slice(slice_prefix);

                let value = match base_type {
                    BaseType::Boolean => Value::from(buffer[0] != 0),
                    BaseType::Byte => Value::Int(i32::from(i8::from_ne_bytes([buffer[0]]))),
                    BaseType::Char => {
                        let value = u16::from_ne_bytes([buffer[0], buffer[1]]);
                        Value::Int(i32::from(value))
                    }
                    BaseType::Int => {
                        let value =
                            i32::from_ne_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
                        Value::Int(value)
                    }
                    BaseType::Short => {
                        let value = i16::from_ne_bytes([buffer[0], buffer[1]]);
                        Value::Int(i32::from(value))
                    }
                    BaseType::Long => {
                        let value = i64::from_ne_bytes(buffer);
                        Value::Long(value)
                    }
                    BaseType::Float => {
                        let bits = u32::from_ne_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
                        let value = f32::from_bits(bits);
                        Value::Float(value)
                    }
                    BaseType::Double => {
                        let bits = u64::from_ne_bytes(buffer);
                        let value = f64::from_bits(bits);
                        Value::Double(value)
                    }
                };
                Ok(Some(value))
            }
        }
    }
}

#[expect(clippy::too_many_lines)]
async fn put_reference_type<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
    base_type: Option<BaseType>,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    // validate the value type
    match (&base_type, &value) {
        (
            Some(
                BaseType::Boolean
                | BaseType::Byte
                | BaseType::Char
                | BaseType::Int
                | BaseType::Short,
            ),
            Value::Int(_),
        )
        | (Some(BaseType::Long), Value::Long(_))
        | (Some(BaseType::Float), Value::Float(_))
        | (Some(BaseType::Double), Value::Double(_))
        | (None, Value::Object(_)) => {}
        _ => {
            return Err(InternalError(
                "putReferenceType: Invalid value type".to_string(),
            ));
        }
    }
    let offset_long = parameters.pop_long()?;
    let Some(reference) = parameters.pop_reference()? else {
        // Null base object indicates native memory operation
        let vm = thread.vm()?;
        let native_mem = vm.native_memory();
        #[expect(clippy::cast_possible_truncation)]
        match (base_type, &value) {
            (Some(BaseType::Byte | BaseType::Boolean), Value::Int(v)) => {
                foreign_memory::write_i8(native_mem, offset_long, *v as i8)?;
            }
            (Some(BaseType::Short | BaseType::Char), Value::Int(v)) => {
                foreign_memory::write_i16(native_mem, offset_long, *v as i16)?;
            }
            (Some(BaseType::Int), Value::Int(v)) => {
                foreign_memory::write_i32(native_mem, offset_long, *v)?;
            }
            (Some(BaseType::Long), Value::Long(v)) => {
                foreign_memory::write_i64(native_mem, offset_long, *v)?;
            }
            (Some(BaseType::Float), Value::Float(v)) => {
                foreign_memory::write_f32(native_mem, offset_long, *v)?;
            }
            (Some(BaseType::Double), Value::Double(v)) => {
                foreign_memory::write_f64(native_mem, offset_long, *v)?;
            }
            _ => {}
        }
        return Ok(None);
    };

    let is_static = offset_long & STATIC_FIELD_OFFSET_MASK != 0;
    let offset = usize::try_from(offset_long & !STATIC_FIELD_OFFSET_MASK)?;

    if is_static {
        let mirror = Value::Object(Some(reference.clone()));
        let class = get_class_no_init(&*thread, &mirror).await?;
        let (field, storage) = class.static_field_value(offset)?;
        let value = checked_field_word(&field, value)?;
        *storage
            .write()
            .map_err(|e| ristretto_types::Error::PoisonedLock(e.to_string()))? = value;
    } else {
        let mut guard = reference.as_reference_mut()?;
        match &mut guard {
            FlatReferenceMut::Array(object_array) => {
                let Value::Object(object_value) = value else {
                    return Err(InternalError(
                        "putReferenceType: Invalid value type for object array".to_string(),
                    ));
                };
                let offset = offset / REFERENCE_SIZE;
                if offset >= object_array.len() {
                    return Err(ArrayIndexOutOfBoundsException {
                        index: i32::try_from(offset)?,
                        length: object_array.len(),
                    }
                    .into());
                }
                object_array.set(offset, Value::Object(object_value))?;
            }
            FlatReferenceMut::Object(object) => {
                let class_name = object.class().name().to_string();
                store_instance_field_word(object, offset, value).map_err(|error| {
                    InternalError(format!(
                        "Unsafe put field failed for {class_name} offset {offset}: {error}"
                    ))
                })?;
            }
            primitive_array => {
                let Some(array) = primitive_array.as_bytes_mut() else {
                    return Err(InternalError(
                        "putReferenceType: Invalid primitive array type".to_string(),
                    ));
                };

                let bytes = match (base_type, &value) {
                    (Some(BaseType::Boolean | BaseType::Byte), Value::Int(v)) => {
                        let v = i8::try_from(*v)?;
                        v.to_ne_bytes().to_vec()
                    }
                    (Some(BaseType::Char), Value::Int(v)) => {
                        let v = u16::try_from(*v)?;
                        v.to_ne_bytes().to_vec()
                    }
                    (Some(BaseType::Short), Value::Int(v)) => {
                        let v = i16::try_from(*v)?;
                        v.to_ne_bytes().to_vec()
                    }
                    (Some(BaseType::Int), Value::Int(v)) => v.to_ne_bytes().to_vec(),
                    (Some(BaseType::Float), Value::Float(v)) => v.to_ne_bytes().to_vec(),
                    (Some(BaseType::Long), Value::Long(v)) => v.to_ne_bytes().to_vec(),
                    (Some(BaseType::Double), Value::Double(v)) => v.to_ne_bytes().to_vec(),
                    _ => {
                        return Err(InternalError(
                            "putReferenceType: Invalid value type".to_string(),
                        ));
                    }
                };

                let Some(end) = offset.checked_add(bytes.len()) else {
                    return Err(ArrayIndexOutOfBoundsException {
                        index: i32::try_from(offset)?,
                        length: array.len(),
                    }
                    .into());
                };
                if end > array.len() {
                    return Err(ArrayIndexOutOfBoundsException {
                        index: i32::try_from(offset)?,
                        length: array.len(),
                    }
                    .into());
                }
                let destination = bounds::range_mut(array, offset..end, "putReferenceType")?;
                destination.copy_from_slice(&bytes);
            }
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getBoolean(Ljava/lang/Object;J)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_boolean<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_boolean_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getBooleanVolatile(Ljava/lang/Object;J)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_boolean_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Boolean)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getByte(Ljava/lang/Object;J)B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_byte<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_byte_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getByteVolatile(Ljava/lang/Object;J)B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_byte_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Byte)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getChar(Ljava/lang/Object;J)C",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_char<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_char_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getCharVolatile(Ljava/lang/Object;J)C",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_char_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Char)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getDouble(Ljava/lang/Object;J)D",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_double<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_double_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getDoubleVolatile(Ljava/lang/Object;J)D",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_double_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Double)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getFloat(Ljava/lang/Object;J)F",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_float<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_float_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getFloatVolatile(Ljava/lang/Object;J)F",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_float_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Float)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getInt(Ljava/lang/Object;J)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_int<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_int_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getIntVolatile(Ljava/lang/Object;J)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_int_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Int)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getLong(Ljava/lang/Object;J)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_long_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getLongVolatile(Ljava/lang/Object;J)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_long_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Long)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getObject(Ljava/lang/Object;J)Ljava/lang/Object;",
    Equal(JAVA_11)
)]
pub async fn get_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_object_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getObjectVolatile(Ljava/lang/Object;J)Ljava/lang/Object;",
    Equal(JAVA_11)
)]
pub async fn get_object_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getReference(Ljava/lang/Object;J)Ljava/lang/Object;",
    GreaterThan(JAVA_11)
)]
pub async fn get_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getReferenceVolatile(Ljava/lang/Object;J)Ljava/lang/Object;",
    GreaterThan(JAVA_11)
)]
pub async fn get_reference_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getShort(Ljava/lang/Object;J)S",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_short<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_short_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getShortVolatile(Ljava/lang/Object;J)S",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_short_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Short)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putBoolean(Ljava/lang/Object;JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_boolean<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_boolean_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putBooleanVolatile(Ljava/lang/Object;JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_boolean_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Boolean)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putByte(Ljava/lang/Object;JB)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_byte<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_byte_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putByteVolatile(Ljava/lang/Object;JB)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_byte_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Byte)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putChar(Ljava/lang/Object;JC)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_char<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_char_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putCharVolatile(Ljava/lang/Object;JC)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_char_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Char)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putDouble(Ljava/lang/Object;JD)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_double<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_double_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putDoubleVolatile(Ljava/lang/Object;JD)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_double_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Double)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putFloat(Ljava/lang/Object;JF)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_float<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_float_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putFloatVolatile(Ljava/lang/Object;JF)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_float_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Float)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putInt(Ljava/lang/Object;JI)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_int<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_int_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putIntVolatile(Ljava/lang/Object;JI)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_int_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Int)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putLong(Ljava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_long_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putLongVolatile(Ljava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_long_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Long)).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putObject(Ljava/lang/Object;JLjava/lang/Object;)V",
    Equal(JAVA_11)
)]
pub async fn put_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_object_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putObjectVolatile(Ljava/lang/Object;JLjava/lang/Object;)V",
    Equal(JAVA_11)
)]
pub async fn put_object_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putReference(Ljava/lang/Object;JLjava/lang/Object;)V",
    GreaterThan(JAVA_11)
)]
pub async fn put_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putReferenceVolatile(Ljava/lang/Object;JLjava/lang/Object;)V",
    GreaterThan(JAVA_11)
)]
pub async fn put_reference_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putShort(Ljava/lang/Object;JS)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_short<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_short_volatile(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putShortVolatile(Ljava/lang/Object;JS)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn put_short_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Short)).await
}
