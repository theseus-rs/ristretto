use crate::sun::awt::display_state::{
    AwtDisplayState, VIRTUAL_COLORMAP_ID, alloc_x11_zeroed, write_x11_i64, write_x11_int,
};
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::Equal;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn init_config_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let visual_num = parameters.pop_int()?;
    let this = parameters.pop()?;
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let visual_id = if visual_num > 0 {
        i64::from(visual_num)
    } else {
        0x21
    };
    // Allocate real LP64 awtImageData (560 bytes), ColorData (88 bytes), and
    // AwtGraphicsConfigData (208 bytes) in native_memory() so Java 8-25 X11 wrappers
    // (XIconWindow, X11GraphicsConfig, etc.) read valid non-null struct pointers.
    let img_data = alloc_x11_zeroed(vm.as_ref(), 560);
    write_x11_int(vm.as_ref(), img_data, 24); // Depth
    write_x11_int(vm.as_ref(), img_data + 4, 24); // wsImageFormat.depth
    write_x11_int(vm.as_ref(), img_data + 8, 32); // wsImageFormat.bits_per_pixel
    write_x11_int(vm.as_ref(), img_data + 12, 32); // wsImageFormat.scanline_pad

    let color_data = alloc_x11_zeroed(vm.as_ref(), 88);

    let a_data = alloc_x11_zeroed(vm.as_ref(), 208);
    write_x11_int(vm.as_ref(), a_data, 24); // awt_depth
    write_x11_i64(vm.as_ref(), a_data + 8, VIRTUAL_COLORMAP_ID); // awt_cmap
    // Embedded XVisualInfo at offset 16 (64 bytes)
    write_x11_i64(vm.as_ref(), a_data + 16, visual_id); // visual
    write_x11_i64(vm.as_ref(), a_data + 24, visual_id); // visualid
    write_x11_int(vm.as_ref(), a_data + 32, screen); // screen
    write_x11_int(vm.as_ref(), a_data + 36, 24); // depth
    write_x11_int(vm.as_ref(), a_data + 40, 4); // TrueColor
    write_x11_i64(vm.as_ref(), a_data + 48, 0x00FF_0000); // red_mask
    write_x11_i64(vm.as_ref(), a_data + 56, 0x0000_FF00); // green_mask
    write_x11_i64(vm.as_ref(), a_data + 64, 0x0000_00FF); // blue_mask
    write_x11_int(vm.as_ref(), a_data + 72, 256); // colormap_size
    write_x11_int(vm.as_ref(), a_data + 76, 8); // bits_per_rgb
    write_x11_int(vm.as_ref(), a_data + 80, 0); // awt_num_colors
    write_x11_i64(vm.as_ref(), a_data + 88, img_data); // awtImage
    write_x11_int(vm.as_ref(), a_data + 136, 4); // pixelStride
    write_x11_i64(vm.as_ref(), a_data + 144, color_data); // color_data
    write_x11_int(vm.as_ref(), a_data + 160, 1); // isTranslucencySupported

    if !this.is_null() {
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("aData", Value::Long(a_data));
        let _ = obj.set_value("bitsPerPixel", Value::Int(32));
        let _ = obj.set_value("depth", Value::Int(24));
    }
    Ok(None)
}

async fn make_color_model_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let cm = thread
        .invoke(
            "sun/awt/X11GraphicsConfig",
            "createDCM32(IIIIZ)Ljava/awt/image/DirectColorModel;",
            &[
                Value::Int(0x00FF_0000),
                Value::Int(0x0000_FF00),
                Value::Int(0x0000_00FF),
                Value::Int(0),
                Value::from(false),
            ],
        )
        .await?;
    Ok(cm)
}

async fn p_get_bounds_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let idx = usize::try_from(screen.max(0)).unwrap_or(0);
    let s = AwtDisplayState::backend(vm.as_ref())
        .and_then(|b| {
            let screens = b.screens();
            screens
                .get(idx)
                .cloned()
                .or_else(|| screens.into_iter().next())
        })
        .unwrap_or_default();
    let rect = thread
        .object(
            "java/awt/Rectangle",
            "IIII",
            &[
                Value::Int(s.x),
                Value::Int(s.y),
                Value::Int(s.width.cast_signed()),
                Value::Int(s.height.cast_signed()),
            ],
        )
        .await?;
    Ok(Some(rect))
}

