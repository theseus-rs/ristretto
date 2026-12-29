use super::{REFERENCE_SIZE, STATIC_FIELD_OFFSET_MASK, checked_field_word, read_field_as};
use crate::foreign_memory;
use crate::java::lang::class::get_class_no_init;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{BaseType, FieldAccessFlags, JAVA_11};
use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Explicit JMM memory ordering threaded through all `Unsafe` field, array, and native accesses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MemoryOrder {
    Plain,
    Opaque,
    Acquire,
    Release,
    Volatile,
}

impl MemoryOrder {
    #[inline]
    const fn load_ordering(self) -> Ordering {
        match self {
            Self::Plain | Self::Opaque | Self::Release => Ordering::Relaxed,
            Self::Acquire => Ordering::Acquire,
            Self::Volatile => Ordering::SeqCst,
        }
    }

    #[inline]
    const fn store_ordering(self) -> Ordering {
        match self {
            Self::Plain | Self::Opaque | Self::Acquire => Ordering::Relaxed,
            Self::Release => Ordering::Release,
            Self::Volatile => Ordering::SeqCst,
        }
    }

    #[inline]
    const fn atomic_unaligned(self) -> bool {
        !matches!(self, Self::Plain)
    }
}

#[inline]
fn read_native_memory_borrowed<T: Thread + 'static>(
    thread: &T,
    offset_long: i64,
    base_type: Option<BaseType>,
    load_ord: Ordering,
) -> Result<BorrowedReturn> {
    let Some(base_type) = base_type else {
        return Err(
            NullPointerException(Some("getReferenceType: Invalid reference".to_string())).into(),
        );
    };
    let vm = thread.vm()?;
    let native_mem = vm.native_memory();
    let value = match base_type {
        BaseType::Boolean | BaseType::Byte => {
            foreign_memory::read_i8_ordered(native_mem, offset_long, load_ord)?
                .map(|v| BorrowedReturn::Int(i32::from(v)))
        }
        BaseType::Char => {
            foreign_memory::read_i16_ordered(native_mem, offset_long, load_ord)?.map(|v| {
                #[expect(clippy::cast_sign_loss)]
                BorrowedReturn::Int(i32::from(v as u16))
            })
        }
        BaseType::Short => foreign_memory::read_i16_ordered(native_mem, offset_long, load_ord)?
            .map(|v| BorrowedReturn::Int(i32::from(v))),
        BaseType::Int => foreign_memory::read_i32_ordered(native_mem, offset_long, load_ord)?
            .map(BorrowedReturn::Int),
        BaseType::Long => foreign_memory::read_i64_ordered(native_mem, offset_long, load_ord)?
            .map(BorrowedReturn::Long),
        BaseType::Float => foreign_memory::read_f32_ordered(native_mem, offset_long, load_ord)?
            .map(BorrowedReturn::Float),
        BaseType::Double => foreign_memory::read_f64_ordered(native_mem, offset_long, load_ord)?
            .map(BorrowedReturn::Double),
    };
    if let Some(value) = value {
        return Ok(value);
    }
    Ok(match base_type {
        BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Int | BaseType::Short => {
            BorrowedReturn::Int(i32::try_from(offset_long)?)
        }
        BaseType::Long => BorrowedReturn::Long(offset_long),
        BaseType::Float => BorrowedReturn::Float(0.0),
        BaseType::Double => BorrowedReturn::Double(0.0),
    })
}

fn read_primitive_array_borrowed(
    reference: BorrowedObject<'_>,
    byte_len: usize,
    offset: usize,
    base_type: Option<BaseType>,
    order: MemoryOrder,
) -> Result<BorrowedReturn> {
    let Some(base_type) = base_type else {
        return Err(InternalError(
            "getReferenceType: Invalid base type".to_string(),
        ));
    };
    if offset >= byte_len {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(offset)?,
            length: byte_len,
        }
        .into());
    }
    let load_ord = order.load_ordering();
    let atomic_unaligned = order.atomic_unaligned();
    let invalid = || InternalError("getReferenceType: Invalid primitive array type".to_string());
    match base_type {
        BaseType::Boolean => {
            let bytes = reference
                .read_primitive_bytes_ordered::<1>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Int(i32::from(bytes[0] != 0)))
        }
        BaseType::Byte => {
            let bytes = reference
                .read_primitive_bytes_ordered::<1>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Int(i32::from(i8::from_ne_bytes(bytes))))
        }
        BaseType::Char => {
            let bytes = reference
                .read_primitive_bytes_ordered::<2>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Int(i32::from(u16::from_ne_bytes(bytes))))
        }
        BaseType::Short => {
            let bytes = reference
                .read_primitive_bytes_ordered::<2>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Int(i32::from(i16::from_ne_bytes(bytes))))
        }
        BaseType::Int => {
            let bytes = reference
                .read_primitive_bytes_ordered::<4>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Int(i32::from_ne_bytes(bytes)))
        }
        BaseType::Float => {
            let bytes = reference
                .read_primitive_bytes_ordered::<4>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Float(f32::from_bits(u32::from_ne_bytes(
                bytes,
            ))))
        }
        BaseType::Long => {
            let bytes = reference
                .read_primitive_bytes_ordered::<8>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Long(i64::from_ne_bytes(bytes)))
        }
        BaseType::Double => {
            let bytes = reference
                .read_primitive_bytes_ordered::<8>(offset, load_ord, atomic_unaligned)?
                .ok_or_else(invalid)?;
            Ok(BorrowedReturn::Double(f64::from_bits(u64::from_ne_bytes(
                bytes,
            ))))
        }
    }
}

fn get_non_static_borrowed(
    reference: BorrowedObject<'_>,
    offset: usize,
    base_type: Option<BaseType>,
    order: MemoryOrder,
) -> Result<BorrowedReturn> {
    if let Some(byte_len) = reference.primitive_array_byte_len() {
        return read_primitive_array_borrowed(reference, byte_len, offset, base_type, order);
    }
    let load_ord = order.load_ordering();
    if reference.is_reference_array() {
        let index = offset / REFERENCE_SIZE;
        let Some(ret) = reference.read_ref_array_elem_ordered(index, load_ord) else {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(index)?,
                length: reference.array_length(),
            }
            .into());
        };
        return Ok(ret);
    }
    let Some(base_type) = base_type else {
        return reference
            .read_instance_ref_ordered(offset, load_ord)
            .map_err(|error| {
                InternalError(format!(
                    "Unsafe get field failed for offset {offset}: {error}"
                ))
            });
    };
    let atomic_unaligned = order.atomic_unaligned();
    match base_type {
        BaseType::Boolean => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<1>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Int(i32::from(bytes[0] != 0)))
        }
        BaseType::Byte => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<1>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Int(i32::from(i8::from_ne_bytes(bytes))))
        }
        BaseType::Char => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<2>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Int(i32::from(u16::from_ne_bytes(bytes))))
        }
        BaseType::Short => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<2>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Int(i32::from(i16::from_ne_bytes(bytes))))
        }
        BaseType::Int => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<4>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Int(i32::from_ne_bytes(bytes)))
        }
        BaseType::Float => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<4>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Float(f32::from_bits(u32::from_ne_bytes(
                bytes,
            ))))
        }
        BaseType::Long => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<8>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Long(i64::from_ne_bytes(bytes)))
        }
        BaseType::Double => {
            let bytes = reference.read_instance_primitive_bytes_ordered::<8>(
                offset,
                load_ord,
                atomic_unaligned,
            )?;
            Ok(BorrowedReturn::Double(f64::from_bits(u64::from_ne_bytes(
                bytes,
            ))))
        }
    }
}

