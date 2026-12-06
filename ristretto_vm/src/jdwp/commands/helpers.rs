//! Shared value decoding, invocation, and thread inspection helpers for JDWP commands.

use super::JdwpSession;
use crate::jdwp::ids::IdRegistry;
use crate::jdwp::protocol::{PacketReader, PacketWriter, error_code, tag};
use crate::jvmti::{JvmtiError, PendingThreadAction, SuspendedInvokeError, SuspendedInvokeRequest};
use ristretto_classfile::{BaseType, FieldType};
use ristretto_classloader::{Class, Method, Value};
use std::sync::Arc;
use tokio::sync::oneshot;

pub(super) fn map_jvmti_error(error: JvmtiError) -> u16 {
    u16::try_from(error.code()).unwrap_or(error_code::INTERNAL)
}

pub(super) async fn invoke_on_suspended_thread(
    session: &Arc<JdwpSession>,
    thread_obj_id: u64,
    class: Arc<Class>,
    method: Arc<Method>,
    arguments: Vec<Value>,
    single_threaded: bool,
) -> Result<(Option<Value>, Option<Value>), u16> {
    let tid = session
        .ids
        .thread_id_for_object_id(thread_obj_id)
        .ok_or(error_code::INVALID_THREAD)?;
    let ts = session.vm.jvmti_manager().thread_state(tid);
    if ts.suspend_count() == 0 {
        return Err(error_code::THREAD_NOT_SUSPENDED);
    }

    let (reply_tx, reply_rx) = oneshot::channel();
    ts.push_action(PendingThreadAction::Invoke(SuspendedInvokeRequest {
        class,
        method,
        arguments,
        single_threaded,
        reply: reply_tx,
    }));

    match reply_rx.await {
        Ok(Ok(val)) => Ok((val, None)),
        Ok(Err(SuspendedInvokeError::Exception(exc))) => Ok((None, Some(exc))),
        Ok(Err(SuspendedInvokeError::Internal(_))) | Err(_) => Err(error_code::INTERNAL),
    }
}

pub(super) fn write_exception_tagged_id(
    writer: &mut PacketWriter,
    exc: Option<&Value>,
    ids: &IdRegistry,
) {
    match exc {
        Some(val) if !val.is_null() => {
            writer.write_tagged_object_id(IdRegistry::tag_for_object(val), ids.object_id(val));
        }
        _ => {
            writer.write_tagged_object_id(tag::OBJECT, 0);
        }
    }
}

pub(super) fn read_tagged_arguments(
    reader: &mut PacketReader<'_>,
    ids: &IdRegistry,
) -> Result<Vec<Value>, u16> {
    let count = reader
        .read_i32()
        .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let (_tag, val) = read_tagged_value(reader, ids)?;
        args.push(val);
    }
    Ok(args)
}

pub(super) fn read_tagged_value(
    reader: &mut PacketReader<'_>,
    ids: &IdRegistry,
) -> Result<(u8, Value), u16> {
    let value_tag = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let val = read_untagged_by_tag(reader, value_tag, ids)?;
    Ok((value_tag, val))
}

pub(super) fn read_untagged_value(
    reader: &mut PacketReader<'_>,
    field_type: &FieldType,
    ids: &IdRegistry,
) -> Result<Value, u16> {
    let value_tag = match field_type {
        FieldType::Base(BaseType::Boolean) => tag::BOOLEAN,
        FieldType::Base(BaseType::Byte) => tag::BYTE,
        FieldType::Base(BaseType::Char) => tag::CHAR,
        FieldType::Base(BaseType::Short) => tag::SHORT,
        FieldType::Base(BaseType::Int) => tag::INT,
        FieldType::Base(BaseType::Long) => tag::LONG,
        FieldType::Base(BaseType::Float) => tag::FLOAT,
        FieldType::Base(BaseType::Double) => tag::DOUBLE,
        FieldType::Object(_) => tag::OBJECT,
        FieldType::Array(_) => tag::ARRAY,
    };
    read_untagged_by_tag(reader, value_tag, ids)
}

pub(super) fn read_untagged_by_tag(
    reader: &mut PacketReader<'_>,
    value_tag: u8,
    ids: &IdRegistry,
) -> Result<Value, u16> {
    match value_tag {
        tag::BOOLEAN => Ok(Value::Int(i32::from(
            reader
                .read_bool()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::BYTE => Ok(Value::Int(i32::from(
            reader.read_i8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::CHAR => Ok(Value::Int(i32::from(
            reader
                .read_u16()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::SHORT => Ok(Value::Int(i32::from(
            reader
                .read_i16()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::INT => Ok(Value::Int(
            reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::LONG => Ok(Value::Long(
            reader
                .read_i64()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::FLOAT => Ok(Value::Float(
            reader
                .read_f32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::DOUBLE => Ok(Value::Double(
            reader
                .read_f64()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::VOID => Ok(Value::Unused),
        tag::OBJECT
        | tag::ARRAY
        | tag::STRING
        | tag::THREAD
        | tag::THREAD_GROUP
        | tag::CLASS_LOADER
        | tag::CLASS_OBJECT => {
            let id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            ids.get_object(id).ok_or(error_code::INVALID_OBJECT)
        }
        _ => Err(error_code::INVALID_TAG),
    }
}

pub(super) fn read_thread_group_value(thread_obj: &Value) -> Option<Value> {
    let obj = thread_obj.as_object_ref().ok()?;
    if let Ok(holder) = obj.value("holder")
        && let Ok(holder_obj) = holder.as_object_ref()
        && let Ok(group) = holder_obj.value("group")
        && !group.is_null()
    {
        return Some(group);
    }
    obj.value("group").ok().filter(|v| !v.is_null())
}

pub(super) fn is_virtual_thread_object(thread_obj: &Value) -> bool {
    thread_obj
        .as_object_ref()
        .is_ok_and(|o| o.class().name() == "java/lang/VirtualThread")
}
