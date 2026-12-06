//! JDWP object, string, and array reference command set handlers (sets 9, 10, 13).

use super::helpers::{
    invoke_on_suspended_thread, map_jvmti_error, read_tagged_arguments, read_untagged_by_tag,
    read_untagged_value, write_exception_tagged_id,
};
use super::{CmdResult, JdwpSession};
use crate::jdwp::events::{write_tagged_return_value, write_tagged_value};
use crate::jdwp::ids::IdRegistry;
use crate::jdwp::protocol::{PacketReader, PacketWriter, error_code, invoke_options, tag};
use ristretto_classloader::Value;
use std::sync::Arc;
use std::sync::atomic::Ordering;

// ---------------------------------------------------------------------------
// Set 9: ObjectReference
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
pub(super) async fn handle_object_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let object_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let mut writer = PacketWriter::new();

    if command == 9 {
        // IsCollected
        writer.write_bool(object_id == 0 || session.ids.get_object(object_id).is_none());
        return Ok(writer);
    }

    if object_id == 0 {
        return Err(error_code::INVALID_OBJECT);
    }
    let object_val = session
        .ids
        .get_object(object_id)
        .ok_or(error_code::INVALID_OBJECT)?;
    let Value::Object(Some(gc_obj)) = &object_val else {
        return Err(error_code::INVALID_OBJECT);
    };

    match command {
        // 1: ReferenceType
        1 => {
            let class = if let Ok(cls) = gc_obj.object_class() {
                cls
            } else {
                let class_name = gc_obj
                    .class_name()
                    .map_err(|_| error_code::INVALID_OBJECT)?;
                let helper = session.vm.new_debug_helper_thread();
                helper
                    .class(&class_name)
                    .await
                    .map_err(|_| error_code::INVALID_OBJECT)?
            };
            writer.write_u8(IdRegistry::type_tag_for(&class));
            writer.write_id(session.ids.reference_type_id(&class));
            Ok(writer)
        }
        // 2: GetValues
        2 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut field_ids = Vec::with_capacity(count);
            for _ in 0..count {
                field_ids.push(reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?);
            }
            writer.write_i32(i32::try_from(field_ids.len()).unwrap_or(0));
            for fid in field_ids {
                let fref = session
                    .ids
                    .get_field(fid)
                    .ok_or(error_code::INVALID_FIELDID)?;
                let field = fref
                    .class
                    .declared_field(&fref.name)
                    .map_err(|_| error_code::INVALID_FIELDID)?;
                let val = if field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::STATIC)
                {
                    fref.class
                        .static_value(&fref.name)
                        .map_err(|_| error_code::INVALID_FIELDID)?
                } else {
                    let view = gc_obj
                        .as_object_view()
                        .map_err(|_| error_code::INVALID_OBJECT)?;
                    view.value(&fref.name)
                        .map_err(|_| error_code::INVALID_FIELDID)?
                };
                write_tagged_value(&mut writer, Some(field.field_type()), &val, &session.ids);
            }
            Ok(writer)
        }
        // 3: SetValues (untagged)
        3 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            for _ in 0..count {
                let fid = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let fref = session
                    .ids
                    .get_field(fid)
                    .ok_or(error_code::INVALID_FIELDID)?;
                let field = fref
                    .class
                    .declared_field(&fref.name)
                    .map_err(|_| error_code::INVALID_FIELDID)?;
                let val = read_untagged_value(reader, field.field_type(), &session.ids)?;
                if field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::STATIC)
                {
                    fref.class
                        .set_static_value(&fref.name, val)
                        .map_err(|_| error_code::TYPE_MISMATCH)?;
                } else {
                    let mut obj_mut = gc_obj
                        .as_reference_mut()
                        .map_err(|_| error_code::INVALID_OBJECT)?;
                    obj_mut
                        .as_object_mut()
                        .map_err(|_| error_code::INVALID_OBJECT)?
                        .set_value(&fref.name, val)
                        .map_err(|_| error_code::TYPE_MISMATCH)?;
                }
            }
            Ok(writer)
        }
        // 5: MonitorInfo
        5 => {
            let mut owner_id = 0u64;
            let mut entry_count = 0i32;
            let mut waiters = Vec::new();
            if let Some(mon_id) = ristretto_intrinsics::get_monitor_id(gc_obj) {
                let threads = session
                    .env
                    .get_all_threads()
                    .await
                    .map_err(map_jvmti_error)?;
                for thread in threads {
                    let held = ristretto_types::Thread::held_monitors(&*thread);
                    let count_for_mon = held.iter().filter(|(mid, _, _)| *mid == mon_id).count();
                    if count_for_mon > 0 {
                        let tobj = thread.java_object().await;
                        owner_id = session.ids.thread_object_id(thread.id(), &tobj);
                        entry_count = i32::try_from(count_for_mon).unwrap_or(1);
                    }
                    if let Some(wait_info) = thread.metrics.waiting_monitor()
                        && wait_info.monitor_id == mon_id
                    {
                        let tobj = thread.java_object().await;
                        waiters.push(session.ids.thread_object_id(thread.id(), &tobj));
                    }
                }
            }
            writer.write_id(owner_id);
            writer.write_i32(entry_count);
            writer.write_i32(i32::try_from(waiters.len()).unwrap_or(0));
            for wid in waiters {
                writer.write_id(wid);
            }
            Ok(writer)
        }
        // 6: InvokeMethod (instance)
        6 => {
            let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let clazz_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let method_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let args = read_tagged_arguments(reader, &session.ids)?;
            let options = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;

            let decl_class = session
                .ids
                .get_class(clazz_id)
                .ok_or(error_code::INVALID_CLASS)?;
            let mref = session
                .ids
                .get_method(method_id)
                .ok_or(error_code::INVALID_METHODID)?;
            let base_method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;

            let (target_class, target_method) = if (options & invoke_options::NONVIRTUAL) != 0
                || base_method.is_private()
                || base_method.is_static()
                || base_method.name() == "<init>"
            {
                (mref.class.clone(), base_method)
            } else {
                let receiver_class = gc_obj
                    .object_class()
                    .map_err(|_| error_code::INVALID_OBJECT)?;
                if let Ok(resolved) = decl_class.resolve_method(&mref.name, &mref.descriptor)
                    && let Ok(selected) = receiver_class.select_concrete_method(&resolved)
                {
                    (selected.declaring_class, selected.method)
                } else {
                    (mref.class.clone(), base_method)
                }
            };

            let mut full_args = Vec::with_capacity(args.len() + 1);
            if !target_method.is_static() {
                full_args.push(object_val.clone());
            }
            full_args.extend(args);

            let (ret, exc) = invoke_on_suspended_thread(
                session,
                thread_obj_id,
                target_class,
                target_method.clone(),
                full_args,
                (options & invoke_options::SINGLE_THREADED) != 0,
            )
            .await?;

            write_tagged_return_value(
                &mut writer,
                target_method.return_type(),
                ret.as_ref(),
                &session.ids,
            );
            write_exception_tagged_id(&mut writer, exc.as_ref(), &session.ids);
            Ok(writer)
        }
        // 7: DisableCollection
        7 => {
            let _ = session.ids.disable_collection(object_id);
            Ok(writer)
        }
        // 8: EnableCollection
        8 => {
            let _ = session.ids.enable_collection(object_id);
            Ok(writer)
        }
        // 10: ReferringObjects
        10 => {
            let max_referrers = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            if max_referrers < 0 {
                return Err(error_code::ILLEGAL_ARGUMENT);
            }
            writer.write_i32(0);
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 10: StringReference
// ---------------------------------------------------------------------------

pub(super) fn handle_string_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    if command != 1 {
        return Err(error_code::NOT_IMPLEMENTED);
    }
    let string_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let val = session
        .ids
        .get_object(string_id)
        .ok_or(error_code::INVALID_STRING)?;
    let text = val.as_string().map_err(|_| error_code::INVALID_STRING)?;
    let mut writer = PacketWriter::new();
    writer.write_string(&text);
    Ok(writer)
}

