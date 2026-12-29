//! Shared pure-Rust NIST elliptic-curve primitives backing Java 11 `SunEC` intrinsics
//! (`secp256r1`, `secp384r1`, and `secp521r1`).

use elliptic_curve::group::Curve as GroupCurve;
use elliptic_curve::group::Group;
use elliptic_curve::group::prime::PrimeCurveAffine;
use elliptic_curve::ops::Invert;
use elliptic_curve::sec1::{FromSec1Point, ModulusSize, ToSec1Point};
use elliptic_curve::{
    AffinePoint, CurveArithmetic, Field, FieldBytes, FieldBytesSize, NonZeroScalar, PrimeField,
    ProjectivePoint, PublicKey, Scalar,
};
use p256::NistP256;
use p384::NistP384;
use p521::NistP521;
use ristretto_classloader::{GcObject, Reference, Value};
use ristretto_gc::GarbageCollector;
use ristretto_types::{Error, JavaObject, Result, Thread};
use std::sync::Arc;

/// DER-encoded OID for `secp256r1` (`1.2.840.10045.3.1.7`).
pub(crate) const OID_SECP256R1: &[u8] =
    &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
/// DER-encoded OID for `secp384r1` (`1.3.132.0.34`).
pub(crate) const OID_SECP384R1: &[u8] = &[0x06, 0x05, 0x2B, 0x81, 0x04, 0x00, 0x22];
/// DER-encoded OID for `secp521r1` (`1.3.132.0.35`).
pub(crate) const OID_SECP521R1: &[u8] = &[0x06, 0x05, 0x2B, 0x81, 0x04, 0x00, 0x23];

/// Supported NIST prime curves in Java 11 `SunEC`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SupportedCurve {
    Secp256r1,
    Secp384r1,
    Secp521r1,
}

impl SupportedCurve {
    /// Parses a bare ASN.1 DER `OBJECT IDENTIFIER` encoding of curve parameters.
    #[must_use]
    pub(crate) fn from_encoded_params(encoded_params: &[u8]) -> Option<Self> {
        match encoded_params {
            OID_SECP256R1 => Some(Self::Secp256r1),
            OID_SECP384R1 => Some(Self::Secp384r1),
            OID_SECP521R1 => Some(Self::Secp521r1),
            _ => None,
        }
    }
}

/// Extracts unsigned bytes from a Java `byte[]` `GcObject`.
pub(crate) fn read_java_bytes(array: &GcObject) -> Result<Vec<u8>> {
    Ok(array.as_bytes()?.to_vec())
}

/// Allocates a Java `byte[]` from unsigned Rust bytes.
pub(crate) fn bytes_to_java_byte_array(gc: &Arc<GarbageCollector>, bytes: &[u8]) -> Result<Value> {
    let signed: Vec<i8> = bytes.iter().map(|&b| b.cast_signed()).collect();
    Ok(Value::try_new_object(gc, Reference::from(signed))?)
}

/// Throws a Java `java.security.InvalidAlgorithmParameterException`.
pub(crate) async fn invalid_algorithm_parameter_error<T: Thread + 'static>(
    thread: &Arc<T>,
    message: &str,
) -> Error {
    match message.to_object(thread.as_ref()).await {
        Ok(msg_val) => match thread
            .object(
                "java/security/InvalidAlgorithmParameterException",
                "Ljava/lang/String;",
                &[msg_val],
            )
            .await
        {
            Ok(throwable) => Error::Throwable(throwable),
            Err(err) => err,
        },
        Err(err) => err,
    }
}

/// Throws a Java `java.security.KeyException`.
pub(crate) async fn key_exception_error<T: Thread + 'static>(
    thread: &Arc<T>,
    message: &str,
) -> Error {
    match message.to_object(thread.as_ref()).await {
        Ok(msg_val) => match thread
            .object(
                "java/security/KeyException",
                "Ljava/lang/String;",
                &[msg_val],
            )
            .await
        {
            Ok(throwable) => Error::Throwable(throwable),
            Err(err) => err,
        },
        Err(err) => err,
    }
}

