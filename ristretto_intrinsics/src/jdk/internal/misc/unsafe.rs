use crate::bounds;
use crate::foreign_memory;
use crate::java::lang::class::{get_class, get_class_no_init};
use crate::java::lang::classloader::{
    class_object_from_bytes, defining_class_loader, set_defining_class_loader,
};
use crate::java::lang::reflect::field::reflected_field;
use crate::java::lang::thread::{ThreadState, set_thread_status};
use ahash::AHashMap;
use ristretto_classfile::ClassFile;
use ristretto_classfile::VersionSpecification::{Between, Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{
    BaseType, Constant, FieldAccessFlags, FieldType, JAVA_11, JAVA_17, JavaString,
};
use ristretto_classloader::{
    Class, Field, FlatObjectView, FlatReference, FlatReferenceMut, GcObject, Object, Value,
};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::{InternalError, InvalidOperand};
use ristretto_types::JavaError::{
    ArrayIndexOutOfBoundsException, ClassFormatError, NullPointerException, OutOfMemoryError,
};
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use tracing::{debug, error};
use zerocopy::transmute_ref;

pub(crate) const BOOLEAN_SIZE: usize = 1;
pub(crate) const BYTE_SIZE: usize = 1;
pub(crate) const CHAR_SIZE: usize = 2;
pub(crate) const SHORT_SIZE: usize = 2;
pub(crate) const INT_SIZE: usize = 4;
pub(crate) const LONG_SIZE: usize = 8;
pub(crate) const FLOAT_SIZE: usize = 4;
pub(crate) const DOUBLE_SIZE: usize = 8;
pub(crate) const STATIC_FIELD_OFFSET_MASK: i64 = 1 << 62;

/// The size of a pointer in bytes
#[cfg(target_pointer_width = "64")]
pub(crate) const REFERENCE_SIZE: usize = 8;
#[cfg(target_pointer_width = "32")]
pub(crate) const REFERENCE_SIZE: usize = 4;

#[intrinsic_method("jdk/internal/misc/Unsafe.addressSize0()I", Equal(JAVA_11))]
pub fn address_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let pointer_size = i32::try_from(REFERENCE_SIZE)?;
    Ok(Some(Value::Int(pointer_size)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.allocateInstance(Ljava/lang/Class;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn allocate_instance<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    let class = get_class(&thread, &class_object).await?;
    let object = Object::new_in_async(thread.vm()?.garbage_collector(), class).await?;
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    Ok(Some(Value::try_from_object_async(collector, object).await?))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.allocateMemory0(J)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn allocate_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes = parameters.pop_long()?;
    if bytes < 0 {
        return Err(
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Invalid memory allocation size: {bytes}"
            ))
            .into(),
        );
    }
    if bytes == 0 {
        return Ok(Some(Value::Long(0)));
    }
    let size = usize::try_from(bytes)
        .map_err(|_| OutOfMemoryError(format!("Unable to allocate {bytes} bytes")))?;
    let vm = thread.vm()?;
    let address = vm
        .native_memory()
        .allocate(size)
        .ok_or_else(|| OutOfMemoryError(format!("Unable to allocate {bytes} bytes")))?;
    Ok(Some(Value::Long(address)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.arrayBaseOffset0(Ljava/lang/Class;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn array_base_offset_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.arrayIndexScale0(Ljava/lang/Class;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn array_index_scale_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class(&thread, &object).await?;
    let class_name = class.name();
    let scale = match class_name {
        "[Z" => BOOLEAN_SIZE, // boolean
        "[B" => BYTE_SIZE,    // byte
        "[C" => CHAR_SIZE,    // char (Java is 2 bytes)
        "[S" => SHORT_SIZE,   // short
        "[I" => INT_SIZE,     // int
        "[F" => FLOAT_SIZE,   // float
        "[J" => LONG_SIZE,    // long
        "[D" => DOUBLE_SIZE,  // double
        _ if class_name.starts_with("[L") || class_name.starts_with("[[") => REFERENCE_SIZE,
        _ => {
            return Err(InternalError(
                ["Unknown array class type '", class_name, "'"].concat(),
            ));
        }
    };
    Ok(Some(Value::Int(i32::try_from(scale)?)))
}

/// Compare raw words at byte offsets in native allocations and primitive arrays.
fn exchange_bytes<T: Thread + 'static, const N: usize>(
    thread: &T,
    base: &Value,
    offset: i64,
    expected: [u8; N],
    replacement: [u8; N],
) -> Result<Option<[u8; N]>> {
    if base.is_null() {
        return Ok(foreign_memory::compare_exchange(
            thread.vm()?.native_memory(),
            offset,
            expected,
            replacement,
        ));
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

// A floating-point field and the integer word used by Unsafe must have identical bits,
// including NaN payloads and the sign of zero.
fn reinterpret_field_word(value: Value, base_type: BaseType) -> Value {
    match (value, base_type) {
        (Value::Float(x), BaseType::Int) => Value::Int(i32::from_ne_bytes(x.to_ne_bytes())),
        (Value::Int(x), BaseType::Float) => Value::Float(f32::from_ne_bytes(x.to_ne_bytes())),
        (Value::Double(x), BaseType::Long) => Value::Long(i64::from_ne_bytes(x.to_ne_bytes())),
        (Value::Long(x), BaseType::Double) => Value::Double(f64::from_ne_bytes(x.to_ne_bytes())),
        (value, _) => value,
    }
}

fn checked_field_word(field: &Field, value: Value) -> Result<Value> {
    let value = match field.field_type() {
        FieldType::Base(ty) => reinterpret_field_word(value, *ty),
        _ => value,
    };
    Ok(field.checked_value(value)?)
}

fn store_instance_field_word(
    object: &mut FlatObjectView<'_>,
    slot: usize,
    value: Value,
) -> Result<()> {
    let layout = object.class().object_field_layout()?;
    let field = layout
        .get(slot)
        .ok_or_else(|| InternalError(format!("Invalid field slot {slot}")))?;
    let value = checked_field_word(field, value)?;
    drop(layout);
    Ok(object.set_value_at_slot(slot, value)?)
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
            Ok(((old & mask) == (expected & mask))
                .then_some(Value::Int((old & !mask) | (new & mask))))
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
            Ok((old.as_i64()? == expected).then_some(Value::Long(new)))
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

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.copyMemory0(Ljava/lang/Object;JLjava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn copy_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes = usize::try_from(parameters.pop_long()?)?;
    let destination_offset = parameters.pop_long()?;
    let mut destination = parameters.pop()?;
    let source_offset = parameters.pop_long()?;
    let source = parameters.pop()?;

    if bytes == 0 {
        return Ok(None);
    }

    let src_is_null = source.is_null();
    let dst_is_null = destination.is_null();

    let vm = thread.vm()?;
    let native_mem = vm.native_memory();

    match (src_is_null, dst_is_null) {
        (true, true) => {
            // native-to-native
            let data = foreign_memory::read_bytes(native_mem, source_offset, bytes);
            foreign_memory::write_bytes(native_mem, destination_offset, &data);
        }
        (false, true) => {
            // array-to-native
            let Value::Object(Some(src_ref)) = &source else {
                return Ok(None);
            };
            let guard = src_ref.as_reference()?;
            if let Some(src_bytes) = guard.as_bytes() {
                let src_off = usize::try_from(source_offset)?;
                let copy_len = bytes.min(src_bytes.len().saturating_sub(src_off));
                if copy_len > 0 {
                    let source_bytes =
                        bounds::range(src_bytes, src_off..src_off + copy_len, "copyMemory0")?;
                    foreign_memory::write_bytes(native_mem, destination_offset, source_bytes);
                }
            }
        }
        (true, false) => {
            // native-to-array
            let Value::Object(Some(dst_ref)) = &destination else {
                return Ok(None);
            };
            let data = foreign_memory::read_bytes(native_mem, source_offset, bytes);
            let mut guard = dst_ref.as_reference_mut()?;
            if let Some(dst_bytes) = guard.as_bytes_mut() {
                let dst_off = usize::try_from(destination_offset)?;
                let copy_len = bytes.min(dst_bytes.len().saturating_sub(dst_off));
                if copy_len > 0 {
                    let destination_bytes =
                        bounds::range_mut(dst_bytes, dst_off..dst_off + copy_len, "copyMemory0")?;
                    let source_bytes = bounds::range_to(&data, ..copy_len, "copyMemory0")?;
                    destination_bytes.copy_from_slice(source_bytes);
                }
            }
        }
        (false, false) => {
            // array-to-array
            let (Value::Object(Some(dst_ref)), Value::Object(Some(src_ref))) =
                (&mut destination, &source)
            else {
                return Ok(None);
            };

            let data = {
                let guard = src_ref.as_reference()?;
                let Some(src_bytes) = guard.as_bytes() else {
                    return Ok(None);
                };
                let src_off = usize::try_from(source_offset)?;
                let copy_len = bytes.min(src_bytes.len().saturating_sub(src_off));
                let source_bytes =
                    bounds::range(src_bytes, src_off..src_off + copy_len, "copyMemory0")?;
                source_bytes.to_vec()
            };

            if data.is_empty() {
                return Ok(None);
            }

            let mut guard = dst_ref.as_reference_mut()?;
            if let Some(dst_bytes) = guard.as_bytes_mut() {
                let dst_off = usize::try_from(destination_offset)?;
                let copy_len = data.len().min(dst_bytes.len().saturating_sub(dst_off));
                if copy_len > 0 {
                    let destination_bytes =
                        bounds::range_mut(dst_bytes, dst_off..dst_off + copy_len, "copyMemory0")?;
                    let source_bytes = bounds::range_to(&data, ..copy_len, "copyMemory0")?;
                    destination_bytes.copy_from_slice(source_bytes);
                }
            }
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.copySwapMemory0(Ljava/lang/Object;JLjava/lang/Object;JJJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn copy_swap_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let element_size = parameters.pop_long()?;
    let bytes = parameters.pop_long()?;
    let dest_offset_raw = parameters.pop_long()?;
    let dest = parameters.pop()?;
    let src_offset_raw = parameters.pop_long()?;
    let src = parameters.pop()?;

    let element_size = usize::try_from(element_size)?;
    let bytes = usize::try_from(bytes)?;

    // Validate element size (must be 2, 4, or 8)
    if element_size != 2 && element_size != 4 && element_size != 8 {
        return Err(
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Invalid element size: {element_size}"
            ))
            .into(),
        );
    }

    if bytes == 0 {
        return Ok(None);
    }

    let vm = thread.vm()?;
    let native_mem = vm.native_memory();

    // Read source bytes (supporting both null-base native memory and heap primitive arrays)
    let src_slice_owned: Vec<u8> = if src.is_null() {
        foreign_memory::read_bytes(native_mem, src_offset_raw, bytes)
    } else {
        let src_offset = usize::try_from(src_offset_raw)?;
        let src_ref = src.as_reference()?;
        let Some(src_bytes) = src_ref.as_bytes() else {
            return Err(InternalError(
                "copySwapMemory0: Invalid source type".to_string(),
            ));
        };
        let Some(src_end) = src_offset.checked_add(bytes) else {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(src_offset)?,
                length: src_bytes.len(),
            }
            .into());
        };
        if src_end > src_bytes.len() {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(src_end)?,
                length: src_bytes.len(),
            }
            .into());
        }
        bounds::range(src_bytes, src_offset..src_end, "copySwapMemory0")?.to_vec()
    };

    // Swap bytes according to element size
    let mut swapped = Vec::with_capacity(bytes);
    for chunk in src_slice_owned.chunks(element_size) {
        swapped.extend(chunk.iter().rev());
    }

    // Write to destination (supporting both null-base native memory and heap primitive arrays)
    if dest.is_null() {
        foreign_memory::write_bytes(native_mem, dest_offset_raw, &swapped);
        return Ok(None);
    }

    let dest_offset = usize::try_from(dest_offset_raw)?;
    let mut dest_ref = dest.as_reference_mut()?;
    let Some(dest_slice) = dest_ref.as_bytes_mut() else {
        return Err(InternalError(
            "copySwapMemory0: Invalid destination type".to_string(),
        ));
    };

    let Some(dest_end) = dest_offset.checked_add(bytes) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(dest_offset)?,
            length: dest_slice.len(),
        }
        .into());
    };
    if dest_end > dest_slice.len() {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(dest_end)?,
            length: dest_slice.len(),
        }
        .into());
    }
    let dest_slice = bounds::range_mut(dest_slice, dest_offset..dest_end, "copySwapMemory0")?;
    dest_slice.copy_from_slice(&swapped);

    Ok(None)
}

