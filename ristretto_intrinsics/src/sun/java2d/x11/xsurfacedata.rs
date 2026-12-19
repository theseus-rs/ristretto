use crate::sun::awt::display_state::{AwtDisplayState, X11GcState};
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn create_gc_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_xs_data = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let gc_id = state.next_handle();
    state.gcs.write().insert(
        gc_id,
        X11GcState {
            drawable: p_xs_data,
            ..X11GcState::default()
        },
    );
    Ok(Some(Value::Long(gc_id)))
}

fn init_ops_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _depth = parameters.pop_int()?;
    let _gc = parameters.pop()?;
    let peer = parameters.pop()?;
    let this = parameters.pop()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;

    let drawable = if peer.is_null() {
        0
    } else {
        let obj = peer.as_object_ref()?;
        obj.value("contentWindow")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .filter(|&w| w != 0)
            .or_else(|| obj.value("window").ok()?.as_i64().ok())
            .unwrap_or(0)
    };

    let p_data = if drawable != 0 {
        state.register_surface_for_drawable(drawable)
    } else {
        state.next_handle()
    };

    if !this.is_null() {
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(p_data));
        let _ = obj.set_value("valid", Value::from(true));
    }
    Ok(None)
}

fn flush_native_surface_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        if let Some(sd) = this
            && !sd.is_null()
            && let Ok(obj) = sd.as_object_ref()
            && let Ok(p_data) = obj.value("pData").and_then(|v| v.as_i64())
            && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(crate::sun::awt::display_state::SurfaceTarget::Window { handle }) =
                state.surfaces.read().get(&p_data).copied()
            && let Some((wid, _, _, _, _)) = state.resolve_window_target(handle)
        {
            backend.flush(Some(wid));
            return Ok(None);
        }
        backend.flush(None);
    }
    Ok(None)
}

fn is_drawable_valid_impl(mut parameters: Parameters) -> Value {
    let this = parameters.pop().ok();
    let valid = this
        .and_then(|v| {
            if v.is_null() {
                return None;
            }
            let obj = v.as_object_ref().ok()?;
            obj.value("valid").ok()?.as_bool().ok()
        })
        .unwrap_or(true);
    Value::from(valid)
}

fn set_invalid_impl(mut parameters: Parameters) {
    if let Ok(this) = parameters.pop()
        && !this.is_null()
        && let Ok(mut obj) = this.as_object_mut()
    {
        let _ = obj.set_value("valid", Value::from(false));
    }
}

#[intrinsic_method("sun/java2d/x11/XSurfaceData.XCreateGC(J)J", LessThanOrEqual(JAVA_8))]
pub fn x_create_gc<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    create_gc_impl(&thread, parameters)
}

#[intrinsic_method("sun/java2d/x11/XSurfaceData.XResetClip(J)V", LessThanOrEqual(JAVA_8))]
pub fn x_reset_clip<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let xgc = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(gc) = state.gcs.write().get_mut(&xgc)
    {
        gc.clip = None;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.XSetClip(JIIIILsun/java2d/pipe/Region;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_set_clip<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let complex_clip = parameters.pop()?;
    let hi_y = parameters.pop_int()?;
    let hi_x = parameters.pop_int()?;
    let lo_y = parameters.pop_int()?;
    let lo_x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let clip = if complex_clip.is_null() {
        crate::sun::java2d::software::ClipRegion {
            lox: lo_x,
            loy: lo_y,
            hix: hi_x,
            hiy: hi_y,
            rects: None,
        }
    } else {
        crate::sun::java2d::software::ClipRegion::from_region_value(&complex_clip)?
    };
    if let Some(gc) = state.gcs.write().get_mut(&xgc) {
        gc.clip = Some(Arc::new(clip));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.XSetGraphicsExposures(JZ)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_set_graphics_exposures<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _need_exposures = parameters.pop_bool()?;
    let _xgc = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.flushNativeSurface()V",
    LessThanOrEqual(JAVA_8)
)]
pub fn flush_native_surface<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flush_native_surface_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.initOps(Lsun/awt/X11ComponentPeer;Lsun/awt/X11GraphicsConfig;I)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn init_ops<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_ops_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.isDrawableValid()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn is_drawable_valid<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(is_drawable_valid_impl(parameters)))
}

#[intrinsic_method("sun/java2d/x11/XSurfaceData.setInvalid()V", LessThanOrEqual(JAVA_8))]
pub fn set_invalid<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_invalid_impl(parameters);
    Ok(None)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.XCreateGC(J)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xcreate_gc_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    create_gc_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.XResetClip(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xreset_clip_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    x_reset_clip(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.XSetClip(JIIIILsun/java2d/pipe/Region;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xset_clip_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    x_set_clip(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.XSetGraphicsExposures(JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xset_graphics_exposures_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    x_set_graphics_exposures(thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.flushNativeSurface()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn flush_native_surface_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flush_native_surface_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.initOps(Lsun/awt/X11ComponentPeer;Lsun/awt/X11GraphicsConfig;I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init_ops_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_ops_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.isDrawableValid()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_drawable_valid_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(is_drawable_valid_impl(parameters)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/XSurfaceData.setInvalid()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_invalid_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_invalid_impl(parameters);
    Ok(None)
}
