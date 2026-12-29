use crate::java::lang::thread::{
    build_thread_stack_trace, is_java_thread_alive, live_thread_counts,
};
use crate::management::os;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{FlatReference, FlatReferenceMut, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

enum LiveThread<T: Thread + 'static> {
    Current(Arc<T>),
    Handle(Arc<<T::Vm as VM>::ThreadType>),
}

impl<T: Thread + 'static> LiveThread<T> {
    fn id(&self) -> u64 {
        match self {
            Self::Current(t) => t.id(),
            Self::Handle(t) => t.id(),
        }
    }

    fn metrics(&self) -> &ristretto_types::ThreadMetrics {
        match self {
            Self::Current(t) => t.metrics(),
            Self::Handle(t) => t.metrics(),
        }
    }

    fn allocated_bytes(&self) -> u64 {
        match self {
            Self::Current(t) => t.allocated_bytes(),
            Self::Handle(t) => t.allocated_bytes(),
        }
    }

    fn held_monitors(&self) -> Vec<(i64, Value, i32)> {
        match self {
            Self::Current(t) => t.held_monitors(),
            Self::Handle(t) => t.held_monitors(),
        }
    }
}

struct LiveThreadEntry<T: Thread + 'static> {
    tid: i64,
    logical_id: u64,
    thread: LiveThread<T>,
    java_thread: Value,
}

fn read_java_tid(java_thread: &Value, fallback_id: u64) -> i64 {
    if let Ok(obj) = java_thread.as_object_ref()
        && let Ok(tid) = obj.value("tid").and_then(|v| v.as_i64())
        && tid != 0
    {
        return tid;
    }
    i64::try_from(fallback_id).unwrap_or(0)
}

fn read_thread_status(java_thread: &Value) -> i32 {
    let status = if let Ok(obj) = java_thread.as_object_ref() {
        if let Ok(holder) = obj.value("holder")
            && let Ok(holder_obj) = holder.as_object_ref()
        {
            holder_obj
                .value("threadStatus")
                .and_then(|v| v.as_i32())
                .unwrap_or(0)
        } else {
            obj.value("threadStatus")
                .and_then(|v| v.as_i32())
                .unwrap_or(0)
        }
    } else {
        0
    };
    if status == 0 {
        // Default live platform thread state: ALIVE (0x0001) | RUNNABLE (0x0004)
        5
    } else {
        status
    }
}

fn read_park_blocker_and_owner(java_thread: &Value) -> (Value, Value) {
    let Ok(obj) = java_thread.as_object_ref() else {
        return (Value::Object(None), Value::Object(None));
    };
    let Ok(blocker) = obj.value("parkBlocker") else {
        return (Value::Object(None), Value::Object(None));
    };
    if blocker.is_null() {
        return (Value::Object(None), Value::Object(None));
    }
    let owner = blocker
        .as_object_ref()
        .ok()
        .and_then(|b| b.value("exclusiveOwnerThread").ok())
        .filter(|v| !v.is_null())
        .unwrap_or_else(Value::null);
    (blocker, owner)
}

async fn collect_live_threads<T: Thread + 'static>(
    thread: &Arc<T>,
) -> Result<Vec<LiveThreadEntry<T>>> {
    let vm = thread.vm()?;
    let mut entries = Vec::new();
    let handle_threads: Vec<Arc<<T::Vm as VM>::ThreadType>> = {
        let handles = vm.thread_handles().read().await;
        handles.values().map(|h| h.thread.clone()).collect()
    };
    for vm_thread in handle_threads {
        let java_thread = vm_thread.carrier_object().await;
        if is_java_thread_alive(&java_thread) {
            let tid = read_java_tid(&java_thread, vm_thread.id());
            let logical_id = vm_thread.logical_thread_id();
            entries.push(LiveThreadEntry {
                tid,
                logical_id,
                thread: LiveThread::Handle(vm_thread),
                java_thread,
            });
        }
    }
    let self_obj = thread.carrier_object().await;
    if !self_obj.is_null() {
        let self_tid = read_java_tid(&self_obj, thread.id());
        if !entries
            .iter()
            .any(|e| e.tid == self_tid || e.thread.id() == thread.id())
        {
            entries.push(LiveThreadEntry {
                tid: self_tid,
                logical_id: thread.logical_thread_id(),
                thread: LiveThread::Current(thread.clone()),
                java_thread: self_obj,
            });
        }
    }
    Ok(entries)
}

async fn build_limited_stack_trace<T: Thread + 'static>(
    thread: &Arc<T>,
    target_java_thread: &Value,
    max_depth: Option<usize>,
) -> Result<Value> {
    let vm = thread.vm()?;
    if max_depth == Some(0) {
        let ste_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;
        let empty = Reference::try_from((ste_array_class, Vec::<Value>::new()))?;
        return Ok(Value::try_new_object_async(vm.garbage_collector(), empty).await?);
    }
    let full = build_thread_stack_trace(thread, target_java_thread).await?;
    if full.is_null() {
        let ste_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;
        let empty = Reference::try_from((ste_array_class, Vec::<Value>::new()))?;
        return Ok(Value::try_new_object_async(vm.garbage_collector(), empty).await?);
    }
    if let Some(limit) = max_depth {
        let elems = {
            let guard = full.as_reference()?;
            match &*guard {
                FlatReference::Array(arr) if arr.len() > limit => {
                    Some(arr.to_vec().into_iter().take(limit).collect())
                }
                _ => None,
            }
        };
        if let Some(sliced) = elems {
            let ste_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;
            let reference = Reference::try_from((ste_array_class, sliced))?;
            return Ok(Value::try_new_object_async(vm.garbage_collector(), reference).await?);
        }
    }
    Ok(full)
}