fn create_back_buffer_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _swap_action = parameters.pop_int()?;
    let window = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let (w, h) = state
        .window_geometry(vm.as_ref(), window)
        .map_or((800, 600), |g| (g.width, g.height));
    let pix = state.create_pixmap(w, h, 32);
    if let Some(rec) = state.windows.write().get_mut(&window) {
        rec.back_buffer = Some(pix);
    }
    Ok(Some(Value::Long(pix)))
}

fn swap_buffers_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _swap_action = parameters.pop_int()?;
    let window = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let back = state
        .windows
        .read()
        .get(&window)
        .and_then(|r| r.back_buffer);
    if let Some(pix) = back {
        let (w, h) = state
            .window_geometry(vm.as_ref(), window)
            .map_or((0, 0), |g| (g.width.cast_signed(), g.height.cast_signed()));
        state.copy_drawable_area(vm.as_ref(), pix, window, 0, 0, 0, 0, w, h);
        state.mark_drawable_dirty(vm.as_ref(), window, None);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.createBackBuffer(JI)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn create_back_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    create_back_buffer_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.destroyBackBuffer(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn destroy_back_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let back = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        state.pixmaps.write().remove(&back);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11GraphicsConfig.dispose(J)V", LessThanOrEqual(JAVA_8))]
pub fn dispose<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _x11_config_data = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11GraphicsConfig.getNumColors()I", LessThanOrEqual(JAVA_8))]
pub fn get_num_colors<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(1 << 24)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.getXResolution(I)D",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_x_resolution<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    Ok(Some(Value::Double(96.0)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.getYResolution(I)D",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_y_resolution<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    Ok(Some(Value::Double(96.0)))
}

#[intrinsic_method("sun/awt/X11GraphicsConfig.init(II)V", LessThanOrEqual(JAVA_8))]
pub fn init<T: Thread + 'static>(thread: Arc<T>, parameters: Parameters) -> Result<Option<Value>> {
    init_config_impl(&thread, parameters)
}

#[intrinsic_method("sun/awt/X11GraphicsConfig.initIDs()V", LessThanOrEqual(JAVA_8))]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.isTranslucencyCapable(J)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn is_translucency_capable<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _x11_config_data = parameters.pop_long()?;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.makeColorModel()Ljava/awt/image/ColorModel;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn make_color_model<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    make_color_model_impl(thread, parameters).await
}

#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.pGetBounds(I)Ljava/awt/Rectangle;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn p_get_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    p_get_bounds_impl(thread, parameters).await
}

#[intrinsic_method("sun/awt/X11GraphicsConfig.swapBuffers(JI)V", LessThanOrEqual(JAVA_8))]
pub fn swap_buffers<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    swap_buffers_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.createBackBuffer(JI)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn create_back_buffer_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    create_back_buffer_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.destroyBackBuffer(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn destroy_back_buffer_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    destroy_back_buffer(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/X11GraphicsConfig.dispose(J)V", GreaterThanOrEqual(JAVA_11))]
pub fn dispose_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dispose(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.getNumColors()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_num_colors_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_num_colors(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.getXResolution(I)D",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_xresolution_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_x_resolution(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.getYResolution(I)D",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_yresolution_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_y_resolution(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/X11GraphicsConfig.init(II)V", GreaterThanOrEqual(JAVA_11))]
pub fn init_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_config_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/X11GraphicsConfig.initIDs()V", GreaterThanOrEqual(JAVA_11))]
pub fn init_ids_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_ids(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.isTranslucencyCapable(J)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_translucency_capable_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    is_translucency_capable(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.makeColorModel()Ljava/awt/image/ColorModel;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn make_color_model_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    make_color_model_impl(thread, parameters).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.pGetBounds(I)Ljava/awt/Rectangle;",
    Equal(JAVA_11)
)]
pub async fn p_get_bounds_linux_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    p_get_bounds_impl(thread, parameters).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsConfig.swapBuffers(JI)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn swap_buffers_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    swap_buffers_impl(&thread, parameters)
}
