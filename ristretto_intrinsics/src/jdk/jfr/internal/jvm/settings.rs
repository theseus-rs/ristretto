use super::{jfr_state, read_int_array, read_string_array};
use crate::jdk::jfr::internal::state::{JfrState, MAX_EVENT_SIZE};
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_25};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::IllegalArgumentException;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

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
    let arr = Value::try_new_object(vm.garbage_collector(), Reference::from(drained))?;
    Ok(Some(arr))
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
    drop(inner);
    let ids = Value::try_new_object(vm.garbage_collector(), Reference::from(Vec::<i64>::new()))?;
    Ok(Some(ids))
}
