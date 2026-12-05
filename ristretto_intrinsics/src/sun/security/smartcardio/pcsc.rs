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
}
