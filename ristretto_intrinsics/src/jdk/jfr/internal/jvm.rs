use crate::java::lang::class::get_class_no_init;
use crate::jdk::jfr::internal::chunk_writer::{
    drain_all_thread_buffers, encode_data_loss_event, finalize_chunk, flush_chunk, open_chunk_file,
};
use crate::jdk::jfr::internal::metadata::MetadataSchema;
use crate::jdk::jfr::internal::state::{
    JfrInner, JfrState, MAX_EVENT_SIZE, StackFrameEntry, StackTraceEntry, TICKS_PER_SECOND,
    ThreadEventBuffer, epoch_nanos_now,
};
use ristretto_classfile::VersionSpecification::{
    Any, Equal, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::{ClassFile, JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::{Class, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{IllegalArgumentException, IllegalStateException};
use ristretto_types::JavaObject;
use ristretto_types::{ClassRegistry, Frame, Parameters, Result, Thread, VM};
use std::collections::HashSet;
use std::sync::Arc;
use tracing::{debug, error, info, trace, warn};

/// Default JFR `LogTag.tagSetLevel` value disabling verbose native logging (`OFF = 6`).
const LOG_LEVEL_OFF: i32 = 6;

fn jfr_state<T: Thread + 'static>(thread: &Arc<T>) -> Result<Arc<JfrState>> {
    let vm = thread.vm()?;
    JfrState::for_vm(&*vm)
}

fn read_java_thread_tid(thread_obj: &Value) -> i64 {
    if thread_obj.is_null() {
        return 0;
    }
    let Ok(obj) = thread_obj.as_object_ref() else {
        return 0;
    };
    obj.value("tid")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

fn read_java_thread_name(thread_obj: &Value) -> String {
    let Ok(obj) = thread_obj.as_object_ref() else {
        return String::new();
    };
    let Ok(name_val) = obj.value("name") else {
        return String::new();
    };
    if name_val.is_null() {
        return String::new();
    }
    // Java 11+: String; Java 8: char[].
    if let Ok(s) = name_val.as_string() {
        return s;
    }
    if let Ok(chars) = name_val.as_char_vec_ref() {
        return String::from_utf16_lossy(&chars);
    }
    String::new()
}

fn is_virtual_java_thread(thread_obj: &Value) -> bool {
    let Ok(obj) = thread_obj.as_object_ref() else {
        return false;
    };
    let mut current = Some(Arc::clone(obj.class()));
    while let Some(cls) = current {
        let name = cls.name();
        if name == "java/lang/BaseVirtualThread" || name == "java/lang/VirtualThread" {
            return true;
        }
        current = cls.parent().ok().flatten();
    }
    false
}

fn intern_thread_group_recursive(inner: &mut JfrInner, group_val: &Value, depth: usize) -> i64 {
    if depth >= 16 || group_val.is_null() {
        return 0;
    }
    let (parent_val, name) = {
        let Ok(obj) = group_val.as_object_ref() else {
            return 0;
        };
        let parent_val = obj.value("parent").unwrap_or(Value::Object(None));
        let name = obj
            .value("name")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_string().ok())
            .unwrap_or_default();
        (parent_val, name)
    };
    let parent_id = intern_thread_group_recursive(inner, &parent_val, depth + 1);
    inner.pools.intern_thread_group(parent_id, name)
}

fn register_java_thread(inner: &mut JfrInner, thread_obj: &Value, fallback_tid: i64) -> i64 {
    if thread_obj.is_null() {
        return 0;
    }
    let tid = {
        let raw = read_java_thread_tid(thread_obj);
        if raw > 0 { raw } else { fallback_tid.max(1) }
    };
    let java_name = read_java_thread_name(thread_obj);
    let is_virtual = is_virtual_java_thread(thread_obj);

    // Java 8-17: Thread.group; Java 21+: Thread.holder.group.
    let group_val = {
        let Ok(obj) = thread_obj.as_object_ref() else {
            return tid;
        };
        if let Ok(group) = obj.value("group") {
            group
        } else if let Ok(holder) = obj.value("holder")
            && !holder.is_null()
            && let Ok(holder_obj) = holder.as_object_ref()
        {
            holder_obj.value("group").unwrap_or(Value::Object(None))
        } else {
            Value::Object(None)
        }
    };
    let group_id = intern_thread_group_recursive(inner, &group_val, 0);

    inner.pools.threads.insert(
        tid,
        crate::jdk::jfr::internal::state::ThreadEntry {
            os_name: java_name.clone(),
            os_thread_id: tid,
            java_name,
            java_thread_id: tid,
            group_id,
            is_virtual,
        },
    );
    tid
}

fn read_string_array(val: &Value) -> Result<Vec<String>> {
    if val.is_null() {
        return Ok(Vec::new());
    }
    let (_cls, elements) = val.as_class_vec_ref()?;
    let mut out = Vec::with_capacity(elements.len());
    for elem in &elements {
        if elem.is_null() {
            out.push(String::new());
        } else {
            out.push(elem.as_string()?);
        }
    }
    Ok(out)
}

fn read_int_array(val: &Value) -> Result<Vec<i32>> {
    if val.is_null() {
        return Ok(Vec::new());
    }
    let guard = val.as_int_vec_ref()?;
    Ok(guard.to_vec())
}

fn read_byte_array(val: &Value) -> Result<Vec<u8>> {
    let guard = val.as_byte_vec_ref()?;
    Ok(guard.iter().map(|&b| b.cast_unsigned()).collect())
}

#[intrinsic_method("jdk/jfr/internal/JVM.abort(Ljava/lang/String;)V", Any)]
pub fn abort<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let msg_val = parameters.pop_reference()?;
    let message = match msg_val {
        Some(r) => Value::Object(Some(r))
            .as_string()
            .unwrap_or_else(|_| "JFR abort".to_string()),
        None => "JFR abort".to_string(),
    };
    error!(target: "jfr", "JVM.abort: {message}");
    Err(InternalError(message))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.addStringConstant(ZJLjava/lang/String;)Z",
    Equal(JAVA_8)
)]
pub fn add_string_constant_java_8<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let string_ref = parameters.pop_reference()?;
    let id = parameters.pop_long()?;
    let _epoch = parameters.pop_bool()?;
    let Some(string_ref) = string_ref else {
        return Ok(Some(Value::from(false)));
    };
    let text = Value::Object(Some(string_ref)).as_string()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.pools.strings.insert(id, text);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.addStringConstant(JLjava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn add_string_constant<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let string_ref = parameters.pop_reference()?;
    let id = parameters.pop_long()?;
    let Some(string_ref) = string_ref else {
        return Ok(Some(Value::from(false)));
    };
    let text = Value::Object(Some(string_ref)).as_string()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.pools.strings.insert(id, text);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.beginRecording()V", Any)]
pub fn begin_recording<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.recording = true;
    if inner.chunk.output_path.is_none() {
        inner.advance_chunk_start_timestamps();
    }
    Ok(None)
}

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

