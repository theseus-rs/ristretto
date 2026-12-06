use super::{is_virtual_java_thread, jfr_state, register_java_thread};
use crate::jdk::jfr::internal::state::{JfrState, MAX_EVENT_SIZE, ThreadEventBuffer};
use ristretto_classfile::VersionSpecification::{GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("jdk/jfr/internal/JVM.commit(J)J", GreaterThanOrEqual(JAVA_21))]
pub fn commit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let next_position = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;
    if !inner.recording {
        return Ok(Some(Value::Long(0)));
    }
    let tid_key = thread.logical_thread_id();
    let Some(buf) = inner.thread_buffers.get(&tid_key) else {
        return Ok(Some(Value::Long(0)));
    };
    let java_tid = buf.java_tid;
    if inner.excluded_threads.contains(&java_tid) {
        return Ok(Some(Value::Long(0)));
    }
    let buf_end = buf
        .buffer_addr
        .saturating_add(i64::try_from(buf.capacity).unwrap_or(i64::MAX));
    if next_position < buf.committed_pos || next_position > buf_end {
        return Ok(Some(Value::Long(0)));
    }
    let len = usize::try_from(next_position - buf.committed_pos).unwrap_or(0);
    if len > 0 {
        let start = buf.committed_pos;
        if let Some(bytes) = vm.native_memory().try_read_bytes(start, len) {
            inner.chunk.pending_events.extend_from_slice(&bytes);
        }
    }
    if let Some(buf_mut) = inner.thread_buffers.get_mut(&tid_key) {
        buf_mut.committed_pos = next_position;
        buf_mut.drained_pos = next_position;
    }
    Ok(Some(Value::Long(next_position)))
}

