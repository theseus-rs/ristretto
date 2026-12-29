//! Pure-Rust software execution backend for `OpenJDK`'s `BufferedOpCodes` render queue
//! (`sun.java2d.metal.MTL*` and `sun.java2d.opengl.{CGL*,OGL*}`).
//!
//! Translates buffered `Java2D` command streams (`RenderBuffer`), Metal/OpenGL layer surfaces,
//! and offscreen render-to-texture surfaces onto `AwtDisplayState` windows/pixmaps and the shared
//! `sun.java2d.software` rasterization engine.

#![forbid(unsafe_code)]

use crate::sun::awt::display_state::{AwtDisplayState, SurfaceTarget};
use crate::sun::font::strikecache;
use crate::sun::java2d::software::rasterizer::{
    ArgbBuffer, INTERP_BICUBIC, INTERP_BILINEAR, INTERP_NEAREST, bresenham_line,
    offset_parallelogram, parallelogram_aa_coverage, parallelogram_bounds, point_in_parallelogram,
};
use crate::sun::java2d::software::{
    ClipRegion, CompositeOp, Java2DState, LcdGammaLut, SurfaceDesc, SurfaceWriter, invert_affine,
    unpremultiply_argb,
};
#[cfg(target_os = "macos")]
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicI32, AtomicI64, Ordering};
use ristretto_classloader::{FlatReference, Value};
use ristretto_types::{Rect, Result, VM};
use std::sync::Arc;

// `sun.java2d.pipe.BufferedOpCodes` constants.
const OP_DRAW_LINE: i32 = 10;
const OP_DRAW_RECT: i32 = 11;
const OP_DRAW_POLY: i32 = 12;
const OP_DRAW_PIXEL: i32 = 13;
const OP_DRAW_SCANLINES: i32 = 14;
const OP_DRAW_PARALLELOGRAM: i32 = 15;
const OP_DRAW_AAPARALLELOGRAM: i32 = 16;
const OP_FILL_RECT: i32 = 20;
const OP_FILL_SPANS: i32 = 21;
const OP_FILL_PARALLELOGRAM: i32 = 22;
const OP_FILL_AAPARALLELOGRAM: i32 = 23;
const OP_COPY_AREA: i32 = 30;
const OP_BLIT: i32 = 31;
const OP_MASK_FILL: i32 = 32;
const OP_MASK_BLIT: i32 = 33;
const OP_SURFACE_TO_SW_BLIT: i32 = 34;
const OP_DRAW_GLYPH_LIST: i32 = 40;
const OP_SET_RECT_CLIP: i32 = 51;
const OP_BEGIN_SHAPE_CLIP: i32 = 52;
const OP_SET_SHAPE_CLIP_SPANS: i32 = 53;
const OP_END_SHAPE_CLIP: i32 = 54;
const OP_RESET_CLIP: i32 = 55;
const OP_SET_ALPHA_COMPOSITE: i32 = 56;
const OP_SET_XOR_COMPOSITE: i32 = 57;
const OP_RESET_COMPOSITE: i32 = 58;
const OP_SET_TRANSFORM: i32 = 59;
const OP_RESET_TRANSFORM: i32 = 60;
const OP_SET_SURFACES: i32 = 70;
const OP_SET_SCRATCH_SURFACE: i32 = 71;
const OP_FLUSH_SURFACE: i32 = 72;
const OP_DISPOSE_SURFACE: i32 = 73;
const OP_DISPOSE_CONFIG: i32 = 74;
const OP_INVALIDATE_CONTEXT: i32 = 75;
const OP_SYNC: i32 = 76;
const OP_RESTORE_DEVICES: i32 = 77;
const OP_SWAP_BUFFERS: i32 = 80;
const OP_NOOP: i32 = 90;
const OP_RESET_PAINT: i32 = 100;
const OP_SET_COLOR: i32 = 101;
const OP_SET_GRADIENT_PAINT: i32 = 102;
const OP_SET_LINEAR_GRADIENT_PAINT: i32 = 103;
const OP_SET_RADIAL_GRADIENT_PAINT: i32 = 104;
const OP_SET_TEXTURE_PAINT: i32 = 105;
const OP_ENABLE_CONVOLVE_OP: i32 = 120;
const OP_DISABLE_CONVOLVE_OP: i32 = 121;
const OP_ENABLE_RESCALE_OP: i32 = 122;
const OP_DISABLE_RESCALE_OP: i32 = 123;
const OP_ENABLE_LOOKUP_OP: i32 = 124;
const OP_DISABLE_LOOKUP_OP: i32 = 125;

/// `AlphaComposite.SRC` rule constant.
const RULE_SRC: i32 = 2;
/// `AlphaComposite.SRC_OVER` rule constant.
const RULE_SRC_OVER: i32 = 3;

/// Default maximum texture dimension advertised by software Metal/OpenGL configs.
pub(crate) const MAX_TEXTURE_SIZE: i32 = 8192;

/// Software `OGLContextCaps` bitmask advertised by `CGLGraphicsConfig.getOGLCapabilities`:
/// `CAPS_RT_PLAIN_ALPHA | CAPS_RT_TEXTURE_ALPHA | CAPS_RT_TEXTURE_OPAQUE | CAPS_MULTITEXTURE |`
/// `CAPS_TEXNONPOW2 | CAPS_TEXNONSQUARE | CAPS_PS20 | CAPS_PS30 | CAPS_DOUBLEBUFFERED |`
/// `CAPS_EXT_LCD_SHADER | CAPS_EXT_GRAD_SHADER`.
pub(crate) const SOFTWARE_OGL_CAPS: i32 =
    2 | 4 | 8 | 16 | 32 | 64 | 128 | 256 | 65_536 | 131_072 | 524_288;

/// `GL_TEXTURE_2D` constant returned by `OGLSurfaceData.getTextureTarget`.
pub(crate) const GL_TEXTURE_2D: i32 = 0x0DE1;

/// Tracked macOS `MTLLayer` / `CGLLayer` metadata.
#[derive(Clone, Debug)]
pub(crate) struct MacLayerRecord {
    pub scale: f64,
    pub inset_top: i32,
    pub inset_left: i32,
    pub opaque: bool,
    pub surface_p_data: i64,
}

impl Default for MacLayerRecord {
    fn default() -> Self {
        Self {
            scale: 1.0,
            inset_top: 0,
            inset_left: 0,
            opaque: true,
            surface_p_data: 0,
        }
    }
}

/// Tracked accelerated `MTLSurfaceData` / `CGLSurfaceData` surface metadata.
#[derive(Clone, Debug)]
pub(crate) struct AccelSurfaceRecord {
    pub config_info: i64,
    pub peer_data: i64,
    pub layer_ptr: i64,
    pub x_offset: i32,
    pub y_offset: i32,
    pub width: u32,
    pub height: u32,
    pub is_opaque: bool,
    pub texture_id: i32,
    pub pixmap_id: Option<i64>,
}

/// Active paint in the buffered render queue context.
#[derive(Clone, Debug)]
enum BufferedPaint {
    Color(u32),
    Gradient {
        cyclic: bool,
        p0: f64,
        p1: f64,
        p3: f64,
        argb1: u32,
        argb2: u32,
    },
    LinearGradient {
        cycle_method: i32,
        p0: f64,
        p1: f64,
        p3: f64,
        fractions: Vec<f32>,
        argb_stops: Vec<u32>,
    },
    RadialGradient {
        cycle_method: i32,
        m00: f64,
        m01: f64,
        m02: f64,
        m10: f64,
        m11: f64,
        m12: f64,
        focus_x: f64,
        fractions: Vec<f32>,
        argb_stops: Vec<u32>,
    },
    Texture {
        src_ops: i64,
        filter: bool,
        xp0: f64,
        xp1: f64,
        xp3: f64,
        yp0: f64,
        yp1: f64,
        yp3: f64,
    },
}

impl Default for BufferedPaint {
    fn default() -> Self {
        Self::Color(0xFF_00_00_00)
    }
}

/// Persisted buffered render queue graphics context state across flushes.
#[derive(Clone, Debug)]
struct BufferedContextState {
    src_ops: i64,
    dst_ops: i64,
    clip: ClipRegion,
    building_shape_clip: bool,
    shape_clip_rects: Vec<[i32; 4]>,
    composite: CompositeOp,
    transform: [f64; 6],
    has_transform: bool,
    paint: BufferedPaint,
}

impl Default for BufferedContextState {
    fn default() -> Self {
        Self {
            src_ops: 0,
            dst_ops: 0,
            clip: ClipRegion::unbounded(),
            building_shape_clip: false,
            shape_clip_rects: Vec::new(),
            composite: CompositeOp::default(),
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            has_transform: false,
            paint: BufferedPaint::default(),
        }
    }
}

impl BufferedContextState {
    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Per-VM state for the software-emulated Metal/OpenGL buffered rendering pipeline.
#[derive(Debug)]
pub(crate) struct BufferedPipelineState {
    next_surface_id: AtomicI64,
    next_layer_id: AtomicI64,
    next_config_id: AtomicI64,
    next_texture_id: AtomicI32,
    pub layers: RwLock<AHashMap<i64, MacLayerRecord>>,
    pub surfaces: RwLock<AHashMap<i64, AccelSurfaceRecord>>,
    context: RwLock<BufferedContextState>,
}

impl Default for BufferedPipelineState {
    fn default() -> Self {
        Self {
            // Distinct positive 32-bit-safe handle ranges so handles never collide with
            // `Java2DState` (1..) or `AwtDisplayState` (0x100..).
            next_surface_id: AtomicI64::new(0x1000_0000),
            next_layer_id: AtomicI64::new(0x2000_0000),
            next_config_id: AtomicI64::new(0x3000_0000),
            next_texture_id: AtomicI32::new(1),
            layers: RwLock::new(AHashMap::new()),
            surfaces: RwLock::new(AHashMap::new()),
            context: RwLock::new(BufferedContextState::default()),
        }
    }
}

impl BufferedPipelineState {
    /// Returns (or initializes) the per-VM [`BufferedPipelineState`].
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Returns the per-VM [`BufferedPipelineState`] if already initialized.
    #[must_use]
    pub(crate) fn try_for_vm<V: VM + ?Sized>(vm: &V) -> Option<Arc<Self>> {
        vm.resource_manager().get::<Self>()
    }

    #[must_use]
    pub(crate) fn next_config_handle(&self) -> i64 {
        self.next_config_id.fetch_add(1, Ordering::Relaxed)
    }

    #[must_use]
    pub(crate) fn next_layer_handle(&self) -> i64 {
        self.next_layer_id.fetch_add(1, Ordering::Relaxed)
    }

    #[must_use]
    pub(crate) fn next_surface_handle(&self) -> i64 {
        self.next_surface_id.fetch_add(1, Ordering::Relaxed)
    }

    #[must_use]
    pub(crate) fn next_texture_id(&self) -> i32 {
        self.next_texture_id.fetch_add(1, Ordering::Relaxed)
    }
}

/// Allocates a new non-zero graphics config info handle for Metal or CGL.
pub(crate) fn create_config_info<V: VM + ?Sized>(vm: &V) -> Result<i64> {
    let pipe = BufferedPipelineState::for_vm(vm)?;
    Ok(pipe.next_config_handle())
}

/// Allocates a new macOS layer record (`MTLLayer` / `CGLLayer`).
pub(crate) fn create_layer<V: VM + ?Sized>(vm: &V) -> Result<i64> {
    let pipe = BufferedPipelineState::for_vm(vm)?;
    let ptr = pipe.next_layer_handle();
    pipe.layers.write().insert(ptr, MacLayerRecord::default());
    Ok(ptr)
}

/// Updates the scale factor of a macOS layer.
pub(crate) fn set_layer_scale<V: VM + ?Sized>(vm: &V, layer_ptr: i64, scale: f64) {
    if layer_ptr == 0 {
        return;
    }
    if let Some(pipe) = BufferedPipelineState::try_for_vm(vm)
        && let Some(layer) = pipe.layers.write().get_mut(&layer_ptr)
    {
        layer.scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
    }
}

/// Updates the insets of a macOS layer.
pub(crate) fn set_layer_insets<V: VM + ?Sized>(vm: &V, layer_ptr: i64, top: i32, left: i32) {
    if layer_ptr == 0 {
        return;
    }
    if let Some(pipe) = BufferedPipelineState::try_for_vm(vm)
        && let Some(layer) = pipe.layers.write().get_mut(&layer_ptr)
    {
        layer.inset_top = top;
        layer.inset_left = left;
    }
}

/// Updates the opaqueness flag of a macOS layer.
pub(crate) fn set_layer_opaque<V: VM + ?Sized>(vm: &V, layer_ptr: i64, opaque: bool) {
    if layer_ptr == 0 {
        return;
    }
    if let Some(pipe) = BufferedPipelineState::try_for_vm(vm)
        && let Some(layer) = pipe.layers.write().get_mut(&layer_ptr)
    {
        layer.opaque = opaque;
    }
}

/// Resolves a macOS `layer_ptr` (`MTLLayer` / `CGLLayer`) or `peer_data` (`NSView`) to its
/// attached `ns_window_ptr`, if any.
#[cfg(target_os = "macos")]
fn resolve_surface_window<V: VM + ?Sized>(vm: &V, layer_ptr: i64, peer_data: i64) -> Option<i64> {
    if layer_ptr == 0 && peer_data == 0 {
        return None;
    }
    let mac = MacOsAwtState::try_for_vm(vm)?;
    let views = mac.ns_views.read();
    if layer_ptr != 0
        && let Some(ns_win) = views.values().find_map(|v| {
            (v.window_layer_ptr == layer_ptr && v.ns_window_ptr != 0).then_some(v.ns_window_ptr)
        })
    {
        return Some(ns_win);
    }
    if peer_data != 0
        && let Some(v) = views.get(&peer_data)
        && v.ns_window_ptr != 0
    {
        return Some(v.ns_window_ptr);
    }
    None
}

/// Resolves a macOS `layer_ptr` (`MTLLayer` / `CGLLayer`) or `peer_data` (`NSView`) to its
/// attached `ns_window_ptr`, if any.
#[cfg(not(target_os = "macos"))]
const fn resolve_surface_window<V: VM + ?Sized>(
    _vm: &V,
    _layer_ptr: i64,
    _peer_data: i64,
) -> Option<i64> {
    None
}

/// Ensures `awt.surfaces[p_data]` points to the live `NSWindow` when `layer_ptr` or `peer_data` is
/// bound to one.
fn sync_surface_target<V: VM + ?Sized>(vm: &V, p_data: i64) {
    let Some(pipe) = BufferedPipelineState::try_for_vm(vm) else {
        return;
    };
    let Some(awt) = AwtDisplayState::try_for_vm(vm) else {
        return;
    };
    let Some(rec) = pipe.surfaces.read().get(&p_data).cloned() else {
        return;
    };
    if let Some(ns_win) = resolve_surface_window(vm, rec.layer_ptr, rec.peer_data) {
        awt.surfaces
            .write()
            .insert(p_data, SurfaceTarget::Window { handle: ns_win });
    }
}

/// Associates a `MTLSurfaceData` or `CGLSurfaceData` with its owning `MTLLayer` / `CGLLayer`.
pub(crate) fn validate_layer<V: VM + ?Sized>(
    vm: &V,
    layer_ptr: i64,
    surface_data: &Value,
) -> Result<()> {
    if layer_ptr == 0 {
        return Ok(());
    }
    let p_data = if surface_data.is_null() {
        0
    } else {
        surface_data
            .as_object_ref()?
            .value("pData")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0)
    };
    let pipe = BufferedPipelineState::for_vm(vm)?;
    {
        let mut layers = pipe.layers.write();
        let layer = layers.entry(layer_ptr).or_default();
        layer.surface_p_data = p_data;
    }
    if p_data != 0 {
        if let Some(rec) = pipe.surfaces.write().get_mut(&p_data) {
            rec.layer_ptr = layer_ptr;
        }
        sync_surface_target(vm, p_data);
    }
    Ok(())
}

/// Flushes a macOS layer's window surface to the display backend.
pub(crate) fn blit_layer_texture<V: VM + ?Sized>(vm: &V, layer_ptr: i64) {
    if layer_ptr == 0 {
        return;
    }
    let Some(ns_win) = resolve_surface_window(vm, layer_ptr, 0) else {
        return;
    };
    if let Some(awt) = AwtDisplayState::try_for_vm(vm) {
        awt.mark_drawable_dirty(vm, ns_win, None);
    }
}