/// Reduces an arbitrary-length big-endian unsigned byte slice modulo the curve order `n` using
/// constant-time Horner evaluation over `Scalar<C>`.
fn reduce_be_bytes_mod_n<C: CurveArithmetic>(bytes: &[u8]) -> Scalar<C>
where
    Scalar<C>: From<u64>,
{
    let base = Scalar::<C>::from(256u64);
    let mut acc = Scalar::<C>::ZERO;
    for &byte in bytes {
        acc = acc * base + Scalar::<C>::from(u64::from(byte));
    }
    acc
}

/// Converts a precomputed ECDSA digest into a scalar modulo `n` per FIPS 186-4 / `OpenJDK` `SunEC`.
///
/// Handles arbitrary digest lengths (including digests shorter than `order_bytes / 2`, such as
/// SHA-1/SHA-256 on P-521, and digests longer than `order_bits`, including the 7-bit right shift
/// for P-521 when `digest.len() * 8 > 521`).
fn digest_to_scalar<C: CurveArithmetic>(digest: &[u8], order_bits: usize) -> Scalar<C>
where
    Scalar<C>: From<u64>,
{
    let digest_bits = digest.len().saturating_mul(8);
    if digest_bits <= order_bits {
        return reduce_be_bytes_mod_n::<C>(digest);
    }
    let byte_len = order_bits.div_ceil(8);
    let mut truncated = digest.get(..byte_len).unwrap_or(digest).to_vec();
    let excess_bits = (byte_len * 8) - order_bits;
    if excess_bits > 0 {
        let mut carry = 0u8;
        for byte in &mut truncated {
            let next_carry = *byte << (8 - excess_bits);
            *byte = (*byte >> excess_bits) | carry;
            carry = next_carry;
        }
    }
    reduce_be_bytes_mod_n::<C>(&truncated)
}

/// Parses a strictly in-range non-zero scalar `1 <= s < n` from big-endian unsigned bytes (with
/// optional leading `0x00` bytes from Java `BigInteger.toByteArray()`).
fn parse_nonzero_scalar<C: CurveArithmetic>(
    raw_be: &[u8],
    order_bytes: usize,
) -> Option<NonZeroScalar<C>> {
    if raw_be.is_empty() {
        return None;
    }
    // Strip leading zeros (e.g., sign byte from Java `BigInteger.toByteArray()`).
    let first_nonzero = raw_be.iter().position(|&b| b != 0)?;
    let trimmed = raw_be.get(first_nonzero..)?;
    if trimmed.len() > order_bytes {
        return None;
    }
    let mut repr = FieldBytes::<C>::default();
    let repr_slice = repr.as_mut_slice();
    if repr_slice.len() != order_bytes {
        return None;
    }
    let offset = order_bytes - trimmed.len();
    repr_slice.get_mut(offset..)?.copy_from_slice(trimmed);
    Option::from(NonZeroScalar::<C>::from_repr(repr))
}

/// Derives a uniform non-zero scalar from caller-provided `seed` bytes (or OS CSPRNG fallback if
/// `seed` is short/empty or reduces to zero).
fn derive_nonzero_scalar<C: CurveArithmetic>(
    seed: &[u8],
    order_bytes: usize,
) -> Option<NonZeroScalar<C>>
where
    Scalar<C>: From<u64>,
{
    if seed.len() >= order_bytes {
        let candidate = reduce_be_bytes_mod_n::<C>(seed);
        if let Some(nz) = Option::from(NonZeroScalar::<C>::new(candidate)) {
            return Some(nz);
        }
    }
    let mut rng_buf = vec![0u8; order_bytes * 2];
    for _ in 0..16 {
        if getrandom::fill(&mut rng_buf).is_err() {
            return None;
        }
        let candidate = reduce_be_bytes_mod_n::<C>(&rng_buf);
        if let Some(nz) = Option::from(NonZeroScalar::<C>::new(candidate)) {
            return Some(nz);
        }
    }
    None
}

