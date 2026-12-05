//! JDWP `EventRequest` (command set 15) handler.

use super::helpers::map_jvmti_error;
use super::{CmdResult, JdwpSession};
use crate::jdwp::events::{EventModifier, parse_jdwp_step};
use crate::jdwp::protocol::{PacketReader, PacketWriter, error_code, event_kind};
use crate::jvmti::{BreakpointKey, FieldWatchKey, JvmtiEvent};
use std::sync::Arc;

#[expect(clippy::too_many_lines)]
pub(super) async fn handle_event_request(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let mut writer = PacketWriter::new();
    let jvmti = session.vm.jvmti_manager();

    match command {
        // 1: Set
        1 => {
            let kind = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let policy = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mod_count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mod_count = usize::try_from(mod_count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut modifiers = Vec::with_capacity(mod_count);
            for _ in 0..mod_count {
                modifiers
                    .push(EventModifier::read(reader).map_err(|_| error_code::ILLEGAL_ARGUMENT)?);
            }

            let mut breakpoint_key = None;
            let mut field_watch_key = None;
            let mut step_thread_id = None;

            match kind {
                event_kind::BREAKPOINT => {
                    let loc = modifiers.iter().find_map(|m| match m {
                        EventModifier::LocationOnly(loc) => Some(*loc),
                        _ => None,
                    });
                    let Some(loc) = loc else {
                        return Err(error_code::INVALID_LOCATION);
                    };
                    let class = session
                        .ids
                        .get_class(loc.class_id)
                        .ok_or(error_code::INVALID_CLASS)?;
                    let mref = session
                        .ids
                        .get_method(loc.method_id)
                        .ok_or(error_code::INVALID_METHODID)?;
                    let method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;
                    let bci =
                        usize::try_from(loc.index).map_err(|_| error_code::INVALID_LOCATION)?;
                    if method.is_native() || method.instruction_index(bci).is_none() {
                        return Err(error_code::INVALID_LOCATION);
                    }
                    let key = BreakpointKey::new(&class, &method, bci);
                    jvmti.add_breakpoint_ref(key.clone());
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::Breakpoint, None)
                        .map_err(map_jvmti_error)?;
                    breakpoint_key = Some(key);
                }
                event_kind::SINGLE_STEP => {
                    let step_mod = modifiers.iter().find_map(|m| match m {
                        EventModifier::Step {
                            thread_object_id,
                            size,
                            depth,
                        } => Some((*thread_object_id, *size, *depth)),
                        _ => None,
                    });
                    let Some((thread_obj_id, size, depth)) = step_mod else {
                        return Err(error_code::ILLEGAL_ARGUMENT);
                    };
                    let (step_size, step_depth) =
                        parse_jdwp_step(size, depth).ok_or(error_code::ILLEGAL_ARGUMENT)?;
                    let tid = session
                        .ids
                        .thread_id_for_object_id(thread_obj_id)
                        .ok_or(error_code::INVALID_THREAD)?;
                    session
                        .env
                        .set_step_request(tid, step_size, step_depth)
                        .await
                        .map_err(map_jvmti_error)?;
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::SingleStep, Some(tid))
                        .map_err(map_jvmti_error)?;
                    step_thread_id = Some(tid);
                }
                event_kind::FIELD_ACCESS => {
                    let field_mod = modifiers.iter().find_map(|m| match m {
                        EventModifier::FieldOnly {
                            declaring,
                            field_id,
                        } => Some((*declaring, *field_id)),
                        _ => None,
                    });
                    let Some((_declaring, field_id)) = field_mod else {
                        return Err(error_code::INVALID_FIELDID);
                    };
                    let fref = session
                        .ids
                        .get_field(field_id)
                        .ok_or(error_code::INVALID_FIELDID)?;
                    let key = FieldWatchKey::new(fref.class.name(), &fref.name);
                    jvmti.add_field_access_watch_ref(key.clone());
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::FieldAccess, None)
                        .map_err(map_jvmti_error)?;
                    field_watch_key = Some((false, key));
                }
                event_kind::FIELD_MODIFICATION => {
                    let field_mod = modifiers.iter().find_map(|m| match m {
                        EventModifier::FieldOnly {
                            declaring,
                            field_id,
                        } => Some((*declaring, *field_id)),
                        _ => None,
                    });
                    let Some((_declaring, field_id)) = field_mod else {
                        return Err(error_code::INVALID_FIELDID);
                    };
                    let fref = session
                        .ids
                        .get_field(field_id)
                        .ok_or(error_code::INVALID_FIELDID)?;
                    let key = FieldWatchKey::new(fref.class.name(), &fref.name);
                    jvmti.add_field_modification_watch_ref(key.clone());
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::FieldModification, None)
                        .map_err(map_jvmti_error)?;
                    field_watch_key = Some((true, key));
                }
                event_kind::CLASS_PREPARE => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ClassPrepare, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::CLASS_LOAD => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ClassLoad, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::EXCEPTION => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::Exception, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::EXCEPTION_CATCH => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ExceptionCatch, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::METHOD_ENTRY => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::MethodEntry, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::METHOD_EXIT | event_kind::METHOD_EXIT_WITH_RETURN_VALUE => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::MethodExit, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::THREAD_START => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ThreadStart, None)
                        .map_err(map_jvmti_error)?;
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::VirtualThreadStart, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::THREAD_DEATH => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ThreadEnd, None)
                        .map_err(map_jvmti_error)?;
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::VirtualThreadEnd, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::VM_DEATH => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::VmDeath, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::CLASS_UNLOAD
                | event_kind::MONITOR_CONTENDED_ENTER
                | event_kind::MONITOR_CONTENDED_ENTERED
                | event_kind::MONITOR_WAIT
                | event_kind::MONITOR_WAITED => {}
                _ => return Err(error_code::INVALID_EVENT_TYPE),
            }

            let req_id = session.events.insert_request(
                kind,
                policy,
                modifiers,
                breakpoint_key,
                field_watch_key,
                step_thread_id,
            )?;
            writer.write_i32(req_id);
            Ok(writer)
        }
        // 2: Clear
        2 => {
            let _event_kind = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let req_id = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let _ = session.events.clear_request(req_id, jvmti);
            Ok(writer)
        }
        // 3: ClearAllBreakpoints
        3 => {
            session.events.clear_all_breakpoints(jvmti);
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}
