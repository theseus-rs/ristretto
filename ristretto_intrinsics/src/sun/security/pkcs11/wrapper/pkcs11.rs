pub(crate) mod cipher;
pub(crate) mod digest;
pub(crate) mod key;
pub(crate) mod lifecycle;
pub(crate) mod object;
pub(crate) mod random;
pub(crate) mod session;
pub(crate) mod sign;

pub use cipher::*;
pub use digest::*;
pub use key::*;
pub use lifecycle::*;
pub use object::*;
pub use random::*;
pub use session::*;
pub use sign::*;

#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::convert::{
    throw_pkcs11_exception, throw_pkcs11_runtime_exception,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{CKR_OK, CkRv, Pkcs11Module, pkcs11_state};
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::Value;
#[cfg(target_family = "wasm")]
use ristretto_types::JavaError::IoException;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::Result;
use ristretto_types::Thread;
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
async fn get_module<T: Thread + 'static>(
    thread: &Arc<T>,
    receiver: &Value,
) -> Result<Arc<Pkcs11Module>> {
    if receiver.is_null() {
        return Err(throw_pkcs11_runtime_exception(thread, "PKCS11 receiver is null").await);
    }
    let id = receiver.as_object_ref()?.value("pNativeData")?.as_i64()?;
    if let Some(module) = pkcs11_state(thread.as_ref())?.get(id) {
        return Ok(module);
    }
    Err(throw_pkcs11_runtime_exception(thread, "PKCS11 module is not connected").await)
}

#[cfg(not(target_family = "wasm"))]
async fn require_fn<T: Thread + 'static, F>(
    thread: &Arc<T>,
    opt: Option<F>,
    name: &str,
) -> Result<F> {
    let Some(func) = opt else {
        return Err(throw_pkcs11_runtime_exception(
            thread,
            &format!("PKCS#11 function not supported: {name}"),
        )
        .await);
    };
    Ok(func)
}

#[cfg(target_family = "wasm")]
async fn wasm_unsupported<T: Thread + 'static>(thread: &Arc<T>) -> ristretto_types::Error {
    let _ = thread;
    IoException("PKCS#11 native libraries are not supported on WebAssembly".to_string()).into()
}

#[cfg(not(target_family = "wasm"))]
async fn check_rv<T: Thread + 'static>(thread: &Arc<T>, rv: CkRv) -> Result<()> {
    if rv == CKR_OK {
        Ok(())
    } else {
        Err(throw_pkcs11_exception(thread, rv, None).await)
    }
}

#[cfg(not(target_family = "wasm"))]
fn buf_mut_ptr_or_dummy(buf: &mut [u8], dummy: &mut u8) -> *mut u8 {
    if buf.is_empty() {
        dummy
    } else {
        buf.as_mut_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Value;
    use ristretto_types::{JavaObject, Parameters, Result};

    #[tokio::test]
    async fn test_library_lifecycle_and_disconnected_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        assert_eq!(
            initialize_library(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            finalize_library(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            disconnect_1(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            None
        );

        let missing = "nonexistent_pkcs11_module_ristretto_test"
            .to_object(&thread)
            .await?;
        let conn_err = connect_1(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), missing, Value::Object(None)]),
        )
        .await;
        assert!(conn_err.is_err());

        // Calling a Cryptoki function on a null/unconnected receiver throws PKCS11RuntimeException
        let info_err = c_get_info(thread.clone(), Parameters::new(vec![Value::Object(None)])).await;
        assert!(info_err.is_err());

        // Check JDK 11 lifecycle methods
        let (_vm11, thread11) = crate::test::java11_thread().await?;
        assert_eq!(
            free_mechanism(thread11.clone(), Parameters::new(vec![Value::Long(42)]))?,
            Some(Value::Long(0))
        );
        assert_eq!(
            disconnect_0(thread11, Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        Ok(())
    }
}
