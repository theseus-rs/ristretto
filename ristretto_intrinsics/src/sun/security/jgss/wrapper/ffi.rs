//! RFC 2744 Native GSS-API C ABI definitions, dynamic library loader, and VM-scoped handle state.

use parking_lot::Mutex;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_types::{Result, Thread, VM};
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::fmt;
use std::ptr;
use std::sync::Arc;

// RFC 2744 status bit masks & constants
pub(crate) const GSS_S_COMPLETE: u32 = 0;
pub(crate) const GSS_S_CONTINUE_NEEDED: u32 = 1 << 0;
pub(crate) const GSS_S_DUPLICATE_TOKEN: u32 = 1 << 1;
pub(crate) const GSS_S_OLD_TOKEN: u32 = 1 << 2;
pub(crate) const GSS_S_UNSEQ_TOKEN: u32 = 1 << 3;
pub(crate) const GSS_S_GAP_TOKEN: u32 = 1 << 4;

pub(crate) const GSS_C_CALLING_ERROR_MASK: u32 = 0xFF00_0000;
pub(crate) const GSS_C_ROUTINE_ERROR_MASK: u32 = 0x00FF_0000;
pub(crate) const GSS_C_SUPPLEMENTARY_MASK: u32 = 0x0000_FFFF;

pub(crate) const GSS_S_CONTEXT_EXPIRED: u32 = 12 << 16;
pub(crate) const GSS_S_NAME_NOT_MN: u32 = 18 << 16;

pub(crate) const GSS_C_DELEG_FLAG: u32 = 1;
pub(crate) const GSS_C_MECH_CODE: u32 = 2;

pub(crate) const GSS_C_AF_UNSPEC: u32 = 0;
pub(crate) const GSS_C_AF_INET: u32 = 2;
pub(crate) const GSS_C_AF_NULLADDR: u32 = 255;

// Java GSSException major codes
pub(crate) const JAVA_GSS_BAD_MECH: i32 = 2;
pub(crate) const JAVA_GSS_BAD_NAME: i32 = 3;
pub(crate) const JAVA_GSS_CONTEXT_EXPIRED: i32 = 7;
pub(crate) const JAVA_GSS_FAILURE: i32 = 11;
pub(crate) const JAVA_GSS_NO_CONTEXT: i32 = 12;

pub(crate) type OmUint32 = u32;
pub(crate) type GssQopT = u32;
pub(crate) type GssCredUsageT = c_int;
pub(crate) type GssNameT = *mut c_void;
pub(crate) type GssCredIdT = *mut c_void;
pub(crate) type GssCtxIdT = *mut c_void;

#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct GssOidDesc {
    pub(crate) length: u32,
    pub(crate) elements: *mut c_void,
}

#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct GssOidSetDesc {
    pub(crate) count: usize,
    pub(crate) elements: *mut GssOidDesc,
}

#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct GssBufferDesc {
    pub(crate) length: usize,
    pub(crate) value: *mut c_void,
}

impl GssBufferDesc {
    pub(crate) const fn empty() -> Self {
        Self {
            length: 0,
            value: ptr::null_mut(),
        }
    }

    pub(crate) fn from_slice(bytes: &[u8]) -> Self {
        Self {
            length: bytes.len(),
            value: bytes.as_ptr().cast_mut().cast(),
        }
    }
}

#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct GssChannelBindings {
    pub(crate) initiator_addrtype: u32,
    pub(crate) initiator_address: GssBufferDesc,
    pub(crate) acceptor_addrtype: u32,
    pub(crate) acceptor_address: GssBufferDesc,
    pub(crate) application_data: GssBufferDesc,
}

/// Owned channel binding buffers passed into `gss_init_sec_context` / `gss_accept_sec_context`.
#[derive(Clone, Debug)]
pub(crate) struct ChannelBindingData {
    pub(crate) initiator_addrtype: u32,
    pub(crate) initiator_address: Vec<u8>,
    pub(crate) acceptor_addrtype: u32,
    pub(crate) acceptor_address: Vec<u8>,
    pub(crate) application_data: Vec<u8>,
}

impl ChannelBindingData {
    pub(crate) fn as_ffi(&self) -> GssChannelBindings {
        GssChannelBindings {
            initiator_addrtype: self.initiator_addrtype,
            initiator_address: if self.initiator_address.is_empty() {
                GssBufferDesc::empty()
            } else {
                GssBufferDesc::from_slice(&self.initiator_address)
            },
            acceptor_addrtype: self.acceptor_addrtype,
            acceptor_address: if self.acceptor_address.is_empty() {
                GssBufferDesc::empty()
            } else {
                GssBufferDesc::from_slice(&self.acceptor_address)
            },
            application_data: if self.application_data.is_empty() {
                GssBufferDesc::empty()
            } else {
                GssBufferDesc::from_slice(&self.application_data)
            },
        }
    }
}

