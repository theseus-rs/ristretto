use super::{
    REFERENCE_SIZE, STATIC_FIELD_OFFSET_MASK, checked_field_word, read_field_as,
    store_instance_field_word,
};
use crate::foreign_memory;
use crate::java::lang::class::get_class_no_init;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{BaseType, JAVA_11};
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::{InternalError, InvalidOperand};
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Compare raw words at byte offsets in native allocations and primitive arrays.
fn exchange_bytes<T: Thread + 'static, const N: usize>(
    thread: &T,
    base: &Value,
    offset: i64,
    expected: [u8; N],
    replacement: [u8; N],
) -> Result<Option<[u8; N]>> {
    if base.is_null() {
        return foreign_memory::compare_exchange(
            thread.vm()?.native_memory(),
            offset,
            expected,
            replacement,
        );
    }
    if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        return Ok(None);
    }
    let Value::Object(Some(obj)) = base else {
        return Ok(None);
    };
    let start = usize::try_from(offset)?;
    obj.compare_exchange_bytes(start, expected, replacement)
        .map_err(|err| InternalError(err.to_string()))
}

async fn exchange_field_word<T: Thread + 'static>(
    thread: &T,
    base: &Value,
    offset: i64,
    base_type: BaseType,
    update: impl FnOnce(&Value) -> Result<Option<Value>>,
) -> Result<Value> {
    let index = usize::try_from(offset & !STATIC_FIELD_OFFSET_MASK)?;
    if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        let class = get_class_no_init(thread, base).await?;
        let (field, storage) = class.static_field_value(index)?;
        let mut slot = storage
            .write()
            .map_err(|e| ristretto_types::Error::PoisonedLock(e.to_string()))?;
        let old = read_field_as(slot.clone(), Some(base_type));
        if let Some(value) = update(&old)? {
            *slot = checked_field_word(&field, value)?;
        }
        Ok(old)
    } else {
        let mut object = base.as_object_mut()?;
        let old = read_field_as(object.value_at_slot(index)?, Some(base_type));
        if let Some(value) = update(&old)? {
            store_instance_field_word(&mut object, index, value)?;
        }
        Ok(old)
    }
}

// The JDK implements subword exchanges by aligning a byte address down to a word.
// Field offsets in this VM are storage slots. Use hardware atomic CAS on flat instance
// fields and static lock synchronization on static fields.
async fn exchange_int_word<T: Thread + 'static, const N: usize>(
    thread: &T,
    mut parameters: Parameters,
    encode: impl Fn(i32) -> [u8; N],
    decode: impl Fn([u8; N]) -> i32,
    mask: i32,
) -> Result<Option<Value>> {
    let new = parameters.pop_int()?;
    let expected = parameters.pop_int()?;
    let offset = parameters.pop_long()?;
    let base = parameters.pop()?;
    if N == 2 && offset & 3 == 3 && (base.is_null() || base.as_object_ref().is_err()) {
        return Err(ristretto_types::JavaError::IllegalArgumentException(
            "Update spans the word, not supported".into(),
        )
        .into());
    }
    if let Some(bytes) = exchange_bytes(thread, &base, offset, encode(expected), encode(new))? {
        return Ok(Some(Value::Int(decode(bytes))));
    }
    let witness = if base.is_null() {
        i32::try_from(offset)?
    } else if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        exchange_field_word(thread, &base, offset, BaseType::Int, |old| {
            let old = old.as_i32()?;
            if (old & mask) == (expected & mask) {
                Ok(Some(Value::Int((old & !mask) | (new & mask))))
            } else {
                Ok(None)
            }
        })
        .await?
        .as_i32()?
    } else {
        let index = usize::try_from(offset)?;
        let object = base.as_object_ref()?;
        object.compare_exchange_int_slot(index, expected, new, mask)?
    };
    Ok(Some(Value::Int(decode(encode(witness)))))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeByte(Ljava/lang/Object;JBB)B",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::cast_possible_truncation, reason = "Java byte narrowing")]
