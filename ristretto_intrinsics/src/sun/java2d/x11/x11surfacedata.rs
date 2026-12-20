use crate::sun::awt::display_state::{AwtDisplayState, SurfaceTarget};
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

fn set_copy_mode_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let xgc = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(gc) = state.gcs.write().get_mut(&xgc)
    {
        gc.xor_mode = false;
    }
    Ok(None)
}

fn set_foreground_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pixel = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(gc) = state.gcs.write().get_mut(&xgc)
    {
        gc.foreground = pixel.cast_unsigned() | 0xFF00_0000;
    }
    Ok(None)
}

fn set_xor_mode_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let xgc = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(gc) = state.gcs.write().get_mut(&xgc)
    {
        gc.xor_mode = true;
    }
    Ok(None)
}

fn init_surface_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let drawable = parameters.pop_long()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let depth = parameters.pop_int()?;
    let this = parameters.pop()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;

    let w = u32::try_from(width.max(1)).unwrap_or(1);
    let h = u32::try_from(height.max(1)).unwrap_or(1);
    let target = if drawable != 0 {
        if state.pixmaps.read().contains_key(&drawable) {
            SurfaceTarget::Pixmap { id: drawable }
        } else {
            SurfaceTarget::Window { handle: drawable }
        }
    } else {
        let pix = state.create_pixmap(w, h, depth);
        SurfaceTarget::Pixmap { id: pix }
    };

    if !this.is_null() {
        let existing_p_data = this
            .as_object_ref()?
            .value("pData")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        let p_data = if existing_p_data != 0 {
            existing_p_data
        } else {
            state.next_handle()
        };
        state.surfaces.write().insert(p_data, target);
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(p_data));
        let _ = obj.set_value("valid", Value::from(true));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.XSetCopyMode(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_set_copy_mode<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_copy_mode_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.XSetForeground(JI)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_set_foreground<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_foreground_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.XSetXorMode(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_set_xor_mode<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_xor_mode_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.initIDs(Ljava/lang/Class;Z)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _try_dga = parameters.pop_bool()?;
    let _xor_comp = parameters.pop_reference()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.initSurface(IIIJ)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn init_surface<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_surface_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.isDgaAvailable()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn is_dga_available<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.isShmPMAvailable()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn is_shm_pm_available<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.initIDs(Ljava/lang/Class;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init_ids_linux_ge_v11_v1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _xor_comp = parameters.pop_reference()?;
    Ok(None)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.XSetCopyMode(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xset_copy_mode_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_copy_mode_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.XSetForeground(JI)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xset_foreground_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_foreground_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.XSetXorMode(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xset_xor_mode_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_xor_mode_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.initSurface(IIIJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init_surface_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    init_surface_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11SurfaceData.isShmPMAvailable()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_shm_pmavailable_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}
