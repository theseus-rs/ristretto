//! Native Rust intrinsic for `sun.security.provider.MD5.implCompress0` / `implCompress`
//! (`HotSpot` `@IntrinsicCandidate`), matching RFC 1321 bit-for-bit.

use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{GreaterThan, LessThanOrEqual};
use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[expect(
    clippy::inline_always,
    clippy::many_single_char_names,
    reason = "RFC 1321 MD5 round helpers use standard (a, b, c, d, x, s, ac) notation and must inline into the 64-round block"
)]
#[inline(always)]
const fn ff(a: u32, b: u32, c: u32, d: u32, x: u32, s: u32, ac: u32) -> u32 {
    a.wrapping_add((b & c) | (!b & d))
        .wrapping_add(x)
        .wrapping_add(ac)
        .rotate_left(s)
        .wrapping_add(b)
}

#[expect(
    clippy::inline_always,
    clippy::many_single_char_names,
    reason = "RFC 1321 MD5 round helpers use standard (a, b, c, d, x, s, ac) notation and must inline into the 64-round block"
)]
#[inline(always)]
const fn gg(a: u32, b: u32, c: u32, d: u32, x: u32, s: u32, ac: u32) -> u32 {
    a.wrapping_add((b & d) | (c & !d))
        .wrapping_add(x)
        .wrapping_add(ac)
        .rotate_left(s)
        .wrapping_add(b)
}

#[expect(
    clippy::inline_always,
    clippy::many_single_char_names,
    reason = "RFC 1321 MD5 round helpers use standard (a, b, c, d, x, s, ac) notation and must inline into the 64-round block"
)]
#[inline(always)]
const fn hh(a: u32, b: u32, c: u32, d: u32, x: u32, s: u32, ac: u32) -> u32 {
    a.wrapping_add(b ^ c ^ d)
        .wrapping_add(x)
        .wrapping_add(ac)
        .rotate_left(s)
        .wrapping_add(b)
}

#[expect(
    clippy::inline_always,
    clippy::many_single_char_names,
    reason = "RFC 1321 MD5 round helpers use standard (a, b, c, d, x, s, ac) notation and must inline into the 64-round block"
)]
#[inline(always)]
const fn ii(a: u32, b: u32, c: u32, d: u32, x: u32, s: u32, ac: u32) -> u32 {
    a.wrapping_add(c ^ (b | !d))
        .wrapping_add(x)
        .wrapping_add(ac)
        .rotate_left(s)
        .wrapping_add(b)
}