/// Initializes native ops (`SurfaceData.pData`) for a `MTLSurfaceData` or `CGLSurfaceData`.
#[expect(clippy::too_many_arguments)]
pub(crate) fn init_surface_ops<V: VM + ?Sized>(
    vm: &V,
    this_sd: &Value,
    config_info: i64,
    peer_data: i64,
    layer_ptr: i64,
    x_offset: i32,
    y_offset: i32,
    is_opaque: bool,
) -> Result<i64> {
    let awt = AwtDisplayState::for_vm(vm)?;
    let pipe = BufferedPipelineState::for_vm(vm)?;
    let p_data = pipe.next_surface_handle();
    let texture_id = pipe.next_texture_id();

    let (target, pixmap_id) = if let Some(ns_win) = resolve_surface_window(vm, layer_ptr, peer_data)
    {
        (SurfaceTarget::Window { handle: ns_win }, None)
    } else {
        let pix = awt.create_pixmap(1, 1, 32);
        if !is_opaque && let Some(p) = awt.pixmaps.write().get_mut(&pix) {
            p.pixels.fill(0);
        }
        (SurfaceTarget::Pixmap { id: pix }, Some(pix))
    };

    awt.surfaces.write().insert(p_data, target);
    pipe.surfaces.write().insert(
        p_data,
        AccelSurfaceRecord {
            config_info,
            peer_data,
            layer_ptr,
            x_offset,
            y_offset,
            width: 1,
            height: 1,
            is_opaque,
            texture_id,
            pixmap_id,
        },
    );

    if !this_sd.is_null() {
        let mut obj = this_sd.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(p_data));
        let _ = obj.set_value("valid", Value::from(true));
    }
    Ok(p_data)
}

/// Allocates or resizes the software pixel backing for an accelerated texture/RTT/FBO surface and
/// updates `nativeWidth`/`nativeHeight` on the Java `SurfaceData` object.
pub(crate) fn init_surface_backing<V: VM + ?Sized>(
    vm: &V,
    this_sd: &Value,
    p_data: i64,
    is_opaque: bool,
    width: i32,
    height: i32,
) -> Result<bool> {
    if p_data == 0 || width <= 0 || height <= 0 {
        return Ok(false);
    }
    let w = u32::try_from(width).unwrap_or(1).max(1);
    let h = u32::try_from(height).unwrap_or(1).max(1);
    let awt = AwtDisplayState::for_vm(vm)?;
    let pipe = BufferedPipelineState::for_vm(vm)?;

    let (layer_ptr, peer_data) = {
        let mut surfaces = pipe.surfaces.write();
        let rec = surfaces
            .entry(p_data)
            .or_insert_with(|| AccelSurfaceRecord {
                config_info: 0,
                peer_data: 0,
                layer_ptr: 0,
                x_offset: 0,
                y_offset: 0,
                width: w,
                height: h,
                is_opaque,
                texture_id: pipe.next_texture_id(),
                pixmap_id: None,
            });
        rec.width = w;
        rec.height = h;
        rec.is_opaque = is_opaque;
        (rec.layer_ptr, rec.peer_data)
    };

    if let Some(ns_win) = resolve_surface_window(vm, layer_ptr, peer_data) {
        awt.surfaces
            .write()
            .insert(p_data, SurfaceTarget::Window { handle: ns_win });
    } else {
        let existing_pix = pipe.surfaces.read().get(&p_data).and_then(|r| r.pixmap_id);
        let fill_color = if is_opaque { 0xFF_00_00_00 } else { 0 };
        let pix_id = if let Some(pid) = existing_pix {
            if let Some(pix) = awt.pixmaps.write().get_mut(&pid) {
                pix.width = w;
                pix.height = h;
                pix.pixels = vec![fill_color; (w as usize).saturating_mul(h as usize)];
                pid
            } else {
                let npid = awt.create_pixmap(w, h, 32);
                if let Some(p) = awt.pixmaps.write().get_mut(&npid) {
                    p.pixels.fill(fill_color);
                }
                npid
            }
        } else {
            let npid = awt.create_pixmap(w, h, 32);
            if let Some(p) = awt.pixmaps.write().get_mut(&npid) {
                p.pixels.fill(fill_color);
            }
            npid
        };
        if let Some(rec) = pipe.surfaces.write().get_mut(&p_data) {
            rec.pixmap_id = Some(pix_id);
        }
        awt.surfaces
            .write()
            .insert(p_data, SurfaceTarget::Pixmap { id: pix_id });
    }

    if !this_sd.is_null() {
        let mut obj = this_sd.as_object_mut()?;
        let _ = obj.set_value("nativeWidth", Value::Int(width));
        let _ = obj.set_value("nativeHeight", Value::Int(height));
    }
    Ok(true)
}

/// Initializes a flip backbuffer surface (succeeds when `p_data != 0`).
#[must_use]
pub(crate) fn init_flip_backbuffer(p_data: i64) -> bool {
    p_data != 0
}

/// Clears the window association on a disposed/invalidated `MTLSurfaceData` or `CGLSurfaceData`.
pub(crate) fn clear_window<V: VM + ?Sized>(vm: &V, this_sd: &Value) -> Result<()> {
    if this_sd.is_null() {
        return Ok(());
    }
    let p_data = this_sd
        .as_object_ref()?
        .value("pData")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0);
    if p_data != 0
        && let Some(pipe) = BufferedPipelineState::try_for_vm(vm)
        && let Some(rec) = pipe.surfaces.write().get_mut(&p_data)
    {
        rec.layer_ptr = 0;
    }
    Ok(())
}

/// Updates bounds/opaque state on legacy JDK 8/11 `CGLSurfaceData.validate`.
pub(crate) fn validate_cgl_window_surface<V: VM + ?Sized>(
    vm: &V,
    this_sd: &Value,
    x_offset: i32,
    y_offset: i32,
    width: i32,
    height: i32,
    is_opaque: bool,
) -> Result<()> {
    if this_sd.is_null() {
        return Ok(());
    }
    let p_data = this_sd
        .as_object_ref()?
        .value("pData")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0);
    if p_data != 0
        && let Some(pipe) = BufferedPipelineState::try_for_vm(vm)
        && let Some(rec) = pipe.surfaces.write().get_mut(&p_data)
    {
        rec.x_offset = x_offset;
        rec.y_offset = y_offset;
        rec.width = u32::try_from(width.max(1)).unwrap_or(1);
        rec.height = u32::try_from(height.max(1)).unwrap_or(1);
        rec.is_opaque = is_opaque;
    }
    Ok(())
}

/// Returns the software texture ID for a surface `pData`.
#[must_use]
pub(crate) fn get_texture_id<V: VM + ?Sized>(vm: &V, p_data: i64) -> i32 {
    if p_data == 0 {
        return 0;
    }
    BufferedPipelineState::try_for_vm(vm)
        .and_then(|pipe| pipe.surfaces.read().get(&p_data).map(|r| r.texture_id))
        .unwrap_or(0)
}

/// Collects any `SurfaceData` objects held alive inside `RenderQueue.refSet` (`HashSet`) mapped by
/// their `pData` handle so `BLIT` and `SURFACE_TO_SW_BLIT` can access software `BufImgSurfaceData`
/// rasters directly.
fn collect_ref_set_surfaces(rq_val: &Value) -> AHashMap<i64, Value> {
    let mut out = AHashMap::new();
    if rq_val.is_null() {
        return out;
    }
    let Ok(rq_obj) = rq_val.as_object_ref() else {
        return out;
    };
    let Ok(ref_set) = rq_obj.value("refSet") else {
        return out;
    };
    drop(rq_obj);
    if ref_set.is_null() {
        return out;
    }
    let Ok(map_val) = ref_set.as_object_ref().and_then(|o| o.value("map")) else {
        return out;
    };
    if map_val.is_null() {
        return out;
    }
    let Ok(table_val) = map_val.as_object_ref().and_then(|o| o.value("table")) else {
        return out;
    };
    if table_val.is_null() {
        return out;
    }
    let bucket_nodes: Vec<Value> = {
        let Ok(table_ref) = table_val.as_reference() else {
            return out;
        };
        let FlatReference::Array(entries) = &*table_ref else {
            return out;
        };
        (0..entries.len())
            .filter_map(|i| entries.get(i))
            .filter(|v| !v.is_null())
            .collect()
    };

    for node_start in bucket_nodes {
        let mut cur = node_start;
        for _ in 0..1024 {
            if cur.is_null() {
                break;
            }
            let (key, next) = {
                let Ok(node_obj) = cur.as_object_ref() else {
                    break;
                };
                let key = node_obj.value("key").unwrap_or(Value::Object(None));
                let next = node_obj.value("next").unwrap_or(Value::Object(None));
                (key, next)
            };
            if !key.is_null()
                && let Ok(key_obj) = key.as_object_ref()
                && let Ok(p_data_val) = key_obj.value("pData")
                && let Ok(p_data) = p_data_val.as_i64()
                && p_data != 0
            {
                drop(key_obj);
                out.insert(p_data, key);
            }
            cur = next;
        }
    }
    out
}

/// Resolves any `pData` handle (accelerated window/pixmap, AWT display surface, or software
/// `BufImgSurfaceData`) into a [`SurfaceDesc`].
fn resolve_surface_desc<V: VM + ?Sized>(
    vm: &V,
    p_data: i64,
    ref_map: &AHashMap<i64, Value>,
) -> Result<Option<SurfaceDesc>> {
    if p_data == 0 {
        return Ok(None);
    }
    sync_surface_target(vm, p_data);
    if let Some(desc) = SurfaceDesc::from_display_p_data(vm, p_data) {
        return Ok(Some(desc));
    }
    if let Some(sd_val) = ref_map.get(&p_data)
        && let Some(desc) = SurfaceDesc::from_surface_data(vm, sd_val)?
    {
        return Ok(Some(desc));
    }
    if let Some(j2d) = Java2DState::try_for_vm(vm)
        && let Some(sd_val) = j2d.lookup_surface_object(p_data)
        && let Some(desc) = SurfaceDesc::from_surface_data(vm, &sd_val)?
    {
        return Ok(Some(desc));
    }
    Ok(None)
}

/// Little-cursor reader over a native-endian `RenderBuffer` byte slice.
struct BufferReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BufferReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn read_i32(&mut self) -> Option<i32> {
        let b: [u8; 4] = self.read_bytes(4)?.try_into().ok()?;
        Some(i32::from_ne_bytes(b))
    }

    fn read_u32(&mut self) -> Option<u32> {
        let b: [u8; 4] = self.read_bytes(4)?.try_into().ok()?;
        Some(u32::from_ne_bytes(b))
    }

    fn read_i64(&mut self) -> Option<i64> {
        let b: [u8; 8] = self.read_bytes(8)?.try_into().ok()?;
        Some(i64::from_ne_bytes(b))
    }

    fn read_f32(&mut self) -> Option<f32> {
        let b: [u8; 4] = self.read_bytes(4)?.try_into().ok()?;
        Some(f32::from_ne_bytes(b))
    }

    fn read_f64(&mut self) -> Option<f64> {
        let b: [u8; 8] = self.read_bytes(8)?.try_into().ok()?;
        Some(f64::from_ne_bytes(b))
    }

    fn skip(&mut self, len: usize) -> Option<()> {
        let end = self.pos.checked_add(len)?;
        if end > self.data.len() {
            return None;
        }
        self.pos = end;
        Some(())
    }
}

/// Linearly interpolates two straight-ARGB colors with `t ∈ [0, 1]`.
#[inline]
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn lerp_argb(c0: u32, c1: u32, t: f64) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let lerp_ch = |shift: u32| -> u32 {
        let a = f64::from((c0 >> shift) & 0xFF);
        let b = f64::from((c1 >> shift) & 0xFF);
        (b - a).mul_add(t, a).round().clamp(0.0, 255.0) as u32
    };
    (lerp_ch(24) << 24) | (lerp_ch(16) << 16) | (lerp_ch(8) << 8) | lerp_ch(0)
}

/// Evaluates multi-stop gradient colors at parameter `t` given `cycle_method`
/// (`0 = NO_CYCLE`, `1 = REFLECT`, `2 = REPEAT`).
fn eval_stops(cycle_method: i32, t: f64, fractions: &[f32], stops: &[u32]) -> u32 {
    let Some(&first) = stops.first() else {
        return 0xFF_00_00_00;
    };
    if stops.len() == 1 || fractions.len() < 2 {
        return first;
    }
    let u = match cycle_method {
        1 => {
            let f = t.rem_euclid(2.0);
            if f <= 1.0 { f } else { 2.0 - f }
        }
        2 => t.rem_euclid(1.0),
        _ => t.clamp(0.0, 1.0),
    };
    let n = fractions.len().min(stops.len());
    let Some(&first_frac) = fractions.first() else {
        return first;
    };
    if u <= f64::from(first_frac) {
        return first;
    }
    for i in 1..n {
        let Some(&prev_frac) = fractions.get(i - 1) else {
            break;
        };
        let Some(&curr_frac) = fractions.get(i) else {
            break;
        };
        let f0 = f64::from(prev_frac);
        let f1 = f64::from(curr_frac);
        if u <= f1 {
            let span = f1 - f0;
            let local = if span > 1e-9 { (u - f0) / span } else { 0.0 };
            let c0 = stops.get(i - 1).copied().unwrap_or(first);
            let c1 = stops.get(i).copied().unwrap_or(c0);
            return lerp_argb(c0, c1, local);
        }
    }
    stops.get(n - 1).copied().unwrap_or(first)
}

/// Evaluated paint sampler ready for per-pixel lookup without holding locks.
enum PaintSampler {
    Solid(u32),
    Gradient {
        cyclic: bool,
        p0: f64,
        p1: f64,
        p3: f64,
        argb1: u32,
        argb2: u32,
    },
    LinearGradient {
        cycle_method: i32,
        p0: f64,
        p1: f64,
        p3: f64,
        fractions: Vec<f32>,
        argb_stops: Vec<u32>,
    },
    RadialGradient {
        cycle_method: i32,
        m00: f64,
        m01: f64,
        m02: f64,
        m10: f64,
        m11: f64,
        m12: f64,
        focus_x: f64,
        fractions: Vec<f32>,
        argb_stops: Vec<u32>,
    },
    Texture {
        buffer: ArgbBuffer,
        interp: i32,
        xp0: f64,
        xp1: f64,
        xp3: f64,
        yp0: f64,
        yp1: f64,
        yp3: f64,
    },
}

impl PaintSampler {
    fn from_paint<V: VM + ?Sized>(
        vm: &V,
        paint: &BufferedPaint,
        ref_map: &AHashMap<i64, Value>,
    ) -> Result<Self> {
        Ok(match paint {
            BufferedPaint::Color(c) => Self::Solid(*c),
            BufferedPaint::Gradient {
                cyclic,
                p0,
                p1,
                p3,
                argb1,
                argb2,
            } => Self::Gradient {
                cyclic: *cyclic,
                p0: *p0,
                p1: *p1,
                p3: *p3,
                argb1: *argb1,
                argb2: *argb2,
            },
            BufferedPaint::LinearGradient {
                cycle_method,
                p0,
                p1,
                p3,
                fractions,
                argb_stops,
            } => Self::LinearGradient {
                cycle_method: *cycle_method,
                p0: *p0,
                p1: *p1,
                p3: *p3,
                fractions: fractions.clone(),
                argb_stops: argb_stops.clone(),
            },
            BufferedPaint::RadialGradient {
                cycle_method,
                m00,
                m01,
                m02,
                m10,
                m11,
                m12,
                focus_x,
                fractions,
                argb_stops,
            } => Self::RadialGradient {
                cycle_method: *cycle_method,
                m00: *m00,
                m01: *m01,
                m02: *m02,
                m10: *m10,
                m11: *m11,
                m12: *m12,
                focus_x: *focus_x,
                fractions: fractions.clone(),
                argb_stops: argb_stops.clone(),
            },
            BufferedPaint::Texture {
                src_ops,
                filter,
                xp0,
                xp1,
                xp3,
                yp0,
                yp1,
                yp3,
            } => {
                if let Some(desc) = resolve_surface_desc(vm, *src_ops, ref_map)? {
                    let buffer = desc.snapshot_argb()?;
                    Self::Texture {
                        buffer,
                        interp: if *filter {
                            INTERP_BILINEAR
                        } else {
                            INTERP_NEAREST
                        },
                        xp0: *xp0,
                        xp1: *xp1,
                        xp3: *xp3,
                        yp0: *yp0,
                        yp1: *yp1,
                        yp3: *yp3,
                    }
                } else {
                    Self::Solid(0xFF_00_00_00)
                }
            }
        })
    }

