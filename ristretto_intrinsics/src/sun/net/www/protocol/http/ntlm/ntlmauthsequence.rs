#![expect(unsafe_code, reason = "Windows SSPI NTLM authentication intrinsics")]

use parking_lot::Mutex;
use portable_atomic::AtomicI64;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{GcObject, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows_sys::Win32::Foundation::{
    SEC_E_OK, SEC_I_COMPLETE_AND_CONTINUE, SEC_I_COMPLETE_NEEDED, SEC_I_CONTINUE_NEEDED,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    AcquireCredentialsHandleW, CompleteAuthToken, DeleteSecurityContext, FreeContextBuffer,
    FreeCredentialsHandle, InitializeSecurityContextW, QuerySecurityPackageInfoW, SECBUFFER_TOKEN,
    SECBUFFER_VERSION, SECPKG_CRED_OUTBOUND, SECURITY_NATIVE_DREP, SecBuffer, SecBufferDesc,
    SecPkgInfoW,
};
use windows_sys::Win32::Security::Credentials::SecHandle;
use windows_sys::Win32::System::Rpc::{SEC_WINNT_AUTH_IDENTITY_UNICODE, SEC_WINNT_AUTH_IDENTITY_W};

/// Per-VM table owning live SSPI credential and security context handles.
struct NtlmState {
    next_id: AtomicI64,
    creds: Mutex<HashMap<i64, SecHandle>>,
    ctxs: Mutex<HashMap<i64, SecHandle>>,
}

impl std::fmt::Debug for NtlmState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NtlmState")
            .field("next_id", &self.next_id.load(Ordering::Relaxed))
            .field("creds", &self.creds.lock().len())
            .field("ctxs", &self.ctxs.lock().len())
            .finish()
    }
}

impl Default for NtlmState {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(1),
            creds: Mutex::new(HashMap::new()),
            ctxs: Mutex::new(HashMap::new()),
        }
    }
}

impl Drop for NtlmState {
    fn drop(&mut self) {
        let creds = std::mem::take(&mut *self.creds.lock());
        for (_, h) in creds {
            // SAFETY: Releasing SSPI credential handle owned by this VM.
            unsafe {
                let _ = FreeCredentialsHandle(&raw const h);
            }
        }
        let ctxs = std::mem::take(&mut *self.ctxs.lock());
        for (_, h) in ctxs {
            // SAFETY: Deleting SSPI security context owned by this VM.
            unsafe {
                let _ = DeleteSecurityContext(&raw const h);
            }
        }
    }
}

fn ntlm_state<V: VM + ?Sized>(vm: &V) -> Result<Arc<NtlmState>> {
    vm.resource_manager().get_or_init(NtlmState::default)
}

fn encode_utf16_with_nul(s: &str) -> (Vec<u16>, u32) {
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "NTLM credential strings fit in u32"
    )]
    let len = wide.len() as u32;
    wide.push(0);
    (wide, len)
}

fn query_ntlm_max_token() -> usize {
    let pkg_name: Vec<u16> = "NTLM\0".encode_utf16().collect();
    let mut info_ptr: *mut SecPkgInfoW = std::ptr::null_mut();
    // SAFETY: Querying standard Windows NTLM security package metadata.
    let ss = unsafe { QuerySecurityPackageInfoW(pkg_name.as_ptr(), &raw mut info_ptr) };
    if ss == SEC_E_OK && !info_ptr.is_null() {
        // SAFETY: `info_ptr` was populated by `QuerySecurityPackageInfoW`.
        let max_token = unsafe { (*info_ptr).cbMaxToken as usize };
        // SAFETY: Releasing SSPI-allocated `SecPkgInfoW`.
        unsafe {
            let _ = FreeContextBuffer(info_ptr.cast());
        }
        max_token.max(12_288)
    } else {
        12_288
    }
}

fn end_sequence(
    state: &NtlmState,
    crd_id: i64,
    ctx_id: i64,
    this_ref: Option<&GcObject>,
    status_ref: Option<&GcObject>,
) {
    let cred = state.creds.lock().remove(&crd_id);
    if let Some(h) = cred {
        // SAFETY: Releasing credential handle at end of NTLM sequence.
        unsafe {
            let _ = FreeCredentialsHandle(&raw const h);
        }
    }
    let ctx = if ctx_id == 0 {
        None
    } else {
        state.ctxs.lock().remove(&ctx_id)
    };
    if let Some(h) = ctx {
        // SAFETY: Deleting security context handle at end of NTLM sequence.
        unsafe {
            let _ = DeleteSecurityContext(&raw const h);
        }
    }
    if let Some(this_obj) = this_ref
        && let Ok(mut view) = this_obj.as_object_view()
    {
        let _ = view.set_value("ctxHandle", Value::Long(0));
    }
    if let Some(status_obj) = status_ref
        && let Ok(mut view) = status_obj.as_object_view()
    {
        let _ = view.set_value("sequenceComplete", Value::from(true));
    }
}

