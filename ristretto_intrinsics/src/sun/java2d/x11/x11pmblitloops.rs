use crate::sun::awt::display_state::{AwtDisplayState, SurfaceTarget};
use crate::sun::java2d::software::ClipRegion;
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

fn native_blit_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let dy = parameters.pop_int()?;
    let dx = parameters.pop_int()?;
    let sy = parameters.pop_int()?;
    let sx = parameters.pop_int()?;
    let clip_val = parameters.pop()?;
    let xgc = parameters.pop_long()?;
    let dst_data = parameters.pop_long()?;
    let src_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if w <= 0 || h <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let clip = if clip_val.is_null() {
        state.gcs.read().get(&xgc).and_then(|g| g.clip.clone())
    } else {
        Some(Arc::new(ClipRegion::from_region_value(&clip_val)?))
    };
    if clip.as_ref().is_some_and(|c| c.is_empty()) {
        return Ok(None);
    }
    let src_t = state.surfaces.read().get(&src_data).copied();
    let dst_t = state.surfaces.read().get(&dst_data).copied();
    if let (Some(st), Some(dt)) = (src_t, dst_t) {
        let s_draw = match st {
            SurfaceTarget::Window { handle } => handle,
            SurfaceTarget::Pixmap { id } => id,
        };
        let d_draw = match dt {
            SurfaceTarget::Window { handle } => handle,
            SurfaceTarget::Pixmap { id } => id,
        };
        if let Some(c) = clip {
            c.for_each_clipped_rect(
                dx,
                dy,
                dx.saturating_add(w),
                dy.saturating_add(h),
                |rx0, ry0, rx1, ry1| {
                    state.copy_drawable_area(
                        vm.as_ref(),
                        s_draw,
                        d_draw,
                        sx.saturating_add(rx0 - dx),
                        sy.saturating_add(ry0 - dy),
                        rx0,
                        ry0,
                        rx1 - rx0,
                        ry1 - ry0,
                    );
                },
            );
        } else {
            state.copy_drawable_area(vm.as_ref(), s_draw, d_draw, sx, sy, dx, dy, w, h);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/x11/X11PMBlitLoops.nativeBlit(JJJLsun/java2d/pipe/Region;IIIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_blit<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    native_blit_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11PMBlitLoops.updateBitmask(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Z)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn update_bitmask<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_color = parameters.pop_bool()?;
    let _dst = parameters.pop_reference()?;
    let _src = parameters.pop_reference()?;
    Ok(None)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11PMBlitLoops.nativeBlit(JJJLsun/java2d/pipe/Region;IIIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn native_blit_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    native_blit_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11PMBlitLoops.updateBitmask(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn update_bitmask_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    update_bitmask(thread, parameters)
}