async fn apply_constant_pool_patches<T: Thread + 'static>(
    thread: &Arc<T>,
    class_file: &mut ClassFile<'static>,
    cp_patches: &Value,
) -> Result<AHashMap<u16, Value>> {
    let mut live_patches = AHashMap::new();
    if cp_patches.is_null() {
        return Ok(live_patches);
    }

    let (_, patches) = cp_patches.as_class_vec_ref()?;

    for (index, patch) in patches.into_iter().enumerate() {
        if index == 0 || patch.is_null() {
            continue;
        }
        let cp_index = u16::try_from(index).map_err(|_| {
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Constant pool patch index out of range: {index}"
            ))
        })?;
        let Some(existing) = class_file.constant_pool.get(cp_index).cloned() else {
            return Err(
                ristretto_types::JavaError::IllegalArgumentException(format!(
                    "Constant pool patch index out of bounds: {cp_index}"
                ))
                .into(),
            );
        };

        match existing {
            Constant::Utf8(_) => {
                let text = patch.as_string()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Utf8(JavaString::from(text).into()))?;
            }
            Constant::Integer(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_i32()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Integer(value))?;
            }
            Constant::Float(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_f32()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Float(value))?;
            }
            Constant::Long(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_i64()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Long(value))?;
            }
            Constant::Double(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_f64()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Double(value))?;
            }
            Constant::Class(_) => {
                let patch_class_name = patch.as_object_ref()?.class().name().to_string();
                if patch_class_name == "java/lang/String" {
                    let target_name = patch.as_string()?.replace('.', "/");
                    let utf8_index = class_file.constant_pool.add_utf8(target_name)?;
                    class_file
                        .constant_pool
                        .set(cp_index, Constant::Class(utf8_index))?;
                } else if patch_class_name == "java/lang/Class" {
                    let target_class = get_class_no_init(thread, &patch).await?;
                    let utf8_index = class_file.constant_pool.add_utf8(target_class.name())?;
                    class_file
                        .constant_pool
                        .set(cp_index, Constant::Class(utf8_index))?;
                    live_patches.insert(cp_index, patch);
                } else {
                    return Err(
                        ristretto_types::JavaError::IllegalArgumentException(format!(
                            "Unsupported Class CP patch type: {patch_class_name}"
                        ))
                        .into(),
                    );
                }
            }
            Constant::String(_) => {
                // Preserve the Constant::String slot so `ldc` routes through
                // `resolve_reference_constant` and returns the live patched object.
                live_patches.insert(cp_index, patch);
            }
            other => {
                return Err(
                    ristretto_types::JavaError::IllegalArgumentException(format!(
                        "Unsupported constant pool patch target at index {cp_index}: {other:?}"
                    ))
                    .into(),
                );
            }
        }
    }

    Ok(live_patches)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.defineAnonymousClass0(Ljava/lang/Class;[B[Ljava/lang/Object;)Ljava/lang/Class;",
    Equal(JAVA_11)
)]
pub async fn define_anonymous_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cp_patches = parameters.pop()?;
    let bytes = parameters.pop()?;
    let host_class_object = parameters.pop()?;

    if host_class_object.is_null() {
        return Err(NullPointerException(Some("host class is null".to_string())).into());
    }
    if bytes.is_null() {
        return Err(NullPointerException(Some("class bytes array is null".to_string())).into());
    }

    let host_class = get_class(&thread, &host_class_object).await?;
    let host_class_loader = host_class_object.as_object_ref()?.value("classLoader")?;

    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };

    let mut class_file = match ClassFile::from_bytes(&bytes) {
        Ok(class_file) => class_file,
        Err(error) => {
            error!("ClassFormatError in defineAnonymousClass0: {error}");
            return Err(ClassFormatError(error.to_string()).into());
        }
    };
    let live_patches = apply_constant_pool_patches(&thread, &mut class_file, &cp_patches).await?;
    debug!(
        "Defined anonymous class name: {class_name:?}",
        class_name = class_file.class_name()
    );

    let class_loader = host_class.class_loader()?;
    let vm = thread.vm()?;
    let jfr_is_event_subclass = if class_file.super_class != 0
        && let Ok(super_name) = class_file
            .constant_pool
            .try_get_class(class_file.super_class)
    {
        let super_str = super_name.to_str_lossy();
        if ristretto_classloader::jfr::is_jfr_event_base(&super_str) {
            true
        } else if ristretto_classloader::jfr::is_definitely_not_jfr_event_superclass(&super_str) {
            false
        } else if let Some(loader) = &class_loader {
            loader.is_jfr_event_superclass(&super_str).await
        } else {
            false
        }
    } else {
        false
    };
    let jfr_prep = if jfr_is_event_subclass {
        ristretto_classloader::jfr::prepare_jfr_class_file(
            &mut class_file,
            vm.java_class_file_version().major(),
            true,
        )?
    } else {
        ristretto_classloader::jfr::JfrPreparation::default()
    };
    let class_loader_weak = class_loader.clone().map(|cl| Arc::downgrade(&cl));
    let suffix = vm.next_hidden_class_suffix()?;
    let class = match Class::from_anonymous(class_loader_weak, class_file, suffix) {
        Ok(class) => class,
        Err(error) => {
            error!("Class::from_anonymous failed in defineAnonymousClass0: {error:?}");
            return Err(InternalError(format!(
                "Class::from_anonymous failed: {error}"
            )));
        }
    };
    class.apply_jfr_preparation(&jfr_prep);
    if !live_patches.is_empty() {
        class.set_constant_pool_patches(live_patches)?;
    }

    // An anonymous class inherits the runtime package, module, protection domain, class loader,
    // and nest host of its host class.
    class.set_module_name(host_class.module_name()?)?;
    let host_protection_domain = crate::java::lang::class::get_protection_domain_0(
        thread.clone(),
        Parameters::new(vec![host_class_object.clone()]),
    )
    .await?
    .filter(|value| !value.is_null());
    class.set_protection_domain(host_protection_domain)?;
    let host = ristretto_types::method_resolution::nest_host(&*thread, &host_class).await?;
    class.set_dynamic_nest_host(host)?;

    // Register the class with the defining loader so internal resolution succeeds without colliding
    // with other anonymous classes defined from identical bytecode.
    if let Some(loader) = class_loader {
        loader.register(class.clone()).await?;
    } else {
        thread.register_class(class.clone()).await?;
    }

    let class_object = class.to_object(&thread).await?;
    set_defining_class_loader(&class_object, &host_class_loader)?;
    Ok(Some(class_object))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.defineClass0(Ljava/lang/String;[BIILjava/lang/ClassLoader;Ljava/security/ProtectionDomain;)Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn define_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let protection_domain = parameters.pop()?;
    let class_loader = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let name = parameters.pop()?;

    if bytes.is_null() {
        return Err(NullPointerException(Some("class bytes array is null".to_string())).into());
    }

    let expected_name = if name.is_null() {
        None
    } else {
        Some(name.as_string()?)
    };

    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };

    let defining_loader = defining_class_loader(&thread, &class_loader).await?;
    let class_object = class_object_from_bytes(
        &thread,
        expected_name,
        None,
        &bytes,
        offset,
        length,
        defining_loader,
        protection_domain,
        false,
    )
    .await?;
    set_defining_class_loader(&class_object, &class_loader)?;
    Ok(Some(class_object))
}