/// Strip ASN.1 OBJECT IDENTIFIER tag (`0x06`) and DER length prefix to yield raw RFC 2744 OID bytes.
pub(crate) fn der_to_gss_oid_bytes(der: &[u8]) -> Option<&[u8]> {
    if der.len() < 2 || *der.first()? != 0x06 {
        return None;
    }
    let first_len = *der.get(1)?;
    if first_len < 0x80 {
        let len = usize::from(first_len);
        let body = der.get(2..)?;
        (body.len() == len).then_some(body)
    } else {
        let num_octets = usize::from(first_len & 0x7F);
        if num_octets == 0 || num_octets > size_of::<usize>() {
            return None;
        }
        let len_bytes = der.get(2..2 + num_octets)?;
        let mut len = 0usize;
        for &b in len_bytes {
            len = (len << 8) | usize::from(b);
        }
        let body = der.get(2 + num_octets..)?;
        (body.len() == len).then_some(body)
    }
}

/// Wrap raw RFC 2744 OID body bytes with ASN.1 `0x06` tag and DER length prefix.
pub(crate) fn gss_oid_to_der(body: &[u8]) -> Vec<u8> {
    let mut der = Vec::with_capacity(2 + body.len());
    der.push(0x06);
    if let Ok(short_len) = u8::try_from(body.len())
        && short_len < 0x80
    {
        der.push(short_len);
    } else {
        let be = body.len().to_be_bytes();
        let first_nz = be.iter().position(|&b| b != 0).unwrap_or(be.len() - 1);
        let len_slice = be.get(first_nz..).unwrap_or(&[]);
        #[expect(clippy::cast_possible_truncation)]
        der.push(0x80 | (len_slice.len() as u8));
        der.extend_from_slice(len_slice);
    }
    der.extend_from_slice(body);
    der
}

/// Convert RFC 2744 lifetime seconds (`OM_uint32`) to Java `int` lifetime.
pub(crate) fn get_java_time(gss_time: u32) -> i32 {
    if gss_time == u32::MAX {
        i32::MAX
    } else if gss_time >= i32::MAX.cast_unsigned() {
        i32::MAX - 1
    } else {
        gss_time.cast_signed()
    }
}

/// Convert Java `int` lifetime to RFC 2744 lifetime seconds (`OM_uint32`).
pub(crate) fn get_gss_time(java_time: i32) -> u32 {
    if java_time == i32::MAX {
        u32::MAX
    } else {
        java_time.cast_unsigned()
    }
}

/// Returns true if RFC 2744 `major` contains a calling or routine error.
pub(crate) const fn is_gss_error(major: u32) -> bool {
    (major & (GSS_C_CALLING_ERROR_MASK | GSS_C_ROUTINE_ERROR_MASK)) != 0
}

/// Map an RFC 2744 `OM_uint32` major status to `(java_major, fallback_calling_message)`.
pub(crate) fn map_gss_major_error(major: u32) -> (i32, Option<&'static str>) {
    const ROUTINE_ERROR_MAP: [i32; 18] = [
        2,  //  1 GSS_S_BAD_MECH             -> BAD_MECH
        3,  //  2 GSS_S_BAD_NAME             -> BAD_NAME
        4,  //  3 GSS_S_BAD_NAMETYPE         -> BAD_NAMETYPE
        1,  //  4 GSS_S_BAD_BINDINGS         -> BAD_BINDINGS
        5,  //  5 GSS_S_BAD_STATUS           -> BAD_STATUS
        6,  //  6 GSS_S_BAD_SIG / BAD_MIC    -> BAD_MIC
        13, //  7 GSS_S_NO_CRED              -> NO_CRED
        12, //  8 GSS_S_NO_CONTEXT           -> NO_CONTEXT
        10, //  9 GSS_S_DEFECTIVE_TOKEN      -> DEFECTIVE_TOKEN
        9,  // 10 GSS_S_DEFECTIVE_CREDENTIAL -> DEFECTIVE_CREDENTIAL
        8,  // 11 GSS_S_CREDENTIALS_EXPIRED  -> CREDENTIALS_EXPIRED
        7,  // 12 GSS_S_CONTEXT_EXPIRED      -> CONTEXT_EXPIRED
        11, // 13 GSS_S_FAILURE              -> FAILURE
        14, // 14 GSS_S_BAD_QOP              -> BAD_QOP
        15, // 15 GSS_S_UNAUTHORIZED         -> UNAUTHORIZED
        16, // 16 GSS_S_UNAVAILABLE          -> UNAUTHORIZED/UNAVAILABLE (16)
        17, // 17 GSS_S_DUPLICATE_ELEMENT    -> DUPLICATE_ELEMENT
        18, // 18 GSS_S_NAME_NOT_MN          -> NAME_NOT_MN
    ];

    let routine = ((major & GSS_C_ROUTINE_ERROR_MASK) >> 16) as usize;
    if routine > 0 {
        let java_major = ROUTINE_ERROR_MAP
            .get(routine - 1)
            .copied()
            .unwrap_or(JAVA_GSS_FAILURE);
        return (java_major, None);
    }

    let calling = major & GSS_C_CALLING_ERROR_MASK;
    if calling != 0 {
        let msg = match calling >> 24 {
            1 => Some("A required input parameter cannot be read"),
            2 => Some("A required output parameter cannot be write"),
            3 => Some("A parameter was malformed"),
            _ => None,
        };
        return (JAVA_GSS_FAILURE, msg);
    }

    let supp = major & GSS_C_SUPPLEMENTARY_MASK;
    if (supp & GSS_S_DUPLICATE_TOKEN) != 0 {
        return (19, None);
    }
    if (supp & GSS_S_OLD_TOKEN) != 0 {
        return (20, None);
    }
    if (supp & GSS_S_UNSEQ_TOKEN) != 0 {
        return (21, None);
    }
    if (supp & GSS_S_GAP_TOKEN) != 0 {
        return (22, None);
    }

    (JAVA_GSS_FAILURE, None)
}

