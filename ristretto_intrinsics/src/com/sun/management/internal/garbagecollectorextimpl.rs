use crate::management::gc_info::set_gc_notification_enabled;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "com/sun/management/internal/GarbageCollectorExtImpl.setNotificationEnabled(Lcom/sun/management/GarbageCollectorMXBean;Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_notification_enabled<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_gc_notification_enabled(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::state::ManagementState;

    #[tokio::test]
    async fn test_set_notification_enabled() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let result = set_notification_enabled(
            thread,
            Parameters::new(vec![Value::Object(None), Value::from(true)]),
        )?;
        assert!(result.is_none());
        let state = ManagementState::for_vm(vm.as_ref())?;
        assert!(state.gc_notifications_enabled());
        Ok(())
    }
}
