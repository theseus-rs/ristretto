use super::{ck_ulong_special_to_jlong, ck_ulong_to_jlong, new_char_array};
use crate::sun::security::pkcs11::ffi::{
    CkInfo, CkMechanismInfo, CkSessionInfo, CkSlotInfo, CkTokenInfo, CkVersion,
};
use ristretto_classloader::Value;
use ristretto_types::{Result, Thread};
use std::sync::Arc;

// Java CK_* info constructors
pub(crate) async fn new_ck_version<T: Thread + 'static>(
    thread: &Arc<T>,
    version: CkVersion,
) -> Result<Value> {
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_VERSION",
            "II",
            &[
                Value::Int(i32::from(version.major)),
                Value::Int(i32::from(version.minor)),
            ],
        )
        .await
}

pub(crate) async fn new_ck_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkInfo,
) -> Result<Value> {
    let ck_ver = new_ck_version(thread, info.cryptoki_version).await?;
    let mfg = new_char_array(thread, &info.manufacturer_id).await?;
    let desc = new_char_array(thread, &info.library_description).await?;
    let lib_ver = new_ck_version(thread, info.library_version).await?;
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_INFO",
            "Lsun/security/pkcs11/wrapper/CK_VERSION;[CJ[CLsun/security/pkcs11/wrapper/CK_VERSION;",
            &[
                ck_ver,
                mfg,
                Value::Long(ck_ulong_to_jlong(info.flags)),
                desc,
                lib_ver,
            ],
        )
        .await
}

pub(crate) async fn new_ck_slot_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkSlotInfo,
) -> Result<Value> {
    let desc = new_char_array(thread, &info.slot_description).await?;
    let mfg = new_char_array(thread, &info.manufacturer_id).await?;
    let hw = new_ck_version(thread, info.hardware_version).await?;
    let fw = new_ck_version(thread, info.firmware_version).await?;
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_SLOT_INFO",
            "[C[CJLsun/security/pkcs11/wrapper/CK_VERSION;Lsun/security/pkcs11/wrapper/CK_VERSION;",
            &[
                desc,
                mfg,
                Value::Long(ck_ulong_to_jlong(info.flags)),
                hw,
                fw,
            ],
        )
        .await
}

pub(crate) async fn new_ck_token_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkTokenInfo,
) -> Result<Value> {
    let label = new_char_array(thread, &info.label).await?;
    let mfg = new_char_array(thread, &info.manufacturer_id).await?;
    let model = new_char_array(thread, &info.model).await?;
    let serial = new_char_array(thread, &info.serial_number).await?;
    let hw = new_ck_version(thread, info.hardware_version).await?;
    let fw = new_ck_version(thread, info.firmware_version).await?;
    let utc = new_char_array(thread, &info.utc_time).await?;
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_TOKEN_INFO",
            "[C[C[C[CJJJJJJJJJJJLsun/security/pkcs11/wrapper/CK_VERSION;Lsun/security/pkcs11/wrapper/CK_VERSION;[C",
            &[
                label,
                mfg,
                model,
                serial,
                Value::Long(ck_ulong_to_jlong(info.flags)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_max_session_count)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_session_count)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_max_rw_session_count)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_rw_session_count)),
                Value::Long(ck_ulong_to_jlong(info.ul_max_pin_len)),
                Value::Long(ck_ulong_to_jlong(info.ul_min_pin_len)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_total_public_memory)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_free_public_memory)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_total_private_memory)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_free_private_memory)),
                hw,
                fw,
                utc,
            ],
        )
        .await
}

pub(crate) async fn new_ck_mechanism_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkMechanismInfo,
) -> Result<Value> {
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_MECHANISM_INFO",
            "JJJ",
            &[
                Value::Long(ck_ulong_to_jlong(info.ul_min_key_size)),
                Value::Long(ck_ulong_to_jlong(info.ul_max_key_size)),
                Value::Long(ck_ulong_to_jlong(info.flags)),
            ],
        )
        .await
}

pub(crate) async fn new_ck_session_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkSessionInfo,
) -> Result<Value> {
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_SESSION_INFO",
            "JJJJ",
            &[
                Value::Long(ck_ulong_to_jlong(info.slot_id)),
                Value::Long(ck_ulong_to_jlong(info.state)),
                Value::Long(ck_ulong_to_jlong(info.flags)),
                Value::Long(ck_ulong_to_jlong(info.ul_device_error)),
            ],
        )
        .await
}

// Endian-safe binary serialization for getNativeKeyInfo / createNativeKey ("RPK1")
const NATIVE_KEY_MAGIC: &[u8; 4] = b"RPK1";

pub(crate) fn serialize_native_key_info(
    attrs: &[(u64, Vec<u8>)],
    wrapped: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(NATIVE_KEY_MAGIC);
    let count = u32::try_from(attrs.len()).unwrap_or(0);
    out.extend_from_slice(&count.to_le_bytes());
    for (attr_type, val) in attrs {
        out.extend_from_slice(&attr_type.to_le_bytes());
        let len = u32::try_from(val.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(val);
    }
    match wrapped {
        Some(w) => {
            out.push(1);
            let len = u32::try_from(w.len()).unwrap_or(0);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(w);
        }
        None => {
            out.push(0);
        }
    }
    out
}

pub(crate) type NativeKeyInfo = (Vec<(u64, Vec<u8>)>, Option<Vec<u8>>);

pub(crate) fn deserialize_native_key_info(bytes: &[u8]) -> Option<NativeKeyInfo> {
    if bytes.get(0..4) != Some(NATIVE_KEY_MAGIC.as_slice()) {
        return None;
    }
    let mut pos = 4usize;
    let count = u32::from_le_bytes(bytes.get(pos..pos + 4)?.try_into().ok()?);
    pos += 4;
    let mut attrs = Vec::with_capacity(usize::try_from(count).ok()?);
    for _ in 0..count {
        let attr_type = u64::from_le_bytes(bytes.get(pos..pos + 8)?.try_into().ok()?);
        pos += 8;
        let len = usize::try_from(u32::from_le_bytes(
            bytes.get(pos..pos + 4)?.try_into().ok()?,
        ))
        .ok()?;
        pos += 4;
        let data = bytes.get(pos..pos + len)?.to_vec();
        pos += len;
        attrs.push((attr_type, data));
    }
    let has_wrapped = *bytes.get(pos)?;
    pos += 1;
    let wrapped = if has_wrapped != 0 {
        let len = usize::try_from(u32::from_le_bytes(
            bytes.get(pos..pos + 4)?.try_into().ok()?,
        ))
        .ok()?;
        pos += 4;
        Some(bytes.get(pos..pos + len)?.to_vec())
    } else {
        None
    };
    Some((attrs, wrapped))
}
