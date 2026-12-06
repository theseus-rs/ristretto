use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.CallErrorHandler(JJJ)I", Any)]
pub fn call_error_handler<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let _handler = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.CallErrorHandler(JJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DefaultScreen(J)J", Any)]
pub fn default_screen<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.DefaultScreen(J)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayHeight(JJ)J", Any)]
pub fn display_height<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.DisplayHeight(JJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayHeightMM(JJ)J", Any)]
pub fn display_height_mm<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.DisplayHeightMM(JJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayWidth(JJ)J", Any)]
pub fn display_width<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.DisplayWidth(JJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DisplayWidthMM(JJ)J", Any)]
pub fn display_width_mm<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.DisplayWidthMM(JJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.DoesBackingStore(J)I", Any)]
pub fn does_backing_store<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.DoesBackingStore(J)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.PrintXErrorEvent(JJ)V", Any)]
pub fn print_xerror_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.PrintXErrorEvent(JJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.RootWindow(JJ)J", Any)]
pub fn root_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen_number = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.RootWindow(JJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.ScreenCount(J)I", Any)]
pub fn screen_count<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.ScreenCount(J)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.ScreenOfDisplay(JJ)J", Any)]
pub fn screen_of_display<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen_number = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.ScreenOfDisplay(JJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.ServerVendor(J)Ljava/lang/String;", Any)]
pub fn server_vendor<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.ServerVendor(J)Ljava/lang/String;".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetToolkitErrorHandler()J", Any)]
pub fn set_toolkit_error_handler<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.SetToolkitErrorHandler()J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.VendorRelease(J)I", Any)]
pub fn vendor_release<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.VendorRelease(J)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XBell(JI)V", Any)]
pub fn xbell<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _percent = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XBell(JI)V".to_string()).into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCloseDisplay(J)V", Any)]
pub fn xclose_display<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XCloseDisplay(J)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDisplayString(J)J", Any)]
pub fn xdisplay_string<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XDisplayString(J)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFlush(J)V", Any)]
pub fn xflush<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XFlush(J)V".to_string()).into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFree(J)V", Any)]
pub fn xfree<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XFree(J)V".to_string()).into())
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
    Err(JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XGetDefault(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;".to_string()).into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGrabServer(J)V", Any)]
pub fn xgrab_server<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XGrabServer(J)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMaxRequestSize(J)J", Any)]
pub fn xmax_request_size<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XMaxRequestSize(J)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XOpenDisplay(J)J", Any)]
pub fn xopen_display<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XOpenDisplay(J)J".to_string())
            .into(),
    )
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XQueryExtension(JLjava/lang/String;JJJ)Z",
    Any
)]
pub fn xquery_extension<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _err_return = parameters.pop_long()?;
    let _feve_return = parameters.pop_long()?;
    let _mop_return = parameters.pop_long()?;
    let _jstr = parameters.pop_reference()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XQueryExtension(JLjava/lang/String;JJJ)Z".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XScreenNumberOfScreen(J)J", Any)]
pub fn xscreen_number_of_screen<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XScreenNumberOfScreen(J)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetCloseDownMode(JI)V", Any)]
pub fn xset_close_down_mode<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _close_mode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetCloseDownMode(JI)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetErrorHandler(J)V", Any)]
pub fn xset_error_handler<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _handler = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSetErrorHandler(J)V".to_string())
            .into(),
    )
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XSetLocaleModifiers(Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub fn xset_locale_modifiers<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _jstr = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetLocaleModifiers(Ljava/lang/String;)Ljava/lang/String;"
            .to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSupportsLocale()Z", Any)]
pub fn xsupports_locale<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSupportsLocale()Z".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSync(JI)V", Any)]
pub fn xsync<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _discard = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSync(JI)V".to_string()).into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSynchronize(JZ)I", LessThanOrEqual(JAVA_17))]
pub fn xsynchronize<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _onoff = parameters.pop_bool()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSynchronize(JZ)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUngrabServer(J)V", Any)]
pub fn xungrab_server<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XUngrabServer(J)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.copyIntArray(JLjava/lang/Object;I)V", Any)]
pub fn copy_int_array<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _size = parameters.pop_int()?;
    let _array = parameters.pop_reference()?;
    let _dest = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.copyIntArray(JLjava/lang/Object;I)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.copyLongArray(JLjava/lang/Object;I)V", Any)]