    #[inline]
    fn sample(&self, px: i32, py: i32) -> u32 {
        match self {
            Self::Solid(c) => *c,
            Self::Gradient {
                cyclic,
                p0,
                p1,
                p3,
                argb1,
                argb2,
            } => {
                let x = f64::from(px) + 0.5;
                let y = f64::from(py) + 0.5;
                let t = p0 * x + p1 * y + p3;
                let u = if *cyclic {
                    let f = (t - 0.25).rem_euclid(1.0);
                    if f <= 0.5 { f * 2.0 } else { (1.0 - f) * 2.0 }
                } else {
                    ((t - 0.25) * 2.0).clamp(0.0, 1.0)
                };
                lerp_argb(*argb1, *argb2, u)
            }
            Self::LinearGradient {
                cycle_method,
                p0,
                p1,
                p3,
                fractions,
                argb_stops,
            } => {
                let x = f64::from(px) + 0.5;
                let y = f64::from(py) + 0.5;
                let t = p0 * x + p1 * y + p3;
                eval_stops(*cycle_method, t, fractions, argb_stops)
            }
            Self::RadialGradient {
                cycle_method,
                m00,
                m01,
                m02,
                m10,
                m11,
                m12,
                focus_x,
                fractions,
                argb_stops,
            } => {
                let fx = f64::from(px) + 0.5;
                let fy = f64::from(py) + 0.5;
                let gx = m00 * fx + m01 * fy + m02;
                let gy = m10 * fx + m11 * fy + m12;
                let t = if focus_x.abs() < 1e-6 {
                    gx.hypot(gy)
                } else {
                    // Solve |(1-t)*F + t*P| = 1 for radial gradient with focus (focus_x, 0).
                    let dx = gx - focus_x;
                    let dy = gy;
                    let quad_a = dy.mul_add(dy, dx * dx);
                    if quad_a < 1e-12 {
                        0.0
                    } else {
                        let quad_b = focus_x * dx;
                        let quad_c = focus_x * focus_x - 1.0;
                        let disc = quad_b.mul_add(quad_b, -(quad_a * quad_c)).max(0.0).sqrt();
                        let scale = (-quad_b + disc) / quad_a;
                        if scale.is_finite() && scale > 1e-9 {
                            1.0 / scale
                        } else {
                            1.0
                        }
                    }
                };
                eval_stops(*cycle_method, t, fractions, argb_stops)
            }
            Self::Texture {
                buffer,
                interp,
                xp0,
                xp1,
                xp3,
                yp0,
                yp1,
                yp3,
            } => {
                if buffer.width == 0 || buffer.height == 0 {
                    return 0;
                }
                let x = f64::from(px) + 0.5;
                let y = f64::from(py) + 0.5;
                let u = (xp0 * x + xp1 * y + xp3).rem_euclid(1.0);
                let v = (yp0 * x + yp1 * y + yp3).rem_euclid(1.0);
                #[expect(clippy::cast_precision_loss)]
                let sx = u * (buffer.width as f64);
                #[expect(clippy::cast_precision_loss)]
                let sy = v * (buffer.height as f64);
                buffer.sample(sx, sy, *interp)
            }
        }
    }

    #[inline]
    const fn solid_color(&self) -> Option<u32> {
        match self {
            Self::Solid(c) => Some(*c),
            _ => None,
        }
    }
}

/// Helper to fill a clipped rectangle using any [`PaintSampler`].
#[expect(clippy::too_many_arguments)]
fn fill_rect_with_paint(
    writer: &mut SurfaceWriter<'_>,
    clip: &ClipRegion,
    comp: CompositeOp,
    paint: &PaintSampler,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    if let Some(color) = paint.solid_color() {
        writer.fill_rect_clipped(clip, x, y, w, h, color, comp);
        return;
    }
    let rx0 = x.max(0);
    let ry0 = y.max(0);
    let rx1 = x.saturating_add(w).min(writer.width());
    let ry1 = y.saturating_add(h).min(writer.height());
    clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
        for py in cy0..cy1 {
            for px in cx0..cx1 {
                let color = paint.sample(px, py);
                writer.blend_pixel(px, py, color, comp, 255);
            }
        }
    });
}

/// Plots a single clipped line segment onto `writer`.
#[expect(clippy::too_many_arguments)]
fn draw_line_on_writer(
    writer: &mut SurfaceWriter<'_>,
    clip: &ClipRegion,
    comp: CompositeOp,
    paint: &PaintSampler,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    include_last: bool,
) {
    if y1 == y2 && include_last {
        let lx = x1.min(x2);
        let w = x1.max(x2).saturating_sub(lx).saturating_add(1);
        fill_rect_with_paint(writer, clip, comp, paint, lx, y1, w, 1);
        return;
    }
    if x1 == x2 && include_last {
        let ty = y1.min(y2);
        let h = y1.max(y2).saturating_sub(ty).saturating_add(1);
        fill_rect_with_paint(writer, clip, comp, paint, x1, ty, 1, h);
        return;
    }
    let w = writer.width();
    let h = writer.height();
    bresenham_line(x1, y1, x2, y2, include_last, |px, py| {
        if px >= 0 && py >= 0 && px < w && py < h && clip.contains(px, py) {
            let c = paint.sample(px, py);
            writer.blend_pixel(px, py, c, comp, 255);
        }
    });
}

/// Executes a `DRAW_POLY` command on the active destination surface.
pub(crate) fn draw_poly_direct<V: VM + ?Sized>(
    vm: &V,
    x_points: &[i32],
    y_points: &[i32],
    n_points: i32,
    is_closed: bool,
    trans_x: i32,
    trans_y: i32,
) -> Result<()> {
    let n = usize::try_from(n_points).unwrap_or(0);
    if n < 2 || x_points.len() < n || y_points.len() < n {
        return Ok(());
    }
    let Some(pipe) = BufferedPipelineState::try_for_vm(vm) else {
        return Ok(());
    };
    let ctx = pipe.context.read().clone();
    if ctx.clip.is_empty() || ctx.dst_ops == 0 {
        return Ok(());
    }
    let empty_refs = AHashMap::new();
    let Some(dst_desc) = resolve_surface_desc(vm, ctx.dst_ops, &empty_refs)? else {
        return Ok(());
    };
    let paint = PaintSampler::from_paint(vm, &ctx.paint, &empty_refs)?;
    draw_poly_on_surface(
        &dst_desc,
        &ctx.clip,
        ctx.composite,
        &paint,
        x_points,
        y_points,
        n,
        is_closed,
        trans_x,
        trans_y,
    )
}

#[expect(clippy::too_many_arguments)]
fn draw_poly_on_surface(
    dst_desc: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    paint: &PaintSampler,
    x_points: &[i32],
    y_points: &[i32],
    n: usize,
    is_closed: bool,
    trans_x: i32,
    trans_y: i32,
) -> Result<()> {
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for (&x_pt, &y_pt) in x_points.iter().zip(y_points.iter()).take(n) {
        let px = x_pt.saturating_add(trans_x);
        let py = y_pt.saturating_add(trans_y);
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    let Some((_, dirty)) = clip.clipped_bounds(
        min_x,
        min_y,
        max_x.saturating_add(1),
        max_y.saturating_add(1),
        dst_desc.width,
        dst_desc.height,
    ) else {
        return Ok(());
    };
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        for i in 0..(n - 1) {
            let (Some(&rx1), Some(&ry1), Some(&rx2), Some(&ry2)) = (
                x_points.get(i),
                y_points.get(i),
                x_points.get(i + 1),
                y_points.get(i + 1),
            ) else {
                break;
            };
            let x1 = rx1.saturating_add(trans_x);
            let y1 = ry1.saturating_add(trans_y);
            let x2 = rx2.saturating_add(trans_x);
            let y2 = ry2.saturating_add(trans_y);
            let last_seg = !is_closed && i + 2 == n;
            draw_line_on_writer(writer, clip, comp, paint, x1, y1, x2, y2, last_seg);
        }
        if is_closed
            && let (Some(&rx1), Some(&ry1), Some(&rx2), Some(&ry2)) = (
                x_points.get(n - 1),
                y_points.get(n - 1),
                x_points.first(),
                y_points.first(),
            )
        {
            let x1 = rx1.saturating_add(trans_x);
            let y1 = ry1.saturating_add(trans_y);
            let x2 = rx2.saturating_add(trans_x);
            let y2 = ry2.saturating_add(trans_y);
            draw_line_on_writer(writer, clip, comp, paint, x1, y1, x2, y2, false);
        }
    })
}

/// Executes a direct `MASK_FILL` invocation (from `MTLMaskFill.maskFill` / `OGLMaskFill.maskFill`).
#[expect(clippy::too_many_arguments)]
pub(crate) fn mask_fill_direct<V: VM + ?Sized>(
    vm: &V,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    mask_off: i32,
    mask_scan: i32,
    mask: Option<&[u8]>,
) -> Result<()> {
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    let Some(pipe) = BufferedPipelineState::try_for_vm(vm) else {
        return Ok(());
    };
    let ctx = pipe.context.read().clone();
    if ctx.clip.is_empty() || ctx.dst_ops == 0 {
        return Ok(());
    }
    let empty_refs = AHashMap::new();
    let Some(dst_desc) = resolve_surface_desc(vm, ctx.dst_ops, &empty_refs)? else {
        return Ok(());
    };
    let paint = PaintSampler::from_paint(vm, &ctx.paint, &empty_refs)?;
    exec_mask_fill(
        &dst_desc,
        &ctx.clip,
        ctx.composite,
        &paint,
        x,
        y,
        w,
        h,
        mask_off,
        mask_scan,
        mask,
    )
}

#[expect(clippy::too_many_arguments)]
fn exec_mask_fill(
    dst_desc: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    paint: &PaintSampler,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    mask_off: i32,
    mask_scan: i32,
    mask: Option<&[u8]>,
) -> Result<()> {
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    let Some(([rx0, ry0, rx1, ry1], dirty)) = clip.clipped_bounds(
        x,
        y,
        x.saturating_add(w),
        y.saturating_add(h),
        dst_desc.width,
        dst_desc.height,
    ) else {
        return Ok(());
    };
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        if let Some(mask_bytes) = mask {
            clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    let row = py - y;
                    let row_base = mask_off.saturating_add(row.saturating_mul(mask_scan));
                    for px in cx0..cx1 {
                        let col = px - x;
                        let cov = usize::try_from(row_base.saturating_add(col))
                            .ok()
                            .and_then(|idx| mask_bytes.get(idx).copied())
                            .unwrap_or(0);
                        if cov != 0 {
                            let color = paint.sample(px, py);
                            writer.blend_pixel(px, py, color, comp, cov);
                        }
                    }
                }
            });
        } else {
            fill_rect_with_paint(writer, clip, comp, paint, x, y, w, h);
        }
    })
}

#[expect(clippy::too_many_arguments)]
fn exec_mask_blit(
    dst: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    dst_x: i32,
    dst_y: i32,
    w: i32,
    h: i32,
    tile_bytes: &[u8],
) -> Result<()> {
    let wu = usize::try_from(w).unwrap_or(0);
    let Some(([rx0, ry0, rx1, ry1], dirty)) = clip.clipped_bounds(
        dst_x,
        dst_y,
        dst_x.saturating_add(w),
        dst_y.saturating_add(h),
        dst.width,
        dst.height,
    ) else {
        return Ok(());
    };
    dst.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for py in cy0..cy1 {
                let row = usize::try_from(py - dst_y).unwrap_or(0);
                for px in cx0..cx1 {
                    let col = usize::try_from(px - dst_x).unwrap_or(0);
                    let off = (row * wu + col) * 4;
                    let Some(chunk) = tile_bytes.get(off..off + 4) else {
                        continue;
                    };
                    let Ok(arr) = <[u8; 4]>::try_from(chunk) else {
                        continue;
                    };
                    let pre = u32::from_ne_bytes(arr);
                    if (pre >> 24) != 0 {
                        let argb = unpremultiply_argb(pre);
                        writer.blend_pixel(px, py, argb, comp, 255);
                    }
                }
            }
        });
    })
}

/// Executes a direct `DRAW_GLYPH_LIST` invocation (from `MTLTextRenderer` / `OGLTextRenderer`).
#[expect(clippy::too_many_arguments)]
pub(crate) fn draw_glyph_list_direct<V: VM + ?Sized>(
    vm: &V,
    num_glyphs: i32,
    use_positions: bool,
    rgb_order: bool,
    lcd_contrast: i32,
    orig_x: f32,
    orig_y: f32,
    images: &[i64],
    positions: &[f32],
) -> Result<()> {
    let count = usize::try_from(num_glyphs).unwrap_or(0).min(images.len());
    if count == 0 {
        return Ok(());
    }
    let Some(pipe) = BufferedPipelineState::try_for_vm(vm) else {
        return Ok(());
    };
    let ctx = pipe.context.read().clone();
    if ctx.clip.is_empty() || ctx.dst_ops == 0 {
        return Ok(());
    }
    let empty_refs = AHashMap::new();
    let Some(dst_desc) = resolve_surface_desc(vm, ctx.dst_ops, &empty_refs)? else {
        return Ok(());
    };
    let paint = PaintSampler::from_paint(vm, &ctx.paint, &empty_refs)?;
    exec_draw_glyph_list(
        vm,
        &dst_desc,
        &ctx.clip,
        ctx.composite,
        &paint,
        count,
        use_positions,
        rgb_order,
        lcd_contrast,
        orig_x,
        orig_y,
        images,
        positions,
    )
}