#[expect(
    clippy::too_many_lines,
    reason = "constructs 9-arg or 12-arg ThreadInfo with monitor metadata"
)]
async fn build_thread_info<T: Thread + 'static>(
    thread: &Arc<T>,
    entry: &LiveThreadEntry<T>,
    all_entries: &[LiveThreadEntry<T>],
    max_depth: Option<usize>,
    include_locks: Option<(bool, bool)>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let state = read_thread_status(&entry.java_thread);
    let contention_enabled = vm
        .metrics()
        .thread_contention_monitoring_enabled
        .load(Ordering::Relaxed);
    let tmetrics = entry.thread.metrics();
    let blocked_count =
        i64::try_from(tmetrics.blocked_count.load(Ordering::Relaxed)).unwrap_or(i64::MAX);
    let blocked_time = if contention_enabled {
        i64::try_from(tmetrics.blocked_time_ns.load(Ordering::Relaxed) / 1_000_000)
            .unwrap_or(i64::MAX)
    } else {
        -1
    };
    let waited_count =
        i64::try_from(tmetrics.waited_count.load(Ordering::Relaxed)).unwrap_or(i64::MAX);
    let waited_time = if contention_enabled {
        i64::try_from(tmetrics.waited_time_ns.load(Ordering::Relaxed) / 1_000_000)
            .unwrap_or(i64::MAX)
    } else {
        -1
    };

    let (lock_obj, lock_owner) = if let Some(waiting) = tmetrics.waiting_monitor() {
        let owner_obj = vm
            .monitor_registry()
            .monitor(waiting.monitor_id)
            .owner_thread_id()
            .and_then(|owner_lid| {
                all_entries
                    .iter()
                    .find(|e| e.logical_id == owner_lid)
                    .map(|e| e.java_thread.clone())
            })
            .unwrap_or_else(Value::null);
        (waiting.lock_object, owner_obj)
    } else if (state & 0x0030) != 0 {
        read_park_blocker_and_owner(&entry.java_thread)
    } else {
        (Value::Object(None), Value::Object(None))
    };

    let stack_trace = build_limited_stack_trace(thread, &entry.java_thread, max_depth).await?;

    if let Some((locked_monitors, _locked_synchronizers)) = include_locks {
        let (monitor_objs, monitor_depths) = if locked_monitors {
            let held = entry.thread.held_monitors();
            let mut objs = Vec::with_capacity(held.len());
            let mut depths = Vec::with_capacity(held.len());
            for (_mid, obj, depth) in held {
                if !obj.is_null() {
                    objs.push(obj);
                    depths.push(depth);
                }
            }
            (objs, depths)
        } else {
            (Vec::new(), Vec::new())
        };
        let obj_arr_class = thread.class("[Ljava/lang/Object;").await?;
        let monitors_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((obj_arr_class.clone(), monitor_objs))?,
        )
        .await?;
        let depths_arr =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(monitor_depths))
                .await?;
        let syncs_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((obj_arr_class, Vec::<Value>::new()))?,
        )
        .await?;
        thread
            .object(
                "java.lang.management.ThreadInfo",
                "Ljava/lang/Thread;ILjava/lang/Object;Ljava/lang/Thread;JJJJ[Ljava/lang/StackTraceElement;[Ljava/lang/Object;[I[Ljava/lang/Object;",
                &[
                    entry.java_thread.clone(),
                    Value::Int(state),
                    lock_obj,
                    lock_owner,
                    Value::Long(blocked_count),
                    Value::Long(blocked_time),
                    Value::Long(waited_count),
                    Value::Long(waited_time),
                    stack_trace,
                    monitors_arr,
                    depths_arr,
                    syncs_arr,
                ],
            )
            .await
    } else {
        thread
            .object(
                "java.lang.management.ThreadInfo",
                "Ljava/lang/Thread;ILjava/lang/Object;Ljava/lang/Thread;JJJJ[Ljava/lang/StackTraceElement;",
                &[
                    entry.java_thread.clone(),
                    Value::Int(state),
                    lock_obj,
                    lock_owner,
                    Value::Long(blocked_count),
                    Value::Long(blocked_time),
                    Value::Long(waited_count),
                    Value::Long(waited_time),
                    stack_trace,
                ],
            )
            .await
    }
}

async fn find_deadlock_cycles<T: Thread + 'static>(
    thread: &Arc<T>,
    include_synchronizers: bool,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let entries = collect_live_threads(thread).await?;
    let mut wait_for: HashMap<u64, u64> = HashMap::new();

    for entry in &entries {
        if let Some(waiting) = entry.thread.metrics().waiting_monitor()
            && waiting.is_blocked
            && let Some(owner_lid) = vm
                .monitor_registry()
                .monitor(waiting.monitor_id)
                .owner_thread_id()
            && owner_lid != entry.logical_id
        {
            wait_for.insert(entry.logical_id, owner_lid);
            continue;
        }
        if include_synchronizers {
            let (_blocker, owner_val) = read_park_blocker_and_owner(&entry.java_thread);
            if !owner_val.is_null() {
                let owner_tid = read_java_tid(&owner_val, 0);
                if let Some(owner_entry) = entries.iter().find(|e| e.tid == owner_tid)
                    && owner_entry.logical_id != entry.logical_id
                {
                    wait_for.insert(entry.logical_id, owner_entry.logical_id);
                }
            }
        }
    }

    // Because out-degree <= 1 for every thread, walk each chain to identify all cycle members.
    let mut in_cycle: HashSet<u64> = HashSet::new();
    for &start in wait_for.keys() {
        let mut path = Vec::new();
        let mut seen = HashMap::new();
        let mut cur = start;
        while let Some(&next) = wait_for.get(&cur) {
            if let Some(&cycle_start_idx) = seen.get(&cur) {
                for &node in path.get(cycle_start_idx..).unwrap_or_default() {
                    in_cycle.insert(node);
                }
                break;
            }
            seen.insert(cur, path.len());
            path.push(cur);
            cur = next;
        }
    }

    if in_cycle.is_empty() {
        return Ok(Some(Value::Object(None)));
    }
    let deadlocked: Vec<Value> = entries
        .into_iter()
        .filter(|e| in_cycle.contains(&e.logical_id))
        .map(|e| e.java_thread)
        .collect();
    if deadlocked.is_empty() {
        return Ok(Some(Value::Object(None)));
    }
    let array_class = thread.class("[Ljava/lang/Thread;").await?;
    let reference = Reference::try_from((array_class, deadlocked))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

#[intrinsic_method(
    "sun/management/ThreadImpl.dumpThreads0([JZZI)[Ljava/lang/management/ThreadInfo;",
    Any
)]
pub async fn dump_threads_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let max_depth = parameters.pop_int()?;
    let locked_synchronizers = parameters.pop_bool()?;
    let locked_monitors = parameters.pop_bool()?;
    let ids_ref = parameters.pop_reference()?;

    let depth_limit = if max_depth < 0 || max_depth == i32::MAX {
        None
    } else {
        usize::try_from(max_depth).ok()
    };

    let entries = collect_live_threads(&thread).await?;
    let mut infos = Vec::new();
    if let Some(ids_obj) = ids_ref {
        let ids: Vec<i64> = {
            let guard = ids_obj.as_reference()?;
            guard.as_long_vec_ref()?.to_vec()
        };
        for id in ids {
            if let Some(entry) = entries.iter().find(|e| e.tid == id) {
                infos.push(
                    build_thread_info(
                        &thread,
                        entry,
                        &entries,
                        depth_limit,
                        Some((locked_monitors, locked_synchronizers)),
                    )
                    .await?,
                );
            } else {
                infos.push(Value::Object(None));
            }
        }
    } else {
        for entry in &entries {
            infos.push(
                build_thread_info(
                    &thread,
                    entry,
                    &entries,
                    depth_limit,
                    Some((locked_monitors, locked_synchronizers)),
                )
                .await?,
            );
        }
    }

    let vm = thread.vm()?;
    let array_class = thread.class("[Ljava/lang/management/ThreadInfo;").await?;
    let reference = Reference::try_from((array_class, infos))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

