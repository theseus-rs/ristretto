use crate::sun::security::ec::common::{
    SupportedCurve, bytes_to_java_byte_array, invalid_algorithm_parameter_error,
    key_exception_error, read_java_bytes, sign_digest as ec_sign_digest,
    verify_signed_digest as ec_verify_signed_digest,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/ec/ECDSASignature.signDigest([B[B[B[BI)[B",
    LessThanOrEqual(JAVA_11)
)]
pub async fn sign_digest<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _timing = parameters.pop_int()?;
    let seed_ref = parameters.pop_reference()?;
    let encoded_params_ref = parameters.pop_reference()?;
    let s_ref = parameters.pop_reference()?;
    let digest_ref = parameters.pop_reference()?;

    let Some(encoded_params_obj) = encoded_params_ref else {
        return Err(
            invalid_algorithm_parameter_error(&thread, "Encoded EC parameters are null").await,
        );
    };
    let encoded_params = read_java_bytes(&encoded_params_obj)?;
    let Some(curve) = SupportedCurve::from_encoded_params(&encoded_params) else {
        return Err(invalid_algorithm_parameter_error(&thread, "Unsupported elliptic curve").await);
    };

    let (Some(digest_obj), Some(s_obj)) = (digest_ref, s_ref) else {
        return Err(key_exception_error(&thread, "ECDSA digest or private key is null").await);
    };
    let digest = read_java_bytes(&digest_obj)?;
    let s_raw = read_java_bytes(&s_obj)?;
    let seed = match seed_ref {
        Some(obj) => read_java_bytes(&obj)?,
        None => Vec::new(),
    };

    let Some(signature) = ec_sign_digest(curve, &digest, &s_raw, &seed) else {
        return Err(key_exception_error(&thread, "ECDSA signing failed").await);
    };

    let vm = thread.vm()?;
    Ok(Some(bytes_to_java_byte_array(
        vm.garbage_collector(),
        &signature,
    )?))
}

#[intrinsic_method(
    "sun/security/ec/ECDSASignature.verifySignedDigest([B[B[B[B)Z",
    LessThanOrEqual(JAVA_11)
)]
pub async fn verify_signed_digest<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let encoded_params_ref = parameters.pop_reference()?;
    let w_ref = parameters.pop_reference()?;
    let digest_ref = parameters.pop_reference()?;
    let signature_ref = parameters.pop_reference()?;

    let Some(encoded_params_obj) = encoded_params_ref else {
        return Err(
            invalid_algorithm_parameter_error(&thread, "Encoded EC parameters are null").await,
        );
    };
    let encoded_params = read_java_bytes(&encoded_params_obj)?;
    let Some(curve) = SupportedCurve::from_encoded_params(&encoded_params) else {
        return Err(invalid_algorithm_parameter_error(&thread, "Unsupported elliptic curve").await);
    };

    let (Some(sig_obj), Some(digest_obj), Some(w_obj)) = (signature_ref, digest_ref, w_ref) else {
        return Ok(Some(Value::from(false)));
    };
    let signature = read_java_bytes(&sig_obj)?;
    let digest = read_java_bytes(&digest_obj)?;
    let w = read_java_bytes(&w_obj)?;

    let verified = ec_verify_signed_digest(curve, &signature, &digest, &w);
    Ok(Some(Value::from(verified)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::security::ec::common::{
        OID_SECP256R1, OID_SECP384R1, OID_SECP521R1, generate_key_pair,
    };

    #[tokio::test]
    async fn test_sign_and_verify_all_curves_and_digest_lengths() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let gc = vm.garbage_collector();

        for (curve, oid, sig_len) in [
            (SupportedCurve::Secp256r1, OID_SECP256R1, 64),
            (SupportedCurve::Secp384r1, OID_SECP384R1, 96),
            (SupportedCurve::Secp521r1, OID_SECP521R1, 132),
        ] {
            let (s_bytes, w_bytes) = generate_key_pair(curve, &[0x42u8; 140]).expect("key pair");
            // Simulate Java BigInteger.toByteArray() with leading 0x00 sign byte.
            let mut s_signed = Vec::with_capacity(s_bytes.len() + 1);
            s_signed.push(0x00);
            s_signed.extend_from_slice(&s_bytes);

            // Test short (SHA-1: 20B), medium (SHA-256: 32B), and long (70B > 521 bits) digests.
            for digest_len in [20u8, 32, 48, 64, 70] {
                let digest: Vec<u8> = (0..digest_len).map(|i| i.wrapping_mul(7)).collect();
                let sig_val = sign_digest(
                    Arc::clone(&thread),
                    Parameters::new(vec![
                        bytes_to_java_byte_array(gc, &digest)?,
                        bytes_to_java_byte_array(gc, &s_signed)?,
                        bytes_to_java_byte_array(gc, oid)?,
                        bytes_to_java_byte_array(gc, &[0x11u8; 140])?,
                        Value::Int(1),
                    ]),
                )
                .await?
                .expect("signature");
                assert_eq!(sig_val.as_byte_vec_ref()?.len(), sig_len);

                let ok = verify_signed_digest(
                    Arc::clone(&thread),
                    Parameters::new(vec![
                        sig_val.clone(),
                        bytes_to_java_byte_array(gc, &digest)?,
                        bytes_to_java_byte_array(gc, &w_bytes)?,
                        bytes_to_java_byte_array(gc, oid)?,
                    ]),
                )
                .await?;
                assert_eq!(ok, Some(Value::from(true)));

                // Tampered digest must fail verification (returns false, does not throw).
                let mut bad_digest = digest.clone();
                if let Some(first) = bad_digest.first_mut() {
                    *first ^= 0xFF;
                }
                let bad = verify_signed_digest(
                    Arc::clone(&thread),
                    Parameters::new(vec![
                        sig_val,
                        bytes_to_java_byte_array(gc, &bad_digest)?,
                        bytes_to_java_byte_array(gc, &w_bytes)?,
                        bytes_to_java_byte_array(gc, oid)?,
                    ]),
                )
                .await?;
                assert_eq!(bad, Some(Value::from(false)));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_null_params_throw_invalid_algorithm_parameter() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let res = sign_digest(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
            ]),
        )
        .await;
        assert!(res.is_err());

        let vres = verify_signed_digest(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(vres.is_err());
        Ok(())
    }
}