#[cfg(any())]
#[intrinsic_method(
    "jdk/internal/misc/Unsafe.defineHiddenClass(Ljava/lang/String;[BIILjava/lang/ClassLoader;Ljava/security/ProtectionDomain;ZILjava/lang/Object;)Ljava/lang/Class;",
    Any
)]
pub async fn define_hidden_class<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _class_data = parameters.pop()?;
    let _flags = parameters.pop_int()?;
    let _initialize = parameters.pop_bool()?;
    let _protection_domain = parameters.pop()?;
    let class_loader = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let _name = parameters.pop()?;
    let _unsafe = parameters.pop()?;

    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let offset = usize::try_from(offset)?;
    let length = usize::try_from(length)?;

    let class_file = ClassFile::from_bytes(&bytes[offset..offset + length])
        .map_err(|e| ClassFormatError(e.to_string()))?;

    // Generate a unique suffix for the hidden class name
    let vm = thread.vm()?;
    let suffix = vm.next_hidden_class_suffix()?;
    let class = Class::from_hidden(None, class_file, suffix)?;

    // Register the hidden class so it can be found later
    thread.register_class(class.clone()).await?;

    let class_object = class.to_object(&thread).await?;

    if !class_loader.is_null() {
        let mut object = class_object.as_object_mut()?;
        object.set_value("classLoader", class_loader)?;
    }

    Ok(Some(class_object))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.ensureClassInitialized0(Ljava/lang/Class;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn ensure_class_initialized_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    // Initialize the definition represented by this mirror, preserving its defining loader.
    get_class(&*thread, &class_object).await?;

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.freeMemory0(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn free_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    if address != 0 {
        let vm = thread.vm()?;
        vm.native_memory().free(address);
    }
    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.fullFence()V", GreaterThanOrEqual(JAVA_11))]
pub fn full_fence<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    Ok(None)
}

// A field is a slot, but Unsafe selects the width and signedness of its load independently
// of the field declaration (for example getShortVolatile on a char field).
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn read_field_as(value: Value, base_type: Option<BaseType>) -> Value {
    match (value, base_type) {
        (Value::Int(n), Some(BaseType::Boolean)) => Value::from(n != 0),
        (Value::Int(n), Some(BaseType::Byte)) => Value::from(n as i8),
        (Value::Int(n), Some(BaseType::Short)) => Value::from(n as i16),
        (Value::Int(n), Some(BaseType::Char)) => Value::from(n as u16),
        (Value::Object(None), Some(BaseType::Long)) => Value::Long(0),
        (Value::Object(None), Some(BaseType::Float)) => Value::Float(0.0),
        (Value::Object(None), Some(BaseType::Double)) => Value::Double(0.0),
        (Value::Object(None), Some(_)) => Value::Int(0),
        (value, Some(ty)) => reinterpret_field_word(value, ty),
        (value, None) => value,
    }
}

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
                foreign_memory::read_i8(native_mem, offset_long).map(|v| Value::Int(i32::from(v)))
            }
            BaseType::Char => foreign_memory::read_i16(native_mem, offset_long).map(|v| {
                #[expect(clippy::cast_sign_loss)]
                Value::Int(i32::from(v as u16))
            }),
            BaseType::Short => {
                foreign_memory::read_i16(native_mem, offset_long).map(|v| Value::Int(i32::from(v)))
            }
            BaseType::Int => foreign_memory::read_i32(native_mem, offset_long).map(Value::Int),
            BaseType::Long => foreign_memory::read_i64(native_mem, offset_long).map(Value::Long),
            BaseType::Float => foreign_memory::read_f32(native_mem, offset_long).map(Value::Float),
            BaseType::Double => {
                foreign_memory::read_f64(native_mem, offset_long).map(Value::Double)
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
                foreign_memory::write_i8(native_mem, offset_long, *v as i8);
            }
            (Some(BaseType::Short | BaseType::Char), Value::Int(v)) => {
                foreign_memory::write_i16(native_mem, offset_long, *v as i16);
            }
            (Some(BaseType::Int), Value::Int(v)) => {
                foreign_memory::write_i32(native_mem, offset_long, *v);
            }
            (Some(BaseType::Long), Value::Long(v)) => {
                foreign_memory::write_i64(native_mem, offset_long, *v);
            }
            (Some(BaseType::Float), Value::Float(v)) => {
                foreign_memory::write_f32(native_mem, offset_long, *v);
            }
            (Some(BaseType::Double), Value::Double(v)) => {
                foreign_memory::write_f64(native_mem, offset_long, *v);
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
    "jdk/internal/misc/Unsafe.getLoadAverage0([DI)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_load_average_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nelems = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Ok(Some(Value::Int(-1)));
    };

    #[cfg(not(target_family = "wasm"))]
    let averages = {
        let Ok(load_avg) = sysinfo::System::load_average() else {
            return Ok(Some(Value::Int(-1)));
        };
        [load_avg.one, load_avg.five, load_avg.fifteen]
    };
    #[cfg(target_family = "wasm")]
    let averages: [f64; 3] = [0.0, 0.0, 0.0];

    let mut guard = reference.as_reference_mut()?;
    let FlatReferenceMut::DoubleArray(array) = &mut guard else {
        return Ok(Some(Value::Int(-1)));
    };

    if nelems < 0 {
        return Ok(Some(Value::Int(0)));
    }
    let nelems = usize::try_from(nelems)?;
    let count = std::cmp::min(nelems, std::cmp::min(3, array.len()));
    for (slot, average) in array.iter_mut().zip(averages.iter()).take(count) {
        *slot = *average;
    }

    Ok(Some(Value::Int(i32::try_from(count)?)))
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
    "jdk/internal/misc/Unsafe.getUncompressedObject(J)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_uncompressed_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    if address == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let candidate = if vm.native_memory().contains(address) {
        vm.native_memory()
            .read_i64(address)
            .and_then(|raw_oop| usize::try_from(raw_oop.cast_unsigned()).ok())
    } else {
        usize::try_from(address.cast_unsigned()).ok()
    };
    let object = candidate.and_then(|addr| GcObject::try_from_raw_address(gc, addr));
    Ok(Some(Value::Object(object)))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.isBigEndian0()Z", Equal(JAVA_11))]
