use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JvmtiHookRegistry, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/VirtualThread.notifyJvmtiDisableSuspend(Z)V",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn notify_jvmti_disable_suspend<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enter = parameters.pop_bool().unwrap_or(false);
    if let Ok(vm) = thread.vm()
        && let Some(hooks) = JvmtiHookRegistry::try_for_vm(&*vm)
        && hooks.is_active()
    {
        hooks.notify_virtual_thread_disable_suspend(thread.id(), enter);
    }
    Ok(None)
}

#[intrinsic_method("java/lang/VirtualThread.notifyJvmtiEnd()V", GreaterThan(JAVA_17))]
pub fn notify_jvmti_end<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let vthread = parameters.pop().unwrap_or_else(|_| Value::null());
    if let Ok(vm) = thread.vm()
        && let Some(hooks) = JvmtiHookRegistry::try_for_vm(&*vm)
        && hooks.is_active()
    {
        hooks.notify_virtual_thread_end(thread.id(), vthread);
    }
    Ok(None)
}

#[intrinsic_method("java/lang/VirtualThread.notifyJvmtiHideFrames(Z)V", Equal(JAVA_21))]
pub fn notify_jvmti_hide_frames<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hide = parameters.pop_bool().unwrap_or(false);
    if let Ok(vm) = thread.vm()
        && let Some(hooks) = JvmtiHookRegistry::try_for_vm(&*vm)
        && hooks.is_active()
    {
        hooks.notify_virtual_thread_hide_frames(thread.id(), hide);
    }
    Ok(None)
}

#[intrinsic_method("java/lang/VirtualThread.notifyJvmtiMount(Z)V", GreaterThan(JAVA_17))]
pub fn notify_jvmti_mount<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hide = parameters.pop_bool().unwrap_or(false);
    let vthread = parameters.pop().unwrap_or_else(|_| Value::null());
    if let Ok(vm) = thread.vm()
        && let Some(hooks) = JvmtiHookRegistry::try_for_vm(&*vm)
        && hooks.is_active()
    {
        hooks.notify_virtual_thread_mount(thread.id(), vthread, hide);
    }
    Ok(None)
}

#[intrinsic_method("java/lang/VirtualThread.notifyJvmtiStart()V", GreaterThan(JAVA_17))]
pub fn notify_jvmti_start<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let vthread = parameters.pop().unwrap_or_else(|_| Value::null());
    if let Ok(vm) = thread.vm()
        && let Some(hooks) = JvmtiHookRegistry::try_for_vm(&*vm)
        && hooks.is_active()
    {
        hooks.notify_virtual_thread_start(thread.id(), vthread);
    }
    Ok(None)
}

#[intrinsic_method("java/lang/VirtualThread.notifyJvmtiUnmount(Z)V", GreaterThan(JAVA_17))]
pub fn notify_jvmti_unmount<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hide = parameters.pop_bool().unwrap_or(false);
    let vthread = parameters.pop().unwrap_or_else(|_| Value::null());
    if let Ok(vm) = thread.vm()
        && let Some(hooks) = JvmtiHookRegistry::try_for_vm(&*vm)
        && hooks.is_active()
    {
        hooks.notify_virtual_thread_unmount(thread.id(), vthread, hide);
    }
    Ok(None)
}

#[intrinsic_method(
    "java/lang/VirtualThread.postPinnedEvent(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn post_pinned_event<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/lang/VirtualThread.registerNatives()V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/lang/VirtualThread.takeVirtualThreadListToUnblock()Ljava/lang/VirtualThread;",
    GreaterThanOrEqual(JAVA_25)
)]
pub async fn take_virtual_thread_list_to_unblock<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let queue = thread.vm()?.monitor_registry().unblock_queue().clone();
    let head = queue.take_list().await;
    Ok(Some(head))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_notify_jvmti_disable_suspend() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = notify_jvmti_disable_suspend(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_notify_jvmti_end() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = notify_jvmti_end(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_notify_jvmti_hide_frames() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = notify_jvmti_hide_frames(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_notify_jvmti_mount() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = notify_jvmti_mount(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_notify_jvmti_start() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = notify_jvmti_start(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_notify_jvmti_unmount() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = notify_jvmti_unmount(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_post_pinned_event() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = post_pinned_event(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_take_virtual_thread_list_to_unblock() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let vt_class = thread
            .load_and_link_class(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/VirtualThread",
            )?)
            .await?;
        let vt = Value::try_from_object_async(
            vm.garbage_collector(),
            ristretto_classloader::Object::new_in_async(vm.garbage_collector(), vt_class).await?,
        )
        .await?;
        vm.monitor_registry().unblock_queue().enqueue(vt.clone());
        let result = take_virtual_thread_list_to_unblock(thread, Parameters::default()).await?;
        assert_eq!(result, Some(vt));
        Ok(())
    }
}
