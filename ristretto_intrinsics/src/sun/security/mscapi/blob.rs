//! Pure-Rust `CryptoAPI` (`PUBLICKEYBLOB`/`PRIVATEKEYBLOB`) and CNG (`BCRYPT_RSAKEY_BLOB`)
//! RSA key blob builders and parsers shared across `SunMSCAPI` intrinsics.

const PUBLICKEYBLOB_TYPE: u8 = 6;
const PRIVATEKEYBLOB_TYPE: u8 = 7;
const CUR_BLOB_VERSION: u8 = 2;
const CALG_RSA_KEYX: u32 = 0x0000_A400;
const RSA1_MAGIC: u32 = 0x3141_5352; // "RSA1" (BCRYPT_RSAPUBLIC_MAGIC / CAPI RSAPUBKEY public)
const RSA2_MAGIC: u32 = 0x3241_5352; // "RSA2" (CAPI RSAPUBKEY private)

/// Strip optional leading positive-sign `0x00` bytes from a Java `BigInteger.toByteArray()`
/// representation, returning at least one byte.
fn strip_leading_zero_bytes(bytes: &[u8]) -> &[u8] {
    let first_nonzero = bytes.iter().position(|&byte| byte != 0);
    match first_nonzero {
        Some(idx) => bytes.get(idx..).unwrap_or(&[]),
        None => bytes.get(bytes.len().saturating_sub(1)..).unwrap_or(&[]),
    }
}

/// Convert a big-endian unsigned integer slice into a fixed-length little-endian byte buffer.
fn be_to_le_fixed(be_bytes: &[u8], target_len: usize) -> Result<Vec<u8>, &'static str> {
    let stripped = strip_leading_zero_bytes(be_bytes);
    if stripped.len() > target_len {
        return Err("RSA key component exceeds expected key bit length");
    }
    let mut out = vec![0u8; target_len];
    for (idx, &byte) in stripped.iter().rev().enumerate() {
        if let Some(slot) = out.get_mut(idx) {
            *slot = byte;
        }
    }
    Ok(out)
}

/// Parse a big-endian RSA public exponent (at most 4 significant bytes) into a `u32`.
fn parse_pubexp_u32(be_bytes: &[u8]) -> Result<u32, &'static str> {
    let stripped = strip_leading_zero_bytes(be_bytes);
    if stripped.len() > 4 {
        return Err("RSA public exponent exceeds 32 bits");
    }
    let mut val = 0u32;
    for &byte in stripped {
        val = (val << 8) | u32::from(byte);
    }
    Ok(val)
}

/// Build a `CryptoAPI` `PUBLICKEYBLOB` (`PUBLICKEYSTRUC` + `RSAPUBKEY` + LE modulus).
#[cfg_attr(not(any(target_os = "windows", test)), expect(dead_code))]
pub(crate) fn build_rsa_public_key_blob(
    key_bit_length: i32,
    modulus_be: &[u8],
    pub_exp_be: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let bit_len = u32::try_from(key_bit_length)
        .ok()
        .filter(|&bits| bits >= 8 && bits % 8 == 0)
        .ok_or("Invalid RSA key bit length")?;
    let mod_len = usize::try_from(bit_len / 8).map_err(|_| "Invalid RSA key bit length")?;
    let pub_exp = parse_pubexp_u32(pub_exp_be)?;
    let le_modulus = be_to_le_fixed(modulus_be, mod_len)?;

    let mut blob = Vec::with_capacity(20 + mod_len);
    // PUBLICKEYSTRUC (8 bytes)
    blob.push(PUBLICKEYBLOB_TYPE);
    blob.push(CUR_BLOB_VERSION);
    blob.extend_from_slice(&0u16.to_le_bytes());
    blob.extend_from_slice(&CALG_RSA_KEYX.to_le_bytes());
    // RSAPUBKEY (12 bytes)
    blob.extend_from_slice(&RSA1_MAGIC.to_le_bytes());
    blob.extend_from_slice(&bit_len.to_le_bytes());
    blob.extend_from_slice(&pub_exp.to_le_bytes());
    // Modulus (little-endian)
    blob.extend_from_slice(&le_modulus);
    Ok(blob)
}