#[derive(Debug)]
pub(crate) struct GssErrorInfo {
    pub(crate) java_major: i32,
    pub(crate) minor: i32,
    pub(crate) minor_message: Option<String>,
}

impl GssErrorInfo {
    pub(crate) fn simple(java_major: i32) -> Self {
        Self {
            java_major,
            minor: 0,
            minor_message: None,
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    unsafe_code,
    reason = "Native GSS-API dynamically loads RFC 2744 C symbols via libloading"
)]
pub(crate) mod native {
    use super::{
        GSS_C_MECH_CODE, GssBufferDesc, GssChannelBindings, GssCredIdT, GssCredUsageT, GssCtxIdT,
        GssErrorInfo, GssNameT, GssOidDesc, GssOidSetDesc, GssQopT, OmUint32, is_gss_error,
        map_gss_major_error,
    };
    use libloading::Library;
    use std::ffi::c_int;
    use std::fmt;
    use std::ptr;

    pub(crate) type FnReleaseName = unsafe extern "C" fn(*mut OmUint32, *mut GssNameT) -> OmUint32;
    pub(crate) type FnImportName = unsafe extern "C" fn(
        *mut OmUint32,
        *const GssBufferDesc,
        *const GssOidDesc,
        *mut GssNameT,
    ) -> OmUint32;
    pub(crate) type FnCompareName =
        unsafe extern "C" fn(*mut OmUint32, GssNameT, GssNameT, *mut c_int) -> OmUint32;
    pub(crate) type FnCanonicalizeName =
        unsafe extern "C" fn(*mut OmUint32, GssNameT, *const GssOidDesc, *mut GssNameT) -> OmUint32;
    pub(crate) type FnExportName =
        unsafe extern "C" fn(*mut OmUint32, GssNameT, *mut GssBufferDesc) -> OmUint32;
    pub(crate) type FnDisplayName = unsafe extern "C" fn(
        *mut OmUint32,
        GssNameT,
        *mut GssBufferDesc,
        *mut *mut GssOidDesc,
    ) -> OmUint32;
    pub(crate) type FnAcquireCred = unsafe extern "C" fn(
        *mut OmUint32,
        GssNameT,
        OmUint32,
        *const GssOidSetDesc,
        GssCredUsageT,
        *mut GssCredIdT,
        *mut *mut GssOidSetDesc,
        *mut OmUint32,
    ) -> OmUint32;
    pub(crate) type FnReleaseCred =
        unsafe extern "C" fn(*mut OmUint32, *mut GssCredIdT) -> OmUint32;
    pub(crate) type FnInquireCred = unsafe extern "C" fn(
        *mut OmUint32,
        GssCredIdT,
        *mut GssNameT,
        *mut OmUint32,
        *mut GssCredUsageT,
        *mut *mut GssOidSetDesc,
    ) -> OmUint32;
    pub(crate) type FnImportSecContext =
        unsafe extern "C" fn(*mut OmUint32, *const GssBufferDesc, *mut GssCtxIdT) -> OmUint32;
    pub(crate) type FnInitSecContext = unsafe extern "C" fn(
        *mut OmUint32,
        GssCredIdT,
        *mut GssCtxIdT,
        GssNameT,
        *const GssOidDesc,
        OmUint32,
        OmUint32,
        *const GssChannelBindings,
        *const GssBufferDesc,
        *mut *mut GssOidDesc,
        *mut GssBufferDesc,
        *mut OmUint32,
        *mut OmUint32,
    ) -> OmUint32;
    pub(crate) type FnAcceptSecContext = unsafe extern "C" fn(
        *mut OmUint32,
        *mut GssCtxIdT,
        GssCredIdT,
        *const GssBufferDesc,
        *const GssChannelBindings,
        *mut GssNameT,
        *mut *mut GssOidDesc,
        *mut GssBufferDesc,
        *mut OmUint32,
        *mut OmUint32,
        *mut GssCredIdT,
    ) -> OmUint32;
    pub(crate) type FnInquireContext = unsafe extern "C" fn(
        *mut OmUint32,
        GssCtxIdT,
        *mut GssNameT,
        *mut GssNameT,
        *mut OmUint32,
        *mut *mut GssOidDesc,
        *mut OmUint32,
        *mut c_int,
        *mut c_int,
    ) -> OmUint32;
    pub(crate) type FnDeleteSecContext =
        unsafe extern "C" fn(*mut OmUint32, *mut GssCtxIdT, *mut GssBufferDesc) -> OmUint32;
    pub(crate) type FnContextTime =
        unsafe extern "C" fn(*mut OmUint32, GssCtxIdT, *mut OmUint32) -> OmUint32;
    pub(crate) type FnWrapSizeLimit = unsafe extern "C" fn(
        *mut OmUint32,
        GssCtxIdT,
        c_int,
        GssQopT,
        OmUint32,
        *mut OmUint32,
    ) -> OmUint32;
    pub(crate) type FnExportSecContext =
        unsafe extern "C" fn(*mut OmUint32, *mut GssCtxIdT, *mut GssBufferDesc) -> OmUint32;
    pub(crate) type FnGetMic = unsafe extern "C" fn(
        *mut OmUint32,
        GssCtxIdT,
        GssQopT,
        *const GssBufferDesc,
        *mut GssBufferDesc,
    ) -> OmUint32;
    pub(crate) type FnVerifyMic = unsafe extern "C" fn(
        *mut OmUint32,
        GssCtxIdT,
        *const GssBufferDesc,
        *const GssBufferDesc,
        *mut GssQopT,
    ) -> OmUint32;
    pub(crate) type FnWrap = unsafe extern "C" fn(
        *mut OmUint32,
        GssCtxIdT,
        c_int,
        GssQopT,
        *const GssBufferDesc,
        *mut c_int,
        *mut GssBufferDesc,
    ) -> OmUint32;
    pub(crate) type FnUnwrap = unsafe extern "C" fn(
        *mut OmUint32,
        GssCtxIdT,
        *const GssBufferDesc,
        *mut GssBufferDesc,
        *mut c_int,
        *mut GssQopT,
    ) -> OmUint32;
    pub(crate) type FnIndicateMechs =
        unsafe extern "C" fn(*mut OmUint32, *mut *mut GssOidSetDesc) -> OmUint32;
    pub(crate) type FnInquireNamesForMech =
        unsafe extern "C" fn(*mut OmUint32, *const GssOidDesc, *mut *mut GssOidSetDesc) -> OmUint32;
    pub(crate) type FnAddOidSetMember =
        unsafe extern "C" fn(*mut OmUint32, *const GssOidDesc, *mut *mut GssOidSetDesc) -> OmUint32;
    pub(crate) type FnDisplayStatus = unsafe extern "C" fn(
        *mut OmUint32,
        OmUint32,
        c_int,
        *const GssOidDesc,
        *mut OmUint32,
        *mut GssBufferDesc,
    ) -> OmUint32;
    pub(crate) type FnCreateEmptyOidSet =
        unsafe extern "C" fn(*mut OmUint32, *mut *mut GssOidSetDesc) -> OmUint32;
    pub(crate) type FnReleaseOidSet =
        unsafe extern "C" fn(*mut OmUint32, *mut *mut GssOidSetDesc) -> OmUint32;
    pub(crate) type FnReleaseBuffer =
        unsafe extern "C" fn(*mut OmUint32, *mut GssBufferDesc) -> OmUint32;

