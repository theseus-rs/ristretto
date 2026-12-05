//! Pure-Rust zero-dependency mock NSS3 `cdylib` fixture for testing `sun.security.pkcs11.Secmod`.

use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

#[repr(C)]
pub struct SecmodModuleList {
    pub next: *const SecmodModuleList,
    pub module: *const SecmodModule,
}

#[repr(C)]
pub struct SecmodModule {
    pub arena: *mut c_void,
    pub internal: c_int,
    pub loaded: c_int,
    pub is_fips: c_int,
    pub dll_name: *const c_char,
    pub common_name: *const c_char,
    pub library_params: *const c_char,
    pub module_db_func: *mut c_void,
    pub parent: *mut SecmodModule,
    pub is_thread_safe: c_int,
    pub ssl: [c_ulong; 2],
    pub library: *mut c_void,
    pub function_list: *mut c_void,
    pub ref_lock: *mut c_void,
    pub ref_count: c_int,
    pub slots: *const *const Pk11SlotInfo,
    pub slot_count: c_int,
}

#[repr(C)]
pub struct Pk11SlotInfo {
    pub function_list: *mut c_void,
    pub module: *mut SecmodModule,
    pub need_test: c_int,
    pub is_present: c_int,
    pub is_disabled: c_int,
    pub reason: c_int,
    pub read_only: c_int,
    pub need_login: c_int,
    pub has_random: c_int,
    pub def_rwsess: c_int,
    pub is_thread_safe: c_int,
    pub flags: c_ulong,
    pub session_lock: *mut c_void,
    pub session: c_ulong,
    pub slot_lock: *mut c_void,
    pub slot_id: c_ulong,
}

unsafe impl Sync for SecmodModuleList {}
unsafe impl Sync for SecmodModule {}
unsafe impl Sync for Pk11SlotInfo {}

static LAST_INIT_FLAGS: AtomicU32 = AtomicU32::new(0);

const fn make_slot(slot_id: c_ulong) -> Pk11SlotInfo {
    Pk11SlotInfo {
        function_list: ptr::null_mut(),
        module: ptr::null_mut(),
        need_test: 0,
        is_present: 1,
        is_disabled: 0,
        reason: 0,
        read_only: 0,
        need_login: 0,
        has_random: 1,
        def_rwsess: 1,
        is_thread_safe: 1,
        flags: 0,
        session_lock: ptr::null_mut(),
        session: 0,
        slot_lock: ptr::null_mut(),
        slot_id,
    }
}

static INTERNAL_SLOT_1: Pk11SlotInfo = make_slot(1);
static INTERNAL_SLOT_2: Pk11SlotInfo = make_slot(2);
// Slot 4 must be filtered out by JDK-8265462 for internal (dll_name == NULL) modules.
static INTERNAL_SLOT_4: Pk11SlotInfo = make_slot(4);
static EXTERNAL_SLOT_0: Pk11SlotInfo = make_slot(0);

#[repr(transparent)]
struct SyncSlotPtr(*const Pk11SlotInfo);
unsafe impl Sync for SyncSlotPtr {}

static INTERNAL_SLOTS: [SyncSlotPtr; 3] = [
    SyncSlotPtr(&INTERNAL_SLOT_1),
    SyncSlotPtr(&INTERNAL_SLOT_2),
    SyncSlotPtr(&INTERNAL_SLOT_4),
];
static EXTERNAL_SLOTS: [SyncSlotPtr; 1] = [SyncSlotPtr(&EXTERNAL_SLOT_0)];

static INTERNAL_COMMON_NAME: &[u8] = b"NSS Internal PKCS #11 Module\0";
static EXTERNAL_DLL_NAME: &[u8] = b"libmock_pkcs11\0";
static EXTERNAL_COMMON_NAME: &[u8] = b"Mock External PKCS #11 Module\0";

static INTERNAL_MODULE: SecmodModule = SecmodModule {
    arena: ptr::null_mut(),
    internal: 1,
    loaded: 1,
    is_fips: 0,
    dll_name: ptr::null(),
    common_name: INTERNAL_COMMON_NAME.as_ptr().cast(),
    library_params: ptr::null(),
    module_db_func: ptr::null_mut(),
    parent: ptr::null_mut(),
    is_thread_safe: 1,
    ssl: [0, 0],
    library: ptr::null_mut(),
    function_list: ptr::null_mut(),
    ref_lock: ptr::null_mut(),
    ref_count: 1,
    slots: INTERNAL_SLOTS.as_ptr().cast(),
    slot_count: 3,
};

static EXTERNAL_MODULE: SecmodModule = SecmodModule {
    arena: ptr::null_mut(),
    internal: 0,
    loaded: 1,
    is_fips: 0,
    dll_name: EXTERNAL_DLL_NAME.as_ptr().cast(),
    common_name: EXTERNAL_COMMON_NAME.as_ptr().cast(),
    library_params: ptr::null(),
    module_db_func: ptr::null_mut(),
    parent: ptr::null_mut(),
    is_thread_safe: 1,
    ssl: [0, 0],
    library: ptr::null_mut(),
    function_list: ptr::null_mut(),
    ref_lock: ptr::null_mut(),
    ref_count: 1,
    slots: EXTERNAL_SLOTS.as_ptr().cast(),
    slot_count: 1,
};

static EXTERNAL_NODE: SecmodModuleList = SecmodModuleList {
    next: ptr::null(),
    module: &EXTERNAL_MODULE,
};

static ROOT_NODE: SecmodModuleList = SecmodModuleList {
    next: &EXTERNAL_NODE,
    module: &INTERNAL_MODULE,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn NSS_VersionCheck(imported_version: *const c_char) -> c_int {
    if imported_version.is_null() {
        return 0;
    }
    let ver = unsafe { CStr::from_ptr(imported_version) }
        .to_str()
        .unwrap_or("");
    let major = ver
        .split('.')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(99);
    if major <= 3 { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn NSS_Initialize(
    config_dir: *const c_char,
    _cert_prefix: *const c_char,
    _key_prefix: *const c_char,
    secmod_name: *const c_char,
    flags: c_uint,
) -> c_int {
    if config_dir.is_null() || secmod_name.is_null() {
        return -1;
    }
    let cfg = unsafe { CStr::from_ptr(config_dir) }.to_str().unwrap_or("");
    let secmod = unsafe { CStr::from_ptr(secmod_name) }
        .to_str()
        .unwrap_or("");
    if cfg.starts_with("sql:") && secmod != "pkcs11.txt" {
        return -1;
    }
    if !cfg.is_empty() && !cfg.starts_with("sql:") && secmod != "secmod.db" {
        return -1;
    }
    LAST_INIT_FLAGS.store(flags, Ordering::Relaxed);
    0 // SECSuccess
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn SECMOD_GetDefaultModuleList() -> *const SecmodModuleList {
    &ROOT_NODE
}