#[expect(clippy::too_many_arguments, clippy::too_many_lines)]
fn exec_draw_glyph_list<V: VM + ?Sized>(
    vm: &V,
    dst_desc: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    paint: &PaintSampler,
    count: usize,
    use_positions: bool,
    rgb_order: bool,
    lcd_contrast: i32,
    orig_x: f32,
    orig_y: f32,
    images: &[i64],
    positions: &[f32],
) -> Result<()> {
    let dst_max_x = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let dst_max_y = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let dirty_left = clip.lox.max(0);
    let dirty_top = clip.loy.max(0);
    let dirty_right = clip.hix.min(dst_max_x);
    let dirty_bottom = clip.hiy.min(dst_max_y);
    if dirty_left >= dirty_right || dirty_top >= dirty_bottom {
        return Ok(());
    }
    let dirty = Rect::new(
        dirty_left,
        dirty_top,
        (dirty_right - dirty_left).cast_unsigned(),
        (dirty_bottom - dirty_top).cast_unsigned(),
    );

    let solid_color = paint.solid_color();
    let custom_lut =
        (lcd_contrast != 140 && lcd_contrast > 0).then(|| LcdGammaLut::new(lcd_contrast));
    let lcd_lut = custom_lut
        .as_ref()
        .unwrap_or_else(|| LcdGammaLut::default_lut());
    let fast_opaque_src_over = solid_color.is_some_and(|c| {
        matches!(
            comp,
            CompositeOp::Alpha {
                rule: RULE_SRC_OVER,
                extra_alpha,
            } if (extra_alpha - 1.0).abs() < 1e-6 && (c >> 24) == 0xFF
        )
    });
    let simple_clip = clip.rects.is_none();
    let mut cx = orig_x;
    let mut cy = orig_y;
    let mut pixel_scratch: Vec<u8> = Vec::with_capacity(512);

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        let min_x = clip.lox.max(0);
        let min_y = clip.loy.max(0);
        let max_x = clip.hix.min(writer.width());
        let max_y = clip.hiy.min(writer.height());
        if min_x >= max_x || min_y >= max_y {
            return;
        }
        for i in 0..count {
            let ptr = images.get(i).copied().unwrap_or(0);
            let Some(info) = strikecache::read_glyph_info(vm, ptr) else {
                continue;
            };
            // `BufferedTextPipe` already added `+ 0.5f` to `orig_x`/`orig_y`.
            #[expect(clippy::cast_possible_truncation)]
            let (gx, gy) = if use_positions {
                let px = positions.get(i * 2).copied().unwrap_or(0.0);
                let py = positions.get(i * 2 + 1).copied().unwrap_or(0.0);
                (
                    (orig_x + px + info.top_left_x).floor() as i32,
                    (orig_y + py + info.top_left_y).floor() as i32,
                )
            } else {
                let pos = (
                    (cx + info.top_left_x).floor() as i32,
                    (cy + info.top_left_y).floor() as i32,
                );
                cx += info.advance_x;
                cy += info.advance_y;
                pos
            };

            if info.width == 0 || info.height == 0 {
                continue;
            }
            let gw = i32::from(info.width);
            let gh = i32::from(info.height);
            let row_start = (min_y - gy).max(0);
            let row_end = (max_y - gy).min(gh);
            let col_start = (min_x - gx).max(0);
            let col_end = (max_x - gx).min(gw);
            if row_start >= row_end || col_start >= col_end {
                continue;
            }
            if !strikecache::read_glyph_pixels_into(vm, &info, &mut pixel_scratch) {
                continue;
            }
            let gw_u = usize::from(info.width);
            let rb = usize::from(info.row_bytes);
            let is_lcd = rb >= gw_u * 3 && rb < gw_u * 4;
            let is_gray = !is_lcd && rb >= gw_u;
            let col_start_u = usize::try_from(col_start).unwrap_or(0);
            let col_end_u = usize::try_from(col_end).unwrap_or(0);
            let span_cols = col_end_u.saturating_sub(col_start_u);

            for row_i in row_start..row_end {
                let dy = gy + row_i;
                let row = usize::try_from(row_i).unwrap_or(0);
                let row_off = row * rb;
                if simple_clip && let Some(color) = solid_color {
                    if is_lcd {
                        let start_idx = row_off + col_start_u * 3;
                        if let Some(rgb_slice) =
                            pixel_scratch.get(start_idx..start_idx + span_cols * 3)
                        {
                            writer.blend_glyph_lcd_row(
                                gx + col_start,
                                dy,
                                rgb_slice,
                                rgb_order,
                                color,
                                lcd_lut,
                            );
                            continue;
                        }
                    } else if is_gray && fast_opaque_src_over {
                        let start_idx = row_off + col_start_u;
                        if let Some(cov_slice) = pixel_scratch.get(start_idx..start_idx + span_cols)
                        {
                            writer.blend_glyph_aa_row_opaque_src_over(
                                gx + col_start,
                                dy,
                                cov_slice,
                                color,
                            );
                            continue;
                        }
                    }
                }
                for col_i in col_start..col_end {
                    let dx = gx + col_i;
                    if !simple_clip && !clip.contains(dx, dy) {
                        continue;
                    }
                    let col = usize::try_from(col_i).unwrap_or(0);
                    let color = solid_color.unwrap_or_else(|| paint.sample(dx, dy));
                    if is_lcd {
                        let idx = row_off + col * 3;
                        let c0 = pixel_scratch.get(idx).copied().unwrap_or(0);
                        let c1 = pixel_scratch.get(idx + 1).copied().unwrap_or(0);
                        let c2 = pixel_scratch.get(idx + 2).copied().unwrap_or(0);
                        let coverage = if rgb_order {
                            [c0, c1, c2]
                        } else {
                            [c2, c1, c0]
                        };
                        writer.blend_pixel_lcd(dx, dy, color, coverage, lcd_lut);
                    } else if is_gray {
                        let cov = pixel_scratch.get(row_off + col).copied().unwrap_or(0);
                        if cov != 0 {
                            if fast_opaque_src_over {
                                writer.blend_glyph_opaque_src_over(dx, dy, color, cov);
                            } else {
                                writer.blend_pixel(dx, dy, color, comp, cov);
                            }
                        }
                    } else {
                        let byte = pixel_scratch.get(row_off + col / 8).copied().unwrap_or(0);
                        if (byte & (0x80 >> (col % 8))) != 0 {
                            if fast_opaque_src_over {
                                writer.write_argb(dx, dy, color);
                            } else {
                                writer.blend_pixel(dx, dy, color, comp, 255);
                            }
                        }
                    }
                }
            }
        }
    })
}

/// Executes a `FILL_PARALLELOGRAM` or `FILL_AAPARALLELOGRAM` command.
#[expect(clippy::too_many_arguments)]
fn exec_fill_parallelogram(
    dst_desc: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    paint: &PaintSampler,
    x0: f64,
    y0: f64,
    dx1: f64,
    dy1: f64,
    dx2: f64,
    dy2: f64,
    aa: bool,
) -> Result<()> {
    let [bx0, by0, bx1, by1] = parallelogram_bounds(x0, y0, dx1, dy1, dx2, dy2);
    let Some(([rx0, ry0, rx1, ry1], dirty)) =
        clip.clipped_bounds(bx0, by0, bx1, by1, dst_desc.width, dst_desc.height)
    else {
        return Ok(());
    };
    let axis_aligned = (dy1 == 0.0 && dx2 == 0.0) || (dx1 == 0.0 && dy2 == 0.0);
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        if !aa && axis_aligned {
            let (ax0, ax1, ay0, ay1) = if dy1 == 0.0 && dx2 == 0.0 {
                (
                    x0.min(x0 + dx1),
                    x0.max(x0 + dx1),
                    y0.min(y0 + dy2),
                    y0.max(y0 + dy2),
                )
            } else {
                (
                    x0.min(x0 + dx2),
                    x0.max(x0 + dx2),
                    y0.min(y0 + dy1),
                    y0.max(y0 + dy1),
                )
            };
            #[expect(clippy::cast_possible_truncation)]
            let ix0 = (ax0 - 0.5).ceil() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let iy0 = (ay0 - 0.5).ceil() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let ix1 = (ax1 - 0.5).ceil() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let iy1 = (ay1 - 0.5).ceil() as i32;
            if ix0 < ix1 && iy0 < iy1 {
                fill_rect_with_paint(writer, clip, comp, paint, ix0, iy0, ix1 - ix0, iy1 - iy0);
            }
            return;
        }
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for py in cy0..cy1 {
                let cy = f64::from(py) + 0.5;
                for px in cx0..cx1 {
                    let cov = if aa {
                        parallelogram_aa_coverage(px, py, x0, y0, dx1, dy1, dx2, dy2)
                    } else if point_in_parallelogram(
                        f64::from(px) + 0.5,
                        cy,
                        x0,
                        y0,
                        dx1,
                        dy1,
                        dx2,
                        dy2,
                    ) {
                        255
                    } else {
                        0
                    };
                    if cov != 0 {
                        let c = paint.sample(px, py);
                        writer.blend_pixel(px, py, c, comp, cov);
                    }
                }
            }
        });
    })
}

/// Executes a `DRAW_PARALLELOGRAM` or `DRAW_AAPARALLELOGRAM` command.
#[expect(clippy::too_many_arguments)]
fn exec_draw_parallelogram(
    dst_desc: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    paint: &PaintSampler,
    x: f64,
    y: f64,
    dx1: f64,
    dy1: f64,
    dx2: f64,
    dy2: f64,
    lw1: f64,
    lw2: f64,
    aa: bool,
) -> Result<()> {
    let shape = [x, y, dx1, dy1, dx2, dy2];
    let outer = offset_parallelogram(shape, lw1, lw2);
    let inner = offset_parallelogram(shape, -lw1, -lw2);
    let solid_fill = lw1 >= 1.0 || lw2 >= 1.0;

    let [bx0, by0, bx1, by1] =
        parallelogram_bounds(outer[0], outer[1], outer[2], outer[3], outer[4], outer[5]);
    let Some(([rx0, ry0, rx1, ry1], dirty)) =
        clip.clipped_bounds(bx0, by0, bx1, by1, dst_desc.width, dst_desc.height)
    else {
        return Ok(());
    };
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for py in cy0..cy1 {
                let cy = f64::from(py) + 0.5;
                for px in cx0..cx1 {
                    let cov = if aa {
                        let o = parallelogram_aa_coverage(
                            px, py, outer[0], outer[1], outer[2], outer[3], outer[4], outer[5],
                        );
                        if o == 0 {
                            0
                        } else if solid_fill {
                            o
                        } else {
                            let i = parallelogram_aa_coverage(
                                px, py, inner[0], inner[1], inner[2], inner[3], inner[4], inner[5],
                            );
                            o.saturating_sub(i)
                        }
                    } else {
                        let cx = f64::from(px) + 0.5;
                        if point_in_parallelogram(
                            cx, cy, outer[0], outer[1], outer[2], outer[3], outer[4], outer[5],
                        ) && (solid_fill
                            || !point_in_parallelogram(
                                cx, cy, inner[0], inner[1], inner[2], inner[3], inner[4], inner[5],
                            ))
                        {
                            255
                        } else {
                            0
                        }
                    };
                    if cov != 0 {
                        let c = paint.sample(px, py);
                        writer.blend_pixel(px, py, c, comp, cov);
                    }
                }
            }
        });
    })
}

/// Executes a `BLIT` (opcode 31) command between any two surfaces (SW->HW, HW->HW, or texture upload).
#[expect(clippy::too_many_arguments, clippy::too_many_lines)]
fn exec_blit<V: VM + ?Sized>(
    vm: &V,
    ctx: &BufferedContextState,
    ref_map: &AHashMap<i64, Value>,
    packed_params: i32,
    sx1: i32,
    sy1: i32,
    sx2: i32,
    sy2: i32,
    dx1: f64,
    dy1: f64,
    dx2: f64,
    dy2: f64,
    p_src: i64,
    p_dst: i64,
) -> Result<()> {
    let sw = sx2 - sx1;
    let sh = sy2 - sy1;
    if sw <= 0 || sh <= 0 {
        return Ok(());
    }
    let is_iso_blit = (packed_params & 1) != 0;
    let is_sw_to_texture = !is_iso_blit && (packed_params & 8) != 0;
    let has_xform = (packed_params & 2) != 0 && !is_sw_to_texture && ctx.has_transform;
    let hint = (packed_params >> 8) & 0xFF;
    let interp = match hint {
        2 => INTERP_BILINEAR,
        3 => INTERP_BICUBIC,
        _ => INTERP_NEAREST,
    };

    let clip = if is_sw_to_texture {
        ClipRegion::unbounded()
    } else {
        ctx.clip.clone()
    };
    if clip.is_empty() {
        return Ok(());
    }
    let comp = if is_sw_to_texture {
        CompositeOp::Alpha {
            rule: RULE_SRC,
            extra_alpha: 1.0,
        }
    } else {
        ctx.composite
    };

    let Some(src_desc) = resolve_surface_desc(vm, p_src, ref_map)? else {
        return Ok(());
    };
    let Some(dst_desc) = resolve_surface_desc(vm, p_dst, ref_map)? else {
        return Ok(());
    };
    let snap = src_desc.snapshot_argb()?;

    if has_xform {
        let Some(inv) = invert_affine(ctx.transform) else {
            return Ok(());
        };
        let m = ctx.transform;
        let corners = [(dx1, dy1), (dx2, dy1), (dx1, dy2), (dx2, dy2)];
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (cx, cy) in corners {
            let tx = m[2].mul_add(cy, m[0].mul_add(cx, m[4]));
            let ty = m[3].mul_add(cy, m[1].mul_add(cx, m[5]));
            min_x = min_x.min(tx);
            min_y = min_y.min(ty);
            max_x = max_x.max(tx);
            max_y = max_y.max(ty);
        }
        if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
            return Ok(());
        }
        #[expect(clippy::cast_possible_truncation)]
        let bx0 = min_x.floor() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let by0 = min_y.floor() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let bx1 = max_x.ceil() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let by1 = max_y.ceil() as i32;
        let Some(([rx0, ry0, rx1, ry1], dirty)) =
            clip.clipped_bounds(bx0, by0, bx1, by1, dst_desc.width, dst_desc.height)
        else {
            return Ok(());
        };
        let dw = dx2 - dx1;
        let dh = dy2 - dy1;
        if dw.abs() < 1e-9 || dh.abs() < 1e-9 {
            return Ok(());
        }
        let u_lo = dx1.min(dx2);
        let u_hi = dx1.max(dx2);
        let v_lo = dy1.min(dy2);
        let v_hi = dy1.max(dy2);
        dst_desc.with_writer_dirty(Some(dirty), |writer| {
            clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    let dy = f64::from(py) + 0.5;
                    for px in cx0..cx1 {
                        let dx = f64::from(px) + 0.5;
                        let ux = inv[2].mul_add(dy, inv[0].mul_add(dx, inv[4]));
                        let uy = inv[3].mul_add(dy, inv[1].mul_add(dx, inv[5]));
                        if ux < u_lo || ux >= u_hi || uy < v_lo || uy >= v_hi {
                            continue;
                        }
                        let sx = f64::from(sx1) + (ux - dx1) * f64::from(sw) / dw;
                        let sy = f64::from(sy1) + (uy - dy1) * f64::from(sh) / dh;
                        let px_argb = snap.sample(sx, sy, interp);
                        writer.blend_pixel(px, py, px_argb, comp, 255);
                    }
                }
            });
        })?;
        return Ok(());
    }

    let dw = dx2 - dx1;
    let dh = dy2 - dy1;
    if dw.abs() < 1e-9 || dh.abs() < 1e-9 {
        return Ok(());
    }
    let min_x = dx1.min(dx2);
    let max_x = dx1.max(dx2);
    let min_y = dy1.min(dy2);
    let max_y = dy1.max(dy2);
    #[expect(clippy::cast_possible_truncation)]
    let bx0 = min_x.floor() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let by0 = min_y.floor() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let bx1 = max_x.ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let by1 = max_y.ceil() as i32;
    let Some(([rx0, ry0, rx1, ry1], dirty)) =
        clip.clipped_bounds(bx0, by0, bx1, by1, dst_desc.width, dst_desc.height)
    else {
        return Ok(());
    };

    // Fast path for unscaled integer-aligned 1:1 blits (Swing double-buffer flips, icons, etc.).
    let is_1to1 = (dw - f64::from(sw)).abs() < 1e-6
        && (dh - f64::from(sh)).abs() < 1e-6
        && (dx1 - dx1.round()).abs() < 1e-6
        && (dy1 - dy1.round()).abs() < 1e-6;
    if is_1to1 {
        #[expect(clippy::cast_possible_truncation)]
        let id_x = dx1.round() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let id_y = dy1.round() as i32;
        let opaque_src = comp.is_opaque_src();
        dst_desc.with_writer_dirty(Some(dirty), |writer| {
            clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    let sy = sy1 + (py - id_y);
                    for px in cx0..cx1 {
                        let sx = sx1 + (px - id_x);
                        let argb = snap.get(sx, sy);
                        if opaque_src {
                            writer.write_argb(px, py, argb);
                        } else {
                            writer.blend_pixel(px, py, argb, comp, 255);
                        }
                    }
                }
            });
        })?;
        return Ok(());
    }

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for py in cy0..cy1 {
                let sy = f64::from(sy1) + ((f64::from(py) + 0.5) - dy1) * f64::from(sh) / dh;
                for px in cx0..cx1 {
                    let sx = f64::from(sx1) + ((f64::from(px) + 0.5) - dx1) * f64::from(sw) / dw;
                    let argb = snap.sample(sx, sy, interp);
                    writer.blend_pixel(px, py, argb, comp, 255);
                }
            }
        });
    })
}

/// Executes a `SURFACE_TO_SW_BLIT` (opcode 34) command.
#[expect(clippy::too_many_arguments)]
fn exec_surface_to_sw_blit<V: VM + ?Sized>(
    vm: &V,
    ref_map: &AHashMap<i64, Value>,
    sx: i32,
    sy: i32,
    dx: i32,
    dy: i32,
    w: i32,
    h: i32,
    p_src: i64,
    p_dst: i64,
) -> Result<()> {
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    let Some(src_desc) = resolve_surface_desc(vm, p_src, ref_map)? else {
        return Ok(());
    };
    let Some(dst_desc) = resolve_surface_desc(vm, p_dst, ref_map)? else {
        return Ok(());
    };
    let snap = src_desc.snapshot_argb()?;
    let max_x = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let max_y = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let rx0 = dx.max(0);
    let ry0 = dy.max(0);
    let rx1 = dx.saturating_add(w).min(max_x);
    let ry1 = dy.saturating_add(h).min(max_y);
    if rx0 >= rx1 || ry0 >= ry1 {
        return Ok(());
    }
    let dirty = Rect::new(
        rx0,
        ry0,
        (rx1 - rx0).cast_unsigned(),
        (ry1 - ry0).cast_unsigned(),
    );
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        for py in ry0..ry1 {
            let src_y = sy + (py - dy);
            for px in rx0..rx1 {
                let src_x = sx + (px - dx);
                writer.write_argb(px, py, snap.get(src_x, src_y));
            }
        }
    })
}

