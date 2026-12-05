use super::mode::{AccessMode, ByteArrayViewKind};
use crate::bounds;
use ristretto_classfile::JAVA_11;
use ristretto_classloader::{FlatReference, FlatReferenceMut, Value};
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{
    ArrayIndexOutOfBoundsException, ClassCastException, NullPointerException,
};
use ristretto_types::{JavaObject, Result, Thread, VM};
use std::sync::Arc;

fn valid_byte_array_view_index(index: i32, length: usize, byte_size: usize) -> Option<usize> {
    let valid_length = length.saturating_sub(byte_size - 1);
    let idx = usize::try_from(index).ok()?;
    (idx < valid_length).then_some(idx)
}

async fn byte_array_view_oob_error<T: Thread + 'static>(
    thread: &Arc<T>,
    index: i32,
    length: usize,
    byte_size: usize,
) -> ristretto_types::Error {
    let valid_length = length.saturating_sub(byte_size - 1);
    let is_java_11 = thread
        .vm()
        .is_ok_and(|vm| vm.java_class_file_version() <= &JAVA_11);
    if is_java_11 {
        // JDK 11 passes a null formatter to Preconditions.checkIndex, throwing
        // IndexOutOfBoundsException rather than ArrayIndexOutOfBoundsException.
        let message = format!("Index {index} out of bounds for length {valid_length}");
        if let Ok(message_value) = message.to_object(thread).await
            && let Ok(throwable) = thread
                .object(
                    "java/lang/IndexOutOfBoundsException",
                    "Ljava/lang/String;",
                    &[message_value],
                )
                .await
        {
            return ristretto_types::Error::Throwable(throwable);
        }
    }
    ArrayIndexOutOfBoundsException {
        index,
        length: valid_length,
    }
    .into()
}

fn decode_byte_array_view(
    kind: ByteArrayViewKind,
    big_endian: bool,
    slice: &[u8],
) -> Result<Value> {
    match kind {
        ByteArrayViewKind::Short => {
            let bytes: [u8; 2] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view short slice".into()))?;
            let value = if big_endian {
                i16::from_be_bytes(bytes)
            } else {
                i16::from_le_bytes(bytes)
            };
            Ok(Value::Int(i32::from(value)))
        }
        ByteArrayViewKind::Char => {
            let bytes: [u8; 2] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view char slice".into()))?;
            let value = if big_endian {
                u16::from_be_bytes(bytes)
            } else {
                u16::from_le_bytes(bytes)
            };
            Ok(Value::Int(i32::from(value)))
        }
        ByteArrayViewKind::Int => {
            let bytes: [u8; 4] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view int slice".into()))?;
            let value = if big_endian {
                i32::from_be_bytes(bytes)
            } else {
                i32::from_le_bytes(bytes)
            };
            Ok(Value::Int(value))
        }
        ByteArrayViewKind::Long => {
            let bytes: [u8; 8] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view long slice".into()))?;
            let value = if big_endian {
                i64::from_be_bytes(bytes)
            } else {
                i64::from_le_bytes(bytes)
            };
            Ok(Value::Long(value))
        }
        ByteArrayViewKind::Float => {
            let bytes: [u8; 4] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view float slice".into()))?;
            let bits = if big_endian {
                u32::from_be_bytes(bytes)
            } else {
                u32::from_le_bytes(bytes)
            };
            Ok(Value::Float(f32::from_bits(bits)))
        }
        ByteArrayViewKind::Double => {
            let bytes: [u8; 8] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view double slice".into()))?;
            let bits = if big_endian {
                u64::from_be_bytes(bytes)
            } else {
                u64::from_le_bytes(bytes)
            };
            Ok(Value::Double(f64::from_bits(bits)))
        }
    }
}

fn encode_byte_array_view(
    kind: ByteArrayViewKind,
    big_endian: bool,
    operand: &Value,
    slice: &mut [u8],
) -> Result<()> {
    match kind {
        ByteArrayViewKind::Short => {
            #[expect(clippy::cast_possible_truncation)]
            let value = operand.as_i32()? as i16;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Char => {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let value = operand.as_i32()? as u16;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Int => {
            let value = operand.as_i32()?;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Long => {
            let value = operand.as_i64()?;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Float => {
            let bits = operand.as_f32()?.to_bits();
            let bytes = if big_endian {
                bits.to_be_bytes()
            } else {
                bits.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Double => {
            let bits = operand.as_f64()?.to_bits();
            let bytes = if big_endian {
                bits.to_be_bytes()
            } else {
                bits.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
    }
    Ok(())
}

pub(super) async fn dispatch_byte_array_view<T: Thread + 'static>(
    thread: &Arc<T>,
    mode: AccessMode,
    kind: ByteArrayViewKind,
    big_endian: bool,
    args: &[Value],
) -> Result<Option<Value>> {
    let [target, index, operands @ ..] = args else {
        return Err(InternalError(
            "Missing VarHandle byte array view coordinates".into(),
        ));
    };
    if target.is_null() {
        return Err(NullPointerException(None).into());
    }
    let index = index.as_i32()?;
    let byte_size = kind.byte_size();

    match mode {
        AccessMode::Get => {
            let oob_len = {
                let reference = target.as_reference()?;
                let bytes = match &*reference {
                    FlatReference::ByteArray(_) => reference
                        .as_bytes()
                        .ok_or_else(|| InternalError("Expected byte array".into()))?,
                    other => {
                        return Err(ClassCastException {
                            source_class_name: other.class_name()?.replace('/', "."),
                            target_class_name: "[B".to_owned(),
                        }
                        .into());
                    }
                };
                if let Some(idx) = valid_byte_array_view_index(index, bytes.len(), byte_size) {
                    let slice = bounds::range(bytes, idx..idx + byte_size, "byte array view read")?;
                    let value = decode_byte_array_view(kind, big_endian, slice)?;
                    return Ok(Some(value));
                }
                bytes.len()
            };
            Err(byte_array_view_oob_error(thread, index, oob_len, byte_size).await)
        }
        AccessMode::Set => {
            let operand = operands
                .last()
                .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
            let oob_len = {
                let mut reference = target.as_reference_mut()?;
                if !matches!(&*reference, FlatReferenceMut::ByteArray(_)) {
                    drop(reference);
                    let source_class_name = target.as_reference()?.class_name()?.replace('/', ".");
                    return Err(ClassCastException {
                        source_class_name,
                        target_class_name: "[B".to_owned(),
                    }
                    .into());
                }
                let bytes = reference
                    .as_bytes_mut()
                    .ok_or_else(|| InternalError("Expected byte array".into()))?;
                if let Some(idx) = valid_byte_array_view_index(index, bytes.len(), byte_size) {
                    let slice =
                        bounds::range_mut(bytes, idx..idx + byte_size, "byte array view write")?;
                    encode_byte_array_view(kind, big_endian, operand, slice)?;
                    return Ok(None);
                }
                bytes.len()
            };
            Err(byte_array_view_oob_error(thread, index, oob_len, byte_size).await)
        }
        _ => Err(InternalError(format!(
            "Unsupported byte array view fast-path mode: {mode:?}"
        ))),
    }
}
