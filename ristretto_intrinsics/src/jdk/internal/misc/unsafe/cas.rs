use super::{REFERENCE_SIZE, STATIC_FIELD_OFFSET_MASK};
use crate::foreign_memory;
use crate::java::lang::class::get_class_no_init;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::{InternalError, InvalidOperand};
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Compare raw words at byte offsets in native allocations and primitive arrays.
fn exchange_bytes_borrowed<T: Thread + 'static, const N: usize>(
    thread: &T,
    base: Option<BorrowedObject<'_>>,
    offset: i64,
    expected: [u8; N],
    replacement: [u8; N],
) -> Result<Option<[u8; N]>> {
    let Some(obj) = base else {
        return foreign_memory::compare_exchange(
            thread.vm()?.native_memory(),
            offset,
            expected,
            replacement,
        );
    };
    if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        return Ok(None);
    }
    let start = usize::try_from(offset)?;
    obj.compare_exchange_bytes(start, expected, replacement)
        .map_err(|err| InternalError(err.to_string()))
}

fn exchange_int_word_non_static<T: Thread + 'static, const N: usize>(
    thread: &T,
    base: Option<BorrowedObject<'_>>,
    offset: i64,
    (expected, new): (i32, i32),
    encode: impl Fn(i32) -> [u8; N],
    decode: impl Fn([u8; N]) -> i32,
) -> Result<i32> {
    if N == 2 && offset & 3 == 3 {
        return Err(ristretto_types::JavaError::IllegalArgumentException(
            "Update spans the word, not supported".into(),
        )
        .into());
    }
    if let Some(bytes) =
        exchange_bytes_borrowed(thread, base, offset, encode(expected), encode(new))?
    {
        return Ok(decode(bytes));
    }
    if base.is_some() {
        return Err(InternalError(
            "Invalid target for integer atomic exchange".into(),
        ));
    }
    Ok(decode(encode(i32::try_from(offset)?)))
}

fn exchange_int_word_fast<T: Thread + 'static, const N: usize>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
    encode: impl Fn(i32) -> [u8; N],
    decode: impl Fn([u8; N]) -> i32,
    return_bool: bool,
) -> Result<Option<BorrowedReturn>> {
    let [
        _,
        BorrowedValue::Object(base_opt),
        BorrowedValue::Long(offset),
        BorrowedValue::Int(expected),
        BorrowedValue::Int(new),
    ] = *args
    else {
        return Ok(None);
    };
    if base_opt.is_some() && (offset & STATIC_FIELD_OFFSET_MASK != 0) {
        return Ok(None);
    }
    let witness = exchange_int_word_non_static(
        thread.as_ref(),
        base_opt,
        offset,
        (expected, new),
        encode,
        decode,
    )?;
    if return_bool {
        Ok(Some(BorrowedReturn::Int(i32::from(witness == expected))))
    } else {
        Ok(Some(BorrowedReturn::Int(witness)))
    }
}

fn exchange_long_non_static<T: Thread + 'static>(
    thread: &T,
    base: Option<BorrowedObject<'_>>,
    offset: i64,
    expected: i64,
    new: i64,
) -> Result<i64> {
    if let Some(bytes) = exchange_bytes_borrowed(
        thread,
        base,
        offset,
        expected.to_ne_bytes(),
        new.to_ne_bytes(),
    )? {
        Ok(i64::from_ne_bytes(bytes))
    } else if base.is_some() {
        Err(InternalError(
            "Invalid target for long atomic exchange".into(),
        ))
    } else {
        Ok(offset)
    }
}

fn exchange_long_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
    return_bool: bool,
) -> Result<Option<BorrowedReturn>> {
    let [
        _,
        BorrowedValue::Object(base_opt),
        BorrowedValue::Long(offset),
        BorrowedValue::Long(expected),
        BorrowedValue::Long(new),
    ] = *args
    else {
        return Ok(None);
    };
    if base_opt.is_some() && (offset & STATIC_FIELD_OFFSET_MASK != 0) {
        return Ok(None);
    }
    let witness = exchange_long_non_static(thread.as_ref(), base_opt, offset, expected, new)?;
    if return_bool {
        Ok(Some(BorrowedReturn::Int(i32::from(witness == expected))))
    } else {
        Ok(Some(BorrowedReturn::Long(witness)))
    }
}