/// Executes a `COPY_AREA` (opcode 30) command on the active destination surface.
#[expect(clippy::too_many_arguments)]
fn exec_copy_area<V: VM + ?Sized>(
    vm: &V,
    ctx: &BufferedContextState,
    ref_map: &AHashMap<i64, Value>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dx: i32,
    dy: i32,
) -> Result<()> {
    if w <= 0 || h <= 0 || ctx.clip.is_empty() || ctx.dst_ops == 0 {
        return Ok(());
    }
    let Some(dst_desc) = resolve_surface_desc(vm, ctx.dst_ops, ref_map)? else {
        return Ok(());
    };
    let snap = dst_desc.snapshot_argb()?;
    let dst_x = x.saturating_add(dx);
    let dst_y = y.saturating_add(dy);
    let Some(([rx0, ry0, rx1, ry1], dirty)) = ctx.clip.clipped_bounds(
        dst_x,
        dst_y,
        dst_x.saturating_add(w),
        dst_y.saturating_add(h),
        dst_desc.width,
        dst_desc.height,
    ) else {
        return Ok(());
    };
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        ctx.clip
            .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    let sy = py - dy;
                    for px in cx0..cx1 {
                        let sx = px - dx;
                        writer.blend_pixel(px, py, snap.get(sx, sy), ctx.composite, 255);
                    }
                }
            });
    })
}