/// Validates and decodes an uncompressed SEC1 public point `04 || X || Y` of exact length
/// `1 + 2 * field_bytes` (matching `OpenJDK` `SunEC` which rejects compressed points and infinity).
fn decode_uncompressed_public_key<C>(w: &[u8], field_bytes: usize) -> Option<PublicKey<C>>
where
    C: CurveArithmetic,
    FieldBytesSize<C>: ModulusSize,
    AffinePoint<C>: FromSec1Point<C> + ToSec1Point<C>,
{
    let expected_len = 1 + 2 * field_bytes;
    if w.len() != expected_len || w.first().copied() != Some(0x04) {
        return None;
    }
    PublicKey::<C>::from_sec1_bytes(w).ok()
}

fn generate_key_pair_for<C>(seed: &[u8], order_bytes: usize) -> Option<(Vec<u8>, Vec<u8>)>
where
    C: CurveArithmetic,
    FieldBytesSize<C>: ModulusSize,
    Scalar<C>: From<u64>,
    AffinePoint<C>: FromSec1Point<C> + ToSec1Point<C>,
{
    let secret = derive_nonzero_scalar::<C>(seed, order_bytes)?;
    let public = PublicKey::<C>::from_secret_scalar(&secret);
    let s_bytes = secret.to_repr().as_slice().to_vec();
    let w_bytes = public.to_sec1_point(false).as_bytes().to_vec();
    Some((s_bytes, w_bytes))
}

fn sign_digest_for<C>(
    digest: &[u8],
    s_raw: &[u8],
    seed: &[u8],
    order_bits: usize,
    order_bytes: usize,
) -> Option<Vec<u8>>
where
    C: CurveArithmetic,
    FieldBytesSize<C>: ModulusSize,
    Scalar<C>: From<u64>,
    AffinePoint<C>: FromSec1Point<C> + ToSec1Point<C> + PrimeCurveAffine,
{
    let d = parse_nonzero_scalar::<C>(s_raw, order_bytes)?;
    let e = digest_to_scalar::<C>(digest, order_bits);

    for attempt in 0..16u8 {
        let k = if attempt == 0 {
            derive_nonzero_scalar::<C>(seed, order_bytes)?
        } else {
            derive_nonzero_scalar::<C>(&[], order_bytes)?
        };
        let point = (ProjectivePoint::<C>::generator() * k.as_ref()).to_affine();
        let encoded = point.to_sec1_point(false);
        let x_bytes = encoded.x()?;
        let r = reduce_be_bytes_mod_n::<C>(x_bytes.as_slice());
        if bool::from(r.is_zero()) {
            continue;
        }
        let k_inv = k.invert();
        let s_sig = *k_inv * (e + r * *d);
        if bool::from(s_sig.is_zero()) {
            continue;
        }
        let r_bytes = r.to_repr();
        let s_bytes = s_sig.to_repr();
        let mut sig = Vec::with_capacity(order_bytes * 2);
        sig.extend_from_slice(r_bytes.as_slice());
        sig.extend_from_slice(s_bytes.as_slice());
        return Some(sig);
    }
    None
}