fn flush_event_writer_buffer<T: Thread + 'static>(
    thread: &Arc<T>,
    writer_val: &Value,
    uncommitted_size: i32,
    requested_size: i32,
) -> Result<()> {
    if writer_val.is_null() {
        return Ok(());
    }
    let uncommitted = usize::try_from(uncommitted_size.max(0)).unwrap_or(0);
    let requested = usize::try_from(requested_size.max(0)).unwrap_or(0);
    let needed = uncommitted.saturating_add(requested);

    let vm = thread.vm()?;
    let native_memory = vm.native_memory();
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;

    let tid_key = thread.logical_thread_id();
    let writer_start_pos = {
        let ew = writer_val.as_object_ref()?;
        ew.value("startPosition")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0)
    };

    if needed > MAX_EVENT_SIZE {
        let mut ew = writer_val.as_object_mut()?;
        let _ = ew.set_value("valid", Value::from(false));
        return Ok(());
    }

    let Some(buf) = inner.thread_buffers.get(&tid_key) else {
        return Ok(());
    };
    let old_addr = buf.buffer_addr;
    let old_cap = buf.capacity;
    let old_drained = buf.drained_pos;
    let start_slot = buf.start_pos_slot_addr;
    let buf_end = old_addr.saturating_add(i64::try_from(old_cap).unwrap_or(i64::MAX));

    // 1. Drain any committed bytes prior to writer.startPosition.
    let commit_end = writer_start_pos.clamp(old_drained, buf_end);
    if commit_end > old_drained {
        let drain_len = usize::try_from(commit_end - old_drained).unwrap_or(0);
        if drain_len > 0
            && let Some(committed) = native_memory.try_read_bytes(old_drained, drain_len)
        {
            inner.chunk.pending_events.extend_from_slice(&committed);
        }
    }

    // 2. Preserve uncommitted bytes currently being serialized at writer.startPosition.
    let uncommitted_bytes = if uncommitted > 0
        && writer_start_pos >= old_addr
        && writer_start_pos.saturating_add(i64::try_from(uncommitted).unwrap_or(i64::MAX))
            <= buf_end
    {
        native_memory
            .try_read_bytes(writer_start_pos, uncommitted)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    // 3. Resize native buffer if needed.
    let min_cap = inner.thread_buffer_size.max(4096);
    let (new_addr, new_cap) = if needed > old_cap {
        let target = needed
            .next_power_of_two()
            .max(min_cap)
            .min(MAX_EVENT_SIZE + 1);
        let allocated = native_memory.allocate(target).ok_or_else(|| {
            InternalError("Failed to allocate JFR EventWriter buffer".to_string())
        })?;
        native_memory.free(old_addr);
        (allocated, target)
    } else {
        (old_addr, old_cap)
    };

    if !uncommitted_bytes.is_empty() {
        native_memory.write_bytes(new_addr, &uncommitted_bytes);
    }
    if let Some(slot_addr) = start_slot {
        native_memory.write_i64(slot_addr, new_addr);
    }

    if let Some(buf_mut) = inner.thread_buffers.get_mut(&tid_key) {
        buf_mut.buffer_addr = new_addr;
        buf_mut.capacity = new_cap;
        buf_mut.committed_pos = new_addr;
        buf_mut.drained_pos = new_addr;
    }

    let mut ew = writer_val.as_object_mut()?;
    let uncomm_len_i64 = i64::try_from(uncommitted_bytes.len()).unwrap_or(0);
    let max_pos = new_addr.saturating_add(i64::try_from(new_cap).unwrap_or(i64::MAX));
    let _ = ew.set_value("startPosition", Value::Long(new_addr));
    let _ = ew.set_value("currentPosition", Value::Long(new_addr + uncomm_len_i64));
    let _ = ew.set_value("maxPosition", Value::Long(max_pos));
    let _ = ew.set_value("valid", Value::from(true));
    Ok(())
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.flush(Ljdk/jfr/internal/EventWriter;II)Z",
    LessThanOrEqual(JAVA_17)
)]
pub fn flush_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let requested_size = parameters.pop_int()?;
    let uncommitted_size = parameters.pop_int()?;
    let writer_ref = parameters.pop_reference()?;
    flush_event_writer_buffer(
        &thread,
        &Value::Object(writer_ref),
        uncommitted_size,
        requested_size,
    )?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.flush(Ljdk/jfr/internal/event/EventWriter;II)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn flush_2<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let requested_size = parameters.pop_int()?;
    let uncommitted_size = parameters.pop_int()?;
    let writer_ref = parameters.pop_reference()?;
    flush_event_writer_buffer(
        &thread,
        &Value::Object(writer_ref),
        uncommitted_size,
        requested_size,
    )?;
    Ok(None)
}

fn get_cached_event_writer<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
    let state = jfr_state(thread)?;
    let inner = state.lock()?;
    let tid_key = thread.logical_thread_id();
    Ok(inner
        .thread_buffers
        .get(&tid_key)
        .map_or(Value::Object(None), |b| b.writer_object.clone()))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getEventWriter()Ljava/lang/Object;",
    LessThanOrEqual(JAVA_17)
)]
pub fn get_event_writer_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(get_cached_event_writer(&thread)?))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getEventWriter()Ljdk/jfr/internal/event/EventWriter;",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn get_event_writer_1<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(get_cached_event_writer(&thread)?))
}

