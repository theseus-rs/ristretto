use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WInputMethodDescriptor.getNativeAvailableLocales()[Ljava/util/Locale;",
    Any
)]
pub async fn get_native_available_locales<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let default_locale = thread
        .invoke("java/util/Locale", "getDefault()Ljava/util/Locale;", &[])
        .await?
        .unwrap_or_else(Value::null);
    let locale_arr_class = vm.class("[Ljava/util/Locale;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((locale_arr_class, vec![default_locale]))?,
    )
    .await?;
    Ok(Some(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_native_available_locales() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_native_available_locales(thread, Parameters::default()).await?;
        assert!(result.is_some());
        Ok(())
    }
}