// ---------------------------------------------------------------------------
// Set 13: ArrayReference
// ---------------------------------------------------------------------------

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "JVM primitive array narrowing for JDWP arrayregion wire format"
)]
pub(super) fn handle_array_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let array_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let array_val = session
        .ids
        .get_object(array_id)
        .ok_or(error_code::INVALID_ARRAY)?;
    let Value::Object(Some(gc_obj)) = &array_val else {
        return Err(error_code::INVALID_ARRAY);
    };
    let arr_len = gc_obj.array_len().ok_or(error_code::INVALID_ARRAY)?;
    let arr_class_name = gc_obj.class_name().map_err(|_| error_code::INVALID_ARRAY)?;
    let comp_tag = array_component_tag(&arr_class_name);
    let mut writer = PacketWriter::new();

    match command {
        // 1: Length
        1 => {
            writer.write_i32(i32::try_from(arr_len).unwrap_or(0));
            Ok(writer)
        }
        // 2: GetValues (arrayregion)
        2 => {
            let first_index = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let length = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let first = usize::try_from(first_index).map_err(|_| error_code::INVALID_INDEX)?;
            let len = usize::try_from(length).map_err(|_| error_code::INVALID_LENGTH)?;
            let end = first.checked_add(len).ok_or(error_code::INVALID_LENGTH)?;
            if end > arr_len {
                return Err(error_code::INVALID_INDEX);
            }
            writer.write_u8(comp_tag);
            writer.write_i32(length);
            for idx in first..end {
                let elem = gc_obj
                    .array_get_ordered(idx, Ordering::Relaxed)
                    .map_err(|_| error_code::INVALID_INDEX)?;
                if tag::is_primitive(comp_tag) {
                    match comp_tag {
                        tag::BOOLEAN => {
                            let v = elem.as_i32().unwrap_or(0) != 0;
                            writer.write_bool(v);
                        }
                        tag::BYTE => {
                            let v = elem.as_i32().unwrap_or(0) as i8;
                            writer.write_i8(v);
                        }
                        tag::CHAR => {
                            let v = elem.as_i32().unwrap_or(0) as u16;
                            writer.write_u16(v);
                        }
                        tag::SHORT => {
                            let v = elem.as_i32().unwrap_or(0) as i16;
                            writer.write_i16(v);
                        }
                        tag::INT => {
                            writer.write_i32(elem.as_i32().unwrap_or(0));
                        }
                        tag::LONG => {
                            writer.write_i64(elem.as_i64().unwrap_or(0));
                        }
                        tag::FLOAT => {
                            writer.write_f32(elem.as_f32().unwrap_or(0.0));
                        }
                        tag::DOUBLE => {
                            writer.write_f64(elem.as_f64().unwrap_or(0.0));
                        }
                        _ => {}
                    }
                } else {
                    writer.write_tagged_object_id(
                        IdRegistry::tag_for_object(&elem),
                        session.ids.object_id(&elem),
                    );
                }
            }
            Ok(writer)
        }
        // 3: SetValues (untagged)
        3 => {
            let first_index = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let length = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let first = usize::try_from(first_index).map_err(|_| error_code::INVALID_INDEX)?;
            let len = usize::try_from(length).map_err(|_| error_code::INVALID_LENGTH)?;
            let end = first.checked_add(len).ok_or(error_code::INVALID_LENGTH)?;
            if end > arr_len {
                return Err(error_code::INVALID_INDEX);
            }
            for idx in first..end {
                let val = read_untagged_by_tag(reader, comp_tag, &session.ids)?;
                gc_obj
                    .array_set_ordered(idx, val, Ordering::Relaxed)
                    .map_err(|_| error_code::TYPE_MISMATCH)?;
            }
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

fn array_component_tag(array_class_name: &str) -> u8 {
    let rest = array_class_name.strip_prefix('[').unwrap_or("");
    match rest.as_bytes().first().copied() {
        Some(b'Z') => tag::BOOLEAN,
        Some(b'B') => tag::BYTE,
        Some(b'C') => tag::CHAR,
        Some(b'S') => tag::SHORT,
        Some(b'I') => tag::INT,
        Some(b'J') => tag::LONG,
        Some(b'F') => tag::FLOAT,
        Some(b'D') => tag::DOUBLE,
        Some(b'[') => tag::ARRAY,
        _ => tag::OBJECT,
    }
}