    pub(crate) struct GssLibrary {
        pub(crate) release_name: FnReleaseName,
        pub(crate) import_name: FnImportName,
        pub(crate) compare_name: FnCompareName,
        pub(crate) canonicalize_name: FnCanonicalizeName,
        pub(crate) export_name: FnExportName,
        pub(crate) display_name: FnDisplayName,
        pub(crate) acquire_cred: FnAcquireCred,
        pub(crate) release_cred: FnReleaseCred,
        pub(crate) inquire_cred: FnInquireCred,
        pub(crate) import_sec_context: FnImportSecContext,
        pub(crate) init_sec_context: FnInitSecContext,
        pub(crate) accept_sec_context: FnAcceptSecContext,
        pub(crate) inquire_context: FnInquireContext,
        pub(crate) delete_sec_context: FnDeleteSecContext,
        pub(crate) context_time: FnContextTime,
        pub(crate) wrap_size_limit: FnWrapSizeLimit,
        pub(crate) export_sec_context: FnExportSecContext,
        pub(crate) get_mic: FnGetMic,
        pub(crate) verify_mic: FnVerifyMic,
        pub(crate) wrap: FnWrap,
        pub(crate) unwrap: FnUnwrap,
        pub(crate) indicate_mechs: FnIndicateMechs,
        pub(crate) inquire_names_for_mech: FnInquireNamesForMech,
        pub(crate) add_oid_set_member: FnAddOidSetMember,
        pub(crate) display_status: FnDisplayStatus,
        pub(crate) create_empty_oid_set: FnCreateEmptyOidSet,
        pub(crate) release_oid_set: FnReleaseOidSet,
        pub(crate) release_buffer: FnReleaseBuffer,
        // Keep the dynamic library handle alive until after all function pointers are gone.
        _library: Library,
    }

    // SAFETY: Function pointers inside `GssLibrary` remain valid for the lifetime of `_library`.
    unsafe impl Send for GssLibrary {}
    // SAFETY: RFC 2744 symbols are callable across threads while synchronized by `GssState`.
    unsafe impl Sync for GssLibrary {}

    impl fmt::Debug for GssLibrary {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("GssLibrary").finish_non_exhaustive()
        }
    }

