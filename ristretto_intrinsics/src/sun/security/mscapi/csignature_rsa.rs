use crate::sun::security::mscapi::blob::build_rsa_public_key_blob;
use crate::sun::security::mscapi::ffi::{new_byte_array, signed_to_bytes, throw_exception};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/mscapi/CSignature$RSA.generatePublicKeyBlob(I[B[B)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn generate_public_key_blob<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let public_exponent = Value::Object(parameters.pop_reference()?);
    let modulus = Value::Object(parameters.pop_reference()?);
    let key_bit_length = parameters.pop_int()?;

    if modulus.is_null() || public_exponent.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/InvalidKeyException",
            "Modulus or public exponent is null",
        )
        .await);
    }
    let modulus_bytes = signed_to_bytes(&modulus.as_byte_vec_ref()?);
    let exp_bytes = signed_to_bytes(&public_exponent.as_byte_vec_ref()?);
    match build_rsa_public_key_blob(key_bit_length, &modulus_bytes, &exp_bytes) {
        Ok(blob) => Ok(Some(new_byte_array(&thread, &blob).await?)),
        Err(message) => {
            Err(throw_exception(&thread, "java/security/InvalidKeyException", message).await)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_generate_public_key_blob_null() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = generate_public_key_blob(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(result.is_err());
    }
}
