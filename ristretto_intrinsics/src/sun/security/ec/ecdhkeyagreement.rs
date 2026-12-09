use crate::sun::security::ec::common::{
    SupportedCurve, bytes_to_java_byte_array, derive_key as ec_derive_key,
    invalid_algorithm_parameter_error, read_java_bytes,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::IllegalStateException;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/ec/ECDHKeyAgreement.deriveKey([B[B[B)[B",
    LessThanOrEqual(JAVA_11)
)]
pub async fn derive_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let encoded_params_ref = parameters.pop_reference()?;
    let w_ref = parameters.pop_reference()?;
    let s_ref = parameters.pop_reference()?;

    let Some(encoded_params_obj) = encoded_params_ref else {
        return Err(
            invalid_algorithm_parameter_error(&thread, "Encoded EC parameters are null").await,
        );
    };
    let encoded_params = read_java_bytes(&encoded_params_obj)?;
    let Some(curve) = SupportedCurve::from_encoded_params(&encoded_params) else {
        return Err(invalid_algorithm_parameter_error(&thread, "Unsupported elliptic curve").await);
    };

    let (Some(s_obj), Some(w_obj)) = (s_ref, w_ref) else {
        return Err(IllegalStateException("ECDH private or public key is null".to_string()).into());
    };
    let s_raw = read_java_bytes(&s_obj)?;
    let w_raw = read_java_bytes(&w_obj)?;

    let Some(secret) = ec_derive_key(curve, &s_raw, &w_raw) else {
        return Err(
            IllegalStateException("Could not derive ECDH shared secret".to_string()).into(),
        );
    };

    let vm = thread.vm()?;
    Ok(Some(bytes_to_java_byte_array(
        vm.garbage_collector(),
        &secret,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::security::ec::common::{
        OID_SECP256R1, OID_SECP384R1, OID_SECP521R1, generate_key_pair,
    };

    #[tokio::test]
    async fn test_ecdh_shared_secret_agreement_all_curves() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let gc = vm.garbage_collector();

        for (curve, oid, secret_len) in [
            (SupportedCurve::Secp256r1, OID_SECP256R1, 32),
            (SupportedCurve::Secp384r1, OID_SECP384R1, 48),
            (SupportedCurve::Secp521r1, OID_SECP521R1, 66),
        ] {
            let (s_a, w_a) = generate_key_pair(curve, &[0x21u8; 140]).expect("key A");
            let (s_b, w_b) = generate_key_pair(curve, &[0x79u8; 140]).expect("key B");

            let secret_ab = derive_key(
                Arc::clone(&thread),
                Parameters::new(vec![
                    bytes_to_java_byte_array(gc, &s_a)?,
                    bytes_to_java_byte_array(gc, &w_b)?,
                    bytes_to_java_byte_array(gc, oid)?,
                ]),
            )
            .await?
            .expect("secret AB");
            let secret_ba = derive_key(
                Arc::clone(&thread),
                Parameters::new(vec![
                    bytes_to_java_byte_array(gc, &s_b)?,
                    bytes_to_java_byte_array(gc, &w_a)?,
                    bytes_to_java_byte_array(gc, oid)?,
                ]),
            )
            .await?
            .expect("secret BA");

            let ab_bytes = secret_ab.as_byte_vec_ref()?;
            let ba_bytes = secret_ba.as_byte_vec_ref()?;
            assert_eq!(ab_bytes.len(), secret_len);
            assert_eq!(*ab_bytes, *ba_bytes);
        }

        let err = derive_key(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(err.is_err());
        Ok(())
    }
}