pub fn is_big_endian_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let big_endian = cfg!(target_endian = "big");
    Ok(Some(Value::from(big_endian)))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.loadFence()V", Between(JAVA_11, JAVA_17))]
pub fn load_fence<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.objectFieldOffset0(Ljava/lang/reflect/Field;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn object_field_offset_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field = parameters.pop()?;
    let (class, field) = reflected_field(&*thread, &field).await?;
    if field.access_flags().contains(FieldAccessFlags::STATIC) {
        return Err(ristretto_types::JavaError::IllegalArgumentException(
            "Expected an instance field".into(),
        )
        .into());
    }
    let offset = i64::try_from(class.field_storage_slot(&field)?)?;
    Ok(Some(Value::Long(offset)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.objectFieldOffset1(Ljava/lang/Class;Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn object_field_offset_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field_name = parameters.pop()?.as_string()?;
    let class_object = parameters.pop()?;
    let class = get_class_no_init(&*thread, &class_object).await?;
    let offset = class.object_field_offset(&field_name)?;
    let offset = i64::try_from(offset)?;
    Ok(Some(Value::Long(offset)))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.pageSize()I", Equal(JAVA_11))]
pub fn page_size<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let page_size;

    #[cfg(target_os = "macos")]
    {
        page_size = 16_384;
    }

    #[cfg(not(target_os = "macos"))]
    {
        // The page size is typically 4096 bytes on most systems.
        page_size = 4_096;
    }

    Ok(Some(Value::Int(page_size)))
}

struct ParkGuard<'a> {
    carrier: Value,
    metrics: &'a ristretto_types::ThreadMetrics,
    track_time: bool,
    started_at: Option<std::time::Instant>,
}

impl Drop for ParkGuard<'_> {
    fn drop(&mut self) {
        let _ = set_thread_status(&self.carrier, ThreadState::RUNNABLE);
        let elapsed_ns = self.started_at.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        self.metrics.record_waited(elapsed_ns, self.track_time);
    }
}

#[intrinsic_method("jdk/internal/misc/Unsafe.park(ZJ)V", GreaterThanOrEqual(JAVA_11))]
pub async fn park<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let raw_time = parameters.pop_long()?;
    let is_absolute = parameters.pop_bool()?;
    if raw_time < 0 {
        return Ok(None);
    }
    let time = u64::try_from(raw_time)?;
    let carrier_object = thread.carrier_object().await;
    let track_time = thread.vm().is_ok_and(|vm| {
        vm.metrics()
            .thread_contention_monitoring_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    });
    let state = if time == 0 {
        ThreadState::WAITING
    } else {
        ThreadState::TIMED_WAITING
    };
    let _ = set_thread_status(&carrier_object, state);
    let _guard = ParkGuard {
        carrier: carrier_object,
        metrics: thread.metrics(),
        track_time,
        started_at: if track_time {
            ristretto_types::metrics::monotonic_now()
        } else {
            None
        },
    };
    thread.park(is_absolute, time).await?;
    Ok(None)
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

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.reallocateMemory0(JJ)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn reallocate_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes = parameters.pop_long()?;
    let address = parameters.pop_long()?;

    if bytes < 0 {
        return Err(
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Invalid memory reallocation size: {bytes}"
            ))
            .into(),
        );
    }

    let size = usize::try_from(bytes)
        .map_err(|_| OutOfMemoryError(format!("Unable to reallocate {bytes} bytes")))?;
    let vm = thread.vm()?;
    let new_address = vm
        .native_memory()
        .reallocate(address, size)
        .ok_or_else(|| OutOfMemoryError(format!("Unable to reallocate {bytes} bytes")))?;
    Ok(Some(Value::Long(new_address)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.registerNatives()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn register_natives<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if vm.java_major_version() >= JAVA_17.java() {
        let class = thread.class("jdk.internal.misc.UnsafeConstants").await?;
        let address_size = i32::try_from(REFERENCE_SIZE)?;
        class.set_static_value("ADDRESS_SIZE0", Value::Int(address_size))?;
        let big_endian = cfg!(target_endian = "big");
        class.set_static_value("BIG_ENDIAN", Value::from(big_endian))?;
        let unaligned = cfg!(any(target_arch = "x86", target_arch = "x86_64"));
        class.set_static_value("UNALIGNED_ACCESS", Value::from(unaligned))?;
        class.set_static_value("PAGE_SIZE", Value::Int(4096))?;
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.setMemory0(Ljava/lang/Object;JJB)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let value = parameters.pop_int()? as u8;
    let bytes = parameters.pop_long()?;
    let offset = parameters.pop_long()?;
    let object = parameters.pop()?;

    let bytes = usize::try_from(bytes)?;
    if bytes == 0 {
        return Ok(None);
    }

    if object.is_null() {
        // Null base means native memory
        let vm = thread.vm()?;
        foreign_memory::set_bytes(vm.native_memory(), offset, bytes, value);
        return Ok(None);
    }

    let offset = usize::try_from(offset)?;

    let mut reference = object.as_reference_mut()?;
    let Some(slice) = reference.as_bytes_mut() else {
        return Err(InternalError("setMemory0: Invalid object type".to_string()));
    };

    let Some(end) = offset.checked_add(bytes) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(offset)?,
            length: slice.len(),
        }
        .into());
    };
    if end > slice.len() {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(end)?,
            length: slice.len(),
        }
        .into());
    }

    let slice = bounds::range_mut(slice, offset..end, "setMemory0")?;
    slice.fill(value);

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.shouldBeInitialized0(Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn should_be_initialized_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    let class = get_class_no_init(&*thread, &class_object).await?;

    // Returns true if the class has NOT been initialized yet
    let is_initialized = class.is_initialized()?;
    Ok(Some(Value::from(!is_initialized)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.staticFieldBase0(Ljava/lang/reflect/Field;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn static_field_base_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field = parameters.pop()?;
    let class = {
        let field = field.as_object_ref()?;
        field.value("clazz")?
    };
    Ok(Some(class))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.staticFieldOffset0(Ljava/lang/reflect/Field;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn static_field_offset_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field = parameters.pop()?;
    let (class, field) = reflected_field(&*thread, &field).await?;
    if !field.access_flags().contains(FieldAccessFlags::STATIC) {
        return Err(ristretto_types::JavaError::IllegalArgumentException(
            "Expected a static field".into(),
        )
        .into());
    }
    let offset = i64::try_from(class.field_storage_slot(&field)?)?;
    Ok(Some(Value::Long(offset | STATIC_FIELD_OFFSET_MASK)))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.storeFence()V", Between(JAVA_11, JAVA_17))]
pub fn store_fence<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.throwException(Ljava/lang/Throwable;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn throw_exception<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throwable = parameters.pop()?;
    Err(ristretto_types::Error::Throwable(throwable))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.unalignedAccess0()Z", Equal(JAVA_11))]
pub fn unaligned_access_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.unpark(Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn unpark<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let target_object = parameters.pop()?;
    // unpark(null) is a no-op per JVM spec
    let thread_id = {
        let Ok(target_object) = target_object.as_object_ref() else {
            return Ok(None);
        };
        let Ok(eetop) = target_object.value("eetop") else {
            return Ok(None);
        };
        eetop.as_i64().unwrap_or(0)
    };
    if thread_id == 0 {
        return Ok(None);
    }
    let thread_id = u64::try_from(thread_id)?;
    let vm = thread.vm()?;
    let thread_handles = vm.thread_handles();
    if let Some(thread_handle) = thread_handles.get(&thread_id).await {
        thread_handle.thread.unpark();
    }
    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.writeback0(J)V", GreaterThan(JAVA_11))]
pub fn writeback_0<T: Thread + 'static>(
    #[cfg_attr(
        not(all(target_arch = "x86_64", not(target_family = "wasm"))),
        expect(unused_variables)
    )]
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;

    #[cfg(all(target_arch = "x86_64", not(target_family = "wasm")))]
    {
        if address > 0 {
            let vm = thread.vm()?;
            vm.native_memory().with_host_range(address, 1, |ptr, _| {
                #[expect(unsafe_code)]
                // SAFETY: `ptr` points to a valid byte inside a pinned live allocation whose read
                // lock is held for the duration of `_mm_clflush`.
                unsafe {
                    std::arch::x86_64::_mm_clflush(ptr);
                }
            });
        }
    }

    #[cfg(not(all(target_arch = "x86_64", not(target_family = "wasm"))))]
    {
        let _ = address;
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    }

    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.writebackPostSync0()V", GreaterThan(JAVA_11))]
pub fn writeback_post_sync_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.writebackPreSync0()V", GreaterThan(JAVA_11))]
pub fn writeback_pre_sync_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    Ok(None)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn native_object_and_array_allocations_await_exhausted_heap_recovery() -> Result<()> {
        use ristretto_gc::{GarbageCollector, Gc, Trace};
        struct LiveBytes(Vec<u8>);
        // SAFETY: this fixture contains no outgoing GC references.
        #[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
        unsafe impl Trace for LiveBytes {
            fn trace(&self, _: &GarbageCollector) {}
            fn external_size(&self) -> usize {
                self.0.len()
            }
        }
        const LIMIT: usize = 16 * 1024 * 1024;
        for _compact in [false] {
            let gc = GarbageCollector::with_config(
                ristretto_gc::Configuration::builder()
                    .diagnostics(true)
                    .threads(2)
                    .max_heap_bytes(LIMIT)
                    .allocation_threshold(usize::MAX)
                    .build(),
            );
            let vm = ristretto_vm::VM::new(
                ristretto_vm::ConfigurationBuilder::new()
                    .garbage_collector(gc.clone())
                    .build()?,
            )
            .await?;
            let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
            let class = thread.class("java/lang/Object").await?;
            let class_object = class.to_object(&thread).await?;
            gc.collect_full()?;
            gc.collect_full()?;
            let overhead = Gc::allocation_size(&LiveBytes(Vec::new()))?;
            let length = LIMIT - gc.managed_bytes() - overhead;
            let live = Gc::try_new_async(&gc, LiveBytes(vec![7; length])).await?;
            let before = gc.diagnostics();
            let object =
                allocate_instance(thread.clone(), Parameters::new(vec![class_object.clone()]))
                    .await;
            assert!(matches!(
                object,
                Err(ristretto_types::Error::JavaError(OutOfMemoryError(_)))
            ));
            let array = crate::java::lang::class::get_interfaces_0(
                thread.clone(),
                Parameters::new(vec![class_object]),
            )
            .await;
            assert!(matches!(
                array,
                Err(ristretto_types::Error::JavaError(OutOfMemoryError(_)))
            ));
            let after = gc.diagnostics();
            assert_eq!(
                after.allocation_recovery.count,
                before.allocation_recovery.count
            );
            assert!(after.async_allocation_recovery.count > before.async_allocation_recovery.count);
            assert!(live.0.iter().all(|&byte| byte == 7));
            assert!(gc.managed_bytes() <= LIMIT);
        }
        Ok(())
    }

    use super::*;
    use ristretto_classfile::JavaStr;
    use ristretto_classloader::Reference;
    use std::time::Duration;

    #[tokio::test]
    async fn test_compare_and_set_reference_field_uses_identity() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;
        let vm = thread.vm()?;
        let class = thread.class("java/lang/Object").await?;
        let current = Value::from_object(vm.garbage_collector(), Object::new(class.clone())?);
        let distinct = Value::from_object(vm.garbage_collector(), Object::new(class)?);
        // Equal fields do not make two allocations the same Java reference.
        assert_eq!(current, distinct);
        let holder_class = thread
            .class("java/util/concurrent/atomic/AtomicReference")
            .await?;
        let offset = i64::try_from(holder_class.object_field_offset("value")?)?;
        let mut holder = Object::new(holder_class)?;
        holder.set_value("value", current.clone())?;
        let holder = Value::from_object(vm.garbage_collector(), holder);
        let parameters = Parameters::new(vec![
            holder.clone(),
            Value::Long(offset),
            distinct,
            Value::Object(None),
        ]);
        assert_eq!(
            compare_and_set_reference(thread.clone(), parameters).await?,
            Some(Value::Int(0))
        );
        let observed = holder.as_object_ref()?.value("value")?;
        assert!(
            matches!((&observed, &current), (Value::Object(Some(a)), Value::Object(Some(b))) if a.ptr_eq(b))
        );

        let parameters = Parameters::new(vec![
            holder.clone(),
            Value::Long(offset),
            current.clone(),
            Value::Object(None),
        ]);
        assert_eq!(
            compare_and_set_reference(thread.clone(), parameters).await?,
            Some(Value::Int(1))
        );
        assert!(holder.as_object_ref()?.value("value")?.is_null());
        let parameters = Parameters::new(vec![
            holder.clone(),
            Value::Long(offset),
            Value::Object(None),
            current,
        ]);
        assert_eq!(
            compare_and_set_reference(thread.clone(), parameters).await?,
            Some(Value::Int(1))
        );
        let parameters = Parameters::new(vec![
            holder,
            Value::Long(offset),
            Value::Object(None),
            Value::Object(None),
        ]);
        assert_eq!(
            compare_and_set_reference(thread, parameters).await?,
            Some(Value::Int(0))
        );
        Ok(())
    }

    /// Creates a java.lang.reflect.Field for testing purposes.
    async fn create_field<T: Thread + 'static>(thread: &T) -> Result<Value> {
        let string_class = thread.class("java/lang/String").await?;
        let string_class_object = string_class.to_object(thread).await?;
        let descriptor =
            "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IZILjava/lang/String;[B";
        let parameters = vec![
            string_class_object,              // Declaring Class
            "value".to_object(thread).await?, // Field name
            Value::Object(None),              // Type
            Value::Int(0),                    // Modifiers
            Value::from(false),               // Trusted Final
            Value::Int(0),                    // Slot
            "[B".to_object(thread).await?,    // Signature
            Value::Object(None),              // Annotations
        ];
        thread
            .object("java/lang/reflect/Field", descriptor, &parameters)
            .await
    }

    #[tokio::test]
    async fn test_address_size_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let result = address_size_0(thread, Parameters::default())?;
        let pointer_size = i32::try_from(REFERENCE_SIZE)?;
        assert_eq!(result, Some(Value::Int(pointer_size)));
        Ok(())
    }

    #[tokio::test]
    async fn test_allocate_instance() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let class = thread.class("java.lang.Object").await?;
        let class_object = class.to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(class_object);
        let result = allocate_instance(thread, parameters).await?;
        assert!(matches!(result, Some(Value::Object(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_allocate_memory_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(1024); // Request 1024 bytes
        let result = allocate_memory_0(thread, parameters)?;
        let addr = result.expect("address").as_i64()?;
        assert!(
            addr != 0 && addr % 4096 == 0,
            "Expected page-aligned non-zero managed memory address, got {addr}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_allocate_memory_0_out_of_memory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(512 * 1024 * 1024 + 1);
        let result = allocate_memory_0(thread, parameters);
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(OutOfMemoryError(_)))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_array_base_offset_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = array_base_offset_0(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_array_index_scale_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let tests = vec![
            ("[Z", BOOLEAN_SIZE),
            ("[B", BYTE_SIZE),
            ("[C", CHAR_SIZE),
            ("[S", SHORT_SIZE),
            ("[I", INT_SIZE),
            ("[F", FLOAT_SIZE),
            ("[J", LONG_SIZE),
            ("[D", DOUBLE_SIZE),
            ("[Ljava/lang/Object;", REFERENCE_SIZE),
            ("[[I", REFERENCE_SIZE),
            ("[[[Ljava/lang/Object;", REFERENCE_SIZE),
        ];

        for (class_name, expected_scale) in tests {
            let expected_scale = i32::try_from(expected_scale)?;
            let class = thread.class(class_name).await?;
            let class_object = class.to_object(&thread).await?;
            let parameters = Parameters::new(vec![class_object]);
            let result = array_index_scale_0(thread.clone(), parameters)
                .await?
                .expect("scale");
            let scale = result.as_i32()?;
            assert_eq!(expected_scale, scale);
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_compare_and_exchange_int() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Test with a raw offset (no object)
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // null object
        parameters.push_long(42); // offset (used as current value when object is null)
        parameters.push_int(42); // expected value
        parameters.push_int(100); // new value
        let result = compare_and_exchange_int(thread, parameters).await?;
        // When object is null, it uses offset as the current value
        assert_eq!(result, Some(Value::Int(42)));
        Ok(())
    }

    #[tokio::test]
    async fn test_compare_and_exchange_long() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Test with a raw offset (no object)
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // null object
        parameters.push_long(42); // offset (used as current value when object is null)
        parameters.push_long(42); // expected value
        parameters.push_long(100); // new value
        let result = compare_and_exchange_long(thread, parameters).await?;
        // When object is null, it uses offset as the current value
        assert_eq!(result, Some(Value::Long(42)));
        Ok(())
    }

    #[tokio::test]
    async fn test_compare_and_exchange_object() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        // Test with an object that has fields
        let class = thread.class("java/lang/Object").await?;
        let object = Object::new(class)?;
        let reference = Reference::Object(object);
        let object_value = Value::new_object(thread.vm()?.garbage_collector(), reference);

        let mut parameters = Parameters::default();
        parameters.push(object_value);
        parameters.push_long(0); // offset
        parameters.push(Value::Object(None)); // expected value
        parameters.push(Value::Object(None)); // new value
        // TODO: verify results
        let _ = compare_and_exchange_object(thread, parameters).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_compare_and_exchange_reference() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Test with an object that has fields
        let class = thread.class("java/lang/Object").await?;
        let object = Object::new(class)?;
        let reference = Reference::Object(object);
        let object_value = Value::new_object(thread.vm()?.garbage_collector(), reference);

        let mut parameters = Parameters::default();
        parameters.push(object_value);
        parameters.push_long(0); // offset
        parameters.push(Value::Object(None)); // expected value
        parameters.push(Value::Object(None)); // new value
        // TODO: verify results
        let _ = compare_and_exchange_reference(thread, parameters).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_copy_swap_memory_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Create source and destination short arrays
        let source: Vec<i16> = vec![0x0102, 0x0304, 0x0506, 0x0708];
        let dest: Vec<i16> = vec![0, 0, 0, 0];

        let source_ref = Reference::from(source);
        let dest_ref = Reference::from(dest);

        let source_value = Value::new_object(thread.vm()?.garbage_collector(), source_ref);
        let dest_value = Value::new_object(thread.vm()?.garbage_collector(), dest_ref);

        let mut parameters = Parameters::default();
        parameters.push(source_value);
        parameters.push_long(0); // source offset
        parameters.push(dest_value.clone());
        parameters.push_long(0); // dest offset
        parameters.push_long(8); // 8 bytes (4 shorts)
        parameters.push_long(2); // element size = 2 (short)

        let result = copy_swap_memory_0(thread, parameters)?;
        assert_eq!(result, None);

        // After byte swap, 0x0102 becomes 0x0201, etc.
        let dest_guard = dest_value.as_reference()?;
        if let FlatReference::ShortArray(arr) = &*dest_guard {
            assert!(arr.iter().copied().eq([0x0201, 0x0403, 0x0605, 0x0807]));
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_copy_memory_0_array_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();

        let source = Value::new_object(gc, Reference::from(vec![1i8, 2, 3, 4]));
        let destination = Value::new_object(gc, Reference::from(vec![0i8; 4]));
        let parameters = Parameters::new(vec![
            source.clone(),
            Value::Long(1),
            destination.clone(),
            Value::Long(0),
            Value::Long(3),
        ]);
        assert_eq!(None, copy_memory_0(thread.clone(), parameters)?);
        {
            let destination_guard = destination.as_reference()?;
            let FlatReference::ByteArray(bytes) = &*destination_guard else {
                panic!("expected byte array");
            };
            assert_eq!(&[2, 3, 4, 0], *bytes);
        }

        let parameters = Parameters::new(vec![
            source.clone(),
            Value::Long(4),
            destination,
            Value::Long(0),
            Value::Long(1),
        ]);
        assert_eq!(None, copy_memory_0(thread.clone(), parameters)?);

        let object = Value::new_object(
            gc,
            Reference::Object(Object::new(thread.class("java/lang/Object").await?)?),
        );
        let destination = Value::new_object(gc, Reference::from(vec![0i8; 1]));
        let parameters = Parameters::new(vec![
            object,
            Value::Long(0),
            destination,
            Value::Long(0),
            Value::Long(1),
        ]);
        assert_eq!(None, copy_memory_0(thread.clone(), parameters)?);

        let parameters = Parameters::new(vec![
            Value::Int(1),
            Value::Long(0),
            Value::Int(2),
            Value::Long(0),
            Value::Long(1),
        ]);
        assert_eq!(None, copy_memory_0(thread, parameters)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_reference_field_errors_include_context() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::Object(Object::new(thread.class("java/lang/Object").await?)?),
        );

        let parameters = Parameters::new(vec![object.clone(), Value::Long(100)]);
        let error = get_reference(thread.clone(), parameters)
            .await
            .expect_err("invalid offset");
        assert!(error.to_string().contains("Unsafe get field failed"));

        let parameters = Parameters::new(vec![object, Value::Long(100), Value::Object(None)]);
        let error = put_reference(thread, parameters)
            .await
            .expect_err("invalid offset");
        assert!(error.to_string().contains("Unsafe put field failed"));
        Ok(())
    }

    #[tokio::test]
    async fn test_define_anonymous_class_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        // Create class file bytes from Minimum.class
        let class_bytes = include_bytes!("../../../../../classes/Minimum.class");
        let bytes: &[i8] = zerocopy::transmute_ref!(class_bytes.as_slice());
        let bytes_value = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::from(bytes.to_vec()),
        );

        // Get host class (java.lang.Object)
        let host_class = thread.class("java/lang/Object").await?;
        let host_class_object = host_class.to_object(&thread).await?;

        let mut parameters = Parameters::default();
        parameters.push(host_class_object);
        parameters.push(bytes_value);
        parameters.push(Value::Object(None)); // cp_patches (null)

        let result = define_anonymous_class_0(thread.clone(), parameters).await?;
        assert!(result.is_some());
        // The result should be a Class object
        let class_value = result.expect("class");
        assert!(matches!(class_value, Value::Object(Some(_))));
        let anonymous_class = get_class(&thread, &class_value).await?;
        assert_eq!(host_class.module_name()?, anonymous_class.module_name()?);
        assert!(!anonymous_class.is_hidden());

        // Defining a second anonymous class from identical bytes produces a distinct class.
        let bytes_value_2 = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::from(bytes.to_vec()),
        );
        let mut params2 = Parameters::default();
        params2.push(host_class.to_object(&thread).await?);
        params2.push(bytes_value_2);
        params2.push(Value::Object(None));
        let class_value_2 = define_anonymous_class_0(thread.clone(), params2)
            .await?
            .expect("second anonymous class");
        let anonymous_class_2 = get_class(&thread, &class_value_2).await?;
        assert_ne!(anonymous_class.name(), anonymous_class_2.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_define_class_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        // Create class file bytes from Minimum.class
        let class_bytes = include_bytes!("../../../../../classes/Minimum.class");
        let bytes: &[i8] = zerocopy::transmute_ref!(class_bytes.as_slice());
        let bytes_len = bytes.len();
        let bytes_value = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::from(bytes.to_vec()),
        );

        // Create the class name
        let class_name = "Minimum".to_object(&thread).await?;

        let mut parameters = Parameters::default();
        parameters.push(class_name);
        parameters.push(bytes_value);
        parameters.push_int(0); // offset
        parameters.push_int(i32::try_from(bytes_len)?); // length
        parameters.push(Value::Object(None)); // classLoader (null = bootstrap)
        parameters.push(Value::Object(None)); // protectionDomain (null)

        let result = define_class_0(thread.clone(), parameters).await?;
        assert!(result.is_some());
        // The result should be a Class object
        let class_value = result.expect("class");
        assert!(matches!(class_value, Value::Object(Some(_))));
        let component = get_class(&thread, &class_value).await?;
        let defining_loader = component
            .class_loader()?
            .expect("bootstrap loader metadata");
        assert_eq!(
            defining_loader.loader_type(),
            Some(ristretto_classloader::ClassLoaderType::Bootstrap)
        );
        for name in ["[LMinimum;", "[[LMinimum;"] {
            let array = thread.class(name).await?;
            assert_eq!(array.class_loader()?, Some(defining_loader.clone()));
            let cached = defining_loader
                .find_loaded(JavaStr::try_from_str(name)?)
                .await
                .expect("bootstrap array cache");
            assert!(Arc::ptr_eq(&array, &cached));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ensure_class_initialized_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let string_class = thread.class("java/lang/String").await?;
        let class_object = string_class.to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(class_object);
        let result = ensure_class_initialized_0(thread, parameters).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_free_memory_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // First allocate memory, then free it
        let mut alloc_params = Parameters::default();
        alloc_params.push_long(64);
        let result = allocate_memory_0(thread.clone(), alloc_params)?;
        let addr = result.expect("address").as_i64()?;
        let mut free_params = Parameters::default();
        free_params.push_long(addr);
        let result = free_memory_0(thread, free_params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_full_fence() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = full_fence(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_load_average_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let loadavg = Reference::from(vec![-1.0f64; 3]);
        let loadavg_value = Value::new_object(thread.vm()?.garbage_collector(), loadavg);
        let mut parameters = Parameters::default();
        parameters.push(loadavg_value.clone());
        parameters.push_int(3); // nelems
        let result = get_load_average_0(thread, parameters)?;
        let guard = loadavg_value.as_reference()?;
        let FlatReference::DoubleArray(array) = &*guard else {
            panic!("Expected DoubleArray");
        };
        if cfg!(windows) {
            // sysinfo reports unsupported on Windows; preserve the caller's array.
            assert_eq!(result, Some(Value::Int(-1)));
            assert_eq!(*array, &[-1.0; 3]);
        } else {
            assert_eq!(result, Some(Value::Int(3)));
            assert!(array.iter().all(|average| *average >= 0.0));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_get_uncompressed_object() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0); // null address
        let result = get_uncompressed_object(thread.clone(), parameters)?;
        assert_eq!(result, Some(Value::Object(None)));

        // Store a live flat object header address into native memory and recover it.
        let string = "uncompressed-oop".to_object(&thread).await?;
        let Value::Object(Some(gc_object)) = &string else {
            panic!("expected live string object");
        };
        let raw_addr = i64::try_from(gc_object.header_ptr() as usize)?;
        let slot_addr = vm
            .native_memory()
            .allocate(size_of::<i64>())
            .expect("allocate oop slot");
        vm.native_memory().write_i64(slot_addr, raw_addr);

        let recovered = get_uncompressed_object(
            thread.clone(),
            Parameters::new(vec![Value::Long(slot_addr)]),
        )?
        .expect("recovered object");
        assert_eq!(recovered, string);

        // Also validate direct header address recovery.
        let direct = get_uncompressed_object(thread, Parameters::new(vec![Value::Long(raw_addr)]))?
            .expect("direct object");
        assert_eq!(direct, string);

        vm.native_memory().free(slot_addr);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_big_endian_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let result = is_big_endian_0(thread, Parameters::default())?;
        let big_endian = cfg!(target_endian = "big");
        assert_eq!(result, Some(Value::from(big_endian)));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_fence() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let result = load_fence(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_object_field_offset_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let field = create_field(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(field);
        let value = object_field_offset_0(thread, parameters)
            .await?
            .expect("offset");
        let offset = value.as_i64()?;
        assert_eq!(offset, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_page_size() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        let value = page_size(thread, Parameters::default())?.expect("page_size");
        let page_size = value.as_i32()?;
        let expected_page_size;

        #[cfg(target_os = "macos")]
        {
            expected_page_size = 16_384;
        }

        #[cfg(not(target_os = "macos"))]
        {
            expected_page_size = 4_096;
        }

        assert_eq!(page_size, expected_page_size);
        Ok(())
    }

    #[tokio::test]
    async fn test_park() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let start_time = std::time::Instant::now();
        let mut parameters = Parameters::default();
        parameters.push_bool(false);
        // Park the thread for 100 milliseconds
        parameters.push_long(100_000_000);
        let result = park(thread, parameters).await?;
        assert_eq!(result, None);
        let elapsed_time = start_time.elapsed();
        assert!(elapsed_time >= Duration::from_millis(100));
        Ok(())
    }

    #[tokio::test]
    async fn test_reallocate_memory_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0); // address
        parameters.push_long(2048); // new size
        let result = reallocate_memory_0(Arc::clone(&thread), parameters)?;
        let addr = result.expect("address").as_i64()?;
        assert!(addr != 0 && addr % 4096 == 0);
        vm.native_memory().write_i32(addr, 0x1234_5678);

        let mut grow_params = Parameters::default();
        grow_params.push_long(addr);
        grow_params.push_long(4096);
        let grown = reallocate_memory_0(Arc::clone(&thread), grow_params)?
            .expect("grown address")
            .as_i64()?;
        assert!(grown != 0 && grown % 4096 == 0);
        assert_eq!(vm.native_memory().read_i32(grown), Some(0x1234_5678));

        let mut free_params = Parameters::default();
        free_params.push_long(grown);
        free_params.push_long(0);
        assert_eq!(
            reallocate_memory_0(thread, free_params)?,
            Some(Value::Long(0))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default()).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_memory_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let arr = Reference::from(vec![0i8, 0, 0, 0, 0, 0, 0, 0]);
        let arr_value = Value::new_object(thread.vm()?.garbage_collector(), arr);
        let mut parameters = Parameters::default();
        parameters.push(arr_value.clone());
        parameters.push_long(0); // offset
        parameters.push_long(8); // bytes
        parameters.push_int(0xFF); // value
        let result = set_memory_0(thread, parameters)?;
        assert_eq!(result, None);

        // Verify the array was filled
        let guard = arr_value.as_reference()?;
        if let FlatReference::ByteArray(arr) = &*guard {
            assert!(arr.iter().copied().eq([-1; 8]));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_should_be_initialized_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Create a Class object for testing; the class is already initialized
        let string_class = thread.class("java/lang/String").await?;
        let class_object = string_class.to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(class_object);
        let result = should_be_initialized_0(thread, parameters).await?;
        // String class is already initialized, so should return false (should NOT be initialized)
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field_base_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let field = create_field(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(field);
        let value = static_field_base_0(thread.clone(), parameters)?.expect("object");
        // static_field_base_0 returns the declaring class (clazz field) of the Field
        let string_class = thread.class("java/lang/String").await?;
        let string_class_object = string_class.to_object(&thread).await?;
        assert_eq!(value, string_class_object);
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field_offset_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let owner = thread.class("java/lang/Integer").await?;
        let field = thread
            .try_invoke(
                "java/lang/Class",
                "getDeclaredField(Ljava/lang/String;)Ljava/lang/reflect/Field;",
                &[
                    owner.to_object(&thread).await?,
                    "MAX_VALUE".to_object(&thread).await?,
                ],
            )
            .await?;
        let expected = i64::try_from(owner.field_storage_slot(&owner.static_field("MAX_VALUE")?)?)?;

        let mut parameters = Parameters::default();
        parameters.push(field);
        let value = static_field_offset_0(thread, parameters)
            .await?
            .expect("offset");
        let offset = value.as_i64()?;
        assert_eq!(offset, STATIC_FIELD_OFFSET_MASK | expected);
        Ok(())
    }

    #[tokio::test]
    async fn test_store_fence() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let result = store_fence(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_throw_exception() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // null throwable
        let result = throw_exception(thread, parameters);
        // Should return an Error::Throwable
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_unaligned_access_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let result = unaligned_access_0(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_unpark() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // null thread = no-op
        let result = unpark(thread, parameters).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_writeback_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0); // null/unmanaged address is a safe no-op
        let result = writeback_0(thread.clone(), parameters)?;
        assert_eq!(result, None);

        let address = vm
            .native_memory()
            .allocate(64)
            .expect("native memory allocation");
        vm.native_memory().write_bytes(address, b"cacheline");
        let mut managed_params = Parameters::default();
        managed_params.push_long(address);
        assert_eq!(writeback_0(thread, managed_params)?, None);
        assert_eq!(vm.native_memory().read_bytes(address, 9), b"cacheline");
        vm.native_memory().free(address);
        Ok(())
    }

    #[tokio::test]
    async fn test_writeback_post_sync_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = writeback_post_sync_0(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_writeback_pre_sync_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = writeback_pre_sync_0(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
