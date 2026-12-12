use crate::sun::security::ec::common::{
    SupportedCurve, bytes_to_java_byte_array, generate_key_pair, invalid_algorithm_parameter_error,
    key_exception_error, read_java_bytes,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/ec/ECKeyPairGenerator.generateECKeyPair(I[B[B)[Ljava/lang/Object;",
    LessThanOrEqual(JAVA_11)
)]
pub async fn generate_ec_key_pair<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let seed_ref = parameters.pop_reference()?;
    let encoded_params_ref = parameters.pop_reference()?;
    let _key_size = parameters.pop_int()?;

    let Some(encoded_params_obj) = encoded_params_ref else {
        return Err(
            invalid_algorithm_parameter_error(&thread, "Encoded EC parameters are null").await,
        );
    };
    let encoded_params = read_java_bytes(&encoded_params_obj)?;
    let Some(curve) = SupportedCurve::from_encoded_params(&encoded_params) else {
        return Err(invalid_algorithm_parameter_error(&thread, "Unsupported elliptic curve").await);
    };

    let seed = match seed_ref {
        Some(obj) => read_java_bytes(&obj)?,
        None => Vec::new(),
    };

    let Some((s_bytes, w_bytes)) = generate_key_pair(curve, &seed) else {
        return Err(key_exception_error(&thread, "Failed to generate EC key pair").await);
    };

    let array_class = thread.class("[[B").await?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let s_val = bytes_to_java_byte_array(gc, &s_bytes)?;
    let w_val = bytes_to_java_byte_array(gc, &w_bytes)?;
    let reference = Reference::try_from((array_class, vec![s_val, w_val]))?;
    Ok(Some(Value::try_new_object_async(gc, reference).await?))
}

#[intrinsic_method(
    "sun/security/ec/ECKeyPairGenerator.isCurveSupported([B)Z",
    LessThanOrEqual(JAVA_11)
)]
pub fn is_curve_supported<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let encoded_params_ref = parameters.pop_reference()?;
    let supported = match encoded_params_ref {
        Some(obj) => {
            let bytes = read_java_bytes(&obj)?;
            SupportedCurve::from_encoded_params(&bytes).is_some()
        }
        None => false,
    };
    Ok(Some(Value::from(supported)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::security::ec::common::{OID_SECP256R1, OID_SECP384R1, OID_SECP521R1};

    #[tokio::test]
    async fn test_is_curve_supported() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let gc = vm.garbage_collector();

        for (oid, expected) in [
            (OID_SECP256R1, true),
            (OID_SECP384R1, true),
            (OID_SECP521R1, true),
            (&[0x06, 0x02, 0x01, 0x02][..], false),
        ] {
            let params = bytes_to_java_byte_array(gc, oid)?;
            let result = is_curve_supported(Arc::clone(&thread), Parameters::new(vec![params]))?;
            assert_eq!(result, Some(Value::from(expected)));
        }

        let null_result = is_curve_supported(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(null_result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_generate_ec_key_pair_all_nist_curves() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let gc = vm.garbage_collector();

        for (bits, oid, s_len, w_len) in [
            (256, OID_SECP256R1, 32, 65),
            (384, OID_SECP384R1, 48, 97),
            (521, OID_SECP521R1, 66, 133),
        ] {
            let seed = vec![0x5Au8; (s_len + 1) * 2];
            let result = generate_ec_key_pair(
                Arc::clone(&thread),
                Parameters::new(vec![
                    Value::Int(bits),
                    bytes_to_java_byte_array(gc, oid)?,
                    bytes_to_java_byte_array(gc, &seed)?,
                ]),
            )
            .await?
            .expect("key pair");
            let (_, elements) = result.as_class_vec_ref()?;
            assert_eq!(elements.len(), 2);
            let s_bytes = elements.first().expect("s").as_byte_vec_ref()?;
            let w_bytes = elements.get(1).expect("w").as_byte_vec_ref()?;
            assert_eq!(s_bytes.len(), s_len);
            assert_eq!(w_bytes.len(), w_len);
            assert_eq!(w_bytes.first().copied(), Some(0x04));
        }

        let err = generate_ec_key_pair(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(err.is_err());
        Ok(())
    }
}