    impl GssLibrary {
        pub(crate) fn load(path: &str) -> Option<Self> {
            // SAFETY: Loads the requested native GSS-API library path.
            let library = unsafe { Library::new(path) }.ok()?;
            // SAFETY: Resolving the 28 standard RFC 2744 C symbols.
            unsafe {
                Some(Self {
                    release_name: *library.get::<FnReleaseName>(b"gss_release_name\0").ok()?,
                    import_name: *library.get::<FnImportName>(b"gss_import_name\0").ok()?,
                    compare_name: *library.get::<FnCompareName>(b"gss_compare_name\0").ok()?,
                    canonicalize_name: *library
                        .get::<FnCanonicalizeName>(b"gss_canonicalize_name\0")
                        .ok()?,
                    export_name: *library.get::<FnExportName>(b"gss_export_name\0").ok()?,
                    display_name: *library.get::<FnDisplayName>(b"gss_display_name\0").ok()?,
                    acquire_cred: *library.get::<FnAcquireCred>(b"gss_acquire_cred\0").ok()?,
                    release_cred: *library.get::<FnReleaseCred>(b"gss_release_cred\0").ok()?,
                    inquire_cred: *library.get::<FnInquireCred>(b"gss_inquire_cred\0").ok()?,
                    import_sec_context: *library
                        .get::<FnImportSecContext>(b"gss_import_sec_context\0")
                        .ok()?,
                    init_sec_context: *library
                        .get::<FnInitSecContext>(b"gss_init_sec_context\0")
                        .ok()?,
                    accept_sec_context: *library
                        .get::<FnAcceptSecContext>(b"gss_accept_sec_context\0")
                        .ok()?,
                    inquire_context: *library
                        .get::<FnInquireContext>(b"gss_inquire_context\0")
                        .ok()?,
                    delete_sec_context: *library
                        .get::<FnDeleteSecContext>(b"gss_delete_sec_context\0")
                        .ok()?,
                    context_time: *library.get::<FnContextTime>(b"gss_context_time\0").ok()?,
                    wrap_size_limit: *library
                        .get::<FnWrapSizeLimit>(b"gss_wrap_size_limit\0")
                        .ok()?,
                    export_sec_context: *library
                        .get::<FnExportSecContext>(b"gss_export_sec_context\0")
                        .ok()?,
                    get_mic: *library.get::<FnGetMic>(b"gss_get_mic\0").ok()?,
                    verify_mic: *library.get::<FnVerifyMic>(b"gss_verify_mic\0").ok()?,
                    wrap: *library.get::<FnWrap>(b"gss_wrap\0").ok()?,
                    unwrap: *library.get::<FnUnwrap>(b"gss_unwrap\0").ok()?,
                    indicate_mechs: *library
                        .get::<FnIndicateMechs>(b"gss_indicate_mechs\0")
                        .ok()?,
                    inquire_names_for_mech: *library
                        .get::<FnInquireNamesForMech>(b"gss_inquire_names_for_mech\0")
                        .ok()?,
                    add_oid_set_member: *library
                        .get::<FnAddOidSetMember>(b"gss_add_oid_set_member\0")
                        .ok()?,
                    display_status: *library
                        .get::<FnDisplayStatus>(b"gss_display_status\0")
                        .ok()?,
                    create_empty_oid_set: *library
                        .get::<FnCreateEmptyOidSet>(b"gss_create_empty_oid_set\0")
                        .ok()?,
                    release_oid_set: *library
                        .get::<FnReleaseOidSet>(b"gss_release_oid_set\0")
                        .ok()?,
                    release_buffer: *library
                        .get::<FnReleaseBuffer>(b"gss_release_buffer\0")
                        .ok()?,
                    _library: library,
                })
            }
        }

        pub(crate) fn copy_and_release_buffer(&self, buf: &mut GssBufferDesc) -> Vec<u8> {
            let len = buf.length;
            let value = buf.value;
            let bytes = if len > 0 && !value.is_null() {
                // SAFETY: `value` points to `len` valid bytes owned by the GSS library.
                unsafe { std::slice::from_raw_parts(value.cast::<u8>(), len) }.to_vec()
            } else {
                Vec::new()
            };
            let mut minor: OmUint32 = 0;
            // SAFETY: Releases the GSS-allocated buffer.
            unsafe {
                let _ = (self.release_buffer)(&raw mut minor, buf);
            }
            bytes
        }

        pub(crate) fn read_oid_body(oid: *const GssOidDesc) -> Option<Vec<u8>> {
            if oid.is_null() {
                return None;
            }
            // SAFETY: `oid` is a valid `GssOidDesc` pointer.
            let desc = unsafe { ptr::read_unaligned(oid) };
            let len = usize::try_from(desc.length).ok()?;
            if len == 0 || desc.elements.is_null() {
                return None;
            }
            // SAFETY: `elements` points to `len` OID body bytes.
            let slice = unsafe { std::slice::from_raw_parts(desc.elements.cast::<u8>(), len) };
            Some(slice.to_vec())
        }

        pub(crate) fn read_oid_set(set: *const GssOidSetDesc) -> Vec<Vec<u8>> {
            if set.is_null() {
                return Vec::new();
            }
            // SAFETY: `set` is a valid `GssOidSetDesc` pointer.
            let desc = unsafe { ptr::read_unaligned(set) };
            if desc.count == 0 || desc.elements.is_null() {
                return Vec::new();
            }
            let mut oids = Vec::with_capacity(desc.count);
            for idx in 0..desc.count {
                // SAFETY: `idx < desc.count`.
                let elem_ptr = unsafe { desc.elements.add(idx) };
                if let Some(body) = Self::read_oid_body(elem_ptr) {
                    oids.push(body);
                }
            }
            oids
        }