#[inline]
fn get_reference_type_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
    base_type: Option<BaseType>,
    order: MemoryOrder,
) -> Result<Option<BorrowedReturn>> {
    let [
        _,
        BorrowedValue::Object(base_opt),
        BorrowedValue::Long(offset_long),
    ] = *args
    else {
        return Ok(None);
    };
    let Some(base_borrowed) = base_opt else {
        return Ok(Some(read_native_memory_borrowed(
            thread.as_ref(),
            offset_long,
            base_type,
            order.load_ordering(),
        )?));
    };
    if offset_long & STATIC_FIELD_OFFSET_MASK != 0 {
        return Ok(None);
    }
    let offset = usize::try_from(offset_long)?;
    let ret = get_non_static_borrowed(base_borrowed, offset, base_type, order)?;
    Ok(Some(ret))
}

async fn get_reference_type<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
    base_type: Option<BaseType>,
    order: MemoryOrder,
) -> Result<Option<Value>> {
    let offset_long = parameters.pop_long()?;
    let load_ord = order.load_ordering();
    let Some(reference) = parameters.pop_reference()? else {
        let ret = read_native_memory_borrowed(thread.as_ref(), offset_long, base_type, load_ord)?;
        let value = match ret {
            BorrowedReturn::Int(v) => Value::Int(v),
            BorrowedReturn::Long(v) => Value::Long(v),
            BorrowedReturn::Float(v) => Value::Float(v),
            BorrowedReturn::Double(v) => Value::Double(v),
            _ => Value::Int(0),
        };
        return Ok(Some(value));
    };

    let is_static = offset_long & STATIC_FIELD_OFFSET_MASK != 0;
    let offset = usize::try_from(offset_long & !STATIC_FIELD_OFFSET_MASK)?;

    if is_static {
        let mirror = Value::Object(Some(reference.clone()));
        let class = get_class_no_init(&*thread, &mirror).await?;
        let (field, storage) = class.static_field_value(offset)?;
        let field_ord = if field.access_flags().contains(FieldAccessFlags::VOLATILE) {
            Ordering::SeqCst
        } else {
            load_ord
        };
        Ok(Some(read_field_as(
            storage.load_ordered(field_ord)?,
            base_type,
        )))
    } else {
        let ret = get_non_static_borrowed(
            BorrowedObject::from_gc_object(&reference),
            offset,
            base_type,
            order,
        )?;
        let vm = thread.vm()?;
        Ok(ret.into_opt_value(vm.garbage_collector()))
    }
}

#[expect(clippy::too_many_lines)]
fn put_non_static_borrowed(
    reference: BorrowedObject<'_>,
    offset: usize,
    base_type: Option<BaseType>,
    value_cell: BorrowedValue<'_>,
    order: MemoryOrder,
) -> Result<()> {
    let store_ord = order.store_ordering();
    if let Some(byte_len) = reference.primitive_array_byte_len() {
        let check_bounds = |width: usize| -> Result<()> {
            if offset.checked_add(width).is_none_or(|end| end > byte_len) {
                return Err(ArrayIndexOutOfBoundsException {
                    index: i32::try_from(offset)?,
                    length: byte_len,
                }
                .into());
            }
            Ok(())
        };
        let atomic_unaligned = order.atomic_unaligned();
        match (base_type, value_cell) {
            (Some(BaseType::Boolean | BaseType::Byte), BorrowedValue::Int(v)) => {
                let v = i8::try_from(v)?;
                check_bounds(1)?;
                reference.write_primitive_bytes_ordered(
                    offset,
                    v.to_ne_bytes(),
                    store_ord,
                    atomic_unaligned,
                )?;
            }
            (Some(BaseType::Char), BorrowedValue::Int(v)) => {
                let v = u16::try_from(v)?;
                check_bounds(2)?;
                reference.write_primitive_bytes_ordered(
                    offset,
                    v.to_ne_bytes(),
                    store_ord,
                    atomic_unaligned,
                )?;
            }
            (Some(BaseType::Short), BorrowedValue::Int(v)) => {
                let v = i16::try_from(v)?;
                check_bounds(2)?;
                reference.write_primitive_bytes_ordered(
                    offset,
                    v.to_ne_bytes(),
                    store_ord,
                    atomic_unaligned,
                )?;
            }
            (Some(BaseType::Int), BorrowedValue::Int(v)) => {
                check_bounds(4)?;
                reference.write_primitive_bytes_ordered(
                    offset,
                    v.to_ne_bytes(),
                    store_ord,
                    atomic_unaligned,
                )?;
            }
            (Some(BaseType::Float), BorrowedValue::Float(v)) => {
                check_bounds(4)?;
                reference.write_primitive_bytes_ordered(
                    offset,
                    v.to_ne_bytes(),
                    store_ord,
                    atomic_unaligned,
                )?;
            }
            (Some(BaseType::Long), BorrowedValue::Long(v)) => {
                check_bounds(8)?;
                reference.write_primitive_bytes_ordered(
                    offset,
                    v.to_ne_bytes(),
                    store_ord,
                    atomic_unaligned,
                )?;
            }
            (Some(BaseType::Double), BorrowedValue::Double(v)) => {
                check_bounds(8)?;
                reference.write_primitive_bytes_ordered(
                    offset,
                    v.to_ne_bytes(),
                    store_ord,
                    atomic_unaligned,
                )?;
            }
            _ => {
                return Err(InternalError(
                    "putReferenceType: Invalid value type".to_string(),
                ));
            }
        }
        return Ok(());
    }
    if reference.is_reference_array() {
        let BorrowedValue::Object(object_value) = value_cell else {
            return Err(InternalError(
                "putReferenceType: Invalid value type for object array".to_string(),
            ));
        };
        let index = offset / REFERENCE_SIZE;
        if !reference.write_ref_array_elem_ordered(index, object_value, store_ord) {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(index)?,
                length: reference.array_length(),
            }
            .into());
        }
        return Ok(());
    }
    let atomic_unaligned = order.atomic_unaligned();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    match (base_type, value_cell) {
        (Some(BaseType::Boolean), BorrowedValue::Int(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                [u8::from(v != 0)],
                store_ord,
                atomic_unaligned,
            )?;
        }
        (Some(BaseType::Byte), BorrowedValue::Int(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                (v as i8).to_ne_bytes(),
                store_ord,
                atomic_unaligned,
            )?;
        }
        (Some(BaseType::Char), BorrowedValue::Int(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                (v as u16).to_ne_bytes(),
                store_ord,
                atomic_unaligned,
            )?;
        }
        (Some(BaseType::Short), BorrowedValue::Int(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                (v as i16).to_ne_bytes(),
                store_ord,
                atomic_unaligned,
            )?;
        }
        (Some(BaseType::Int), BorrowedValue::Int(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                v.to_ne_bytes(),
                store_ord,
                atomic_unaligned,
            )?;
        }
        (Some(BaseType::Float), BorrowedValue::Float(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                v.to_ne_bytes(),
                store_ord,
                atomic_unaligned,
            )?;
        }
        (Some(BaseType::Long), BorrowedValue::Long(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                v.to_ne_bytes(),
                store_ord,
                atomic_unaligned,
            )?;
        }
        (Some(BaseType::Double), BorrowedValue::Double(v)) => {
            reference.write_instance_primitive_bytes_ordered(
                offset,
                v.to_ne_bytes(),
                store_ord,
                atomic_unaligned,
            )?;
        }
        (None, BorrowedValue::Object(obj)) => {
            reference
                .write_instance_ref_ordered(offset, obj, store_ord)
                .map_err(|error| {
                    InternalError(format!(
                        "Unsafe put field failed for offset {offset}: {error}"
                    ))
                })?;
        }
        _ => {
            return Err(InternalError(
                "putReferenceType: Invalid value type".to_string(),
            ));
        }
    }
    Ok(())
}

