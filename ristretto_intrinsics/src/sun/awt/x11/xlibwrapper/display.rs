use crate::sun::awt::display_state::{
    AwtDisplayState, VIRTUAL_DISPLAY_PTR, VIRTUAL_ROOT_WINDOW, alloc_x11_zeroed, write_x11_int,
};
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.CallErrorHandler(JJJ)I", Any)]
pub fn call_error_handler<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let _handler = parameters.pop_long()?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DefaultScreen(J)J", Any)]
pub fn default_screen<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayHeight(JJ)J", Any)]
pub fn display_height<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let s = AwtDisplayState::primary_screen(vm.as_ref());
    Ok(Some(Value::Long(i64::from(s.height))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayHeightMM(JJ)J", Any)]
pub fn display_height_mm<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let s = AwtDisplayState::primary_screen(vm.as_ref());
    let mm = i64::from(s.height) * 254 / i64::from(s.dpi.max(1) * 10);
    Ok(Some(Value::Long(mm.max(1))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayWidth(JJ)J", Any)]
pub fn display_width<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let s = AwtDisplayState::primary_screen(vm.as_ref());
    Ok(Some(Value::Long(i64::from(s.width))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayWidthMM(JJ)J", Any)]
pub fn display_width_mm<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let s = AwtDisplayState::primary_screen(vm.as_ref());
    let mm = i64::from(s.width) * 254 / i64::from(s.dpi.max(1) * 10);
    Ok(Some(Value::Long(mm.max(1))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DoesBackingStore(J)I", Any)]
pub fn does_backing_store<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.PrintXErrorEvent(JJ)V", Any)]
pub fn print_xerror_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.RootWindow(JJ)J", Any)]
pub fn root_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(VIRTUAL_ROOT_WINDOW)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.ScreenCount(J)I", Any)]
pub fn screen_count<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let count = AwtDisplayState::backend(vm.as_ref()).map_or(1, |b| b.screens().len().max(1));
    Ok(Some(Value::Int(i32::try_from(count).unwrap_or(1))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.ScreenOfDisplay(JJ)J", Any)]
pub fn screen_of_display<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(0x2000 + screen)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.ServerVendor(J)Ljava/lang/String;", Any)]
pub async fn server_vendor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    let vendor = "Ristretto Virtual X11".to_object(&thread).await?;
    Ok(Some(vendor))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetToolkitErrorHandler()J", Any)]
pub fn set_toolkit_error_handler<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(0x3000)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.VendorRelease(J)I", Any)]
pub fn vendor_release<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(12_000_000)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XBell(JI)V", Any)]
pub fn xbell<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _percent = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.beep();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCloseDisplay(J)V", Any)]
pub fn xclose_display<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDisplayString(J)J", Any)]
pub fn xdisplay_string<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let ptr = alloc_x11_zeroed(vm.as_ref(), 4);
    vm.native_memory().write_bytes(ptr, b":0\0");
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFlush(J)V", Any)]
pub fn xflush<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFree(J)V", Any)]
pub fn xfree<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = parameters.pop_long()?;
    if ptr != 0 {
        let vm = thread.vm()?;
        if vm.native_memory().contains(ptr) {
            vm.native_memory().free(ptr);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XGetDefault(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub fn xget_default<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _option = parameters.pop_reference()?;
    let _program = parameters.pop_reference()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGrabServer(J)V", Any)]
pub fn xgrab_server<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMaxRequestSize(J)J", Any)]
pub fn xmax_request_size<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(65_535)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XOpenDisplay(J)J", Any)]
pub fn xopen_display<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display_name = parameters.pop_long()?;
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Long(VIRTUAL_DISPLAY_PTR)))
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XQueryExtension(JLjava/lang/String;JJJ)Z",
    Any
)]
pub fn xquery_extension<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let first_error = parameters.pop_long()?;
    let first_event = parameters.pop_long()?;
    let major_opcode = parameters.pop_long()?;
    let name_val = parameters.pop()?;
    let _display = parameters.pop_long()?;
    let name = if name_val.is_null() {
        String::new()
    } else {
        name_val.as_string()?
    };
    let supported = matches!(
        name.as_str(),
        "XInputExtension" | "SHAPE" | "RANDR" | "BIG-REQUESTS"
    );
    let vm = thread.vm()?;
    if supported {
        write_x11_int(vm.as_ref(), major_opcode, 128);
        write_x11_int(vm.as_ref(), first_event, 64);
        write_x11_int(vm.as_ref(), first_error, 128);
    }
    Ok(Some(Value::from(supported)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XScreenNumberOfScreen(J)J", Any)]
pub fn xscreen_number_of_screen<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_long()?;
    let num = if screen >= 0x2000 { screen - 0x2000 } else { 0 };
    Ok(Some(Value::Long(num)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetCloseDownMode(JI)V", Any)]
pub fn xset_close_down_mode<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _mode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetErrorHandler(J)V", Any)]
pub fn xset_error_handler<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _handler = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XSetLocaleModifiers(Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn xset_locale_modifiers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modifier = parameters.pop()?;
    if modifier.is_null() {
        return Ok(Some("".to_object(&thread).await?));
    }
    Ok(Some(modifier))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSupportsLocale()Z", Any)]
pub fn xsupports_locale<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSync(JI)V", Any)]
pub fn xsync<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _discard = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSynchronize(JZ)I", LessThanOrEqual(JAVA_17))]
pub fn xsynchronize<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _onoff = parameters.pop_bool()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUngrabServer(J)V", Any)]
pub fn xungrab_server<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.copyIntArray(JLjava/lang/Object;I)V", Any)]
pub fn copy_int_array<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size_bytes = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let array = parameters.pop()?;
    let dest = parameters.pop_long()?;
    if dest == 0 || array.is_null() || size_bytes == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let ints = array.as_int_vec_ref()?;
    let mut bytes = Vec::with_capacity(size_bytes);
    for &v in ints.iter() {
        bytes.extend_from_slice(&v.to_ne_bytes());
        if bytes.len() >= size_bytes {
            break;
        }
    }
    bytes.truncate(size_bytes);
    vm.native_memory().write_bytes(dest, &bytes);
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.copyLongArray(JLjava/lang/Object;I)V", Any)]
pub fn copy_long_array<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size_bytes = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let array = parameters.pop()?;
    let dest = parameters.pop_long()?;
    if dest == 0 || array.is_null() || size_bytes == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let longs = array.as_long_vec_ref()?;
    let mut bytes = Vec::with_capacity(size_bytes);
    for &v in longs.iter() {
        bytes.extend_from_slice(&v.to_ne_bytes());
        if bytes.len() >= size_bytes {
            break;
        }
    }
    bytes.truncate(size_bytes);
    vm.native_memory().write_bytes(dest, &bytes);
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.getAddress(Ljava/lang/Object;)J", Any)]
pub fn get_address<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj = parameters.pop()?;
    if obj.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let vm = thread.vm()?;
    if let Ok(bytes) = obj.as_bytes() {
        let Some(addr) = vm.native_memory().allocate(bytes.len().max(1)) else {
            return Ok(Some(Value::Long(0)));
        };
        vm.native_memory().write_bytes(addr, &bytes);
        return Ok(Some(Value::Long(addr)));
    }
    Ok(Some(Value::Long(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.getScreenOfWindow(JJ)J", Any)]
pub fn get_screen_of_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.getStringBytes(J)[B", Any)]
pub async fn get_string_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = parameters.pop_long()?;
    if ptr == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let vm = thread.vm()?;
    let mut out = Vec::new();
    for off in 0..65_536i64 {
        let bytes = vm.native_memory().read_bytes(ptr + off, 1);
        let Some(&byte) = bytes.first() else {
            break;
        };
        if byte == 0 {
            break;
        }
        out.push(byte.cast_signed());
    }
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::ByteArray(out.into_boxed_slice().into()),
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.memcpy(JJJ)V", Any)]
pub fn memcpy<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = usize::try_from(parameters.pop_long()?.max(0)).unwrap_or(0);
    let src = parameters.pop_long()?;
    let dst = parameters.pop_long()?;
    if length == 0 || src == 0 || dst == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let buf = vm.native_memory().read_bytes(src, length);
    if !buf.is_empty() {
        vm.native_memory().write_bytes(dst, &buf);
    }
    Ok(None)
}