#[expect(
    clippy::inline_always,
    clippy::many_single_char_names,
    reason = "RFC 1321 MD5 compression uses standard (a, b, c, d, x) state notation"
)]
#[inline(always)]
fn md5_compress_block(state: &mut [u32; 4], block: &[u8; 64]) {
    let x = [
        u32::from_le_bytes([block[0], block[1], block[2], block[3]]),
        u32::from_le_bytes([block[4], block[5], block[6], block[7]]),
        u32::from_le_bytes([block[8], block[9], block[10], block[11]]),
        u32::from_le_bytes([block[12], block[13], block[14], block[15]]),
        u32::from_le_bytes([block[16], block[17], block[18], block[19]]),
        u32::from_le_bytes([block[20], block[21], block[22], block[23]]),
        u32::from_le_bytes([block[24], block[25], block[26], block[27]]),
        u32::from_le_bytes([block[28], block[29], block[30], block[31]]),
        u32::from_le_bytes([block[32], block[33], block[34], block[35]]),
        u32::from_le_bytes([block[36], block[37], block[38], block[39]]),
        u32::from_le_bytes([block[40], block[41], block[42], block[43]]),
        u32::from_le_bytes([block[44], block[45], block[46], block[47]]),
        u32::from_le_bytes([block[48], block[49], block[50], block[51]]),
        u32::from_le_bytes([block[52], block[53], block[54], block[55]]),
        u32::from_le_bytes([block[56], block[57], block[58], block[59]]),
        u32::from_le_bytes([block[60], block[61], block[62], block[63]]),
    ];

    let mut a = state[0];
    let mut b = state[1];
    let mut c = state[2];
    let mut d = state[3];

    // Round 1
    a = ff(a, b, c, d, x[0], 7, 0xd76a_a478);
    d = ff(d, a, b, c, x[1], 12, 0xe8c7_b756);
    c = ff(c, d, a, b, x[2], 17, 0x2420_70db);
    b = ff(b, c, d, a, x[3], 22, 0xc1bd_ceee);
    a = ff(a, b, c, d, x[4], 7, 0xf57c_0faf);
    d = ff(d, a, b, c, x[5], 12, 0x4787_c62a);
    c = ff(c, d, a, b, x[6], 17, 0xa830_4613);
    b = ff(b, c, d, a, x[7], 22, 0xfd46_9501);
    a = ff(a, b, c, d, x[8], 7, 0x6980_98d8);
    d = ff(d, a, b, c, x[9], 12, 0x8b44_f7af);
    c = ff(c, d, a, b, x[10], 17, 0xffff_5bb1);
    b = ff(b, c, d, a, x[11], 22, 0x895c_d7be);
    a = ff(a, b, c, d, x[12], 7, 0x6b90_1122);
    d = ff(d, a, b, c, x[13], 12, 0xfd98_7193);
    c = ff(c, d, a, b, x[14], 17, 0xa679_438e);
    b = ff(b, c, d, a, x[15], 22, 0x49b4_0821);

    // Round 2
    a = gg(a, b, c, d, x[1], 5, 0xf61e_2562);
    d = gg(d, a, b, c, x[6], 9, 0xc040_b340);
    c = gg(c, d, a, b, x[11], 14, 0x265e_5a51);
    b = gg(b, c, d, a, x[0], 20, 0xe9b6_c7aa);
    a = gg(a, b, c, d, x[5], 5, 0xd62f_105d);
    d = gg(d, a, b, c, x[10], 9, 0x0244_1453);
    c = gg(c, d, a, b, x[15], 14, 0xd8a1_e681);
    b = gg(b, c, d, a, x[4], 20, 0xe7d3_fbc8);
    a = gg(a, b, c, d, x[9], 5, 0x21e1_cde6);
    d = gg(d, a, b, c, x[14], 9, 0xc337_07d6);
    c = gg(c, d, a, b, x[3], 14, 0xf4d5_0d87);
    b = gg(b, c, d, a, x[8], 20, 0x455a_14ed);
    a = gg(a, b, c, d, x[13], 5, 0xa9e3_e905);
    d = gg(d, a, b, c, x[2], 9, 0xfcef_a3f8);
    c = gg(c, d, a, b, x[7], 14, 0x676f_02d9);
    b = gg(b, c, d, a, x[12], 20, 0x8d2a_4c8a);

    // Round 3
    a = hh(a, b, c, d, x[5], 4, 0xfffa_3942);
    d = hh(d, a, b, c, x[8], 11, 0x8771_f681);
    c = hh(c, d, a, b, x[11], 16, 0x6d9d_6122);
    b = hh(b, c, d, a, x[14], 23, 0xfde5_380c);
    a = hh(a, b, c, d, x[1], 4, 0xa4be_ea44);
    d = hh(d, a, b, c, x[4], 11, 0x4bde_cfa9);
    c = hh(c, d, a, b, x[7], 16, 0xf6bb_4b60);
    b = hh(b, c, d, a, x[10], 23, 0xbebf_bc70);
    a = hh(a, b, c, d, x[13], 4, 0x289b_7ec6);
    d = hh(d, a, b, c, x[0], 11, 0xeaa1_27fa);
    c = hh(c, d, a, b, x[3], 16, 0xd4ef_3085);
    b = hh(b, c, d, a, x[6], 23, 0x0488_1d05);
    a = hh(a, b, c, d, x[9], 4, 0xd9d4_d039);
    d = hh(d, a, b, c, x[12], 11, 0xe6db_99e5);
    c = hh(c, d, a, b, x[15], 16, 0x1fa2_7cf8);
    b = hh(b, c, d, a, x[2], 23, 0xc4ac_5665);

    // Round 4
    a = ii(a, b, c, d, x[0], 6, 0xf429_2244);
    d = ii(d, a, b, c, x[7], 10, 0x432a_ff97);
    c = ii(c, d, a, b, x[14], 15, 0xab94_23a7);
    b = ii(b, c, d, a, x[5], 21, 0xfc93_a039);
    a = ii(a, b, c, d, x[12], 6, 0x655b_59c3);
    d = ii(d, a, b, c, x[3], 10, 0x8f0c_cc92);
    c = ii(c, d, a, b, x[10], 15, 0xffef_f47d);
    b = ii(b, c, d, a, x[1], 21, 0x8584_5dd1);
    a = ii(a, b, c, d, x[8], 6, 0x6fa8_7e4f);
    d = ii(d, a, b, c, x[15], 10, 0xfe2c_e6e0);
    c = ii(c, d, a, b, x[6], 15, 0xa301_4314);
    b = ii(b, c, d, a, x[13], 21, 0x4e08_11a1);
    a = ii(a, b, c, d, x[4], 6, 0xf753_7e82);
    d = ii(d, a, b, c, x[11], 10, 0xbd3a_f235);
    c = ii(c, d, a, b, x[2], 15, 0x2ad7_d2bb);
    b = ii(b, c, d, a, x[9], 21, 0xeb86_d391);

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
}

