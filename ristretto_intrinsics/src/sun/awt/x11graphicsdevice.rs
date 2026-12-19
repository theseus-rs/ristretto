use crate::sun::awt::display_state::{
    AwtDisplayState, VIRTUAL_COLORMAP_ID, VIRTUAL_DISPLAY_PTR, VIRTUAL_VISUAL_ID,
};
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_17;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::Equal;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, ScreenInfo};
use std::sync::Arc;

fn screen_for_index<T: Thread + 'static>(thread: &Arc<T>, screen_num: i32) -> Result<ScreenInfo> {
    let vm = thread.vm()?;
    let idx = usize::try_from(screen_num.max(0)).unwrap_or(0);
    Ok(AwtDisplayState::backend(vm.as_ref())
        .and_then(|b| {
            let screens = b.screens();
            screens
                .get(idx)
                .cloned()
                .or_else(|| screens.into_iter().next())
        })
        .unwrap_or_default())
}

async fn current_display_mode_impl<T: Thread + 'static>(
    thread: Arc<T>,
    screen_num: i32,
) -> Result<Option<Value>> {
    let s = screen_for_index(&thread, screen_num)?;
    let dm = thread
        .object(
            "java/awt/DisplayMode",
            "IIII",
            &[
                Value::Int(s.width.cast_signed()),
                Value::Int(s.height.cast_signed()),
                Value::Int(s.bit_depth.cast_signed()),
                Value::Int(s.refresh_rate.cast_signed()),
            ],
        )
        .await?;
    Ok(Some(dm))
}

async fn enum_display_modes_impl<T: Thread + 'static>(
    thread: Arc<T>,
    screen_num: i32,
    modes_list: Value,
) -> Result<Option<Value>> {
    if !modes_list.is_null()
        && let Some(dm) = current_display_mode_impl(thread.clone(), screen_num).await?
    {
        let _ = thread
            .invoke(
                "java/util/ArrayList",
                "add(Ljava/lang/Object;)Z",
                &[modes_list, dm],
            )
            .await;
    }
    Ok(None)
}

async fn p_get_bounds_impl<T: Thread + 'static>(
    thread: Arc<T>,
    screen_num: i32,
) -> Result<Option<Value>> {
    let s = screen_for_index(&thread, screen_num)?;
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

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.configDisplayMode(IIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn config_display_mode<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display_mode = parameters.pop_int()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _screen = parameters.pop_int()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.enterFullScreenExclusive(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn enter_full_screen_exclusive<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.enumDisplayModes(ILjava/util/ArrayList;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn enum_display_modes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modes = parameters.pop()?;
    let screen = parameters.pop_int()?;
    enum_display_modes_impl(thread, screen, modes).await
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.exitFullScreenExclusive(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn exit_full_screen_exclusive<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getConfigColormap(II)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_config_colormap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let _index = parameters.pop_int()?;
    #[expect(clippy::cast_possible_truncation)]
    Ok(Some(Value::Int(VIRTUAL_COLORMAP_ID as i32)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getConfigDepth(II)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_config_depth<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let _index = parameters.pop_int()?;
    Ok(Some(Value::Int(24)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getConfigVisualId(II)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_config_visual_id<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let _index = parameters.pop_int()?;
    Ok(Some(Value::Int(VIRTUAL_VISUAL_ID)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getCurrentDisplayMode(I)Ljava/awt/DisplayMode;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_current_display_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    current_display_mode_impl(thread, screen).await
}

#[intrinsic_method("sun/awt/X11GraphicsDevice.getDisplay()J", LessThanOrEqual(JAVA_8))]
pub fn get_display<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(VIRTUAL_DISPLAY_PTR)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getDoubleBufferVisuals(I)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_double_buffer_visuals<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11GraphicsDevice.getNumConfigs(I)I", LessThanOrEqual(JAVA_8))]
pub fn get_num_configs<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11GraphicsDevice.initIDs()V", LessThanOrEqual(JAVA_8))]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.initXrandrExtension()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn init_xrandr_extension<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11GraphicsDevice.isDBESupported()Z", LessThanOrEqual(JAVA_8))]
pub fn is_dbe_supported<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.resetNativeData(I)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn reset_native_data<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    Ok(None)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getNativeScaleFactor(I)D",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_native_scale_factor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let s = screen_for_index(&thread, screen)?;
    Ok(Some(Value::Double(s.scale_factor)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.initXrandrExtension(Z)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn init_xrandr_extension_linux_ge_v17_v1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _use_xrandr = parameters.pop_bool()?;
    Ok(Some(Value::from(true)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.pGetBounds(I)Ljava/awt/Rectangle;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn p_get_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    p_get_bounds_impl(thread, screen).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.configDisplayMode(IIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn config_display_mode_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    config_display_mode(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.enterFullScreenExclusive(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn enter_full_screen_exclusive_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    enter_full_screen_exclusive(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.enumDisplayModes(ILjava/util/ArrayList;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn enum_display_modes_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    enum_display_modes(thread, parameters).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.exitFullScreenExclusive(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn exit_full_screen_exclusive_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    exit_full_screen_exclusive(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getConfigColormap(II)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_config_colormap_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_config_colormap(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getConfigDepth(II)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_config_depth_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_config_depth(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getConfigVisualId(II)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_config_visual_id_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_config_visual_id(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getCurrentDisplayMode(I)Ljava/awt/DisplayMode;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_current_display_mode_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_current_display_mode(thread, parameters).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/X11GraphicsDevice.getDisplay()J", GreaterThanOrEqual(JAVA_11))]
pub fn get_display_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_display(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getDoubleBufferVisuals(I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_double_buffer_visuals_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_double_buffer_visuals(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.getNumConfigs(I)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_num_configs_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_num_configs(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/X11GraphicsDevice.initIDs()V", Equal(JAVA_11))]
pub fn init_ids_linux_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_ids(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/X11GraphicsDevice.initXrandrExtension()Z", Equal(JAVA_11))]
pub fn init_xrandr_extension_linux_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_xrandr_extension(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsDevice.isDBESupported()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_dbesupported_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    is_dbe_supported(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/X11GraphicsDevice.resetNativeData(I)V", Equal(JAVA_11))]
pub fn reset_native_data_linux_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    reset_native_data(thread, parameters)
}
