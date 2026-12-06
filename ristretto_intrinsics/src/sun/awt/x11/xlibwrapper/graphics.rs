use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.XAllocColor(JJJ)Z", Any)]
pub fn xalloc_color<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen_in_out = parameters.pop_long()?;
    let _colormap = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XAllocColor(JJJ)Z".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateBitmapFromData(JJJII)J", Any)]
pub fn xcreate_bitmap_from_data<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _data = parameters.pop_long()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XCreateBitmapFromData(JJJII)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateFontCursor(JI)I", Any)]
pub fn xcreate_font_cursor<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _shape = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XCreateFontCursor(JI)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateGC(JJJJ)J", Any)]
pub fn xcreate_gc<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _values = parameters.pop_long()?;
    let _valuemask = parameters.pop_long()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XCreateGC(JJJJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateImage(JJIIIJIIII)J", Any)]
pub fn xcreate_image<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _bytes_per_line = parameters.pop_int()?;
    let _bitmap_pad = parameters.pop_int()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _data = parameters.pop_long()?;
    let _offset = parameters.pop_int()?;
    let _format = parameters.pop_int()?;
    let _depth = parameters.pop_int()?;
    let _visual_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XCreateImage(JJIIIJIIII)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreatePixmap(JJIII)J", Any)]
pub fn xcreate_pixmap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _depth = parameters.pop_int()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XCreatePixmap(JJIII)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreatePixmapCursor(JJJJJII)J", Any)]
pub fn xcreate_pixmap_cursor<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _back = parameters.pop_long()?;
    let _fore = parameters.pop_long()?;
    let _mask = parameters.pop_long()?;
    let _source = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XCreatePixmapCursor(JJJJJII)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDestroyImage(J)V", Any)]
pub fn xdestroy_image<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _image = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XDestroyImage(J)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreeCursor(JJ)V", Any)]
pub fn xfree_cursor<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _cursor = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XFreeCursor(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreeGC(JJ)V", Any)]
pub fn xfree_gc<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _gc = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XFreeGC(JJ)V".to_string()).into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreePixmap(JJ)V", Any)]
pub fn xfree_pixmap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _pixmap = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XFreePixmap(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetVisualInfo(JJJJ)J", Any)]
pub fn xget_visual_info<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _nitems_return = parameters.pop_long()?;
    let _vinfo_template = parameters.pop_long()?;
    let _vinfo_mask = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetVisualInfo(JJJJ)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XPutImage(JJJJIIIIII)V", Any)]
pub fn xput_image<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _dest_y = parameters.pop_int()?;
    let _dest_x = parameters.pop_int()?;
    let _src_y = parameters.pop_int()?;
    let _src_x = parameters.pop_int()?;
    let _image = parameters.pop_long()?;
    let _gc = parameters.pop_long()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XPutImage(JJJJIIIIII)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryBestCursor(JJIIJJ)Z", Any)]
pub fn xquery_best_cursor<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _height_return = parameters.pop_long()?;
    let _width_return = parameters.pop_long()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XQueryBestCursor(JJIIJJ)Z".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeAllocateBackBufferName(JJI)J", Any)]
pub fn xdbe_allocate_back_buffer_name<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _swap_action = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XdbeAllocateBackBufferName(JJI)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeBeginIdiom(J)I", Any)]
pub fn xdbe_begin_idiom<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XdbeBeginIdiom(J)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeDeallocateBackBufferName(JJ)I", Any)]
pub fn xdbe_deallocate_back_buffer_name<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _buffer = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XdbeDeallocateBackBufferName(JJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeEndIdiom(J)I", Any)]
pub fn xdbe_end_idiom<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XdbeEndIdiom(J)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeQueryExtension(JJJ)I", Any)]
pub fn xdbe_query_extension<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _minor_version_return = parameters.pop_long()?;
    let _major_version_return = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XdbeQueryExtension(JJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeSwapBuffers(JJI)I", Any)]
pub fn xdbe_swap_buffers<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _num_windows = parameters.pop_int()?;
    let _swap_info = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XdbeSwapBuffers(JJI)I".to_string(),
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xalloc_color() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xalloc_color(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XAllocColor(JJJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xcreate_bitmap_from_data() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xcreate_bitmap_from_data(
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
            "sun/awt/X11/XlibWrapper.XCreateBitmapFromData(JJJII)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xcreate_font_cursor() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            xcreate_font_cursor(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XCreateFontCursor(JI)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xcreate_gc() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xcreate_gc(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XCreateGC(JJJJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xcreate_image() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xcreate_image(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XCreateImage(JJIIIJIIII)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xcreate_pixmap() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xcreate_pixmap(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XCreatePixmap(JJIII)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xcreate_pixmap_cursor() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xcreate_pixmap_cursor(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XCreatePixmapCursor(JJJJJII)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdestroy_image() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdestroy_image(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XDestroyImage(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xfree_cursor() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xfree_cursor(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XFreeCursor(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xfree_gc() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xfree_gc(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XFreeGC(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xfree_pixmap() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xfree_pixmap(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XFreePixmap(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_visual_info() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_visual_info(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetVisualInfo(JJJJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xput_image() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xput_image(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XPutImage(JJJJIIIIII)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xquery_best_cursor() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xquery_best_cursor(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XQueryBestCursor(JJIIJJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdbe_allocate_back_buffer_name() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdbe_allocate_back_buffer_name(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XdbeAllocateBackBufferName(JJI)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdbe_begin_idiom() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdbe_begin_idiom(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XdbeBeginIdiom(J)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdbe_deallocate_back_buffer_name() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdbe_deallocate_back_buffer_name(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XdbeDeallocateBackBufferName(JJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdbe_end_idiom() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdbe_end_idiom(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XdbeEndIdiom(J)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdbe_query_extension() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdbe_query_extension(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XdbeQueryExtension(JJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdbe_swap_buffers() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdbe_swap_buffers(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XdbeSwapBuffers(JJI)I",
            result.unwrap_err().to_string()
        );
    }
}
