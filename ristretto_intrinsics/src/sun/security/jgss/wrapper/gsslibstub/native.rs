#![expect(
    unsafe_code,
    reason = "Native GSS-API invokes RFC 2744 C functions through loaded function pointers"
)]

mod context;
mod message;

pub(super) use context::{
    accept_context, delete_context, export_context, get_context_mech, get_context_name,
    get_context_time, import_context, init_context, inquire_context, wrap_size_limit,
};
pub(super) use message::{get_mic, unwrap, verify_mic, wrap};

use crate::sun::security::jgss::wrapper::ffi::native::GssLibrary;
use crate::sun::security::jgss::wrapper::ffi::{
    GSS_C_ROUTINE_ERROR_MASK, GSS_S_NAME_NOT_MN, GssBufferDesc, GssCredIdT, GssErrorInfo, GssNameT,
    GssOidDesc, GssOidSetDesc, GssState, JAVA_GSS_BAD_MECH, JAVA_GSS_BAD_NAME, JAVA_GSS_FAILURE,
    OmUint32, RawGssPtr, get_gss_time, get_java_time, is_gss_error,
};
use std::ffi::c_int;
use std::ptr;

fn oid_desc_from_slice(bytes: &[u8]) -> GssOidDesc {
    GssOidDesc {
        length: u32::try_from(bytes.len()).unwrap_or(0),
        elements: bytes.as_ptr().cast_mut().cast(),
    }
}

pub(super) fn init_library(gss: &GssState, lib_name: &str, debug: bool) -> bool {
    let Some(lib) = GssLibrary::load(lib_name) else {
        return false;
    };
    let mut minor: OmUint32 = 0;
    let mut mech_set: *mut GssOidSetDesc = ptr::null_mut();
    // SAFETY: Queries available mechanisms from newly loaded GSS-API library.
    let major = unsafe { (lib.indicate_mechs)(&raw mut minor, &raw mut mech_set) };
    if is_gss_error(major) || mech_set.is_null() {
        if !mech_set.is_null() {
            // SAFETY: Releases `mech_set` on error before unloading `lib`.
            unsafe {
                let _ = (lib.release_oid_set)(&raw mut minor, &raw mut mech_set);
            }
        }
        return false;
    }
    let mech_oids = GssLibrary::read_oid_set(mech_set);
    if mech_oids.is_empty() {
        // SAFETY: Releases empty `mech_set` before returning false.
        unsafe {
            let _ = (lib.release_oid_set)(&raw mut minor, &raw mut mech_set);
        }
        return false;
    }

    let mut inner = gss.inner.lock();
    inner.cleanup_native();
    inner.debug = debug;
    inner.mech_oids = mech_oids;
    inner.mech_set = mech_set;
    inner.library = Some(lib);
    true
}

pub(super) fn get_mech_ptr(gss: &GssState, oid_body: &[u8]) -> Result<i64, GssErrorInfo> {
    let mut inner = gss.inner.lock();
    if inner.library.is_none() || !inner.mech_oids.iter().any(|m| m.as_slice() == oid_body) {
        return Err(GssErrorInfo::simple(JAVA_GSS_BAD_MECH));
    }
    if let Some((&handle, _)) = inner
        .mechs
        .iter()
        .find(|(_, existing)| existing.as_slice() == oid_body)
    {
        return Ok(handle);
    }
    let handle = gss.alloc_handle();
    inner.mechs.insert(handle, oid_body.to_vec());
    Ok(handle)
}

pub(super) fn indicate_mechs(gss: &GssState) -> Option<Vec<Vec<u8>>> {
    let inner = gss.inner.lock();
    inner.library.as_ref()?;
    Some(inner.mech_oids.clone())
}

pub(super) fn inquire_names_for_mech(
    gss: &GssState,
    p_mech: i64,
) -> Result<Vec<Vec<u8>>, GssErrorInfo> {
    let inner = gss.inner.lock();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let mech_bytes = inner
        .mechs
        .get(&p_mech)
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
    let mech_desc = oid_desc_from_slice(mech_bytes);
    let mut minor: OmUint32 = 0;
    let mut name_types: *mut GssOidSetDesc = ptr::null_mut();
    // SAFETY: Queries supported name types for `mech_desc`.
    let major = unsafe {
        (lib.inquire_names_for_mech)(&raw mut minor, &raw const mech_desc, &raw mut name_types)
    };
    let oids = GssLibrary::read_oid_set(name_types);
    if !name_types.is_null() {
        let mut rel_minor: OmUint32 = 0;
        // SAFETY: Releases `name_types` allocated by `gss_inquire_names_for_mech`.
        unsafe {
            let _ = (lib.release_oid_set)(&raw mut rel_minor, &raw mut name_types);
        }
    }
    lib.check_status(major, minor, Some(mech_bytes))?;
    Ok(oids)
}