pub async fn compare_and_exchange_byte<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    exchange_int_word(
        &*thread,
        parameters,
        |v| (v as i8).to_ne_bytes(),
        |b| i32::from(i8::from_ne_bytes(b)),
        0xff,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeShort(Ljava/lang/Object;JSS)S",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::cast_possible_truncation, reason = "Java short narrowing")]
pub async fn compare_and_exchange_short<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    exchange_int_word(
        &*thread,
        parameters,
        |v| (v as i16).to_ne_bytes(),
        |b| i32::from(i16::from_ne_bytes(b)),
        0xffff,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeInt(Ljava/lang/Object;JII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_exchange_int<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    exchange_int_word(
        &*thread,
        parameters,
        i32::to_ne_bytes,
        i32::from_ne_bytes,
        -1,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeLong(Ljava/lang/Object;JJJ)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_exchange_long<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new = parameters.pop_long()?;
    let expected = parameters.pop_long()?;
    let offset = parameters.pop_long()?;
    let base = parameters.pop()?;
    let witness = if let Some(bytes) = exchange_bytes(
        &*thread,
        &base,
        offset,
        expected.to_ne_bytes(),
        new.to_ne_bytes(),
    )? {
        i64::from_ne_bytes(bytes)
    } else if base.is_null() {
        // Match Unsafe reads of an unallocated address.
        offset
    } else if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        exchange_field_word(&*thread, &base, offset, BaseType::Long, |old| {
            if old.as_i64()? == expected {
                Ok(Some(Value::Long(new)))
            } else {
                Ok(None)
            }
        })
        .await?
        .as_i64()?
    } else {
        let index = usize::try_from(offset)?;
        let object = base.as_object_ref()?;
        object.compare_exchange_long_slot(index, expected, new)?
    };
    Ok(Some(Value::Long(witness)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeObject(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    Equal(JAVA_11)
)]
pub async fn compare_and_exchange_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    compare_and_exchange_reference(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeReference(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThan(JAVA_11)
)]
pub async fn compare_and_exchange_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    let (witness, _) = exchange_reference(&*thread, parameters).await?;
    Ok(Some(witness))
}

async fn exchange_reference<T: Thread + 'static>(
    thread: &T,
    mut parameters: Parameters,
) -> Result<(Value, bool)> {
    let replacement = parameters.pop()?;
    let expected = parameters.pop()?;
    let offset = parameters.pop_long()?;
    let base = parameters.pop()?;
    if base.is_null() {
        return Err(NullPointerException(None).into());
    }
    let matches = |old: &Value| match (old, &expected) {
        (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
        (Value::Object(None), Value::Object(None)) => true,
        _ => false,
    };
    let slot = usize::try_from(offset & !STATIC_FIELD_OFFSET_MASK)?;
    if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        let class = get_class_no_init(thread, &base).await?;
        let (field, storage) = class.static_field_value(slot)?;
        let mut storage = storage
            .write()
            .map_err(|e| ristretto_types::Error::PoisonedLock(e.to_string()))?;
        let old = storage.clone();
        let equal = matches(&old);
        if equal {
            *storage = field.checked_value(replacement)?;
        }
        return Ok((old, equal));
    }
    let mut reference = base.as_reference_mut()?;
    match &mut *reference {
        FlatReferenceMut::Object(object) => {
            Ok(object.compare_exchange_ref_slot(slot, &expected, replacement)?)
        }
        FlatReferenceMut::Array(array) => {
            if !matches!(replacement, Value::Object(_)) {
                return Err(InvalidOperand {
                    expected: "object".into(),
                    actual: replacement.to_string(),
                });
            }
            array
                .compare_exchange(slot / REFERENCE_SIZE, &expected, replacement)
                .map_err(|_| InternalError("Invalid reference array index".into()))
        }
        _ => Err(InternalError("Invalid reference type".into())),
    }
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetInt(Ljava/lang/Object;JII)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_set_int<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new = parameters.pop_int()?;
    let expected = parameters.peek()?.as_i32()?;
    parameters.push_int(new);
    let old = compare_and_exchange_int(thread, parameters).await?;
    Ok(Some(Value::from(old == Some(Value::Int(expected)))))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetLong(Ljava/lang/Object;JJJ)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_set_long<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new = parameters.pop_long()?;
    let expected = parameters.peek()?.as_i64()?;
    parameters.push_long(new);
    let old = compare_and_exchange_long(thread, parameters).await?;
    Ok(Some(Value::from(old == Some(Value::Long(expected)))))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetObject(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
    Equal(JAVA_11)
)]
pub async fn compare_and_set_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    compare_and_set_reference(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetReference(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
    GreaterThan(JAVA_11)
)]
pub async fn compare_and_set_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    let (_, updated) = exchange_reference(&*thread, parameters).await?;
    Ok(Some(Value::from(updated)))
}