/// Flushes a `RenderBuffer` command stream from `MTLRenderQueue.flushBuffer` or
/// `OGLRenderQueue.flushBuffer`.
#[expect(clippy::too_many_lines)]
pub(crate) fn flush_buffer<V: VM + ?Sized>(
    vm: &V,
    rq_val: &Value,
    buf_addr: i64,
    limit: i32,
) -> Result<()> {
    if buf_addr == 0 || limit <= 0 {
        return Ok(());
    }
    let byte_len = usize::try_from(limit).unwrap_or(0);
    let bytes = vm.native_memory().read_bytes(buf_addr, byte_len);
    if bytes.is_empty() {
        return Ok(());
    }
    let pipe = BufferedPipelineState::for_vm(vm)?;
    let ref_map = collect_ref_set_surfaces(rq_val);
    let mut ctx = pipe.context.read().clone();
    let mut reader = BufferReader::new(&bytes);

    while reader.remaining() >= 4 {
        let Some(opcode) = reader.read_i32() else {
            break;
        };
        match opcode {
            OP_NOOP
            | OP_RESTORE_DEVICES
            | OP_DISABLE_CONVOLVE_OP
            | OP_DISABLE_RESCALE_OP
            | OP_DISABLE_LOOKUP_OP => {}

            OP_SYNC => {
                if ctx.dst_ops != 0
                    && let Some(awt) = AwtDisplayState::try_for_vm(vm)
                    && let Some(SurfaceTarget::Window { handle }) =
                        awt.surfaces.read().get(&ctx.dst_ops).copied()
                {
                    awt.mark_drawable_dirty(vm, handle, None);
                }
            }

            OP_SWAP_BUFFERS => {
                let Some(window) = reader.read_i64() else {
                    break;
                };
                if window != 0
                    && let Some(awt) = AwtDisplayState::try_for_vm(vm)
                {
                    awt.mark_drawable_dirty(vm, window, None);
                }
            }

            OP_SET_SURFACES => {
                let (Some(p_src), Some(p_dst)) = (reader.read_i64(), reader.read_i64()) else {
                    break;
                };
                ctx.src_ops = p_src;
                ctx.dst_ops = p_dst;
            }

            OP_SET_SCRATCH_SURFACE | OP_DISPOSE_CONFIG => {
                let Some(_config) = reader.read_i64() else {
                    break;
                };
            }

            OP_FLUSH_SURFACE => {
                let Some(p_data) = reader.read_i64() else {
                    break;
                };
                if p_data != 0
                    && let Some(awt) = AwtDisplayState::try_for_vm(vm)
                    && let Some(SurfaceTarget::Window { handle }) =
                        awt.surfaces.read().get(&p_data).copied()
                {
                    awt.mark_drawable_dirty(vm, handle, None);
                }
            }

            OP_DISPOSE_SURFACE => {
                let Some(p_data) = reader.read_i64() else {
                    break;
                };
                if p_data != 0 {
                    let removed = pipe.surfaces.write().remove(&p_data);
                    if let Some(awt) = AwtDisplayState::try_for_vm(vm) {
                        awt.surfaces.write().remove(&p_data);
                        if let Some(pid) = removed.and_then(|r| r.pixmap_id) {
                            awt.pixmaps.write().remove(&pid);
                        }
                    }
                    if ctx.dst_ops == p_data {
                        ctx.dst_ops = 0;
                    }
                    if ctx.src_ops == p_data {
                        ctx.src_ops = 0;
                    }
                }
            }

            OP_INVALIDATE_CONTEXT => {
                ctx.reset();
            }

            OP_SET_RECT_CLIP => {
                let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                ctx.building_shape_clip = false;
                ctx.shape_clip_rects.clear();
                ctx.clip = if x1 >= x2 || y1 >= y2 {
                    ClipRegion::empty()
                } else {
                    ClipRegion {
                        lox: x1,
                        loy: y1,
                        hix: x2,
                        hiy: y2,
                        rects: None,
                    }
                };
            }

            OP_BEGIN_SHAPE_CLIP => {
                ctx.building_shape_clip = true;
                ctx.shape_clip_rects.clear();
            }

            OP_SET_SHAPE_CLIP_SPANS => {
                let Some(count) = reader.read_i32() else {
                    break;
                };
                let n = usize::try_from(count).unwrap_or(0);
                for _ in 0..n {
                    let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                        reader.read_i32(),
                        reader.read_i32(),
                        reader.read_i32(),
                        reader.read_i32(),
                    ) else {
                        break;
                    };
                    if x1 < x2 && y1 < y2 {
                        ctx.shape_clip_rects.push([x1, y1, x2, y2]);
                    }
                }
            }

            OP_END_SHAPE_CLIP => {
                ctx.building_shape_clip = false;
                if ctx.shape_clip_rects.is_empty() {
                    ctx.clip = ClipRegion::empty();
                } else {
                    let mut lox = i32::MAX;
                    let mut loy = i32::MAX;
                    let mut hix = i32::MIN;
                    let mut hiy = i32::MIN;
                    for &[x1, y1, x2, y2] in &ctx.shape_clip_rects {
                        lox = lox.min(x1);
                        loy = loy.min(y1);
                        hix = hix.max(x2);
                        hiy = hiy.max(y2);
                    }
                    ctx.clip = ClipRegion {
                        lox,
                        loy,
                        hix,
                        hiy,
                        rects: Some(std::mem::take(&mut ctx.shape_clip_rects)),
                    };
                }
            }

            OP_RESET_CLIP => {
                ctx.building_shape_clip = false;
                ctx.shape_clip_rects.clear();
                ctx.clip = ClipRegion::unbounded();
            }

            OP_SET_ALPHA_COMPOSITE => {
                let (Some(rule), Some(extra_alpha), Some(_flags)) =
                    (reader.read_i32(), reader.read_f32(), reader.read_i32())
                else {
                    break;
                };
                ctx.composite = CompositeOp::Alpha {
                    rule,
                    extra_alpha: extra_alpha.clamp(0.0, 1.0),
                };
            }

            OP_SET_XOR_COMPOSITE => {
                let Some(xor_pixel) = reader.read_i32() else {
                    break;
                };
                ctx.composite = CompositeOp::Xor {
                    xor_pixel,
                    alpha_mask: 0xFF00_0000u32.cast_signed(),
                };
            }

            OP_RESET_COMPOSITE => {
                ctx.composite = CompositeOp::default();
            }

            OP_SET_TRANSFORM => {
                let (Some(m00), Some(m10), Some(m01), Some(m11), Some(m02), Some(m12)) = (
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                ) else {
                    break;
                };
                ctx.transform = [m00, m10, m01, m11, m02, m12];
                ctx.has_transform = true;
            }

            OP_RESET_TRANSFORM => {
                ctx.transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                ctx.has_transform = false;
            }

            OP_RESET_PAINT => {
                ctx.paint = BufferedPaint::default();
            }

            OP_SET_COLOR => {
                let Some(pixel) = reader.read_u32() else {
                    break;
                };
                ctx.paint = BufferedPaint::Color(unpremultiply_argb(pixel));
            }

            OP_SET_GRADIENT_PAINT => {
                let (
                    Some(_use_mask),
                    Some(cyclic),
                    Some(p0),
                    Some(p1),
                    Some(p3),
                    Some(px1),
                    Some(px2),
                ) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_u32(),
                    reader.read_u32(),
                )
                else {
                    break;
                };
                ctx.paint = BufferedPaint::Gradient {
                    cyclic: cyclic != 0,
                    p0,
                    p1,
                    p3,
                    argb1: unpremultiply_argb(px1),
                    argb2: unpremultiply_argb(px2),
                };
            }

            OP_SET_LINEAR_GRADIENT_PAINT => {
                let (
                    Some(_use_mask),
                    Some(_linear),
                    Some(cycle_method),
                    Some(num_stops),
                    Some(p0),
                    Some(p1),
                    Some(p3),
                ) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                )
                else {
                    break;
                };
                let n = usize::try_from(num_stops).unwrap_or(0);
                let mut fractions = Vec::with_capacity(n);
                let mut argb_stops = Vec::with_capacity(n);
                for _ in 0..n {
                    let Some(f) = reader.read_f32() else {
                        break;
                    };
                    fractions.push(f);
                }
                for _ in 0..n {
                    let Some(px) = reader.read_u32() else {
                        break;
                    };
                    argb_stops.push(unpremultiply_argb(px));
                }
                ctx.paint = BufferedPaint::LinearGradient {
                    cycle_method,
                    p0: f64::from(p0),
                    p1: f64::from(p1),
                    p3: f64::from(p3),
                    fractions,
                    argb_stops,
                };
            }

            OP_SET_RADIAL_GRADIENT_PAINT => {
                let (
                    Some(_use_mask),
                    Some(_linear),
                    Some(num_stops),
                    Some(cycle_method),
                    Some(m00),
                    Some(m01),
                    Some(m02),
                    Some(m10),
                    Some(m11),
                    Some(m12),
                    Some(focus_x),
                ) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                )
                else {
                    break;
                };
                let n = usize::try_from(num_stops).unwrap_or(0);
                let mut fractions = Vec::with_capacity(n);
                let mut argb_stops = Vec::with_capacity(n);
                for _ in 0..n {
                    let Some(f) = reader.read_f32() else {
                        break;
                    };
                    fractions.push(f);
                }
                for _ in 0..n {
                    let Some(px) = reader.read_u32() else {
                        break;
                    };
                    argb_stops.push(unpremultiply_argb(px));
                }
                ctx.paint = BufferedPaint::RadialGradient {
                    cycle_method,
                    m00: f64::from(m00),
                    m01: f64::from(m01),
                    m02: f64::from(m02),
                    m10: f64::from(m10),
                    m11: f64::from(m11),
                    m12: f64::from(m12),
                    focus_x: f64::from(focus_x),
                    fractions,
                    argb_stops,
                };
            }

            OP_SET_TEXTURE_PAINT => {
                let (
                    Some(_use_mask),
                    Some(filter),
                    Some(src_ops),
                    Some(xp0),
                    Some(xp1),
                    Some(xp3),
                    Some(yp0),
                    Some(yp1),
                    Some(yp3),
                ) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                )
                else {
                    break;
                };
                ctx.paint = BufferedPaint::Texture {
                    src_ops,
                    filter: filter != 0,
                    xp0,
                    xp1,
                    xp3,
                    yp0,
                    yp1,
                    yp3,
                };
            }

            OP_ENABLE_CONVOLVE_OP => {
                let (Some(_src), Some(_edge), Some(kw), Some(kh)) = (
                    reader.read_i64(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                let count = usize::try_from(kw)
                    .unwrap_or(0)
                    .saturating_mul(usize::try_from(kh).unwrap_or(0));
                if reader.skip(count.saturating_mul(4)).is_none() {
                    break;
                }
            }

            OP_ENABLE_RESCALE_OP => {
                // pSrc (8) + nonPremult (4) + 4 scale floats (16) + 4 offset floats (16) = 44 bytes
                if reader.skip(44).is_none() {
                    break;
                }
            }

            OP_ENABLE_LOOKUP_OP => {
                let (
                    Some(_src),
                    Some(_non_premult),
                    Some(short_data),
                    Some(num_bands),
                    Some(band_len),
                    Some(_offset),
                ) = (
                    reader.read_i64(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                )
                else {
                    break;
                };
                let elem_bytes = if short_data != 0 { 2usize } else { 1usize };
                let raw_bytes = usize::try_from(num_bands)
                    .unwrap_or(0)
                    .saturating_mul(usize::try_from(band_len).unwrap_or(0))
                    .saturating_mul(elem_bytes);
                let padded = (raw_bytes + 3) & !3;
                if reader.skip(padded).is_none() {
                    break;
                }
            }

            OP_DRAW_LINE => {
                let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                if !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    if let Some((_, dirty)) = ctx.clip.clipped_bounds(
                        x1.min(x2),
                        y1.min(y2),
                        x1.max(x2).saturating_add(1),
                        y1.max(y2).saturating_add(1),
                        dst.width,
                        dst.height,
                    ) {
                        dst.with_writer_dirty(Some(dirty), |writer| {
                            draw_line_on_writer(
                                writer,
                                &ctx.clip,
                                ctx.composite,
                                &paint,
                                x1,
                                y1,
                                x2,
                                y2,
                                true,
                            );
                        })?;
                    }
                }
            }

            OP_DRAW_RECT => {
                let (Some(x), Some(y), Some(w), Some(h)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                if w >= 0
                    && h >= 0
                    && !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    if let Some((_, dirty)) = ctx.clip.clipped_bounds(
                        x,
                        y,
                        x.saturating_add(w).saturating_add(1),
                        y.saturating_add(h).saturating_add(1),
                        dst.width,
                        dst.height,
                    ) {
                        dst.with_writer_dirty(Some(dirty), |writer| {
                            if w == 0 || h == 0 {
                                fill_rect_with_paint(
                                    writer,
                                    &ctx.clip,
                                    ctx.composite,
                                    &paint,
                                    x,
                                    y,
                                    w.saturating_add(1),
                                    h.saturating_add(1),
                                );
                            } else {
                                fill_rect_with_paint(
                                    writer,
                                    &ctx.clip,
                                    ctx.composite,
                                    &paint,
                                    x,
                                    y,
                                    w.saturating_add(1),
                                    1,
                                );
                                fill_rect_with_paint(
                                    writer,
                                    &ctx.clip,
                                    ctx.composite,
                                    &paint,
                                    x,
                                    y.saturating_add(h),
                                    w.saturating_add(1),
                                    1,
                                );
                                if h > 1 {
                                    fill_rect_with_paint(
                                        writer,
                                        &ctx.clip,
                                        ctx.composite,
                                        &paint,
                                        x,
                                        y.saturating_add(1),
                                        1,
                                        h - 1,
                                    );
                                    fill_rect_with_paint(
                                        writer,
                                        &ctx.clip,
                                        ctx.composite,
                                        &paint,
                                        x.saturating_add(w),
                                        y.saturating_add(1),
                                        1,
                                        h - 1,
                                    );
                                }
                            }
                        })?;
                    }
                }
            }

            OP_DRAW_POLY => {
                let (Some(n_pts), Some(is_closed), Some(tx), Some(ty)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                let n = usize::try_from(n_pts).unwrap_or(0);
                let mut xs = Vec::with_capacity(n);
                let mut ys = Vec::with_capacity(n);
                for _ in 0..n {
                    let Some(v) = reader.read_i32() else {
                        break;
                    };
                    xs.push(v);
                }
                for _ in 0..n {
                    let Some(v) = reader.read_i32() else {
                        break;
                    };
                    ys.push(v);
                }
                if xs.len() == n
                    && ys.len() == n
                    && n >= 2
                    && !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    draw_poly_on_surface(
                        &dst,
                        &ctx.clip,
                        ctx.composite,
                        &paint,
                        &xs,
                        &ys,
                        n,
                        is_closed != 0,
                        tx,
                        ty,
                    )?;
                }
            }

            OP_DRAW_PIXEL => {
                let (Some(x), Some(y)) = (reader.read_i32(), reader.read_i32()) else {
                    break;
                };
                if ctx.clip.contains(x, y)
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                    && let Some((_, dirty)) = ctx.clip.clipped_bounds(
                        x,
                        y,
                        x.saturating_add(1),
                        y.saturating_add(1),
                        dst.width,
                        dst.height,
                    )
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    dst.with_writer_dirty(Some(dirty), |writer| {
                        let c = paint.sample(x, y);
                        writer.blend_pixel(x, y, c, ctx.composite, 255);
                    })?;
                }
            }

            OP_DRAW_SCANLINES => {
                let Some(count) = reader.read_i32() else {
                    break;
                };
                let n = usize::try_from(count).unwrap_or(0);
                let mut lines: Vec<[i32; 3]> = Vec::with_capacity(n);
                let mut min_x = i32::MAX;
                let mut min_y = i32::MAX;
                let mut max_x = i32::MIN;
                let mut max_y = i32::MIN;
                for _ in 0..n {
                    let (Some(x1), Some(x2), Some(y)) =
                        (reader.read_i32(), reader.read_i32(), reader.read_i32())
                    else {
                        break;
                    };
                    if x1 < x2 {
                        min_x = min_x.min(x1);
                        max_x = max_x.max(x2);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y.saturating_add(1));
                        lines.push([x1, x2, y]);
                    }
                }
                if !lines.is_empty()
                    && !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                    && let Some((_, dirty)) = ctx
                        .clip
                        .clipped_bounds(min_x, min_y, max_x, max_y, dst.width, dst.height)
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    dst.with_writer_dirty(Some(dirty), |writer| {
                        for [x1, x2, y] in lines {
                            fill_rect_with_paint(
                                writer,
                                &ctx.clip,
                                ctx.composite,
                                &paint,
                                x1,
                                y,
                                x2 - x1,
                                1,
                            );
                        }
                    })?;
                }
            }

            OP_DRAW_PARALLELOGRAM | OP_DRAW_AAPARALLELOGRAM => {
                let (
                    Some(x),
                    Some(y),
                    Some(dx1),
                    Some(dy1),
                    Some(dx2),
                    Some(dy2),
                    Some(lw1),
                    Some(lw2),
                ) = (
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                )
                else {
                    break;
                };
                if !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    exec_draw_parallelogram(
                        &dst,
                        &ctx.clip,
                        ctx.composite,
                        &paint,
                        f64::from(x),
                        f64::from(y),
                        f64::from(dx1),
                        f64::from(dy1),
                        f64::from(dx2),
                        f64::from(dy2),
                        f64::from(lw1),
                        f64::from(lw2),
                        opcode == OP_DRAW_AAPARALLELOGRAM,
                    )?;
                }
            }

            OP_FILL_RECT => {
                let (Some(x), Some(y), Some(w), Some(h)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                if w > 0
                    && h > 0
                    && !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                    && let Some((_, dirty)) = ctx.clip.clipped_bounds(
                        x,
                        y,
                        x.saturating_add(w),
                        y.saturating_add(h),
                        dst.width,
                        dst.height,
                    )
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    dst.with_writer_dirty(Some(dirty), |writer| {
                        fill_rect_with_paint(writer, &ctx.clip, ctx.composite, &paint, x, y, w, h);
                    })?;
                }
            }

            OP_FILL_SPANS => {
                let Some(count) = reader.read_i32() else {
                    break;
                };
                let n = usize::try_from(count).unwrap_or(0);
                let mut spans: Vec<[i32; 4]> = Vec::with_capacity(n);
                let mut min_x = i32::MAX;
                let mut min_y = i32::MAX;
                let mut max_x = i32::MIN;
                let mut max_y = i32::MIN;
                for _ in 0..n {
                    let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                        reader.read_i32(),
                        reader.read_i32(),
                        reader.read_i32(),
                        reader.read_i32(),
                    ) else {
                        break;
                    };
                    if x1 < x2 && y1 < y2 {
                        min_x = min_x.min(x1);
                        min_y = min_y.min(y1);
                        max_x = max_x.max(x2);
                        max_y = max_y.max(y2);
                        spans.push([x1, y1, x2, y2]);
                    }
                }
                if !spans.is_empty()
                    && !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                    && let Some((_, dirty)) = ctx
                        .clip
                        .clipped_bounds(min_x, min_y, max_x, max_y, dst.width, dst.height)
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    dst.with_writer_dirty(Some(dirty), |writer| {
                        for [x1, y1, x2, y2] in spans {
                            fill_rect_with_paint(
                                writer,
                                &ctx.clip,
                                ctx.composite,
                                &paint,
                                x1,
                                y1,
                                x2 - x1,
                                y2 - y1,
                            );
                        }
                    })?;
                }
            }

            OP_FILL_PARALLELOGRAM | OP_FILL_AAPARALLELOGRAM => {
                let (Some(x), Some(y), Some(dx1), Some(dy1), Some(dx2), Some(dy2)) = (
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                    reader.read_f32(),
                ) else {
                    break;
                };
                if !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    exec_fill_parallelogram(
                        &dst,
                        &ctx.clip,
                        ctx.composite,
                        &paint,
                        f64::from(x),
                        f64::from(y),
                        f64::from(dx1),
                        f64::from(dy1),
                        f64::from(dx2),
                        f64::from(dy2),
                        opcode == OP_FILL_AAPARALLELOGRAM,
                    )?;
                }
            }

            OP_COPY_AREA => {
                let (Some(x), Some(y), Some(w), Some(h), Some(dx), Some(dy)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                exec_copy_area(vm, &ctx, &ref_map, x, y, w, h, dx, dy)?;
            }

            OP_BLIT => {
                let (
                    Some(packed_params),
                    Some(sx1),
                    Some(sy1),
                    Some(sx2),
                    Some(sy2),
                    Some(dx1),
                    Some(dy1),
                    Some(dx2),
                    Some(dy2),
                    Some(p_src),
                    Some(p_dst),
                ) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_f64(),
                    reader.read_i64(),
                    reader.read_i64(),
                )
                else {
                    break;
                };
                exec_blit(
                    vm,
                    &ctx,
                    &ref_map,
                    packed_params,
                    sx1,
                    sy1,
                    sx2,
                    sy2,
                    dx1,
                    dy1,
                    dx2,
                    dy2,
                    p_src,
                    p_dst,
                )?;
            }

            OP_MASK_FILL => {
                let (
                    Some(x),
                    Some(y),
                    Some(w),
                    Some(h),
                    Some(mask_off),
                    Some(mask_scan),
                    Some(mask_len),
                ) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                )
                else {
                    break;
                };
                let mlen = usize::try_from(mask_len).unwrap_or(0);
                let mask_slice = match mlen {
                    0 => None,
                    len => {
                        let Some(slice) = reader.read_bytes(len) else {
                            break;
                        };
                        Some(slice)
                    }
                };
                if !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    exec_mask_fill(
                        &dst,
                        &ctx.clip,
                        ctx.composite,
                        &paint,
                        x,
                        y,
                        w,
                        h,
                        mask_off,
                        mask_scan,
                        mask_slice,
                    )?;
                }
            }

            OP_MASK_BLIT => {
                let (Some(dst_x), Some(dst_y), Some(w), Some(h)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                ) else {
                    break;
                };
                let wu = usize::try_from(w).unwrap_or(0);
                let hu = usize::try_from(h).unwrap_or(0);
                let pixel_bytes = wu.saturating_mul(hu).saturating_mul(4);
                let Some(tile_bytes) = reader.read_bytes(pixel_bytes) else {
                    break;
                };
                if w > 0
                    && h > 0
                    && !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    exec_mask_blit(
                        &dst,
                        &ctx.clip,
                        ctx.composite,
                        dst_x,
                        dst_y,
                        w,
                        h,
                        tile_bytes,
                    )?;
                }
            }

            OP_SURFACE_TO_SW_BLIT => {
                let (
                    Some(sx),
                    Some(sy),
                    Some(dx),
                    Some(dy),
                    Some(w),
                    Some(h),
                    Some(_dst_type),
                    Some(p_src),
                    Some(p_dst),
                ) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_i64(),
                    reader.read_i64(),
                )
                else {
                    break;
                };
                exec_surface_to_sw_blit(vm, &ref_map, sx, sy, dx, dy, w, h, p_src, p_dst)?;
            }

            OP_DRAW_GLYPH_LIST => {
                let (Some(num_glyphs), Some(packed_params), Some(orig_x), Some(orig_y)) = (
                    reader.read_i32(),
                    reader.read_i32(),
                    reader.read_f32(),
                    reader.read_f32(),
                ) else {
                    break;
                };
                let n = usize::try_from(num_glyphs).unwrap_or(0);
                let use_positions = (packed_params & 1) != 0;
                let rgb_order = (packed_params & 4) != 0;
                let lcd_contrast = (packed_params >> 8) & 0xFF;
                let mut images = Vec::with_capacity(n);
                for _ in 0..n {
                    let Some(ptr) = reader.read_i64() else {
                        break;
                    };
                    images.push(ptr);
                }
                let mut positions = Vec::new();
                if use_positions {
                    positions.reserve(n.saturating_mul(2));
                    for _ in 0..n.saturating_mul(2) {
                        let Some(pos_v) = reader.read_f32() else {
                            break;
                        };
                        positions.push(pos_v);
                    }
                }
                if images.len() == n
                    && n > 0
                    && !ctx.clip.is_empty()
                    && let Some(dst) = resolve_surface_desc(vm, ctx.dst_ops, &ref_map)?
                {
                    let paint = PaintSampler::from_paint(vm, &ctx.paint, &ref_map)?;
                    exec_draw_glyph_list(
                        vm,
                        &dst,
                        &ctx.clip,
                        ctx.composite,
                        &paint,
                        n,
                        use_positions,
                        rgb_order,
                        lcd_contrast,
                        orig_x,
                        orig_y,
                        &images,
                        &positions,
                    )?;
                }
            }

            _ => {
                // Unknown opcode; stop decoding this buffer rather than misaligning.
                break;
            }
        }
    }

    *pipe.context.write() = ctx;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_i32(buf: &mut Vec<u8>, value: i32) {
        buf.extend_from_slice(&value.to_ne_bytes());
    }

    fn push_i64(buf: &mut Vec<u8>, value: i64) {
        buf.extend_from_slice(&value.to_ne_bytes());
    }

    fn push_f32(buf: &mut Vec<u8>, value: f32) {
        buf.extend_from_slice(&value.to_ne_bytes());
    }

    fn push_f64(buf: &mut Vec<u8>, value: f64) {
        buf.extend_from_slice(&value.to_ne_bytes());
    }

    fn read_pixmap_pixel<V: VM + ?Sized>(vm: &V, p_data: i64, x: usize, y: usize) -> u32 {
        let awt = AwtDisplayState::try_for_vm(vm).expect("awt state");
        let target = awt.surfaces.read().get(&p_data).copied().expect("surface");
        let SurfaceTarget::Pixmap { id } = target else {
            panic!("expected pixmap target");
        };
        let pixmaps = awt.pixmaps.read();
        let pix = pixmaps.get(&id).expect("pixmap");
        let stride = usize::try_from(pix.width).expect("width");
        pix.pixels.get(y * stride + x).copied().expect("pixel")
    }

    #[tokio::test]
    async fn test_flush_buffer_fill_clip_copy_and_blit() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let null_val = Value::Object(None);
        let cfg = create_config_info(vm.as_ref())?;
        let dst = init_surface_ops(vm.as_ref(), &null_val, cfg, 0, 0, 0, 0, true)?;
        assert!(init_surface_backing(
            vm.as_ref(),
            &null_val,
            dst,
            true,
            16,
            16
        )?);
        let src = init_surface_ops(vm.as_ref(), &null_val, cfg, 0, 0, 0, 0, false)?;
        assert!(init_surface_backing(
            vm.as_ref(),
            &null_val,
            src,
            false,
            8,
            8
        )?);

        let mut cmd = Vec::new();
        // Fill src (8x8) with solid red (premultiplied ARGB 0xFF_FF_00_00).
        push_i32(&mut cmd, OP_SET_SURFACES);
        push_i64(&mut cmd, src);
        push_i64(&mut cmd, src);
        push_i32(&mut cmd, OP_RESET_CLIP);
        push_i32(&mut cmd, OP_SET_ALPHA_COMPOSITE);
        push_i32(&mut cmd, RULE_SRC);
        push_f32(&mut cmd, 1.0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, OP_SET_COLOR);
        push_i32(&mut cmd, 0xFFFF_0000u32.cast_signed());
        push_i32(&mut cmd, OP_FILL_RECT);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 8);
        push_i32(&mut cmd, 8);

        // Fill dst (16x16) with solid blue, then clip to [2, 2, 10, 10] and TextureToSurfaceBlit src.
        push_i32(&mut cmd, OP_SET_SURFACES);
        push_i64(&mut cmd, dst);
        push_i64(&mut cmd, dst);
        push_i32(&mut cmd, OP_RESET_CLIP);
        push_i32(&mut cmd, OP_SET_COLOR);
        push_i32(&mut cmd, 0xFF00_00FFu32.cast_signed());
        push_i32(&mut cmd, OP_FILL_RECT);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 16);
        push_i32(&mut cmd, 16);

        push_i32(&mut cmd, OP_SET_RECT_CLIP);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 6);
        push_i32(&mut cmd, 6);
        // IsoBlit + TextureToSurfaceBlit (bit 0 | bit 3 = 9): must honor clip [2..6, 2..6].
        push_i32(&mut cmd, OP_BLIT);
        push_i32(&mut cmd, 1 | 8);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 8);
        push_i32(&mut cmd, 8);
        push_f64(&mut cmd, 0.0);
        push_f64(&mut cmd, 0.0);
        push_f64(&mut cmd, 8.0);
        push_f64(&mut cmd, 8.0);
        push_i64(&mut cmd, src);
        push_i64(&mut cmd, dst);

        // Copy [2..6, 2..6] by (+8, +8) -> [10..14, 10..14] after resetting clip.
        push_i32(&mut cmd, OP_RESET_CLIP);
        push_i32(&mut cmd, OP_COPY_AREA);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 4);
        push_i32(&mut cmd, 4);
        push_i32(&mut cmd, 8);
        push_i32(&mut cmd, 8);

        let addr = vm.native_memory().allocate(cmd.len()).expect("allocate");
        vm.native_memory().write_bytes(addr, &cmd);
        let limit = i32::try_from(cmd.len()).expect("limit");
        flush_buffer(vm.as_ref(), &null_val, addr, limit)?;
        vm.native_memory().free(addr);

        // Unclipped region stays blue; clipped blit painted red; copy_area moved red to (11, 11).
        assert_eq!(read_pixmap_pixel(vm.as_ref(), dst, 0, 0), 0xFF_00_00_FF);
        assert_eq!(read_pixmap_pixel(vm.as_ref(), dst, 3, 3), 0xFF_FF_00_00);
        assert_eq!(read_pixmap_pixel(vm.as_ref(), dst, 7, 7), 0xFF_00_00_FF);
        assert_eq!(read_pixmap_pixel(vm.as_ref(), dst, 11, 11), 0xFF_FF_00_00);
        Ok(())
    }

    fn flush_cmd<V: VM + ?Sized>(vm: &V, rq: &Value, cmd: &[u8]) -> Result<()> {
        let addr = vm
            .native_memory()
            .allocate(cmd.len().max(1))
            .expect("alloc");
        vm.native_memory().write_bytes(addr, cmd);
        let limit = i32::try_from(cmd.len()).unwrap_or(0);
        let res = flush_buffer(vm, rq, addr, limit);
        vm.native_memory().free(addr);
        res
    }

    fn push_u32(buf: &mut Vec<u8>, value: u32) {
        buf.extend_from_slice(&value.to_ne_bytes());
    }

    #[expect(clippy::too_many_lines)]
    fn build_paint_and_shape_cmds(
        dst: i64,
        tex_src: i64,
        win_surf: i64,
        win_handle: i64,
    ) -> Vec<u8> {
        let mut cmd = Vec::new();
        // Set destination, test noops, sync, swap_buffers, scratch, dispose_config, flush_surface.
        push_i32(&mut cmd, OP_SET_SURFACES);
        push_i64(&mut cmd, tex_src);
        push_i64(&mut cmd, win_surf);
        push_i32(&mut cmd, OP_NOOP);
        push_i32(&mut cmd, OP_RESTORE_DEVICES);
        push_i32(&mut cmd, OP_DISABLE_CONVOLVE_OP);
        push_i32(&mut cmd, OP_DISABLE_RESCALE_OP);
        push_i32(&mut cmd, OP_DISABLE_LOOKUP_OP);
        push_i32(&mut cmd, OP_SYNC);
        push_i32(&mut cmd, OP_FLUSH_SURFACE);
        push_i64(&mut cmd, win_surf);
        push_i32(&mut cmd, OP_SWAP_BUFFERS);
        push_i64(&mut cmd, win_handle);
        push_i32(&mut cmd, OP_SET_SCRATCH_SURFACE);
        push_i64(&mut cmd, 0x100);
        push_i32(&mut cmd, OP_DISPOSE_CONFIG);
        push_i64(&mut cmd, 0x100);

        // Convolve / Rescale / Lookup ops (byte and short variants).
        push_i32(&mut cmd, OP_ENABLE_CONVOLVE_OP);
        push_i64(&mut cmd, tex_src);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        for _ in 0..4 {
            push_f32(&mut cmd, 0.25);
        }
        push_i32(&mut cmd, OP_ENABLE_RESCALE_OP);
        cmd.extend_from_slice(&[0u8; 44]);
        push_i32(&mut cmd, OP_ENABLE_LOOKUP_OP);
        push_i64(&mut cmd, tex_src);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0); // byte data
        push_i32(&mut cmd, 1);
        push_i32(&mut cmd, 3);
        push_i32(&mut cmd, 0);
        cmd.extend_from_slice(&[1, 2, 3, 0]); // padded to 4
        push_i32(&mut cmd, OP_ENABLE_LOOKUP_OP);
        push_i64(&mut cmd, tex_src);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 1); // short data
        push_i32(&mut cmd, 1);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 0);
        cmd.extend_from_slice(&[0u8; 4]);

        // Switch to dst pixmap.
        push_i32(&mut cmd, OP_SET_SURFACES);
        push_i64(&mut cmd, tex_src);
        push_i64(&mut cmd, dst);

        // Empty rect clip, empty shape clip, valid shape clip, then reset clip.
        push_i32(&mut cmd, OP_SET_RECT_CLIP);
        push_i32(&mut cmd, 5);
        push_i32(&mut cmd, 5);
        push_i32(&mut cmd, 5);
        push_i32(&mut cmd, 5);
        push_i32(&mut cmd, OP_BEGIN_SHAPE_CLIP);
        push_i32(&mut cmd, OP_END_SHAPE_CLIP);
        push_i32(&mut cmd, OP_BEGIN_SHAPE_CLIP);
        push_i32(&mut cmd, OP_SET_SHAPE_CLIP_SPANS);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 16);
        push_i32(&mut cmd, 16);
        push_i32(&mut cmd, 16);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 32);
        push_i32(&mut cmd, 32);
        push_i32(&mut cmd, OP_END_SHAPE_CLIP);

        // XOR composite and reset composite.
        push_i32(&mut cmd, OP_SET_XOR_COMPOSITE);
        push_i32(&mut cmd, 0x00FF_00FF);
        push_i32(&mut cmd, OP_SET_COLOR);
        push_u32(&mut cmd, 0xFF_11_22_33);
        push_i32(&mut cmd, OP_DRAW_PIXEL);
        push_i32(&mut cmd, 1);
        push_i32(&mut cmd, 1);
        push_i32(&mut cmd, OP_RESET_COMPOSITE);
        push_i32(&mut cmd, OP_RESET_CLIP);

        // Gradient paint (non-cyclic and cyclic), draw lines (horiz, vert, diag), draw rects (0/1/tall).
        for cyclic in [0, 1] {
            push_i32(&mut cmd, OP_SET_GRADIENT_PAINT);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, cyclic);
            push_f64(&mut cmd, 0.05);
            push_f64(&mut cmd, 0.02);
            push_f64(&mut cmd, 0.1);
            push_u32(&mut cmd, 0xFF_FF_00_00);
            push_u32(&mut cmd, 0xFF_00_00_FF);
            push_i32(&mut cmd, OP_FILL_RECT);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 8);
            push_i32(&mut cmd, 8);
        }

        // Linear gradient paint with cycle_method 0 (NO_CYCLE), 1 (REFLECT), 2 (REPEAT).
        for cycle in [0, 1, 2] {
            push_i32(&mut cmd, OP_SET_LINEAR_GRADIENT_PAINT);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, cycle);
            push_i32(&mut cmd, 3);
            push_f32(&mut cmd, 0.1);
            push_f32(&mut cmd, 0.05);
            push_f32(&mut cmd, -0.2);
            push_f32(&mut cmd, 0.0);
            push_f32(&mut cmd, 0.5);
            push_f32(&mut cmd, 1.0);
            push_u32(&mut cmd, 0xFF_FF_00_00);
            push_u32(&mut cmd, 0xFF_00_FF_00);
            push_u32(&mut cmd, 0xFF_00_00_FF);
            push_i32(&mut cmd, OP_FILL_RECT);
            push_i32(&mut cmd, 8);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 8);
            push_i32(&mut cmd, 8);
        }

        // Radial gradient paint (focus_x == 0 and focus_x != 0).
        for focus_x in [0.0f32, 0.4f32] {
            push_i32(&mut cmd, OP_SET_RADIAL_GRADIENT_PAINT);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 2);
            push_i32(&mut cmd, 1);
            push_f32(&mut cmd, 0.1);
            push_f32(&mut cmd, 0.0);
            push_f32(&mut cmd, -1.2);
            push_f32(&mut cmd, 0.0);
            push_f32(&mut cmd, 0.1);
            push_f32(&mut cmd, -1.2);
            push_f32(&mut cmd, focus_x);
            push_f32(&mut cmd, 0.0);
            push_f32(&mut cmd, 1.0);
            push_u32(&mut cmd, 0xFF_FF_FF_00);
            push_u32(&mut cmd, 0xFF_00_FF_FF);
            push_i32(&mut cmd, OP_FILL_RECT);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 8);
            push_i32(&mut cmd, 12);
            push_i32(&mut cmd, 12);
        }

        // Texture paint (filtered & nearest, plus fallback invalid src_ops).
        for (src_id, filter) in [(tex_src, 0), (tex_src, 1), (0, 0)] {
            push_i32(&mut cmd, OP_SET_TEXTURE_PAINT);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, filter);
            push_i64(&mut cmd, src_id);
            push_f64(&mut cmd, 0.25);
            push_f64(&mut cmd, 0.0);
            push_f64(&mut cmd, 0.0);
            push_f64(&mut cmd, 0.0);
            push_f64(&mut cmd, 0.25);
            push_f64(&mut cmd, 0.0);
            push_i32(&mut cmd, OP_FILL_RECT);
            push_i32(&mut cmd, 16);
            push_i32(&mut cmd, 0);
            push_i32(&mut cmd, 8);
            push_i32(&mut cmd, 8);
        }

        // Reset paint, draw line / rect / poly / scanlines / spans / parallelograms.
        push_i32(&mut cmd, OP_RESET_PAINT);
        push_i32(&mut cmd, OP_SET_COLOR);
        push_u32(&mut cmd, 0xFF_12_34_56);
        for (x1, y1, x2, y2) in [(1, 1, 10, 1), (2, 1, 2, 10), (1, 1, 10, 10)] {
            push_i32(&mut cmd, OP_DRAW_LINE);
            push_i32(&mut cmd, x1);
            push_i32(&mut cmd, y1);
            push_i32(&mut cmd, x2);
            push_i32(&mut cmd, y2);
        }
        for (x, y, w, h) in [(1, 1, 0, 0), (2, 2, 4, 1), (3, 3, 6, 6)] {
            push_i32(&mut cmd, OP_DRAW_RECT);
            push_i32(&mut cmd, x);
            push_i32(&mut cmd, y);
            push_i32(&mut cmd, w);
            push_i32(&mut cmd, h);
        }
        for is_closed in [0, 1] {
            push_i32(&mut cmd, OP_DRAW_POLY);
            push_i32(&mut cmd, 3);
            push_i32(&mut cmd, is_closed);
            push_i32(&mut cmd, 1);
            push_i32(&mut cmd, 1);
            for v in [0, 6, 3] {
                push_i32(&mut cmd, v);
            }
            for v in [0, 0, 6] {
                push_i32(&mut cmd, v);
            }
        }
        push_i32(&mut cmd, OP_DRAW_SCANLINES);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 10);
        push_i32(&mut cmd, 20);
        push_i32(&mut cmd, 4);
        push_i32(&mut cmd, 12);
        push_i32(&mut cmd, 21);

        push_i32(&mut cmd, OP_FILL_SPANS);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 1);
        push_i32(&mut cmd, 22);
        push_i32(&mut cmd, 8);
        push_i32(&mut cmd, 25);
        push_i32(&mut cmd, 10);
        push_i32(&mut cmd, 22);
        push_i32(&mut cmd, 14);
        push_i32(&mut cmd, 26);

        // Fill parallelograms: axis-aligned both orientations, tilted, and AA.
        for (op, x, y, dx1, dy1, dx2, dy2) in [
            (OP_FILL_PARALLELOGRAM, 1.0f32, 1.0, 5.0, 0.0, 0.0, 5.0),
            (OP_FILL_PARALLELOGRAM, 1.0, 1.0, 0.0, 5.0, 5.0, 0.0),
            (OP_FILL_PARALLELOGRAM, 4.0, 4.0, 6.0, 2.0, 1.0, 5.0),
            (OP_FILL_AAPARALLELOGRAM, 8.0, 8.0, 6.0, 2.0, 1.0, 5.0),
        ] {
            push_i32(&mut cmd, op);
            push_f32(&mut cmd, x);
            push_f32(&mut cmd, y);
            push_f32(&mut cmd, dx1);
            push_f32(&mut cmd, dy1);
            push_f32(&mut cmd, dx2);
            push_f32(&mut cmd, dy2);
        }

        // Draw parallelograms: non-AA & AA, hollow (lw<1) & solid (lw>=1).
        for (op, lw) in [
            (OP_DRAW_PARALLELOGRAM, 0.25f32),
            (OP_DRAW_PARALLELOGRAM, 1.2),
            (OP_DRAW_AAPARALLELOGRAM, 0.25),
            (OP_DRAW_AAPARALLELOGRAM, 1.2),
        ] {
            push_i32(&mut cmd, op);
            push_f32(&mut cmd, 12.0);
            push_f32(&mut cmd, 12.0);
            push_f32(&mut cmd, 8.0);
            push_f32(&mut cmd, 1.0);
            push_f32(&mut cmd, 1.0);
            push_f32(&mut cmd, 8.0);
            push_f32(&mut cmd, lw);
            push_f32(&mut cmd, lw);
        }
        cmd
    }

    #[expect(clippy::too_many_lines)]
    fn build_blit_mask_glyph_cmds(
        dst: i64,
        tex_src: i64,
        sw_p_data: i64,
        gray_glyph: i64,
        lcd_glyph: i64,
        mono_glyph: i64,
    ) -> Vec<u8> {
        let mut cmd = Vec::new();
        push_i32(&mut cmd, OP_SET_SURFACES);
        push_i64(&mut cmd, tex_src);
        push_i64(&mut cmd, dst);
        push_i32(&mut cmd, OP_RESET_CLIP);
        push_i32(&mut cmd, OP_RESET_COMPOSITE);
        push_i32(&mut cmd, OP_SET_COLOR);
        push_u32(&mut cmd, 0xFF_EE_33_11);

        // OP_MASK_FILL with explicit mask and with mask_len = 0 (solid fill).
        push_i32(&mut cmd, OP_MASK_FILL);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 4);
        cmd.extend_from_slice(&[255, 128, 64, 0]);
        push_i32(&mut cmd, OP_MASK_FILL);
        push_i32(&mut cmd, 4);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);

        // OP_MASK_BLIT (2x2 premultiplied ARGB tile).
        push_i32(&mut cmd, OP_MASK_BLIT);
        push_i32(&mut cmd, 6);
        push_i32(&mut cmd, 6);
        push_i32(&mut cmd, 2);
        push_i32(&mut cmd, 2);
        for px in [
            0xFF_11_22_33u32,
            0x80_40_20_10,
            0x00_00_00_00,
            0xFF_AA_BB_CC,
        ] {
            push_u32(&mut cmd, px);
        }

        // OP_BLIT: sw-to-texture, scaled bilinear/bicubic, transformed (valid & singular).
        let push_blit =
            |cmd: &mut Vec<u8>, packed: i32, dx2: f64, dy2: f64, p_src: i64, p_dst: i64| {
                push_i32(cmd, OP_BLIT);
                push_i32(cmd, packed);
                push_i32(cmd, 0);
                push_i32(cmd, 0);
                push_i32(cmd, 4);
                push_i32(cmd, 4);
                push_f64(cmd, 1.0);
                push_f64(cmd, 1.0);
                push_f64(cmd, dx2);
                push_f64(cmd, dy2);
                push_i64(cmd, p_src);
                push_i64(cmd, p_dst);
            };
        push_blit(&mut cmd, 8, 5.0, 5.0, tex_src, dst); // sw-to-texture
        push_blit(&mut cmd, 1 | (2 << 8), 9.0, 9.0, tex_src, dst); // scaled bilinear
        push_blit(&mut cmd, 1 | (3 << 8), 7.0, 7.0, tex_src, dst); // scaled bicubic

        push_i32(&mut cmd, OP_SET_TRANSFORM);
        for v in [1.5, 0.2, -0.2, 1.5, 4.0, 4.0] {
            push_f64(&mut cmd, v);
        }
        push_blit(&mut cmd, 2 | (2 << 8), 5.0, 5.0, tex_src, dst); // transformed blit
        push_i32(&mut cmd, OP_SET_TRANSFORM);
        for v in [0.0, 0.0, 0.0, 0.0, 0.0, 0.0] {
            push_f64(&mut cmd, v);
        }
        push_blit(&mut cmd, 2, 5.0, 5.0, tex_src, dst); // singular transform
        push_i32(&mut cmd, OP_RESET_TRANSFORM);

        // OP_SURFACE_TO_SW_BLIT (pixmap -> BufImgSurfaceData via refSet).
        push_i32(&mut cmd, OP_SURFACE_TO_SW_BLIT);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 4);
        push_i32(&mut cmd, 4);
        push_i32(&mut cmd, 0);
        push_i64(&mut cmd, dst);
        push_i64(&mut cmd, sw_p_data);

        // OP_DRAW_GLYPH_LIST: fast opaque gray, LCD RGB + BGR with custom contrast, 1-bit mono,
        // with positions and with shape clip + translucent alpha composite.
        push_i32(&mut cmd, OP_DRAW_GLYPH_LIST);
        push_i32(&mut cmd, 3);
        push_i32(&mut cmd, 4 | (140 << 8)); // rgb_order, default contrast, advance mode
        push_f32(&mut cmd, 2.5);
        push_f32(&mut cmd, 2.5);
        push_i64(&mut cmd, gray_glyph);
        push_i64(&mut cmd, lcd_glyph);
        push_i64(&mut cmd, mono_glyph);

        push_i32(&mut cmd, OP_SET_ALPHA_COMPOSITE);
        push_i32(&mut cmd, RULE_SRC_OVER);
        push_f32(&mut cmd, 0.5);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, OP_BEGIN_SHAPE_CLIP);
        push_i32(&mut cmd, OP_SET_SHAPE_CLIP_SPANS);
        push_i32(&mut cmd, 1);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 0);
        push_i32(&mut cmd, 32);
        push_i32(&mut cmd, 32);
        push_i32(&mut cmd, OP_END_SHAPE_CLIP);
        push_i32(&mut cmd, OP_DRAW_GLYPH_LIST);
        push_i32(&mut cmd, 3);
        push_i32(&mut cmd, 1 | (180 << 8)); // use_positions, bgr order, custom contrast
        push_f32(&mut cmd, 1.0);
        push_f32(&mut cmd, 10.0);
        push_i64(&mut cmd, gray_glyph);
        push_i64(&mut cmd, lcd_glyph);
        push_i64(&mut cmd, mono_glyph);
        for p in [0.0f32, 0.0, 5.0, 0.0, 10.0, 0.0] {
            push_f32(&mut cmd, p);
        }

        // Dispose surface, invalidate context, unknown opcode.
        push_i32(&mut cmd, OP_DISPOSE_SURFACE);
        push_i64(&mut cmd, tex_src);
        push_i32(&mut cmd, OP_INVALIDATE_CONTEXT);
        push_i32(&mut cmd, 9999);
        cmd
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_buffered_pipeline_full_opcodes_and_helpers() -> Result<()> {
        use crate::sun::awt::display_state::test_support::headful_thread;
        use ristretto_types::WindowId;

        let (vm, _thread, _backend) = headful_thread().await?;
        let awt = AwtDisplayState::for_vm(vm.as_ref())?;
        let win_surf = awt.register_surface_for_backend_window(WindowId(1));
        let win_handle = awt.native_handle_for_backend(WindowId(1)).expect("win1");
        let null_val = Value::Object(None);

        // Layer helpers, init/backing/validate/clear/texture_id.
        let cfg = create_config_info(vm.as_ref())?;
        let layer = create_layer(vm.as_ref())?;
        set_layer_scale(vm.as_ref(), 0, 2.0);
        set_layer_scale(vm.as_ref(), layer, 2.0);
        set_layer_scale(vm.as_ref(), layer, f64::NAN);
        set_layer_insets(vm.as_ref(), 0, 1, 1);
        set_layer_insets(vm.as_ref(), layer, 10, 5);
        set_layer_opaque(vm.as_ref(), 0, false);
        set_layer_opaque(vm.as_ref(), layer, false);
        validate_layer(vm.as_ref(), 0, &null_val)?;
        validate_layer(vm.as_ref(), layer, &null_val)?;
        blit_layer_texture(vm.as_ref(), 0);
        blit_layer_texture(vm.as_ref(), layer);
        assert!(init_flip_backbuffer(cfg));
        assert!(!init_flip_backbuffer(0));
        assert_eq!(get_texture_id(vm.as_ref(), 0), 0);

        let dst = init_surface_ops(vm.as_ref(), &null_val, cfg, 0, layer, 0, 0, true)?;
        assert_ne!(get_texture_id(vm.as_ref(), dst), 0);
        assert!(!init_surface_backing(
            vm.as_ref(),
            &null_val,
            0,
            true,
            16,
            16
        )?);
        assert!(init_surface_backing(
            vm.as_ref(),
            &null_val,
            dst,
            true,
            32,
            32
        )?);
        // Drop pixmap and re-init backing to hit missing-pixmap recreation branch.
        let dst_pid = BufferedPipelineState::for_vm(vm.as_ref())?
            .surfaces
            .read()
            .get(&dst)
            .and_then(|r| r.pixmap_id);
        if let Some(pid) = dst_pid {
            awt.pixmaps.write().remove(&pid);
        }
        assert!(init_surface_backing(
            vm.as_ref(),
            &null_val,
            dst,
            true,
            32,
            32
        )?);

        let tex_src = init_surface_ops(vm.as_ref(), &null_val, cfg, 0, 0, 0, 0, false)?;
        assert!(init_surface_backing(
            vm.as_ref(),
            &null_val,
            tex_src,
            false,
            4,
            4
        )?);
        let tex_pid = BufferedPipelineState::for_vm(vm.as_ref())?
            .surfaces
            .read()
            .get(&tex_src)
            .and_then(|r| r.pixmap_id);
        if let Some(pid) = tex_pid
            && let Some(p) = awt.pixmaps.write().get_mut(&pid)
        {
            p.pixels.fill(0xFF_22_88_CC);
        }

        // Software BufferedImage SurfaceData registered in Java2DState for SURFACE_TO_SW_BLIT.
        let bi = vm
            .object(
                "java/awt/image/BufferedImage",
                "III",
                &[4, 4, 2].map(Value::Int),
            )
            .await?;
        let sw_sd = vm
            .try_invoke(
                "sun/awt/image/BufImgSurfaceData",
                "createData(Ljava/awt/image/BufferedImage;)Lsun/java2d/SurfaceData;",
                &[bi],
            )
            .await?;
        let sw_p_data = sw_sd.as_object_ref()?.value("pData")?.as_i64()?;
        validate_layer(vm.as_ref(), layer, &sw_sd)?;
        validate_cgl_window_surface(vm.as_ref(), &null_val, 0, 0, 10, 10, true)?;
        validate_cgl_window_surface(vm.as_ref(), &sw_sd, 1, 2, 10, 10, true)?;
        clear_window(vm.as_ref(), &null_val)?;
        clear_window(vm.as_ref(), &sw_sd)?;

        // Also test collect_ref_set_surfaces with a mock RenderQueue-like HashSet if available,
        // and early-return flush_buffer paths.
        flush_buffer(vm.as_ref(), &null_val, 0, 16)?;
        flush_buffer(vm.as_ref(), &null_val, 1, 0)?;

        // Build and flush paint & shape commands.
        let cmd1 = build_paint_and_shape_cmds(dst, tex_src, win_surf, win_handle);
        flush_cmd(vm.as_ref(), &null_val, &cmd1)?;

        // Allocate gray, LCD, and 1-bit monochrome glyphs in StrikeCache.
        let gray_glyph = strikecache::write_glyph_info(
            vm.as_ref(),
            4.0,
            0.0,
            2,
            2,
            2,
            0.0,
            0.0,
            &[255, 128, 64, 0],
        )?;
        let lcd_glyph = strikecache::write_glyph_info(
            vm.as_ref(),
            4.0,
            0.0,
            2,
            2,
            6,
            0.0,
            0.0,
            &[255, 128, 64, 10, 20, 30, 0, 0, 0, 200, 100, 50],
        )?;
        let mono_glyph =
            strikecache::write_glyph_info(vm.as_ref(), 4.0, 0.0, 8, 2, 1, 0.0, 0.0, &[0xAA, 0x55])?;

        // Test direct entry points while dst is active.
        draw_poly_direct(vm.as_ref(), &[1, 5, 3], &[1, 1, 5], 3, true, 0, 0)?;
        draw_poly_direct(vm.as_ref(), &[1], &[1], 1, false, 0, 0)?;
        mask_fill_direct(vm.as_ref(), 1, 1, 2, 2, 0, 2, Some(&[255, 128, 64, 0]))?;
        mask_fill_direct(vm.as_ref(), 1, 1, 0, 0, 0, 0, None)?;
        draw_glyph_list_direct(
            vm.as_ref(),
            3,
            false,
            true,
            140,
            2.0,
            2.0,
            &[gray_glyph, lcd_glyph, mono_glyph],
            &[],
        )?;
        draw_glyph_list_direct(vm.as_ref(), 0, false, true, 140, 0.0, 0.0, &[], &[])?;

        // Build and flush blit, mask, glyph, dispose, and invalidate commands.
        let cmd2 =
            build_blit_mask_glyph_cmds(dst, tex_src, sw_p_data, gray_glyph, lcd_glyph, mono_glyph);
        flush_cmd(vm.as_ref(), &null_val, &cmd2)?;

        // Edge cases for eval_stops (empty, single stop, u <= first_frac, u > last_frac).
        assert_eq!(eval_stops(0, 0.5, &[], &[]), 0xFF_00_00_00);
        assert_eq!(eval_stops(0, 0.5, &[0.0], &[0xFF_11_22_33]), 0xFF_11_22_33);
        assert_eq!(
            eval_stops(0, 0.1, &[0.2, 0.8], &[0xFF_AA_00_00, 0xFF_00_00_BB]),
            0xFF_AA_00_00
        );
        assert_eq!(
            eval_stops(0, 0.95, &[0.2, 0.8], &[0xFF_AA_00_00, 0xFF_00_00_BB]),
            0xFF_00_00_BB
        );

        // Verify pixels were actually written to dst.
        assert_ne!(read_pixmap_pixel(vm.as_ref(), dst, 1, 1), 0);

        // Exercise non-null this_sd in init_surface_ops & init_surface_backing, clear_window,
        // validate_cgl_window_surface, and collect_ref_set_surfaces with a real HashSet in refSet.
        let non_null_p = init_surface_ops(vm.as_ref(), &sw_sd, cfg, 0, layer, 0, 0, true)?;
        assert!(init_surface_backing(
            vm.as_ref(),
            &sw_sd,
            non_null_p,
            true,
            8,
            8
        )?);
        validate_cgl_window_surface(vm.as_ref(), &sw_sd, 1, 2, 8, 8, true)?;
        clear_window(vm.as_ref(), &sw_sd)?;

        // Restore sw_sd pData to sw_p_data and put it in a Java HashSet to test collect_ref_set_surfaces
        sw_sd
            .as_object_mut()?
            .set_value("pData", Value::Long(sw_p_data))?;
        let rq = vm
            .object("sun/java2d/pipe/RenderQueue", "", &[] as &[Value])
            .await
            .ok();
        if let Some(rq_val) = rq {
            let _ = vm
                .try_invoke(
                    "sun/java2d/pipe/RenderQueue",
                    "addReference(Ljava/lang/Object;)V",
                    &[rq_val.clone(), sw_sd.clone()],
                )
                .await;
            let refs = collect_ref_set_surfaces(&rq_val);
            assert!(refs.contains_key(&sw_p_data));
            // Also hit exec_surface_to_sw_blit with a valid dst in ref_map (lines 2019-2043)
            exec_surface_to_sw_blit(vm.as_ref(), &refs, 0, 0, 0, 0, 4, 4, dst, sw_p_data)?;
            exec_surface_to_sw_blit(vm.as_ref(), &refs, 0, 0, 100, 100, 4, 4, dst, sw_p_data)?;
            exec_surface_to_sw_blit(vm.as_ref(), &refs, 0, 0, 0, 0, 0, 4, dst, sw_p_data)?;
            exec_surface_to_sw_blit(vm.as_ref(), &refs, 0, 0, 0, 0, 4, 4, 0, sw_p_data)?;
            exec_surface_to_sw_blit(vm.as_ref(), &refs, 0, 0, 0, 0, 4, 4, dst, 0)?;
        }
        // Invalid refSet paths on collect_ref_set_surfaces
        assert!(collect_ref_set_surfaces(&Value::Int(0)).is_empty());
        let plain_obj = vm.object("java/lang/Object", "", &[] as &[Value]).await?;
        assert!(collect_ref_set_surfaces(&plain_obj).is_empty());

        // Truncated command buffers for every opcode -> covers all reader.read_* else { break } arms!
        for op in [
            OP_SWAP_BUFFERS,
            OP_SET_SURFACES,
            OP_SET_SCRATCH_SURFACE,
            OP_FLUSH_SURFACE,
            OP_DISPOSE_SURFACE,
            OP_SET_RECT_CLIP,
            OP_SET_SHAPE_CLIP_SPANS,
            OP_SET_ALPHA_COMPOSITE,
            OP_SET_XOR_COMPOSITE,
            OP_SET_TRANSFORM,
            OP_SET_COLOR,
            OP_SET_GRADIENT_PAINT,
            OP_SET_LINEAR_GRADIENT_PAINT,
            OP_SET_RADIAL_GRADIENT_PAINT,
            OP_SET_TEXTURE_PAINT,
            OP_ENABLE_CONVOLVE_OP,
            OP_ENABLE_RESCALE_OP,
            OP_ENABLE_LOOKUP_OP,
            OP_DRAW_LINE,
            OP_DRAW_RECT,
            OP_DRAW_POLY,
            OP_DRAW_PIXEL,
            OP_DRAW_SCANLINES,
            OP_DRAW_PARALLELOGRAM,
            OP_FILL_RECT,
            OP_FILL_SPANS,
            OP_FILL_PARALLELOGRAM,
            OP_COPY_AREA,
            OP_BLIT,
            OP_MASK_FILL,
            OP_MASK_BLIT,
            OP_SURFACE_TO_SW_BLIT,
            OP_DRAW_GLYPH_LIST,
        ] {
            let mut trunc = Vec::new();
            push_i32(&mut trunc, op);
            flush_cmd(vm.as_ref(), &null_val, &trunc)?;
        }
        // Also partial-list truncations (count=2 with no items)
        for op in [OP_SET_SHAPE_CLIP_SPANS, OP_DRAW_SCANLINES, OP_FILL_SPANS] {
            let mut trunc = Vec::new();
            push_i32(&mut trunc, op);
            push_i32(&mut trunc, 2);
            flush_cmd(vm.as_ref(), &null_val, &trunc)?;
        }
        // OP_DISPOSE_SURFACE clearing both ctx.dst_ops and ctx.src_ops
        let mut disp_cmd = Vec::new();
        push_i32(&mut disp_cmd, OP_SET_SURFACES);
        push_i64(&mut disp_cmd, non_null_p);
        push_i64(&mut disp_cmd, non_null_p);
        push_i32(&mut disp_cmd, OP_DISPOSE_SURFACE);
        push_i64(&mut disp_cmd, non_null_p);
        flush_cmd(vm.as_ref(), &null_val, &disp_cmd)?;

        // Edge cases in direct helpers & exec_blit / exec_copy_area when dst_ops == 0 or empty clip
        draw_poly_direct(vm.as_ref(), &[0, 1], &[0, 1], 2, false, 0, 0)?;
        mask_fill_direct(vm.as_ref(), 0, 0, 2, 2, 0, 2, None)?;
        draw_glyph_list_direct(vm.as_ref(), 1, false, true, 140, 0.0, 0.0, &[0], &[])?;
        let empty_refs = AHashMap::new();
        let ctx_zero = BufferedContextState::default();
        exec_copy_area(vm.as_ref(), &ctx_zero, &empty_refs, 0, 0, 0, 0, 0, 0)?;
        exec_blit(
            vm.as_ref(),
            &ctx_zero,
            &empty_refs,
            0,
            0,
            0,
            0,
            0,
            0.0,
            0.0,
            1.0,
            1.0,
            0,
            0,
        )?;
        exec_blit(
            vm.as_ref(),
            &ctx_zero,
            &empty_refs,
            0,
            0,
            0,
            4,
            4,
            0.0,
            0.0,
            0.0,
            0.0,
            dst,
            dst,
        )?;
        exec_blit(
            vm.as_ref(),
            &ctx_zero,
            &empty_refs,
            1,
            0,
            0,
            4,
            4,
            f64::NAN,
            0.0,
            1.0,
            1.0,
            dst,
            dst,
        )?;
        // PaintSampler radial zero-radius & empty texture edge cases
        let zero_tex = PaintSampler::Texture {
            buffer: ArgbBuffer {
                width: 0,
                height: 0,
                pixels: Vec::new(),
            },
            interp: INTERP_NEAREST,
            xp0: 1.0,
            xp1: 0.0,
            xp3: 0.0,
            yp0: 0.0,
            yp1: 1.0,
            yp3: 0.0,
        };
        assert_eq!(zero_tex.sample(0, 0), 0);
        let rad = PaintSampler::RadialGradient {
            cycle_method: 0,
            m00: 1.0,
            m01: 0.0,
            m02: -0.5,
            m10: 0.0,
            m11: 1.0,
            m12: -0.5,
            focus_x: 0.0,
            fractions: vec![0.0, 1.0],
            argb_stops: vec![0xFF_00_00_00, 0xFF_FF_FF_FF],
        };
        let _ = rad.sample(0, 0);
        // Empty glyph + invalid ptr + clipped glyph in draw_glyph_list_direct
        let empty_glyph =
            strikecache::write_glyph_info(vm.as_ref(), 0.0, 0.0, 0, 0, 0, 0.0, 0.0, &[])?;
        let mut set_dst = Vec::new();
        push_i32(&mut set_dst, OP_SET_SURFACES);
        push_i64(&mut set_dst, dst);
        push_i64(&mut set_dst, dst);
        push_i32(&mut set_dst, OP_SET_RECT_CLIP);
        push_i32(&mut set_dst, 0);
        push_i32(&mut set_dst, 0);
        push_i32(&mut set_dst, 4);
        push_i32(&mut set_dst, 4);
        push_i32(&mut set_dst, OP_SET_ALPHA_COMPOSITE);
        push_i32(&mut set_dst, 3);
        push_f32(&mut set_dst, 0.5);
        push_i32(&mut set_dst, 0);
        flush_cmd(vm.as_ref(), &null_val, &set_dst)?;
        draw_glyph_list_direct(
            vm.as_ref(),
            4,
            true,
            false,
            140,
            0.0,
            0.0,
            &[0, empty_glyph, gray_glyph, lcd_glyph],
            &[0.0, 0.0, 0.0, 0.0, 100.0, 100.0, 1.0, 1.0],
        )?;
        Ok(())
    }
}
