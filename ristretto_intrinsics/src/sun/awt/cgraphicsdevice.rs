use crate::sun::lwawt::macosx::lwctoolkit::{DisplayModeOverride, MacOsAwtState};
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, NotEqual};
use ristretto_classfile::{JAVA_8, JAVA_11};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

async fn build_display_mode<T: Thread + 'static>(
    thread: &Arc<T>,
    display_id: i32,
) -> Result<Value> {
    let vm = thread.vm()?;
    let mode_override = MacOsAwtState::try_for_vm(vm.as_ref())
        .and_then(|s| s.display_modes.read().get(&display_id).copied());
    let (w, h, bpp, rate) = if let Some(ov) = mode_override {
        (ov.width, ov.height, ov.bit_depth, ov.refresh_rate)
    } else {
        let screen = MacOsAwtState::screen_for_display_id(vm.as_ref(), display_id);
        (
            screen.width,
            screen.height,
            screen.bit_depth,
            screen.refresh_rate,
        )
    };
    thread
        .object(
            "java/awt/DisplayMode",
            "IIII",
            &[
                Value::Int(w.cast_signed()),
                Value::Int(h.cast_signed()),
                Value::Int(bpp.cast_signed()),
                Value::Int(rate.cast_signed()),
            ],
        )
        .await
}

#[intrinsic_method(
    "sun/awt/CGraphicsDevice.nativeGetBounds(I)Ljava/awt/geom/Rectangle2D;",
    GreaterThan(JAVA_8)
)]
pub async fn native_get_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let screen = MacOsAwtState::screen_for_display_id(vm.as_ref(), display_id);
    let rect = thread
        .object(
            "java/awt/geom/Rectangle2D$Double",
            "DDDD",
            &[
                Value::Double(f64::from(screen.x)),
                Value::Double(f64::from(screen.y)),
                Value::Double(f64::from(screen.width)),
                Value::Double(f64::from(screen.height)),
            ],
        )
        .await?;
    Ok(Some(rect))
}

#[intrinsic_method(
    "sun/awt/CGraphicsDevice.nativeGetDisplayMode(I)Ljava/awt/DisplayMode;",
    Any
)]
pub async fn native_get_display_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let dm = build_display_mode(&thread, display_id).await?;
    Ok(Some(dm))
}

#[intrinsic_method(
    "sun/awt/CGraphicsDevice.nativeGetDisplayModes(I)[Ljava/awt/DisplayMode;",
    Any
)]
pub async fn native_get_display_modes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let dm = build_display_mode(&thread, display_id).await?;
    let vm = thread.vm()?;
    let arr_class = vm.class("[Ljava/awt/DisplayMode;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((arr_class, vec![dm]))?,
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method("sun/awt/CGraphicsDevice.nativeGetScaleFactor(I)D", Any)]
pub fn native_get_scale_factor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let screen = MacOsAwtState::screen_for_display_id(vm.as_ref(), display_id);
    Ok(Some(Value::Double(screen.scale_factor.max(1.0))))
}

#[intrinsic_method(
    "sun/awt/CGraphicsDevice.nativeGetScreenInsets(I)Ljava/awt/Insets;",
    Any
)]
pub async fn native_get_screen_insets<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let screen = MacOsAwtState::screen_for_display_id(vm.as_ref(), display_id);
    let insets = thread
        .object(
            "java/awt/Insets",
            "IIII",
            &[
                Value::Int(screen.insets.top),
                Value::Int(screen.insets.left),
                Value::Int(screen.insets.bottom),
                Value::Int(screen.insets.right),
            ],
        )
        .await?;
    Ok(Some(insets))
}

#[intrinsic_method("sun/awt/CGraphicsDevice.nativeGetXResolution(I)D", Any)]
pub fn native_get_x_resolution<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let screen = MacOsAwtState::screen_for_display_id(vm.as_ref(), display_id);
    Ok(Some(Value::Double(f64::from(screen.dpi.max(72)))))
}

#[intrinsic_method("sun/awt/CGraphicsDevice.nativeGetYResolution(I)D", Any)]
pub fn native_get_y_resolution<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let screen = MacOsAwtState::screen_for_display_id(vm.as_ref(), display_id);
    Ok(Some(Value::Double(f64::from(screen.dpi.max(72)))))
}

#[intrinsic_method("sun/awt/CGraphicsDevice.nativeResetDisplayMode()V", NotEqual(JAVA_11))]
pub fn native_reset_display_mode<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(state) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        state.display_modes.write().clear();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/CGraphicsDevice.nativeSetDisplayMode(IIIII)V", Any)]
pub fn native_set_display_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let refrate = parameters.pop_int()?;
    let bpp = parameters.pop_int()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let state = MacOsAwtState::for_vm(vm.as_ref())?;
    state.display_modes.write().insert(
        display_id,
        DisplayModeOverride {
            width: u32::try_from(w.max(1)).unwrap_or(1),
            height: u32::try_from(h.max(1)).unwrap_or(1),
            bit_depth: u32::try_from(bpp.max(1)).unwrap_or(32),
            refresh_rate: u32::try_from(refrate.max(0)).unwrap_or(60),
        },
    );
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_native_get_bounds() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let val = native_get_bounds(thread, Parameters::new(vec![Value::Int(1)]))
            .await?
            .expect("bounds");
        assert!(!val.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_native_get_display_mode() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let val = native_get_display_mode(thread, Parameters::new(vec![Value::Int(1)]))
            .await?
            .expect("mode");
        assert!(!val.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_native_get_display_modes() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let val = native_get_display_modes(thread, Parameters::new(vec![Value::Int(1)]))
            .await?
            .expect("modes");
        assert!(!val.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_native_get_scale_factor() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_get_scale_factor(thread, Parameters::new(vec![Value::Int(1)]))?,
            Some(Value::Double(1.0))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_native_get_screen_insets() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let val = native_get_screen_insets(thread, Parameters::new(vec![Value::Int(1)]))
            .await?
            .expect("insets");
        assert!(!val.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_native_resolution_and_mode_set() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_get_x_resolution(thread.clone(), Parameters::new(vec![Value::Int(1)]))?,
            Some(Value::Double(96.0))
        );
        assert_eq!(
            native_get_y_resolution(thread.clone(), Parameters::new(vec![Value::Int(1)]))?,
            Some(Value::Double(96.0))
        );
        assert_eq!(
            native_set_display_mode(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(1),
                    Value::Int(1024),
                    Value::Int(768),
                    Value::Int(32),
                    Value::Int(60),
                ]),
            )?,
            None
        );
        assert_eq!(
            native_reset_display_mode(thread, Parameters::default())?,
            None
        );
        Ok(())
    }
}
