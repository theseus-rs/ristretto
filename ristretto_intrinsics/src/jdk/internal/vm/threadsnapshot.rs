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

    #[test]
    fn test_virtual_thread_status_all_states() {
        assert_eq!(virtual_thread_status(0), 0);
        assert_eq!(virtual_thread_status(99), JVMTI_STATE_TERMINATED);
        for s in [3, 4, 5, 15, 16] {
            assert_eq!(
                virtual_thread_status(s),
                JVMTI_STATE_ALIVE | JVMTI_STATE_WAITING_INDEFINITELY
            );
        }
        for s in [6, 7, 8, 17, 18] {
            assert_eq!(
                virtual_thread_status(s),
                JVMTI_STATE_ALIVE | JVMTI_STATE_WAITING_WITH_TIMEOUT
            );
        }
        for s in [12, 13] {
            assert_eq!(
                virtual_thread_status(s),
                JVMTI_STATE_ALIVE | JVMTI_STATE_BLOCKED_ON_MONITOR_ENTER
            );
        }
        for s in [1, 2, 9, 10, 11, 14] {
            assert_eq!(
                virtual_thread_status(s),
                JVMTI_STATE_ALIVE | JVMTI_STATE_RUNNABLE
            );
        }
    }

    #[tokio::test]
    async fn test_create_edge_cases_and_virtual_thread_and_blocker() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // 1. Platform thread with eetop == 0 => null
        let t_zero = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        t_zero.as_object_mut()?.set_value("eetop", Value::Long(0))?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![t_zero])).await?,
            Some(Value::Object(None))
        );

        // 2. Platform thread with unknown live eetop => null
        let t_missing = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        t_missing
            .as_object_mut()?
            .set_value("eetop", Value::Long(999_999))?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![t_missing])).await?,
            Some(Value::Object(None))
        );

        // 3. Platform thread with non-zero holder.threadStatus and parkBlocker
        let t_blocked = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        let blocker = vm.object("java/lang/Object", "", &[] as &[Value]).await?;
        {
            let mut obj = t_blocked.as_object_mut()?;
            obj.set_value("eetop", Value::Long(i64::try_from(thread.id())?))?;
            if let Ok(holder) = obj.value("holder")
                && let Ok(mut holder_obj) = holder.as_object_mut()
            {
                let _ = holder_obj
                    .set_value("threadStatus", Value::Int(JVMTI_STATE_WAITING_INDEFINITELY));
            }
            let _ = obj.set_value("parkBlocker", blocker);
        }
        let snap = create(thread.clone(), Parameters::new(vec![t_blocked]))
            .await?
            .expect("blocked snapshot");
        assert!(!snap.is_null());

        // 4. VirtualThread snapshot
        let vt_cls = thread.class("java/lang/VirtualThread").await?;
        let mut vt_obj = Object::new(vt_cls)?;
        let _ = vt_obj.set_value("state", Value::Int(5));
        let vt_val = Value::from_object(gc, vt_obj);
        let vt_snap = create(thread, Parameters::new(vec![vt_val]))
            .await?
            .expect("vt snapshot");
        assert!(!vt_snap.is_null());
        Ok(())
    }
}
