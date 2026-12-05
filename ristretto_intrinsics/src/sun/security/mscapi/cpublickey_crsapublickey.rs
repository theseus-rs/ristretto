use crate::sun::security::mscapi::blob::{extract_rsa_modulus, extract_rsa_public_exponent};
use crate::sun::security::mscapi::ffi::{new_byte_array, signed_to_bytes, throw_exception};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/mscapi/CPublicKey$CRSAPublicKey.getExponent([B)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_exponent<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_blob = Value::Object(parameters.pop_reference()?);
    let _receiver = parameters.pop().ok();
    if key_blob.is_null() {
        return Err(
            throw_exception(&thread, "java/security/KeyException", "Key blob is null").await,
        );
    }
    let bytes = signed_to_bytes(&key_blob.as_byte_vec_ref()?);
    match extract_rsa_public_exponent(&bytes) {
        Ok(exponent) => Ok(Some(new_byte_array(&thread, &exponent).await?)),
        Err(message) => Err(throw_exception(&thread, "java/security/KeyException", message).await),
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CPublicKey$CRSAPublicKey.getModulus([B)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_modulus<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_blob = Value::Object(parameters.pop_reference()?);
    let _receiver = parameters.pop().ok();
    if key_blob.is_null() {
        return Err(
            throw_exception(&thread, "java/security/KeyException", "Key blob is null").await,
        );
    }
    let bytes = signed_to_bytes(&key_blob.as_byte_vec_ref()?);
    match extract_rsa_modulus(&bytes) {
        Ok(modulus) => Ok(Some(new_byte_array(&thread, &modulus).await?)),
        Err(message) => Err(throw_exception(&thread, "java/security/KeyException", message).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_exponent_and_modulus_null() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        assert!(
            get_exponent(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            get_modulus(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .await
            .is_err()
        );
    }
}