#[intrinsic_method("jdk/jfr/internal/JVM.counterTime()J", Any)]
pub fn counter_time<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let inner = state.lock()?;
    Ok(Some(Value::Long(inner.counter_time())))
}

#[intrinsic_method("jdk/jfr/internal/JVM.createJFR(Z)Z", Any)]
pub async fn create_jfr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let simulate_failure = parameters.pop_bool()?;
    if simulate_failure {
        return Err(IllegalStateException("Unable to start JFR".to_string()).into());
    }
    let vm = thread.vm()?;
    if vm.java_class_file_version().major() <= JAVA_8.major() {
        let _ = thread
            .class("jdk/jfr/internal/EventHandlerProxyCreator")
            .await;
    }
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;
    inner.created = true;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.destroyJFR()Z", Any)]
pub fn destroy_jfr<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;
    let native_memory = vm.native_memory();
    let _ = finalize_chunk(&mut inner, native_memory);
    for (_, buf) in inner.thread_buffers.drain() {
        native_memory.free(buf.buffer_addr);
        if let Some(slot) = buf.start_pos_slot_addr {
            native_memory.free(slot);
        }
    }
    if let Some(epoch_addr) = inner.epoch_address.take() {
        native_memory.free(epoch_addr);
    }
    inner.chunk.pending_events.clear();
    inner.recording = false;
    inner.created = false;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.emitDataLoss(J)V", GreaterThanOrEqual(JAVA_17))]
pub fn emit_data_loss<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes = parameters.pop_long()?;
    if bytes <= 0 {
        return Ok(None);
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.cumulative_data_loss = inner.cumulative_data_loss.saturating_add(bytes);
    if inner.recording {
        let now_ticks = inner.counter_time();
        let total = inner.cumulative_data_loss;
        if let Some(record) = encode_data_loss_event(
            &inner.metadata_schema,
            now_ticks,
            bytes,
            total,
            inner.compressed_integers,
        ) {
            inner.chunk.pending_events.extend_from_slice(&record);
        }
    }
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.emitEvent(JJJ)Z", Any)]
pub fn emit_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _when = parameters.pop_long()?;
    let _timestamp = parameters.pop_long()?;
    let _event_type_id = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.emitOldObjectSamples(JZ)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn emit_old_object_samples_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _emit_all = parameters.pop_bool()?;
    let _cutoff = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.emitOldObjectSamples(JZZ)V",
    GreaterThan(JAVA_11)
)]
pub fn emit_old_object_samples_1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _skip_bfs = parameters.pop_bool()?;
    let _emit_all = parameters.pop_bool()?;
    let _cutoff = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.endRecording()V", Any)]
pub fn end_recording<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;
    if inner.chunk.output_path.is_some() {
        finalize_chunk(&mut inner, vm.native_memory())?;
    }
    inner.recording = false;
    inner.chunk.pending_events.clear();
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.exclude(Ljava/lang/Thread;)V",
    GreaterThan(JAVA_11)
)]
pub fn exclude<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let thread_ref = parameters.pop_reference()?;
    let Some(thread_ref) = thread_ref else {
        return Ok(None);
    };
    let tid = read_java_thread_tid(&Value::Object(Some(thread_ref)));
    if tid <= 0 {
        return Ok(None);
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.excluded_threads.insert(tid);
    for buf in inner.thread_buffers.values() {
        if buf.java_tid == tid
            && let Ok(mut ew) = buf.writer_object.as_object_mut()
        {
            let _ = ew.set_value("excluded", Value::from(true));
        }
    }
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.flush()V", GreaterThan(JAVA_11))]
pub fn flush_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;
    flush_chunk(&mut inner, vm.native_memory())?;
    Ok(None)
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

#[intrinsic_method("jdk/jfr/internal/JVM.getAllEventClasses()Ljava/util/List;", Any)]
pub async fn get_all_event_classes<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;

    // Gather all loaded concrete JFR event classes from both ClassRegistry mirrors and JfrState.
    let mut seen_ptrs: HashSet<usize> = HashSet::new();
    let mut event_classes: Vec<Arc<Class>> = Vec::new();
    for cls in ClassRegistry::for_vm(&*vm)?.all_mirrors() {
        if cls.is_jfr_event_class() && seen_ptrs.insert(Arc::as_ptr(&cls) as usize) {
            event_classes.push(cls);
        }
    }
    {
        let mut inner = state.lock()?;
        inner.prune_unloaded_event_classes();
        for cls in &event_classes {
            inner.track_event_class(cls);
        }
        for weak in inner.tracked_event_classes.values() {
            if let Some(cls) = weak.upgrade()
                && seen_ptrs.insert(Arc::as_ptr(&cls) as usize)
            {
                event_classes.push(cls);
            }
        }
    }

    let list = thread
        .object("java/util/ArrayList", "", &[] as &[Value])
        .await?;
    for cls in event_classes {
        let mirror = cls.to_object(&thread).await?;
        let _ = thread
            .try_invoke(
                "java/util/ArrayList",
                "add(Ljava/lang/Object;)Z",
                &[list.clone(), mirror],
            )
            .await?;
    }
    Ok(Some(list))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getAllowedToDoEventRetransforms()Z", Any)]
pub fn get_allowed_to_do_event_retransforms<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getChunkStartNanos()J", GreaterThan(JAVA_11))]
pub fn get_chunk_start_nanos<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let inner = state.lock()?;
    Ok(Some(Value::Long(inner.chunk_start_nanos)))
}

