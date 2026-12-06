use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetBitmapShape(JJII[I)V", Any)]
pub fn set_bitmap_shape<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _bitmap = parameters.pop_reference()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.SetBitmapShape(JJII[I)V".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.SetRectangularShape(JJIIIILsun/java2d/pipe/Region;)V",
    Any
)]
pub fn set_rectangular_shape<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _region = parameters.pop_reference()?;
    let _hiy = parameters.pop_int()?;
    let _hix = parameters.pop_int()?;
    let _loy = parameters.pop_int()?;
    let _lox = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.SetRectangularShape(JJIIIILsun/java2d/pipe/Region;)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetZOrder(JJJ)V", Any)]
pub fn set_zorder<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _above = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.SetZOrder(JJJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XChangeWindowAttributes(JJJJ)V", Any)]
pub fn xchange_window_attributes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _attributes = parameters.pop_long()?;
    let _valuemask = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XChangeWindowAttributes(JJJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XClearWindow(JJ)V", Any)]
pub fn xclear_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XClearWindow(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XConfigureWindow(JJJJ)V", Any)]
pub fn xconfigure_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _values = parameters.pop_long()?;
    let _value_mask = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XConfigureWindow(JJJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateWindow(JJIIIIIIJJJJ)J", Any)]
pub fn xcreate_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _attributes = parameters.pop_long()?;
    let _valuemask = parameters.pop_long()?;
    let _visual = parameters.pop_long()?;
    let _wclass = parameters.pop_long()?;
    let _depth = parameters.pop_int()?;
    let _border_width = parameters.pop_int()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _parent = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XCreateWindow(JJIIIIIIJJJJ)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDestroyWindow(JJ)V", Any)]
pub fn xdestroy_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XDestroyWindow(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetGeometry(JJJJJJJJJ)I", Any)]
pub fn xget_geometry<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _depth_return = parameters.pop_long()?;
    let _border_width_return = parameters.pop_long()?;
    let _height_return = parameters.pop_long()?;
    let _width_return = parameters.pop_long()?;
    let _y_return = parameters.pop_long()?;
    let _x_return = parameters.pop_long()?;
    let _root_return = parameters.pop_long()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetGeometry(JJJJJJJJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWindowAttributes(JJJ)I", Any)]
pub fn xget_window_attributes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _attr_ptr = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetWindowAttributes(JJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XIconifyWindow(JJJ)I", Any)]
pub fn xiconify_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen_number = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XIconifyWindow(JJJ)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XLowerWindow(JJ)V", Any)]
pub fn xlower_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XLowerWindow(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMapRaised(JJ)V", Any)]
pub fn xmap_raised<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XMapRaised(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMapWindow(JJ)V", Any)]
pub fn xmap_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XMapWindow(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMoveResizeWindow(JJIIII)V", Any)]
pub fn xmove_resize_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XMoveResizeWindow(JJIIII)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMoveWindow(JJII)V", Any)]
pub fn xmove_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XMoveWindow(JJII)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryTree(JJJJJJ)I", Any)]
pub fn xquery_tree<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _nchildren_return = parameters.pop_long()?;
    let _children_return = parameters.pop_long()?;
    let _parent_return = parameters.pop_long()?;
    let _root_return = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XQueryTree(JJJJJJ)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XRaiseWindow(JJ)V", Any)]
pub fn xraise_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XRaiseWindow(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XReparentWindow(JJJII)V", Any)]
pub fn xreparent_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _parent = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XReparentWindow(JJJII)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XResizeWindow(JJII)V", Any)]
pub fn xresize_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XResizeWindow(JJII)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XRestackWindows(JJI)V", Any)]
pub fn xrestack_windows<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _length = parameters.pop_int()?;
    let _windows = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XRestackWindows(JJI)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetTransientFor(JJJ)V", Any)]
pub fn xset_transient_for<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _transient_for_window = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetTransientFor(JJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWindowBackground(JJJ)V", Any)]
pub fn xset_window_background<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _background_pixel = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetWindowBackground(JJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWindowBackgroundPixmap(JJJ)V", Any)]
pub fn xset_window_background_pixmap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _pixmap = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetWindowBackgroundPixmap(JJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XShapeQueryExtension(JJJ)Z", Any)]
pub fn xshape_query_extension<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _error_base_return = parameters.pop_long()?;
    let _event_base_return = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XShapeQueryExtension(JJJ)Z".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XTranslateCoordinates(JJJJJJJJ)I", Any)]
pub fn xtranslate_coordinates<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _child_return = parameters.pop_long()?;
    let _dest_y_return = parameters.pop_long()?;
    let _dest_x_return = parameters.pop_long()?;
    let _src_y = parameters.pop_long()?;
    let _src_x = parameters.pop_long()?;
    let _dest_w = parameters.pop_long()?;
    let _src_w = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XTranslateCoordinates(JJJJJJJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUnmapWindow(JJ)V", Any)]
pub fn xunmap_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XUnmapWindow(JJ)V".to_string())
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_set_bitmap_shape() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_bitmap_shape(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.SetBitmapShape(JJII[I)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_set_rectangular_shape() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_rectangular_shape(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.SetRectangularShape(JJIIIILsun/java2d/pipe/Region;)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_set_zorder() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_zorder(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.SetZOrder(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xchange_window_attributes() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xchange_window_attributes(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XChangeWindowAttributes(JJJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xclear_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xclear_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XClearWindow(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xconfigure_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xconfigure_window(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XConfigureWindow(JJJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xcreate_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xcreate_window(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XCreateWindow(JJIIIIIIJJJJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdestroy_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdestroy_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XDestroyWindow(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_geometry() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_geometry(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetGeometry(JJJJJJJJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_window_attributes() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_window_attributes(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetWindowAttributes(JJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xiconify_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xiconify_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XIconifyWindow(JJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xlower_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xlower_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XLowerWindow(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xmap_raised() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xmap_raised(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XMapRaised(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xmap_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xmap_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XMapWindow(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xmove_resize_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xmove_resize_window(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XMoveResizeWindow(JJIIII)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xmove_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xmove_window(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XMoveWindow(JJII)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xquery_tree() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xquery_tree(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XQueryTree(JJJJJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xraise_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xraise_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XRaiseWindow(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xreparent_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xreparent_window(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XReparentWindow(JJJII)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xresize_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xresize_window(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XResizeWindow(JJII)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xrestack_windows() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xrestack_windows(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XRestackWindows(JJI)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_transient_for() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_transient_for(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetTransientFor(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_window_background() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_window_background(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetWindowBackground(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_window_background_pixmap() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_window_background_pixmap(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetWindowBackgroundPixmap(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xshape_query_extension() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xshape_query_extension(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XShapeQueryExtension(JJJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xtranslate_coordinates() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xtranslate_coordinates(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XTranslateCoordinates(JJJJJJJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xunmap_window() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xunmap_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XUnmapWindow(JJ)V",
            result.unwrap_err().to_string()
        );
    }
}
