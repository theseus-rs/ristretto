//! Pure-Rust software surface, compositing, clipping, and glyph blitting engine for headless
//! `Java2D` rendering loops and imaging pipelines.

#![forbid(unsafe_code)]

pub(crate) mod rasterizer;

use crate::sun::font::engine::FontEngine;
use crate::sun::font::strikecache;
use crate::sun::java2d::software::rasterizer::{ArgbBuffer, ShapeSpanIteratorState};
use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classloader::Value;
use ristretto_types::{Result, Thread, VM};
use std::sync::Arc;

/// Disposer function tags for `sun.java2d.DefaultDisposerRecord.invokeNativeDispose`.
pub(crate) const DISPOSE_BUFIMG_SD: i64 = 1;
pub(crate) const DISPOSE_SHAPE_SPAN_ITER: i64 = 2;
pub(crate) const DISPOSE_NATIVE_MEM: i64 = 3;

/// `AlphaComposite` rule constants.
pub(crate) const RULE_CLEAR: i32 = 1;
pub(crate) const RULE_SRC: i32 = 2;
pub(crate) const RULE_SRC_OVER: i32 = 3;
pub(crate) const RULE_DST_OVER: i32 = 4;
pub(crate) const RULE_SRC_IN: i32 = 5;
pub(crate) const RULE_DST_IN: i32 = 6;
pub(crate) const RULE_SRC_OUT: i32 = 7;
pub(crate) const RULE_DST_OUT: i32 = 8;
pub(crate) const RULE_DST: i32 = 9;
pub(crate) const RULE_SRC_ATOP: i32 = 10;
pub(crate) const RULE_DST_ATOP: i32 = 11;
pub(crate) const RULE_XOR: i32 = 12;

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
    pub span_iterators: RwLock<AHashMap<i64, ShapeSpanIteratorState>>,
    pub pixman_handles: RwLock<AHashMap<i64, ()>>,
}

impl Default for Java2DState {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(1),
            surfaces: RwLock::new(AHashMap::new()),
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

    #[must_use]
    pub(crate) fn next_handle(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

/// Extracted clip region from `sun.java2d.pipe.Region`.
#[derive(Clone, Debug)]
pub(crate) struct ClipRegion {
    pub lox: i32,
    pub loy: i32,
    pub hix: i32,
    pub hiy: i32,
    /// Explicit clipped rectangles `[x0, y0, x1, y1]` when `Region.bands != null`.
    pub rects: Option<Vec<[i32; 4]>>,
}

impl ClipRegion {
    #[must_use]
    pub(crate) fn unbounded() -> Self {
        Self {
            lox: i32::MIN,
            loy: i32::MIN,
            hix: i32::MAX,
            hiy: i32::MAX,
            rects: None,
        }
    }

    #[must_use]
    pub(crate) fn empty() -> Self {
        Self {
            lox: 0,
            loy: 0,
            hix: 0,
            hiy: 0,
            rects: None,
        }
    }

    /// Reads a `sun/java2d/pipe/Region` Java object into a `ClipRegion`.
    ///
    /// # Errors
    ///
    /// Returns an error if field extraction fails unexpectedly.
    pub(crate) fn from_region_value(region: &Value) -> Result<Self> {
        if region.is_null() {
            return Ok(Self::unbounded());
        }
        let obj = region.as_object_ref()?;
        let lox = obj
            .value("lox")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let loy = obj
            .value("loy")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let hix = obj
            .value("hix")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let hiy = obj
            .value("hiy")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        if lox >= hix || loy >= hiy {
            return Ok(Self::empty());
        }
        let bands_val = obj.value("bands").unwrap_or(Value::Object(None));
        if bands_val.is_null() {
            return Ok(Self {
                lox,
                loy,
                hix,
                hiy,
                rects: None,
            });
        }
        let end_index = usize::try_from(
            obj.value("endIndex")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0);
        let bands = bands_val.as_int_vec_ref()?;
        let limit = end_index.min(bands.len());
        let mut rects = Vec::new();
        let mut idx = 0usize;
        while idx + 2 < limit {
            let y0 = bands.get(idx).copied().unwrap_or(0);
            let y1 = bands.get(idx + 1).copied().unwrap_or(0);
            let n = usize::try_from(bands.get(idx + 2).copied().unwrap_or(0).max(0)).unwrap_or(0);
            idx += 3;
            for k in 0..n {
                let x_idx = idx + k * 2;
                if x_idx + 1 >= limit {
                    break;
                }
                let x0 = bands.get(x_idx).copied().unwrap_or(0);
                let x1 = bands.get(x_idx + 1).copied().unwrap_or(0);
                if x0 < x1 && y0 < y1 {
                    rects.push([x0, y0, x1, y1]);
                }
            }
            idx = idx.saturating_add(n.saturating_mul(2));
        }
        Ok(Self {
            lox,
            loy,
            hix,
            hiy,
            rects: Some(rects),
        })
    }

    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.lox >= self.hix || self.loy >= self.hiy
    }

    #[must_use]
    pub(crate) fn contains(&self, x: i32, y: i32) -> bool {
        if x < self.lox || x >= self.hix || y < self.loy || y >= self.hiy {
            return false;
        }
        match &self.rects {
            None => true,
            Some(rects) => rects
                .iter()
                .any(|&[x0, y0, x1, y1]| x >= x0 && x < x1 && y >= y0 && y < y1),
        }
    }

    /// Invokes `f(rx0, ry0, rx1, ry1)` for every non-empty intersection rectangle between this clip
    /// region and `[x0, y0, x1, y1]`.
    pub(crate) fn for_each_clipped_rect(
        &self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        mut f: impl FnMut(i32, i32, i32, i32),
    ) {
        let bx0 = x0.max(self.lox);
        let by0 = y0.max(self.loy);
        let bx1 = x1.min(self.hix);
        let by1 = y1.min(self.hiy);
        if bx0 >= bx1 || by0 >= by1 {
            return;
        }
        match &self.rects {
            None => f(bx0, by0, bx1, by1),
            Some(rects) => {
                for &[cx0, cy0, cx1, cy1] in rects {
                    let ix0 = bx0.max(cx0);
                    let iy0 = by0.max(cy0);
                    let ix1 = bx1.min(cx1);
                    let iy1 = by1.min(cy1);
                    if ix0 < ix1 && iy0 < iy1 {
                        f(ix0, iy0, ix1, iy1);
                    }
                }
            }
        }
    }
}

/// Active compositing operation (`AlphaComposite` or `XORComposite`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum CompositeOp {
    Alpha { rule: i32, extra_alpha: f32 },
    Xor { xor_pixel: i32, alpha_mask: i32 },
}

impl Default for CompositeOp {
    fn default() -> Self {
        Self::Alpha {
            rule: RULE_SRC_OVER,
            extra_alpha: 1.0,
        }
    }
}

impl CompositeOp {
    /// Extracts a `CompositeOp` from a `java/awt/Composite` object (`AlphaComposite` or `XORComposite`).
    #[must_use]
    pub(crate) fn from_composite_value(comp: &Value) -> Self {
        if comp.is_null() {
            return Self::default();
        }
        let Ok(obj) = comp.as_object_ref() else {
            return Self::default();
        };
        let class_name = obj.class().name();
        if class_name == "sun/java2d/loops/XORComposite" {
            let xor_pixel = obj
                .value("xorPixel")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0);
            let alpha_mask = obj
                .value("alphaMask")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0);
            return Self::Xor {
                xor_pixel,
                alpha_mask,
            };
        }
        let rule = obj
            .value("rule")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(RULE_SRC_OVER);
        let extra_alpha = obj
            .value("extraAlpha")
            .ok()
            .and_then(|v| v.as_f32().ok())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        Self::Alpha { rule, extra_alpha }
    }

    /// Blends `src_argb` onto `dst_argb` using Porter-Duff compositing with optional mask `cov`
    /// (`0..=255`).
    #[inline]
    #[must_use]
    pub(crate) fn blend_argb(self, src_argb: u32, dst_argb: u32, cov: u8) -> u32 {
        if cov == 0 {
            return dst_argb;
        }
        match self {
            Self::Xor {
                xor_pixel,
                alpha_mask,
            } => {
                if cov < 128 {
                    return dst_argb;
                }
                let mask = alpha_mask.cast_unsigned();
                let xored = dst_argb ^ src_argb ^ xor_pixel.cast_unsigned();
                (dst_argb & mask) | (xored & !mask)
            }
            Self::Alpha { rule, extra_alpha } => {
                // Fast paths for common opaque full-coverage operations.
                if cov == 255 && (extra_alpha - 1.0).abs() < 1e-6 {
                    match rule {
                        RULE_SRC => return src_argb,
                        RULE_DST => return dst_argb,
                        RULE_CLEAR => return 0,
                        RULE_SRC_OVER if (src_argb >> 24) == 0xFF => return src_argb,
                        RULE_SRC_OVER if (src_argb >> 24) == 0 => return dst_argb,
                        _ => {}
                    }
                }
                porter_duff_blend(rule, extra_alpha, src_argb, dst_argb, cov)
            }
        }
    }
}