#[inline]
fn put_reference_type_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
    base_type: Option<BaseType>,
    order: MemoryOrder,
) -> Result<Option<BorrowedReturn>> {
    let [
        _,
        BorrowedValue::Object(base_opt),
        BorrowedValue::Long(offset_long),
        value_cell,
    ] = *args
    else {
        return Ok(None);
    };
    let store_ord = order.store_ordering();
    let Some(base_borrowed) = base_opt else {
        let vm = thread.vm()?;
        let native_mem = vm.native_memory();
        #[expect(clippy::cast_possible_truncation)]
        match (base_type, value_cell) {
            (Some(BaseType::Byte | BaseType::Boolean), BorrowedValue::Int(v)) => {
                foreign_memory::write_i8_ordered(native_mem, offset_long, v as i8, store_ord)?;
            }
            (Some(BaseType::Short | BaseType::Char), BorrowedValue::Int(v)) => {
                foreign_memory::write_i16_ordered(native_mem, offset_long, v as i16, store_ord)?;
            }
            (Some(BaseType::Int), BorrowedValue::Int(v)) => {
                foreign_memory::write_i32_ordered(native_mem, offset_long, v, store_ord)?;
            }
            (Some(BaseType::Long), BorrowedValue::Long(v)) => {
                foreign_memory::write_i64_ordered(native_mem, offset_long, v, store_ord)?;
            }
            (Some(BaseType::Float), BorrowedValue::Float(v)) => {
                foreign_memory::write_f32_ordered(native_mem, offset_long, v, store_ord)?;
            }
            (Some(BaseType::Double), BorrowedValue::Double(v)) => {
                foreign_memory::write_f64_ordered(native_mem, offset_long, v, store_ord)?;
            }
            (None, BorrowedValue::Object(_)) => {}
            _ => {
                return Err(InternalError(
                    "putReferenceType: Invalid value type".to_string(),
                ));
            }
        }
        return Ok(Some(BorrowedReturn::Void));
    };
    if offset_long & STATIC_FIELD_OFFSET_MASK != 0 {
        return Ok(None);
    }
    let offset = usize::try_from(offset_long)?;
    put_non_static_borrowed(base_borrowed, offset, base_type, value_cell, order)?;
    Ok(Some(BorrowedReturn::Void))
}

