use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{CF_FILE, CF_HTML, CF_PNG, CF_STRING, MacOsAwtState};
use portable_atomic::Ordering;
use ristretto_classfile::JAVA_25;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{ClipboardData, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CClipboard.checkPasteboardWithoutNotification()Z",
    Any
)]
pub fn check_pasteboard_without_notification<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let current = mac.pasteboard_change_count.load(Ordering::Acquire);
    let prev = mac
        .last_checked_change_count
        .swap(current, Ordering::AcqRel);
    Ok(Some(Value::from(current != prev)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CClipboard.declareTypes([JLsun/awt/datatransfer/SunClipboard;)V",
    Any
)]
pub fn declare_types<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _in_java_clip = parameters.pop()?;
    let in_types = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let types = if in_types.is_null() {
        Vec::new()
    } else {
        in_types.as_long_vec_ref()?.to_vec()
    };
    *mac.declared_formats.write() = types;
    mac.pasteboard_data.write().clear();
    mac.pasteboard_change_count.fetch_add(1, Ordering::AcqRel);
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CClipboard.getClipboardData(J)[B", Any)]
pub fn get_clipboard_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let format = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;

    let cached = mac.pasteboard_data.read().get(&format).cloned();
    if let Some(bytes) = cached {
        let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
        return Ok(Some(Value::new_object(
            vm.garbage_collector(),
            Reference::from(signed),
        )));
    }

    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(data) = backend.clipboard_get()
    {
        let raw_opt = match (format, data) {
            (CF_STRING, ClipboardData::Text(s)) | (CF_HTML | CF_STRING, ClipboardData::Html(s)) => {
                Some(s.into_bytes())
            }
            (CF_FILE, ClipboardData::Files(files)) => {
                let mut buf = Vec::new();
                for f in files {
                    buf.extend_from_slice(f.as_bytes());
                    buf.push(0);
                }
                Some(buf)
            }
            (_, ClipboardData::Custom { bytes, .. }) => Some(bytes),
            _ => None,
        };
        if let Some(bytes) = raw_opt {
            let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
            return Ok(Some(Value::new_object(
                vm.garbage_collector(),
                Reference::from(signed),
            )));
        }
    }

    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/lwawt/macosx/CClipboard.getClipboardFormats()[J", Any)]
pub fn get_clipboard_formats<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;

    let mut formats = mac.declared_formats.read().clone();
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(data) = backend.clipboard_get()
    {
        match data {
            ClipboardData::Text(_) => {
                if !formats.contains(&CF_STRING) {
                    formats.push(CF_STRING);
                }
            }
            ClipboardData::Html(_) => {
                if !formats.contains(&CF_HTML) {
                    formats.push(CF_HTML);
                }
                if !formats.contains(&CF_STRING) {
                    formats.push(CF_STRING);
                }
            }
            ClipboardData::Files(_) => {
                if !formats.contains(&CF_FILE) {
                    formats.push(CF_FILE);
                }
            }
            ClipboardData::ImageRgba { .. } => {
                if !formats.contains(&CF_PNG) {
                    formats.push(CF_PNG);
                }
            }
            ClipboardData::Custom { mime, .. } => {
                let id = mac.register_pasteboard_format(&mime);
                if !formats.contains(&id) {
                    formats.push(id);
                }
            }
        }
    }
    let arr = Value::new_object(vm.garbage_collector(), Reference::from(formats));
    Ok(Some(arr))
}

#[intrinsic_method("sun/lwawt/macosx/CClipboard.setData([BJ)V", Any)]
pub fn set_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let format = parameters.pop_long()?;
    let data = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    if data.is_null() {
        return Ok(None);
    }
    let bytes: Vec<u8> = data
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    mac.pasteboard_data.write().insert(format, bytes.clone());
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        if format == CF_STRING {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let _ = backend.clipboard_set(ClipboardData::Text(text));
        } else if format == CF_HTML {
            let html = String::from_utf8_lossy(&bytes).into_owned();
            let _ = backend.clipboard_set(ClipboardData::Html(html));
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CClipboard.writeFileObjects([B)V",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn write_file_objects<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    if data.is_null() {
        return Ok(None);
    }
    let bytes: Vec<u8> = data
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    let paths: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    mac.pasteboard_data.write().insert(CF_FILE, bytes);
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let _ = backend.clipboard_set(ClipboardData::Files(paths));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_clipboard_roundtrip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert_eq!(
            check_pasteboard_without_notification(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        let formats = Value::new_object(vm.garbage_collector(), Reference::from(vec![CF_STRING]));
        assert_eq!(
            declare_types(
                thread.clone(),
                Parameters::new(vec![formats, Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            check_pasteboard_without_notification(thread.clone(), Parameters::default())?,
            Some(Value::from(true))
        );
        let payload: Vec<i8> = b"hello".iter().map(|&b| b.cast_signed()).collect();
        let data = Value::new_object(vm.garbage_collector(), Reference::from(payload.clone()));
        assert_eq!(
            set_data(
                thread.clone(),
                Parameters::new(vec![data, Value::Long(CF_STRING)]),
            )?,
            None
        );
        let got_fmts = get_clipboard_formats(thread.clone(), Parameters::default())?.expect("fmts");
        assert_eq!(got_fmts.as_long_vec_ref()?.to_vec(), vec![CF_STRING]);
        let got_data = get_clipboard_data(
            thread.clone(),
            Parameters::new(vec![Value::Long(CF_STRING)]),
        )?
        .expect("data");
        assert_eq!(got_data.as_byte_vec_ref()?.to_vec(), payload);
        assert_eq!(
            write_file_objects(thread, Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        Ok(())
    }
}