fn verify_signed_digest_for<C>(
    signature: &[u8],
    digest: &[u8],
    public_key_bytes: &[u8],
    order_bits: usize,
    order_bytes: usize,
    field_bytes: usize,
) -> bool
where
    C: CurveArithmetic,
    FieldBytesSize<C>: ModulusSize,
    Scalar<C>: From<u64>,
    AffinePoint<C>: FromSec1Point<C> + ToSec1Point<C> + PrimeCurveAffine,
{
    if signature.is_empty()
        || !signature.len().is_multiple_of(2)
        || signature.len() > order_bytes * 2
    {
        return false;
    }
    let Some(public_key) = decode_uncompressed_public_key::<C>(public_key_bytes, field_bytes)
    else {
        return false;
    };
    let half = signature.len() / 2;
    let (Some(r_slice), Some(s_slice)) = (signature.get(..half), signature.get(half..)) else {
        return false;
    };
    let (Some(sig_r), Some(sig_s)) = (
        parse_nonzero_scalar::<C>(r_slice, order_bytes),
        parse_nonzero_scalar::<C>(s_slice, order_bytes),
    ) else {
        return false;
    };
    let msg_scalar = digest_to_scalar::<C>(digest, order_bits);
    let s_inv = sig_s.invert();
    let u1 = msg_scalar * *s_inv;
    let u2 = *sig_r * *s_inv;
    let point = (ProjectivePoint::<C>::generator() * u1) + (public_key.to_projective() * u2);
    if bool::from(point.is_identity()) {
        return false;
    }
    let affine = point.to_affine();
    let encoded = affine.to_sec1_point(false);
    let Some(x_bytes) = encoded.x() else {
        return false;
    };
    let computed_r = reduce_be_bytes_mod_n::<C>(x_bytes.as_slice());
    computed_r == *sig_r
}

fn derive_key_for<C>(
    s_raw: &[u8],
    w: &[u8],
    order_bytes: usize,
    field_bytes: usize,
) -> Option<Vec<u8>>
where
    C: CurveArithmetic,
    FieldBytesSize<C>: ModulusSize,
    AffinePoint<C>: FromSec1Point<C> + ToSec1Point<C>,
{
    let d = parse_nonzero_scalar::<C>(s_raw, order_bytes)?;
    let public_key = decode_uncompressed_public_key::<C>(w, field_bytes)?;
    let shared = elliptic_curve::ecdh::diffie_hellman(d, public_key.as_affine());
    Some(shared.raw_secret_bytes().as_slice().to_vec())
}

/// Generates an EC key pair `(private_s_be, uncompressed_public_w)` for `curve`.
#[must_use]
pub(crate) fn generate_key_pair(curve: SupportedCurve, seed: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    match curve {
        SupportedCurve::Secp256r1 => generate_key_pair_for::<NistP256>(seed, 32),
        SupportedCurve::Secp384r1 => generate_key_pair_for::<NistP384>(seed, 48),
        SupportedCurve::Secp521r1 => generate_key_pair_for::<NistP521>(seed, 66),
    }
}

/// Signs `digest` using private scalar `s_raw` and returns an IEEE P1363 `r || s` signature.
#[must_use]
pub(crate) fn sign_digest(
    curve: SupportedCurve,
    digest: &[u8],
    s_raw: &[u8],
    seed: &[u8],
) -> Option<Vec<u8>> {
    match curve {
        SupportedCurve::Secp256r1 => sign_digest_for::<NistP256>(digest, s_raw, seed, 256, 32),
        SupportedCurve::Secp384r1 => sign_digest_for::<NistP384>(digest, s_raw, seed, 384, 48),
        SupportedCurve::Secp521r1 => sign_digest_for::<NistP521>(digest, s_raw, seed, 521, 66),
    }
}

/// Verifies an IEEE P1363 `r || s` signature over `digest` against uncompressed public key `w`.
#[must_use]
pub(crate) fn verify_signed_digest(
    curve: SupportedCurve,
    signature: &[u8],
    digest: &[u8],
    w: &[u8],
) -> bool {
    match curve {
        SupportedCurve::Secp256r1 => {
            verify_signed_digest_for::<NistP256>(signature, digest, w, 256, 32, 32)
        }
        SupportedCurve::Secp384r1 => {
            verify_signed_digest_for::<NistP384>(signature, digest, w, 384, 48, 48)
        }
        SupportedCurve::Secp521r1 => {
            verify_signed_digest_for::<NistP521>(signature, digest, w, 521, 66, 66)
        }
    }
}