async fn put_reference_type<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
    base_type: Option<BaseType>,
    order: MemoryOrder,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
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
    let store_ord = order.store_ordering();
    let Some(reference) = parameters.pop_reference()? else {
        let vm = thread.vm()?;
        let native_mem = vm.native_memory();
        #[expect(clippy::cast_possible_truncation)]
        match (base_type, &value) {
            (Some(BaseType::Byte | BaseType::Boolean), Value::Int(v)) => {
                foreign_memory::write_i8_ordered(native_mem, offset_long, *v as i8, store_ord)?;
            }
            (Some(BaseType::Short | BaseType::Char), Value::Int(v)) => {
                foreign_memory::write_i16_ordered(native_mem, offset_long, *v as i16, store_ord)?;
            }
            (Some(BaseType::Int), Value::Int(v)) => {
                foreign_memory::write_i32_ordered(native_mem, offset_long, *v, store_ord)?;
            }
            (Some(BaseType::Long), Value::Long(v)) => {
                foreign_memory::write_i64_ordered(native_mem, offset_long, *v, store_ord)?;
            }
            (Some(BaseType::Float), Value::Float(v)) => {
                foreign_memory::write_f32_ordered(native_mem, offset_long, *v, store_ord)?;
            }
            (Some(BaseType::Double), Value::Double(v)) => {
                foreign_memory::write_f64_ordered(native_mem, offset_long, *v, store_ord)?;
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
        let field_ord = if field.access_flags().contains(FieldAccessFlags::VOLATILE) {
            Ordering::SeqCst
        } else {
            store_ord
        };
        storage.store_ordered(value, field_ord)?;
    } else {
        put_non_static_borrowed(
            BorrowedObject::from_gc_object(&reference),
            offset,
            base_type,
            BorrowedValue::from_value(&value),
            order,
        )?;
    }

    Ok(None)
}

macro_rules! define_unsafe_fast_getters {
    ($($fn_name:ident => ($base_type:expr, $order:expr)),* $(,)?) => {
        $(
            pub(crate) fn $fn_name<T: Thread + 'static>(
                thread: &Arc<T>,
                args: &[BorrowedValue<'_>],
            ) -> Result<Option<BorrowedReturn>> {
                get_reference_type_fast(thread, args, $base_type, $order)
            }
        )*
    };
}

macro_rules! define_unsafe_fast_putters {
    ($($fn_name:ident => ($base_type:expr, $order:expr)),* $(,)?) => {
        $(
            pub(crate) fn $fn_name<T: Thread + 'static>(
                thread: &Arc<T>,
                args: &[BorrowedValue<'_>],
            ) -> Result<Option<BorrowedReturn>> {
                put_reference_type_fast(thread, args, $base_type, $order)
            }
        )*
    };
}

define_unsafe_fast_getters! {
    get_boolean_fast => (Some(BaseType::Boolean), MemoryOrder::Plain),
    get_boolean_volatile_fast => (Some(BaseType::Boolean), MemoryOrder::Volatile),
    get_boolean_acquire_fast => (Some(BaseType::Boolean), MemoryOrder::Acquire),
    get_boolean_opaque_fast => (Some(BaseType::Boolean), MemoryOrder::Opaque),
    get_byte_fast => (Some(BaseType::Byte), MemoryOrder::Plain),
    get_byte_volatile_fast => (Some(BaseType::Byte), MemoryOrder::Volatile),
    get_byte_acquire_fast => (Some(BaseType::Byte), MemoryOrder::Acquire),
    get_byte_opaque_fast => (Some(BaseType::Byte), MemoryOrder::Opaque),
    get_char_fast => (Some(BaseType::Char), MemoryOrder::Plain),
    get_char_volatile_fast => (Some(BaseType::Char), MemoryOrder::Volatile),
    get_char_acquire_fast => (Some(BaseType::Char), MemoryOrder::Acquire),
    get_char_opaque_fast => (Some(BaseType::Char), MemoryOrder::Opaque),
    get_double_fast => (Some(BaseType::Double), MemoryOrder::Plain),
    get_double_volatile_fast => (Some(BaseType::Double), MemoryOrder::Volatile),
    get_double_acquire_fast => (Some(BaseType::Double), MemoryOrder::Acquire),
    get_double_opaque_fast => (Some(BaseType::Double), MemoryOrder::Opaque),
    get_float_fast => (Some(BaseType::Float), MemoryOrder::Plain),
    get_float_volatile_fast => (Some(BaseType::Float), MemoryOrder::Volatile),
    get_float_acquire_fast => (Some(BaseType::Float), MemoryOrder::Acquire),
    get_float_opaque_fast => (Some(BaseType::Float), MemoryOrder::Opaque),
    get_int_fast => (Some(BaseType::Int), MemoryOrder::Plain),
    get_int_volatile_fast => (Some(BaseType::Int), MemoryOrder::Volatile),
    get_int_acquire_fast => (Some(BaseType::Int), MemoryOrder::Acquire),
    get_int_opaque_fast => (Some(BaseType::Int), MemoryOrder::Opaque),
    get_long_fast => (Some(BaseType::Long), MemoryOrder::Plain),
    get_long_volatile_fast => (Some(BaseType::Long), MemoryOrder::Volatile),
    get_long_acquire_fast => (Some(BaseType::Long), MemoryOrder::Acquire),
    get_long_opaque_fast => (Some(BaseType::Long), MemoryOrder::Opaque),
    get_reference_fast => (None, MemoryOrder::Plain),
    get_reference_volatile_fast => (None, MemoryOrder::Volatile),
    get_reference_acquire_fast => (None, MemoryOrder::Acquire),
    get_reference_opaque_fast => (None, MemoryOrder::Opaque),
    get_short_fast => (Some(BaseType::Short), MemoryOrder::Plain),
    get_short_volatile_fast => (Some(BaseType::Short), MemoryOrder::Volatile),
    get_short_acquire_fast => (Some(BaseType::Short), MemoryOrder::Acquire),
    get_short_opaque_fast => (Some(BaseType::Short), MemoryOrder::Opaque),
}

define_unsafe_fast_putters! {
    put_boolean_fast => (Some(BaseType::Boolean), MemoryOrder::Plain),
    put_boolean_volatile_fast => (Some(BaseType::Boolean), MemoryOrder::Volatile),
    put_boolean_release_fast => (Some(BaseType::Boolean), MemoryOrder::Release),
    put_boolean_opaque_fast => (Some(BaseType::Boolean), MemoryOrder::Opaque),
    put_byte_fast => (Some(BaseType::Byte), MemoryOrder::Plain),
    put_byte_volatile_fast => (Some(BaseType::Byte), MemoryOrder::Volatile),
    put_byte_release_fast => (Some(BaseType::Byte), MemoryOrder::Release),
    put_byte_opaque_fast => (Some(BaseType::Byte), MemoryOrder::Opaque),
    put_char_fast => (Some(BaseType::Char), MemoryOrder::Plain),
    put_char_volatile_fast => (Some(BaseType::Char), MemoryOrder::Volatile),
    put_char_release_fast => (Some(BaseType::Char), MemoryOrder::Release),
    put_char_opaque_fast => (Some(BaseType::Char), MemoryOrder::Opaque),
    put_double_fast => (Some(BaseType::Double), MemoryOrder::Plain),
    put_double_volatile_fast => (Some(BaseType::Double), MemoryOrder::Volatile),
    put_double_release_fast => (Some(BaseType::Double), MemoryOrder::Release),
    put_double_opaque_fast => (Some(BaseType::Double), MemoryOrder::Opaque),
    put_float_fast => (Some(BaseType::Float), MemoryOrder::Plain),
    put_float_volatile_fast => (Some(BaseType::Float), MemoryOrder::Volatile),
    put_float_release_fast => (Some(BaseType::Float), MemoryOrder::Release),
    put_float_opaque_fast => (Some(BaseType::Float), MemoryOrder::Opaque),
    put_int_fast => (Some(BaseType::Int), MemoryOrder::Plain),
    put_int_volatile_fast => (Some(BaseType::Int), MemoryOrder::Volatile),
    put_int_release_fast => (Some(BaseType::Int), MemoryOrder::Release),
    put_int_opaque_fast => (Some(BaseType::Int), MemoryOrder::Opaque),
    put_long_fast => (Some(BaseType::Long), MemoryOrder::Plain),
    put_long_volatile_fast => (Some(BaseType::Long), MemoryOrder::Volatile),
    put_long_release_fast => (Some(BaseType::Long), MemoryOrder::Release),
    put_long_opaque_fast => (Some(BaseType::Long), MemoryOrder::Opaque),
    put_reference_fast => (None, MemoryOrder::Plain),
    put_reference_volatile_fast => (None, MemoryOrder::Volatile),
    put_reference_release_fast => (None, MemoryOrder::Release),
    put_reference_opaque_fast => (None, MemoryOrder::Opaque),
    put_short_fast => (Some(BaseType::Short), MemoryOrder::Plain),
    put_short_volatile_fast => (Some(BaseType::Short), MemoryOrder::Volatile),
    put_short_release_fast => (Some(BaseType::Short), MemoryOrder::Release),
    put_short_opaque_fast => (Some(BaseType::Short), MemoryOrder::Opaque),
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getBoolean(Ljava/lang/Object;J)Z",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_boolean_fast
)]
pub async fn get_boolean<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getBooleanVolatile(Ljava/lang/Object;J)Z",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_boolean_volatile_fast
)]
pub async fn get_boolean_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getBooleanAcquire(Ljava/lang/Object;J)Z",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_boolean_acquire_fast
)]
pub async fn get_boolean_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getBooleanOpaque(Ljava/lang/Object;J)Z",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_boolean_opaque_fast
)]
pub async fn get_boolean_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getByte(Ljava/lang/Object;J)B",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_byte_fast
)]
pub async fn get_byte<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Byte), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getByteVolatile(Ljava/lang/Object;J)B",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_byte_volatile_fast
)]
pub async fn get_byte_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Byte),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getByteAcquire(Ljava/lang/Object;J)B",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_byte_acquire_fast
)]
pub async fn get_byte_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Byte),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getByteOpaque(Ljava/lang/Object;J)B",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_byte_opaque_fast
)]
pub async fn get_byte_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Byte),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getChar(Ljava/lang/Object;J)C",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_char_fast
)]
pub async fn get_char<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Char), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getCharVolatile(Ljava/lang/Object;J)C",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_char_volatile_fast
)]
pub async fn get_char_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Char),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getCharAcquire(Ljava/lang/Object;J)C",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_char_acquire_fast
)]
pub async fn get_char_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Char),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getCharOpaque(Ljava/lang/Object;J)C",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_char_opaque_fast
)]
pub async fn get_char_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Char),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getDouble(Ljava/lang/Object;J)D",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_double_fast
)]
pub async fn get_double<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getDoubleVolatile(Ljava/lang/Object;J)D",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_double_volatile_fast
)]
pub async fn get_double_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getDoubleAcquire(Ljava/lang/Object;J)D",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_double_acquire_fast
)]
pub async fn get_double_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getDoubleOpaque(Ljava/lang/Object;J)D",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_double_opaque_fast
)]
pub async fn get_double_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getFloat(Ljava/lang/Object;J)F",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_float_fast
)]
pub async fn get_float<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getFloatVolatile(Ljava/lang/Object;J)F",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_float_volatile_fast
)]
pub async fn get_float_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getFloatAcquire(Ljava/lang/Object;J)F",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_float_acquire_fast
)]
pub async fn get_float_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getFloatOpaque(Ljava/lang/Object;J)F",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_float_opaque_fast
)]
pub async fn get_float_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getInt(Ljava/lang/Object;J)I",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_int_fast
)]
pub async fn get_int<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Int), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getIntVolatile(Ljava/lang/Object;J)I",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_int_volatile_fast
)]
pub async fn get_int_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Int),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getIntAcquire(Ljava/lang/Object;J)I",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_int_acquire_fast
)]
pub async fn get_int_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Int),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getIntOpaque(Ljava/lang/Object;J)I",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_int_opaque_fast
)]
pub async fn get_int_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Int), MemoryOrder::Opaque).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getLong(Ljava/lang/Object;J)J",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_long_fast
)]
pub async fn get_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, Some(BaseType::Long), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getLongVolatile(Ljava/lang/Object;J)J",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_long_volatile_fast
)]
pub async fn get_long_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Long),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getLongAcquire(Ljava/lang/Object;J)J",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_long_acquire_fast
)]
pub async fn get_long_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Long),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getLongOpaque(Ljava/lang/Object;J)J",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_long_opaque_fast
)]
pub async fn get_long_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Long),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getObject(Ljava/lang/Object;J)Ljava/lang/Object;",
    Equal(JAVA_11),
    fast_sync = get_reference_fast
)]
pub async fn get_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getObjectVolatile(Ljava/lang/Object;J)Ljava/lang/Object;",
    Equal(JAVA_11),
    fast_sync = get_reference_volatile_fast
)]
pub async fn get_object_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Volatile).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getObjectAcquire(Ljava/lang/Object;J)Ljava/lang/Object;",
    Equal(JAVA_11),
    fast_sync = get_reference_acquire_fast
)]
pub async fn get_object_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Acquire).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getObjectOpaque(Ljava/lang/Object;J)Ljava/lang/Object;",
    Equal(JAVA_11),
    fast_sync = get_reference_opaque_fast
)]
pub async fn get_object_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Opaque).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getReference(Ljava/lang/Object;J)Ljava/lang/Object;",
    GreaterThan(JAVA_11),
    fast_sync = get_reference_fast
)]
pub async fn get_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getReferenceVolatile(Ljava/lang/Object;J)Ljava/lang/Object;",
    GreaterThan(JAVA_11),
    fast_sync = get_reference_volatile_fast
)]
pub async fn get_reference_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Volatile).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getReferenceAcquire(Ljava/lang/Object;J)Ljava/lang/Object;",
    GreaterThan(JAVA_11),
    fast_sync = get_reference_acquire_fast
)]
pub async fn get_reference_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Acquire).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getReferenceOpaque(Ljava/lang/Object;J)Ljava/lang/Object;",
    GreaterThan(JAVA_11),
    fast_sync = get_reference_opaque_fast
)]
pub async fn get_reference_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(thread, parameters, None, MemoryOrder::Opaque).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getShort(Ljava/lang/Object;J)S",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_short_fast
)]
pub async fn get_short<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getShortVolatile(Ljava/lang/Object;J)S",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_short_volatile_fast
)]
pub async fn get_short_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getShortAcquire(Ljava/lang/Object;J)S",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_short_acquire_fast
)]
pub async fn get_short_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Acquire,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getShortOpaque(Ljava/lang/Object;J)S",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = get_short_opaque_fast
)]
pub async fn get_short_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putBoolean(Ljava/lang/Object;JZ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_boolean_fast
)]
pub async fn put_boolean<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putBooleanVolatile(Ljava/lang/Object;JZ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_boolean_volatile_fast
)]
pub async fn put_boolean_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putBooleanRelease(Ljava/lang/Object;JZ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_boolean_release_fast
)]
pub async fn put_boolean_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putBooleanOpaque(Ljava/lang/Object;JZ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_boolean_opaque_fast
)]
pub async fn put_boolean_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Boolean),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putByte(Ljava/lang/Object;JB)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_byte_fast
)]
pub async fn put_byte<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Byte), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putByteVolatile(Ljava/lang/Object;JB)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_byte_volatile_fast
)]
pub async fn put_byte_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Byte),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putByteRelease(Ljava/lang/Object;JB)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_byte_release_fast
)]
pub async fn put_byte_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Byte),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putByteOpaque(Ljava/lang/Object;JB)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_byte_opaque_fast
)]
pub async fn put_byte_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Byte),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putChar(Ljava/lang/Object;JC)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_char_fast
)]
pub async fn put_char<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Char), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putCharVolatile(Ljava/lang/Object;JC)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_char_volatile_fast
)]
pub async fn put_char_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Char),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putCharRelease(Ljava/lang/Object;JC)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_char_release_fast
)]
pub async fn put_char_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Char),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putCharOpaque(Ljava/lang/Object;JC)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_char_opaque_fast
)]
pub async fn put_char_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Char),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putDouble(Ljava/lang/Object;JD)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_double_fast
)]
pub async fn put_double<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putDoubleVolatile(Ljava/lang/Object;JD)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_double_volatile_fast
)]
pub async fn put_double_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putDoubleRelease(Ljava/lang/Object;JD)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_double_release_fast
)]
pub async fn put_double_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putDoubleOpaque(Ljava/lang/Object;JD)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_double_opaque_fast
)]
pub async fn put_double_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Double),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putFloat(Ljava/lang/Object;JF)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_float_fast
)]
pub async fn put_float<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putFloatVolatile(Ljava/lang/Object;JF)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_float_volatile_fast
)]
pub async fn put_float_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putFloatRelease(Ljava/lang/Object;JF)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_float_release_fast
)]
pub async fn put_float_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putFloatOpaque(Ljava/lang/Object;JF)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_float_opaque_fast
)]
pub async fn put_float_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Float),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putInt(Ljava/lang/Object;JI)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_int_fast
)]
pub async fn put_int<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Int), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putIntVolatile(Ljava/lang/Object;JI)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_int_volatile_fast
)]
pub async fn put_int_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Int),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putIntRelease(Ljava/lang/Object;JI)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_int_release_fast
)]
pub async fn put_int_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Int),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putIntOpaque(Ljava/lang/Object;JI)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_int_opaque_fast
)]
pub async fn put_int_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Int), MemoryOrder::Opaque).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putLong(Ljava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_long_fast
)]
pub async fn put_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, Some(BaseType::Long), MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putLongVolatile(Ljava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_long_volatile_fast
)]
pub async fn put_long_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Long),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putLongRelease(Ljava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_long_release_fast
)]
pub async fn put_long_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Long),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putLongOpaque(Ljava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_long_opaque_fast
)]
pub async fn put_long_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Long),
        MemoryOrder::Opaque,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putObject(Ljava/lang/Object;JLjava/lang/Object;)V",
    Equal(JAVA_11),
    fast_sync = put_reference_fast
)]
pub async fn put_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putObjectVolatile(Ljava/lang/Object;JLjava/lang/Object;)V",
    Equal(JAVA_11),
    fast_sync = put_reference_volatile_fast
)]
pub async fn put_object_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Volatile).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putObjectRelease(Ljava/lang/Object;JLjava/lang/Object;)V",
    Equal(JAVA_11),
    fast_sync = put_reference_release_fast
)]
pub async fn put_object_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Release).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putObjectOpaque(Ljava/lang/Object;JLjava/lang/Object;)V",
    Equal(JAVA_11),
    fast_sync = put_reference_opaque_fast
)]
pub async fn put_object_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Opaque).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putReference(Ljava/lang/Object;JLjava/lang/Object;)V",
    GreaterThan(JAVA_11),
    fast_sync = put_reference_fast
)]
pub async fn put_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Plain).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putReferenceVolatile(Ljava/lang/Object;JLjava/lang/Object;)V",
    GreaterThan(JAVA_11),
    fast_sync = put_reference_volatile_fast
)]
pub async fn put_reference_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Volatile).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putReferenceRelease(Ljava/lang/Object;JLjava/lang/Object;)V",
    GreaterThan(JAVA_11),
    fast_sync = put_reference_release_fast
)]
pub async fn put_reference_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Release).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putReferenceOpaque(Ljava/lang/Object;JLjava/lang/Object;)V",
    GreaterThan(JAVA_11),
    fast_sync = put_reference_opaque_fast
)]
pub async fn put_reference_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(thread, parameters, None, MemoryOrder::Opaque).await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putShort(Ljava/lang/Object;JS)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_short_fast
)]
pub async fn put_short<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Plain,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putShortVolatile(Ljava/lang/Object;JS)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_short_volatile_fast
)]
pub async fn put_short_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Volatile,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putShortRelease(Ljava/lang/Object;JS)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_short_release_fast
)]
pub async fn put_short_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Release,
    )
    .await
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.putShortOpaque(Ljava/lang/Object;JS)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = put_short_opaque_fast
)]
pub async fn put_short_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    put_reference_type(
        thread,
        parameters,
        Some(BaseType::Short),
        MemoryOrder::Opaque,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::{Object, Reference};
    use ristretto_types::JavaObject;

    #[test]
    fn test_memory_order_helpers() {
        assert_eq!(MemoryOrder::Plain.load_ordering(), Ordering::Relaxed);
        assert_eq!(MemoryOrder::Opaque.load_ordering(), Ordering::Relaxed);
        assert_eq!(MemoryOrder::Release.load_ordering(), Ordering::Relaxed);
        assert_eq!(MemoryOrder::Acquire.load_ordering(), Ordering::Acquire);
        assert_eq!(MemoryOrder::Volatile.load_ordering(), Ordering::SeqCst);

        assert_eq!(MemoryOrder::Plain.store_ordering(), Ordering::Relaxed);
        assert_eq!(MemoryOrder::Opaque.store_ordering(), Ordering::Relaxed);
        assert_eq!(MemoryOrder::Acquire.store_ordering(), Ordering::Relaxed);
        assert_eq!(MemoryOrder::Release.store_ordering(), Ordering::Release);
        assert_eq!(MemoryOrder::Volatile.store_ordering(), Ordering::SeqCst);

        assert!(!MemoryOrder::Plain.atomic_unaligned());
        assert!(MemoryOrder::Opaque.atomic_unaligned());
        assert!(MemoryOrder::Acquire.atomic_unaligned());
        assert!(MemoryOrder::Release.atomic_unaligned());
        assert!(MemoryOrder::Volatile.atomic_unaligned());
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_native_memory_all_types_and_fallbacks() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let addr = vm
            .native_memory()
            .allocate(64)
            .expect("native memory allocation");

        // Null base + None base_type => NullPointerException
        assert!(matches!(
            get_reference(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr)]),
            )
            .await,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));

        // Null base put_reference is a no-op
        assert_eq!(
            put_reference(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(addr),
                    Value::Object(None),
                ]),
            )
            .await?,
            None
        );

        // Write and read every primitive type through native memory
        put_boolean(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(addr), Value::Int(1)]),
        )
        .await?;
        assert_eq!(
            get_boolean(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr)]),
            )
            .await?,
            Some(Value::Int(1))
        );

        put_byte(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 1),
                Value::Int(-12),
            ]),
        )
        .await?;
        assert_eq!(
            get_byte(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr + 1)]),
            )
            .await?,
            Some(Value::Int(-12))
        );

        put_char(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 2),
                Value::Int(0x1234),
            ]),
        )
        .await?;
        assert_eq!(
            get_char(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr + 2)]),
            )
            .await?,
            Some(Value::Int(0x1234))
        );

        put_short(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 4),
                Value::Int(-321),
            ]),
        )
        .await?;
        assert_eq!(
            get_short(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr + 4)]),
            )
            .await?,
            Some(Value::Int(-321))
        );

        put_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 8),
                Value::Int(0x1234_5678),
            ]),
        )
        .await?;
        assert_eq!(
            get_int(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr + 8)]),
            )
            .await?,
            Some(Value::Int(0x1234_5678))
        );

        put_long(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 16),
                Value::Long(0x0102_0304_0506_0708),
            ]),
        )
        .await?;
        assert_eq!(
            get_long(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr + 16)]),
            )
            .await?,
            Some(Value::Long(0x0102_0304_0506_0708))
        );

        put_float(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 24),
                Value::Float(1.5),
            ]),
        )
        .await?;
        assert_eq!(
            get_float(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr + 24)]),
            )
            .await?,
            Some(Value::Float(1.5))
        );

        put_double(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 32),
                Value::Double(2.75),
            ]),
        )
        .await?;
        assert_eq!(
            get_double(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(addr + 32)]),
            )
            .await?,
            Some(Value::Double(2.75))
        );

        // Unallocated small-offset fallback returns offset or 0.0
        for (ty, expected) in [
            (BaseType::Boolean, Value::Int(7)),
            (BaseType::Byte, Value::Int(7)),
            (BaseType::Char, Value::Int(7)),
            (BaseType::Short, Value::Int(7)),
            (BaseType::Int, Value::Int(7)),
            (BaseType::Long, Value::Long(7)),
            (BaseType::Float, Value::Float(0.0)),
            (BaseType::Double, Value::Double(0.0)),
        ] {
            let got = get_reference_type(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(7)]),
                Some(ty),
                MemoryOrder::Plain,
            )
            .await?;
            assert_eq!(got, Some(expected));
        }

        vm.native_memory().free(addr);
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_primitive_array_all_async_variants_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let arr = Value::try_new_object(gc, Reference::from(vec![0i8; 32]))?;

        // Boolean variants
        for (put_fn, get_fn, val) in [
            (
                put_boolean(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(1)]),
                )
                .await?,
                get_boolean(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0)]),
                )
                .await?,
                1,
            ),
            (
                put_boolean_volatile(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(0)]),
                )
                .await?,
                get_boolean_volatile(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0)]),
                )
                .await?,
                0,
            ),
            (
                put_boolean_release(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(1)]),
                )
                .await?,
                get_boolean_acquire(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0)]),
                )
                .await?,
                1,
            ),
            (
                put_boolean_opaque(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(0)]),
                )
                .await?,
                get_boolean_opaque(
                    thread.clone(),
                    Parameters::new(vec![arr.clone(), Value::Long(0)]),
                )
                .await?,
                0,
            ),
        ] {
            assert_eq!(put_fn, None);
            assert_eq!(get_fn, Some(Value::Int(val)));
        }

        // Byte variants
        put_byte(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(1), Value::Int(-5)]),
        )
        .await?;
        assert_eq!(
            get_byte(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(1)])
            )
            .await?,
            Some(Value::Int(-5))
        );
        put_byte_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(1), Value::Int(6)]),
        )
        .await?;
        assert_eq!(
            get_byte_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(1)])
            )
            .await?,
            Some(Value::Int(6))
        );
        put_byte_release(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(1), Value::Int(-7)]),
        )
        .await?;
        assert_eq!(
            get_byte_acquire(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(1)])
            )
            .await?,
            Some(Value::Int(-7))
        );
        put_byte_opaque(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(1), Value::Int(8)]),
        )
        .await?;
        assert_eq!(
            get_byte_opaque(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(1)])
            )
            .await?,
            Some(Value::Int(8))
        );

        // Errors on primitive array: invalid base_type (None), OOB get/put, invalid value type
        assert!(matches!(
            get_reference(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await,
            Err(InternalError(_))
        ));
        assert!(matches!(
            get_byte(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(64)])
            )
            .await,
            Err(ristretto_types::Error::JavaError(
                ArrayIndexOutOfBoundsException { .. }
            ))
        ));
        assert!(matches!(
            put_int(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(30), Value::Int(1)])
            )
            .await,
            Err(ristretto_types::Error::JavaError(
                ArrayIndexOutOfBoundsException { .. }
            ))
        ));
        assert!(matches!(
            put_reference(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0), Value::Object(None)])
            )
            .await,
            Err(InternalError(_))
        ));
        assert!(matches!(
            put_int(
                thread,
                Parameters::new(vec![arr, Value::Long(0), Value::Long(1)])
            )
            .await,
            Err(InternalError(_))
        ));
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_primitive_array_char_short_int_long_float_double_variants() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let arr = Value::try_new_object(gc, Reference::from(vec![0i8; 64]))?;

        // Char
        put_char(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(65)]),
        )
        .await?;
        assert_eq!(
            get_char(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Int(65))
        );
        put_char_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(66)]),
        )
        .await?;
        assert_eq!(
            get_char_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Int(66))
        );
        put_char_release(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(67)]),
        )
        .await?;
        assert_eq!(
            get_char_acquire(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Int(67))
        );
        put_char_opaque(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(68)]),
        )
        .await?;
        assert_eq!(
            get_char_opaque(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Int(68))
        );

        // Short
        put_short(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(4), Value::Int(-10)]),
        )
        .await?;
        assert_eq!(
            get_short(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(4)])
            )
            .await?,
            Some(Value::Int(-10))
        );
        put_short_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(4), Value::Int(-20)]),
        )
        .await?;
        assert_eq!(
            get_short_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(4)])
            )
            .await?,
            Some(Value::Int(-20))
        );
        put_short_release(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(4), Value::Int(-30)]),
        )
        .await?;
        assert_eq!(
            get_short_acquire(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(4)])
            )
            .await?,
            Some(Value::Int(-30))
        );
        put_short_opaque(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(4), Value::Int(-40)]),
        )
        .await?;
        assert_eq!(
            get_short_opaque(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(4)])
            )
            .await?,
            Some(Value::Int(-40))
        );

        // Int
        put_int(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Int(11)]),
        )
        .await?;
        assert_eq!(
            get_int(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Int(11))
        );
        put_int_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Int(22)]),
        )
        .await?;
        assert_eq!(
            get_int_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Int(22))
        );
        put_int_release(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Int(33)]),
        )
        .await?;
        assert_eq!(
            get_int_acquire(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Int(33))
        );
        put_int_opaque(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Int(44)]),
        )
        .await?;
        assert_eq!(
            get_int_opaque(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Int(44))
        );
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_primitive_array_long_float_double_variants() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let arr = Value::try_new_object(gc, Reference::from(vec![0i8; 64]))?;

        // Long
        put_long(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Long(100)]),
        )
        .await?;
        assert_eq!(
            get_long(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Long(100))
        );
        put_long_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Long(200)]),
        )
        .await?;
        assert_eq!(
            get_long_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Long(200))
        );
        put_long_release(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Long(300)]),
        )
        .await?;
        assert_eq!(
            get_long_acquire(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Long(300))
        );
        put_long_opaque(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Long(400)]),
        )
        .await?;
        assert_eq!(
            get_long_opaque(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)])
            )
            .await?,
            Some(Value::Long(400))
        );

        // Float
        put_float(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Float(1.0)]),
        )
        .await?;
        assert_eq!(
            get_float(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Float(1.0))
        );
        put_float_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Float(2.0)]),
        )
        .await?;
        assert_eq!(
            get_float_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Float(2.0))
        );
        put_float_release(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Float(3.0)]),
        )
        .await?;
        assert_eq!(
            get_float_acquire(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Float(3.0))
        );
        put_float_opaque(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Float(4.0)]),
        )
        .await?;
        assert_eq!(
            get_float_opaque(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)])
            )
            .await?,
            Some(Value::Float(4.0))
        );

        // Double
        put_double(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(16), Value::Double(1.25)]),
        )
        .await?;
        assert_eq!(
            get_double(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(16)])
            )
            .await?,
            Some(Value::Double(1.25))
        );
        put_double_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(16), Value::Double(2.25)]),
        )
        .await?;
        assert_eq!(
            get_double_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(16)])
            )
            .await?,
            Some(Value::Double(2.25))
        );
        put_double_release(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(16), Value::Double(3.25)]),
        )
        .await?;
        assert_eq!(
            get_double_acquire(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(16)])
            )
            .await?,
            Some(Value::Double(3.25))
        );
        put_double_opaque(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(16), Value::Double(4.25)]),
        )
        .await?;
        assert_eq!(
            get_double_opaque(thread, Parameters::new(vec![arr, Value::Long(16)])).await?,
            Some(Value::Double(4.25))
        );
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_object_and_reference_array_variants_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let obj_cls = thread.class("java/lang/Object").await?;
        let arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let elem = Value::from_object(gc, Object::new(obj_cls)?);
        let obj_arr = Value::try_new_object(
            gc,
            Reference::try_from((arr_cls, vec![Value::Object(None); 2]))?,
        )?;

        put_object(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_object(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(0)]),
            )
            .await?
            .is_some()
        );

        put_object_volatile(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_object_volatile(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(0)]),
            )
            .await?
            .is_some()
        );

        put_object_release(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_object_acquire(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(0)]),
            )
            .await?
            .is_some()
        );

        put_object_opaque(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_object_opaque(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(0)]),
            )
            .await?
            .is_some()
        );

        put_reference(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_reference(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(0)]),
            )
            .await?
            .is_some()
        );

        put_reference_opaque(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_reference_opaque(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(0)]),
            )
            .await?
            .is_some()
        );

        put_reference_release(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;

        // OOB read and write on reference array + invalid non-object value write
        let oob = i64::try_from(10 * REFERENCE_SIZE)?;
        assert!(matches!(
            get_reference(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(oob)]),
            )
            .await,
            Err(ristretto_types::Error::JavaError(
                ArrayIndexOutOfBoundsException { .. }
            ))
        ));
        assert!(matches!(
            put_reference(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(oob), elem]),
            )
            .await,
            Err(ristretto_types::Error::JavaError(
                ArrayIndexOutOfBoundsException { .. }
            ))
        ));
        assert!(matches!(
            put_int(
                thread,
                Parameters::new(vec![obj_arr, Value::Long(0), Value::Int(5)]),
            )
            .await,
            Err(InternalError(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_instance_object_all_primitive_and_ref_fields() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let cases: [(&str, BaseType, Value); 8] = [
            ("java/lang/Boolean", BaseType::Boolean, Value::Int(1)),
            ("java/lang/Byte", BaseType::Byte, Value::Int(-9)),
            ("java/lang/Character", BaseType::Char, Value::Int(90)),
            ("java/lang/Short", BaseType::Short, Value::Int(-1234)),
            ("java/lang/Integer", BaseType::Int, Value::Int(123_456)),
            ("java/lang/Float", BaseType::Float, Value::Float(3.5)),
            ("java/lang/Long", BaseType::Long, Value::Long(987_654_321)),
            ("java/lang/Double", BaseType::Double, Value::Double(6.25)),
        ];

        for (class_name, base_type, expected) in cases {
            let cls = thread.class(class_name).await?;
            let off = i64::try_from(cls.object_field_byte_offset("value")?)?;
            let obj = Value::from_object(gc, Object::new(cls)?);
            put_reference_type(
                thread.clone(),
                Parameters::new(vec![obj.clone(), Value::Long(off), expected.clone()]),
                Some(base_type),
                MemoryOrder::Volatile,
            )
            .await?;
            let got = get_reference_type(
                thread.clone(),
                Parameters::new(vec![obj, Value::Long(off)]),
                Some(base_type),
                MemoryOrder::Volatile,
            )
            .await?;
            assert_eq!(got, Some(expected));
        }

        // Instance object reference field + invalid offset & mismatched value type errors
        let holder_cls = thread
            .class("java/util/concurrent/atomic/AtomicReference")
            .await?;
        let ref_off = i64::try_from(holder_cls.object_field_byte_offset("value")?)?;
        let holder = Value::from_object(gc, Object::new(holder_cls)?);
        let target = Value::from_object(gc, Object::new(thread.class("java/lang/Object").await?)?);
        put_reference(
            thread.clone(),
            Parameters::new(vec![holder.clone(), Value::Long(ref_off), target]),
        )
        .await?;
        assert!(
            get_reference(
                thread.clone(),
                Parameters::new(vec![holder.clone(), Value::Long(ref_off)]),
            )
            .await?
            .is_some()
        );

        assert!(matches!(
            get_reference(
                thread.clone(),
                Parameters::new(vec![holder.clone(), Value::Long(9999)]),
            )
            .await,
            Err(InternalError(_))
        ));
        assert!(matches!(
            put_reference(
                thread.clone(),
                Parameters::new(vec![holder.clone(), Value::Long(9999), Value::Object(None)]),
            )
            .await,
            Err(InternalError(_))
        ));
        let Value::Object(Some(holder_gc)) = &holder else {
            return Err(InternalError("expected object".into()));
        };
        assert!(matches!(
            put_non_static_borrowed(
                BorrowedObject::from_gc_object(holder_gc),
                usize::try_from(ref_off)?,
                Some(BaseType::Int),
                BorrowedValue::Long(0),
                MemoryOrder::Plain,
            ),
            Err(InternalError(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field_volatile_and_non_volatile() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let integer_cls = thread.class("java/lang/Integer").await?;
        let integer_mirror = integer_cls.to_object(&thread).await?;
        let field = integer_cls.declared_field("MIN_VALUE")?;
        let slot = i64::try_from(integer_cls.field_storage_slot(&field)?)?;
        let static_off = slot | STATIC_FIELD_OFFSET_MASK;

        let got = get_int(
            thread.clone(),
            Parameters::new(vec![integer_mirror.clone(), Value::Long(static_off)]),
        )
        .await?;
        assert_eq!(got, Some(Value::Int(i32::MIN)));

        // Fast paths return Ok(None) for static field offsets
        let Value::Object(Some(mirror_gc)) = &integer_mirror else {
            return Err(InternalError("expected mirror".into()));
        };
        let borrowed = BorrowedObject::from_gc_object(mirror_gc);
        assert!(
            get_int_fast(
                &thread,
                &[
                    BorrowedValue::Object(None),
                    BorrowedValue::Object(Some(borrowed)),
                    BorrowedValue::Long(static_off),
                ],
            )?
            .is_none()
        );
        assert!(
            put_int_fast(
                &thread,
                &[
                    BorrowedValue::Object(None),
                    BorrowedValue::Object(Some(borrowed)),
                    BorrowedValue::Long(static_off),
                    BorrowedValue::Int(i32::MIN),
                ],
            )?
            .is_none()
        );

        // Write back same value through static put path (non-volatile)
        put_int(
            thread.clone(),
            Parameters::new(vec![
                integer_mirror,
                Value::Long(static_off),
                Value::Int(i32::MIN),
            ]),
        )
        .await?;

        // Volatile static field on java/lang/System (e.g., props or similar) or synthetic class
        let system_cls = thread.class("java/lang/System").await?;
        if let Some(vol_field) = system_cls.declared_fields().into_iter().find(|f| {
            f.access_flags().contains(FieldAccessFlags::STATIC)
                && f.access_flags().contains(FieldAccessFlags::VOLATILE)
        }) {
            let sys_mirror = system_cls.to_object(&thread).await?;
            let vol_slot = i64::try_from(system_cls.field_storage_slot(&vol_field)?)?;
            let vol_off = vol_slot | STATIC_FIELD_OFFSET_MASK;
            let orig = get_reference(
                thread.clone(),
                Parameters::new(vec![sys_mirror.clone(), Value::Long(vol_off)]),
            )
            .await?
            .expect("orig");
            put_reference(
                thread,
                Parameters::new(vec![sys_mirror, Value::Long(vol_off), orig]),
            )
            .await?;
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_all_fast_getters_and_putters() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let arr = Value::try_new_object(gc, Reference::from(vec![0i8; 64]))?;
        let Value::Object(Some(arr_gc)) = &arr else {
            return Err(InternalError("expected byte array".into()));
        };
        let b = BorrowedValue::Object(Some(BorrowedObject::from_gc_object(arr_gc)));
        let r = BorrowedValue::Object(None);

        // Wrong arity returns Ok(None)
        assert!(get_int_fast(&thread, &[])?.is_none());
        assert!(put_int_fast(&thread, &[])?.is_none());

        // Null base native memory fast path (including invalid type error and None object no-op)
        let addr = vm.native_memory().allocate(64).expect("alloc");
        assert!(
            put_boolean_fast(
                &thread,
                &[r, r, BorrowedValue::Long(addr), BorrowedValue::Int(1)]
            )?
            .is_some()
        );
        assert!(
            put_byte_fast(
                &thread,
                &[r, r, BorrowedValue::Long(addr + 1), BorrowedValue::Int(2)]
            )?
            .is_some()
        );
        assert!(
            put_char_fast(
                &thread,
                &[r, r, BorrowedValue::Long(addr + 2), BorrowedValue::Int(3)]
            )?
            .is_some()
        );
        assert!(
            put_short_fast(
                &thread,
                &[r, r, BorrowedValue::Long(addr + 4), BorrowedValue::Int(4)]
            )?
            .is_some()
        );
        assert!(
            put_int_fast(
                &thread,
                &[r, r, BorrowedValue::Long(addr + 8), BorrowedValue::Int(5)]
            )?
            .is_some()
        );
        assert!(
            put_long_fast(
                &thread,
                &[r, r, BorrowedValue::Long(addr + 16), BorrowedValue::Long(6)]
            )?
            .is_some()
        );
        assert!(
            put_float_fast(
                &thread,
                &[
                    r,
                    r,
                    BorrowedValue::Long(addr + 24),
                    BorrowedValue::Float(7.0)
                ]
            )?
            .is_some()
        );
        assert!(
            put_double_fast(
                &thread,
                &[
                    r,
                    r,
                    BorrowedValue::Long(addr + 32),
                    BorrowedValue::Double(8.0)
                ]
            )?
            .is_some()
        );
        assert!(put_reference_fast(&thread, &[r, r, BorrowedValue::Long(addr), r])?.is_some());
        assert!(
            put_int_fast(
                &thread,
                &[r, r, BorrowedValue::Long(addr), BorrowedValue::Long(0)]
            )
            .is_err()
        );
        assert!(get_int_fast(&thread, &[r, r, BorrowedValue::Long(addr + 8)])?.is_some());
        vm.native_memory().free(addr);

        // Exercise all 32 primitive fast putters + 32 primitive fast getters on byte[]
        let o0 = BorrowedValue::Long(0);
        for f in [
            put_boolean_fast,
            put_boolean_volatile_fast,
            put_boolean_release_fast,
            put_boolean_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Int(1)])?.is_some());
        }
        for f in [
            get_boolean_fast,
            get_boolean_volatile_fast,
            get_boolean_acquire_fast,
            get_boolean_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }
        for f in [
            put_byte_fast,
            put_byte_volatile_fast,
            put_byte_release_fast,
            put_byte_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Int(2)])?.is_some());
        }
        for f in [
            get_byte_fast,
            get_byte_volatile_fast,
            get_byte_acquire_fast,
            get_byte_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }
        for f in [
            put_char_fast,
            put_char_volatile_fast,
            put_char_release_fast,
            put_char_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Int(3)])?.is_some());
        }
        for f in [
            get_char_fast,
            get_char_volatile_fast,
            get_char_acquire_fast,
            get_char_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }
        for f in [
            put_short_fast,
            put_short_volatile_fast,
            put_short_release_fast,
            put_short_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Int(4)])?.is_some());
        }
        for f in [
            get_short_fast,
            get_short_volatile_fast,
            get_short_acquire_fast,
            get_short_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }
        for f in [
            put_int_fast,
            put_int_volatile_fast,
            put_int_release_fast,
            put_int_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Int(5)])?.is_some());
        }
        for f in [
            get_int_fast,
            get_int_volatile_fast,
            get_int_acquire_fast,
            get_int_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }
        for f in [
            put_long_fast,
            put_long_volatile_fast,
            put_long_release_fast,
            put_long_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Long(6)])?.is_some());
        }
        for f in [
            get_long_fast,
            get_long_volatile_fast,
            get_long_acquire_fast,
            get_long_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }
        for f in [
            put_float_fast,
            put_float_volatile_fast,
            put_float_release_fast,
            put_float_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Float(7.0)])?.is_some());
        }
        for f in [
            get_float_fast,
            get_float_volatile_fast,
            get_float_acquire_fast,
            get_float_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }
        for f in [
            put_double_fast,
            put_double_volatile_fast,
            put_double_release_fast,
            put_double_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0, BorrowedValue::Double(8.0)])?.is_some());
        }
        for f in [
            get_double_fast,
            get_double_volatile_fast,
            get_double_acquire_fast,
            get_double_opaque_fast,
        ] {
            assert!(f(&thread, &[r, b, o0])?.is_some());
        }

        // Exercise all 4 reference fast putters + 4 reference fast getters on Object[]
        let arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let obj_arr = Value::try_new_object(
            gc,
            Reference::try_from((arr_cls, vec![Value::Object(None); 2]))?,
        )?;
        let Value::Object(Some(obj_arr_gc)) = &obj_arr else {
            return Err(InternalError("expected obj array".into()));
        };
        let ob = BorrowedValue::Object(Some(BorrowedObject::from_gc_object(obj_arr_gc)));
        for f in [
            put_reference_fast,
            put_reference_volatile_fast,
            put_reference_release_fast,
            put_reference_opaque_fast,
        ] {
            assert!(f(&thread, &[r, ob, o0, r])?.is_some());
        }
        for f in [
            get_reference_fast,
            get_reference_volatile_fast,
            get_reference_acquire_fast,
            get_reference_opaque_fast,
        ] {
            assert!(f(&thread, &[r, ob, o0])?.is_some());
        }
        Ok(())
    }
}