pub fn copy_long_array<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _size = parameters.pop_int()?;
    let _array = parameters.pop_reference()?;
    let _dest = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.copyLongArray(JLjava/lang/Object;I)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.getAddress(Ljava/lang/Object;)J", Any)]
pub fn get_address<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _o = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.getAddress(Ljava/lang/Object;)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.getScreenOfWindow(JJ)J", Any)]
pub fn get_screen_of_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.getScreenOfWindow(JJ)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.getStringBytes(J)[B", Any)]
pub fn get_string_bytes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _str_ptr = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.getStringBytes(J)[B".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.memcpy(JJJ)V", Any)]
pub fn memcpy<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _length = parameters.pop_long()?;
    let _src_ptr = parameters.pop_long()?;
    let _dest_ptr = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.memcpy(JJJ)V".to_string()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_call_error_handler() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = call_error_handler(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.CallErrorHandler(JJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_default_screen() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = default_screen(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.DefaultScreen(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_display_height() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = display_height(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.DisplayHeight(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_display_height_mm() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = display_height_mm(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.DisplayHeightMM(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_display_width() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = display_width(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.DisplayWidth(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_display_width_mm() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = display_width_mm(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.DisplayWidthMM(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_does_backing_store() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = does_backing_store(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.DoesBackingStore(J)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_print_xerror_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = print_xerror_event(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.PrintXErrorEvent(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_root_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = root_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.RootWindow(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_screen_count() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = screen_count(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.ScreenCount(J)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_screen_of_display() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = screen_of_display(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.ScreenOfDisplay(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_server_vendor() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = server_vendor(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.ServerVendor(J)Ljava/lang/String;",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_set_toolkit_error_handler() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_toolkit_error_handler(thread, Parameters::default());
        assert_eq!(
            "sun/awt/X11/XlibWrapper.SetToolkitErrorHandler()J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_vendor_release() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = vendor_release(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.VendorRelease(J)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xbell() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xbell(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XBell(JI)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xclose_display() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xclose_display(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XCloseDisplay(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdisplay_string() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdisplay_string(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XDisplayString(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xflush() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xflush(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XFlush(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xfree() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xfree(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XFree(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_default() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_default(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetDefault(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xgrab_server() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xgrab_server(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGrabServer(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xmax_request_size() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xmax_request_size(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XMaxRequestSize(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xopen_display() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xopen_display(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XOpenDisplay(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xquery_extension() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xquery_extension(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XQueryExtension(JLjava/lang/String;JJJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xscreen_number_of_screen() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xscreen_number_of_screen(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XScreenNumberOfScreen(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_close_down_mode() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            xset_close_down_mode(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetCloseDownMode(JI)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_error_handler() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_error_handler(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetErrorHandler(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_locale_modifiers() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_locale_modifiers(thread, Parameters::new(vec![Value::Object(None)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetLocaleModifiers(Ljava/lang/String;)Ljava/lang/String;",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xsupports_locale() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xsupports_locale(thread, Parameters::default());
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSupportsLocale()Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xsync() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xsync(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSync(JI)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xsynchronize() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xsynchronize(
            thread,
            Parameters::new(vec![Value::Long(0), Value::from(false)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSynchronize(JZ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xungrab_server() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xungrab_server(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XUngrabServer(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_copy_int_array() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = copy_int_array(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.copyIntArray(JLjava/lang/Object;I)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_copy_long_array() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = copy_long_array(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.copyLongArray(JLjava/lang/Object;I)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_address() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_address(thread, Parameters::new(vec![Value::Object(None)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.getAddress(Ljava/lang/Object;)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_screen_of_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_screen_of_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.getScreenOfWindow(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_string_bytes() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_string_bytes(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.getStringBytes(J)[B",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_memcpy() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = memcpy(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.memcpy(JJJ)V",
            result.unwrap_err().to_string()
        );
    }
}
