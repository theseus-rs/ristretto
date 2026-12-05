use super::crypto_sym::Sha256;
use super::{
    CK_UNAVAILABLE_INFORMATION, CKA_ALWAYS_SENSITIVE, CKA_CLASS, CKA_COEFFICIENT, CKA_EXPONENT_1,
    CKA_EXPONENT_2, CKA_EXTRACTABLE, CKA_LOCAL, CKA_MODIFIABLE, CKA_NEVER_EXTRACTABLE, CKA_PRIME_1,
    CKA_PRIME_2, CKA_PRIVATE, CKA_PRIVATE_EXPONENT, CKA_SENSITIVE, CKA_TOKEN, CKA_VALUE,
    CKA_VALUE_LEN, CKF_DECRYPT, CKF_DIGEST, CKF_EC_F_P, CKF_EC_NAMEDCURVE, CKF_EC_UNCOMPRESS,
    CKF_ENCRYPT, CKF_GENERATE, CKF_GENERATE_KEY_PAIR, CKF_LOGIN_REQUIRED, CKF_RNG, CKF_RW_SESSION,
    CKF_SERIAL_SESSION, CKF_SIGN, CKF_TOKEN_INITIALIZED, CKF_TOKEN_PRESENT, CKF_UNWRAP,
    CKF_USER_PIN_INITIALIZED, CKF_VERIFY, CKF_WRAP, CKM_AES_CBC, CKM_AES_CBC_PAD, CKM_AES_GCM,
    CKM_AES_KEY_GEN, CKM_EC_KEY_PAIR_GEN, CKM_ECDSA, CKM_ECDSA_SHA256, CKM_RSA_PKCS,
    CKM_RSA_PKCS_KEY_PAIR_GEN, CKM_SHA256, CKM_SHA256_HMAC, CKM_SHA256_RSA_PKCS, CKO_PRIVATE_KEY,
    CKO_SECRET_KEY, CKR_ARGUMENTS_BAD, CKR_ATTRIBUTE_SENSITIVE, CKR_ATTRIBUTE_TYPE_INVALID,
    CKR_BUFFER_TOO_SMALL, CKR_CRYPTOKI_ALREADY_INITIALIZED, CKR_CRYPTOKI_NOT_INITIALIZED,
    CKR_MECHANISM_INVALID, CKR_OBJECT_HANDLE_INVALID, CKR_OK, CKR_OPERATION_NOT_INITIALIZED,
    CKR_PIN_INCORRECT, CKR_SESSION_HANDLE_INVALID, CKR_SLOT_ID_INVALID, CKS_RO_PUBLIC_SESSION,
    CKS_RO_USER_FUNCTIONS, CKS_RW_PUBLIC_SESSION, CKS_RW_USER_FUNCTIONS, CkAttribute,
    CkAttributeType, CkBbool, CkByte, CkFlags, CkInfo, CkMechanismInfo, CkMechanismType,
    CkObjectHandle, CkRv, CkSessionHandle, CkSessionInfo, CkSlotId, CkSlotInfo, CkTokenInfo,
    CkUlong, CkUserType, CkUtf8Char, CkVersion, SUPPORTED_MECHS,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Mutex, OnceLock};

// ==================== Token State ====================

#[derive(Clone)]
pub(crate) enum CipherOp {
    AesCbc {
        key: Vec<u8>,
        iv: Vec<u8>,
        pad: bool,
        buf: Vec<u8>,
    },
    AesGcm {
        key: Vec<u8>,
        iv: Vec<u8>,
        aad: Vec<u8>,
        tag_bytes: usize,
        buf: Vec<u8>,
    },
}

#[derive(Clone)]
pub(crate) struct SignVerifyOp {
    pub(crate) mech: CkMechanismType,
    pub(crate) key_handle: CkObjectHandle,
    pub(crate) buf: Vec<u8>,
}

pub(crate) struct SessionState {
    pub(crate) flags: CkFlags,
    pub(crate) find_cursor: Option<(Vec<CkObjectHandle>, usize)>,
    pub(crate) digest_op: Option<Sha256>,
    pub(crate) encrypt_op: Option<CipherOp>,
    pub(crate) decrypt_op: Option<CipherOp>,
    pub(crate) sign_op: Option<SignVerifyOp>,
    pub(crate) verify_op: Option<SignVerifyOp>,
}

