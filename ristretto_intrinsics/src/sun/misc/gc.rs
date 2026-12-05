use crate::management::gc_age;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/misc/GC.maxObjectInspectionAge()J", LessThanOrEqual(JAVA_8))]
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
        let (_vm, thread) = crate::test::java8_thread().await?;
        let age = max_object_inspection_age(thread, Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(age >= 0);
        Ok(())
    }
}
