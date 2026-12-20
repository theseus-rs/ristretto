use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{ClipboardData, Parameters, Result, Thread, VM};
use std::sync::Arc;

const CF_TEXT: i64 = 1;
const CF_UNICODETEXT: i64 = 13;
const CF_HDROP: i64 = 15;

fn encode_utf16le_nul(text: &str) -> Vec<i8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        let [lo, hi] = unit.to_le_bytes();
        out.push(lo.cast_signed());
        out.push(hi.cast_signed());
    }
    out.push(0);
    out.push(0);
    out
}

fn decode_utf16le_nul(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for &[lo, hi] in bytes.as_chunks::<2>().0 {
        let u = u16::from_le_bytes([lo, hi]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

fn open_clipboard_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _new_owner = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    win_state.clipboard.write().is_open = true;
    Ok(None)
}

fn close_clipboard_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
        win_state.clipboard.write().is_open = false;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WClipboard.closeClipboard()V",
    LessThanOrEqual(JAVA_11)
)]
pub fn close_clipboard<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    close_clipboard_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/awt/windows/WClipboard.closeClipboard0()V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn close_clipboard0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    close_clipboard_impl(&thread, parameters)
}

#[intrinsic_method("sun/awt/windows/WClipboard.getClipboardData(J)[B", Any)]
pub async fn get_clipboard_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let format = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;

    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(data) = backend.clipboard_get()
    {
        match data {
            ClipboardData::Text(text) => {
                if format == CF_UNICODETEXT {
                    let bytes = encode_utf16le_nul(&text);
                    let arr =
                        Value::try_new_object_async(vm.garbage_collector(), Reference::from(bytes))
                            .await?;
                    return Ok(Some(arr));
                }
                if format == CF_TEXT {
                    let mut bytes: Vec<i8> = text.bytes().map(u8::cast_signed).collect();
                    bytes.push(0);
                    let arr =
                        Value::try_new_object_async(vm.garbage_collector(), Reference::from(bytes))
                            .await?;
                    return Ok(Some(arr));
                }
            }
            ClipboardData::Html(html) => {
                let is_html = Win32AwtState::try_for_vm(vm.as_ref())
                    .and_then(|ws| ws.clipboard.read().format_name(format))
                    .is_some_and(|n| n.eq_ignore_ascii_case("HTML Format"));
                if is_html {
                    let mut bytes: Vec<i8> = html.bytes().map(u8::cast_signed).collect();
                    bytes.push(0);
                    let arr =
                        Value::try_new_object_async(vm.garbage_collector(), Reference::from(bytes))
                            .await?;
                    return Ok(Some(arr));
                }
            }
            ClipboardData::Files(files) if format == CF_HDROP => {
                // Build DROPFILES struct: 20-byte header (pFiles=20, fWide=1) + UTF-16LE paths + double NUL
                let mut raw = Vec::new();
                raw.extend_from_slice(&20u32.to_le_bytes());
                raw.extend_from_slice(&0i32.to_le_bytes());
                raw.extend_from_slice(&0i32.to_le_bytes());
                raw.extend_from_slice(&0u32.to_le_bytes());
                raw.extend_from_slice(&1u32.to_le_bytes());
                for f in &files {
                    for u in f.encode_utf16() {
                        raw.extend_from_slice(&u.to_le_bytes());
                    }
                    raw.extend_from_slice(&0u16.to_le_bytes());
                }
                raw.extend_from_slice(&0u16.to_le_bytes());
                let signed: Vec<i8> = raw.into_iter().map(u8::cast_signed).collect();
                let arr =
                    Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed))
                        .await?;
                return Ok(Some(arr));
            }
            _ => {}
        }
    }

    let cached = Win32AwtState::try_for_vm(vm.as_ref())
        .and_then(|ws| ws.clipboard.read().published_data.get(&format).cloned());
    if let Some(bytes) = cached {
        let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
        let arr =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed)).await?;
        return Ok(Some(arr));
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/awt/windows/WClipboard.getClipboardFormats()[J", Any)]
pub async fn get_clipboard_formats<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    let mut formats: Vec<i64> = Vec::new();
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(data) = backend.clipboard_get()
    {
        match data {
            ClipboardData::Text(_) => {
                formats.push(CF_UNICODETEXT);
                formats.push(CF_TEXT);
            }
            ClipboardData::Files(_) => {
                formats.push(CF_HDROP);
            }
            _ => {}
        }
    }
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
        for &fmt in ws.clipboard.read().published_data.keys() {
            if !formats.contains(&fmt) {
                formats.push(fmt);
            }
        }
    }
    let arr = Value::try_new_object_async(vm.garbage_collector(), Reference::from(formats)).await?;
    Ok(Some(arr))
}

#[intrinsic_method("sun/awt/windows/WClipboard.init()V", Any)]
pub fn init<T: Thread + 'static>(thread: Arc<T>, _parameters: Parameters) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = Win32AwtState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WClipboard.openClipboard(Lsun/awt/datatransfer/SunClipboard;)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn open_clipboard<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    open_clipboard_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/awt/windows/WClipboard.openClipboard0(Lsun/awt/datatransfer/SunClipboard;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn open_clipboard0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    open_clipboard_impl(&thread, parameters)
}

#[intrinsic_method("sun/awt/windows/WClipboard.publishClipboardData(J[B)V", Any)]
pub fn publish_clipboard_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes_val = parameters.pop()?;
    let format = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    if bytes_val.is_null() {
        return Ok(None);
    }
    let raw: Vec<u8> = bytes_val
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    win_state
        .clipboard
        .write()
        .published_data
        .insert(format, raw.clone());
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        if format == CF_UNICODETEXT {
            let text = decode_utf16le_nul(&raw);
            let _ = backend.clipboard_set(ClipboardData::Text(text));
        } else if format == CF_TEXT {
            let trimmed: Vec<u8> = raw.into_iter().take_while(|&b| b != 0).collect();
            let text = String::from_utf8_lossy(&trimmed).into_owned();
            let _ = backend.clipboard_set(ClipboardData::Text(text));
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WClipboard.registerClipboard()V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn register_clipboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WClipboard.registerClipboardViewer()V", Any)]
pub fn register_clipboard_viewer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wclipboard_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            open_clipboard(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            open_clipboard0(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            publish_clipboard_data(
                thread.clone(),
                Parameters::new(vec![Value::Long(CF_TEXT), Value::Object(None)]),
            )?,
            None
        );
        assert!(
            get_clipboard_formats(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        assert_eq!(
            get_clipboard_data(thread.clone(), Parameters::new(vec![Value::Long(CF_TEXT)])).await?,
            Some(Value::Object(None))
        );
        assert_eq!(
            register_clipboard(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            register_clipboard_viewer(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            close_clipboard(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(close_clipboard0(thread, Parameters::default())?, None);
        Ok(())
    }
}
