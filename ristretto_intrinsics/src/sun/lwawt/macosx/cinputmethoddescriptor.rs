use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CInputMethodDescriptor.nativeGetAvailableLocales()Ljava/util/List;",
    Any
)]
pub async fn native_get_available_locales<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let list = thread.object("java/util/ArrayList", "", &[]).await?;
    if let Some(locale) = thread
        .invoke("java/util/Locale", "getDefault()Ljava/util/Locale;", &[])
        .await?
    {
        let _ = thread
            .invoke(
                "java/util/ArrayList",
                "add(Ljava/lang/Object;)Z",
                &[list.clone(), locale],
            )
            .await;
    }
    Ok(Some(list))
}

#[intrinsic_method("sun/lwawt/macosx/CInputMethodDescriptor.nativeInit()V", Any)]
pub fn native_init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cinput_method_descriptor() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(native_init(thread.clone(), Parameters::default())?, None);
        let list = native_get_available_locales(thread, Parameters::default())
            .await?
            .expect("list");
        assert!(!list.is_null());
        Ok(())
    }
}