#[intrinsic_method(
    "sun/net/www/protocol/http/ntlm/NTLMAuthSequence.getCredentialsHandle(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)J",
    Any
)]
pub fn get_credentials_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let password_ref = parameters.pop_reference()?;
    let domain_ref = parameters.pop_reference()?;
    let user_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // receiver `this`

    let user = user_ref
        .as_ref()
        .map(|o| o.as_object_view()?.as_string())
        .transpose()?;
    let domain = domain_ref
        .as_ref()
        .map(|o| o.as_object_view()?.as_string())
        .transpose()?;
    let password = password_ref
        .as_ref()
        .map(|o| o.as_object_view()?.as_string())
        .transpose()?;

    let user_w = user.as_deref().map(encode_utf16_with_nul);
    let domain_w = domain.as_deref().map(encode_utf16_with_nul);
    let pass_w = password.as_deref().map(encode_utf16_with_nul);

    let auth_identity = (user_w.is_some() || domain_w.is_some() || pass_w.is_some()).then(|| {
        SEC_WINNT_AUTH_IDENTITY_W {
            User: user_w
                .as_ref()
                .map_or(std::ptr::null_mut(), |(v, _)| v.as_ptr().cast_mut()),
            UserLength: user_w.as_ref().map_or(0, |(_, len)| *len),
            Domain: domain_w
                .as_ref()
                .map_or(std::ptr::null_mut(), |(v, _)| v.as_ptr().cast_mut()),
            DomainLength: domain_w.as_ref().map_or(0, |(_, len)| *len),
            Password: pass_w
                .as_ref()
                .map_or(std::ptr::null_mut(), |(v, _)| v.as_ptr().cast_mut()),
            PasswordLength: pass_w.as_ref().map_or(0, |(_, len)| *len),
            Flags: SEC_WINNT_AUTH_IDENTITY_UNICODE,
        }
    });

    let pkg_name: Vec<u16> = "NTLM\0".encode_utf16().collect();
    let p_auth_data = auth_identity
        .as_ref()
        .map_or(std::ptr::null(), |id| std::ptr::from_ref(id).cast());
    // SAFETY: All-zeros is a valid initial representation for Win32 POD `SecHandle`.
    let mut cred_handle: SecHandle = unsafe { std::mem::zeroed() };
    let mut expiry: i64 = 0;

    // SAFETY: All pointers remain valid for the duration of `AcquireCredentialsHandleW`.
    let ss = unsafe {
        AcquireCredentialsHandleW(
            std::ptr::null(),
            pkg_name.as_ptr(),
            SECPKG_CRED_OUTBOUND,
            std::ptr::null(),
            p_auth_data,
            None,
            std::ptr::null(),
            &raw mut cred_handle,
            &raw mut expiry,
        )
    };

    if ss != SEC_E_OK {
        return Ok(Some(Value::Long(0)));
    }

    let vm = thread.vm()?;
    let state = ntlm_state(vm.as_ref())?;
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    state.creds.lock().insert(id, cred_handle);
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method(
    "sun/net/www/protocol/http/ntlm/NTLMAuthSequence.getNextToken(J[BLsun/net/www/protocol/http/ntlm/NTLMAuthSequence$Status;)[B",
    Any
)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    reason = "SSPI buffer sizes fit in u32 and NTLM handshake manages multiple SSPI buffers"
)]
pub fn get_next_token<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let status_ref = parameters.pop_reference()?;
    let last_token_ref = parameters.pop_reference()?;
    let crd_handle_id = parameters.pop_long()?;
    let this_ref = parameters.pop_reference().ok().flatten();

    let vm = thread.vm()?;
    let state = ntlm_state(vm.as_ref())?;

    let ctx_id = match this_ref.as_ref() {
        Some(obj) => obj
            .as_object_view()?
            .value("ctxHandle")
            .and_then(|v| v.as_i64())
            .unwrap_or(0),
        None => 0,
    };

    let Some(cred_handle) = state.creds.lock().get(&crd_handle_id).copied() else {
        end_sequence(
            &state,
            crd_handle_id,
            ctx_id,
            this_ref.as_ref(),
            status_ref.as_ref(),
        );
        return Ok(Some(Value::Object(None)));
    };
    let prev_ctx = if ctx_id != 0 {
        state.ctxs.lock().get(&ctx_id).copied()
    } else {
        None
    };

    let max_token = query_ntlm_max_token();
    let mut out_buf = vec![0u8; max_token];
    let mut out_sec_buff = SecBuffer {
        cbBuffer: max_token as u32,
        BufferType: SECBUFFER_TOKEN,
        pvBuffer: out_buf.as_mut_ptr().cast(),
    };
    let mut out_buff_desc = SecBufferDesc {
        ulVersion: SECBUFFER_VERSION,
        cBuffers: 1,
        pBuffers: &raw mut out_sec_buff,
    };

    let mut in_bytes = match last_token_ref.as_ref() {
        Some(obj) => Some(obj.as_bytes()?.to_vec()),
        None => None,
    };
    let mut in_sec_buff = in_bytes.as_mut().map(|bytes| SecBuffer {
        cbBuffer: bytes.len() as u32,
        BufferType: SECBUFFER_TOKEN,
        pvBuffer: bytes.as_mut_ptr().cast(),
    });
    let in_buff_desc = in_sec_buff.as_mut().map(|sb| SecBufferDesc {
        ulVersion: SECBUFFER_VERSION,
        cBuffers: 1,
        pBuffers: std::ptr::from_mut(sb),
    });

    // SAFETY: All-zeros is a valid initial representation for Win32 POD `SecHandle`.
    let mut new_ctx: SecHandle = unsafe { std::mem::zeroed() };
    let mut attrs: u32 = 0;
    let mut expiry: i64 = 0;
    let p_ctx_in = prev_ctx
        .as_ref()
        .map_or(std::ptr::null(), std::ptr::from_ref);
    let p_in_desc = in_buff_desc
        .as_ref()
        .map_or(std::ptr::null(), std::ptr::from_ref);

    // SAFETY: All SSPI descriptor and buffer pointers remain live during the call.
    let ss = unsafe {
        InitializeSecurityContextW(
            &raw const cred_handle,
            p_ctx_in,
            std::ptr::null(),
            0,
            0,
            SECURITY_NATIVE_DREP,
            p_in_desc,
            0,
            &raw mut new_ctx,
            &raw mut out_buff_desc,
            &raw mut attrs,
            &raw mut expiry,
        )
    };

    let active_ctx_id = if ctx_id == 0 {
        let new_id = state.next_id.fetch_add(1, Ordering::Relaxed);
        state.ctxs.lock().insert(new_id, new_ctx);
        if let Some(obj) = this_ref.as_ref()
            && let Ok(mut view) = obj.as_object_view()
        {
            let _ = view.set_value("ctxHandle", Value::Long(new_id));
        }
        new_id
    } else {
        state.ctxs.lock().insert(ctx_id, new_ctx);
        ctx_id
    };

    if ss < 0 {
        end_sequence(
            &state,
            crd_handle_id,
            active_ctx_id,
            this_ref.as_ref(),
            status_ref.as_ref(),
        );
        return Ok(Some(Value::Object(None)));
    }

    if ss == SEC_I_COMPLETE_NEEDED || ss == SEC_I_COMPLETE_AND_CONTINUE {
        // SAFETY: Completing the SSPI auth token on the active security context.
        let complete_ss =
            unsafe { CompleteAuthToken(&raw const new_ctx, &raw const out_buff_desc) };
        if complete_ss < 0 {
            end_sequence(
                &state,
                crd_handle_id,
                active_ctx_id,
                this_ref.as_ref(),
                status_ref.as_ref(),
            );
            return Ok(Some(Value::Object(None)));
        }
    }

    let complete =
        in_bytes.is_some() || (ss != SEC_I_CONTINUE_NEEDED && ss != SEC_I_COMPLETE_AND_CONTINUE);
    if complete {
        end_sequence(
            &state,
            crd_handle_id,
            active_ctx_id,
            this_ref.as_ref(),
            status_ref.as_ref(),
        );
    }

    let token_len = (out_sec_buff.cbBuffer as usize).min(out_buf.len());
    if token_len == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let signed: Vec<i8> = out_buf
        .get(..token_len)
        .unwrap_or(&[])
        .iter()
        .map(|&b| b.cast_signed())
        .collect();
    Ok(Some(Value::try_new_object(
        vm.garbage_collector(),
        Reference::from(signed),
    )?))
}

#[intrinsic_method(
    "sun/net/www/protocol/http/ntlm/NTLMAuthSequence.initFirst(Ljava/lang/Class;)V",
    Any
)]
pub fn init_first<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _status_clazz = parameters.pop_reference()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_ntlm_auth_sequence_init_and_acquire() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            init_first(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Object(None)])
            )?,
            None
        );
        let handle = get_credentials_handle(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?
        .expect("handle")
        .as_i64()?;
        // SSPI default-user acquire typically succeeds with handle > 0 on Windows.
        if handle > 0 {
            let token = get_next_token(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(handle),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?;
            assert!(token.is_some());
        }
        Ok(())
    }
}
