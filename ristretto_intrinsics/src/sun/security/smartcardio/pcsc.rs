#[cfg(target_family = "wasm")]
use crate::sun::security::smartcardio::backend::SCARD_E_NO_SERVICE;
use crate::sun::security::smartcardio::backend::pcsc_exception;
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::smartcardio::backend::{
    PcscContext, PcscHandle, PcscState, SCARD_E_UNKNOWN_READER,
};
use ristretto_classfile::VersionSpecification::Any;
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::Reference;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
#[cfg(not(target_family = "wasm"))]
use ristretto_types::JavaObject;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::VM;
use ristretto_types::{Parameters, Result, Thread};
#[cfg(not(target_family = "wasm"))]
use std::ffi::CString;
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
fn context_from_jlong(value: i64) -> PcscContext {
    #[cfg(target_family = "windows")]
    {
        PcscContext::try_from(value.cast_unsigned()).unwrap_or(0)
    }
    #[cfg(not(target_family = "windows"))]
    {
        PcscContext::try_from(value).unwrap_or(0)
    }
}

#[cfg(not(target_family = "wasm"))]
fn handle_from_jlong(value: i64) -> PcscHandle {
    #[cfg(target_family = "windows")]
    {
        PcscHandle::try_from(value.cast_unsigned()).unwrap_or(0)
    }
    #[cfg(not(target_family = "windows"))]
    {
        PcscHandle::try_from(value).unwrap_or(0)
    }
}