async fn resolve_class_id<T: Thread + 'static>(
    thread: &Arc<T>,
    clazz_ref: Option<ristretto_classloader::GcObject>,
) -> Result<i64> {
    let Some(clazz_ref) = clazz_ref else {
        return Ok(0);
    };
    let class = get_class_no_init(&**thread, &Value::Object(Some(clazz_ref))).await?;
    let state = jfr_state(thread)?;
    let mut inner = state.lock()?;
    if class.is_jfr_event_class() {
        inner.track_event_class(&class);
    }
    Ok(inner.get_or_assign_class_id(&class))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getClassId(Ljava/lang/Class;)J", Any)]
pub async fn get_class_id<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clazz = parameters.pop_reference()?;
    let id = resolve_class_id(&thread, clazz).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getClassIdNonIntrinsic(Ljava/lang/Class;)J",
    LessThanOrEqual(JAVA_11)
)]
pub async fn get_class_id_non_intrinsic<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clazz = parameters.pop_reference()?;
    let id = resolve_class_id(&thread, clazz).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getConfiguration(Ljava/lang/Class;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_configuration<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::Object(None)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let val = class
        .static_value("eventConfiguration")
        .unwrap_or(Value::Object(None));
    Ok(Some(val))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getDumpPath()Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_dump_path<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let path = {
        let state = jfr_state(&thread)?;
        let inner = state.lock()?;
        inner.dump_path.clone()
    };
    let val = path.to_object(&thread).await?;
    Ok(Some(val))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getEpochAddress()J", Equal(JAVA_8))]
pub fn get_epoch_address<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;
    if let Some(addr) = inner.epoch_address {
        return Ok(Some(Value::Long(addr)));
    }
    let addr = vm
        .native_memory()
        .allocate(8)
        .ok_or_else(|| InternalError("Failed to allocate JFR epoch address".to_string()))?;
    #[expect(clippy::cast_possible_wrap)]
    vm.native_memory().write_i8(addr, inner.epoch as i8);
    inner.epoch_address = Some(addr);
    Ok(Some(Value::Long(addr)))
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

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getHandler(Ljava/lang/Class;)Ljava/lang/Object;",
    Equal(JAVA_17)
)]
pub async fn get_handler<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::Object(None)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let val = class
        .static_value("eventHandler")
        .unwrap_or(Value::Object(None));
    Ok(Some(val))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getPid()Ljava/lang/String;", Any)]
pub async fn get_pid<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let pid = {
        let state = jfr_state(&thread)?;
        let inner = state.lock()?;
        inner.pid_string.clone()
    };
    let val = pid.to_object(&thread).await?;
    Ok(Some(val))
}

async fn capture_stack_trace_id<T: Thread + 'static>(
    thread: &Arc<T>,
    skip_count: i32,
    stack_filter_id: i64,
) -> Result<i64> {
    let frames = thread.frames().await?;
    let state = jfr_state(thread)?;
    let mut inner = state.lock()?;

    let max_depth = usize::try_from(inner.stack_depth.max(1)).unwrap_or(64);
    // HotSpot's skip_count includes the native JVM.getStackTraceId frame itself; Ristretto
    // dispatches intrinsics without pushing a Java Frame, so adjust by 1 when the top frame is
    // not already JVM.getStackTraceId.
    let top_is_native_intrinsic = frames.last().is_some_and(|f| {
        f.class().name() == "jdk/jfr/internal/JVM" && f.method().name() == "getStackTraceId"
    });
    let raw_skip = usize::try_from(skip_count.max(0)).unwrap_or(0);
    let skip = if top_is_native_intrinsic {
        raw_skip
    } else {
        raw_skip.saturating_sub(1)
    };
    let filter_rules = if stack_filter_id >= 0 {
        inner.stack_filters.get(&stack_filter_id).cloned()
    } else {
        None
    };

    // Thread::frames() is bottom-to-top; JFR records top-most (innermost) frame first.
    let mut collected = Vec::new();
    let mut truncated = false;
    let mut skipped = 0usize;

    for frame in frames.iter().rev() {
        if skipped < skip {
            skipped += 1;
            continue;
        }
        let class = frame.class();
        let method = frame.method();
        if let Some(rules) = &filter_rules
            && rules
                .iter()
                .any(|(cls_name, m_name)| cls_name == class.name() && m_name == method.name())
        {
            continue;
        }
        if collected.len() >= max_depth {
            truncated = true;
            break;
        }
        let class_id = inner.get_or_assign_class_id(class);
        let method_modifiers = i32::from(method.access_flags().bits());
        let method_id = inner.pools.intern_method(
            class_id,
            method.name(),
            method.descriptor(),
            method_modifiers,
            class.is_hidden(),
        );
        let pc = frame.program_counter();
        let line_number = i32::try_from(method.line_number(pc)).unwrap_or(0);
        let bytecode_index = i32::try_from(pc).unwrap_or(0);
        let frame_type_id = if method.is_native() { 4 } else { 1 };
        collected.push(StackFrameEntry {
            method_id,
            line_number,
            bytecode_index,
            frame_type_id,
        });
    }

    if collected.is_empty() {
        return Ok(0);
    }

    let id = inner.pools.intern_stack_trace(StackTraceEntry {
        truncated,
        frames: collected,
    });
    Ok(id)
}