        pub(crate) fn minor_message(
            &self,
            minor: OmUint32,
            mech_oid: Option<&[u8]>,
        ) -> Option<String> {
            if minor == 0 {
                return None;
            }
            let mech_desc = mech_oid.map(|body| GssOidDesc {
                length: u32::try_from(body.len()).unwrap_or(0),
                elements: body.as_ptr().cast_mut().cast(),
            });
            let mech_ptr = mech_desc
                .as_ref()
                .map_or(ptr::null(), |desc| &raw const *desc);

            let mut parts = Vec::new();
            let mut msg_ctx: OmUint32 = 0;
            // Limit loop iterations defensively against misbehaving providers.
            for _ in 0..16 {
                let mut tmp_minor: OmUint32 = 0;
                let mut buf = GssBufferDesc::empty();
                // SAFETY: Queries human-readable minor status text.
                let maj = unsafe {
                    (self.display_status)(
                        &raw mut tmp_minor,
                        minor,
                        GSS_C_MECH_CODE.cast_signed(),
                        mech_ptr,
                        &raw mut msg_ctx,
                        &raw mut buf,
                    )
                };
                let bytes = self.copy_and_release_buffer(&mut buf);
                if is_gss_error(maj) {
                    break;
                }
                if !bytes.is_empty() {
                    parts.push(String::from_utf8_lossy(&bytes).into_owned());
                }
                if msg_ctx == 0 {
                    break;
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("; "))
            }
        }

        #[cfg(all(test, unix))]
        #[expect(clippy::too_many_arguments)]
        pub(crate) fn from_test_fns(
            release_name: FnReleaseName,
            import_name: FnImportName,
            compare_name: FnCompareName,
            canonicalize_name: FnCanonicalizeName,
            export_name: FnExportName,
            display_name: FnDisplayName,
            acquire_cred: FnAcquireCred,
            release_cred: FnReleaseCred,
            inquire_cred: FnInquireCred,
            import_sec_context: FnImportSecContext,
            init_sec_context: FnInitSecContext,
            accept_sec_context: FnAcceptSecContext,
            inquire_context: FnInquireContext,
            delete_sec_context: FnDeleteSecContext,
            context_time: FnContextTime,
            wrap_size_limit: FnWrapSizeLimit,
            export_sec_context: FnExportSecContext,
            get_mic: FnGetMic,
            verify_mic: FnVerifyMic,
            wrap: FnWrap,
            unwrap: FnUnwrap,
            indicate_mechs: FnIndicateMechs,
            inquire_names_for_mech: FnInquireNamesForMech,
            add_oid_set_member: FnAddOidSetMember,
            display_status: FnDisplayStatus,
            create_empty_oid_set: FnCreateEmptyOidSet,
            release_oid_set: FnReleaseOidSet,
            release_buffer: FnReleaseBuffer,
        ) -> Self {
            Self {
                release_name,
                import_name,
                compare_name,
                canonicalize_name,
                export_name,
                display_name,
                acquire_cred,
                release_cred,
                inquire_cred,
                import_sec_context,
                init_sec_context,
                accept_sec_context,
                inquire_context,
                delete_sec_context,
                context_time,
                wrap_size_limit,
                export_sec_context,
                get_mic,
                verify_mic,
                wrap,
                unwrap,
                indicate_mechs,
                inquire_names_for_mech,
                add_oid_set_member,
                display_status,
                create_empty_oid_set,
                release_oid_set,
                release_buffer,
                _library: libloading::os::unix::Library::this().into(),
            }
        }

        pub(crate) fn check_status(
            &self,
            major: OmUint32,
            minor: OmUint32,
            mech_oid: Option<&[u8]>,
        ) -> Result<(), GssErrorInfo> {
            if !is_gss_error(major) {
                return Ok(());
            }
            let (java_major, calling_msg) = map_gss_major_error(major);
            let minor_message = self
                .minor_message(minor, mech_oid)
                .or_else(|| calling_msg.map(ToString::to_string));
            Err(GssErrorInfo {
                java_major,
                minor: minor.cast_signed(),
                minor_message,
            })
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RawGssPtr(pub(crate) *mut c_void);

#[expect(
    unsafe_code,
    reason = "Opaque GSS handles are synchronized by GssState's mutex"
)]
// SAFETY: Opaque GSS handles are protected by `GssState`'s mutex and only dereferenced by the loaded GSS library.
unsafe impl Send for RawGssPtr {}
#[expect(
    unsafe_code,
    reason = "Opaque GSS handles are synchronized by GssState's mutex"
)]
// SAFETY: See above.
unsafe impl Sync for RawGssPtr {}

impl fmt::Debug for RawGssPtr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RawGssPtr(0x{:x})", self.0 as usize)
    }
}

#[derive(Default)]
pub(crate) struct GssInner {
    pub(crate) debug: bool,
    pub(crate) mechs: HashMap<i64, Vec<u8>>,
    pub(crate) names: HashMap<i64, RawGssPtr>,
    pub(crate) creds: HashMap<i64, RawGssPtr>,
    pub(crate) contexts: HashMap<i64, RawGssPtr>,
    pub(crate) mech_oids: Vec<Vec<u8>>,
    #[cfg(not(target_family = "wasm"))]
    pub(crate) mech_set: *mut GssOidSetDesc,
    #[cfg(not(target_family = "wasm"))]
    pub(crate) library: Option<native::GssLibrary>,
}

