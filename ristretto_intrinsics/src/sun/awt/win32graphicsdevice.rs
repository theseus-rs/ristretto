use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, backend_window_for_hwnd, peer_hwnd, screen_info_for_index,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, WindowState};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.configDisplayMode(ILjava/awt/peer/WindowPeer;IIII)V",
    Any
)]
pub fn config_display_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let refresh_rate = parameters.pop_int()?;
    let bit_depth = parameters.pop_int()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let _window_peer = parameters.pop()?;
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    if width > 0 && height > 0 {
        win_state
            .display_modes
            .write()
            .insert(screen, (width, height, bit_depth, refresh_rate));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.enterFullScreenExclusive(ILjava/awt/peer/WindowPeer;)V",
    Any
)]
pub fn enter_full_screen_exclusive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_peer = parameters.pop()?;
    let _screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let hwnd = peer_hwnd(&window_peer);
    if hwnd != 0 {
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.window_fullscreen.write().insert(hwnd, true);
        if let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_state(wid, WindowState::Fullscreen);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.enumDisplayModes(ILjava/util/ArrayList;)V",
    Any
)]
pub async fn enum_display_modes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let array_list = parameters.pop()?;
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    if !array_list.is_null() {
        let vm = thread.vm()?;
        let s = screen_info_for_index(vm.as_ref(), screen);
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
        let _ = thread
            .invoke(
                "java/util/ArrayList",
                "add(Ljava/lang/Object;)Z",
                &[array_list, dm],
            )
            .await;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.exitFullScreenExclusive(ILjava/awt/peer/WindowPeer;)V",
    Any
)]
pub fn exit_full_screen_exclusive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_peer = parameters.pop()?;
    let _screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let hwnd = peer_hwnd(&window_peer);
    if hwnd != 0 {
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.window_fullscreen.write().insert(hwnd, false);
        if let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_state(wid, WindowState::Normal);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.getCurrentDisplayMode(I)Ljava/awt/DisplayMode;",
    Any
)]
pub async fn get_current_display_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let (w, h, bpp, hz) = Win32AwtState::try_for_vm(vm.as_ref())
        .and_then(|ws| ws.display_modes.read().get(&screen).copied())
        .unwrap_or_else(|| {
            let s = screen_info_for_index(vm.as_ref(), screen);
            (
                s.width.cast_signed(),
                s.height.cast_signed(),
                s.bit_depth.cast_signed(),
                s.refresh_rate.cast_signed(),
            )
        });
    let dm = thread
        .object(
            "java/awt/DisplayMode",
            "IIII",
            &[
                Value::Int(w),
                Value::Int(h),
                Value::Int(bpp),
                Value::Int(hz),
            ],
        )
        .await?;
    Ok(Some(dm))
}

#[intrinsic_method("sun/awt/Win32GraphicsDevice.getDefaultPixIDImpl(I)I", Any)]
pub fn get_default_pix_idimpl<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/Win32GraphicsDevice.getMaxConfigsImpl(I)I", Any)]
pub fn get_max_configs_impl<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.getNativeScaleX(I)F",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_native_scale_x<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(&(sx, _)) = ws.screen_scales.read().get(&screen)
    {
        return Ok(Some(Value::Float(sx)));
    }
    let s = screen_info_for_index(vm.as_ref(), screen);
    #[expect(clippy::cast_possible_truncation)]
    let sx = (s.scale_factor as f32).max(1.0);
    Ok(Some(Value::Float(sx)))
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.getNativeScaleY(I)F",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_native_scale_y<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(&(_, sy)) = ws.screen_scales.read().get(&screen)
    {
        return Ok(Some(Value::Float(sy)));
    }
    let s = screen_info_for_index(vm.as_ref(), screen);
    #[expect(clippy::cast_possible_truncation)]
    let sy = (s.scale_factor as f32).max(1.0);
    Ok(Some(Value::Float(sy)))
}

#[intrinsic_method("sun/awt/Win32GraphicsDevice.initDevice(I)V", Any)]
pub fn init_device<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = Win32AwtState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method("sun/awt/Win32GraphicsDevice.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.initNativeScale(I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init_native_scale<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let s = screen_info_for_index(vm.as_ref(), screen);
    #[expect(clippy::cast_possible_truncation)]
    let scale = (s.scale_factor as f32).max(1.0);
    win_state
        .screen_scales
        .write()
        .entry(screen)
        .or_insert((scale, scale));
    Ok(None)
}

#[intrinsic_method("sun/awt/Win32GraphicsDevice.isPixFmtSupported(II)Z", Any)]
pub fn is_pix_fmt_supported<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let pix_fmt_id = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::from(pix_fmt_id == 0 || pix_fmt_id == 1)))
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.makeColorModel(IZ)Ljava/awt/image/ColorModel;",
    Any
)]
pub async fn make_color_model<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _dynamic = parameters.pop_bool()?;
    let _screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let cm = thread
        .object(
            "java/awt/image/DirectColorModel",
            "IIII",
            &[
                Value::Int(24),
                Value::Int(0x00FF_0000),
                Value::Int(0x0000_FF00),
                Value::Int(0x0000_00FF),
            ],
        )
        .await?;
    Ok(Some(cm))
}

#[intrinsic_method(
    "sun/awt/Win32GraphicsDevice.setNativeScale(IFF)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_native_scale<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let scale_y = parameters.pop_float()?;
    let scale_x = parameters.pop_float()?;
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    if scale_x > 0.0 && scale_y > 0.0 {
        win_state
            .screen_scales
            .write()
            .insert(screen, (scale_x, scale_y));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_config_display_mode() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = config_display_mode(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Object(None),
                Value::Int(1280),
                Value::Int(720),
                Value::Int(32),
                Value::Int(60),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_enter_and_exit_full_screen_exclusive() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            enter_full_screen_exclusive(
                thread.clone(),
                Parameters::new(vec![Value::Int(0), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            exit_full_screen_exclusive(
                thread,
                Parameters::new(vec![Value::Int(0), Value::Object(None)]),
            )?,
            None
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_enum_display_modes() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = enum_display_modes(
            thread,
            Parameters::new(vec![Value::Int(0), Value::Object(None)]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_current_display_mode() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_current_display_mode(thread, Parameters::new(vec![Value::Int(0)])).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_pixel_configs_and_scales() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_default_pix_idimpl(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            Some(Value::Int(1))
        );
        assert_eq!(
            get_max_configs_impl(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            Some(Value::Int(1))
        );
        assert_eq!(
            is_pix_fmt_supported(
                thread.clone(),
                Parameters::new(vec![Value::Int(1), Value::Int(0)])
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            init_device(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            init_native_scale(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            set_native_scale(
                thread.clone(),
                Parameters::new(vec![Value::Int(0), Value::Float(1.5), Value::Float(1.5)]),
            )?,
            None
        );
        assert_eq!(
            get_native_scale_x(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            Some(Value::Float(1.5))
        );
        assert_eq!(
            get_native_scale_y(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            Some(Value::Float(1.5))
        );
        let cm = make_color_model(
            thread,
            Parameters::new(vec![Value::Int(0), Value::from(false)]),
        )
        .await?;
        assert!(cm.is_some());
        Ok(())
    }
}