#[inline]
fn compress_borrowed(
    this_obj: BorrowedObject<'_>,
    buf_obj: BorrowedObject<'_>,
    ofs: i32,
) -> Result<()> {
    let Some(ofs_usize) = usize::try_from(ofs).ok() else {
        return Err(ArrayIndexOutOfBoundsException {
            index: ofs,
            length: buf_obj.byte_array_len_fast().unwrap_or(0),
        }
        .into());
    };
    let mut block = [0u8; 64];
    if buf_obj
        .read_byte_array_slice(ofs_usize, &mut block)
        .is_none()
    {
        return Err(ArrayIndexOutOfBoundsException {
            index: ofs,
            length: buf_obj.byte_array_len_fast().unwrap_or(0),
        }
        .into());
    }
    let Some(Some(state_obj)) = this_obj.field_object_fast("state") else {
        return Err(NullPointerException(Some("MD5.state is null".to_string())).into());
    };
    let mut raw_state = [0i32; 4];
    if state_obj.read_int_array_slice(0, &mut raw_state).is_none() {
        return Err(ArrayIndexOutOfBoundsException {
            index: 0,
            length: state_obj.array_length(),
        }
        .into());
    }
    let mut words = [
        raw_state[0].cast_unsigned(),
        raw_state[1].cast_unsigned(),
        raw_state[2].cast_unsigned(),
        raw_state[3].cast_unsigned(),
    ];
    md5_compress_block(&mut words, &block);
    let updated = [
        words[0].cast_signed(),
        words[1].cast_signed(),
        words[2].cast_signed(),
        words[3].cast_signed(),
    ];
    let _ = state_obj.write_int_array_slice(0, &updated);
    Ok(())
}

/// Zero-refcount synchronous fast path for `sun/security/provider/MD5.implCompress0([BI)V`
/// and `sun/security/provider/MD5.implCompress([BI)V`.
///
/// # Errors
/// Returns a JVM exception if `buf` is null or `[ofs, ofs + 64)` is out of bounds.
pub fn impl_compress_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(this_obj)),
        BorrowedValue::Object(buf_opt),
        BorrowedValue::Int(ofs),
    ] = *args
    else {
        return Ok(None);
    };
    let Some(buf_obj) = buf_opt else {
        return Err(NullPointerException(Some("buf is null".to_string())).into());
    };
    compress_borrowed(this_obj, buf_obj, ofs)?;
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method(
    "sun/security/provider/MD5.implCompress0([BI)V",
    GreaterThan(JAVA_11),
    fast_sync = impl_compress_fast
)]
pub fn impl_compress_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ofs = parameters.pop_int()?;
    let Some(buf) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("buf is null".to_string())).into());
    };
    let Some(this) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("this is null".to_string())).into());
    };
    compress_borrowed(
        BorrowedObject::from_gc_object(&this),
        BorrowedObject::from_gc_object(&buf),
        ofs,
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/security/provider/MD5.implCompress([BI)V",
    LessThanOrEqual(JAVA_11),
    fast_sync = impl_compress_fast
)]
pub fn impl_compress<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    impl_compress_0(thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md5_hex(input: &[u8]) -> String {
        let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        let bit_len = (input.len() as u64).wrapping_mul(8);
        let mut padded = input.to_vec();
        padded.push(0x80);
        while padded.len() % 64 != 56 {
            padded.push(0);
        }
        padded.extend_from_slice(&bit_len.to_le_bytes());
        for block in padded.as_chunks::<64>().0 {
            md5_compress_block(&mut state, block);
        }
        let mut out = String::with_capacity(32);
        for word in state {
            for b in word.to_le_bytes() {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "{b:02x}");
            }
        }
        out
    }

    #[test]
    fn test_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
    }

    #[tokio::test]
    async fn test_java_message_digest_md5() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let md_class = thread.class("java.security.MessageDigest").await?;
        let alg = ristretto_types::JavaObject::to_object(&"MD5", &thread).await?;
        let md = thread
            .invoke(
                md_class.name(),
                "getInstance(Ljava/lang/String;)Ljava/security/MessageDigest;",
                &[alg],
            )
            .await?
            .expect("MessageDigest");
        let input: Vec<i8> = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
            .iter()
            .map(|&b| b.cast_signed())
            .collect();
        let input_arr = Value::new_object(
            thread.vm()?.garbage_collector(),
            ristretto_classloader::Reference::from(input),
        );
        let digest = thread
            .invoke(md_class.name(), "digest([B)[B", &[md, input_arr])
            .await?
            .expect("digest bytes");
        let bytes = digest.as_byte_vec_ref()?;
        let mut hex = String::with_capacity(bytes.len() * 2);
        for &b in bytes.iter() {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{:02x}", b.cast_unsigned());
        }
        assert_eq!(hex, "d174ab98d277d9f5a5611c2c9f419d9f");
        Ok(())
    }
}
