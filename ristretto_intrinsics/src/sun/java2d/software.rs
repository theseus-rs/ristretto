//! Pure-Rust software surface, compositing, clipping, and glyph blitting engine for headless
//! `Java2D` rendering loops and imaging pipelines.

#![forbid(unsafe_code)]

mod composite;
mod glyph;
mod pixel;
pub(crate) mod rasterizer;
mod surface;

pub(crate) use composite::{ClipRegion, CompositeOp, Sg2dDrawContext, blend_over_bg};
pub(crate) use glyph::{GlyphDrawMode, draw_glyph_list};
#[cfg(test)]
pub(crate) use pixel::PixelFormat;
pub(crate) use pixel::{premultiply_argb, unpremultiply_argb};
pub(crate) use surface::LcdGammaLut;
#[cfg(test)]
pub(crate) use surface::{BackingKind, DisplaySurfaceRef};
pub(crate) use surface::{SurfaceDesc, SurfaceWriter};

use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use rasterizer::ShapeSpanIteratorState;
use ristretto_classloader::Value;
use ristretto_types::{Result, VM};
use std::collections::VecDeque;
use std::sync::Arc;

/// Disposer function tags for `sun.java2d.DefaultDisposerRecord.invokeNativeDispose`.
pub(crate) const DISPOSE_BUFIMG_SD: i64 = 1;
pub(crate) const DISPOSE_SHAPE_SPAN_ITER: i64 = 2;
pub(crate) const DISPOSE_NATIVE_MEM: i64 = 3;

/// Metadata stored per `BufImgSurfaceData` handle allocated by `initRaster`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BufImgRasterMeta {
    pub offset: i32,
    pub bit_offset: i32,
    pub width: i32,
    pub height: i32,
    pub pix_stride: i32,
    pub scan_stride: i32,
}

/// Per-VM state for headless `Java2D` surfaces, span iterators, and JDK 8 Jules handles.
#[derive(Debug)]
pub(crate) struct Java2DState {
    next_id: AtomicI64,
    pub surfaces: RwLock<AHashMap<i64, BufImgRasterMeta>>,
    /// Bounded recent `BufImgSurfaceData` handle -> Java object cache for offscreen blit lookups.
    pub surface_objects: RwLock<VecDeque<(i64, Value)>>,
    pub span_iterators: RwLock<AHashMap<i64, ShapeSpanIteratorState>>,
    pub pixman_handles: RwLock<AHashMap<i64, ()>>,
}

impl Default for Java2DState {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(1),
            surfaces: RwLock::new(AHashMap::new()),
            surface_objects: RwLock::new(VecDeque::new()),
            span_iterators: RwLock::new(AHashMap::new()),
            pixman_handles: RwLock::new(AHashMap::new()),
        }
    }
}

impl Java2DState {
    /// Returns the per-VM `Java2DState` instance.
    ///
    /// # Errors
    ///
    /// Returns an error if the VM resource manager fails to initialize the state.
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Returns the per-VM `Java2DState` instance if already initialized.
    #[must_use]
    pub(crate) fn try_for_vm<V: VM + ?Sized>(vm: &V) -> Option<Arc<Self>> {
        vm.resource_manager().get::<Self>()
    }

    #[must_use]
    pub(crate) fn next_handle(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Records a `BufImgSurfaceData` Java reference in a bounded ring cache so buffered render
    /// queues (`MTL`/`OGL`) can resolve software `pData` handles even when not in `refSet`.
    pub(crate) fn register_surface_object(&self, handle: i64, surface_data: Value) {
        let mut cache = self.surface_objects.write();
        if let Some(pos) = cache.iter().position(|(h, _)| *h == handle) {
            cache.remove(pos);
        } else if cache.len() >= 256 {
            cache.pop_front();
        }
        cache.push_back((handle, surface_data));
    }

    /// Removes a disposed `BufImgSurfaceData` handle from the bounded ring cache.
    pub(crate) fn remove_surface_object(&self, handle: i64) {
        let mut cache = self.surface_objects.write();
        if let Some(pos) = cache.iter().position(|(h, _)| *h == handle) {
            cache.remove(pos);
        }
    }

    /// Looks up a recently registered `BufImgSurfaceData` Java object by its `pData` handle.
    #[must_use]
    pub(crate) fn lookup_surface_object(&self, handle: i64) -> Option<Value> {
        self.surface_objects
            .read()
            .iter()
            .rev()
            .find(|(h, _)| *h == handle)
            .map(|(_, v)| v.clone())
    }
}

/// Extracts a 6-element affine transform matrix `[m00, m10, m01, m11, m02, m12]` from
/// `java/awt/geom/AffineTransform`.
#[must_use]
pub(crate) fn extract_affine_transform(at: &Value) -> [f64; 6] {
    if at.is_null() {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let Ok(obj) = at.as_object_ref() else {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    };
    let m00 = obj
        .value("m00")
        .ok()
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(1.0);
    let m10 = obj
        .value("m10")
        .ok()
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(0.0);
    let m01 = obj
        .value("m01")
        .ok()
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(0.0);
    let m11 = obj
        .value("m11")
        .ok()
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(1.0);
    let m02 = obj
        .value("m02")
        .ok()
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(0.0);
    let m12 = obj
        .value("m12")
        .ok()
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(0.0);
    [m00, m10, m01, m11, m02, m12]
}

/// Inverts a 2D affine matrix `[m00, m10, m01, m11, m02, m12]`.
#[must_use]
pub(crate) fn invert_affine(m: [f64; 6]) -> Option<[f64; 6]> {
    let det = m[2].mul_add(-m[1], m[0] * m[3]);
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let i00 = m[3] * inv_det;
    let i10 = -m[1] * inv_det;
    let i01 = -m[2] * inv_det;
    let i11 = m[0] * inv_det;
    let i02 = -i01.mul_add(m[5], i00 * m[4]);
    let i12 = -i11.mul_add(m[5], i10 * m[4]);
    Some([i00, i10, i01, i11, i02, i12])
}