#[intrinsic_method(
    "sun/management/ThreadImpl.findDeadlockedThreads0()[Ljava/lang/Thread;",
    Any
)]
pub async fn find_deadlocked_threads_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    find_deadlock_cycles(&thread, true).await
}

#[intrinsic_method(
    "sun/management/ThreadImpl.findMonitorDeadlockedThreads0()[Ljava/lang/Thread;",
    Any
)]
pub async fn find_monitor_deadlocked_threads_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    find_deadlock_cycles(&thread, false).await
}

fn allocated_memory_for_id<T: Thread + 'static>(
    thread: &Arc<T>,
    entries: &[LiveThreadEntry<T>],
    id: i64,
) -> i64 {
    if id == 0 {
        return i64::try_from(thread.allocated_bytes()).unwrap_or(i64::MAX);
    }
    entries.iter().find(|e| e.tid == id).map_or(-1, |e| {
        i64::try_from(e.thread.allocated_bytes()).unwrap_or(i64::MAX)
    })
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadAllocatedMemory0(J)J", Any)]
pub async fn get_thread_allocated_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let vm = thread.vm()?;
    if !vm
        .metrics()
        .thread_allocated_memory_enabled
        .load(Ordering::Relaxed)
    {
        return Ok(Some(Value::Long(-1)));
    }
    if id == 0 {
        let bytes = i64::try_from(thread.allocated_bytes()).unwrap_or(i64::MAX);
        return Ok(Some(Value::Long(bytes)));
    }
    let entries = collect_live_threads(&thread).await?;
    Ok(Some(Value::Long(allocated_memory_for_id(
        &thread, &entries, id,
    ))))
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadAllocatedMemory1([J[J)V", Any)]
pub async fn get_thread_allocated_memory_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let result_ref = parameters.pop_reference()?;
    let ids_ref = parameters.pop_reference()?;
    let (Some(ids_obj), Some(result_obj)) = (ids_ref, result_ref) else {
        return Ok(None);
    };
    let ids: Vec<i64> = {
        let guard = ids_obj.as_reference()?;
        guard.as_long_vec_ref()?.to_vec()
    };
    let vm = thread.vm()?;
    let enabled = vm
        .metrics()
        .thread_allocated_memory_enabled
        .load(Ordering::Relaxed);
    let entries = if enabled {
        collect_live_threads(&thread).await?
    } else {
        Vec::new()
    };
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if enabled {
            out.push(allocated_memory_for_id(&thread, &entries, id));
        } else {
            out.push(-1);
        }
    }
    let mut guard = result_obj.as_reference_mut()?;
    if let FlatReferenceMut::LongArray(slice) = &mut guard {
        for (dst, src) in slice.iter_mut().zip(out) {
            *dst = src;
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/management/ThreadImpl.getThreadInfo1([JI[Ljava/lang/management/ThreadInfo;)V",
    Any
)]
pub async fn get_thread_info_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let result_ref = parameters.pop_reference()?;
    let max_depth = parameters.pop_int()?;
    let ids_ref = parameters.pop_reference()?;

    let (Some(ids_ref), Some(result_ref)) = (ids_ref, result_ref) else {
        return Ok(None);
    };

    let ids: Vec<i64> = {
        let guard = ids_ref.as_reference()?;
        guard.as_long_vec_ref()?.to_vec()
    };

    // ThreadImpl.java maps Integer.MAX_VALUE to -1 for unlimited stack depth.
    let depth_limit = if max_depth < 0 {
        None
    } else {
        usize::try_from(max_depth).ok()
    };

    let entries = collect_live_threads(&thread).await?;
    let mut infos = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(entry) = entries.iter().find(|e| e.tid == id) {
            infos.push(build_thread_info(&thread, entry, &entries, depth_limit, None).await?);
        } else {
            infos.push(Value::Object(None));
        }
    }

    let mut guard = result_ref.as_reference_mut()?;
    if let FlatReferenceMut::Array(object_array) = &mut guard {
        let limit = object_array.len().min(infos.len());
        for (idx, info) in infos.into_iter().take(limit).enumerate() {
            object_array.set(idx, info)?;
        }
    }

    Ok(None)
}

fn cpu_time_for_id<T: Thread + 'static>(
    thread: &Arc<T>,
    entries: &[LiveThreadEntry<T>],
    id: i64,
    user_only: bool,
) -> i64 {
    if cfg!(target_family = "wasm") {
        return -1;
    }
    let query_self = || {
        if user_only {
            os::current_thread_user_cpu_time_ns()
        } else {
            os::current_thread_total_cpu_time_ns()
        }
    };
    if id == 0 {
        return query_self();
    }
    let Some(entry) = entries.iter().find(|e| e.tid == id) else {
        return -1;
    };
    if entry.thread.id() == thread.id() {
        return query_self();
    }
    let raw = if user_only {
        entry
            .thread
            .metrics()
            .user_cpu_time_ns
            .load(Ordering::Relaxed)
    } else {
        entry.thread.metrics().cpu_time_ns.load(Ordering::Relaxed)
    };
    i64::try_from(raw).unwrap_or(i64::MAX)
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadTotalCpuTime0(J)J", Any)]
pub async fn get_thread_total_cpu_time_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let vm = thread.vm()?;
    if !vm.metrics().thread_cpu_time_enabled.load(Ordering::Relaxed) {
        return Ok(Some(Value::Long(-1)));
    }
    if id == 0 {
        return Ok(Some(Value::Long(os::current_thread_total_cpu_time_ns())));
    }
    let entries = collect_live_threads(&thread).await?;
    Ok(Some(Value::Long(cpu_time_for_id(
        &thread, &entries, id, false,
    ))))
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadTotalCpuTime1([J[J)V", Any)]
pub async fn get_thread_total_cpu_time_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let result_ref = parameters.pop_reference()?;
    let ids_ref = parameters.pop_reference()?;
    let (Some(ids_obj), Some(result_obj)) = (ids_ref, result_ref) else {
        return Ok(None);
    };
    let ids: Vec<i64> = {
        let guard = ids_obj.as_reference()?;
        guard.as_long_vec_ref()?.to_vec()
    };
    let vm = thread.vm()?;
    let enabled = vm.metrics().thread_cpu_time_enabled.load(Ordering::Relaxed);
    let entries = if enabled {
        collect_live_threads(&thread).await?
    } else {
        Vec::new()
    };
    let out: Vec<i64> = ids
        .into_iter()
        .map(|id| {
            if enabled {
                cpu_time_for_id(&thread, &entries, id, false)
            } else {
                -1
            }
        })
        .collect();
    let mut guard = result_obj.as_reference_mut()?;
    if let FlatReferenceMut::LongArray(slice) = &mut guard {
        for (dst, src) in slice.iter_mut().zip(out) {
            *dst = src;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadUserCpuTime0(J)J", Any)]
pub async fn get_thread_user_cpu_time_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let vm = thread.vm()?;
    if !vm.metrics().thread_cpu_time_enabled.load(Ordering::Relaxed) {
        return Ok(Some(Value::Long(-1)));
    }
    if id == 0 {
        return Ok(Some(Value::Long(os::current_thread_user_cpu_time_ns())));
    }
    let entries = collect_live_threads(&thread).await?;
    Ok(Some(Value::Long(cpu_time_for_id(
        &thread, &entries, id, true,
    ))))
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadUserCpuTime1([J[J)V", Any)]
pub async fn get_thread_user_cpu_time_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let result_ref = parameters.pop_reference()?;
    let ids_ref = parameters.pop_reference()?;
    let (Some(ids_obj), Some(result_obj)) = (ids_ref, result_ref) else {
        return Ok(None);
    };
    let ids: Vec<i64> = {
        let guard = ids_obj.as_reference()?;
        guard.as_long_vec_ref()?.to_vec()
    };
    let vm = thread.vm()?;
    let enabled = vm.metrics().thread_cpu_time_enabled.load(Ordering::Relaxed);
    let entries = if enabled {
        collect_live_threads(&thread).await?
    } else {
        Vec::new()
    };
    let out: Vec<i64> = ids
        .into_iter()
        .map(|id| {
            if enabled {
                cpu_time_for_id(&thread, &entries, id, true)
            } else {
                -1
            }
        })
        .collect();
    let mut guard = result_obj.as_reference_mut()?;
    if let FlatReferenceMut::LongArray(slice) = &mut guard {
        for (dst, src) in slice.iter_mut().zip(out) {
            *dst = src;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/management/ThreadImpl.getThreads()[Ljava/lang/Thread;", Any)]
pub async fn get_threads<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let mut threads: Vec<Value> = Vec::new();
    let handle_threads: Vec<Arc<<T::Vm as VM>::ThreadType>> = {
        let handles = vm.thread_handles().read().await;
        handles.values().map(|h| h.thread.clone()).collect()
    };
    for vm_thread in handle_threads {
        let java_thread = vm_thread.carrier_object().await;
        if is_java_thread_alive(&java_thread) {
            threads.push(java_thread);
        }
    }
    if threads.is_empty() {
        let self_obj = thread.carrier_object().await;
        if !self_obj.is_null() {
            threads.push(self_obj);
        }
    }
    let array_class = thread.class("[Ljava/lang/Thread;").await?;
    let reference = Reference::try_from((array_class, threads))?;
    let value = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(value))
}

#[intrinsic_method("sun/management/ThreadImpl.getTotalThreadAllocatedMemory()J", Any)]
pub fn get_total_thread_allocated_memory<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let total = i64::try_from(vm.garbage_collector().total_allocated_bytes()).unwrap_or(i64::MAX);
    Ok(Some(Value::Long(total)))
}

#[intrinsic_method("sun/management/ThreadImpl.resetContentionTimes0(J)V", Any)]
pub async fn reset_contention_times_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tid = parameters.pop_long()?;
    let entries = collect_live_threads(&thread).await?;
    if tid == 0 {
        for entry in &entries {
            entry.thread.metrics().reset_contention_times();
        }
        thread.metrics().reset_contention_times();
    } else if let Some(entry) = entries.iter().find(|e| e.tid == tid) {
        entry.thread.metrics().reset_contention_times();
    }
    Ok(None)
}

#[intrinsic_method("sun/management/ThreadImpl.resetPeakThreadCount0()V", Any)]
pub async fn reset_peak_thread_count_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let (live, _) = live_thread_counts(&*vm).await;
    vm.metrics().reset_peak_thread_count(live.max(1));
    Ok(None)
}

#[intrinsic_method("sun/management/ThreadImpl.setThreadAllocatedMemoryEnabled0(Z)V", Any)]
pub fn set_thread_allocated_memory_enabled_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enable = parameters.pop_bool()?;
    let vm = thread.vm()?;
    vm.metrics()
        .thread_allocated_memory_enabled
        .store(enable, Ordering::Relaxed);
    Ok(None)
}

#[intrinsic_method(
    "sun/management/ThreadImpl.setThreadContentionMonitoringEnabled0(Z)V",
    Any
)]
pub fn set_thread_contention_monitoring_enabled_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enable = parameters.pop_bool()?;
    let vm = thread.vm()?;
    vm.metrics()
        .thread_contention_monitoring_enabled
        .store(enable, Ordering::Relaxed);
    Ok(None)
}

#[intrinsic_method("sun/management/ThreadImpl.setThreadCpuTimeEnabled0(Z)V", Any)]
pub fn set_thread_cpu_time_enabled_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enable = parameters.pop_bool()?;
    let vm = thread.vm()?;
    vm.metrics()
        .thread_cpu_time_enabled
        .store(enable, Ordering::Relaxed);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_dump_threads_0() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let thread = vm
            .thread_handles()
            .get(&1)
            .await
            .expect("main")
            .thread
            .clone();
        let result = dump_threads_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::from(true),
                Value::from(true),
                Value::Int(10),
            ]),
        )
        .await?
        .expect("ThreadInfo[]");
        let guard = result.as_reference()?;
        let (class, _elems) = guard.as_class_vec_ref()?;
        assert_eq!("[Ljava/lang/management/ThreadInfo;", class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_find_deadlocks_none() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            Some(Value::Object(None)),
            find_deadlocked_threads_0(thread.clone(), Parameters::default()).await?
        );
        assert_eq!(
            Some(Value::Object(None)),
            find_monitor_deadlocked_threads_0(thread, Parameters::default()).await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_allocated_memory_and_toggles() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let total = get_total_thread_allocated_memory(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(total >= 0);

        let cur =
            get_thread_allocated_memory_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))
                .await?
                .expect("long")
                .as_i64()?;
        assert!(cur >= 0);

        let ids = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64, 999_999]));
        let out = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64; 2]));
        assert!(
            get_thread_allocated_memory_1(thread.clone(), Parameters::new(vec![ids, out.clone()]),)
                .await?
                .is_none()
        );
        let vals = out.as_reference()?.as_long_vec_ref()?.to_vec();
        assert!(vals.first().copied().unwrap_or(-1) >= 0);
        assert_eq!(Some(&-1), vals.get(1));

        assert!(
            set_thread_allocated_memory_enabled_0(
                thread.clone(),
                Parameters::new(vec![Value::from(false)]),
            )?
            .is_none()
        );
        let disabled =
            get_thread_allocated_memory_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))
                .await?
                .expect("long")
                .as_i64()?;
        assert_eq!(-1, disabled);

        assert!(
            set_thread_contention_monitoring_enabled_0(
                thread.clone(),
                Parameters::new(vec![Value::from(true)]),
            )?
            .is_none()
        );
        assert!(
            reset_contention_times_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))
                .await?
                .is_none()
        );
        assert!(
            reset_peak_thread_count_0(thread, Parameters::default())
                .await?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_cpu_time_and_toggles() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let total =
            get_thread_total_cpu_time_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))
                .await?
                .expect("long")
                .as_i64()?;
        let user =
            get_thread_user_cpu_time_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))
                .await?
                .expect("long")
                .as_i64()?;
        #[cfg(not(target_family = "wasm"))]
        assert!(total >= 0 && user >= 0);
        #[cfg(target_family = "wasm")]
        assert_eq!((-1, -1), (total, user));

        let ids = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64]));
        let out_total = Value::new_object(vm.garbage_collector(), Reference::from(vec![-2i64]));
        let out_user = Value::new_object(vm.garbage_collector(), Reference::from(vec![-2i64]));
        get_thread_total_cpu_time_1(
            thread.clone(),
            Parameters::new(vec![ids.clone(), out_total]),
        )
        .await?;
        get_thread_user_cpu_time_1(thread.clone(), Parameters::new(vec![ids, out_user])).await?;

        set_thread_cpu_time_enabled_0(thread.clone(), Parameters::new(vec![Value::from(false)]))?;
        let off = get_thread_total_cpu_time_0(thread, Parameters::new(vec![Value::Long(0)]))
            .await?
            .expect("long")
            .as_i64()?;
        assert_eq!(-1, off);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_thread_info_1_and_get_threads() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_thread_info_1(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
            ]),
        )
        .await?;
        assert_eq!(None, result);

        let threads = get_threads(thread, Parameters::default())
            .await?
            .expect("threads array");
        let guard = threads.as_reference()?;
        let (class, _elements) = guard.as_class_vec_ref()?;
        assert_eq!("[Ljava/lang/Thread;", class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_terminated_thread_excluded_before_handle_removal() -> Result<()> {
        use crate::java::lang::thread::{ThreadState, set_thread_status};
        use ristretto_classloader::Object;
        use ristretto_types::handles::ThreadHandle;

        let (vm, thread) = crate::test::thread().await?;
        let internal_id = vm.next_thread_id()?;
        let java_tid = i64::try_from(internal_id)?;
        let dead_thread = vm.create_thread(internal_id)?;
        let thread_class = thread.class("java/lang/Thread").await?;
        let mut java_thread = Object::new(thread_class)?;
        let _ = java_thread.set_value("tid", Value::Long(java_tid));
        let _ = java_thread.set_value("eetop", Value::Long(0));
        let java_thread_val = Value::from_object(vm.garbage_collector(), java_thread);
        let _ = set_thread_status(&java_thread_val, ThreadState::TERMINATED);
        dead_thread.set_java_object(java_thread_val).await;

        vm.thread_handles()
            .insert(internal_id, ThreadHandle::from(dead_thread))
            .await?;

        let ids = Value::new_object(vm.garbage_collector(), Reference::from(vec![java_tid]));
        let info_class = thread.class("[Ljava/lang/management/ThreadInfo;").await?;
        let out = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((info_class, vec![Value::Object(None)]))?,
        );
        get_thread_info_1(
            thread.clone(),
            Parameters::new(vec![ids, Value::Int(0), out.clone()]),
        )
        .await?;
        {
            let guard = out.as_reference()?;
            let (_, elems) = guard.as_class_vec_ref()?;
            assert!(
                elems.first().is_some_and(Value::is_null),
                "terminated thread must yield null ThreadInfo"
            );
        }

        let user_time = get_thread_user_cpu_time_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(java_tid)]),
        )
        .await?
        .expect("long")
        .as_i64()?;
        assert_eq!(-1, user_time);

        let threads = get_threads(thread, Parameters::default())
            .await?
            .expect("threads array");
        {
            let guard = threads.as_reference()?;
            let (_, elems) = guard.as_class_vec_ref()?;
            for elem in elems {
                let tid = read_java_tid(&elem, 0);
                assert_ne!(
                    java_tid, tid,
                    "terminated thread must not appear in getThreads"
                );
            }
        }

        let _ = vm.thread_handles().remove(&internal_id).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_helper_readers_and_live_thread_current() -> Result<()> {
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;

        // read_java_tid fallback when null or tid == 0
        assert_eq!(42, read_java_tid(&Value::null(), 42));
        let thread_class = thread.class("java/lang/Thread").await?;
        let zero_tid_obj = Object::new(thread_class.clone())?;
        let zero_tid_val = Value::from_object(vm.garbage_collector(), zero_tid_obj);
        assert_eq!(77, read_java_tid(&zero_tid_val, 77));

        // read_thread_status: null object -> default 5, object with status 0 -> 5
        assert_eq!(5, read_thread_status(&Value::null()));
        assert_eq!(5, read_thread_status(&zero_tid_val));

        // read_park_blocker_and_owner: null, non-Thread object (no parkBlocker field),
        // Thread with null parkBlocker, and Thread with parkBlocker + exclusiveOwnerThread
        let (b, o) = read_park_blocker_and_owner(&Value::null());
        assert!(b.is_null() && o.is_null());

        let obj_class = thread.class("java/lang/Object").await?;
        let plain_obj = Value::from_object(vm.garbage_collector(), Object::new(obj_class)?);
        let (b, o) = read_park_blocker_and_owner(&plain_obj);
        assert!(b.is_null() && o.is_null());

        let (b, o) = read_park_blocker_and_owner(&zero_tid_val);
        assert!(b.is_null() && o.is_null());

        // Use ReentrantLock$NonfairSync (subclass of AbstractOwnableSynchronizer) as parkBlocker
        let sync_class = thread
            .class("java/util/concurrent/locks/ReentrantLock$NonfairSync")
            .await?;
        let mut sync_obj = Object::new(sync_class)?;
        let owner_val = thread.carrier_object().await;
        let _ = sync_obj.set_value("exclusiveOwnerThread", owner_val.clone());
        let sync_val = Value::from_object(vm.garbage_collector(), sync_obj);

        let mut parked_thread_obj = Object::new(thread_class)?;
        let _ = parked_thread_obj.set_value("parkBlocker", sync_val.clone());
        let parked_thread_val = Value::from_object(vm.garbage_collector(), parked_thread_obj);
        let (blocker, owner) = read_park_blocker_and_owner(&parked_thread_val);
        assert!(!blocker.is_null());
        assert!(!owner.is_null());
        assert_eq!(blocker, sync_val);
        assert_eq!(owner, owner_val);

        // Exercise Java 8 Thread (no `holder` field, reads `threadStatus` directly)
        let (_vm8, thread8) = crate::test::java8_thread().await?;
        let java_thread8 = thread8.carrier_object().await;
        let status8 = read_thread_status(&java_thread8);
        assert_ne!(0, status8);

        Ok(())
    }

    #[tokio::test]
    async fn test_unregistered_current_thread_and_get_threads_fallback() -> Result<()> {
        use crate::java::lang::thread::{ThreadState, set_thread_status};
        use ristretto_types::JavaObject;

        let (vm, main_thread) = crate::test::thread().await?;
        let custom_id = vm.next_thread_id()?;
        let custom_java_tid = i64::try_from(custom_id)?;
        let custom_thread = vm.create_thread(custom_id)?;
        let name_val = "custom-worker".to_object(&main_thread).await?;
        let java_thread_val = main_thread
            .object("java/lang/Thread", "Ljava/lang/String;", &[name_val])
            .await?;
        {
            let mut obj = java_thread_val.as_object_mut()?;
            let _ = obj.set_value("tid", Value::Long(custom_java_tid));
            let _ = obj.set_value("eetop", Value::Long(custom_java_tid));
        }
        let _ = set_thread_status(&java_thread_val, ThreadState::RUNNABLE);
        custom_thread.set_java_object(java_thread_val).await;

        // custom_thread is NOT in vm.thread_handles(), so collect_live_threads pushes
        // LiveThread::Current(custom_thread).
        let entries = collect_live_threads(&custom_thread).await?;
        let current_entry = entries
            .iter()
            .find(|e| e.tid == custom_java_tid)
            .expect("current entry");
        assert_eq!(custom_id, current_entry.thread.id());
        let _ = current_entry.thread.metrics();
        let _ = current_entry.thread.allocated_bytes();
        assert_eq!(
            current_entry.thread.held_monitors(),
            [] as [(i64, Value, i32); 0]
        );

        // Exercise dump_threads_0 with explicit IDs (live + missing), locked_monitors=false,
        // max_depth=-1 (unlimited), and contention monitoring enabled.
        set_thread_contention_monitoring_enabled_0(
            custom_thread.clone(),
            Parameters::new(vec![Value::from(true)]),
        )?;
        custom_thread.metrics().record_blocked(2_000_000, true);
        custom_thread.metrics().record_waited(3_000_000, true);

        let ids = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![custom_java_tid, 987_654_321i64]),
        );
        let dumped = dump_threads_0(
            custom_thread.clone(),
            Parameters::new(vec![
                ids,
                Value::from(false),
                Value::from(false),
                Value::Int(-1),
            ]),
        )
        .await?
        .expect("ThreadInfo[]");
        {
            let guard = dumped.as_reference()?;
            let (_, elems) = guard.as_class_vec_ref()?;
            assert_eq!(2, elems.len());
            assert!(elems.first().is_some_and(|v| !v.is_null()));
            assert!(elems.get(1).is_some_and(Value::is_null));
        }

        // Remove all handles from this isolated VM so get_threads hits the empty fallback.
        let handle_ids: Vec<u64> = vm.thread_handles().read().await.keys().copied().collect();
        for hid in handle_ids {
            let _ = vm.thread_handles().remove(&hid).await;
        }
        let threads = get_threads(custom_thread, Parameters::default())
            .await?
            .expect("Thread[]");
        let guard = threads.as_reference()?;
        let (_, elems) = guard.as_class_vec_ref()?;
        assert_eq!(1, elems.len());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_thread_info_1_live_and_waiting_states() -> Result<()> {
        use crate::java::lang::thread::ThreadState;
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;
        let main_obj = thread.carrier_object().await;
        let main_tid = read_java_tid(&main_obj, thread.id());

        let (other_handle_id, other_java_tid, _, other_val) =
            spawn_registered_thread(&vm, &thread, ThreadState::WAITING).await?;
        let sync_class = thread
            .class("java/util/concurrent/locks/ReentrantLock$NonfairSync")
            .await?;
        let mut sync_obj = Object::new(sync_class)?;
        let _ = sync_obj.set_value("exclusiveOwnerThread", main_obj);
        other_val.as_object_mut()?.set_value(
            "parkBlocker",
            Value::from_object(vm.garbage_collector(), sync_obj),
        )?;

        let (blocked_handle_id, blocked_java_tid, blocked_thread, _) =
            spawn_registered_thread(&vm, &thread, ThreadState::BLOCKED).await?;
        let lock_val = Value::from_object(
            vm.garbage_collector(),
            Object::new(thread.class("java/lang/Object").await?)?,
        );
        let monitor_id = 42_001i64;
        assert!(
            vm.monitor_registry()
                .monitor(monitor_id)
                .try_acquire_with_count(thread.logical_thread_id(), 1)?
        );
        blocked_thread
            .metrics()
            .set_waiting_monitor(monitor_id, lock_val, true);

        let ids = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![main_tid, other_java_tid, blocked_java_tid]),
        );
        let info_class = thread.class("[Ljava/lang/management/ThreadInfo;").await?;
        for depth in [0, -1] {
            let out = Value::new_object(
                vm.garbage_collector(),
                Reference::try_from((info_class.clone(), vec![Value::Object(None); 3]))?,
            );
            get_thread_info_1(
                thread.clone(),
                Parameters::new(vec![ids.clone(), Value::Int(depth), out.clone()]),
            )
            .await?;
            let guard = out.as_reference()?;
            assert!(guard.as_class_vec_ref()?.1.iter().all(|e| !e.is_null()));
        }

        assert!(
            !build_limited_stack_trace(&thread, &Value::null(), Some(5))
                .await?
                .is_null()
        );
        let _ = vm
            .monitor_registry()
            .monitor(monitor_id)
            .release(thread.logical_thread_id());
        let _ = vm.thread_handles().remove(&other_handle_id).await;
        let _ = vm.thread_handles().remove(&blocked_handle_id).await;
        Ok(())
    }

    async fn spawn_registered_thread(
        vm: &Arc<ristretto_vm::VM>,
        parent: &Arc<ristretto_vm::Thread>,
        state: crate::java::lang::thread::ThreadState,
    ) -> Result<(u64, i64, Arc<ristretto_vm::Thread>, Value)> {
        use crate::java::lang::thread::set_thread_status;
        use ristretto_types::JavaObject;
        use ristretto_types::handles::ThreadHandle;

        let id = vm.next_thread_id()?;
        let tid = i64::try_from(id)?;
        let t = vm.create_thread(id)?;
        let name_val = format!("worker-{id}").to_object(parent).await?;
        let val = parent
            .object("java/lang/Thread", "Ljava/lang/String;", &[name_val])
            .await?;
        {
            let mut obj = val.as_object_mut()?;
            let _ = obj.set_value("tid", Value::Long(tid));
            let _ = obj.set_value("eetop", Value::Long(tid));
        }
        let _ = set_thread_status(&val, state);
        t.set_java_object(val.clone()).await;
        vm.thread_handles()
            .insert(id, ThreadHandle::from(t.clone()))
            .await?;
        Ok((id, tid, t, val))
    }

    #[tokio::test]
    async fn test_find_deadlocks_monitor_cycle() -> Result<()> {
        use crate::java::lang::thread::ThreadState;
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;
        let obj_class = thread.class("java/lang/Object").await?;
        let (id_a, _, thread_a, _) =
            spawn_registered_thread(&vm, &thread, ThreadState::BLOCKED).await?;
        let (id_b, _, thread_b, _) =
            spawn_registered_thread(&vm, &thread, ThreadState::BLOCKED).await?;

        let m1 = 55_001i64;
        let m2 = 55_002i64;
        let lock1 = Value::from_object(vm.garbage_collector(), Object::new(obj_class.clone())?);
        let lock2 = Value::from_object(vm.garbage_collector(), Object::new(obj_class)?);
        let _ = vm
            .monitor_registry()
            .monitor(m1)
            .try_acquire_with_count(thread_a.logical_thread_id(), 1)?;
        let _ = vm
            .monitor_registry()
            .monitor(m2)
            .try_acquire_with_count(thread_b.logical_thread_id(), 1)?;
        thread_a.metrics().set_waiting_monitor(m2, lock2, true);
        thread_b.metrics().set_waiting_monitor(m1, lock1, true);

        let mon_deadlocked = find_monitor_deadlocked_threads_0(thread, Parameters::default())
            .await?
            .expect("Thread[]");
        let guard = mon_deadlocked.as_reference()?;
        let (_, elems) = guard.as_class_vec_ref()?;
        assert_eq!(2, elems.len());

        let _ = vm
            .monitor_registry()
            .monitor(m1)
            .release(thread_a.logical_thread_id());
        let _ = vm
            .monitor_registry()
            .monitor(m2)
            .release(thread_b.logical_thread_id());
        let _ = vm.thread_handles().remove(&id_a).await;
        let _ = vm.thread_handles().remove(&id_b).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_find_deadlocks_synchronizer_cycle() -> Result<()> {
        use crate::java::lang::thread::ThreadState;
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;
        let (id_a, _, _, val_a) =
            spawn_registered_thread(&vm, &thread, ThreadState::WAITING).await?;
        let (id_b, _, _, val_b) =
            spawn_registered_thread(&vm, &thread, ThreadState::WAITING).await?;

        let sync_class = thread
            .class("java/util/concurrent/locks/ReentrantLock$NonfairSync")
            .await?;
        let mut sync_a = Object::new(sync_class.clone())?;
        let _ = sync_a.set_value("exclusiveOwnerThread", val_b.clone());
        let mut sync_b = Object::new(sync_class)?;
        let _ = sync_b.set_value("exclusiveOwnerThread", val_a.clone());
        val_a.as_object_mut()?.set_value(
            "parkBlocker",
            Value::from_object(vm.garbage_collector(), sync_a),
        )?;
        val_b.as_object_mut()?.set_value(
            "parkBlocker",
            Value::from_object(vm.garbage_collector(), sync_b),
        )?;

        assert_eq!(
            Some(Value::Object(None)),
            find_monitor_deadlocked_threads_0(thread.clone(), Parameters::default()).await?
        );
        let sync_deadlocked = find_deadlocked_threads_0(thread, Parameters::default())
            .await?
            .expect("Thread[]");
        let guard = sync_deadlocked.as_reference()?;
        let (_, elems) = guard.as_class_vec_ref()?;
        assert_eq!(2, elems.len());

        let _ = vm.thread_handles().remove(&id_a).await;
        let _ = vm.thread_handles().remove(&id_b).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_allocated_memory_and_contention_edge_cases() -> Result<()> {
        use crate::java::lang::thread::ThreadState;

        let (vm, thread) = crate::test::thread().await?;
        let main_tid = read_java_tid(&thread.carrier_object().await, thread.id());
        let (worker_handle_id, worker_java_tid, other_thread, _) =
            spawn_registered_thread(&vm, &thread, ThreadState::RUNNABLE).await?;
        other_thread.metrics().record_blocked(5_000_000, true);

        let alloc_live = get_thread_allocated_memory_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(worker_java_tid)]),
        )
        .await?
        .expect("long")
        .as_i64()?;
        assert!(alloc_live >= 0);

        assert!(
            get_thread_allocated_memory_1(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .await?
            .is_none()
        );

        set_thread_allocated_memory_enabled_0(
            thread.clone(),
            Parameters::new(vec![Value::from(false)]),
        )?;
        let ids = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![main_tid, worker_java_tid, 999_999i64]),
        );
        let out = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64; 3]));
        get_thread_allocated_memory_1(thread.clone(), Parameters::new(vec![ids, out.clone()]))
            .await?;
        assert_eq!(
            vec![-1, -1, -1],
            out.as_reference()?.as_long_vec_ref()?.to_vec()
        );

        reset_contention_times_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(worker_java_tid)]),
        )
        .await?;
        assert_eq!(
            0,
            other_thread
                .metrics()
                .blocked_time_ns
                .load(Ordering::Relaxed)
        );
        reset_contention_times_0(thread, Parameters::new(vec![Value::Long(999_999)])).await?;

        let _ = vm.thread_handles().remove(&worker_handle_id).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_cpu_time_cross_thread_and_disabled_paths() -> Result<()> {
        use crate::java::lang::thread::ThreadState;

        let (vm, thread) = crate::test::thread().await?;
        set_thread_cpu_time_enabled_0(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
        let main_tid = read_java_tid(&thread.carrier_object().await, thread.id());
        let (cpu_handle_id, cpu_java_tid, other_thread, _) =
            spawn_registered_thread(&vm, &thread, ThreadState::RUNNABLE).await?;
        other_thread
            .metrics()
            .cpu_time_ns
            .store(12_345, Ordering::Relaxed);
        other_thread
            .metrics()
            .user_cpu_time_ns
            .store(6_789, Ordering::Relaxed);

        let self_total = get_thread_total_cpu_time_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(main_tid)]),
        )
        .await?
        .expect("long")
        .as_i64()?;
        #[cfg(target_family = "wasm")]
        assert_eq!(self_total, -1);
        #[cfg(not(target_family = "wasm"))]
        assert!(self_total >= 0);
        let expected_total = if cfg!(target_family = "wasm") {
            -1
        } else {
            12_345
        };
        let expected_user = if cfg!(target_family = "wasm") {
            -1
        } else {
            6_789
        };
        assert_eq!(
            expected_total,
            get_thread_total_cpu_time_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(cpu_java_tid)])
            )
            .await?
            .expect("long")
            .as_i64()?
        );
        assert_eq!(
            expected_user,
            get_thread_user_cpu_time_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(cpu_java_tid)])
            )
            .await?
            .expect("long")
            .as_i64()?
        );

        let null_pair = vec![Value::Object(None), Value::Object(None)];
        assert!(
            get_thread_total_cpu_time_1(thread.clone(), Parameters::new(null_pair.clone()))
                .await?
                .is_none()
        );
        assert!(
            get_thread_user_cpu_time_1(thread.clone(), Parameters::new(null_pair))
                .await?
                .is_none()
        );

        set_thread_cpu_time_enabled_0(thread.clone(), Parameters::new(vec![Value::from(false)]))?;
        assert_eq!(
            -1,
            get_thread_user_cpu_time_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))
                .await?
                .expect("long")
                .as_i64()?
        );
        let gc = vm.garbage_collector();
        let ids = Value::new_object(
            gc,
            Reference::from(vec![main_tid, cpu_java_tid, 999_999i64]),
        );
        let out_t = Value::new_object(gc, Reference::from(vec![0i64; 3]));
        let out_u = Value::new_object(gc, Reference::from(vec![0i64; 3]));
        get_thread_total_cpu_time_1(
            thread.clone(),
            Parameters::new(vec![ids.clone(), out_t.clone()]),
        )
        .await?;
        get_thread_user_cpu_time_1(thread, Parameters::new(vec![ids, out_u.clone()])).await?;
        assert_eq!(
            vec![-1, -1, -1],
            out_t.as_reference()?.as_long_vec_ref()?.to_vec()
        );
        assert_eq!(
            vec![-1, -1, -1],
            out_u.as_reference()?.as_long_vec_ref()?.to_vec()
        );

        let _ = vm.thread_handles().remove(&cpu_handle_id).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_dump_threads_with_frames_and_held_monitor() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags, Version,
        };
        use ristretto_classloader::Class;

        let (vm, thread) = crate::test::thread().await?;
        let mut cp = ConstantPool::default();
        let this_idx = cp.add_class("TestDumpHelper")?;
        let super_idx = cp.add_class("java/lang/Object")?;
        let code_utf8 = cp.add_utf8("Code")?;
        let desc = "(ZI)[Ljava/lang/management/ThreadInfo;";
        let outer_name = cp.add_utf8("outer")?;
        let outer_desc = cp.add_utf8(desc)?;
        let inner_name = cp.add_utf8("inner")?;
        let inner_ref = cp.add_method_ref(this_idx, "inner", desc)?;
        let mgmt_cls = cp.add_class("java/lang/management/ManagementFactory")?;
        let get_bean_ref = cp.add_method_ref(
            mgmt_cls,
            "getThreadMXBean",
            "()Ljava/lang/management/ThreadMXBean;",
        )?;
        let bean_cls = cp.add_class("java/lang/management/ThreadMXBean")?;
        let dump_all_ref = cp.add_interface_method_ref(
            bean_cls,
            "dumpAllThreads",
            "(ZZI)[Ljava/lang/management/ThreadInfo;",
        )?;
        let make_m = |flags, name_index, code| Method {
            access_flags: flags,
            name_index,
            descriptor_index: outer_desc,
            attributes: vec![Attribute::Code {
                name_index: code_utf8,
                max_stack: 4,
                max_locals: 2,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };

        let pub_static = MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC;
        let class_file = ClassFile {
            version: Version::Java8 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_idx,
            super_class: super_idx,
            methods: vec![
                make_m(
                    pub_static | MethodAccessFlags::SYNCHRONIZED,
                    outer_name,
                    vec![
                        Instruction::Iload_0,
                        Instruction::Iload_1,
                        Instruction::Invokestatic(inner_ref),
                        Instruction::Areturn,
                    ],
                ),
                make_m(
                    pub_static,
                    inner_name,
                    vec![
                        Instruction::Invokestatic(get_bean_ref),
                        Instruction::Iload_0,
                        Instruction::Iload_0,
                        Instruction::Iload_1,
                        Instruction::Invokeinterface(dump_all_ref, 4),
                        Instruction::Areturn,
                    ],
                ),
            ],
            ..ClassFile::default()
        };
        let loader = vm.class_loader().read().await.clone();
        let class = Class::from(Some(Arc::downgrade(&loader)), class_file)?;
        loader.register(class.clone()).await?;

        let outer = class.try_get_method("outer", desc)?;
        for (locks, depth) in [(true, 10), (false, 1)] {
            let res = thread
                .execute(&class, &outer, &[Value::from(locks), Value::Int(depth)])
                .await?
                .expect("ThreadInfo[]");
            assert_ne!(res.as_reference()?.as_class_vec_ref()?.1, [] as [Value; 0]);
        }
        Ok(())
    }
}