#[inline]
#[must_use]
fn byte_to_unit_f32(v: u32) -> f32 {
    f32::from(u8::try_from(v & 0xFF).unwrap_or(0)) / 255.0
}

#[inline]
#[must_use]
fn porter_duff_blend(rule: i32, extra_alpha: f32, src_argb: u32, dst_argb: u32, cov: u8) -> u32 {
    let sa = byte_to_unit_f32(src_argb >> 24) * extra_alpha;
    let sr = byte_to_unit_f32(src_argb >> 16) * sa;
    let sg = byte_to_unit_f32(src_argb >> 8) * sa;
    let sb = byte_to_unit_f32(src_argb) * sa;

    let da = byte_to_unit_f32(dst_argb >> 24);
    let dr = byte_to_unit_f32(dst_argb >> 16) * da;
    let dg = byte_to_unit_f32(dst_argb >> 8) * da;
    let db = byte_to_unit_f32(dst_argb) * da;

    let (fs, fd) = match rule {
        RULE_CLEAR => (0.0, 0.0),
        RULE_SRC => (1.0, 0.0),
        RULE_DST => (0.0, 1.0),
        RULE_DST_OVER => (1.0 - da, 1.0),
        RULE_SRC_IN => (da, 0.0),
        RULE_DST_IN => (0.0, sa),
        RULE_SRC_OUT => (1.0 - da, 0.0),
        RULE_DST_OUT => (0.0, 1.0 - sa),
        RULE_SRC_ATOP => (da, 1.0 - sa),
        RULE_DST_ATOP => (1.0 - da, sa),
        RULE_XOR => (1.0 - da, 1.0 - sa),
        _ => (1.0, 1.0 - sa),
    };

    let ca = da.mul_add(fd, sa * fs).clamp(0.0, 1.0);
    let cr = dr.mul_add(fd, sr * fs).clamp(0.0, 1.0);
    let cg = dg.mul_add(fd, sg * fs).clamp(0.0, 1.0);
    let cb = db.mul_add(fd, sb * fs).clamp(0.0, 1.0);

    let (out_alpha, out_red, out_green, out_blue) = if cov == 255 {
        (ca, cr, cg, cb)
    } else {
        let m = f32::from(cov) / 255.0;
        let inv_m = 1.0 - m;
        (
            ca.mul_add(m, da * inv_m),
            cr.mul_add(m, dr * inv_m),
            cg.mul_add(m, dg * inv_m),
            cb.mul_add(m, db * inv_m),
        )
    };

    if out_alpha <= 1e-6 {
        return 0;
    }
    let inv_oa = 1.0 / out_alpha;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ia = f32::mul_add(out_alpha.clamp(0.0, 1.0), 255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ir = f32::mul_add((out_red * inv_oa).clamp(0.0, 1.0), 255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ig = f32::mul_add((out_green * inv_oa).clamp(0.0, 1.0), 255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ib = f32::mul_add((out_blue * inv_oa).clamp(0.0, 1.0), 255.0, 0.5) as u32;
    (ia << 24) | (ir << 16) | (ig << 8) | ib
}

/// Blends `src_argb` onto `bg_argb` using `SRC_OVER` (for `BlitBg`).
#[inline]
#[must_use]
pub(crate) fn blend_over_bg(src_argb: u32, bg_argb: u32) -> u32 {
    porter_duff_blend(RULE_SRC_OVER, 1.0, src_argb, bg_argb, 255)
}

/// Drawing parameters extracted from `sun.java2d.SunGraphics2D`.
#[derive(Clone, Debug)]
pub(crate) struct Sg2dDrawContext {
    pub color_argb: u32,
    pub raw_pixel: i32,
    pub composite: CompositeOp,
    pub clip: ClipRegion,
    pub lcd_contrast: i32,
}

impl Sg2dDrawContext {
    /// Extracts color, composite, clip region, and LCD contrast from `sg2d`.
    ///
    /// # Errors
    ///
    /// Returns an error if object field access fails.
    pub(crate) fn from_sg2d(sg2d: &Value, explicit_comp: Option<&Value>) -> Result<Self> {
        if sg2d.is_null() {
            return Ok(Self {
                color_argb: 0xFF00_0000,
                raw_pixel: 0,
                composite: explicit_comp
                    .map_or_else(CompositeOp::default, CompositeOp::from_composite_value),
                clip: ClipRegion::unbounded(),
                lcd_contrast: 140,
            });
        }
        let obj = sg2d.as_object_ref()?;
        let comp_val = match explicit_comp {
            Some(c) if !c.is_null() => c.clone(),
            _ => obj.value("composite").unwrap_or(Value::Object(None)),
        };
        let composite = CompositeOp::from_composite_value(&comp_val);

        let color_argb = obj
            .value("color")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| {
                let c = v.as_object_ref().ok()?;
                c.value("value").ok()
            })
            .and_then(|v| v.as_i32().ok())
            .or_else(|| {
                let v = obj.value("eargb").ok()?;
                v.as_i32().ok()
            })
            .unwrap_or(-16_777_216)
            .cast_unsigned();
        let raw_pixel = obj
            .value("pixel")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or_else(|| color_argb.cast_signed());

        let clip_val = obj
            .value("constrainClip")
            .ok()
            .filter(|v| !v.is_null())
            .or_else(|| obj.value("clipRegion").ok().filter(|v| !v.is_null()))
            .or_else(|| obj.value("devClip").ok().filter(|v| !v.is_null()))
            .unwrap_or(Value::Object(None));
        let clip = ClipRegion::from_region_value(&clip_val)?;
        let lcd_contrast = obj
            .value("lcdTextContrast")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(140)
            .clamp(100, 250);

        Ok(Self {
            color_argb,
            raw_pixel,
            composite,
            clip,
            lcd_contrast,
        })
    }
}

/// Supported raster pixel encodings.
#[derive(Clone, Debug)]
pub(crate) enum PixelFormat {
    IntArgb,
    IntArgbPre,
    IntRgb,
    IntBgr,
    DirectInt {
        r_mask: u32,
        g_mask: u32,
        b_mask: u32,
        a_mask: u32,
        r_shift: u32,
        g_shift: u32,
        b_shift: u32,
        a_shift: u32,
    },
    Ushort565Rgb,
    Ushort555Rgb,
    Ushort4444Argb,
    UshortGray,
    UshortIndexed {
        rgb: Vec<u32>,
        transparent_index: i32,
    },
    ThreeByteBgr {
        offsets: [usize; 3], // [r_off, g_off, b_off]
    },
    FourByteAbgr {
        offsets: [usize; 4], // [r_off, g_off, b_off, a_off]
        premultiplied: bool,
    },
    ByteGray,
    ByteIndexed {
        rgb: Vec<u32>,
        pixel_mask: usize,
        transparent_index: i32,
    },
    BytePacked {
        rgb: Vec<u32>,
        bit_offset: usize,
        pixel_bit_stride: usize,
        bit_mask: u8,
        transparent_index: i32,
    },
}

/// Backing array storage type for a raster surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BackingKind {
    Int,
    Short,
    Byte,
    OffHeapColorGlyph,
}

/// Lightweight metadata handle describing a `Java2D` raster surface without holding GC locks.
#[derive(Clone, Debug)]
pub(crate) struct SurfaceDesc {
    pub width: usize,
    pub height: usize,
    pub pixel_stride: usize,
    pub scanline_stride: usize,
    pub base_offset: usize,
    pub format: PixelFormat,
    pub backing_kind: BackingKind,
    pub data_array: Value,
    pub off_heap_argb_pre: Option<Vec<u32>>,
}

impl SurfaceDesc {
    /// Opens a `SurfaceDesc` from any `sun/java2d/SurfaceData` (`BufImgSurfaceData` or
    /// `ColorGlyphSurfaceData`).
    ///
    /// # Errors
    ///
    /// Returns an error if required Java fields cannot be read.
    pub(crate) fn from_surface_data<V: VM + ?Sized>(
        vm: &V,
        surface_data: &Value,
    ) -> Result<Option<Self>> {
        if surface_data.is_null() {
            return Ok(None);
        }
        let (class_name, buf_img, p_data) = {
            let obj = surface_data.as_object_ref()?;
            let name = obj.class().name().to_string();
            let buf_img = obj.value("bufImg").ok().filter(|v| !v.is_null());
            let p_data = obj
                .value("pData")
                .ok()
                .and_then(|v| v.as_i64().ok())
                .unwrap_or(0);
            (name, buf_img, p_data)
        };

        if let Some(bi) = buf_img {
            return Self::from_buffered_image(&bi);
        }

        // Check ColorGlyphSurfaceData backed by StrikeCache off-heap GlyphInfo pixels.
        if class_name == "sun/font/ColorGlyphSurfaceData"
            && let Ok(engine) = FontEngine::for_vm(vm)
            && let Some(glyph_ptr) = engine.get_color_surface_glyph(p_data)
            && let Some(info) = strikecache::read_glyph_info(vm, glyph_ptr)
            && let Some(bytes) = strikecache::read_glyph_pixels(vm, &info)
        {
            let width = usize::from(info.width);
            let height = usize::from(info.height);
            let mut pixels = Vec::with_capacity(width * height);
            for chunk in bytes.as_chunks::<4>().0 {
                let raw = u32::from_ne_bytes([
                    chunk.first().copied().unwrap_or(0),
                    chunk.get(1).copied().unwrap_or(0),
                    chunk.get(2).copied().unwrap_or(0),
                    chunk.get(3).copied().unwrap_or(0),
                ]);
                pixels.push(raw);
            }
            return Ok(Some(Self {
                width,
                height,
                pixel_stride: 1,
                scanline_stride: width,
                base_offset: 0,
                format: PixelFormat::IntArgbPre,
                backing_kind: BackingKind::OffHeapColorGlyph,
                data_array: Value::Object(None),
                off_heap_argb_pre: Some(pixels),
            }));
        }

        Ok(None)
    }

    /// Opens a `SurfaceDesc` directly from a `java/awt/image/BufferedImage`.
    ///
    /// # Errors
    ///
    /// Returns an error if required fields cannot be read.
    pub(crate) fn from_buffered_image(bi: &Value) -> Result<Option<Self>> {
        if bi.is_null() {
            return Ok(None);
        }
        let (image_type, color_model, raster) = {
            let obj = bi.as_object_ref()?;
            let image_type = obj
                .value("imageType")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0);
            let color_model = obj.value("colorModel")?;
            let raster = obj.value("raster")?;
            (image_type, color_model, raster)
        };
        if raster.is_null() {
            return Ok(None);
        }
        Self::from_raster_and_cm(&raster, &color_model, image_type)
    }

    /// Extracts a `SurfaceDesc` from a `Raster`, its `ColorModel`, and `BufferedImage.imageType`.
    ///
    /// # Errors
    ///
    /// Returns an error if required fields cannot be read.
    #[expect(clippy::too_many_lines)]
    pub(crate) fn from_raster_and_cm(
        raster: &Value,
        color_model: &Value,
        image_type: i32,
    ) -> Result<Option<Self>> {
        if raster.is_null() {
            return Ok(None);
        }
        let (
            raster_class,
            width,
            height,
            pixel_stride,
            scanline_stride,
            data_val,
            data_offsets,
            data_bit_offset,
            pixel_bit_stride,
            bit_mask,
        ) = {
            let obj = raster.as_object_ref()?;
            let class_name = obj.class().name().to_string();
            let width =
                usize::try_from(obj.value("width")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
            let height =
                usize::try_from(obj.value("height")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
            let pixel_stride = usize::try_from(
                obj.value("pixelStride")
                    .ok()
                    .and_then(|v| v.as_i32().ok())
                    .unwrap_or(1)
                    .max(1),
            )
            .unwrap_or(1);
            let scanline_stride = usize::try_from(
                obj.value("scanlineStride")
                    .ok()
                    .and_then(|v| v.as_i32().ok())
                    .unwrap_or_else(|| i32::try_from(width).unwrap_or(0))
                    .max(0),
            )
            .unwrap_or(width);
            let data_val = obj
                .value("data")
                .ok()
                .filter(|v| !v.is_null())
                .or_else(|| {
                    let db = obj.value("dataBuffer").ok().filter(|v| !v.is_null())?;
                    let d = db.as_object_ref().ok()?;
                    d.value("data").ok()
                })
                .unwrap_or(Value::Object(None));
            let data_offsets: Vec<usize> = obj
                .value("dataOffsets")
                .ok()
                .filter(|v| !v.is_null())
                .and_then(|v| {
                    v.as_int_vec_ref().ok().map(|s| {
                        s.iter()
                            .map(|&x| usize::try_from(x.max(0)).unwrap_or(0))
                            .collect()
                    })
                })
                .unwrap_or_else(|| vec![0]);
            let data_bit_offset = usize::try_from(
                obj.value("dataBitOffset")
                    .ok()
                    .and_then(|v| v.as_i32().ok())
                    .unwrap_or(0)
                    .max(0),
            )
            .unwrap_or(0);
            let pixel_bit_stride = usize::try_from(
                obj.value("pixelBitStride")
                    .ok()
                    .and_then(|v| v.as_i32().ok())
                    .unwrap_or(1)
                    .max(1),
            )
            .unwrap_or(1);
            let bit_mask = u8::try_from(
                obj.value("bitMask")
                    .ok()
                    .and_then(|v| v.as_i32().ok())
                    .unwrap_or(1)
                    & 0xFF,
            )
            .unwrap_or(1);
            (
                class_name,
                width,
                height,
                pixel_stride,
                scanline_stride,
                data_val,
                data_offsets,
                data_bit_offset,
                pixel_bit_stride,
                bit_mask,
            )
        };

        if data_val.is_null() || width == 0 || height == 0 {
            return Ok(None);
        }

        let base_offset = data_offsets.iter().copied().min().unwrap_or(0);

        // Determine backing array kind from the actual Java array reference type.
        let backing_kind = if data_val.as_int_vec_ref().is_ok() {
            BackingKind::Int
        } else if data_val.as_short_vec_ref().is_ok() {
            BackingKind::Short
        } else if data_val.as_byte_vec_ref().is_ok() {
            BackingKind::Byte
        } else {
            return Ok(None);
        };

        let is_byte_packed = raster_class == "sun/awt/image/BytePackedRaster";

        // Inspect ColorModel if needed for indexed / custom / direct masks.
        let cm_info = extract_color_model_info(color_model);

        let format = match (backing_kind, image_type) {
            (BackingKind::Int, 2) => PixelFormat::IntArgb,
            (BackingKind::Int, 3) | (BackingKind::OffHeapColorGlyph, _) => PixelFormat::IntArgbPre,
            (BackingKind::Int, 1) => PixelFormat::IntRgb,
            (BackingKind::Int, 4) => PixelFormat::IntBgr,
            (BackingKind::Int, _) => {
                if let Some((r_m, g_m, b_m, a_m)) = cm_info.direct_masks {
                    if r_m == 0x00FF_0000 && g_m == 0x0000_FF00 && b_m == 0x0000_00FF {
                        if a_m == 0xFF00_0000 {
                            if cm_info.is_premultiplied {
                                PixelFormat::IntArgbPre
                            } else {
                                PixelFormat::IntArgb
                            }
                        } else if a_m == 0 {
                            PixelFormat::IntRgb
                        } else {
                            PixelFormat::DirectInt {
                                r_mask: r_m,
                                g_mask: g_m,
                                b_mask: b_m,
                                a_mask: a_m,
                                r_shift: r_m.trailing_zeros(),
                                g_shift: g_m.trailing_zeros(),
                                b_shift: b_m.trailing_zeros(),
                                a_shift: a_m.trailing_zeros(),
                            }
                        }
                    } else {
                        PixelFormat::DirectInt {
                            r_mask: r_m,
                            g_mask: g_m,
                            b_mask: b_m,
                            a_mask: a_m,
                            r_shift: r_m.trailing_zeros(),
                            g_shift: g_m.trailing_zeros(),
                            b_shift: b_m.trailing_zeros(),
                            a_shift: a_m.trailing_zeros(),
                        }
                    }
                } else {
                    PixelFormat::IntArgb
                }
            }
            (BackingKind::Short, 8) => PixelFormat::Ushort565Rgb,
            (BackingKind::Short, 9) => PixelFormat::Ushort555Rgb,
            (BackingKind::Short, 11) => PixelFormat::UshortGray,
            (BackingKind::Short, _) => {
                if let Some((rgb, _, trans)) = cm_info.indexed {
                    PixelFormat::UshortIndexed {
                        rgb,
                        transparent_index: trans,
                    }
                } else if let Some((r_m, g_m, b_m, a_m)) = cm_info.direct_masks {
                    if r_m == 0xF800 && g_m == 0x07E0 && b_m == 0x001F {
                        PixelFormat::Ushort565Rgb
                    } else if r_m == 0x0F00 && g_m == 0x00F0 && b_m == 0x000F && a_m == 0xF000 {
                        PixelFormat::Ushort4444Argb
                    } else {
                        PixelFormat::Ushort555Rgb
                    }
                } else {
                    PixelFormat::UshortGray
                }
            }
            (BackingKind::Byte, _) if is_byte_packed => {
                let (rgb, trans) = cm_info.indexed.map_or_else(
                    || (vec![0xFF00_0000, 0xFFFF_FFFF], -1),
                    |(pal, _, t)| (pal, t),
                );
                PixelFormat::BytePacked {
                    rgb,
                    bit_offset: data_bit_offset,
                    pixel_bit_stride,
                    bit_mask,
                    transparent_index: trans,
                }
            }
            (BackingKind::Byte, 5) => {
                let r_off = data_offsets.first().copied().unwrap_or(2) - base_offset;
                let g_off = data_offsets.get(1).copied().unwrap_or(1) - base_offset;
                let b_off = data_offsets.get(2).copied().unwrap_or(0) - base_offset;
                PixelFormat::ThreeByteBgr {
                    offsets: [r_off, g_off, b_off],
                }
            }
            (BackingKind::Byte, 6) => {
                let r_off = data_offsets.first().copied().unwrap_or(3) - base_offset;
                let g_off = data_offsets.get(1).copied().unwrap_or(2) - base_offset;
                let b_off = data_offsets.get(2).copied().unwrap_or(1) - base_offset;
                let a_off = data_offsets.get(3).copied().unwrap_or(0) - base_offset;
                PixelFormat::FourByteAbgr {
                    offsets: [r_off, g_off, b_off, a_off],
                    premultiplied: false,
                }
            }
            (BackingKind::Byte, 7) => {
                let r_off = data_offsets.first().copied().unwrap_or(3) - base_offset;
                let g_off = data_offsets.get(1).copied().unwrap_or(2) - base_offset;
                let b_off = data_offsets.get(2).copied().unwrap_or(1) - base_offset;
                let a_off = data_offsets.get(3).copied().unwrap_or(0) - base_offset;
                PixelFormat::FourByteAbgr {
                    offsets: [r_off, g_off, b_off, a_off],
                    premultiplied: true,
                }
            }
            (BackingKind::Byte, 10) => PixelFormat::ByteGray,
            (BackingKind::Byte, 13) => {
                let (rgb, mask, trans) = cm_info.indexed.unwrap_or_else(|| {
                    let gray: Vec<u32> = (0..256u32)
                        .map(|g| 0xFF00_0000 | (g << 16) | (g << 8) | g)
                        .collect();
                    (gray, 0xFF, -1)
                });
                PixelFormat::ByteIndexed {
                    rgb,
                    pixel_mask: mask,
                    transparent_index: trans,
                }
            }
            (BackingKind::Byte, _) => {
                if let Some((rgb, mask, trans)) = cm_info.indexed {
                    PixelFormat::ByteIndexed {
                        rgb,
                        pixel_mask: mask,
                        transparent_index: trans,
                    }
                } else if data_offsets.len() >= 4 {
                    let r_off = data_offsets.first().copied().unwrap_or(0) - base_offset;
                    let g_off = data_offsets.get(1).copied().unwrap_or(1) - base_offset;
                    let b_off = data_offsets.get(2).copied().unwrap_or(2) - base_offset;
                    let a_off = data_offsets.get(3).copied().unwrap_or(3) - base_offset;
                    PixelFormat::FourByteAbgr {
                        offsets: [r_off, g_off, b_off, a_off],
                        premultiplied: cm_info.is_premultiplied,
                    }
                } else if data_offsets.len() == 3 {
                    let r_off = data_offsets.first().copied().unwrap_or(0) - base_offset;
                    let g_off = data_offsets.get(1).copied().unwrap_or(1) - base_offset;
                    let b_off = data_offsets.get(2).copied().unwrap_or(2) - base_offset;
                    PixelFormat::ThreeByteBgr {
                        offsets: [r_off, g_off, b_off],
                    }
                } else {
                    PixelFormat::ByteGray
                }
            }
        };

        Ok(Some(Self {
            width,
            height,
            pixel_stride,
            scanline_stride,
            base_offset,
            format,
            backing_kind,
            data_array: data_val,
            off_heap_argb_pre: None,
        }))
    }

    /// Snapshots the entire surface into a flat straight-ARGB buffer (`0xAARRGGBB`) so readers can
    /// release GC locks before writing to a destination surface (eliminating `src == dst` deadlock
    /// and overlap corruption).
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be accessed.
    pub(crate) fn snapshot_argb(&self) -> Result<ArgbBuffer> {
        let mut pixels = vec![0u32; self.width * self.height];
        match self.backing_kind {
            BackingKind::OffHeapColorGlyph => {
                if let Some(pre) = self.off_heap_argb_pre.as_deref() {
                    for (dst, &raw) in pixels.iter_mut().zip(pre.iter()) {
                        *dst = unpremultiply_argb(raw);
                    }
                }
            }
            BackingKind::Int => {
                let data = self.data_array.as_int_vec_ref()?;
                for y in 0..self.height {
                    let row_base = self.base_offset + y * self.scanline_stride;
                    for x in 0..self.width {
                        let raw = data
                            .get(row_base + x * self.pixel_stride)
                            .copied()
                            .unwrap_or(0)
                            .cast_unsigned();
                        if let Some(slot) = pixels.get_mut(y * self.width + x) {
                            *slot = decode_int_pixel(&self.format, raw);
                        }
                    }
                }
            }
            BackingKind::Short => {
                let data = self.data_array.as_short_vec_ref()?;
                for y in 0..self.height {
                    let row_base = self.base_offset + y * self.scanline_stride;
                    for x in 0..self.width {
                        let raw = data
                            .get(row_base + x * self.pixel_stride)
                            .copied()
                            .unwrap_or(0)
                            .cast_unsigned();
                        if let Some(slot) = pixels.get_mut(y * self.width + x) {
                            *slot = decode_short_pixel(&self.format, raw);
                        }
                    }
                }
            }
            BackingKind::Byte => {
                let data = self.data_array.as_byte_vec_ref()?;
                for y in 0..self.height {
                    for x in 0..self.width {
                        if let Some(slot) = pixels.get_mut(y * self.width + x) {
                            *slot = decode_byte_pixel(self, &data, x, y);
                        }
                    }
                }
            }
        }
        Ok(ArgbBuffer {
            width: self.width,
            height: self.height,
            pixels,
        })
    }

    /// Reads a single raw integer pixel value at `(x, y)` (for `DataBufferNative.getElem`).
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be accessed.
    pub(crate) fn read_pixel_raw(&self, x: i32, y: i32) -> Result<i32> {
        if x < 0 || y < 0 {
            return Ok(0);
        }
        let ux = usize::try_from(x).unwrap_or(usize::MAX);
        let uy = usize::try_from(y).unwrap_or(usize::MAX);
        if ux >= self.width || uy >= self.height {
            return Ok(0);
        }
        match self.backing_kind {
            BackingKind::Int => {
                let data = self.data_array.as_int_vec_ref()?;
                let idx = self.base_offset + uy * self.scanline_stride + ux * self.pixel_stride;
                Ok(data.get(idx).copied().unwrap_or(0))
            }
            BackingKind::Short => {
                let data = self.data_array.as_short_vec_ref()?;
                let idx = self.base_offset + uy * self.scanline_stride + ux * self.pixel_stride;
                Ok(i32::from(
                    data.get(idx).copied().unwrap_or(0).cast_unsigned(),
                ))
            }
            BackingKind::Byte => {
                let data = self.data_array.as_byte_vec_ref()?;
                let idx = self.base_offset + uy * self.scanline_stride + ux * self.pixel_stride;
                Ok(i32::from(
                    data.get(idx).copied().unwrap_or(0).cast_unsigned(),
                ))
            }
            BackingKind::OffHeapColorGlyph => Ok(self
                .off_heap_argb_pre
                .as_ref()
                .and_then(|v| v.get(uy * self.width + ux).copied())
                .unwrap_or(0)
                .cast_signed()),
        }
    }

    /// Writes a single raw integer pixel value at `(x, y)` (for `DataBufferNative.setElem`).
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be accessed.
    pub(crate) fn write_pixel_raw(&self, x: i32, y: i32, val: i32) -> Result<()> {
        if x < 0 || y < 0 {
            return Ok(());
        }
        let ux = usize::try_from(x).unwrap_or(usize::MAX);
        let uy = usize::try_from(y).unwrap_or(usize::MAX);
        if ux >= self.width || uy >= self.height {
            return Ok(());
        }
        match self.backing_kind {
            BackingKind::Int => {
                let mut data = self.data_array.as_int_vec_mut()?;
                let idx = self.base_offset + uy * self.scanline_stride + ux * self.pixel_stride;
                if let Some(slot) = data.get_mut(idx) {
                    *slot = val;
                }
            }
            BackingKind::Short => {
                let mut data = self.data_array.as_short_vec_mut()?;
                let idx = self.base_offset + uy * self.scanline_stride + ux * self.pixel_stride;
                if let Some(slot) = data.get_mut(idx) {
                    #[expect(clippy::cast_possible_truncation)]
                    {
                        *slot = (val.cast_unsigned() as u16).cast_signed();
                    }
                }
            }
            BackingKind::Byte => {
                let mut data = self.data_array.as_byte_vec_mut()?;
                let idx = self.base_offset + uy * self.scanline_stride + ux * self.pixel_stride;
                if let Some(slot) = data.get_mut(idx) {
                    #[expect(clippy::cast_possible_truncation)]
                    {
                        *slot = (val.cast_unsigned() as u8).cast_signed();
                    }
                }
            }
            BackingKind::OffHeapColorGlyph => {}
        }
        Ok(())
    }

    /// Acquires a mutable pixel writer scoped to this surface's backing array.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be mutably locked.
    pub(crate) fn with_writer<R>(&self, f: impl FnOnce(&mut SurfaceWriter<'_>) -> R) -> Result<R> {
        match self.backing_kind {
            BackingKind::Int => {
                let mut data = self.data_array.as_int_vec_mut()?;
                let mut writer = SurfaceWriter {
                    desc: self,
                    storage: WriterStorage::Int(&mut data),
                };
                Ok(f(&mut writer))
            }
            BackingKind::Short => {
                let mut data = self.data_array.as_short_vec_mut()?;
                let mut writer = SurfaceWriter {
                    desc: self,
                    storage: WriterStorage::Short(&mut data),
                };
                Ok(f(&mut writer))
            }
            BackingKind::Byte => {
                let mut data = self.data_array.as_byte_vec_mut()?;
                let mut writer = SurfaceWriter {
                    desc: self,
                    storage: WriterStorage::Byte(&mut data),
                };
                Ok(f(&mut writer))
            }
            BackingKind::OffHeapColorGlyph => {
                let mut writer = SurfaceWriter {
                    desc: self,
                    storage: WriterStorage::None,
                };
                Ok(f(&mut writer))
            }
        }
    }
}

enum WriterStorage<'a> {
    Int(&'a mut [i32]),
    Short(&'a mut [i16]),
    Byte(&'a mut [i8]),
    None,
}

/// Scoped in-place pixel reader/writer over a locked destination raster backing array.
pub(crate) struct SurfaceWriter<'a> {
    desc: &'a SurfaceDesc,
    storage: WriterStorage<'a>,
}

impl SurfaceWriter<'_> {
    #[must_use]
    pub(crate) fn width(&self) -> i32 {
        i32::try_from(self.desc.width).unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn height(&self) -> i32 {
        i32::try_from(self.desc.height).unwrap_or(0)
    }

    #[inline]
    #[must_use]
    pub(crate) fn read_argb(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 {
            return 0;
        }
        let ux = usize::try_from(x).unwrap_or(usize::MAX);
        let uy = usize::try_from(y).unwrap_or(usize::MAX);
        if ux >= self.desc.width || uy >= self.desc.height {
            return 0;
        }
        match &self.storage {
            WriterStorage::Int(data) => {
                let idx = self.desc.base_offset
                    + uy * self.desc.scanline_stride
                    + ux * self.desc.pixel_stride;
                let raw = data.get(idx).copied().unwrap_or(0).cast_unsigned();
                decode_int_pixel(&self.desc.format, raw)
            }
            WriterStorage::Short(data) => {
                let idx = self.desc.base_offset
                    + uy * self.desc.scanline_stride
                    + ux * self.desc.pixel_stride;
                let raw = data.get(idx).copied().unwrap_or(0).cast_unsigned();
                decode_short_pixel(&self.desc.format, raw)
            }
            WriterStorage::Byte(data) => decode_byte_pixel(self.desc, data, ux, uy),
            WriterStorage::None => 0,
        }
    }

    #[inline]
    pub(crate) fn write_argb(&mut self, x: i32, y: i32, argb: u32) {
        if x < 0 || y < 0 {
            return;
        }
        let ux = usize::try_from(x).unwrap_or(usize::MAX);
        let uy = usize::try_from(y).unwrap_or(usize::MAX);
        if ux >= self.desc.width || uy >= self.desc.height {
            return;
        }
        match &mut self.storage {
            WriterStorage::Int(data) => {
                let idx = self.desc.base_offset
                    + uy * self.desc.scanline_stride
                    + ux * self.desc.pixel_stride;
                if let Some(slot) = data.get_mut(idx) {
                    *slot = encode_int_pixel(&self.desc.format, argb).cast_signed();
                }
            }
            WriterStorage::Short(data) => {
                let idx = self.desc.base_offset
                    + uy * self.desc.scanline_stride
                    + ux * self.desc.pixel_stride;
                if let Some(slot) = data.get_mut(idx) {
                    *slot = encode_short_pixel(&self.desc.format, argb).cast_signed();
                }
            }
            WriterStorage::Byte(data) => encode_byte_pixel(self.desc, data, ux, uy, argb),
            WriterStorage::None => {}
        }
    }

    /// Blends `src_argb` onto `(x, y)` using `comp` and mask coverage `cov` (`0..=255`).
    #[inline]
    pub(crate) fn blend_pixel(
        &mut self,
        x: i32,
        y: i32,
        src_argb: u32,
        comp: CompositeOp,
        cov: u8,
    ) {
        if cov == 0 {
            return;
        }
        if let CompositeOp::Xor {
            xor_pixel,
            alpha_mask,
        } = comp
        {
            if cov < 128 {
                return;
            }
            // Operate directly on encoded pixel values for XOR when int-backed, else ARGB.
            if matches!(self.storage, WriterStorage::Int(_)) {
                if x < 0 || y < 0 {
                    return;
                }
                let ux = usize::try_from(x).unwrap_or(usize::MAX);
                let uy = usize::try_from(y).unwrap_or(usize::MAX);
                if ux >= self.desc.width || uy >= self.desc.height {
                    return;
                }
                if let WriterStorage::Int(data) = &mut self.storage {
                    let idx = self.desc.base_offset
                        + uy * self.desc.scanline_stride
                        + ux * self.desc.pixel_stride;
                    if let Some(slot) = data.get_mut(idx) {
                        let dst_px = slot.cast_unsigned();
                        let src_px = encode_int_pixel(&self.desc.format, src_argb);
                        let mask = alpha_mask.cast_unsigned();
                        let res = (dst_px & mask)
                            | ((dst_px ^ src_px ^ xor_pixel.cast_unsigned()) & !mask);
                        *slot = res.cast_signed();
                    }
                }
                return;
            }
        }
        let dst_argb = self.read_argb(x, y);
        let blended = comp.blend_argb(src_argb, dst_argb, cov);
        self.write_argb(x, y, blended);
    }

    /// Per-channel subpixel LCD glyph blend onto `(x, y)`.
    #[inline]
    pub(crate) fn blend_pixel_lcd(
        &mut self,
        x: i32,
        y: i32,
        src_argb: u32,
        ar: u8,
        ag: u8,
        ab: u8,
    ) {
        if ar == 0 && ag == 0 && ab == 0 {
            return;
        }
        let dst = self.read_argb(x, y);
        let da = (dst >> 24) & 0xFF;
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;

        let sr = (src_argb >> 16) & 0xFF;
        let sg = (src_argb >> 8) & 0xFF;
        let sb = src_argb & 0xFF;

        let blend_ch = |d: u32, s: u32, a: u8| -> u32 {
            let au = u32::from(a);
            (d * (255 - au) + s * au + 127) / 255
        };
        let nr = blend_ch(dr, sr, ar);
        let ng = blend_ch(dg, sg, ag);
        let nb = blend_ch(db, sb, ab);
        let na = da.max(u32::from(ar.max(ag).max(ab)));
        self.write_argb(x, y, (na << 24) | (nr << 16) | (ng << 8) | nb);
    }

    /// Fills a clipped rectangle with a solid color and composite.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn fill_rect_clipped(
        &mut self,
        clip: &ClipRegion,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        src_argb: u32,
        comp: CompositeOp,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x1 = x.saturating_add(w).min(self.width());
        let y1 = y.saturating_add(h).min(self.height());
        let x0 = x.max(0);
        let y0 = y.max(0);
        clip.for_each_clipped_rect(x0, y0, x1, y1, |rx0, ry0, rx1, ry1| {
            for py in ry0..ry1 {
                for px in rx0..rx1 {
                    self.blend_pixel(px, py, src_argb, comp, 255);
                }
            }
        });
    }
}

struct ColorModelInfo {
    is_premultiplied: bool,
    direct_masks: Option<(u32, u32, u32, u32)>,
    indexed: Option<(Vec<u32>, usize, i32)>,
}

fn extract_color_model_info(cm: &Value) -> ColorModelInfo {
    if cm.is_null() {
        return ColorModelInfo {
            is_premultiplied: false,
            direct_masks: None,
            indexed: None,
        };
    }
    let Ok(obj) = cm.as_object_ref() else {
        return ColorModelInfo {
            is_premultiplied: false,
            direct_masks: None,
            indexed: None,
        };
    };
    let is_premultiplied = obj
        .value("isAlphaPremultiplied")
        .ok()
        .and_then(|v| v.as_bool().ok())
        .unwrap_or(false);

    let direct_masks = obj
        .value("maskArray")
        .ok()
        .filter(|v| !v.is_null())
        .and_then(|v| {
            let vec = v.as_int_vec_ref().ok()?;
            (vec.len() >= 3).then(|| {
                let r = vec.first().copied().unwrap_or(0).cast_unsigned();
                let g = vec.get(1).copied().unwrap_or(0).cast_unsigned();
                let b = vec.get(2).copied().unwrap_or(0).cast_unsigned();
                let a = vec.get(3).copied().unwrap_or(0).cast_unsigned();
                (r, g, b, a)
            })
        });

    let indexed = obj
        .value("rgb")
        .ok()
        .filter(|v| !v.is_null())
        .and_then(|v| {
            let vec = v.as_int_vec_ref().ok()?;
            let map_size = usize::try_from(
                obj.value("map_size")
                    .ok()
                    .and_then(|m| m.as_i32().ok())
                    .unwrap_or_else(|| i32::try_from(vec.len()).unwrap_or(0))
                    .max(0),
            )
            .unwrap_or(vec.len())
            .min(vec.len());
            let rgb: Vec<u32> = vec
                .iter()
                .take(map_size)
                .map(|&p| p.cast_unsigned())
                .collect();
            let pixel_mask = usize::try_from(
                obj.value("pixel_mask")
                    .ok()
                    .and_then(|m| m.as_i32().ok())
                    .unwrap_or(0xFF)
                    .max(0),
            )
            .unwrap_or(0xFF);
            let trans = obj
                .value("transparent_index")
                .ok()
                .and_then(|m| m.as_i32().ok())
                .unwrap_or(-1);
            Some((rgb, pixel_mask, trans))
        });

    ColorModelInfo {
        is_premultiplied,
        direct_masks,
        indexed,
    }
}

#[inline]
#[must_use]
pub(crate) fn premultiply_argb(argb: u32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    if a == 0xFF {
        return argb;
    }
    if a == 0 {
        return 0;
    }
    let r = (((argb >> 16) & 0xFF) * a + 127) / 255;
    let g = (((argb >> 8) & 0xFF) * a + 127) / 255;
    let b = ((argb & 0xFF) * a + 127) / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

#[inline]
#[must_use]
pub(crate) fn unpremultiply_argb(pre: u32) -> u32 {
    let a = (pre >> 24) & 0xFF;
    if a == 0xFF || a == 0 {
        return pre;
    }
    let r = ((((pre >> 16) & 0xFF) * 255 + (a / 2)) / a).min(255);
    let g = ((((pre >> 8) & 0xFF) * 255 + (a / 2)) / a).min(255);
    let b = (((pre & 0xFF) * 255 + (a / 2)) / a).min(255);
    (a << 24) | (r << 16) | (g << 8) | b
}

#[inline]
fn decode_int_pixel(fmt: &PixelFormat, raw: u32) -> u32 {
    match *fmt {
        PixelFormat::IntArgbPre => unpremultiply_argb(raw),
        PixelFormat::IntRgb => 0xFF00_0000 | (raw & 0x00FF_FFFF),
        PixelFormat::IntBgr => {
            let b = (raw >> 16) & 0xFF;
            let g = (raw >> 8) & 0xFF;
            let r = raw & 0xFF;
            0xFF00_0000 | (r << 16) | (g << 8) | b
        }
        PixelFormat::DirectInt {
            r_mask,
            g_mask,
            b_mask,
            a_mask,
            r_shift,
            g_shift,
            b_shift,
            a_shift,
        } => {
            let extract = |mask: u32, shift: u32| -> u32 {
                if mask == 0 {
                    return 0;
                }
                let max_val = mask >> shift;
                let v = (raw & mask) >> shift;
                if max_val == 255 || max_val == 0 {
                    v
                } else {
                    (v * 255 + max_val / 2) / max_val
                }
            };
            let a = if a_mask == 0 {
                255
            } else {
                extract(a_mask, a_shift)
            };
            let r = extract(r_mask, r_shift);
            let g = extract(g_mask, g_shift);
            let b = extract(b_mask, b_shift);
            (a << 24) | (r << 16) | (g << 8) | b
        }
        _ => raw,
    }
}

#[inline]
fn encode_int_pixel(fmt: &PixelFormat, argb: u32) -> u32 {
    match *fmt {
        PixelFormat::IntArgbPre => premultiply_argb(argb),
        PixelFormat::IntRgb => argb & 0x00FF_FFFF,
        PixelFormat::IntBgr => {
            let r = (argb >> 16) & 0xFF;
            let g = (argb >> 8) & 0xFF;
            let b = argb & 0xFF;
            (b << 16) | (g << 8) | r
        }
        PixelFormat::DirectInt {
            r_mask,
            g_mask,
            b_mask,
            a_mask,
            r_shift,
            g_shift,
            b_shift,
            a_shift,
        } => {
            let pack = |val: u32, mask: u32, shift: u32| -> u32 {
                if mask == 0 {
                    return 0;
                }
                let max_val = mask >> shift;
                let scaled = if max_val == 255 {
                    val
                } else {
                    (val * max_val + 127) / 255
                };
                (scaled << shift) & mask
            };
            pack((argb >> 24) & 0xFF, a_mask, a_shift)
                | pack((argb >> 16) & 0xFF, r_mask, r_shift)
                | pack((argb >> 8) & 0xFF, g_mask, g_shift)
                | pack(argb & 0xFF, b_mask, b_shift)
        }
        _ => argb,
    }
}

#[inline]
fn decode_short_pixel(fmt: &PixelFormat, raw: u16) -> u32 {
    let pixel = u32::from(raw);
    match fmt {
        PixelFormat::Ushort565Rgb => {
            let red = (pixel >> 11) & 31;
            let green = (pixel >> 5) & 63;
            let blue = pixel & 31;
            0xFF00_0000
                | (((red << 3) | (red >> 2)) << 16)
                | (((green << 2) | (green >> 4)) << 8)
                | ((blue << 3) | (blue >> 2))
        }
        PixelFormat::Ushort555Rgb => {
            let red = (pixel >> 10) & 31;
            let green = (pixel >> 5) & 31;
            let blue = pixel & 31;
            0xFF00_0000
                | (((red << 3) | (red >> 2)) << 16)
                | (((green << 3) | (green >> 2)) << 8)
                | ((blue << 3) | (blue >> 2))
        }
        PixelFormat::Ushort4444Argb => {
            let alpha = ((pixel >> 12) & 15) * 17;
            let red = ((pixel >> 8) & 15) * 17;
            let green = ((pixel >> 4) & 15) * 17;
            let blue = (pixel & 15) * 17;
            (alpha << 24) | (red << 16) | (green << 8) | blue
        }
        PixelFormat::UshortGray => {
            let gray = pixel >> 8;
            0xFF00_0000 | (gray << 16) | (gray << 8) | gray
        }
        PixelFormat::UshortIndexed { rgb, .. } => rgb.get(usize::from(raw)).copied().unwrap_or(0),
        _ => 0xFF00_0000,
    }
}

#[inline]
fn encode_short_pixel(fmt: &PixelFormat, argb: u32) -> u16 {
    let a = (argb >> 24) & 0xFF;
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    match fmt {
        PixelFormat::Ushort565Rgb => {
            u16::try_from(((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3)).unwrap_or(0)
        }
        PixelFormat::Ushort555Rgb => {
            u16::try_from(((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3)).unwrap_or(0)
        }
        PixelFormat::Ushort4444Argb => {
            u16::try_from(((a >> 4) << 12) | ((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4))
                .unwrap_or(0)
        }
        PixelFormat::UshortGray => {
            let luma = (77 * r + 150 * g + 29 * b + 128) >> 8;
            u16::try_from((luma << 8) | luma).unwrap_or(0)
        }
        PixelFormat::UshortIndexed {
            rgb,
            transparent_index,
        } => u16::try_from(nearest_palette_index(rgb, *transparent_index, argb)).unwrap_or(0),
        _ => 0,
    }
}

#[inline]
fn decode_byte_pixel(desc: &SurfaceDesc, data: &[i8], px: usize, py: usize) -> u32 {
    match &desc.format {
        PixelFormat::ThreeByteBgr { offsets } => {
            let base = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let red = u32::from(
                data.get(base + offsets[0])
                    .copied()
                    .unwrap_or(0)
                    .cast_unsigned(),
            );
            let green = u32::from(
                data.get(base + offsets[1])
                    .copied()
                    .unwrap_or(0)
                    .cast_unsigned(),
            );
            let blue = u32::from(
                data.get(base + offsets[2])
                    .copied()
                    .unwrap_or(0)
                    .cast_unsigned(),
            );
            0xFF00_0000 | (red << 16) | (green << 8) | blue
        }
        PixelFormat::FourByteAbgr {
            offsets,
            premultiplied,
        } => {
            let base = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let red = u32::from(
                data.get(base + offsets[0])
                    .copied()
                    .unwrap_or(0)
                    .cast_unsigned(),
            );
            let green = u32::from(
                data.get(base + offsets[1])
                    .copied()
                    .unwrap_or(0)
                    .cast_unsigned(),
            );
            let blue = u32::from(
                data.get(base + offsets[2])
                    .copied()
                    .unwrap_or(0)
                    .cast_unsigned(),
            );
            let alpha = u32::from(
                data.get(base + offsets[3])
                    .copied()
                    .unwrap_or(0)
                    .cast_unsigned(),
            );
            let raw = (alpha << 24) | (red << 16) | (green << 8) | blue;
            if *premultiplied {
                unpremultiply_argb(raw)
            } else {
                raw
            }
        }
        PixelFormat::ByteGray => {
            let idx = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let gray = u32::from(data.get(idx).copied().unwrap_or(0).cast_unsigned());
            0xFF00_0000 | (gray << 16) | (gray << 8) | gray
        }
        PixelFormat::ByteIndexed {
            rgb, pixel_mask, ..
        } => {
            let idx = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let pal_idx =
                usize::from(data.get(idx).copied().unwrap_or(0).cast_unsigned()) & *pixel_mask;
            rgb.get(pal_idx).copied().unwrap_or(0)
        }
        PixelFormat::BytePacked {
            rgb,
            bit_offset,
            pixel_bit_stride,
            bit_mask,
            ..
        } => {
            let bit_pos = *bit_offset + py * desc.scanline_stride * 8 + px * *pixel_bit_stride;
            let byte_idx = bit_pos / 8;
            let shift = 8usize.saturating_sub((bit_pos % 8) + *pixel_bit_stride);
            let byte_val = data.get(byte_idx).copied().unwrap_or(0).cast_unsigned();
            let pal_idx = usize::from((byte_val >> shift) & *bit_mask);
            rgb.get(pal_idx).copied().unwrap_or(0)
        }
        _ => 0,
    }
}

#[inline]
fn encode_byte_pixel(desc: &SurfaceDesc, data: &mut [i8], px: usize, py: usize, argb: u32) {
    match &desc.format {
        PixelFormat::ThreeByteBgr { offsets } => {
            let base = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let red = u8::try_from((argb >> 16) & 0xFF).unwrap_or(0).cast_signed();
            let green = u8::try_from((argb >> 8) & 0xFF).unwrap_or(0).cast_signed();
            let blue = u8::try_from(argb & 0xFF).unwrap_or(0).cast_signed();
            if let Some(slot) = data.get_mut(base + offsets[0]) {
                *slot = red;
            }
            if let Some(slot) = data.get_mut(base + offsets[1]) {
                *slot = green;
            }
            if let Some(slot) = data.get_mut(base + offsets[2]) {
                *slot = blue;
            }
        }
        PixelFormat::FourByteAbgr {
            offsets,
            premultiplied,
        } => {
            let packed = if *premultiplied {
                premultiply_argb(argb)
            } else {
                argb
            };
            let base = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let alpha = u8::try_from((packed >> 24) & 0xFF)
                .unwrap_or(0)
                .cast_signed();
            let red = u8::try_from((packed >> 16) & 0xFF)
                .unwrap_or(0)
                .cast_signed();
            let green = u8::try_from((packed >> 8) & 0xFF)
                .unwrap_or(0)
                .cast_signed();
            let blue = u8::try_from(packed & 0xFF).unwrap_or(0).cast_signed();
            if let Some(slot) = data.get_mut(base + offsets[0]) {
                *slot = red;
            }
            if let Some(slot) = data.get_mut(base + offsets[1]) {
                *slot = green;
            }
            if let Some(slot) = data.get_mut(base + offsets[2]) {
                *slot = blue;
            }
            if let Some(slot) = data.get_mut(base + offsets[3]) {
                *slot = alpha;
            }
        }
        PixelFormat::ByteGray => {
            let idx = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let red = (argb >> 16) & 0xFF;
            let green = (argb >> 8) & 0xFF;
            let blue = argb & 0xFF;
            let luma = u8::try_from((77 * red + 150 * green + 29 * blue + 128) >> 8).unwrap_or(0);
            if let Some(slot) = data.get_mut(idx) {
                *slot = luma.cast_signed();
            }
        }
        PixelFormat::ByteIndexed {
            rgb,
            transparent_index,
            ..
        } => {
            let idx = desc.base_offset + py * desc.scanline_stride + px * desc.pixel_stride;
            let best = nearest_palette_index(rgb, *transparent_index, argb);
            if let Some(slot) = data.get_mut(idx) {
                *slot = u8::try_from(best).unwrap_or(0).cast_signed();
            }
        }
        PixelFormat::BytePacked {
            rgb,
            bit_offset,
            pixel_bit_stride,
            bit_mask,
            transparent_index,
        } => {
            let bit_pos = *bit_offset + py * desc.scanline_stride * 8 + px * *pixel_bit_stride;
            let byte_idx = bit_pos / 8;
            let shift = 8usize.saturating_sub((bit_pos % 8) + *pixel_bit_stride);
            let best = u8::try_from(nearest_palette_index(rgb, *transparent_index, argb))
                .unwrap_or(0)
                & *bit_mask;
            if let Some(slot) = data.get_mut(byte_idx) {
                let cur = slot.cast_unsigned();
                let updated = (cur & !(*bit_mask << shift)) | (best << shift);
                *slot = updated.cast_signed();
            }
        }
        _ => {}
    }
}

#[must_use]
fn nearest_palette_index(rgb: &[u32], transparent_index: i32, argb: u32) -> usize {
    let a = (argb >> 24) & 0xFF;
    if a < 128
        && transparent_index >= 0
        && let Ok(ti) = usize::try_from(transparent_index)
        && ti < rgb.len()
    {
        return ti;
    }
    let r = i32::try_from((argb >> 16) & 0xFF).unwrap_or(0);
    let g = i32::try_from((argb >> 8) & 0xFF).unwrap_or(0);
    let b = i32::try_from(argb & 0xFF).unwrap_or(0);
    let mut best_idx = 0usize;
    let mut best_dist = i32::MAX;
    for (idx, &entry) in rgb.iter().enumerate() {
        if transparent_index >= 0 && i32::try_from(idx).ok() == Some(transparent_index) {
            continue;
        }
        let er = i32::try_from((entry >> 16) & 0xFF).unwrap_or(0);
        let eg = i32::try_from((entry >> 8) & 0xFF).unwrap_or(0);
        let eb = i32::try_from(entry & 0xFF).unwrap_or(0);
        let dist = (r - er) * (r - er) + (g - eg) * (g - eg) + (b - eb) * (b - eb);
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
            if dist == 0 {
                break;
            }
        }
    }
    best_idx
}

/// Rendering mode for `DrawGlyphList*`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GlyphDrawMode {
    Mono,
    Antialiased,
    Lcd,
}

/// Shared implementation for `DrawGlyphList`, `DrawGlyphListAA`, and `DrawGlyphListLCD`.
///
/// # Errors
///
/// Returns an error if Java field access fails.
#[expect(clippy::too_many_lines)]
pub(crate) fn draw_glyph_list<T: Thread + 'static>(
    thread: &Arc<T>,
    sg2d: &Value,
    dest: &Value,
    gl: &Value,
    from_glyph: Option<i32>,
    to_glyph: Option<i32>,
    mode: GlyphDrawMode,
) -> Result<()> {
    if sg2d.is_null() || dest.is_null() || gl.is_null() {
        return Ok(());
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), dest)? else {
        return Ok(());
    };
    let ctx = Sg2dDrawContext::from_sg2d(sg2d, None)?;
    if ctx.clip.is_empty() {
        return Ok(());
    }

    let (len, origin_x, origin_y, use_positions, lcd_rgb_order, images_val, positions_val) = {
        let obj = gl.as_object_ref()?;
        let len = obj
            .value("len")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let gx = obj
            .value("x")
            .ok()
            .and_then(|v| v.as_f32().ok())
            .unwrap_or(0.0);
        let gy = obj
            .value("y")
            .ok()
            .and_then(|v| v.as_f32().ok())
            .unwrap_or(0.0);
        let use_pos = obj
            .value("usePositions")
            .ok()
            .and_then(|v| v.as_bool().ok())
            .unwrap_or(false);
        let rgb_order = obj
            .value("lcdRGBOrder")
            .ok()
            .and_then(|v| v.as_bool().ok())
            .unwrap_or(true);
        let images = obj.value("images").unwrap_or(Value::Object(None));
        let positions = obj.value("positions").unwrap_or(Value::Object(None));
        (len, gx, gy, use_pos, rgb_order, images, positions)
    };

    if len <= 0 || images_val.is_null() {
        return Ok(());
    }
    let images: Vec<i64> = images_val.as_long_vec_ref()?.to_vec();
    let positions: Vec<f32> = if use_positions && !positions_val.is_null() {
        positions_val.as_float_vec_ref()?.to_vec()
    } else {
        Vec::new()
    };

    let start = usize::try_from(from_glyph.unwrap_or(0).max(0)).unwrap_or(0);
    let end = usize::try_from(to_glyph.unwrap_or(len).max(0))
        .unwrap_or(0)
        .min(usize::try_from(len).unwrap_or(0))
        .min(images.len());
    if start >= end {
        return Ok(());
    }

    let mut cx = origin_x + 0.5;
    let mut cy = origin_y + 0.5;

    // Advance cursor past skipped prefix glyphs when not using explicit positions.
    if !use_positions {
        for &ptr in images.iter().take(start) {
            if let Some(info) = strikecache::read_glyph_info(vm.as_ref(), ptr) {
                cx += info.advance_x;
                cy += info.advance_y;
            }
        }
    }

    dst_desc.with_writer(|writer| {
        for i in start..end {
            let ptr = images.get(i).copied().unwrap_or(0);
            let Some(info) = strikecache::read_glyph_info(vm.as_ref(), ptr) else {
                continue;
            };
            #[expect(clippy::cast_possible_truncation)]
            let (gx, gy) = if use_positions {
                let px = positions.get(i * 2).copied().unwrap_or(0.0);
                let py = positions.get(i * 2 + 1).copied().unwrap_or(0.0);
                (
                    (origin_x + px + info.top_left_x + 0.5).floor() as i32,
                    (origin_y + py + info.top_left_y + 0.5).floor() as i32,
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

            let Some(pixels) = strikecache::read_glyph_pixels(vm.as_ref(), &info) else {
                continue;
            };
            let gw = usize::from(info.width);
            let gh = usize::from(info.height);
            let rb = usize::from(info.row_bytes);

            for row in 0..gh {
                let dy = gy + i32::try_from(row).unwrap_or(0);
                if dy < 0 || dy >= writer.height() {
                    continue;
                }
                let row_off = row * rb;
                for col in 0..gw {
                    let dx = gx + i32::try_from(col).unwrap_or(0);
                    if dx < 0 || dx >= writer.width() || !ctx.clip.contains(dx, dy) {
                        continue;
                    }
                    match mode {
                        GlyphDrawMode::Lcd if rb >= gw * 3 => {
                            let idx = row_off + col * 3;
                            let c0 = pixels.get(idx).copied().unwrap_or(0);
                            let c1 = pixels.get(idx + 1).copied().unwrap_or(0);
                            let c2 = pixels.get(idx + 2).copied().unwrap_or(0);
                            let (ar, ag, ab) = if lcd_rgb_order {
                                (c0, c1, c2)
                            } else {
                                (c2, c1, c0)
                            };
                            writer.blend_pixel_lcd(dx, dy, ctx.color_argb, ar, ag, ab);
                        }
                        GlyphDrawMode::Mono => {
                            let cov = if rb >= gw {
                                if pixels.get(row_off + col).copied().unwrap_or(0) != 0 {
                                    255u8
                                } else {
                                    0u8
                                }
                            } else {
                                // 1-bit MSB-first packed bitmap fallback.
                                let byte = pixels.get(row_off + col / 8).copied().unwrap_or(0);
                                if (byte & (0x80 >> (col % 8))) != 0 {
                                    255u8
                                } else {
                                    0u8
                                }
                            };
                            if cov != 0 {
                                writer.blend_pixel(dx, dy, ctx.color_argb, ctx.composite, cov);
                            }
                        }
                        GlyphDrawMode::Antialiased | GlyphDrawMode::Lcd => {
                            let cov = pixels.get(row_off + col).copied().unwrap_or(0);
                            if cov != 0 {
                                writer.blend_pixel(dx, dy, ctx.color_argb, ctx.composite, cov);
                            }
                        }
                    }
                }
            }
        }
    })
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
