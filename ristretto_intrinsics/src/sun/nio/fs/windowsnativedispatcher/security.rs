use super::helpers::{last_windows_error, read_native_wide};
use crate::sun::nio::fs::common::throw_windows_exception;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::mem::{size_of, size_of_val};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct GuestSecurityDescriptor {
    owner: Option<Vec<u8>>,
    owner_address: i64,
    dacl: Option<Vec<u8>>,
    dacl_address: i64,
}

#[derive(Default)]
struct GuestSecurityDescriptors(Mutex<HashMap<i64, GuestSecurityDescriptor>>);

fn security_descriptors<V: VM + ?Sized>(vm: &V) -> Result<Arc<GuestSecurityDescriptors>> {
    vm.resource_manager()
        .get_or_init(GuestSecurityDescriptors::default)
}

pub(super) enum HostSecurityDescriptor {
    Absolute {
        descriptor: windows_sys::Win32::Security::SECURITY_DESCRIPTOR,
        _owner: Option<Vec<u8>>,
        _dacl: Option<Vec<u8>>,
    },
    Relative(Vec<u8>),
}

impl HostSecurityDescriptor {
    pub(super) fn pointer(&mut self) -> windows_sys::Win32::Security::PSECURITY_DESCRIPTOR {
        match self {
            Self::Absolute { descriptor, .. } => std::ptr::from_mut(descriptor).cast(),
            Self::Relative(descriptor) => descriptor.as_mut_ptr().cast(),
        }
    }
}

pub(super) fn host_security_descriptor<V: VM + ?Sized>(
    vm: &V,
    address: i64,
) -> Result<Option<HostSecurityDescriptor>> {
    if address == 0 {
        return Ok(None);
    }
    let state = security_descriptors(vm)?
        .0
        .lock()
        .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?
        .get(&address)
        .cloned();
    if let Some(mut state) = state {
        let mut descriptor = windows_sys::Win32::Security::SECURITY_DESCRIPTOR {
            Revision: 1,
            ..Default::default()
        };
        if let Some(owner) = state.owner.as_mut() {
            descriptor.Owner = owner.as_mut_ptr().cast();
        }
        if let Some(dacl) = state.dacl.as_mut() {
            descriptor.Control |= windows_sys::Win32::Security::SE_DACL_PRESENT;
            descriptor.Dacl = dacl.as_mut_ptr().cast();
        }
        return Ok(Some(HostSecurityDescriptor::Absolute {
            descriptor,
            _owner: state.owner,
            _dacl: state.dacl,
        }));
    }
    Ok(Some(HostSecurityDescriptor::Relative(
        read_guest_allocation(vm, address)?,
    )))
}

fn read_guest_sid<V: VM + ?Sized>(vm: &V, address: i64) -> Result<Vec<u8>> {
    if address == 0 {
        return Err(InternalError("null SID address".to_string()));
    }
    let header = vm
        .native_memory()
        .try_read_bytes(address, 8)
        .ok_or_else(|| InternalError("invalid SID address".to_string()))?;
    let sub_authorities = usize::from(
        header
            .get(1)
            .copied()
            .ok_or_else(|| InternalError("truncated SID header".to_string()))?,
    );
    let length = 8usize
        .checked_add(
            sub_authorities
                .checked_mul(4)
                .ok_or_else(|| InternalError("SID sub-authority length overflow".to_string()))?,
        )
        .ok_or_else(|| InternalError("SID length overflow".to_string()))?;
    vm.native_memory()
        .try_read_bytes(address, length)
        .ok_or_else(|| InternalError("truncated SID".to_string()))
}

fn sid_string(sid: &[u8]) -> Result<String> {
    if sid.len() < 8 {
        return Err(InternalError("truncated SID".to_string()));
    }
    let revision = sid
        .first()
        .copied()
        .ok_or_else(|| InternalError("truncated SID revision".to_string()))?;
    let count = usize::from(
        sid.get(1)
            .copied()
            .ok_or_else(|| InternalError("truncated SID count".to_string()))?,
    );
    let authority = sid
        .get(2..8)
        .ok_or_else(|| InternalError("truncated SID authority".to_string()))?
        .iter()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte));
    let mut result = format!("S-{revision}-{authority}");
    for index in 0..count {
        let start = 8 + index * 4;
        let bytes: [u8; 4] = sid
            .get(start..start + 4)
            .and_then(|value| value.try_into().ok())
            .ok_or_else(|| InternalError("truncated SID sub-authority".to_string()))?;
        result.push('-');
        result.push_str(&u32::from_le_bytes(bytes).to_string());
    }
    Ok(result)
}

fn read_guest_allocation<V: VM + ?Sized>(vm: &V, address: i64) -> Result<Vec<u8>> {
    let length = vm
        .native_memory()
        .remaining_len(address)
        .ok_or_else(|| InternalError("invalid native address".to_string()))?;
    vm.native_memory()
        .try_read_bytes(address, length)
        .ok_or_else(|| InternalError("invalid native allocation".to_string()))
}