#[expect(
    clippy::too_many_lines,
    reason = "handles JDK 8/11/17, JDK 21, and JDK 25 EventWriter constructors and native buffer setup"
)]
async fn allocate_new_event_writer<T: Thread + 'static>(
    thread: &Arc<T>,
    legacy_package: bool,
) -> Result<Value> {
    let vm = thread.vm()?;
    let native_memory = vm.native_memory();
    let state = JfrState::for_vm(&*vm)?;
    let tid_key = thread.logical_thread_id();
    let java_thread_obj = thread.java_object().await;

    // Return existing writer if already created for this thread.
    {
        let inner = state.lock()?;
        if let Some(existing) = inner.thread_buffers.get(&tid_key) {
            return Ok(existing.writer_object.clone());
        }
    }

    let (buffer_addr, capacity, start_pos_slot_addr, java_tid, is_excluded, is_virtual) = {
        let mut inner = state.lock()?;
        let fallback_tid = i64::try_from(tid_key).unwrap_or(1);
        let java_tid = register_java_thread(&mut inner, &java_thread_obj, fallback_tid);
        let is_excluded = inner.excluded_threads.contains(&java_tid);
        let is_virtual = is_virtual_java_thread(&java_thread_obj);
        let capacity = inner.thread_buffer_size.max(4096);
        let buffer_addr = native_memory
            .allocate(capacity)
            .ok_or_else(|| InternalError("Failed to allocate JFR thread buffer".to_string()))?;
        let start_pos_slot_addr = if legacy_package {
            let slot = native_memory.allocate(8).ok_or_else(|| {
                native_memory.free(buffer_addr);
                InternalError("Failed to allocate JFR startPositionAddress".to_string())
            })?;
            native_memory.write_i64(slot, buffer_addr);
            Some(slot)
        } else {
            None
        };
        (
            buffer_addr,
            capacity,
            start_pos_slot_addr,
            java_tid,
            is_excluded,
            is_virtual,
        )
    };

    let max_pos = buffer_addr.saturating_add(i64::try_from(capacity).unwrap_or(i64::MAX));
    let writer_object = if legacy_package {
        let slot_addr = start_pos_slot_addr.unwrap_or(0);
        thread
            .object(
                "jdk/jfr/internal/EventWriter",
                "JJJJZ",
                &[
                    Value::Long(buffer_addr),
                    Value::Long(max_pos),
                    Value::Long(slot_addr),
                    Value::Long(java_tid),
                    Value::from(true),
                ],
            )
            .await?
    } else {
        let ew_class = thread.class("jdk/jfr/internal/event/EventWriter").await?;
        if ew_class.method("<init>", "(JJJZZZ)V").is_some() {
            thread
                .object(
                    "jdk/jfr/internal/event/EventWriter",
                    "JJJZZZ",
                    &[
                        Value::Long(buffer_addr),
                        Value::Long(max_pos),
                        Value::Long(java_tid),
                        Value::from(true),
                        Value::from(is_virtual),
                        Value::from(is_excluded),
                    ],
                )
                .await?
        } else {
            thread
                .object(
                    "jdk/jfr/internal/event/EventWriter",
                    "JJJZZ",
                    &[
                        Value::Long(buffer_addr),
                        Value::Long(max_pos),
                        Value::Long(java_tid),
                        Value::from(true),
                        Value::from(is_excluded),
                    ],
                )
                .await?
        }
    };

    let mut inner = state.lock()?;
    if let Some(existing) = inner.thread_buffers.get(&tid_key) {
        // Another concurrent invocation won; free our newly allocated native memory.
        native_memory.free(buffer_addr);
        if let Some(slot) = start_pos_slot_addr {
            native_memory.free(slot);
        }
        return Ok(existing.writer_object.clone());
    }
    inner.thread_buffers.insert(
        tid_key,
        ThreadEventBuffer {
            buffer_addr,
            capacity,
            committed_pos: buffer_addr,
            drained_pos: buffer_addr,
            start_pos_slot_addr,
            writer_object: writer_object.clone(),
            java_tid,
        },
    );
    Ok(writer_object)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.newEventWriter()Ljdk/jfr/internal/EventWriter;",
    LessThanOrEqual(JAVA_17)
)]
pub async fn new_event_writer_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let writer = allocate_new_event_writer(&thread, true).await?;
    Ok(Some(writer))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.newEventWriter()Ljdk/jfr/internal/event/EventWriter;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn new_event_writer_1<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let writer = allocate_new_event_writer(&thread, false).await?;
    Ok(Some(writer))
}
