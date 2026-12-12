use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classfile::{JAVA_8, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "com/sun/media/sound/Platform.nGetExtraLibraries()Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn n_get_extra_libraries<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Java 8 tokenizes this list even when no additional libraries are required.
    Ok(Some(thread.intern_string("").await?))
}

#[intrinsic_method(
    "com/sun/media/sound/Platform.nGetLibraryForFeature(I)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn n_get_library_for_feature<T: ristretto_types::Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "com/sun/media/sound/Platform.nIsBigEndian()Z",
    LessThanOrEqual(JAVA_21)
)]
pub fn n_is_big_endian<T: ristretto_types::Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let big_endian = cfg!(target_endian = "big");
    Ok(Some(Value::from(big_endian)))
}

#[intrinsic_method("com/sun/media/sound/Platform.nIsSigned8()Z", LessThanOrEqual(JAVA_8))]
pub fn n_is_signed_8<T: ristretto_types::Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_n_get_extra_libraries() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = n_get_extra_libraries(thread, Parameters::default()).await?;
        assert_eq!(result.expect("library list").as_string()?.as_str(), "");
        Ok(())
    }

    #[tokio::test]
    async fn test_n_get_library_for_feature() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = n_get_library_for_feature(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_is_big_endian() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = n_is_big_endian(thread, Parameters::default())?;
        let big_endian = cfg!(target_endian = "big");
        assert_eq!(result, Some(Value::from(big_endian)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_is_signed_8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = n_is_signed_8(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }
}