fn exchange_reference_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
    return_bool: bool,
) -> Result<Option<BorrowedReturn>> {
    let [
        _,
        BorrowedValue::Object(base_opt),
        BorrowedValue::Long(offset),
        BorrowedValue::Object(expected_opt),
        BorrowedValue::Object(replacement_opt),
    ] = *args
    else {
        return Ok(None);
    };
    let Some(base_borrowed) = base_opt else {
        return Err(NullPointerException(None).into());
    };
    if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        return Ok(None);
    }
    let slot = usize::try_from(offset)?;
    let (witness, updated) = base_borrowed.compare_exchange_ref_borrowed(
        slot,
        expected_opt,
        replacement_opt,
        REFERENCE_SIZE,
        !return_bool,
    )?;
    if return_bool {
        Ok(Some(BorrowedReturn::Int(i32::from(updated))))
    } else {
        Ok(Some(witness))
    }
}

// The JDK implements subword exchanges by aligning a byte address down to a word.
// Field offsets in this VM are storage slots. Use hardware atomic CAS on both flat instance
// fields and static field raw atomic cells.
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
    if !base.is_null() && offset & STATIC_FIELD_OFFSET_MASK != 0 {
        let index = usize::try_from(offset & !STATIC_FIELD_OFFSET_MASK)?;
        let class = get_class_no_init(thread, &base).await?;
        let (_field, storage) = class.static_field_value(index)?;
        let witness = storage.compare_exchange_int_masked(expected, new, mask)?;
        return Ok(Some(Value::Int(decode(encode(witness)))));
    }
    let base_borrowed = match &base {
        Value::Object(Some(obj)) => Some(BorrowedObject::from_gc_object(obj)),
        _ => None,
    };
    let witness = exchange_int_word_non_static(
        thread,
        base_borrowed,
        offset,
        (expected, new),
        encode,
        decode,
    )?;
    Ok(Some(Value::Int(witness)))
}

#[expect(clippy::cast_possible_truncation, reason = "Java byte narrowing")]
pub(crate) fn compare_and_exchange_byte_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_int_word_fast(
        thread,
        args,
        |v| (v as i8).to_ne_bytes(),
        |b| i32::from(i8::from_ne_bytes(b)),
        false,
    )
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeByte(Ljava/lang/Object;JBB)B",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = compare_and_exchange_byte_fast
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

#[expect(clippy::cast_possible_truncation, reason = "Java short narrowing")]
pub(crate) fn compare_and_exchange_short_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_int_word_fast(
        thread,
        args,
        |v| (v as i16).to_ne_bytes(),
        |b| i32::from(i16::from_ne_bytes(b)),
        false,
    )
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeShort(Ljava/lang/Object;JSS)S",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = compare_and_exchange_short_fast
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

pub(crate) fn compare_and_exchange_int_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_int_word_fast(thread, args, i32::to_ne_bytes, i32::from_ne_bytes, false)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeInt(Ljava/lang/Object;JII)I",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = compare_and_exchange_int_fast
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

pub(crate) fn compare_and_exchange_long_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_long_fast(thread, args, false)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeLong(Ljava/lang/Object;JJJ)J",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = compare_and_exchange_long_fast
)]
pub async fn compare_and_exchange_long<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new = parameters.pop_long()?;
    let expected = parameters.pop_long()?;
    let offset = parameters.pop_long()?;
    let base = parameters.pop()?;
    let witness = if !base.is_null() && offset & STATIC_FIELD_OFFSET_MASK != 0 {
        let index = usize::try_from(offset & !STATIC_FIELD_OFFSET_MASK)?;
        let class = get_class_no_init(&*thread, &base).await?;
        let (_field, storage) = class.static_field_value(index)?;
        storage.compare_exchange_long(expected, new)?
    } else {
        let base_borrowed = match &base {
            Value::Object(Some(obj)) => Some(BorrowedObject::from_gc_object(obj)),
            _ => None,
        };
        exchange_long_non_static(&*thread, base_borrowed, offset, expected, new)?
    };
    Ok(Some(Value::Long(witness)))
}

