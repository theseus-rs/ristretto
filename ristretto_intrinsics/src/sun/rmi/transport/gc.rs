use crate::management::gc_age;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/rmi/transport/GC.maxObjectInspectionAge()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn max_object_inspection_age<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    gc_age::max_object_inspection_age(thread.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_max_object_inspection_age() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let age = max_object_inspection_age(thread, Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(age >= 0);
        Ok(())
    }
}
