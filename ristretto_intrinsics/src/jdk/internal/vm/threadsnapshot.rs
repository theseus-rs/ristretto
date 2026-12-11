use crate::java::lang::thread::build_thread_stack_trace;
use ristretto_classfile::JAVA_25;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{Object, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// JVMTI thread state bits used by `jdk.internal.misc.VM.toThreadState(int)`.
const JVMTI_STATE_ALIVE: i32 = 0x0001;
const JVMTI_STATE_TERMINATED: i32 = 0x0002;
const JVMTI_STATE_RUNNABLE: i32 = 0x0004;
const JVMTI_STATE_WAITING_INDEFINITELY: i32 = 0x0010;
const JVMTI_STATE_WAITING_WITH_TIMEOUT: i32 = 0x0020;
const JVMTI_STATE_BLOCKED_ON_MONITOR_ENTER: i32 = 0x0400;

/// Maps JDK 25 `VirtualThread` state values to JVMTI thread status flags.
fn virtual_thread_status(vt_state: i32) -> i32 {
    match vt_state {
        0 => 0,
        99 => JVMTI_STATE_TERMINATED,
        3..=5 | 15 | 16 => JVMTI_STATE_ALIVE | JVMTI_STATE_WAITING_INDEFINITELY,
        6..=8 | 17 | 18 => JVMTI_STATE_ALIVE | JVMTI_STATE_WAITING_WITH_TIMEOUT,
        12 | 13 => JVMTI_STATE_ALIVE | JVMTI_STATE_BLOCKED_ON_MONITOR_ENTER,
        // STARTED (1), RUNNING (2), UNPARKED (9), YIELDING (10), YIELDED (11), UNBLOCKED (14)
        _ => JVMTI_STATE_ALIVE | JVMTI_STATE_RUNNABLE,
    }
}

#[intrinsic_method(
    "jdk/internal/vm/ThreadSnapshot.create(Ljava/lang/Thread;)Ljdk/internal/vm/ThreadSnapshot;",
    GreaterThanOrEqual(JAVA_25)
)]
pub async fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let target = parameters.pop()?;
    if target.is_null() {
        return Ok(Some(Value::Object(None)));
    }

    let vm = thread.vm()?;
    let (is_virtual, name, carrier_thread, thread_status, park_blocker) = {
        let obj = target.as_object_ref()?;
        let is_virtual = obj.class().name() == "java/lang/VirtualThread";
        let name = obj.value("name").unwrap_or_else(|_| Value::null());
        let park_blocker = obj.value("parkBlocker").unwrap_or_else(|_| Value::null());
        if is_virtual {
            let vt_state = obj.value("state").and_then(|v| v.as_i32()).unwrap_or(0);
            let status = virtual_thread_status(vt_state);
            let carrier = obj.value("carrierThread").unwrap_or_else(|_| Value::null());
            (true, name, carrier, status, park_blocker)
        } else {
            let eetop = obj.value("eetop").and_then(|v| v.as_i64()).unwrap_or(0);
            if eetop <= 0 {
                return Ok(Some(Value::Object(None)));
            }
            let raw_status = if let Ok(holder) = obj.value("holder")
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
            };
            let status = if raw_status == 0 {
                JVMTI_STATE_ALIVE | JVMTI_STATE_RUNNABLE
            } else {
                raw_status | JVMTI_STATE_ALIVE
            };
            (false, name, Value::Object(None), status, park_blocker)
        }
    };

    if !is_virtual {
        let eetop = target
            .as_object_ref()?
            .value("eetop")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let Ok(target_id) = u64::try_from(eetop) else {
            return Ok(Some(Value::Object(None)));
        };
        if target_id != thread.id() && vm.thread_handles().get(&target_id).await.is_none() {
            return Ok(Some(Value::Object(None)));
        }
    }

    let stack_trace = build_thread_stack_trace(&thread, &target).await?;
    let park_blocker_owner = if !park_blocker.is_null()
        && let Ok(blocker_obj) = park_blocker.as_object_ref()
    {
        blocker_obj
            .value("exclusiveOwnerThread")
            .unwrap_or_else(|_| Value::null())
    } else {
        Value::Object(None)
    };

    let snapshot_class = thread.class("jdk/internal/vm/ThreadSnapshot").await?;
    let gc = vm.garbage_collector();
    let mut snapshot = Object::new_in_async(gc, snapshot_class).await?;
    snapshot.set_value("name", name)?;
    snapshot.set_value("threadStatus", Value::Int(thread_status))?;
    snapshot.set_value("carrierThread", carrier_thread)?;
    snapshot.set_value("stackTrace", stack_trace)?;
    if !park_blocker.is_null() {
        // BlockerLockType.PARK_BLOCKER has ordinal 0.
        snapshot.set_value("blockerTypeOrdinal", Value::Int(0))?;
        snapshot.set_value("blockerObject", park_blocker)?;
        snapshot.set_value("parkBlockerOwner", park_blocker_owner)?;
    }

    let value = Value::try_from_object_async(gc, snapshot).await?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_create_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = create(thread, Parameters::new(vec![Value::Object(None)])).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_create_current_thread() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let current = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        current
            .as_object_mut()?
            .set_value("eetop", Value::Long(i64::try_from(thread.id())?))?;
        let result = create(thread, Parameters::new(vec![current]))
            .await?
            .expect("snapshot");
        assert!(!result.is_null());
        let obj = result.as_object_ref()?;
        assert!(obj.value("threadStatus")?.as_i32()? & JVMTI_STATE_ALIVE != 0);
        Ok(())
    }
}
