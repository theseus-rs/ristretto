use super::{jfr_state, read_byte_array, read_java_thread_name, read_string_array};
use crate::jdk::jfr::internal::chunk_writer::{
    drain_all_thread_buffers, encode_data_loss_event, finalize_chunk, flush_chunk, open_chunk_file,
};
use crate::jdk::jfr::internal::metadata::MetadataSchema;
use crate::jdk::jfr::internal::state::{JfrState, TICKS_PER_SECOND, epoch_nanos_now};
use ristretto_classfile::VersionSpecification::{Any, Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::IllegalStateException;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;
use tracing::{debug, error, info, trace, warn};

/// Default JFR `LogTag.tagSetLevel` value disabling verbose native logging (`OFF = 6`).
const LOG_LEVEL_OFF: i32 = 6;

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

#[intrinsic_method("jdk/jfr/internal/JVM.getChunkStartNanos()J", GreaterThan(JAVA_11))]
pub fn get_chunk_start_nanos<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let inner = state.lock()?;
    Ok(Some(Value::Long(inner.chunk_start_nanos)))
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

#[intrinsic_method("jdk/jfr/internal/JVM.registerNatives()V", Any)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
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

#[intrinsic_method("jdk/jfr/internal/JVM.isProduct()Z", GreaterThanOrEqual(JAVA_25))]
pub fn is_product<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}