impl SessionState {
    fn new(flags: CkFlags) -> Self {
        Self {
            flags,
            find_cursor: None,
            digest_op: None,
            encrypt_op: None,
            decrypt_op: None,
            sign_op: None,
            verify_op: None,
        }
    }
}

pub(crate) struct TokenState {
    pub(crate) initialized: bool,
    pub(crate) logged_in: bool,
    pub(crate) next_session: CkUlong,
    pub(crate) next_handle: CkUlong,
    pub(crate) prng_state: u64,
    pub(crate) objects: HashMap<CkObjectHandle, HashMap<CkAttributeType, Vec<u8>>>,
    pub(crate) session_objects: HashMap<CkSessionHandle, Vec<CkObjectHandle>>,
    pub(crate) sessions: HashMap<CkSessionHandle, SessionState>,
}

impl TokenState {
    fn new() -> Self {
        Self {
            initialized: false,
            logged_in: false,
            next_session: 1,
            next_handle: 100,
            prng_state: 0x9E37_79B9_7F4A_7C15,
            objects: HashMap::new(),
            session_objects: HashMap::new(),
            sessions: HashMap::new(),
        }
    }

    fn next_rand_u64(&mut self) -> u64 {
        self.prng_state = self.prng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.prng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(crate) fn fill_random(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let v = self.next_rand_u64().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
}

pub(crate) fn state() -> &'static Mutex<TokenState> {
    static STATE: OnceLock<Mutex<TokenState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(TokenState::new()))
}

fn copy_padded_ascii<const N: usize>(s: &str) -> [u8; N] {
    let mut out = [b' '; N];
    let bytes = s.as_bytes();
    let n = bytes.len().min(N);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

pub(crate) unsafe fn read_template(
    p_tmpl: *mut CkAttribute,
    count: CkUlong,
) -> HashMap<CkAttributeType, Vec<u8>> {
    let mut map = HashMap::new();
    if p_tmpl.is_null() || count == 0 {
        return map;
    }
    for i in 0..(count as usize) {
        let attr = unsafe { p_tmpl.add(i).read_unaligned() };
        let val = if !attr.p_value.is_null() && attr.ul_value_len > 0 {
            unsafe {
                std::slice::from_raw_parts(attr.p_value.cast::<u8>(), attr.ul_value_len as usize)
            }
            .to_vec()
        } else {
            Vec::new()
        };
        map.insert(attr.type_, val);
    }
    map
}

pub(crate) fn encode_ck_ulong(v: CkUlong) -> Vec<u8> {
    v.to_ne_bytes().to_vec()
}

pub(crate) fn decode_ck_ulong(b: &[u8]) -> Option<CkUlong> {
    if b.len() < size_of::<CkUlong>() {
        return None;
    }
    let mut val: CkUlong = 0;
    unsafe {
        ptr::copy_nonoverlapping(
            b.as_ptr(),
            (&raw mut val).cast::<u8>(),
            size_of::<CkUlong>(),
        );
    }
    Some(val)
}

pub(crate) unsafe fn write_out_slice(
    out_ptr: *mut u8,
    out_len_ptr: *mut CkUlong,
    data: &[u8],
) -> CkRv {
    if out_len_ptr.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let needed = data.len() as CkUlong;
    if out_ptr.is_null() {
        unsafe { *out_len_ptr = needed };
        return CKR_OK;
    }
    let cap = unsafe { *out_len_ptr } as usize;
    unsafe { *out_len_ptr = needed };
    if cap < data.len() {
        return CKR_BUFFER_TOO_SMALL;
    }
    if !data.is_empty() {
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), out_ptr, data.len()) };
    }
    CKR_OK
}

// ==================== Cryptoki Functions ====================