pub(crate) fn compare_and_exchange_reference_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_reference_fast(thread, args, false)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeObject(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    Equal(JAVA_11),
    fast_sync = compare_and_exchange_reference_fast
)]
pub async fn compare_and_exchange_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    compare_and_exchange_reference(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndExchangeReference(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThan(JAVA_11),
    fast_sync = compare_and_exchange_reference_fast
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
    let slot = usize::try_from(offset & !STATIC_FIELD_OFFSET_MASK)?;
    if offset & STATIC_FIELD_OFFSET_MASK != 0 {
        let class = get_class_no_init(thread, &base).await?;
        let (field, storage) = class.static_field_value(slot)?;
        let checked = field.checked_value(replacement)?;
        return Ok(storage.compare_exchange(&expected, checked)?);
    }
    let Value::Object(Some(base_obj)) = &base else {
        return Err(NullPointerException(None).into());
    };
    let Value::Object(rep_opt) = &replacement else {
        return Err(InvalidOperand {
            expected: "object".into(),
            actual: replacement.to_string(),
        });
    };
    let exp_opt = if let Value::Object(opt) = &expected {
        opt.as_ref().map(BorrowedObject::from_gc_object)
    } else {
        let mut reference = base_obj.as_reference_mut()?;
        return match &mut reference {
            ristretto_classloader::FlatReferenceMut::Object(object) => {
                let field_slot = object
                    .class()
                    .instance_layout()?
                    .slot_for_byte_offset(slot)
                    .ok_or_else(|| {
                        InternalError(format!("Invalid instance field byte offset {slot}"))
                    })?;
                Ok(object.compare_exchange_ref_slot(field_slot, &expected, replacement)?)
            }
            ristretto_classloader::FlatReferenceMut::Array(array) => array
                .compare_exchange(slot / REFERENCE_SIZE, &expected, replacement)
                .map_err(|_| InternalError("Invalid reference array index".into())),
            _ => Err(InternalError("Invalid reference type".into())),
        };
    };
    let (witness, updated) = BorrowedObject::from_gc_object(base_obj)
        .compare_exchange_ref_borrowed(
            slot,
            exp_opt,
            rep_opt.as_ref().map(BorrowedObject::from_gc_object),
            REFERENCE_SIZE,
            true,
        )?;
    let vm = thread.vm()?;
    let witness_val = witness
        .into_opt_value(vm.garbage_collector())
        .unwrap_or_else(Value::null);
    Ok((witness_val, updated))
}

pub(crate) fn compare_and_set_int_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_int_word_fast(thread, args, i32::to_ne_bytes, i32::from_ne_bytes, true)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetInt(Ljava/lang/Object;JII)Z",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = compare_and_set_int_fast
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

pub(crate) fn compare_and_set_long_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_long_fast(thread, args, true)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetLong(Ljava/lang/Object;JJJ)Z",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = compare_and_set_long_fast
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

pub(crate) fn compare_and_set_reference_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    exchange_reference_fast(thread, args, true)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetObject(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
    Equal(JAVA_11),
    fast_sync = compare_and_set_reference_fast
)]
pub async fn compare_and_set_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    compare_and_set_reference(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.compareAndSetReference(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
    GreaterThan(JAVA_11),
    fast_sync = compare_and_set_reference_fast
)]
pub async fn compare_and_set_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    let (_, updated) = exchange_reference(&*thread, parameters).await?;
    Ok(Some(Value::from(updated)))
}