#[intrinsic_method("jdk/jfr/internal/JVM.getStackTraceId(I)J", LessThanOrEqual(JAVA_21))]
pub async fn get_stack_trace_id_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let skip_count = parameters.pop_int()?;
    let id = capture_stack_trace_id(&thread, skip_count, -1).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getStackTraceId(IJ)J", GreaterThan(JAVA_21))]
pub async fn get_stack_trace_id_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let stack_filter_id = parameters.pop_long()?;
    let skip_count = parameters.pop_int()?;
    let id = capture_stack_trace_id(&thread, skip_count, stack_filter_id).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getThreadId(Ljava/lang/Thread;)J", Any)]
pub fn get_thread_id<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(thread_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::Long(0)));
    };
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    let fallback = i64::try_from(thread.logical_thread_id()).unwrap_or(1);
    let tid = register_java_thread(&mut inner, &Value::Object(Some(thread_ref)), fallback);
    Ok(Some(Value::Long(tid)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getTicksFrequency()J", Any)]
pub fn get_ticks_frequency<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(TICKS_PER_SECOND)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getTimeConversionFactor()D", Any)]
pub fn get_time_conversion_factor<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Double(1.0)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getTypeId(Ljava/lang/String;)J",
    GreaterThan(JAVA_11)
)]
pub fn get_type_id_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(name_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::Long(0)));
    };
    let name = Value::Object(Some(name_ref)).as_string()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    let id = inner.get_or_assign_named_type_id(&name);
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getTypeId(Ljava/lang/Class;)J", Any)]
pub async fn get_type_id_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clazz = parameters.pop_reference()?;
    let id = resolve_class_id(&thread, clazz).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getUnloadedEventClassCount()J", Any)]