pub(super) fn release_name(gss: &GssState, p_mech: i64, p_name: i64) -> Result<(), GssErrorInfo> {
    if p_name == 0 {
        return Ok(());
    }
    let mut inner = gss.inner.lock();
    let Some(mut raw) = inner.names.remove(&p_name) else {
        return Ok(());
    };
    let mech_bytes = inner.mechs.get(&p_mech).cloned();
    let Some(lib) = &inner.library else {
        return Ok(());
    };
    let mut minor: OmUint32 = 0;
    // SAFETY: `raw.0` is an owned `gss_name_t` removed from `inner.names`.
    let major = unsafe { (lib.release_name)(&raw mut minor, &raw mut raw.0) };
    lib.check_status(major, minor, mech_bytes.as_deref())
}

pub(super) fn import_name(
    gss: &GssState,
    p_mech: i64,
    name_bytes: &[u8],
    type_oid: Option<&[u8]>,
) -> Result<i64, GssErrorInfo> {
    let mut inner = gss.inner.lock();
    let mech_bytes = inner.mechs.get(&p_mech).cloned();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let name_buf = GssBufferDesc::from_slice(name_bytes);
    let oid_desc = type_oid.map(oid_desc_from_slice);
    let oid_ptr = oid_desc.as_ref().map_or(ptr::null(), |d| &raw const *d);
    let mut minor: OmUint32 = 0;
    let mut out_name: GssNameT = ptr::null_mut();
    // SAFETY: Calls `gss_import_name` with valid buffer and optional OID pointer.
    let major = unsafe {
        (lib.import_name)(
            &raw mut minor,
            &raw const name_buf,
            oid_ptr,
            &raw mut out_name,
        )
    };
    lib.check_status(major, minor, mech_bytes.as_deref())?;
    if out_name.is_null() {
        return Ok(0);
    }
    let handle = gss.alloc_handle();
    inner.names.insert(handle, RawGssPtr(out_name));
    Ok(handle)
}

pub(super) fn compare_name(
    gss: &GssState,
    p_mech: i64,
    p1: i64,
    p2: i64,
) -> Result<bool, GssErrorInfo> {
    if p1 == 0 || p2 == 0 {
        return Ok(false);
    }
    let inner = gss.inner.lock();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let n1 = inner
        .names
        .get(&p1)
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
        .0;
    let n2 = inner
        .names
        .get(&p2)
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
        .0;
    let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
    let mut minor: OmUint32 = 0;
    let mut equal: c_int = 0;
    // SAFETY: Compares two live `gss_name_t` handles.
    let major = unsafe { (lib.compare_name)(&raw mut minor, n1, n2, &raw mut equal) };
    lib.check_status(major, minor, mech_bytes)?;
    Ok(equal != 0)
}

pub(super) fn canonicalize_name(
    gss: &GssState,
    p_mech: i64,
    p_name: i64,
) -> Result<i64, GssErrorInfo> {
    let mut inner = gss.inner.lock();
    let name_ptr = inner
        .names
        .get(&p_name)
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
        .0;
    let mech_bytes = inner
        .mechs
        .get(&p_mech)
        .cloned()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let mech_desc = oid_desc_from_slice(&mech_bytes);
    let mut minor: OmUint32 = 0;
    let mut mn: GssNameT = ptr::null_mut();
    // SAFETY: Canonicalizes `name_ptr` for mechanism `mech_desc`.
    let major = unsafe {
        (lib.canonicalize_name)(&raw mut minor, name_ptr, &raw const mech_desc, &raw mut mn)
    };
    lib.check_status(major, minor, Some(&mech_bytes))?;
    if mn.is_null() {
        return Ok(0);
    }
    let handle = gss.alloc_handle();
    inner.names.insert(handle, RawGssPtr(mn));
    Ok(handle)
}