#[expect(
    unsafe_code,
    reason = "mech_set pointer is owned and synchronized exclusively by GssState's mutex"
)]
// SAFETY: `mech_set` is an opaque GSS pointer synchronized by `GssState`'s mutex.
unsafe impl Send for GssInner {}

impl fmt::Debug for GssInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GssInner")
            .field("debug", &self.debug)
            .field("mechs", &self.mechs.len())
            .field("names", &self.names.len())
            .field("creds", &self.creds.len())
            .field("contexts", &self.contexts.len())
            .finish_non_exhaustive()
    }
}

#[cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "Releasing native GSS-API contexts, credentials, names, and OID sets on VM drop"
    )
)]
impl GssInner {
    pub(crate) fn cleanup_native(&mut self) {
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(lib) = &self.library {
                let mut minor: OmUint32 = 0;
                for (_, mut raw) in self.contexts.drain() {
                    if !raw.0.is_null() {
                        // SAFETY: Releases active GSS security context before unloading library.
                        unsafe {
                            let _ = (lib.delete_sec_context)(
                                &raw mut minor,
                                &raw mut raw.0,
                                ptr::null_mut(),
                            );
                        }
                    }
                }
                for (_, mut raw) in self.creds.drain() {
                    if !raw.0.is_null() {
                        // SAFETY: Releases active GSS credential before unloading library.
                        unsafe {
                            let _ = (lib.release_cred)(&raw mut minor, &raw mut raw.0);
                        }
                    }
                }
                for (_, mut raw) in self.names.drain() {
                    if !raw.0.is_null() {
                        // SAFETY: Releases active GSS name before unloading library.
                        unsafe {
                            let _ = (lib.release_name)(&raw mut minor, &raw mut raw.0);
                        }
                    }
                }
                if !self.mech_set.is_null() {
                    // SAFETY: Releases cached mechanism OID set before unloading library.
                    unsafe {
                        let _ = (lib.release_oid_set)(&raw mut minor, &raw mut self.mech_set);
                    }
                    self.mech_set = ptr::null_mut();
                }
            }
            self.mechs.clear();
            self.mech_oids.clear();
            self.library = None;
        }
        #[cfg(target_family = "wasm")]
        {
            self.contexts.clear();
            self.creds.clear();
            self.names.clear();
            self.mechs.clear();
            self.mech_oids.clear();
        }
    }
}

impl Drop for GssInner {
    fn drop(&mut self) {
        self.cleanup_native();
    }
}

pub(crate) struct GssState {
    next_handle: AtomicI64,
    pub(crate) inner: Mutex<GssInner>,
}

impl Default for GssState {
    fn default() -> Self {
        Self {
            next_handle: AtomicI64::new(1),
            inner: Mutex::new(GssInner::default()),
        }
    }
}

