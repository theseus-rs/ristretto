use super::{jfr_state, read_java_thread_tid, read_string_array, register_java_thread};
use crate::jdk::jfr::internal::state::{StackFrameEntry, StackTraceEntry};
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::{JAVA_11, JAVA_21, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Frame, Parameters, Result, Thread};
use std::sync::Arc;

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