/// Build a `CryptoAPI` `PRIVATEKEYBLOB` (`PUBLICKEYSTRUC` + `RSAPUBKEY` + LE RSA CRT components).
#[expect(clippy::too_many_arguments, clippy::similar_names)]
#[cfg_attr(not(any(target_os = "windows", test)), expect(dead_code))]
pub(crate) fn build_rsa_private_key_blob(
    key_bit_length: i32,
    modulus_be: &[u8],
    pub_exp_be: &[u8],
    priv_exp_be: &[u8],
    prime_p_be: &[u8],
    prime_q_be: &[u8],
    exp_p_be: &[u8],
    exp_q_be: &[u8],
    crt_coeff_be: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let bit_len = u32::try_from(key_bit_length)
        .ok()
        .filter(|&bits| bits >= 16 && bits % 16 == 0)
        .ok_or("Invalid RSA key bit length")?;
    let mod_len = usize::try_from(bit_len / 8).map_err(|_| "Invalid RSA key bit length")?;
    let half_len = mod_len / 2;
    let pub_exp = parse_pubexp_u32(pub_exp_be)?;

    let modulus_le = be_to_le_fixed(modulus_be, mod_len)?;
    let prime_p_le = be_to_le_fixed(prime_p_be, half_len)?;
    let prime_q_le = be_to_le_fixed(prime_q_be, half_len)?;
    let exp_p_le = be_to_le_fixed(exp_p_be, half_len)?;
    let exp_q_le = be_to_le_fixed(exp_q_be, half_len)?;
    let crt_coeff_le = be_to_le_fixed(crt_coeff_be, half_len)?;
    let priv_exp_le = be_to_le_fixed(priv_exp_be, mod_len)?;

    let mut blob = Vec::with_capacity(20 + mod_len * 2 + half_len * 5);
    // PUBLICKEYSTRUC (8 bytes)
    blob.push(PRIVATEKEYBLOB_TYPE);
    blob.push(CUR_BLOB_VERSION);
    blob.extend_from_slice(&0u16.to_le_bytes());
    blob.extend_from_slice(&CALG_RSA_KEYX.to_le_bytes());
    // RSAPUBKEY (12 bytes)
    blob.extend_from_slice(&RSA2_MAGIC.to_le_bytes());
    blob.extend_from_slice(&bit_len.to_le_bytes());
    blob.extend_from_slice(&pub_exp.to_le_bytes());
    // RSA CRT components in CryptoAPI little-endian order
    blob.extend_from_slice(&modulus_le);
    blob.extend_from_slice(&prime_p_le);
    blob.extend_from_slice(&prime_q_le);
    blob.extend_from_slice(&exp_p_le);
    blob.extend_from_slice(&exp_q_le);
    blob.extend_from_slice(&crt_coeff_le);
    blob.extend_from_slice(&priv_exp_le);
    Ok(blob)
}

fn read_u32_le(blob: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = blob.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Extract big-endian RSA public exponent bytes from either a CNG `BCRYPT_RSAKEY_BLOB`
/// or a `CryptoAPI` `PUBLICKEYBLOB`.
#[cfg_attr(not(any(target_os = "windows", test)), expect(dead_code))]
pub(crate) fn extract_rsa_public_exponent(blob: &[u8]) -> Result<Vec<u8>, &'static str> {
    // CNG BCRYPT_RSAKEY_BLOB: magic "RSA1" at offset 0, 24-byte header, big-endian pubexp at offset 24.
    if blob.len() >= 24 && read_u32_le(blob, 0) == Some(RSA1_MAGIC) {
        let cb_pub_exp = usize::try_from(read_u32_le(blob, 8).ok_or("Invalid BLOB")?)
            .map_err(|_| "Invalid BLOB")?;
        let end = 24usize.checked_add(cb_pub_exp).ok_or("Invalid BLOB")?;
        let exp = blob.get(24..end).ok_or("Invalid BLOB")?;
        return Ok(exp.to_vec());
    }

    // Legacy CAPI PUBLICKEYSTRUC (8 B) + RSAPUBKEY (12 B): bType=6, magic="RSA1" at offset 8, pubexp at 16..20.
    if blob.len() >= 20
        && blob.first() == Some(&PUBLICKEYBLOB_TYPE)
        && read_u32_le(blob, 8) == Some(RSA1_MAGIC)
    {
        let pub_exp = read_u32_le(blob, 16).ok_or("Invalid BLOB")?;
        return Ok(pub_exp.to_be_bytes().to_vec());
    }

    Err("Invalid BLOB")
}

