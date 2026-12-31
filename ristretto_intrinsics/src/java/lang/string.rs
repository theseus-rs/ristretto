use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Synchronous zero-allocation fast path for `java/lang/String.intern()Ljava/lang/String;`.
///
/// Reads compact Latin-1 string bytes into a stack buffer and interns directly in the VM string
/// pool (reusing `this` when not yet pooled), avoiding async suspension and duplicate string
/// allocation on hot `String.intern()` workloads.
///
/// # Errors
/// Returns an error if the VM cannot be accessed.
pub fn intern_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(this_str))] = args else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let interned = this_str
        .with_java_str_fast(|key| vm.try_intern_string_object_sync(key, *this_str))
        .flatten();
    Ok(interned.map(BorrowedReturn::Object))
}

#[intrinsic_method(
    "java/lang/String.intern()Ljava/lang/String;",
    Any,
    fast_sync = intern_fast
)]
pub async fn intern<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let value = value.as_string()?;

    let value = thread.intern_string(&value).await?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_intern() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = "foo".to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(value.clone());
        let result = intern(thread, parameters).await?;
        assert_eq!(result, Some(value));
        Ok(())
    }
}
