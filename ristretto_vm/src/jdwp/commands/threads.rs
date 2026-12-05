//! JDWP thread, thread group, and stack frame command set handlers (sets 11, 12, 16).

use super::helpers::{
    is_virtual_thread_object, map_jvmti_error, read_tagged_value, read_thread_group_value,
};
use super::{CmdResult, JdwpSession};
use crate::jdwp::ids::IdRegistry;
use crate::jdwp::protocol::{
    PacketReader, PacketWriter, error_code, suspend_status, tag, thread_status,
};
use crate::jvmti::{
    JVMTI_THREAD_STATE_BLOCKED_ON_MONITOR_ENTER, JVMTI_THREAD_STATE_RUNNABLE,
    JVMTI_THREAD_STATE_TERMINATED, JVMTI_THREAD_STATE_WAITING,
    JVMTI_THREAD_STATE_WAITING_INDEFINITELY, JVMTI_THREAD_STATE_WAITING_WITH_TIMEOUT,
};
use ahash::AHashSet;
use ristretto_classloader::Value;
use std::sync::Arc;
use std::sync::atomic::Ordering;

// ---------------------------------------------------------------------------
// Set 11: ThreadReference
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
pub(super) async fn handle_thread_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let thread_val = session
        .ids
        .get_object(thread_obj_id)
        .ok_or(error_code::INVALID_THREAD)?;
    if thread_val.is_null() {
        return Err(error_code::INVALID_THREAD);
    }
    let mut writer = PacketWriter::new();

    match command {
        // 1: Name
        1 => {
            let name = if let Some(tid) = session.ids.thread_id_for_object_id(thread_obj_id)
                && let Ok(info) = session.env.get_thread_info(tid).await
            {
                info.name
            } else {
                thread_val
                    .as_object_ref()
                    .ok()
                    .and_then(|o| o.value("name").ok())
                    .and_then(|v| v.as_string().ok())
                    .unwrap_or_default()
            };
            writer.write_string(&name);
            Ok(writer)
        }
        // 2: Suspend
        2 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .vm
                .jvmti_manager()
                .thread_state(tid)
                .increment_suspend();
            Ok(writer)
        }
        // 3: Resume
        3 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .vm
                .jvmti_manager()
                .thread_state(tid)
                .decrement_suspend();
            Ok(writer)
        }
        // 4: Status
        4 => {
            let Some(tid) = session.ids.thread_id_for_object_id(thread_obj_id) else {
                writer.write_i32(thread_status::ZOMBIE);
                writer.write_i32(0);
                return Ok(writer);
            };
            let jvmti_state = session
                .env
                .get_thread_state(tid)
                .await
                .unwrap_or(JVMTI_THREAD_STATE_TERMINATED);
            let status = if (jvmti_state & JVMTI_THREAD_STATE_TERMINATED) != 0 {
                thread_status::ZOMBIE
            } else if (jvmti_state & JVMTI_THREAD_STATE_BLOCKED_ON_MONITOR_ENTER) != 0 {
                thread_status::MONITOR
            } else if (jvmti_state
                & (JVMTI_THREAD_STATE_WAITING
                    | JVMTI_THREAD_STATE_WAITING_INDEFINITELY
                    | JVMTI_THREAD_STATE_WAITING_WITH_TIMEOUT))
                != 0
            {
                thread_status::WAIT
            } else {
                let _ = JVMTI_THREAD_STATE_RUNNABLE;
                thread_status::RUNNING
            };
            let susp = if session
                .vm
                .jvmti_manager()
                .try_thread_state(tid)
                .is_some_and(|ts| ts.suspend_count() > 0)
            {
                suspend_status::SUSPENDED
            } else {
                0
            };
            writer.write_i32(status);
            writer.write_i32(susp);
            Ok(writer)
        }
        // 5: ThreadGroup
        5 => {
            let group_id = read_thread_group_value(&thread_val)
                .map_or(0, |group| session.ids.object_id(&group));
            writer.write_id(group_id);
            Ok(writer)
        }
        // 6: Frames
        6 => {
            let start_frame = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let length = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let ts = session.vm.jvmti_manager().thread_state(tid);
            if ts.suspend_count() == 0 {
                return Err(error_code::THREAD_NOT_SUSPENDED);
            }
            let count = session
                .env
                .get_frame_count(tid)
                .await
                .map_err(map_jvmti_error)?;
            let start = usize::try_from(start_frame).ok();
            if length == 0 || (length == -1 && start == Some(count)) {
                writer.write_i32(0);
                return Ok(writer);
            }
            let start = start
                .filter(|&i| i < count)
                .ok_or(error_code::INVALID_INDEX)?;
            let remaining = count - start;
            let max_frames = if length == -1 {
                remaining
            } else {
                usize::try_from(length)
                    .ok()
                    .filter(|&n| n <= remaining)
                    .ok_or(error_code::INVALID_LENGTH)?
            };
            let frames = session
                .env
                .get_stack_trace(tid, start, max_frames)
                .await
                .map_err(map_jvmti_error)?;
            let generation = ts.frame_generation();
            writer.write_i32(i32::try_from(frames.len()).unwrap_or(0));
            for (offset, frame) in frames.iter().enumerate() {
                let fid = session.ids.frame_id(tid, start + offset, generation);
                let loc = session
                    .ids
                    .location(&frame.class, &frame.method, frame.location);
                writer.write_id(fid);
                writer.write_location(&loc);
            }
            Ok(writer)
        }
        // 7: FrameCount
        7 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let ts = session.vm.jvmti_manager().thread_state(tid);
            if ts.suspend_count() == 0 {
                return Err(error_code::THREAD_NOT_SUSPENDED);
            }
            let count = session
                .env
                .get_frame_count(tid)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(count).unwrap_or(0));
            Ok(writer)
        }
        // 8: OwnedMonitors
        8 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let monitors = session
                .env
                .get_owned_monitor_info(tid)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(monitors.len()).unwrap_or(0));
            for (_, obj, _) in monitors {
                writer.write_tagged_object_id(
                    IdRegistry::tag_for_object(&obj),
                    session.ids.object_id(&obj),
                );
            }
            Ok(writer)
        }
        // 9: CurrentContendedMonitor
        9 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let mon = session
                .env
                .get_current_contended_monitor(tid)
                .await
                .map_err(map_jvmti_error)?;
            match mon {
                Some(obj) => writer.write_tagged_object_id(
                    IdRegistry::tag_for_object(&obj),
                    session.ids.object_id(&obj),
                ),
                None => writer.write_tagged_object_id(tag::OBJECT, 0),
            }
            Ok(writer)
        }
        // 10: Stop
        10 => {
            let throwable_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let throwable = session
                .ids
                .get_object(throwable_id)
                .ok_or(error_code::INVALID_OBJECT)?;
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .env
                .stop_thread(tid, throwable)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 11: Interrupt
        11 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .env
                .interrupt_thread(tid)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 12: SuspendCount
        12 => {
            let count = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .and_then(|tid| session.vm.jvmti_manager().try_thread_state(tid))
                .map_or(0, |ts| i32::try_from(ts.suspend_count()).unwrap_or(0));
            writer.write_i32(count);
            Ok(writer)
        }
        // 13: OwnedMonitorsStackDepthInfo
        13 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let monitors = session
                .env
                .get_owned_monitor_info(tid)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(monitors.len()).unwrap_or(0));
            for (_, obj, depth) in monitors {
                writer.write_tagged_object_id(
                    IdRegistry::tag_for_object(&obj),
                    session.ids.object_id(&obj),
                );
                writer.write_i32(depth);
            }
            Ok(writer)
        }
        // 14: ForceEarlyReturn
        14 => {
            let (val_tag, val) = read_tagged_value(reader, &session.ids)?;
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let ret_val = if val_tag == tag::VOID {
                None
            } else {
                Some(val)
            };
            session
                .env
                .force_early_return(tid, ret_val)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 15: IsVirtual
        15 => {
            writer.write_bool(is_virtual_thread_object(&thread_val));
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 12: ThreadGroupReference
// ---------------------------------------------------------------------------

#[expect(
    clippy::too_many_lines,
    reason = "JDWP ThreadGroupReference command set handler scanning live threads and subgroups"
)]
pub(super) async fn handle_thread_group_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let group_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let group_val = session
        .ids
        .get_object(group_id)
        .ok_or(error_code::INVALID_THREAD_GROUP)?;
    if group_val.is_null() {
        return Err(error_code::INVALID_THREAD_GROUP);
    }
    let mut writer = PacketWriter::new();

    match command {
        // 1: Name
        1 => {
            let name = group_val
                .as_object_ref()
                .ok()
                .and_then(|o| o.value("name").ok())
                .and_then(|v| v.as_string().ok())
                .unwrap_or_default();
            writer.write_string(&name);
            Ok(writer)
        }
        // 2: Parent
        2 => {
            let parent_id = group_val
                .as_object_ref()
                .ok()
                .and_then(|o| o.value("parent").ok())
                .filter(|v| !v.is_null())
                .map_or(0, |p| session.ids.object_id(&p));
            writer.write_id(parent_id);
            Ok(writer)
        }
        // 3: Children
        3 => {
            let mut child_threads = Vec::new();
            let mut child_groups = Vec::new();
            let mut seen_groups = AHashSet::new();

            // Scan live threads so threads attached directly via bootstrap (e.g. primordial "main")
            // always appear under their ThreadGroup even if ThreadGroup.add() was bypassed.
            let threads = session
                .env
                .get_all_threads()
                .await
                .map_err(map_jvmti_error)?;
            for thread in threads {
                let tobj = thread.java_object().await;
                if tobj.is_null() {
                    continue;
                }
                if let Some(tgroup) = read_thread_group_value(&tobj) {
                    let tgroup_id = session.ids.object_id(&tgroup);
                    if tgroup_id == group_id {
                        child_threads.push(session.ids.thread_object_id(thread.id(), &tobj));
                    }
                    // Walk up group hierarchy to discover child subgroups whose parent == group_id.
                    let mut cur = Some(tgroup);
                    while let Some(g) = cur {
                        let parent = g
                            .as_object_ref()
                            .ok()
                            .and_then(|o| o.value("parent").ok())
                            .filter(|v| !v.is_null());
                        if let Some(p) = &parent
                            && session.ids.object_id(p) == group_id
                        {
                            let gid = session.ids.object_id(&g);
                            if seen_groups.insert(gid) {
                                child_groups.push(gid);
                            }
                        }
                        cur = parent;
                    }
                }
            }

            // Also inspect ThreadGroup.groups array if populated by Java code.
            if let Ok(obj) = group_val.as_object_ref()
                && let Ok(Value::Object(Some(groups_arr))) = obj.value("groups")
                && let Some(len) = groups_arr.array_len()
            {
                let ngroups = obj
                    .value("ngroups")
                    .and_then(|v| v.as_i32())
                    .ok()
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(len)
                    .min(len);
                for idx in 0..ngroups {
                    if let Ok(gval) = groups_arr.array_get_ordered(idx, Ordering::Relaxed)
                        && !gval.is_null()
                    {
                        let gid = session.ids.object_id(&gval);
                        if seen_groups.insert(gid) {
                            child_groups.push(gid);
                        }
                    }
                }
            }

            writer.write_i32(i32::try_from(child_threads.len()).unwrap_or(0));
            for tid in child_threads {
                writer.write_id(tid);
            }
            writer.write_i32(i32::try_from(child_groups.len()).unwrap_or(0));
            for gid in child_groups {
                writer.write_id(gid);
            }
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 16: StackFrame
// ---------------------------------------------------------------------------

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    reason = "JVM integer narrowing and full JDWP StackFrame command set dispatch"
)]
pub(super) async fn handle_stack_frame(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let frame_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let tid = session
        .ids
        .thread_id_for_object_id(thread_obj_id)
        .ok_or(error_code::INVALID_THREAD)?;
    let fref = session
        .ids
        .get_frame(frame_id)
        .ok_or(error_code::INVALID_FRAMEID)?;
    let ts = session.vm.jvmti_manager().thread_state(tid);
    if fref.thread_id != tid || fref.generation != ts.frame_generation() {
        return Err(error_code::INVALID_FRAMEID);
    }
    let mut writer = PacketWriter::new();

    match command {
        // 1: GetValues
        1 => {
            let slots = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let slots = usize::try_from(slots).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut requests = Vec::with_capacity(slots);
            for _ in 0..slots {
                let slot = reader
                    .read_i32()
                    .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let sigbyte = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                requests.push((slot, sigbyte));
            }
            writer.write_i32(i32::try_from(requests.len()).unwrap_or(0));
            for (slot, sigbyte) in requests {
                let slot_idx = usize::try_from(slot).map_err(|_| error_code::INVALID_SLOT)?;
                let val = session
                    .env
                    .get_local_value(tid, fref.depth, slot_idx)
                    .await
                    .map_err(map_jvmti_error)?;
                match sigbyte {
                    tag::BOOLEAN => {
                        writer.write_u8(tag::BOOLEAN);
                        writer.write_bool(val.as_i32().unwrap_or(0) != 0);
                    }
                    tag::BYTE => {
                        writer.write_u8(tag::BYTE);
                        writer.write_i8(val.as_i32().unwrap_or(0) as i8);
                    }
                    tag::CHAR => {
                        writer.write_u8(tag::CHAR);
                        writer.write_u16(val.as_i32().unwrap_or(0) as u16);
                    }
                    tag::SHORT => {
                        writer.write_u8(tag::SHORT);
                        writer.write_i16(val.as_i32().unwrap_or(0) as i16);
                    }
                    tag::INT => {
                        writer.write_u8(tag::INT);
                        writer.write_i32(val.as_i32().unwrap_or(0));
                    }
                    tag::LONG => {
                        writer.write_u8(tag::LONG);
                        writer.write_i64(val.as_i64().unwrap_or(0));
                    }
                    tag::FLOAT => {
                        writer.write_u8(tag::FLOAT);
                        writer.write_f32(val.as_f32().unwrap_or(0.0));
                    }
                    tag::DOUBLE => {
                        writer.write_u8(tag::DOUBLE);
                        writer.write_f64(val.as_f64().unwrap_or(0.0));
                    }
                    _ => {
                        writer.write_tagged_object_id(
                            IdRegistry::tag_for_object(&val),
                            session.ids.object_id(&val),
                        );
                    }
                }
            }
            Ok(writer)
        }
        // 2: SetValues (tagged)
        2 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            for _ in 0..count {
                let slot = reader
                    .read_i32()
                    .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let slot_idx = usize::try_from(slot).map_err(|_| error_code::INVALID_SLOT)?;
                let (_val_tag, val) = read_tagged_value(reader, &session.ids)?;
                session
                    .env
                    .set_local_value(tid, fref.depth, slot_idx, val)
                    .await
                    .map_err(map_jvmti_error)?;
            }
            Ok(writer)
        }
        // 3: ThisObject
        3 => {
            let this_val = session
                .env
                .get_local_instance(tid, fref.depth)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_tagged_object_id(
                IdRegistry::tag_for_object(&this_val),
                session.ids.object_id(&this_val),
            );
            Ok(writer)
        }
        // 4: PopFrames
        4 => {
            session
                .env
                .pop_frames(tid, fref.depth + 1)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}