pub(crate) unsafe extern "C" fn c_initialize(_args: *mut c_void) -> CkRv {
    let mut st = state().lock().unwrap();
    if st.initialized {
        return CKR_CRYPTOKI_ALREADY_INITIALIZED;
    }
    st.initialized = true;
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_finalize(_reserved: *mut c_void) -> CkRv {
    let mut st = state().lock().unwrap();
    st.initialized = false;
    st.logged_in = false;
    st.sessions.clear();
    st.session_objects.clear();
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_info(p_info: *mut CkInfo) -> CkRv {
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = CkInfo {
        cryptoki_version: CkVersion { major: 3, minor: 0 },
        manufacturer_id: copy_padded_ascii("Ristretto Mock PKCS11"),
        flags: 0,
        library_description: copy_padded_ascii("Pure-Rust Cryptoki Test Token"),
        library_version: CkVersion { major: 1, minor: 0 },
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_slot_list(
    _token_present: CkBbool,
    p_slot_list: *mut CkSlotId,
    pul_count: *mut CkUlong,
) -> CkRv {
    if pul_count.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    if p_slot_list.is_null() {
        unsafe { *pul_count = 1 };
        return CKR_OK;
    }
    if unsafe { *pul_count } < 1 {
        unsafe { *pul_count = 1 };
        return CKR_BUFFER_TOO_SMALL;
    }
    unsafe {
        *p_slot_list = 0;
        *pul_count = 1;
    }
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_slot_info(
    slot_id: CkSlotId,
    p_info: *mut CkSlotInfo,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = CkSlotInfo {
        slot_description: copy_padded_ascii("Mock Cryptoki Slot 0"),
        manufacturer_id: copy_padded_ascii("Ristretto"),
        flags: CKF_TOKEN_PRESENT,
        hardware_version: CkVersion { major: 1, minor: 0 },
        firmware_version: CkVersion { major: 1, minor: 0 },
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_token_info(
    slot_id: CkSlotId,
    p_info: *mut CkTokenInfo,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = CkTokenInfo {
        label: copy_padded_ascii("MockToken"),
        manufacturer_id: copy_padded_ascii("Ristretto"),
        model: copy_padded_ascii("SoftToken1"),
        serial_number: copy_padded_ascii("0000000000000001"),
        flags: CKF_RNG | CKF_LOGIN_REQUIRED | CKF_USER_PIN_INITIALIZED | CKF_TOKEN_INITIALIZED,
        ul_max_session_count: 0, // CK_EFFECTIVELY_INFINITE
        ul_session_count: 0,
        ul_max_rw_session_count: 0, // CK_EFFECTIVELY_INFINITE
        ul_rw_session_count: 0,
        ul_max_pin_len: 32,
        ul_min_pin_len: 4,
        ul_total_public_memory: CK_UNAVAILABLE_INFORMATION,
        ul_free_public_memory: CK_UNAVAILABLE_INFORMATION,
        ul_total_private_memory: CK_UNAVAILABLE_INFORMATION,
        ul_free_private_memory: CK_UNAVAILABLE_INFORMATION,
        hardware_version: CkVersion { major: 1, minor: 0 },
        firmware_version: CkVersion { major: 1, minor: 0 },
        utc_time: [b'0'; 16],
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_mechanism_list(
    slot_id: CkSlotId,
    p_mech_list: *mut CkMechanismType,
    pul_count: *mut CkUlong,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if pul_count.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let needed = SUPPORTED_MECHS.len() as CkUlong;
    if p_mech_list.is_null() {
        unsafe { *pul_count = needed };
        return CKR_OK;
    }
    if unsafe { *pul_count } < needed {
        unsafe { *pul_count = needed };
        return CKR_BUFFER_TOO_SMALL;
    }
    unsafe {
        ptr::copy_nonoverlapping(SUPPORTED_MECHS.as_ptr(), p_mech_list, SUPPORTED_MECHS.len());
        *pul_count = needed;
    }
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_mechanism_info(
    slot_id: CkSlotId,
    mech: CkMechanismType,
    p_info: *mut CkMechanismInfo,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = match mech {
        CKM_SHA256 => CkMechanismInfo {
            ul_min_key_size: 0,
            ul_max_key_size: 0,
            flags: CKF_DIGEST,
        },
        CKM_SHA256_HMAC => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 128,
            flags: CKF_SIGN | CKF_VERIFY,
        },
        CKM_AES_KEY_GEN => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 32,
            flags: CKF_GENERATE,
        },
        CKM_AES_CBC | CKM_AES_CBC_PAD => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 32,
            flags: CKF_ENCRYPT | CKF_DECRYPT | CKF_WRAP | CKF_UNWRAP,
        },
        CKM_AES_GCM => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 32,
            flags: CKF_ENCRYPT | CKF_DECRYPT,
        },
        CKM_RSA_PKCS_KEY_PAIR_GEN => CkMechanismInfo {
            ul_min_key_size: 1024,
            ul_max_key_size: 2048,
            flags: CKF_GENERATE_KEY_PAIR,
        },
        CKM_RSA_PKCS | CKM_SHA256_RSA_PKCS => CkMechanismInfo {
            ul_min_key_size: 1024,
            ul_max_key_size: 2048,
            flags: CKF_SIGN | CKF_VERIFY,
        },
        CKM_EC_KEY_PAIR_GEN => CkMechanismInfo {
            ul_min_key_size: 256,
            ul_max_key_size: 256,
            flags: CKF_GENERATE_KEY_PAIR | CKF_EC_F_P | CKF_EC_NAMEDCURVE | CKF_EC_UNCOMPRESS,
        },
        CKM_ECDSA | CKM_ECDSA_SHA256 => CkMechanismInfo {
            ul_min_key_size: 256,
            ul_max_key_size: 256,
            flags: CKF_SIGN | CKF_VERIFY | CKF_EC_F_P | CKF_EC_NAMEDCURVE | CKF_EC_UNCOMPRESS,
        },
        _ => return CKR_MECHANISM_INVALID,
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_open_session(
    slot_id: CkSlotId,
    flags: CkFlags,
    _app: *mut c_void,
    _notify: *const c_void,
    ph_session: *mut CkSessionHandle,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if ph_session.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mut st = state().lock().unwrap();
    if !st.initialized {
        return CKR_CRYPTOKI_NOT_INITIALIZED;
    }
    let handle = st.next_session;
    st.next_session += 1;
    st.sessions
        .insert(handle, SessionState::new(flags | CKF_SERIAL_SESSION));
    unsafe { *ph_session = handle };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_close_session(h_session: CkSessionHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    if st.sessions.remove(&h_session).is_none() {
        return CKR_SESSION_HANDLE_INVALID;
    }
    if let Some(objs) = st.session_objects.remove(&h_session) {
        for h in objs {
            st.objects.remove(&h);
        }
    }
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_close_all_sessions(slot_id: CkSlotId) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    let mut st = state().lock().unwrap();
    st.sessions.clear();
    let drained: Vec<Vec<CkObjectHandle>> =
        st.session_objects.drain().map(|(_, objs)| objs).collect();
    for objs in drained {
        for h in objs {
            st.objects.remove(&h);
        }
    }
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_session_info(
    h_session: CkSessionHandle,
    p_info: *mut CkSessionInfo,
) -> CkRv {
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let st = state().lock().unwrap();
    let Some(sess) = st.sessions.get(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let is_rw = (sess.flags & CKF_RW_SESSION) != 0;
    let state_code = match (is_rw, st.logged_in) {
        (false, false) => CKS_RO_PUBLIC_SESSION,
        (false, true) => CKS_RO_USER_FUNCTIONS,
        (true, false) => CKS_RW_PUBLIC_SESSION,
        (true, true) => CKS_RW_USER_FUNCTIONS,
    };
    let info = CkSessionInfo {
        slot_id: 0,
        state: state_code,
        flags: sess.flags,
        ul_device_error: 0,
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_session_cancel(
    h_session: CkSessionHandle,
    _flags: CkFlags,
) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.digest_op = None;
    sess.encrypt_op = None;
    sess.decrypt_op = None;
    sess.sign_op = None;
    sess.verify_op = None;
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_operation_state(
    h_session: CkSessionHandle,
    p_state: *mut CkByte,
    pul_len: *mut CkUlong,
) -> CkRv {
    let st = state().lock().unwrap();
    let Some(sess) = st.sessions.get(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref d) = sess.digest_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    let bytes = d.serialize();
    unsafe { write_out_slice(p_state, pul_len, &bytes) }
}

pub(crate) unsafe extern "C" fn c_set_operation_state(
    h_session: CkSessionHandle,
    p_state: *mut CkByte,
    ul_len: CkUlong,
    _h_enc: CkObjectHandle,
    _h_auth: CkObjectHandle,
) -> CkRv {
    if p_state.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let slice = unsafe { std::slice::from_raw_parts(p_state, ul_len as usize) };
    let Some(d) = Sha256::deserialize(slice) else {
        return CKR_ARGUMENTS_BAD;
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.digest_op = Some(d);
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_login(
    h_session: CkSessionHandle,
    _user_type: CkUserType,
    p_pin: *mut CkUtf8Char,
    ul_pin_len: CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let pin = if p_pin.is_null() || ul_pin_len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_pin, ul_pin_len as usize) }
    };
    if pin != b"1234" {
        return CKR_PIN_INCORRECT;
    }
    st.logged_in = true;
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_logout(h_session: CkSessionHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    st.logged_in = false;
    CKR_OK
}

pub(crate) fn insert_object(
    st: &mut TokenState,
    h_session: CkSessionHandle,
    mut attrs: HashMap<CkAttributeType, Vec<u8>>,
) -> CkObjectHandle {
    if let Some(val_len) = attrs.get(&CKA_VALUE).map(|val| val.len() as CkUlong) {
        attrs
            .entry(CKA_VALUE_LEN)
            .or_insert_with(|| encode_ck_ulong(val_len));
    }
    attrs.entry(CKA_TOKEN).or_insert_with(|| vec![0]);
    attrs.entry(CKA_PRIVATE).or_insert_with(|| vec![0]);
    attrs.entry(CKA_MODIFIABLE).or_insert_with(|| vec![1]);
    attrs.entry(CKA_SENSITIVE).or_insert_with(|| vec![0]);
    attrs.entry(CKA_EXTRACTABLE).or_insert_with(|| vec![1]);
    attrs.entry(CKA_LOCAL).or_insert_with(|| vec![0]);
    let sensitive_val = attrs
        .get(&CKA_SENSITIVE)
        .cloned()
        .unwrap_or_else(|| vec![0]);
    attrs.entry(CKA_ALWAYS_SENSITIVE).or_insert(sensitive_val);
    let extractable = attrs
        .get(&CKA_EXTRACTABLE)
        .and_then(|v| v.first())
        .copied()
        .unwrap_or(1);
    attrs
        .entry(CKA_NEVER_EXTRACTABLE)
        .or_insert_with(|| vec![u8::from(extractable == 0)]);
    let is_token = attrs
        .get(&CKA_TOKEN)
        .and_then(|v| v.first())
        .copied()
        .unwrap_or(0)
        != 0;
    let handle = st.next_handle;
    st.next_handle += 1;
    st.objects.insert(handle, attrs);
    if !is_token {
        st.session_objects
            .entry(h_session)
            .or_default()
            .push(handle);
    }
    handle
}

pub(crate) unsafe extern "C" fn c_create_object(
    h_session: CkSessionHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
    ph_obj: *mut CkObjectHandle,
) -> CkRv {
    if ph_obj.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let attrs = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let handle = insert_object(&mut st, h_session, attrs);
    unsafe { *ph_obj = handle };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_copy_object(
    h_session: CkSessionHandle,
    h_obj: CkObjectHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
    ph_new: *mut CkObjectHandle,
) -> CkRv {
    if ph_new.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let overrides = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let Some(mut attrs) = st.objects.get(&h_obj).cloned() else {
        return CKR_OBJECT_HANDLE_INVALID;
    };
    for (k, v) in overrides {
        attrs.insert(k, v);
    }
    let handle = insert_object(&mut st, h_session, attrs);
    unsafe { *ph_new = handle };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_destroy_object(
    h_session: CkSessionHandle,
    h_obj: CkObjectHandle,
) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    if st.objects.remove(&h_obj).is_none() {
        return CKR_OBJECT_HANDLE_INVALID;
    }
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_get_attribute_value(
    h_session: CkSessionHandle,
    h_obj: CkObjectHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
) -> CkRv {
    if p_tmpl.is_null() && ul_count > 0 {
        return CKR_ARGUMENTS_BAD;
    }
    let st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let Some(obj) = st.objects.get(&h_obj) else {
        return CKR_OBJECT_HANDLE_INVALID;
    };
    let is_sensitive = obj
        .get(&CKA_SENSITIVE)
        .and_then(|v| v.first())
        .copied()
        .unwrap_or(0)
        != 0;
    let is_private_or_secret = obj
        .get(&CKA_CLASS)
        .and_then(|v| decode_ck_ulong(v))
        .is_some_and(|c| c == CKO_PRIVATE_KEY || c == CKO_SECRET_KEY);

    let mut final_rv = CKR_OK;
    for i in 0..(ul_count as usize) {
        let mut attr = unsafe { p_tmpl.add(i).read_unaligned() };
        let attr_type = attr.type_;
        let secret_attr = matches!(
            attr_type,
            CKA_VALUE
                | CKA_PRIVATE_EXPONENT
                | CKA_PRIME_1
                | CKA_PRIME_2
                | CKA_EXPONENT_1
                | CKA_EXPONENT_2
                | CKA_COEFFICIENT
        );
        if is_sensitive && is_private_or_secret && secret_attr {
            attr.ul_value_len = CK_UNAVAILABLE_INFORMATION;
            unsafe { p_tmpl.add(i).write_unaligned(attr) };
            final_rv = CKR_ATTRIBUTE_SENSITIVE;
            continue;
        }
        let Some(val) = obj.get(&attr_type) else {
            attr.ul_value_len = CK_UNAVAILABLE_INFORMATION;
            unsafe { p_tmpl.add(i).write_unaligned(attr) };
            if final_rv == CKR_OK {
                final_rv = CKR_ATTRIBUTE_TYPE_INVALID;
            }
            continue;
        };
        if attr.p_value.is_null() {
            attr.ul_value_len = val.len() as CkUlong;
        } else if (attr.ul_value_len as usize) < val.len() {
            attr.ul_value_len = CK_UNAVAILABLE_INFORMATION;
            if final_rv == CKR_OK {
                final_rv = CKR_BUFFER_TOO_SMALL;
            }
        } else {
            if !val.is_empty() {
                unsafe {
                    ptr::copy_nonoverlapping(val.as_ptr(), attr.p_value.cast::<u8>(), val.len())
                };
            }
            attr.ul_value_len = val.len() as CkUlong;
        }
        unsafe { p_tmpl.add(i).write_unaligned(attr) };
    }
    final_rv
}

pub(crate) unsafe extern "C" fn c_set_attribute_value(
    h_session: CkSessionHandle,
    h_obj: CkObjectHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
) -> CkRv {
    let updates = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let Some(obj) = st.objects.get_mut(&h_obj) else {
        return CKR_OBJECT_HANDLE_INVALID;
    };
    for (k, v) in updates {
        obj.insert(k, v);
    }
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_find_objects_init(
    h_session: CkSessionHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
) -> CkRv {
    let filter = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let mut matches: Vec<CkObjectHandle> = st
        .objects
        .iter()
        .filter(|(_, obj)| {
            filter
                .iter()
                .all(|(k, expected)| obj.get(k).is_some_and(|actual| actual == expected))
        })
        .map(|(&h, _)| h)
        .collect();
    matches.sort_unstable();
    if let Some(sess) = st.sessions.get_mut(&h_session) {
        sess.find_cursor = Some((matches, 0));
    }
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_find_objects(
    h_session: CkSessionHandle,
    ph_obj: *mut CkObjectHandle,
    ul_max: CkUlong,
    pul_count: *mut CkUlong,
) -> CkRv {
    if pul_count.is_null() || (ul_max > 0 && ph_obj.is_null()) {
        return CKR_ARGUMENTS_BAD;
    }
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some((ref list, ref mut idx)) = sess.find_cursor else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    let rem = &list[*idx..];
    let take = rem.len().min(ul_max as usize);
    for i in 0..take {
        unsafe { *ph_obj.add(i) = rem[i] };
    }
    *idx += take;
    unsafe { *pul_count = take as CkUlong };
    CKR_OK
}

pub(crate) unsafe extern "C" fn c_find_objects_final(h_session: CkSessionHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.find_cursor = None;
    CKR_OK
}