/// Performs ECDH key agreement and returns the fixed-length big-endian shared secret X-coordinate.
#[must_use]
pub(crate) fn derive_key(curve: SupportedCurve, s_raw: &[u8], w: &[u8]) -> Option<Vec<u8>> {
    match curve {
        SupportedCurve::Secp256r1 => derive_key_for::<NistP256>(s_raw, w, 32, 32),
        SupportedCurve::Secp384r1 => derive_key_for::<NistP384>(s_raw, w, 48, 48),
        SupportedCurve::Secp521r1 => derive_key_for::<NistP521>(s_raw, w, 66, 66),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::VM;

    #[test]
    fn test_ec_curves_keygen_sign_verify_ecdh_and_edge_cases() {
        assert_eq!(
            SupportedCurve::from_encoded_params(OID_SECP256R1),
            Some(SupportedCurve::Secp256r1)
        );
        assert_eq!(
            SupportedCurve::from_encoded_params(OID_SECP384R1),
            Some(SupportedCurve::Secp384r1)
        );
        assert_eq!(
            SupportedCurve::from_encoded_params(OID_SECP521R1),
            Some(SupportedCurve::Secp521r1)
        );
        assert_eq!(SupportedCurve::from_encoded_params(&[0x06, 0x01]), None);

        for curve in [
            SupportedCurve::Secp256r1,
            SupportedCurve::Secp384r1,
            SupportedCurve::Secp521r1,
        ] {
            // Deterministic seed + short/zero seed fallback (getrandom)
            let seed = vec![0x42u8; 80];
            let (s1, w1) = generate_key_pair(curve, &seed).expect("kp1");
            let (s2, w2) = generate_key_pair(curve, &[]).expect("kp2");
            let _ = generate_key_pair(curve, &[0u8; 80]).expect("kp3");

            // ECDH symmetry
            let sh1 = derive_key(curve, &s1, &w2).expect("ecdh1");
            let sh2 = derive_key(curve, &s2, &w1).expect("ecdh2");
            assert_eq!(sh1, sh2);

            // Sign & verify with normal digest, short digest, and >521-bit digest (hits right-shift)
            for digest in [vec![0x11u8; 20], vec![0x22u8; 48], vec![0xAAu8; 72]] {
                // Prepend leading 0x00 to exercise BigInteger sign-byte stripping
                let mut padded_s = vec![0u8];
                padded_s.extend_from_slice(&s1);
                let sig = sign_digest(curve, &digest, &padded_s, &seed).expect("sig");
                assert!(verify_signed_digest(curve, &sig, &digest, &w1));

                // Tampered digest fails verification
                let mut bad_digest = digest;
                if let Some(first) = bad_digest.first_mut() {
                    *first ^= 0xFF;
                }
                assert!(!verify_signed_digest(curve, &sig, &bad_digest, &w1));
            }

            // Invalid signatures & points & scalars
            assert!(!verify_signed_digest(curve, &[], b"msg", &w1));
            assert!(!verify_signed_digest(curve, &[1, 2, 3], b"msg", &w1));
            assert!(!verify_signed_digest(curve, &[0u8; 200], b"msg", &w1));
            assert!(!verify_signed_digest(curve, &[0u8; 64], b"msg", &w1));
            assert!(!verify_signed_digest(
                curve,
                &[1u8; 64],
                b"msg",
                &[0x02; 33]
            ));
            assert!(derive_key(curve, &[], &w1).is_none());
            assert!(derive_key(curve, &[0u8; 10], &w1).is_none());
            assert!(derive_key(curve, &[1u8; 80], &w1).is_none());
            assert!(derive_key(curve, &s1, &[0x03; 10]).is_none());
        }
    }

    #[tokio::test]
    async fn test_ec_java_helpers_and_exceptions() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let arr = bytes_to_java_byte_array(vm.garbage_collector(), &[1, 2, 0xFF])?;
        let Value::Object(Some(gc_obj)) = arr else {
            panic!("expected byte[]");
        };
        assert_eq!(read_java_bytes(&gc_obj)?, vec![1, 2, 0xFF]);

        let err1 = invalid_algorithm_parameter_error(&thread, "bad curve").await;
        assert!(matches!(err1, Error::Throwable(_)));
        let err2 = key_exception_error(&thread, "bad key").await;
        assert!(matches!(err2, Error::Throwable(_)));
        Ok(())
    }
}
