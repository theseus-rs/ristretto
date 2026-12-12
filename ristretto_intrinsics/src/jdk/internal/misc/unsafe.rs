pub(crate) mod cas;
pub(crate) mod class_ops;
pub(crate) mod field_access;
pub(crate) mod memory;
pub(crate) mod system;
#[cfg(test)]
mod tests;

pub use cas::*;
pub use class_ops::*;
pub use field_access::*;
pub use memory::*;
pub use system::*;

use ristretto_classfile::{BaseType, FieldType};
use ristretto_classloader::{Field, FlatObjectView, Value};
use ristretto_types::Error::InternalError;
use ristretto_types::Result;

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

fn store_instance_field_word_ordered(
    object: &mut FlatObjectView<'_>,
    slot: usize,
    value: Value,
    ordering: std::sync::atomic::Ordering,
) -> Result<()> {
    let layout = object.class().object_field_layout()?;
    let field = layout
        .get(slot)
        .ok_or_else(|| InternalError(format!("Invalid field slot {slot}")))?;
    let value = checked_field_word(field, value)?;
    drop(layout);
    Ok(object.set_value_at_slot_ordered(slot, value, ordering)?)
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