impl fmt::Debug for GssState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GssState")
            .field("next_handle", &self.next_handle.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl GssState {
    pub(crate) fn alloc_handle(&self) -> i64 {
        self.next_handle.fetch_add(1, Ordering::Relaxed)
    }
}

pub(crate) fn state<T: Thread + 'static>(thread: &T) -> Result<Arc<GssState>> {
    thread
        .vm()?
        .resource_manager()
        .get_or_init(GssState::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_oid_der_roundtrip() {
        // Kerberos 5 OID: 1.2.840.113554.1.2.2
        let krb5_body = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x12, 0x01, 0x02, 0x02];
        let der = gss_oid_to_der(&krb5_body);
        assert_eq!(der.first(), Some(&0x06));
        assert_eq!(der.get(1), Some(&9));
        assert_eq!(der_to_gss_oid_bytes(&der), Some(krb5_body.as_slice()));

        // Long-form DER length (> 127 bytes)
        let long_body = vec![0x42u8; 130];
        let long_der = gss_oid_to_der(&long_body);
        assert_eq!(long_der.get(..3), Some([0x06u8, 0x81, 130].as_slice()));
        assert_eq!(der_to_gss_oid_bytes(&long_der), Some(long_body.as_slice()));

        assert_eq!(der_to_gss_oid_bytes(&[]), None);
        assert_eq!(der_to_gss_oid_bytes(&[0x05, 0x01, 0x00]), None);
    }

    #[test]
    fn test_time_conversions() {
        assert_eq!(get_java_time(u32::MAX), i32::MAX);
        assert_eq!(get_java_time(i32::MAX.cast_unsigned()), i32::MAX - 1);
        assert_eq!(get_java_time(3600), 3600);
        assert_eq!(get_gss_time(i32::MAX), u32::MAX);
        assert_eq!(get_gss_time(3600), 3600);
    }

    #[test]
    fn test_error_code_mapping() {
        assert_eq!(map_gss_major_error(1 << 16).0, 2); // BAD_MECH
        assert_eq!(map_gss_major_error(2 << 16).0, 3); // BAD_NAME
        assert_eq!(map_gss_major_error(4 << 16).0, 1); // BAD_BINDINGS
        assert_eq!(map_gss_major_error(7 << 16).0, 13); // NO_CRED
        assert_eq!(map_gss_major_error(8 << 16).0, 12); // NO_CONTEXT
        assert_eq!(map_gss_major_error(12 << 16).0, 7); // CONTEXT_EXPIRED
        assert_eq!(map_gss_major_error(13 << 16).0, 11); // FAILURE
        assert_eq!(map_gss_major_error(18 << 16).0, 18); // NAME_NOT_MN
        assert_eq!(map_gss_major_error(GSS_S_DUPLICATE_TOKEN).0, 19);
        assert_eq!(map_gss_major_error(GSS_S_OLD_TOKEN).0, 20);
        assert_eq!(map_gss_major_error(GSS_S_UNSEQ_TOKEN).0, 21);
        assert_eq!(map_gss_major_error(GSS_S_GAP_TOKEN).0, 22);
    }

    #[test]
    fn test_struct_abi_layout() {
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        {
            assert_eq!(size_of::<GssOidDesc>(), 12);
            assert_eq!(size_of::<GssChannelBindings>(), 56);
        }
        #[cfg(all(
            target_pointer_width = "64",
            not(all(target_os = "macos", target_arch = "x86_64"))
        ))]
        {
            assert_eq!(size_of::<GssOidDesc>(), 16);
            assert_eq!(size_of::<GssChannelBindings>(), 64);
        }
    }

    #[test]
    fn test_channel_bindings_der_edges_and_debug_impls() {
        let empty_cb = ChannelBindingData {
            initiator_addrtype: GSS_C_AF_NULLADDR,
            initiator_address: Vec::new(),
            acceptor_addrtype: GSS_C_AF_NULLADDR,
            acceptor_address: Vec::new(),
            application_data: Vec::new(),
        };
        let ffi_empty = empty_cb.as_ffi();
        // Copy lengths before asserting because Intel macOS packs GSS fields.
        assert_eq!(
            [
                ffi_empty.initiator_address.length,
                ffi_empty.acceptor_address.length,
                ffi_empty.application_data.length,
            ],
            [0, 0, 0]
        );
        assert!(ffi_empty.initiator_address.value.is_null());

        let full_cb = ChannelBindingData {
            initiator_addrtype: GSS_C_AF_INET,
            initiator_address: vec![127, 0, 0, 1],
            acceptor_addrtype: GSS_C_AF_INET,
            acceptor_address: vec![127, 0, 0, 2],
            application_data: b"tls-server-end-point:abc".to_vec(),
        };
        let ffi_full = full_cb.as_ffi();
        assert_eq!(
            [
                ffi_full.initiator_address.length,
                ffi_full.acceptor_address.length,
                ffi_full.application_data.length,
            ],
            [4, 4, 24]
        );

        // DER edge cases: indefinite length (0x80), too many length octets, truncated body
        assert_eq!(der_to_gss_oid_bytes(&[0x06, 0x80]), None);
        assert_eq!(der_to_gss_oid_bytes(&[0x06, 0x99, 0x01]), None);
        assert_eq!(der_to_gss_oid_bytes(&[0x06, 0x82, 0x01]), None);
        assert_eq!(der_to_gss_oid_bytes(&[0x06, 0x05, 0x01, 0x02]), None);

        // Calling errors and unknown routine/supplementary codes
        assert_eq!(
            map_gss_major_error(1 << 24),
            (
                JAVA_GSS_FAILURE,
                Some("A required input parameter cannot be read")
            )
        );
        assert_eq!(
            map_gss_major_error(2 << 24),
            (
                JAVA_GSS_FAILURE,
                Some("A required output parameter cannot be write")
            )
        );
        assert_eq!(
            map_gss_major_error(3 << 24),
            (JAVA_GSS_FAILURE, Some("A parameter was malformed"))
        );
        assert_eq!(map_gss_major_error(4 << 24), (JAVA_GSS_FAILURE, None));
        assert_eq!(map_gss_major_error(30 << 16), (JAVA_GSS_FAILURE, None));
        assert_eq!(map_gss_major_error(0), (JAVA_GSS_FAILURE, None));

        assert!(is_gss_error(1 << 16));
        assert!(is_gss_error(1 << 24));
        assert!(!is_gss_error(GSS_S_CONTINUE_NEEDED));

        // Debug formatting on internal types
        let raw = RawGssPtr(ptr::null_mut());
        assert!(format!("{raw:?}").contains("RawGssPtr"));
        let gss = GssState::default();
        assert!(format!("{gss:?}").contains("GssState"));
        let inner = gss.inner.lock();
        assert!(format!("{inner:?}").contains("GssInner"));
        drop(inner);

        #[cfg(not(target_family = "wasm"))]
        {
            assert!(native::GssLibrary::read_oid_body(ptr::null()).is_none());
            let empty_oid = GssOidDesc {
                length: 0,
                elements: ptr::null_mut(),
            };
            assert!(native::GssLibrary::read_oid_body(&raw const empty_oid).is_none());
            assert_eq!(
                native::GssLibrary::read_oid_set(ptr::null()),
                [] as [Vec<u8>; 0]
            );
            let empty_set = GssOidSetDesc {
                count: 0,
                elements: ptr::null_mut(),
            };
            assert_eq!(
                native::GssLibrary::read_oid_set(&raw const empty_set),
                [] as [Vec<u8>; 0]
            );
        }
    }
}