pub(super) fn export_name(
    gss: &GssState,
    p_mech: i64,
    p_name: i64,
) -> Result<Vec<u8>, GssErrorInfo> {
    let inner = gss.inner.lock();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let name_ptr = inner
        .names
        .get(&p_name)
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
        .0;
    let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);

    let mut minor: OmUint32 = 0;
    let mut buf = GssBufferDesc::empty();
    // SAFETY: Attempts to export `name_ptr`.
    let mut major = unsafe { (lib.export_name)(&raw mut minor, name_ptr, &raw mut buf) };

    if (major & GSS_C_ROUTINE_ERROR_MASK) == GSS_S_NAME_NOT_MN {
        let _ = lib.copy_and_release_buffer(&mut buf);
        let mech_slice = mech_bytes.ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
        let mech_desc = oid_desc_from_slice(mech_slice);
        let mut mn: GssNameT = ptr::null_mut();
        // SAFETY: Canonicalizes non-MN name before exporting.
        let canon_major = unsafe {
            (lib.canonicalize_name)(&raw mut minor, name_ptr, &raw const mech_desc, &raw mut mn)
        };
        lib.check_status(canon_major, minor, Some(mech_slice))?;
        buf = GssBufferDesc::empty();
        // SAFETY: Exports canonicalized mechanism name `mn`.
        major = unsafe { (lib.export_name)(&raw mut minor, mn, &raw mut buf) };
        let mut rel_minor: OmUint32 = 0;
        // SAFETY: Always releases temporary `mn`.
        unsafe {
            let _ = (lib.release_name)(&raw mut rel_minor, &raw mut mn);
        }
    }

    let bytes = lib.copy_and_release_buffer(&mut buf);
    lib.check_status(major, minor, mech_bytes)?;
    Ok(bytes)
}

pub(super) fn display_name(
    gss: &GssState,
    p_mech: i64,
    p_name: i64,
) -> Result<(String, Option<Vec<u8>>), GssErrorInfo> {
    if p_name == 0 {
        return Err(GssErrorInfo::simple(JAVA_GSS_BAD_NAME));
    }
    let inner = gss.inner.lock();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let name_ptr = inner
        .names
        .get(&p_name)
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
        .0;
    let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
    let mut minor: OmUint32 = 0;
    let mut buf = GssBufferDesc::empty();
    let mut name_type: *mut GssOidDesc = ptr::null_mut();
    // SAFETY: Displays human-readable name and static name-type OID.
    let major =
        unsafe { (lib.display_name)(&raw mut minor, name_ptr, &raw mut buf, &raw mut name_type) };
    let bytes = lib.copy_and_release_buffer(&mut buf);
    lib.check_status(major, minor, mech_bytes)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let type_oid = GssLibrary::read_oid_body(name_type);
    Ok((text, type_oid))
}