/// Extract big-endian RSA modulus bytes from either a CNG `BCRYPT_RSAKEY_BLOB`
/// or a `CryptoAPI` `PUBLICKEYBLOB`.
#[cfg_attr(not(any(target_os = "windows", test)), expect(dead_code))]
pub(crate) fn extract_rsa_modulus(blob: &[u8]) -> Result<Vec<u8>, &'static str> {
    // CNG BCRYPT_RSAKEY_BLOB: big-endian modulus immediately follows big-endian pubexp.
    if blob.len() >= 24 && read_u32_le(blob, 0) == Some(RSA1_MAGIC) {
        let cb_pub_exp = usize::try_from(read_u32_le(blob, 8).ok_or("Invalid BLOB")?)
            .map_err(|_| "Invalid BLOB")?;
        let cb_modulus = usize::try_from(read_u32_le(blob, 12).ok_or("Invalid BLOB")?)
            .map_err(|_| "Invalid BLOB")?;
        let start = 24usize.checked_add(cb_pub_exp).ok_or("Invalid BLOB")?;
        let end = start.checked_add(cb_modulus).ok_or("Invalid BLOB")?;
        let modulus = blob.get(start..end).ok_or("Invalid BLOB")?;
        return Ok(modulus.to_vec());
    }

    // Legacy CAPI PUBLICKEYSTRUC (8 B) + RSAPUBKEY (12 B): little-endian modulus of bitlen/8 bytes at offset 20.
    if blob.len() >= 20
        && blob.first() == Some(&PUBLICKEYBLOB_TYPE)
        && read_u32_le(blob, 8) == Some(RSA1_MAGIC)
    {
        let bit_len = read_u32_le(blob, 12).ok_or("Invalid BLOB")?;
        let mod_len = usize::try_from(bit_len / 8).map_err(|_| "Invalid BLOB")?;
        let end = 20usize.checked_add(mod_len).ok_or("Invalid BLOB")?;
        let raw_le = blob.get(20..end).ok_or("Invalid BLOB")?;
        let mut modulus_be = raw_le.to_vec();
        modulus_be.reverse();
        return Ok(modulus_be);
    }

    Err("Invalid BLOB")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_capi_public_key_blob_roundtrip() {
        // 512-bit modulus with leading BigInteger sign byte 0x00.
        let mut modulus_be = vec![0x00u8];
        for i in 0..64u8 {
            modulus_be.push(0x80u8.wrapping_add(i));
        }
        let pub_exp_be = [0x01u8, 0x00, 0x01]; // 65537

        let blob = build_rsa_public_key_blob(512, &modulus_be, &pub_exp_be).expect("build blob");
        assert_eq!(blob.len(), 20 + 64);
        assert_eq!(blob.first(), Some(&PUBLICKEYBLOB_TYPE));
        assert_eq!(read_u32_le(&blob, 8), Some(RSA1_MAGIC));
        assert_eq!(read_u32_le(&blob, 12), Some(512));
        assert_eq!(read_u32_le(&blob, 16), Some(65537));

        let extracted_exp = extract_rsa_public_exponent(&blob).expect("exponent");
        assert_eq!(extracted_exp, 65537u32.to_be_bytes());

        let extracted_mod = extract_rsa_modulus(&blob).expect("modulus");
        assert_eq!(Some(extracted_mod.as_slice()), modulus_be.get(1..));
    }

    #[test]
    fn test_cng_bcrypt_public_key_blob_extraction() {
        let mut blob = Vec::new();
        blob.extend_from_slice(&RSA1_MAGIC.to_le_bytes());
        blob.extend_from_slice(&512u32.to_le_bytes()); // BitLength
        blob.extend_from_slice(&3u32.to_le_bytes()); // cbPublicExp
        blob.extend_from_slice(&4u32.to_le_bytes()); // cbModulus
        blob.extend_from_slice(&0u32.to_le_bytes()); // cbPrime1
        blob.extend_from_slice(&0u32.to_le_bytes()); // cbPrime2
        blob.extend_from_slice(&[0x01, 0x00, 0x01]); // BE pubexp
        blob.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // BE modulus

        assert_eq!(
            extract_rsa_public_exponent(&blob).expect("cng exp"),
            vec![0x01, 0x00, 0x01]
        );
        assert_eq!(
            extract_rsa_modulus(&blob).expect("cng mod"),
            vec![0xDE, 0xAD, 0xBE, 0xEF]
        );
    }

    #[test]
    fn test_capi_private_key_blob_layout() {
        let modulus = vec![0xAAu8; 64];
        let pub_exp = [0x01u8, 0x00, 0x01];
        let priv_exp = vec![0xBBu8; 64];
        let prime_p = vec![0x11u8; 32];
        let prime_q = vec![0x22u8; 32];
        let exp_p = vec![0x33u8; 32];
        let exp_q = vec![0x44u8; 32];
        let crt = vec![0x55u8; 32];

        let blob = build_rsa_private_key_blob(
            512, &modulus, &pub_exp, &priv_exp, &prime_p, &prime_q, &exp_p, &exp_q, &crt,
        )
        .expect("private blob");
        // 20-byte header + 64 + 32*5 + 64 = 308 bytes
        assert_eq!(blob.len(), 308);
        assert_eq!(blob.first(), Some(&PRIVATEKEYBLOB_TYPE));
        assert_eq!(read_u32_le(&blob, 8), Some(RSA2_MAGIC));
        assert_eq!(read_u32_le(&blob, 12), Some(512));
        assert_eq!(read_u32_le(&blob, 16), Some(65537));
    }

    #[test]
    fn test_invalid_blob_rejected() {
        assert!(extract_rsa_public_exponent(&[0u8; 4]).is_err());
        assert!(extract_rsa_modulus(&[0u8; 4]).is_err());
        assert!(build_rsa_public_key_blob(0, &[1], &[3]).is_err());
        assert!(build_rsa_public_key_blob(512, &[1], &[1, 2, 3, 4, 5]).is_err());
    }
}