pub fn get_unloaded_event_class_count<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.prune_unloaded_event_classes();
    Ok(Some(Value::Long(inner.unloaded_event_class_count)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.hostTotalMemory()J", GreaterThanOrEqual(JAVA_21))]
pub fn host_total_memory<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(
        crate::management::os::total_physical_memory_size().max(0),
    )))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.hostTotalSwapMemory()J",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn host_total_swap_memory<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(
        crate::management::os::total_swap_space_size().max(0),
    )))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.include(Ljava/lang/Thread;)V",
    GreaterThan(JAVA_11)
)]
pub fn include<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(thread_ref) = parameters.pop_reference()? else {
        return Ok(None);
    };
    let tid = read_java_thread_tid(&Value::Object(Some(thread_ref)));
    if tid <= 0 {
        return Ok(None);
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.excluded_threads.remove(&tid);
    for buf in inner.thread_buffers.values() {
        if buf.java_tid == tid
            && let Ok(mut ew) = buf.writer_object.as_object_mut()
        {
            let _ = ew.set_value("excluded", Value::from(false));
        }
    }
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.isAvailable()Z", Any)]
pub fn is_available<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.isContainerized()Z", GreaterThanOrEqual(JAVA_21))]
pub async fn is_containerized<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "linux")]
    let containerized = crate::jdk::internal::platform::cgroupmetrics::is_containerized().await;
    #[cfg(not(target_os = "linux"))]
    let containerized = false;
    Ok(Some(Value::from(containerized)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.isExcluded(Ljava/lang/Thread;)Z",
    GreaterThan(JAVA_11)
)]
pub fn is_excluded_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(thread_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let tid = read_java_thread_tid(&Value::Object(Some(thread_ref)));
    let state = jfr_state(&thread)?;
    let inner = state.lock()?;
    Ok(Some(Value::from(inner.excluded_threads.contains(&tid))))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.isExcluded(Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn is_excluded_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    Ok(Some(Value::from(class.is_jfr_excluded())))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.isInstrumented(Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn is_instrumented<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    Ok(Some(Value::from(class.is_jfr_instrumented())))
}

#[intrinsic_method("jdk/jfr/internal/JVM.isRecording()Z", GreaterThan(JAVA_11))]
pub fn is_recording<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let inner = state.lock()?;
    Ok(Some(Value::from(inner.recording)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.log(IILjava/lang/String;)V", Any)]
pub fn log<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let msg_ref = parameters.pop_reference()?;
    let level = parameters.pop_int()?;
    let tag_set_id = parameters.pop_int()?;
    let msg = msg_ref
        .and_then(|r| Value::Object(Some(r)).as_string().ok())
        .unwrap_or_default();
    match level {
        1 => trace!(target: "jfr", tag_set_id, "{msg}"),
        2 => debug!(target: "jfr", tag_set_id, "{msg}"),
        3 => info!(target: "jfr", tag_set_id, "{msg}"),
        4 => warn!(target: "jfr", tag_set_id, "{msg}"),
        _ => error!(target: "jfr", tag_set_id, "{msg}"),
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.logEvent(I[Ljava/lang/String;Z)V",
    GreaterThan(JAVA_11)
)]
pub fn log_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let system = parameters.pop_bool()?;
    let lines_ref = parameters.pop_reference()?;
    let level = parameters.pop_int()?;
    let lines = read_string_array(&Value::Object(lines_ref)).unwrap_or_default();
    let joined = lines.join("\n");
    match level {
        1 => trace!(target: "jfr", system, "{joined}"),
        2 => debug!(target: "jfr", system, "{joined}"),
        3 => info!(target: "jfr", system, "{joined}"),
        4 => warn!(target: "jfr", system, "{joined}"),
        _ => error!(target: "jfr", system, "{joined}"),
    }
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.markChunkFinal()V", GreaterThan(JAVA_11))]
pub fn mark_chunk_final<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.final_chunk = true;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.nanosNow()J", GreaterThanOrEqual(JAVA_25))]
pub fn nanos_now<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(epoch_nanos_now())))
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

#[intrinsic_method("jdk/jfr/internal/JVM.registerNatives()V", Any)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.registerStackFilter([Ljava/lang/String;[Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn register_stack_filter<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let methods_ref = parameters.pop_reference()?;
    let classes_ref = parameters.pop_reference()?;
    let classes = read_string_array(&Value::Object(classes_ref))?;
    let methods = read_string_array(&Value::Object(methods_ref))?;
    let rules: Vec<(String, String)> = classes
        .into_iter()
        .zip(methods)
        .map(|(c, m)| (c.replace('.', "/"), m))
        .collect();
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    let id = inner.next_stack_filter_id;
    inner.next_stack_filter_id += 1;
    inner.stack_filters.insert(id, rules);
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.retransformClasses([Ljava/lang/Class;)V", Any)]
#[expect(
    clippy::too_many_lines,
    reason = "handles JDK 8-17 and JDK 21+ JVMUpcalls.onRetransform dispatch, validation, and redefinition"
)]
pub async fn retransform_classes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(classes_ref) = parameters.pop_reference()? else {
        return Ok(None);
    };
    let mirrors: Vec<Value> = {
        let (_cls, elements) = Value::Object(Some(classes_ref)).as_class_vec_ref()?;
        elements.into_iter().filter(|v| !v.is_null()).collect()
    };
    if mirrors.is_empty() {
        return Ok(None);
    }

    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let use_v21_sig = vm.java_class_file_version().major() > JAVA_17.major();
    let on_retransform_sig = if use_v21_sig {
        "onRetransform(JZZLjava/lang/Class;[B)[B"
    } else {
        "onRetransform(JZLjava/lang/Class;[B)[B"
    };

    let mut any_redefined = false;
    for mirror in mirrors {
        let class = get_class_no_init(&*thread, &mirror).await?;
        let base_bytes: Vec<u8> = if let Some(saved) = class.retransform_base_bytes() {
            saved.to_vec()
        } else {
            let mut buf = Vec::new();
            class.class_file().to_bytes(&mut buf)?;
            class.set_retransform_base_bytes(Some(Arc::from(buf.clone())));
            buf
        };

        let trace_id = {
            let mut inner = state.lock()?;
            if class.is_jfr_event_class() {
                inner.track_event_class(&class);
            }
            inner.get_or_assign_class_id(&class)
        };

        let signed: Vec<i8> = base_bytes.iter().map(|&b| b.cast_signed()).collect();
        let old_bytes_val = Value::new_object(vm.garbage_collector(), Reference::from(signed));

        let call_result = if use_v21_sig {
            thread
                .try_invoke(
                    "jdk/jfr/internal/JVMUpcalls",
                    on_retransform_sig,
                    &[
                        Value::Long(trace_id),
                        Value::from(false),
                        Value::from(false),
                        mirror.clone(),
                        old_bytes_val,
                    ],
                )
                .await
        } else {
            thread
                .try_invoke(
                    "jdk/jfr/internal/JVMUpcalls",
                    on_retransform_sig,
                    &[
                        Value::Long(trace_id),
                        Value::from(false),
                        mirror.clone(),
                        old_bytes_val,
                    ],
                )
                .await
        };

        let Ok(new_bytes_val) = call_result else {
            warn!(
                target: "jfr",
                class = class.name(),
                "JVMUpcalls.onRetransform failed; leaving class uninstrumented"
            );
            continue;
        };
        if new_bytes_val.is_null() {
            continue;
        }
        let Ok(new_bytes) = read_byte_array(&new_bytes_val) else {
            continue;
        };
        if new_bytes == base_bytes {
            continue;
        }
        let Ok(new_cf) = ClassFile::from_bytes(&new_bytes) else {
            warn!(
                target: "jfr",
                class = class.name(),
                "Failed to parse retransformed class bytes"
            );
            continue;
        };
        if let Err(reason) = class.validate_redefinition(&new_cf) {
            warn!(
                target: "jfr",
                class = class.name(),
                reason,
                "Skipping JFR retransform that altered class schema"
            );
            continue;
        }
        class.apply_redefinition(new_cf, None)?;
        class.set_jfr_instrumented(true);
        any_redefined = true;
    }

    if any_redefined {
        thread.invalidate_method_caches()?;
    }
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setCompressedIntegers(Z)V", Any)]
pub fn set_compressed_integers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let compressed = parameters.pop_bool()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.compressed_integers = compressed;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setConfiguration(Ljava/lang/Class;Ljdk/jfr/internal/event/EventConfiguration;)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn set_configuration<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let config_ref = parameters.pop_reference()?;
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let ok = class
        .set_static_value("eventConfiguration", Value::Object(config_ref))
        .is_ok();
    Ok(Some(Value::from(ok)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.setCutoff(JJ)Z", Any)]
pub fn set_cutoff<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cutoff_ticks = parameters.pop_long()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner
        .event_settings
        .entry(event_type_id)
        .or_default()
        .cutoff_ticks = cutoff_ticks;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setDumpPath(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn set_dump_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_ref = parameters.pop_reference()?;
    let path = match path_ref {
        Some(r) => Value::Object(Some(r)).as_string()?,
        None => String::new(),
    };
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.dump_path = path;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setEnabled(JZ)V", Any)]
pub fn set_enabled<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enabled = parameters.pop_bool()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner
        .event_settings
        .entry(event_type_id)
        .or_default()
        .enabled = enabled;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setFileNotification(J)V", Any)]
pub fn set_file_notification<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let delta = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.file_notification_delta = delta.max(0);
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setForceInstrumentation(Z)V", Any)]
pub fn set_force_instrumentation<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let force = parameters.pop_bool()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.force_instrumentation = force;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setGlobalBufferCount(J)V", Any)]
pub fn set_global_buffer_count<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_long()?;
    if count < 2 {
        return Err(
            IllegalArgumentException(format!("Global buffer count must be >= 2: {count}")).into(),
        );
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.global_buffer_count = count;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setGlobalBufferSize(J)V", Any)]
pub fn set_global_buffer_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_long()?;
    if size < 4096 {
        return Err(IllegalArgumentException(format!(
            "Global buffer size must be >= 4096: {size}"
        ))
        .into());
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.global_buffer_size = size;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setHandler(Ljava/lang/Class;Ljdk/jfr/internal/handlers/EventHandler;)Z",
    Equal(JAVA_17)
)]
pub async fn set_handler<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handler_ref = parameters.pop_reference()?;
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let ok = class
        .set_static_value("eventHandler", Value::Object(handler_ref))
        .is_ok();
    Ok(Some(Value::from(ok)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.setMemorySize(J)V", Any)]
pub fn set_memory_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_long()?;
    if size < 4096 {
        return Err(
            IllegalArgumentException(format!("Memory size must be >= 4096: {size}")).into(),
        );
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.memory_size = size;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setMethodSamplingInterval(JJ)V",
    LessThanOrEqual(JAVA_17)
)]
pub fn set_method_sampling_interval<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let interval_millis = parameters.pop_long()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner
        .event_settings
        .entry(event_type_id)
        .or_default()
        .sampling_period_ms = interval_millis;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setMethodSamplingPeriod(JJ)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn set_method_sampling_period<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let period_millis = parameters.pop_long()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner
        .event_settings
        .entry(event_type_id)
        .or_default()
        .sampling_period_ms = period_millis;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setMiscellaneous(JJ)V",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn set_miscellaneous<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_long()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner
        .event_settings
        .entry(event_type_id)
        .or_default()
        .miscellaneous = value;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setOutput(Ljava/lang/String;)V", Any)]
pub fn set_output<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file_ref = parameters.pop_reference()?;
    let new_path = match file_ref {
        Some(r) => Some(Value::Object(Some(r)).as_string()?),
        None => None,
    };
    let vm = thread.vm()?;
    let native_memory = vm.native_memory();
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;

    match new_path {
        Some(path) => {
            if inner.chunk.output_path.is_some() {
                // Rotating from an active disk chunk to a new disk chunk.
                finalize_chunk(&mut inner, native_memory)?;
            } else if inner.recording {
                // Dumping an in-memory recording to disk: keep buffered pending_events and
                // original chunk_start_nanos so the subsequent setOutput(null) finalizes them!
                drain_all_thread_buffers(&mut inner, native_memory);
            } else {
                // Starting a new disk recording (called right before beginRecording()).
                inner.chunk.pending_events.clear();
                inner.advance_chunk_start_timestamps();
            }
            open_chunk_file(&mut inner, &path)?;
        }
        None => {
            finalize_chunk(&mut inner, native_memory)?;
        }
    }
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setRepositoryLocation(Ljava/lang/String;)V", Any)]
pub fn set_repository_location<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dir_ref = parameters.pop_reference()?;
    let dir = match dir_ref {
        Some(r) => Some(Value::Object(Some(r)).as_string()?),
        None => None,
    };
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.repository_location = dir;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setSampleThreads(Z)V", LessThanOrEqual(JAVA_17))]
pub fn set_sample_threads<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let sample_threads = parameters.pop_bool()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.sample_threads = sample_threads;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setStackDepth(I)V", Any)]
pub fn set_stack_depth<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let depth = parameters.pop_int()?;
    if !(1..=2048).contains(&depth) {
        return Err(
            IllegalArgumentException(format!("Stack depth must be in 1..=2048: {depth}")).into(),
        );
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.stack_depth = depth;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setStackTraceEnabled(JZ)V", Any)]
pub fn set_stack_trace_enabled<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enabled = parameters.pop_bool()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner
        .event_settings
        .entry(event_type_id)
        .or_default()
        .stack_trace_enabled = enabled;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setThreadBufferSize(J)V", Any)]
pub fn set_thread_buffer_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_long()?;
    if size < 4096 {
        return Err(IllegalArgumentException(format!(
            "Thread buffer size must be >= 4096: {size}"
        ))
        .into());
    }
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.thread_buffer_size = usize::try_from(size).unwrap_or(MAX_EVENT_SIZE);
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setThreshold(JJ)Z", Any)]
pub fn set_threshold<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ticks = parameters.pop_long()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner
        .event_settings
        .entry(event_type_id)
        .or_default()
        .threshold_ticks = ticks;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.setThrottle(JJJ)Z", GreaterThan(JAVA_11))]
pub fn set_throttle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let period_ms = parameters.pop_long()?;
    let event_sample_size = parameters.pop_long()?;
    let event_type_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    let entry = inner.event_settings.entry(event_type_id).or_default();
    entry.throttle_sample_size = event_sample_size;
    entry.throttle_period_ms = period_ms;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.shouldLog(I)Z", Equal(JAVA_8))]
pub fn should_log<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _level = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.shouldRotateDisk()Z", Any)]
pub fn should_rotate_disk<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let inner = state.lock()?;
    let rotate = inner.recording
        && inner.file_notification_delta > 0
        && u64::try_from(inner.file_notification_delta).is_ok_and(|limit| {
            inner
                .chunk
                .file_size
                .saturating_add(inner.chunk.pending_events.len() as u64)
                >= limit
        });
    Ok(Some(Value::from(rotate)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.storeMetadataDescriptor([B)V", Any)]
pub fn store_metadata_descriptor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(bytes_ref) = parameters.pop_reference()? else {
        return Ok(None);
    };
    let raw = read_byte_array(&Value::Object(Some(bytes_ref)))?;
    let parsed = MetadataSchema::parse(&raw).unwrap_or_default();
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.metadata_bytes = Some(raw);
    inner.metadata_schema = parsed;
    inner.metadata_id = inner.metadata_id.saturating_add(1);
    inner.metadata_dirty = true;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.subscribeLogLevel(Ljdk/jfr/internal/LogTag;I)V",
    Any
)]
pub fn subscribe_log_level<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _tag_set_id = parameters.pop_int()?;
    let lt_ref = parameters.pop_reference()?;
    if let Some(lt) = lt_ref
        && let Ok(mut obj) = Value::Object(Some(lt)).as_object_mut()
    {
        let _ = obj.set_value("tagSetLevel", Value::Int(LOG_LEVEL_OFF));
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.uncaughtException(Ljava/lang/Thread;Ljava/lang/Throwable;)V",
    Any
)]
pub fn uncaught_exception<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throwable_ref = parameters.pop_reference()?;
    let thread_ref = parameters.pop_reference()?;
    let thread_name = thread_ref.map_or_default(|r| read_java_thread_name(&Value::Object(Some(r))));
    let throwable_class = throwable_ref
        .and_then(|r| {
            Value::Object(Some(r))
                .as_object_ref()
                .ok()
                .map(|o| o.class().name().to_string())
        })
        .unwrap_or_else(|| "Throwable".to_string());
    warn!(
        target: "jfr",
        thread = %thread_name,
        exception = %throwable_class,
        "Uncaught exception in JFR thread"
    );
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.unregisterStackFilter(J)V",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn unregister_stack_filter<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let stack_filter_id = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.stack_filters.remove(&stack_filter_id);
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.drainStaleMethodTracerIds()[J",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn drain_stale_method_tracer_ids<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let drained: Vec<i64> = {
        let mut inner = state.lock()?;
        std::mem::take(&mut inner.stale_method_tracer_ids)
    };
    let arr = Value::new_object(vm.garbage_collector(), Reference::from(drained));
    Ok(Some(arr))
}

#[intrinsic_method("jdk/jfr/internal/JVM.isProduct()Z", GreaterThanOrEqual(JAVA_25))]
pub fn is_product<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.setCPUPeriod(J)V", GreaterThanOrEqual(JAVA_25))]
pub fn set_cpu_period<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let period_nanos = parameters.pop_long()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.cpu_period_nanos = period_nanos;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.setCPURate(D)V", GreaterThanOrEqual(JAVA_25))]
pub fn set_cpu_rate<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let rate = parameters.pop_double()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.cpu_rate = rate;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setMethodTraceFilters([Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[I)[J",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn set_method_trace_filters<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modifications_ref = parameters.pop_reference()?;
    let annotations_ref = parameters.pop_reference()?;
    let methods_ref = parameters.pop_reference()?;
    let classes_ref = parameters.pop_reference()?;

    let classes = read_string_array(&Value::Object(classes_ref))?;
    let methods = read_string_array(&Value::Object(methods_ref))?;
    let annotations = read_string_array(&Value::Object(annotations_ref))?;
    let modifications = read_int_array(&Value::Object(modifications_ref))?;

    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let mut inner = state.lock()?;
    inner.method_trace_filters.clear();
    let count = classes
        .len()
        .max(methods.len())
        .max(annotations.len())
        .max(modifications.len());
    for i in 0..count {
        inner
            .method_trace_filters
            .push(crate::jdk::jfr::internal::state::MethodTraceFilter {
                class_name: classes.get(i).cloned().unwrap_or_default(),
                method_name: methods.get(i).cloned().unwrap_or_default(),
                annotation_name: annotations.get(i).cloned().unwrap_or_default(),
                modification: modifications.get(i).copied().unwrap_or(0),
            });
    }
    let ids = Value::new_object(vm.garbage_collector(), Reference::from(Vec::<i64>::new()));
    Ok(Some(ids))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_lifecycle_and_clocks() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            Some(Value::from(true)),
            is_available(thread.clone(), Parameters::default())?
        );
        assert_eq!(
            Some(Value::from(true)),
            is_product(thread.clone(), Parameters::default())?
        );
        assert_eq!(
            Some(Value::from(true)),
            get_allowed_to_do_event_retransforms(thread.clone(), Parameters::default())?
        );

        // createJFR(true) simulates failure via IllegalStateException
        let err = create_jfr(thread.clone(), Parameters::new(vec![Value::from(true)]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Unable to start JFR"));

        assert_eq!(
            Some(Value::from(true)),
            create_jfr(thread.clone(), Parameters::new(vec![Value::from(false)])).await?
        );
        assert_eq!(
            Some(Value::from(false)),
            is_recording(thread.clone(), Parameters::default())?
        );

        begin_recording(thread.clone(), Parameters::default())?;
        assert_eq!(
            Some(Value::from(true)),
            is_recording(thread.clone(), Parameters::default())?
        );
        end_recording(thread.clone(), Parameters::default())?;
        assert_eq!(
            Some(Value::from(false)),
            is_recording(thread.clone(), Parameters::default())?
        );

        let t1 = counter_time(thread.clone(), Parameters::default())?
            .unwrap()
            .as_i64()?;
        let t2 = counter_time(thread.clone(), Parameters::default())?
            .unwrap()
            .as_i64()?;
        assert!(t1 >= 1 && t2 >= t1);
        assert_eq!(
            Some(Value::Long(TICKS_PER_SECOND)),
            get_ticks_frequency(thread.clone(), Parameters::default())?
        );
        assert_eq!(
            Some(Value::Double(1.0)),
            get_time_conversion_factor(thread.clone(), Parameters::default())?
        );
        assert!(
            nanos_now(thread.clone(), Parameters::default())?
                .unwrap()
                .as_i64()?
                > 0
        );

        assert_eq!(
            Some(Value::from(true)),
            destroy_jfr(thread, Parameters::default())?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_type_ids_and_string_constants() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let str_name = "java.lang.String".to_object(&thread).await?;
        let id = get_type_id_0(thread.clone(), Parameters::new(vec![str_name]))?
            .unwrap()
            .as_i64()?;
        assert_eq!(id, 321);

        let custom = "custom.UnknownType".to_object(&thread).await?;
        let custom_id = get_type_id_0(thread.clone(), Parameters::new(vec![custom.clone()]))?
            .unwrap()
            .as_i64()?;
        assert!((330..500).contains(&custom_id));
        assert_eq!(
            custom_id,
            get_type_id_0(thread.clone(), Parameters::new(vec![custom]))?
                .unwrap()
                .as_i64()?
        );

        let hello = "hello jfr".to_object(&thread).await?;
        assert_eq!(
            Some(Value::from(true)),
            add_string_constant(thread.clone(), Parameters::new(vec![Value::Long(7), hello]))?
        );
        assert_eq!(
            Some(Value::from(false)),
            add_string_constant(
                thread.clone(),
                Parameters::new(vec![Value::Long(8), Value::Object(None)])
            )?
        );

        let obj_class = thread.class("java/lang/Object").await?;
        let obj_mirror = obj_class.to_object(&thread).await?;
        let cid = get_class_id(thread.clone(), Parameters::new(vec![obj_mirror.clone()]))
            .await?
            .unwrap()
            .as_i64()?;
        assert!(cid >= 501);
        let tid = get_type_id_1(thread, Parameters::new(vec![obj_mirror]))
            .await?
            .unwrap()
            .as_i64()?;
        assert_eq!(cid, tid);
        Ok(())
    }

    #[tokio::test]
    async fn test_java_8_epoch_and_string_constant() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(
            Some(Value::from(false)),
            should_log(thread.clone(), Parameters::new(vec![Value::Int(1)]))?
        );
        let epoch_addr = get_epoch_address(thread.clone(), Parameters::default())?
            .unwrap()
            .as_i64()?;
        assert!(epoch_addr != 0);
        assert_eq!(
            epoch_addr,
            get_epoch_address(thread.clone(), Parameters::default())?
                .unwrap()
                .as_i64()?
        );
        let s = "jfr8".to_object(&thread).await?;
        assert_eq!(
            Some(Value::from(true)),
            add_string_constant_java_8(
                thread,
                Parameters::new(vec![Value::from(false), Value::Long(1), s])
            )?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_settings_validation_and_filters() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        set_stack_depth(thread.clone(), Parameters::new(vec![Value::Int(128)]))?;
        assert!(set_stack_depth(thread.clone(), Parameters::new(vec![Value::Int(0)])).is_err());
        assert!(
            set_global_buffer_count(thread.clone(), Parameters::new(vec![Value::Long(1)])).is_err()
        );
        set_global_buffer_count(thread.clone(), Parameters::new(vec![Value::Long(4)]))?;
        set_global_buffer_size(thread.clone(), Parameters::new(vec![Value::Long(65_536)]))?;
        set_memory_size(
            thread.clone(),
            Parameters::new(vec![Value::Long(1_048_576)]),
        )?;
        set_thread_buffer_size(thread.clone(), Parameters::new(vec![Value::Long(8192)]))?;
        set_enabled(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::from(true)]),
        )?;
        set_stack_trace_enabled(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::from(true)]),
        )?;
        assert_eq!(
            Some(Value::from(true)),
            set_threshold(
                thread.clone(),
                Parameters::new(vec![Value::Long(100), Value::Long(10)])
            )?
        );
        assert_eq!(
            Some(Value::from(true)),
            set_cutoff(
                thread.clone(),
                Parameters::new(vec![Value::Long(100), Value::Long(20)])
            )?
        );
        assert_eq!(
            Some(Value::from(true)),
            set_throttle(
                thread.clone(),
                Parameters::new(vec![Value::Long(100), Value::Long(5), Value::Long(1000)])
            )?
        );
        set_miscellaneous(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::Long(1)]),
        )?;
        set_method_sampling_period(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::Long(20)]),
        )?;
        set_cpu_period(thread.clone(), Parameters::new(vec![Value::Long(10_000)]))?;
        set_cpu_rate(thread.clone(), Parameters::new(vec![Value::Double(50.0)]))?;

        let filter_id = register_stack_filter(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?
        .unwrap()
        .as_i64()?;
        assert!(filter_id >= 1);
        unregister_stack_filter(
            thread.clone(),
            Parameters::new(vec![Value::Long(filter_id)]),
        )?;

        let dump = "/tmp/jfr_dump".to_object(&thread).await?;
        set_dump_path(thread.clone(), Parameters::new(vec![dump]))?;
        let got = get_dump_path(thread.clone(), Parameters::default())
            .await?
            .unwrap()
            .as_string()?;
        assert_eq!(got, "/tmp/jfr_dump");

        let pid = get_pid(thread.clone(), Parameters::default())
            .await?
            .unwrap()
            .as_string()?;
        assert_ne!(pid, "");

        assert!(
            host_total_memory(thread.clone(), Parameters::default())?
                .unwrap()
                .as_i64()?
                >= 0
        );
        assert!(
            host_total_swap_memory(thread.clone(), Parameters::default())?
                .unwrap()
                .as_i64()?
                >= 0
        );
        let _ = is_containerized(thread.clone(), Parameters::default()).await?;
        let _ = drain_stale_method_tracer_ids(thread.clone(), Parameters::default())?;
        let _ = set_method_trace_filters(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_java_17_method_sampling_interval_and_handler() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        set_method_sampling_interval(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::Long(20)]),
        )?;
        set_sample_threads(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
        assert_eq!(
            Some(Value::Object(None)),
            get_handler(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?
        );
        assert_eq!(
            Some(Value::from(false)),
            set_handler(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Object(None)])
            )
            .await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_abort_throws_internal_error() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let msg = "disk full".to_object(&thread).await.expect("string");
        let err = abort(thread, Parameters::new(vec![msg])).unwrap_err();
        assert!(err.to_string().contains("disk full"));
    }
}