pub(super) fn acquire_cred(
    gss: &GssState,
    p_mech: i64,
    p_name: i64,
    lifetime: i32,
    usage: i32,
) -> Result<i64, GssErrorInfo> {
    let mut inner = gss.inner.lock();
    let name_ptr = if p_name == 0 {
        ptr::null_mut()
    } else {
        inner
            .names
            .get(&p_name)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
            .0
    };
    let mech_bytes = inner
        .mechs
        .get(&p_mech)
        .cloned()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;

    let mut minor: OmUint32 = 0;
    let mut oid_set: *mut GssOidSetDesc = ptr::null_mut();
    // SAFETY: Creates a 1-element OID set containing `this.pMech`.
    let set_major = unsafe { (lib.create_empty_oid_set)(&raw mut minor, &raw mut oid_set) };
    lib.check_status(set_major, minor, Some(&mech_bytes))?;

    let mech_desc = oid_desc_from_slice(&mech_bytes);
    // SAFETY: Adds `mech_desc` to `oid_set`.
    let add_major =
        unsafe { (lib.add_oid_set_member)(&raw mut minor, &raw const mech_desc, &raw mut oid_set) };
    if is_gss_error(add_major) {
        let mut rel_minor: OmUint32 = 0;
        // SAFETY: Releases `oid_set` on failure.
        unsafe {
            let _ = (lib.release_oid_set)(&raw mut rel_minor, &raw mut oid_set);
        }
        lib.check_status(add_major, minor, Some(&mech_bytes))?;
    }

    let mut cred: GssCredIdT = ptr::null_mut();
    // SAFETY: Acquires native credential for `oid_set`.
    let major = unsafe {
        (lib.acquire_cred)(
            &raw mut minor,
            name_ptr,
            get_gss_time(lifetime),
            oid_set,
            usage as c_int,
            &raw mut cred,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    let mut rel_minor: OmUint32 = 0;
    // SAFETY: Always releases `oid_set`.
    unsafe {
        let _ = (lib.release_oid_set)(&raw mut rel_minor, &raw mut oid_set);
    }
    lib.check_status(major, minor, Some(&mech_bytes))?;
    if cred.is_null() {
        return Ok(0);
    }
    let handle = gss.alloc_handle();
    inner.creds.insert(handle, RawGssPtr(cred));
    Ok(handle)
}

pub(super) fn release_cred(gss: &GssState, p_mech: i64, p_cred: i64) -> Result<i64, GssErrorInfo> {
    if p_cred == 0 {
        return Ok(0);
    }
    let mut inner = gss.inner.lock();
    let Some(mut raw) = inner.creds.remove(&p_cred) else {
        return Ok(0);
    };
    let mech_bytes = inner.mechs.get(&p_mech).cloned();
    let Some(lib) = &inner.library else {
        return Ok(0);
    };
    let mut minor: OmUint32 = 0;
    // SAFETY: Releases owned credential handle `raw.0`.
    let major = unsafe { (lib.release_cred)(&raw mut minor, &raw mut raw.0) };
    let status = lib.check_status(major, minor, mech_bytes.as_deref());
    if raw.0.is_null() {
        status?;
        Ok(0)
    } else {
        inner.creds.insert(p_cred, raw);
        status?;
        Ok(p_cred)
    }
}

pub(super) fn get_cred_name(gss: &GssState, p_mech: i64, p_cred: i64) -> Result<i64, GssErrorInfo> {
    let mut inner = gss.inner.lock();
    let cred_ptr = if p_cred == 0 {
        ptr::null_mut()
    } else {
        inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
    };
    let mech_bytes = inner.mechs.get(&p_mech).cloned();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let mut minor: OmUint32 = 0;
    let mut name: GssNameT = ptr::null_mut();
    // SAFETY: Queries principal name from `cred_ptr` (or default cred if null).
    let major = unsafe {
        (lib.inquire_cred)(
            &raw mut minor,
            cred_ptr,
            &raw mut name,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    lib.check_status(major, minor, mech_bytes.as_deref())?;
    if name.is_null() {
        return Ok(0);
    }
    let handle = gss.alloc_handle();
    inner.names.insert(handle, RawGssPtr(name));
    Ok(handle)
}

pub(super) fn get_cred_time(gss: &GssState, p_mech: i64, p_cred: i64) -> Result<i32, GssErrorInfo> {
    let inner = gss.inner.lock();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let cred_ptr = if p_cred == 0 {
        ptr::null_mut()
    } else {
        inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
    };
    let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
    let mut minor: OmUint32 = 0;
    let mut lifetime: OmUint32 = 0;
    // SAFETY: Queries remaining lifetime of `cred_ptr`.
    let major = unsafe {
        (lib.inquire_cred)(
            &raw mut minor,
            cred_ptr,
            ptr::null_mut(),
            &raw mut lifetime,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    lib.check_status(major, minor, mech_bytes)?;
    Ok(get_java_time(lifetime))
}

pub(super) fn get_cred_usage(
    gss: &GssState,
    p_mech: i64,
    p_cred: i64,
) -> Result<i32, GssErrorInfo> {
    let inner = gss.inner.lock();
    let lib = inner
        .library
        .as_ref()
        .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
    let cred_ptr = if p_cred == 0 {
        ptr::null_mut()
    } else {
        inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
    };
    let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
    let mut minor: OmUint32 = 0;
    let mut usage: c_int = 0;
    // SAFETY: Queries credential usage flags.
    let major = unsafe {
        (lib.inquire_cred)(
            &raw mut minor,
            cred_ptr,
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut usage,
            ptr::null_mut(),
        )
    };
    lib.check_status(major, minor, mech_bytes)?;
    Ok(usage)
}
