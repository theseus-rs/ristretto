use crate::sun::security::smartcardio::backend::PcscState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/smartcardio/PlatformPCSC.initialize(Ljava/lang/String;)V",
    Any
)]
pub fn initialize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(lib_name_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("PCSC library name is null".to_string())).into());
    };
    let lib_name = Value::Object(Some(lib_name_ref)).as_string()?;
    let vm = thread.vm()?;
    let state = PcscState::for_vm(&*vm)?;
    state.initialize(&lib_name)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_initialize_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let err = initialize(thread, Parameters::new(vec![Value::Object(None)])).unwrap_err();
        assert!(err.to_string().contains("PCSC library name is null"));
    }

    #[tokio::test]
    async fn test_initialize_missing_library_throws_io_exception() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let path = "/nonexistent/ristretto_missing_libpcsclite.so"
            .to_object(&thread)
            .await?;
        let err = initialize(thread, Parameters::new(vec![path])).unwrap_err();
        assert!(matches!(
            err,
            ristretto_types::Error::JavaError(ristretto_types::JavaError::IoException(_))
        ));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn test_initialize_missing_symbol_and_real_framework() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let wrong_lib = "/usr/lib/libSystem.B.dylib".to_object(&thread).await?;
        let err = initialize(thread.clone(), Parameters::new(vec![wrong_lib])).unwrap_err();
        assert!(err.to_string().contains("Symbol not found"));

        let pcsc_lib = "/System/Library/Frameworks/PCSC.framework/Versions/Current/PCSC"
            .to_object(&thread)
            .await?;
        assert_eq!(None, initialize(thread, Parameters::new(vec![pcsc_lib]))?);
        Ok(())
    }
}