fn read_guest_acl<V: VM + ?Sized>(vm: &V, address: i64) -> Result<Vec<u8>> {
    let header = vm
        .native_memory()
        .try_read_bytes(address, 8)
        .ok_or_else(|| InternalError("invalid ACL address".to_string()))?;
    let size = usize::from(
        read_u16(&header, 2).ok_or_else(|| InternalError("truncated ACL".to_string()))?,
    );
    if size < 8 {
        return Err(InternalError("invalid ACL size".to_string()));
    }
    vm.native_memory()
        .try_read_bytes(address, size)
        .ok_or_else(|| InternalError("truncated ACL allocation".to_string()))
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.AccessCheck(JJIIIII)Z", Any)]
pub async fn access_check<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let generic_all = parameters.pop_int()?;
    let generic_execute = parameters.pop_int()?;
    let generic_write = parameters.pop_int()?;
    let generic_read = parameters.pop_int()?;
    let access_mask = parameters.pop_int()?;
    let security_info = parameters.pop_long()?;
    let token = parameters.pop_long()?;
    let vm = thread.vm()?;
    let mut descriptor = read_guest_allocation(&*vm, security_info)?;
    let mapping = windows_sys::Win32::Security::GENERIC_MAPPING {
        GenericRead: generic_read.cast_unsigned(),
        GenericWrite: generic_write.cast_unsigned(),
        GenericExecute: generic_execute.cast_unsigned(),
        GenericAll: generic_all.cast_unsigned(),
    };
    let mut desired = access_mask.cast_unsigned();
    let mut privilege_buffer = vec![0u8; 1024];
    let mut privilege_length = u32::try_from(privilege_buffer.len()).unwrap_or(0);
    let mut granted = 0u32;
    let mut access_status = 0i32;
    #[expect(unsafe_code)]
    // SAFETY: `desired` and `mapping` point to valid, initialized local values.
    unsafe {
        windows_sys::Win32::Security::MapGenericMask(&raw mut desired, &raw const mapping);
    }
    #[expect(unsafe_code)]
    // SAFETY: `descriptor`, `mapping`, `privilege_buffer` (of `privilege_length` bytes), and all
    // output pointers are valid; Win32 validates `token` and the security descriptor.
    let ok = unsafe {
        windows_sys::Win32::Security::AccessCheck(
            descriptor.as_mut_ptr().cast(),
            token as usize as windows_sys::Win32::Foundation::HANDLE,
            desired,
            &raw const mapping,
            privilege_buffer.as_mut_ptr().cast(),
            &raw mut privilege_length,
            &raw mut granted,
            &raw mut access_status,
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(Some(Value::Int(i32::from(access_status != 0))))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.AddAccessAllowedAceEx(JIIJ)V", Any)]
pub async fn add_access_allowed_ace_ex<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let sid_address = parameters.pop_long()?;
    let mask = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let acl_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let sid = read_guest_sid(&*vm, sid_address)?;
    let mut acl = read_guest_acl(&*vm, acl_address)?;
    #[expect(unsafe_code)]
    // SAFETY: `acl` and `sid` point to owned byte buffers; Win32 validates the ACL header and size.
    let ok = unsafe {
        windows_sys::Win32::Security::AddAccessAllowedAceEx(
            acl.as_mut_ptr().cast(),
            windows_sys::Win32::Security::ACL_REVISION,
            flags.cast_unsigned(),
            mask.cast_unsigned(),
            sid.as_ptr().cast_mut().cast(),
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    if !vm.native_memory().try_write_bytes(acl_address, &acl) {
        return Err(InternalError(
            "AddAccessAllowedAceEx: invalid ACL address".to_string(),
        ));
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.AddAccessDeniedAceEx(JIIJ)V", Any)]
pub async fn add_access_denied_ace_ex<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let sid_address = parameters.pop_long()?;
    let mask = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let acl_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let sid = read_guest_sid(&*vm, sid_address)?;
    let mut acl = read_guest_acl(&*vm, acl_address)?;
    #[expect(unsafe_code)]
    // SAFETY: `acl` and `sid` point to owned byte buffers; Win32 validates the ACL header and size.
    let ok = unsafe {
        windows_sys::Win32::Security::AddAccessDeniedAceEx(
            acl.as_mut_ptr().cast(),
            windows_sys::Win32::Security::ACL_REVISION,
            flags.cast_unsigned(),
            mask.cast_unsigned(),
            sid.as_ptr().cast_mut().cast(),
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    if !vm.native_memory().try_write_bytes(acl_address, &acl) {
        return Err(InternalError(
            "AddAccessDeniedAceEx: invalid ACL address".to_string(),
        ));
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.AdjustTokenPrivileges(JJI)V", Any)]
pub async fn adjust_token_privileges<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attributes = parameters.pop_int()?;
    let luid_address = parameters.pop_long()?;
    let token = parameters.pop_long()?;
    let vm = thread.vm()?;
    let luid = vm
        .native_memory()
        .read_i64(luid_address)
        .ok_or_else(|| InternalError("AdjustTokenPrivileges: invalid LUID address".to_string()))?;
    use windows_sys::Win32::Foundation::{HANDLE, LUID};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, TOKEN_PRIVILEGES,
    };
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: LUID {
                LowPart: luid.cast_unsigned() as u32,
                HighPart: (luid >> 32) as i32,
            },
            Attributes: attributes.cast_unsigned(),
        }],
    };
    #[expect(unsafe_code)]
    // SAFETY: `privileges` points to a valid `TOKEN_PRIVILEGES` struct, output pointers are null,
    // and Win32 validates `token`.
    let ok = unsafe {
        windows_sys::Win32::Foundation::SetLastError(0);
        AdjustTokenPrivileges(
            token as usize as HANDLE,
            0,
            &raw const privileges,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    let error = last_windows_error();
    if ok == 0 || error == 1300
    /* ERROR_NOT_ALL_ASSIGNED */
    {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.ConvertSidToStringSid(J)Ljava/lang/String;",
    Any
)]
pub async fn convert_sid_to_string_sid<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let sid = read_guest_sid(&*vm, address)?;
    let value = thread.intern_string(&sid_string(&sid)?).await?;
    Ok(Some(value))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.ConvertStringSidToSid0(J)J", Any)]
pub async fn convert_string_sid_to_sid0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let sid_string = read_native_wide(&thread, address, "ConvertStringSidToSid0")?;
    let (error, sid) = {
        let mut native_sid = std::ptr::null_mut();
        #[expect(unsafe_code)]
        // SAFETY: `sid_string` is NUL-terminated UTF-16 and `native_sid` is a valid out-pointer.
        let ok = unsafe {
            windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW(
                sid_string.as_ptr(),
                &raw mut native_sid,
            )
        };
        if ok == 0 {
            (last_windows_error(), Vec::new())
        } else {
            #[expect(unsafe_code)]
            // SAFETY: `ConvertStringSidToSidW` succeeded, so `native_sid` is a valid Win32 SID.
            let length = unsafe { windows_sys::Win32::Security::GetLengthSid(native_sid) };
            #[expect(unsafe_code)]
            // SAFETY: `native_sid` is valid for `length` readable bytes per `GetLengthSid`.
            let sid = unsafe {
                std::slice::from_raw_parts(native_sid.cast::<u8>(), length as usize).to_vec()
            };
            #[expect(unsafe_code)]
            // SAFETY: `native_sid` was allocated by `ConvertStringSidToSidW` and is freed once.
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(native_sid.cast());
            }
            (0, sid)
        }
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    let vm = thread.vm()?;
    let guest_address = vm.native_memory().allocate(sid.len()).ok_or_else(|| {
        ristretto_types::JavaError::OutOfMemoryError(format!(
            "Unable to allocate {} bytes",
            sid.len()
        ))
    })?;
    if !vm.native_memory().try_write_bytes(guest_address, &sid) {
        vm.native_memory().free(guest_address);
        return Err(InternalError(
            "ConvertStringSidToSid0: allocation failed".to_string(),
        ));
    }
    Ok(Some(Value::Long(guest_address)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.DuplicateTokenEx(JI)J", Any)]
pub async fn duplicate_token_ex<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let desired_access = parameters.pop_int()?;
    let token = parameters.pop_long()?;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TokenImpersonation,
    };
    let (result, error) = {
        let mut result: HANDLE = std::ptr::null_mut();
        #[expect(unsafe_code)]
        // SAFETY: `result` is a valid out-pointer and Win32 validates `token`.
        let ok = unsafe {
            DuplicateTokenEx(
                token as usize as HANDLE,
                desired_access.cast_unsigned(),
                std::ptr::null(),
                SecurityImpersonation,
                TokenImpersonation,
                &raw mut result,
            )
        };
        let error = if ok == 0 { last_windows_error() } else { 0 };
        (result as usize, error)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(Some(Value::Long(result as i64)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetAce(JI)J", Any)]
pub async fn get_ace<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ace_index = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let mut acl = read_guest_acl(&*vm, address)?;
    let (error, offset) = {
        let mut ace = std::ptr::null_mut();
        #[expect(unsafe_code)]
        // SAFETY: `acl` is an owned buffer validated by `GetAce`, and `ace` is a valid out-pointer.
        let ok = unsafe {
            windows_sys::Win32::Security::GetAce(
                acl.as_mut_ptr().cast(),
                ace_index.cast_unsigned(),
                &raw mut ace,
            )
        };
        let error = if ok == 0 { last_windows_error() } else { 0 };
        let offset = (ace as usize).checked_sub(acl.as_ptr() as usize);
        (error, offset)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    let offset = offset.ok_or_else(|| InternalError("GetAce: invalid ACE pointer".to_string()))?;
    let guest_address = address
        .checked_add(
            i64::try_from(offset)
                .map_err(|_| InternalError("GetAce: ACE offset overflow".to_string()))?,
        )
        .ok_or_else(|| InternalError("GetAce: address overflow".to_string()))?;
    Ok(Some(Value::Long(guest_address)))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetAclInformation0(JLsun/nio/fs/WindowsNativeDispatcher$AclInformation;)V",
    Any
)]
pub async fn get_acl_information0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("GetAclInformation0: null obj".to_string()))?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let acl = read_guest_acl(&*vm, address)?;
    let mut information = windows_sys::Win32::Security::ACL_SIZE_INFORMATION::default();
    #[expect(unsafe_code)]
    // SAFETY: `acl` is an owned buffer and `information` is a writable `ACL_SIZE_INFORMATION`
    // matching `AclSizeInformation`.
    let ok = unsafe {
        windows_sys::Win32::Security::GetAclInformation(
            acl.as_ptr().cast(),
            (&raw mut information).cast(),
            u32::try_from(size_of_val(&information)).unwrap_or(0),
            windows_sys::Win32::Security::AclSizeInformation,
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    let mut guard = obj_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(obj) = &mut guard else {
        return Err(InternalError(
            "GetAclInformation0: not an object".to_string(),
        ));
    };
    obj.set_value(
        "aceCount",
        Value::Int(i32::try_from(information.AceCount).unwrap_or(i32::MAX)),
    )?;
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetCurrentProcess()J", Any)]
pub fn get_current_process<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Win32 returns a pseudo-handle (-1) for the current process.
    #[expect(unsafe_code)]
    // SAFETY: `GetCurrentProcess` takes no parameters and returns a pseudo-handle.
    let handle = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
    Ok(Some(Value::Long(handle as usize as i64)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetCurrentThread()J", Any)]
pub fn get_current_thread<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Win32 returns a pseudo-handle (-2) for the current thread.
    #[expect(unsafe_code)]
    // SAFETY: `GetCurrentThread` takes no parameters and returns a pseudo-handle.
    let handle = unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() };
    Ok(Some(Value::Long(handle as usize as i64)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetFileSecurity0(JIJI)I", Any)]
pub async fn get_file_security0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let n_length = parameters.pop_int()?;
    let desc_address = parameters.pop_long()?;
    let requested_information = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "GetFileSecurity0")?;
    let buffer_length = usize::try_from(n_length.max(0)).unwrap_or(0);
    let mut descriptor = vec![0u8; buffer_length];
    let mut required = 0u32;
    let descriptor_pointer = if descriptor.is_empty() {
        std::ptr::null_mut()
    } else {
        descriptor.as_mut_ptr().cast()
    };
    #[expect(unsafe_code)]
    // SAFETY: `path` is NUL-terminated UTF-16, `descriptor_pointer` is null or points to
    // `buffer_length` writable bytes, and `required` is a valid out-pointer.
    let ok = unsafe {
        windows_sys::Win32::Security::GetFileSecurityW(
            path.as_ptr(),
            requested_information.cast_unsigned(),
            descriptor_pointer,
            u32::try_from(buffer_length).unwrap_or(u32::MAX),
            &raw mut required,
        )
    };
    if ok == 0 {
        let error = last_windows_error();
        if error != 122
        /* ERROR_INSUFFICIENT_BUFFER */
        {
            return Err(throw_windows_exception(&thread, error).await);
        }
        return Ok(Some(Value::Int(
            i32::try_from(required).unwrap_or(i32::MAX),
        )));
    }
    let bytes_written = usize::try_from(required)
        .unwrap_or(buffer_length)
        .min(buffer_length);
    let written_descriptor = descriptor
        .get(..bytes_written)
        .ok_or_else(|| InternalError("GetFileSecurity0: invalid result length".to_string()))?;
    if bytes_written != 0
        && !thread
            .vm()?
            .native_memory()
            .try_write_bytes(desc_address, written_descriptor)
    {
        return Err(InternalError(
            "GetFileSecurity0: invalid descriptor address".to_string(),
        ));
    }
    Ok(Some(Value::Int(n_length)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetLengthSid(J)I", Any)]
pub fn get_length_sid<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let length = read_guest_sid(&*thread.vm()?, address)?.len();
    Ok(Some(Value::Int(i32::try_from(length).unwrap_or(i32::MAX))))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetSecurityDescriptorDacl(J)J",
    Any
)]
pub fn get_security_descriptor_dacl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let descriptor = security_descriptors(&*vm)?
        .0
        .lock()
        .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?
        .get(&address)
        .cloned();
    if let Some(descriptor) = descriptor {
        return Ok(Some(Value::Long(descriptor.dacl_address)));
    }
    let descriptor = vm
        .native_memory()
        .try_read_bytes(address, 20)
        .ok_or_else(|| {
            InternalError("GetSecurityDescriptorDacl: invalid descriptor".to_string())
        })?;
    let control = read_u16(&descriptor, 2).unwrap_or(0);
    if control & windows_sys::Win32::Security::SE_DACL_PRESENT == 0 {
        return Ok(Some(Value::Long(0)));
    }
    let offset = i64::from(read_u32(&descriptor, 16).unwrap_or(0));
    let dacl = if offset == 0 {
        0
    } else {
        address.saturating_add(offset)
    };
    Ok(Some(Value::Long(dacl)))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetSecurityDescriptorOwner(J)J",
    Any
)]
pub fn get_security_descriptor_owner<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let descriptor = security_descriptors(&*vm)?
        .0
        .lock()
        .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?
        .get(&address)
        .cloned();
    if let Some(descriptor) = descriptor {
        return Ok(Some(Value::Long(descriptor.owner_address)));
    }
    let descriptor = vm
        .native_memory()
        .try_read_bytes(address, 20)
        .ok_or_else(|| {
            InternalError("GetSecurityDescriptorOwner: invalid descriptor".to_string())
        })?;
    let offset = i64::from(read_u32(&descriptor, 4).unwrap_or(0));
    let owner = if offset == 0 {
        0
    } else {
        address.saturating_add(offset)
    };
    Ok(Some(Value::Long(owner)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetTokenInformation(JIJI)I", Any)]
pub async fn get_token_information<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let token_info_length = parameters.pop_int()?;
    let token_info = parameters.pop_long()?;
    let token_info_class = parameters.pop_int()?;
    let token = parameters.pop_long()?;
    let length = usize::try_from(token_info_length.max(0)).unwrap_or(0);
    let mut buffer = vec![0u8; length];
    let mut required = 0u32;
    let pointer = if buffer.is_empty() {
        std::ptr::null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    #[expect(unsafe_code)]
    // SAFETY: `pointer` is null or points to `length` writable bytes, `required` is a valid
    // out-pointer, and Win32 validates `token`.
    let ok = unsafe {
        windows_sys::Win32::Security::GetTokenInformation(
            token as usize as windows_sys::Win32::Foundation::HANDLE,
            token_info_class,
            pointer,
            u32::try_from(length).unwrap_or(u32::MAX),
            &raw mut required,
        )
    };
    if ok == 0 {
        let error = last_windows_error();
        if error != 122
        /* ERROR_INSUFFICIENT_BUFFER */
        {
            return Err(throw_windows_exception(&thread, error).await);
        }
        return Ok(Some(Value::Int(
            i32::try_from(required).unwrap_or(i32::MAX),
        )));
    }

    // TOKEN_USER begins with SID_AND_ATTRIBUTES. Convert its embedded host pointer into
    // the equivalent guest address before exposing the buffer to Java Unsafe.
    if token_info_class == windows_sys::Win32::Security::TokenUser && length >= size_of::<usize>() {
        let pointer_bytes = buffer
            .get(..size_of::<usize>())
            .ok_or_else(|| InternalError("GetTokenInformation: invalid TOKEN_USER".to_string()))?;
        let host_pointer =
            usize::from_ne_bytes(pointer_bytes.try_into().map_err(|_| {
                InternalError("GetTokenInformation: invalid TOKEN_USER".to_string())
            })?);
        let host_base = buffer.as_ptr() as usize;
        let offset = host_pointer.checked_sub(host_base).ok_or_else(|| {
            InternalError("GetTokenInformation: SID pointer outside result".to_string())
        })?;
        let guest_pointer = token_info
            .checked_add(i64::try_from(offset).map_err(|_| {
                InternalError("GetTokenInformation: SID offset overflow".to_string())
            })?)
            .ok_or_else(|| InternalError("GetTokenInformation: address overflow".to_string()))?;
        let output_pointer = buffer.get_mut(..size_of::<usize>()).ok_or_else(|| {
            InternalError("GetTokenInformation: truncated TOKEN_USER".to_string())
        })?;
        output_pointer.copy_from_slice(&(guest_pointer as usize).to_ne_bytes());
    }
    let written = usize::try_from(required).unwrap_or(length).min(length);
    let written_buffer = buffer
        .get(..written)
        .ok_or_else(|| InternalError("GetTokenInformation: invalid result length".to_string()))?;
    if written != 0
        && !thread
            .vm()?
            .native_memory()
            .try_write_bytes(token_info, written_buffer)
    {
        return Err(InternalError(
            "GetTokenInformation: invalid output address".to_string(),
        ));
    }
    Ok(Some(Value::Int(token_info_length)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.InitializeAcl(JI)V", Any)]
pub async fn initialize_acl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let length = usize::try_from(size)
        .map_err(|_| InternalError("InitializeAcl: negative ACL size".to_string()))?;
    let mut acl = vec![0u8; length];
    #[expect(unsafe_code)]
    // SAFETY: `acl` is an owned writable buffer whose byte length is passed to `InitializeAcl`.
    let ok = unsafe {
        windows_sys::Win32::Security::InitializeAcl(
            acl.as_mut_ptr().cast(),
            u32::try_from(length).unwrap_or(u32::MAX),
            windows_sys::Win32::Security::ACL_REVISION,
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    if !thread.vm()?.native_memory().try_write_bytes(address, &acl) {
        return Err(InternalError(
            "InitializeAcl: invalid ACL address".to_string(),
        ));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.InitializeSecurityDescriptor(J)V",
    Any
)]
pub fn initialize_security_descriptor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let descriptor = [1u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    if !vm.native_memory().try_write_bytes(address, &descriptor) {
        return Err(InternalError(
            "InitializeSecurityDescriptor: invalid descriptor address".to_string(),
        ));
    }
    security_descriptors(&*vm)?
        .0
        .lock()
        .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?
        .insert(address, GuestSecurityDescriptor::default());
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.LocalFree(J)V", Any)]
pub fn local_free<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    if address != 0 {
        let vm = thread.vm()?;
        vm.native_memory().free(address);
        security_descriptors(&*vm)?
            .0
            .lock()
            .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?
            .remove(&address);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.LookupAccountName0(JJI)I", Any)]
pub async fn lookup_account_name0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cb_sid = parameters.pop_int()?;
    let sid_address = parameters.pop_long()?;
    let name_address = parameters.pop_long()?;
    let name = read_native_wide(&thread, name_address, "LookupAccountName0")?;
    let mut required_sid = 0u32;
    let mut required_domain = 0u32;
    let mut sid_use = 0i32;
    #[expect(unsafe_code)]
    // SAFETY: `name` is NUL-terminated UTF-16; null output buffers with valid length out-pointers
    // query the required buffer sizes.
    unsafe {
        windows_sys::Win32::Security::LookupAccountNameW(
            std::ptr::null(),
            name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut required_sid,
            std::ptr::null_mut(),
            &raw mut required_domain,
            &raw mut sid_use,
        );
    }
    let query_error = last_windows_error();
    if required_sid == 0 && query_error != 122
    /* ERROR_INSUFFICIENT_BUFFER */
    {
        return Err(throw_windows_exception(&thread, query_error).await);
    }
    if cb_sid <= 0 || sid_address == 0 {
        return Ok(Some(Value::Int(required_sid.cast_signed())));
    }
    let mut sid = vec![0u8; usize::try_from(cb_sid).unwrap_or(0)];
    let mut sid_size = u32::try_from(sid.len()).unwrap_or(0);
    let mut domain = vec![0u16; usize::try_from(required_domain).unwrap_or(0)];
    let mut domain_size = required_domain;
    #[expect(unsafe_code)]
    // SAFETY: `name` is NUL-terminated UTF-16, `sid` and `domain` are writable buffers with
    // matching lengths, and out-parameters point to valid locals.
    let ok = unsafe {
        windows_sys::Win32::Security::LookupAccountNameW(
            std::ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &raw mut sid_size,
            domain.as_mut_ptr(),
            &raw mut domain_size,
            &raw mut sid_use,
        )
    };
    if ok == 0 {
        let error = last_windows_error();
        if error == 122 {
            return Ok(Some(Value::Int(sid_size.cast_signed())));
        }
        return Err(throw_windows_exception(&thread, error).await);
    }
    sid.truncate(usize::try_from(sid_size).unwrap_or(0));
    if !thread
        .vm()?
        .native_memory()
        .try_write_bytes(sid_address, &sid)
    {
        return Err(throw_windows_exception(&thread, 998).await);
    }
    Ok(Some(Value::Int(sid_size.cast_signed())))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.LookupAccountSid0(JLsun/nio/fs/WindowsNativeDispatcher$Account;)V",
    Any
)]
pub async fn lookup_account_sid0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("LookupAccountSid0: null obj".to_string()))?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let mut sid = read_guest_sid(&*vm, address)?;
    let mut name_length = 0u32;
    let mut domain_length = 0u32;
    let mut sid_use = 0i32;
    #[expect(unsafe_code)]
    // SAFETY: `sid` is an owned buffer; null output buffers with valid length out-pointers query
    // the required buffer sizes.
    unsafe {
        windows_sys::Win32::Security::LookupAccountSidW(
            std::ptr::null(),
            sid.as_mut_ptr().cast(),
            std::ptr::null_mut(),
            &raw mut name_length,
            std::ptr::null_mut(),
            &raw mut domain_length,
            &raw mut sid_use,
        );
    }
    let error = last_windows_error();
    if error != 122 || name_length == 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    let mut name = vec![0u16; name_length as usize];
    let mut domain = vec![0u16; domain_length as usize];
    #[expect(unsafe_code)]
    // SAFETY: `sid` is valid, `name` and `domain` are allocated with the queried lengths, and
    // out-parameters point to valid locals.
    let ok = unsafe {
        windows_sys::Win32::Security::LookupAccountSidW(
            std::ptr::null(),
            sid.as_mut_ptr().cast(),
            name.as_mut_ptr(),
            &raw mut name_length,
            domain.as_mut_ptr(),
            &raw mut domain_length,
            &raw mut sid_use,
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    name.truncate(name_length as usize);
    domain.truncate(domain_length as usize);
    let name = String::from_utf16_lossy(&name)
        .to_object(thread.as_ref())
        .await?;
    let domain = String::from_utf16_lossy(&domain)
        .to_object(thread.as_ref())
        .await?;
    let mut guard = obj_gc.as_reference_mut()?;
    if let FlatReferenceMut::Object(obj) = &mut guard {
        obj.set_value("domain", domain)?;
        obj.set_value("name", name)?;
        obj.set_value("use", Value::Int(sid_use))?;
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.LookupPrivilegeValue0(J)J", Any)]
pub async fn lookup_privilege_value0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_address = parameters.pop_long()?;
    let name = read_native_wide(&thread, name_address, "LookupPrivilegeValue0")?;
    let mut luid = windows_sys::Win32::Foundation::LUID::default();
    #[expect(unsafe_code)]
    // SAFETY: `name` is NUL-terminated UTF-16 and `luid` is a valid out-pointer.
    let ok = unsafe {
        windows_sys::Win32::Security::LookupPrivilegeValueW(
            std::ptr::null(),
            name.as_ptr(),
            &raw mut luid,
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    let value = (i64::from(luid.HighPart) << 32) | i64::from(luid.LowPart);
    let vm = thread.vm()?;
    let address = vm.native_memory().allocate(8).ok_or_else(|| {
        ristretto_types::JavaError::OutOfMemoryError("Unable to allocate 8 bytes".to_string())
    })?;
    vm.native_memory().write_i64(address, value);
    Ok(Some(Value::Long(address)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.OpenProcessToken(JI)J", Any)]
pub async fn open_process_token<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let desired_access = parameters.pop_int()?;
    let process = parameters.pop_long()?;
    use windows_sys::Win32::Foundation::HANDLE;
    let (token, error) = {
        let mut token: HANDLE = std::ptr::null_mut();
        #[expect(unsafe_code)]
        // SAFETY: `token` is a valid out-pointer and Win32 validates `process`.
        let ok = unsafe {
            windows_sys::Win32::System::Threading::OpenProcessToken(
                process as usize as HANDLE,
                desired_access.cast_unsigned(),
                &raw mut token,
            )
        };
        let error = if ok == 0 { last_windows_error() } else { 0 };
        (token as usize, error)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(Some(Value::Long(token as i64)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.OpenThreadToken(JIZ)J", Any)]
pub async fn open_thread_token<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let open_as_self = parameters.pop_bool()?;
    let desired_access = parameters.pop_int()?;
    let thread_handle = parameters.pop_long()?;
    use windows_sys::Win32::Foundation::HANDLE;
    let (token, error) = {
        let mut token: HANDLE = std::ptr::null_mut();
        #[expect(unsafe_code)]
        // SAFETY: `token` is a valid out-pointer and Win32 validates `thread_handle`.
        let ok = unsafe {
            windows_sys::Win32::System::Threading::OpenThreadToken(
                thread_handle as usize as HANDLE,
                desired_access.cast_unsigned(),
                open_as_self.into(),
                &raw mut token,
            )
        };
        let error = if ok == 0 { last_windows_error() } else { 0 };
        (token as usize, error)
    };
    if error != 0 {
        if error == 1008
        /* ERROR_NO_TOKEN */
        {
            return Ok(Some(Value::Long(0)));
        }
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(Some(Value::Long(token as i64)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.SetFileSecurity0(JIJ)V", Any)]
pub async fn set_file_security0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let desc_address = parameters.pop_long()?;
    let requested_information = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "SetFileSecurity0")?;
    let vm = thread.vm()?;
    let state = security_descriptors(&*vm)?
        .0
        .lock()
        .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?
        .get(&desc_address)
        .cloned();

    let (ok, error) = (|| -> Result<(i32, i32)> {
        let ok = if let Some(mut state) = state {
            let mut descriptor = windows_sys::Win32::Security::SECURITY_DESCRIPTOR::default();
            #[expect(unsafe_code)]
            // SAFETY: `descriptor` is a writable `SECURITY_DESCRIPTOR` initialized with rev 1.
            let initialized = unsafe {
                windows_sys::Win32::Security::InitializeSecurityDescriptor(
                    (&raw mut descriptor).cast(),
                    1,
                )
            };
            if initialized == 0 {
                return Ok((0, last_windows_error()));
            }
            if let Some(owner) = state.owner.as_mut() {
                #[expect(unsafe_code)]
                // SAFETY: `descriptor` was initialized above and `owner` stays alive until after
                // `SetFileSecurityW`.
                let owner_ok = unsafe {
                    windows_sys::Win32::Security::SetSecurityDescriptorOwner(
                        (&raw mut descriptor).cast(),
                        owner.as_mut_ptr().cast(),
                        0,
                    )
                };
                if owner_ok == 0 {
                    return Ok((0, last_windows_error()));
                }
            }
            if let Some(dacl) = state.dacl.as_mut() {
                #[expect(unsafe_code)]
                // SAFETY: `descriptor` was initialized above and `dacl` stays alive until after
                // `SetFileSecurityW`.
                let dacl_ok = unsafe {
                    windows_sys::Win32::Security::SetSecurityDescriptorDacl(
                        (&raw mut descriptor).cast(),
                        1,
                        dacl.as_mut_ptr().cast(),
                        0,
                    )
                };
                if dacl_ok == 0 {
                    return Ok((0, last_windows_error()));
                }
            }
            #[expect(unsafe_code)]
            // SAFETY: `path` is NUL-terminated UTF-16 and `descriptor` (with its owner/DACL
            // buffers in `state`) remains alive across `SetFileSecurityW`.
            unsafe {
                windows_sys::Win32::Security::SetFileSecurityW(
                    path.as_ptr(),
                    requested_information.cast_unsigned(),
                    (&raw mut descriptor).cast(),
                )
            }
        } else {
            let mut descriptor = read_guest_allocation(&*vm, desc_address)?;
            #[expect(unsafe_code)]
            // SAFETY: `path` is NUL-terminated UTF-16 and `descriptor` is an owned buffer read
            // from guest memory.
            unsafe {
                windows_sys::Win32::Security::SetFileSecurityW(
                    path.as_ptr(),
                    requested_information.cast_unsigned(),
                    descriptor.as_mut_ptr().cast(),
                )
            }
        };
        let error = if ok == 0 { last_windows_error() } else { 0 };
        Ok((ok, error))
    })()?;
    if ok == 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.SetSecurityDescriptorDacl(JJ)V",
    Any
)]
pub fn set_security_descriptor_dacl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let acl_address = parameters.pop_long()?;
    let desc_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let acl = if acl_address == 0 {
        None
    } else {
        Some(read_guest_acl(&*vm, acl_address)?)
    };
    let descriptors = security_descriptors(&*vm)?;
    let mut descriptors = descriptors
        .0
        .lock()
        .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?;
    let descriptor = descriptors.get_mut(&desc_address).ok_or_else(|| {
        InternalError("SetSecurityDescriptorDacl: uninitialized descriptor".to_string())
    })?;
    descriptor.dacl = acl;
    descriptor.dacl_address = acl_address;
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.SetSecurityDescriptorOwner(JJ)V",
    Any
)]
pub fn set_security_descriptor_owner<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let owner_address = parameters.pop_long()?;
    let desc_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let owner = if owner_address == 0 {
        None
    } else {
        Some(read_guest_sid(&*vm, owner_address)?)
    };
    let descriptors = security_descriptors(&*vm)?;
    let mut descriptors = descriptors
        .0
        .lock()
        .map_err(|_| InternalError("poisoned security descriptor map".to_string()))?;
    let descriptor = descriptors.get_mut(&desc_address).ok_or_else(|| {
        InternalError("SetSecurityDescriptorOwner: uninitialized descriptor".to_string())
    })?;
    descriptor.owner = owner;
    descriptor.owner_address = owner_address;
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.SetThreadToken(JJ)V", Any)]
pub async fn set_thread_token<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let token = parameters.pop_long()?;
    let thread_handle = parameters.pop_long()?;
    use windows_sys::Win32::Foundation::HANDLE;
    let error = {
        let thread_handle = thread_handle as usize as HANDLE;
        let thread_pointer = if thread_handle.is_null() {
            std::ptr::null()
        } else {
            &raw const thread_handle
        };
        #[expect(unsafe_code)]
        // SAFETY: `thread_pointer` is null or points to the local `thread_handle` and Win32
        // validates both handles.
        let ok = unsafe {
            windows_sys::Win32::System::Threading::SetThreadToken(
                thread_pointer,
                token as usize as HANDLE,
            )
        };
        if ok == 0 { last_windows_error() } else { 0 }
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(None)
}