#[cfg(not(target_family = "wasm"))]
fn context_to_jlong(value: PcscContext) -> i64 {
    #[cfg(target_family = "windows")]
    {
        u64::try_from(value).unwrap_or(0).cast_signed()
    }
    #[cfg(target_os = "macos")]
    {
        i64::from(value)
    }
    #[cfg(all(target_family = "unix", not(target_os = "macos")))]
    {
        #[cfg(target_pointer_width = "64")]
        {
            value
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            i64::from(value)
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn handle_to_jlong(value: PcscHandle) -> i64 {
    #[cfg(target_family = "windows")]
    {
        u64::try_from(value).unwrap_or(0).cast_signed()
    }
    #[cfg(target_os = "macos")]
    {
        i64::from(value)
    }
    #[cfg(all(target_family = "unix", not(target_os = "macos")))]
    {
        #[cfg(target_pointer_width = "64")]
        {
            value
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            i64::from(value)
        }
    }
}

#[intrinsic_method("sun/security/smartcardio/PCSC.SCardBeginTransaction(J)V", Any)]
pub async fn s_card_begin_transaction<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let card_id = parameters.pop_long()?;
    #[cfg(target_family = "wasm")]
    {
        let _ = card_id;
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        let handle = handle_from_jlong(card_id);
        let res = tokio::task::spawn_blocking(move || lib.begin_transaction(handle))
            .await
            .map_err(|e| InternalError(format!("SCardBeginTransaction join error: {e}")))?;
        match res {
            Ok(()) => Ok(None),
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method(
    "sun/security/smartcardio/PCSC.SCardConnect(JLjava/lang/String;II)J",
    Any
)]
pub async fn s_card_connect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let preferred_protocols = parameters.pop_int()?;
    let share_mode = parameters.pop_int()?;
    let Some(reader_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("readerName is null".to_string())).into());
    };
    let context_id = parameters.pop_long()?;

    #[cfg(target_family = "wasm")]
    {
        let _ = (preferred_protocols, share_mode, reader_ref, context_id);
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let reader_name = Value::Object(Some(reader_ref)).as_string()?;
        let Ok(c_reader) = CString::new(reader_name) else {
            return Err(pcsc_exception(&*thread, SCARD_E_UNKNOWN_READER).await);
        };
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        let ctx = context_from_jlong(context_id);
        let res = tokio::task::spawn_blocking(move || {
            lib.connect(ctx, &c_reader, share_mode, preferred_protocols)
        })
        .await
        .map_err(|e| InternalError(format!("SCardConnect join error: {e}")))?;
        match res {
            Ok(handle) => Ok(Some(Value::Long(handle_to_jlong(handle)))),
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method("sun/security/smartcardio/PCSC.SCardControl(JI[B)[B", Any)]
pub async fn s_card_control<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(send_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("sendBuffer is null".to_string())).into());
    };
    let control_code = parameters.pop_int()?;
    let card_id = parameters.pop_long()?;

    #[cfg(target_family = "wasm")]
    {
        let _ = (send_ref, control_code, card_id);
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let send_bytes: Vec<u8> = Value::Object(Some(send_ref))
            .as_byte_vec_ref()?
            .iter()
            .map(|&b| b.cast_unsigned())
            .collect();
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        let handle = handle_from_jlong(card_id);
        let res =
            tokio::task::spawn_blocking(move || lib.control(handle, control_code, &send_bytes))
                .await
                .map_err(|e| InternalError(format!("SCardControl join error: {e}")))?;
        match res {
            Ok(recv) => {
                let signed: Vec<i8> = recv.into_iter().map(u8::cast_signed).collect();
                let arr =
                    Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed))
                        .await?;
                Ok(Some(arr))
            }
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method("sun/security/smartcardio/PCSC.SCardDisconnect(JI)V", Any)]
pub async fn s_card_disconnect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let disposition = parameters.pop_int()?;
    let card_id = parameters.pop_long()?;
    #[cfg(target_family = "wasm")]
    {
        let _ = (disposition, card_id);
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        match lib.disconnect(handle_from_jlong(card_id), disposition) {
            Ok(()) => Ok(None),
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method("sun/security/smartcardio/PCSC.SCardEndTransaction(JI)V", Any)]
pub async fn s_card_end_transaction<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let disposition = parameters.pop_int()?;
    let card_id = parameters.pop_long()?;
    #[cfg(target_family = "wasm")]
    {
        let _ = (disposition, card_id);
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        match lib.end_transaction(handle_from_jlong(card_id), disposition) {
            Ok(()) => Ok(None),
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method("sun/security/smartcardio/PCSC.SCardEstablishContext(I)J", Any)]
pub async fn s_card_establish_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let scope = parameters.pop_int()?;
    #[cfg(target_family = "wasm")]
    {
        let _ = scope;
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        match lib.establish_context(scope) {
            Ok(ctx) => {
                state.track_context(ctx);
                Ok(Some(Value::Long(context_to_jlong(ctx))))
            }
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method(
    "sun/security/smartcardio/PCSC.SCardGetStatusChange(JJ[I[Ljava/lang/String;)[I",
    Any
)]
pub async fn s_card_get_status_change<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reader_names_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("readerNames is null".to_string())).into());
    };
    let Some(current_state_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("currentState is null".to_string())).into());
    };
    let timeout = parameters.pop_long()?;
    let context_id = parameters.pop_long()?;

    #[cfg(target_family = "wasm")]
    {
        let _ = (reader_names_ref, current_state_ref, timeout, context_id);
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let (_cls, name_vals) = Value::Object(Some(reader_names_ref)).as_class_vec_ref()?;
        let current_states = Value::Object(Some(current_state_ref))
            .as_int_vec_ref()?
            .to_vec();
        if current_states.len() < name_vals.len() {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(current_states.len()).unwrap_or(i32::MAX),
                length: current_states.len(),
            }
            .into());
        }
        let vm = thread.vm()?;
        if name_vals.is_empty() {
            let empty = Value::try_new_object_async(
                vm.garbage_collector(),
                Reference::from(Vec::<i32>::new()),
            )
            .await?;
            return Ok(Some(empty));
        }

        let mut c_names = Vec::with_capacity(name_vals.len());
        for elem in &name_vals {
            if elem.is_null() {
                return Err(
                    NullPointerException(Some("readerName element is null".to_string())).into(),
                );
            }
            let s = elem.as_string()?;
            let Ok(cstr) = CString::new(s) else {
                return Err(pcsc_exception(&*thread, SCARD_E_UNKNOWN_READER).await);
            };
            c_names.push(cstr);
        }

        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        let ctx = context_from_jlong(context_id);
        let res = tokio::task::spawn_blocking(move || {
            lib.get_status_change(ctx, timeout, &current_states, &c_names)
        })
        .await
        .map_err(|e| InternalError(format!("SCardGetStatusChange join error: {e}")))?;

        match res {
            Ok(event_states) => {
                let arr = Value::try_new_object_async(
                    vm.garbage_collector(),
                    Reference::from(event_states),
                )
                .await?;
                Ok(Some(arr))
            }
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method(
    "sun/security/smartcardio/PCSC.SCardListReaders(J)[Ljava/lang/String;",
    Any
)]
pub async fn s_card_list_readers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context_id = parameters.pop_long()?;
    #[cfg(target_family = "wasm")]
    {
        let _ = context_id;
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        match lib.list_readers(context_from_jlong(context_id)) {
            Ok(None) => Ok(Some(Value::Object(None))),
            Ok(Some(readers)) => {
                let mut elements = Vec::with_capacity(readers.len());
                for reader in readers {
                    elements.push(reader.to_object(&thread).await?);
                }
                let array_class = thread.class("[Ljava/lang/String;").await?;
                let reference = Reference::try_from((array_class, elements))?;
                let arr = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
                Ok(Some(arr))
            }
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method("sun/security/smartcardio/PCSC.SCardStatus(J[B)[B", Any)]
pub async fn s_card_status<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(status_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("status array is null".to_string())).into());
    };
    let card_id = parameters.pop_long()?;
    let status_val = Value::Object(Some(status_ref));
    let status_len = status_val.as_byte_vec_ref()?.len();
    if status_len < 2 {
        return Err(ArrayIndexOutOfBoundsException {
            index: 1,
            length: status_len,
        }
        .into());
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = card_id;
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        match lib.status(handle_from_jlong(card_id)) {
            Ok((state_byte, proto_byte, atr)) => {
                {
                    let mut out = status_val.as_byte_vec_mut()?;
                    if let Some(slot0) = out.get_mut(0) {
                        *slot0 = state_byte.cast_signed();
                    }
                    if let Some(slot1) = out.get_mut(1) {
                        *slot1 = proto_byte.cast_signed();
                    }
                }
                let signed_atr: Vec<i8> = atr.into_iter().map(u8::cast_signed).collect();
                let arr = Value::try_new_object_async(
                    vm.garbage_collector(),
                    Reference::from(signed_atr),
                )
                .await?;
                Ok(Some(arr))
            }
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[intrinsic_method("sun/security/smartcardio/PCSC.SCardTransmit(JI[BII)[B", Any)]
pub async fn s_card_transmit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let ofs = parameters.pop_int()?;
    let Some(buf_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("buf is null".to_string())).into());
    };
    let protocol = parameters.pop_int()?;
    let card_id = parameters.pop_long()?;

    let buf_val = Value::Object(Some(buf_ref));
    let send_bytes: Vec<u8> = {
        let slice = buf_val.as_byte_vec_ref()?;
        let buf_len = slice.len();
        if ofs < 0 || len < 0 {
            return Err(ArrayIndexOutOfBoundsException {
                index: ofs.min(len),
                length: buf_len,
            }
            .into());
        }
        let start = usize::try_from(ofs).unwrap_or(usize::MAX);
        let count = usize::try_from(len).unwrap_or(usize::MAX);
        let Some(end) = start.checked_add(count) else {
            return Err(ArrayIndexOutOfBoundsException {
                index: ofs,
                length: buf_len,
            }
            .into());
        };
        let Some(sub) = slice.get(start..end) else {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(end).unwrap_or(i32::MAX),
                length: buf_len,
            }
            .into());
        };
        sub.iter().map(|&b| b.cast_unsigned()).collect()
    };

    #[cfg(target_family = "wasm")]
    {
        let _ = (protocol, card_id, send_bytes);
        return Err(pcsc_exception(&*thread, SCARD_E_NO_SERVICE).await);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = PcscState::for_vm(&*vm)?;
        let lib = match state.library() {
            Ok(lib) => lib,
            Err(code) => return Err(pcsc_exception(&*thread, code).await),
        };
        let handle = handle_from_jlong(card_id);
        let res = tokio::task::spawn_blocking(move || lib.transmit(handle, protocol, &send_bytes))
            .await
            .map_err(|e| InternalError(format!("SCardTransmit join error: {e}")))?;
        match res {
            Ok(recv) => {
                let signed: Vec<i8> = recv.into_iter().map(u8::cast_signed).collect();
                let arr =
                    Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed))
                        .await?;
                Ok(Some(arr))
            }
            Err(code) => Err(pcsc_exception(&*thread, code).await),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use crate::sun::security::smartcardio::platformpcsc;
    #[cfg(target_family = "wasm")]
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_null_and_bounds_checks() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let err = s_card_connect(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ristretto_types::Error::JavaError(NullPointerException(_))
        ));

        let err = s_card_control(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Int(0), Value::Object(None)]),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ristretto_types::Error::JavaError(NullPointerException(_))
        ));

        let err = s_card_status(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ristretto_types::Error::JavaError(NullPointerException(_))
        ));

        let short_arr = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::from(vec![0i8; 1]),
        );
        let err = s_card_status(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), short_arr]),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ristretto_types::Error::JavaError(ArrayIndexOutOfBoundsException { .. })
        ));

        let err = s_card_transmit(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(1),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ristretto_types::Error::JavaError(NullPointerException(_))
        ));

        let err = s_card_get_status_change(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ristretto_types::Error::JavaError(NullPointerException(_))
        ));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn test_macos_live_pcsc_establish_list_and_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let pcsc_lib = "/System/Library/Frameworks/PCSC.framework/Versions/Current/PCSC"
            .to_object(&thread)
            .await?;
        platformpcsc::initialize(thread.clone(), Parameters::new(vec![pcsc_lib]))?;

        let ctx = s_card_establish_context(thread.clone(), Parameters::new(vec![Value::Int(0)]))
            .await?
            .expect("context handle")
            .as_i64()?;
        assert_ne!(ctx, 0);

        let readers = s_card_list_readers(thread.clone(), Parameters::new(vec![Value::Long(ctx)]))
            .await?
            .expect("readers");
        assert!(!readers.is_null());

        // Empty reader array returns empty int[0] without hitting native SCardGetStatusChange.
        let empty_names_cls = thread.class("[Ljava/lang/String;").await?;
        let empty_names = Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::try_from((empty_names_cls, Vec::<Value>::new()))?,
        )
        .await?;
        let empty_states = Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::from(Vec::<i32>::new()),
        )
        .await?;
        let changed = s_card_get_status_change(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(ctx),
                Value::Long(0),
                empty_states,
                empty_names,
            ]),
        )
        .await?
        .expect("empty states");
        assert!(changed.as_int_vec_ref()?.is_empty());

        // Invalid card handle throws real sun.security.smartcardio.PCSCException.
        let err = s_card_disconnect(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))
            .await
            .unwrap_err();
        match err {
            ristretto_types::Error::Throwable(throwable) => {
                assert_eq!(
                    throwable.as_object_ref()?.class().name(),
                    "sun/security/smartcardio/PCSCException"
                );
            }
            other => panic!("expected PCSCException throwable, got {other:?}"),
        }
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[expect(
        unsafe_code,
        reason = "mock PC/SC C callbacks for testing smartcardio intrinsics"
    )]
    mod mock_pcsc {
        use super::*;
        use crate::sun::security::smartcardio::backend::{
            PcscDword, PcscLibrary, PcscLong, ScardIoRequest, ScardReaderState,
        };
        use std::ffi::{c_char, c_void};
        use std::ptr;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static STATUS_RETRY_DONE: AtomicBool = AtomicBool::new(false);
        static RELEASED_CONTEXTS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn mock_establish(
            scope: PcscDword,
            _r1: *const c_void,
            _r2: *const c_void,
            ph_ctx: *mut PcscContext,
        ) -> PcscLong {
            if scope == 99 {
                return 0x8010_001Du32 as PcscLong;
            }
            // SAFETY: valid out pointer.
            unsafe {
                *ph_ctx = 42;
            }
            0
        }

        unsafe extern "C" fn mock_release(_ctx: PcscContext) -> PcscLong {
            RELEASED_CONTEXTS.fetch_add(1, Ordering::Relaxed);
            0
        }

        unsafe extern "C" fn mock_list_readers(
            ctx: PcscContext,
            _groups: *const c_char,
            msz_readers: *mut c_char,
            pcch_readers: *mut PcscDword,
        ) -> PcscLong {
            if ctx == 99 {
                return 0x8010_002Eu32 as PcscLong;
            }
            if ctx == 43 {
                // Empty reader list (size == 0)
                // SAFETY: valid out pointer.
                unsafe {
                    *pcch_readers = 0;
                }
                return 0;
            }
            let multi = b"Reader One\0Reader Two\0\0";
            if msz_readers.is_null() {
                // SAFETY: valid out pointer.
                unsafe {
                    *pcch_readers = multi.len() as PcscDword;
                }
                return 0;
            }
            // SAFETY: caller allocated `multi.len()` bytes.
            unsafe {
                ptr::copy_nonoverlapping(multi.as_ptr(), msz_readers.cast::<u8>(), multi.len());
                *pcch_readers = multi.len() as PcscDword;
            }
            0
        }

        unsafe extern "C" fn mock_connect(
            _ctx: PcscContext,
            _reader: *const c_char,
            share_mode: PcscDword,
            _proto: PcscDword,
            ph_card: *mut PcscHandle,
            pdw_proto: *mut PcscDword,
        ) -> PcscLong {
            if share_mode == 99 {
                return 0x8010_0009u32 as PcscLong;
            }
            // SAFETY: valid out pointers.
            unsafe {
                *ph_card = 100;
                *pdw_proto = 1;
            }
            0
        }

        unsafe extern "C" fn mock_disconnect(card: PcscHandle, _disp: PcscDword) -> PcscLong {
            if card == 999 {
                return 0x8010_0003u32 as PcscLong;
            }
            0
        }

        unsafe extern "C" fn mock_status(
            card: PcscHandle,
            _reader_name: *mut c_char,
            pcch_reader_len: *mut PcscDword,
            pdw_state: *mut PcscDword,
            pdw_protocol: *mut PcscDword,
            pb_atr: *mut u8,
            pcb_atr_len: *mut PcscDword,
        ) -> PcscLong {
            if card == 999 {
                return 0x8010_0003u32 as PcscLong;
            }
            if card == 101 && !STATUS_RETRY_DONE.swap(true, Ordering::SeqCst) {
                // SAFETY: valid out pointers.
                unsafe {
                    *pcch_reader_len = 512;
                    *pcb_atr_len = 256;
                }
                return 0x8010_0008u32 as PcscLong; // SCARD_E_INSUFFICIENT_BUFFER
            }
            let atr = [0x3Bu8, 0x8Fu8, 0x80u8, 0x01u8];
            // SAFETY: valid out pointers and buffer capacity >= 4.
            unsafe {
                *pdw_state = 0x34;
                *pdw_protocol = 0x01;
                ptr::copy_nonoverlapping(atr.as_ptr(), pb_atr, atr.len());
                *pcb_atr_len = atr.len() as PcscDword;
            }
            0
        }

        unsafe extern "C" fn mock_get_status_change(
            ctx: PcscContext,
            _timeout: PcscDword,
            rg_reader_states: *mut ScardReaderState,
            c_readers: PcscDword,
        ) -> PcscLong {
            if ctx == 99 {
                return 0x8010_000Au32 as PcscLong;
            }
            let n = usize::try_from(c_readers).unwrap_or(0);
            // SAFETY: `rg_reader_states` has `n` elements.
            let states = unsafe { std::slice::from_raw_parts_mut(rg_reader_states, n) };
            for s in states {
                s.dw_event_state = s.dw_current_state | 0x20;
            }
            0
        }

        unsafe extern "C" fn mock_transmit(
            card: PcscHandle,
            _pio_send: *const ScardIoRequest,
            _pb_send: *const u8,
            _cb_send: PcscDword,
            _pio_recv: *mut ScardIoRequest,
            pb_recv: *mut u8,
            recv_len_out: *mut PcscDword,
        ) -> PcscLong {
            if card == 999 {
                return 0x8010_0003u32 as PcscLong;
            }
            let resp = [0x90u8, 0x00u8];
            // SAFETY: caller buffer is MAX_BUFFER_SIZE.
            unsafe {
                ptr::copy_nonoverlapping(resp.as_ptr(), pb_recv, resp.len());
                *recv_len_out = resp.len() as PcscDword;
            }
            0
        }

        unsafe extern "C" fn mock_begin_tx(card: PcscHandle) -> PcscLong {
            if card == 999 {
                return 0x8010_0003u32 as PcscLong;
            }
            0
        }

        unsafe extern "C" fn mock_end_tx(card: PcscHandle, _disp: PcscDword) -> PcscLong {
            if card == 999 {
                return 0x8010_0003u32 as PcscLong;
            }
            0
        }

        unsafe extern "C" fn mock_control(
            card: PcscHandle,
            _code: PcscDword,
            _in_buf: *const c_void,
            _in_len: PcscDword,
            out_buf: *mut c_void,
            _out_len: PcscDword,
            lp_bytes_returned: *mut PcscDword,
        ) -> PcscLong {
            if card == 999 {
                return 0x8010_0003u32 as PcscLong;
            }
            let reply = [0xCAu8, 0xFEu8];
            // SAFETY: caller buffer is MAX_BUFFER_SIZE.
            unsafe {
                ptr::copy_nonoverlapping(reply.as_ptr(), out_buf.cast::<u8>(), reply.len());
                *lp_bytes_returned = reply.len() as PcscDword;
            }
            0
        }

        #[tokio::test]
        #[expect(clippy::too_many_lines)]
        async fn test_pcsc_full_mock_lifecycle() -> Result<()> {
            let (vm, thread) = crate::test::thread().await?;
            let gc = vm.garbage_collector();

            // Uninitialized state throws PCSCException(SCARD_E_NO_SERVICE)
            assert!(
                s_card_establish_context(thread.clone(), Parameters::new(vec![Value::Int(0)]))
                    .await
                    .is_err()
            );

            let lib = Arc::new(PcscLibrary::from_test_fns(
                mock_establish,
                Some(mock_release),
                mock_list_readers,
                mock_connect,
                mock_disconnect,
                mock_status,
                mock_get_status_change,
                mock_transmit,
                mock_begin_tx,
                mock_end_tx,
                mock_control,
            ));
            assert!(format!("{lib:?}").contains("PcscLibrary"));
            let state = PcscState::for_vm(&*vm)?;
            state.install_test_library(lib);

            // Establish context (ok + error)
            let ctx =
                s_card_establish_context(thread.clone(), Parameters::new(vec![Value::Int(0)]))
                    .await?
                    .expect("ctx")
                    .as_i64()?;
            assert_eq!(ctx, 42);
            assert!(
                s_card_establish_context(thread.clone(), Parameters::new(vec![Value::Int(99)]))
                    .await
                    .is_err()
            );

            // List readers (multi, empty->null, error)
            let readers =
                s_card_list_readers(thread.clone(), Parameters::new(vec![Value::Long(ctx)]))
                    .await?
                    .expect("readers");
            assert_eq!(readers.as_class_vec_ref()?.1.len(), 2);
            assert_eq!(
                s_card_list_readers(thread.clone(), Parameters::new(vec![Value::Long(43)])).await?,
                Some(Value::Object(None))
            );
            assert!(
                s_card_list_readers(thread.clone(), Parameters::new(vec![Value::Long(99)]))
                    .await
                    .is_err()
            );

            // Connect (ok, embedded NUL, error)
            let r1 = "Reader One".to_object(&thread).await?;
            let card = s_card_connect(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(ctx),
                    r1.clone(),
                    Value::Int(2),
                    Value::Int(3),
                ]),
            )
            .await?
            .expect("card")
            .as_i64()?;
            assert_eq!(card, 100);
            let bad_nul = "Bad\0Reader".to_object(&thread).await?;
            assert!(
                s_card_connect(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(ctx),
                        bad_nul.clone(),
                        Value::Int(2),
                        Value::Int(3),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                s_card_connect(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(ctx),
                        r1.clone(),
                        Value::Int(99),
                        Value::Int(3),
                    ]),
                )
                .await
                .is_err()
            );

            // Status (ok + SCARD_E_INSUFFICIENT_BUFFER retry on card 101 + error on 999)
            let status_arr = Value::new_object(gc, Reference::from(vec![0i8; 2]));
            let atr = s_card_status(
                thread.clone(),
                Parameters::new(vec![Value::Long(card), status_arr.clone()]),
            )
            .await?
            .expect("atr");
            assert_eq!(atr.as_byte_vec_ref()?.len(), 4);
            assert_eq!(status_arr.as_byte_vec_ref()?.first().copied(), Some(0x34));
            STATUS_RETRY_DONE.store(false, Ordering::SeqCst);
            let atr_retry = s_card_status(
                thread.clone(),
                Parameters::new(vec![Value::Long(101), status_arr.clone()]),
            )
            .await?
            .expect("atr retry");
            assert_eq!(atr_retry.as_byte_vec_ref()?.len(), 4);
            assert!(
                s_card_status(
                    thread.clone(),
                    Parameters::new(vec![Value::Long(999), status_arr]),
                )
                .await
                .is_err()
            );

            // GetStatusChange (ok, empty, short states, null elem, embedded NUL, error)
            let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
            let names =
                Value::new_object(gc, Reference::try_from((str_arr_cls.clone(), vec![r1]))?);
            let cur_states = Value::new_object(gc, Reference::from(vec![0x10i32]));
            let ev_states = s_card_get_status_change(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(ctx),
                    Value::Long(-1),
                    cur_states.clone(),
                    names.clone(),
                ]),
            )
            .await?
            .expect("ev");
            assert_eq!(&*ev_states.as_int_vec_ref()?, &[0x30]);

            let empty_names =
                Value::new_object(gc, Reference::try_from((str_arr_cls.clone(), Vec::new()))?);
            let empty_states = Value::new_object(gc, Reference::from(Vec::<i32>::new()));
            assert!(
                s_card_get_status_change(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(ctx),
                        Value::Long(0),
                        empty_states.clone(),
                        empty_names,
                    ]),
                )
                .await?
                .expect("empty")
                .as_int_vec_ref()?
                .is_empty()
            );
            assert!(
                s_card_get_status_change(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(ctx),
                        Value::Long(0),
                        empty_states,
                        names.clone(),
                    ]),
                )
                .await
                .is_err()
            );
            let null_elem_names = Value::new_object(
                gc,
                Reference::try_from((str_arr_cls.clone(), vec![Value::Object(None)]))?,
            );
            assert!(
                s_card_get_status_change(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(ctx),
                        Value::Long(0),
                        cur_states.clone(),
                        null_elem_names,
                    ]),
                )
                .await
                .is_err()
            );
            let nul_names =
                Value::new_object(gc, Reference::try_from((str_arr_cls, vec![bad_nul]))?);
            assert!(
                s_card_get_status_change(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(ctx),
                        Value::Long(0),
                        cur_states.clone(),
                        nul_names,
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                s_card_get_status_change(
                    thread.clone(),
                    Parameters::new(vec![Value::Long(99), Value::Long(0), cur_states, names]),
                )
                .await
                .is_err()
            );

            // Transactions, transmit, control, disconnect
            s_card_begin_transaction(thread.clone(), Parameters::new(vec![Value::Long(card)]))
                .await?;
            assert!(
                s_card_begin_transaction(thread.clone(), Parameters::new(vec![Value::Long(999)]))
                    .await
                    .is_err()
            );

            let apdu = Value::new_object(gc, Reference::from(vec![0i8, -92, 4, 0]));
            let tx_out = s_card_transmit(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(card),
                    Value::Int(1),
                    apdu.clone(),
                    Value::Int(0),
                    Value::Int(4),
                ]),
            )
            .await?
            .expect("tx");
            assert_eq!(tx_out.as_byte_vec_ref()?.len(), 2);
            // Empty send slice + OOB/negative checks + error
            let _ = s_card_transmit(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(card),
                    Value::Int(1),
                    apdu.clone(),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )
            .await?;
            assert!(
                s_card_transmit(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(card),
                        Value::Int(1),
                        apdu.clone(),
                        Value::Int(-1),
                        Value::Int(1),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                s_card_transmit(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(card),
                        Value::Int(1),
                        apdu.clone(),
                        Value::Int(2),
                        Value::Int(10),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                s_card_transmit(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Long(999),
                        Value::Int(1),
                        apdu.clone(),
                        Value::Int(0),
                        Value::Int(4),
                    ]),
                )
                .await
                .is_err()
            );

            let ctl_out = s_card_control(
                thread.clone(),
                Parameters::new(vec![Value::Long(card), Value::Int(0x31_0000), apdu.clone()]),
            )
            .await?
            .expect("ctl");
            assert_eq!(ctl_out.as_byte_vec_ref()?.len(), 2);
            let empty_bytes = Value::new_object(gc, Reference::from(Vec::<i8>::new()));
            let _ = s_card_control(
                thread.clone(),
                Parameters::new(vec![Value::Long(card), Value::Int(0), empty_bytes]),
            )
            .await?;
            assert!(
                s_card_control(
                    thread.clone(),
                    Parameters::new(vec![Value::Long(999), Value::Int(0), apdu]),
                )
                .await
                .is_err()
            );

            s_card_end_transaction(
                thread.clone(),
                Parameters::new(vec![Value::Long(card), Value::Int(0)]),
            )
            .await?;
            assert!(
                s_card_end_transaction(
                    thread.clone(),
                    Parameters::new(vec![Value::Long(999), Value::Int(0)]),
                )
                .await
                .is_err()
            );

            s_card_disconnect(
                thread.clone(),
                Parameters::new(vec![Value::Long(card), Value::Int(0)]),
            )
            .await?;
            assert!(
                s_card_disconnect(
                    thread,
                    Parameters::new(vec![Value::Long(999), Value::Int(0)])
                )
                .await
                .is_err()
            );

            // Also verify PcscState Drop invokes release_context.
            let before = RELEASED_CONTEXTS.load(Ordering::Relaxed);
            {
                let drop_state = PcscState::default();
                drop_state.install_test_library(state.library().expect("lib"));
                drop_state.track_context(77);
            }
            assert!(RELEASED_CONTEXTS.load(Ordering::Relaxed) > before);
            Ok(())
        }
    }
}
