//! Software raster surface descriptors (`SurfaceDesc`) and scoped in-place pixel writers.

#![forbid(unsafe_code)]

mod blend;
mod writer;

pub(crate) use writer::SurfaceWriter;

use super::pixel::{
    PixelFormat, decode_byte_pixel, decode_int_pixel, decode_short_pixel, unpremultiply_argb,
};
use super::rasterizer::ArgbBuffer;
use crate::sun::awt::display_state::{AwtDisplayState, SurfaceTarget};
use crate::sun::font::engine::FontEngine;
use crate::sun::font::strikecache;
use ristretto_classloader::Value;
use ristretto_types::{DisplayBackend, Rect, Result, VM};
use std::sync::{Arc, OnceLock};
use writer::WriterStorage;

pub(crate) type DeferredFlush = Option<(Arc<dyn DisplayBackend>, ristretto_types::WindowId)>;

/// Precomputed sRGB <-> gamma-linear lookup tables matching `OpenJDK`'s `DrawGlyphListLCD`
/// contrast blending (`gamma = contrast / 100.0`, default `140` => `1.4`).
pub(crate) struct LcdGammaLut {
    to_linear: [u16; 256],
    from_linear: [u8; 4096],
}

impl LcdGammaLut {
    #[must_use]
    pub(crate) fn new(contrast: i32) -> Self {
        let gamma = f64::from(contrast.clamp(100, 250)) / 100.0;
        let inv_gamma = 1.0 / gamma;
        let mut to_linear = [0u16; 256];
        for (i, slot) in to_linear.iter_mut().enumerate() {
            #[expect(clippy::cast_precision_loss)]
            let norm = (i as f64) / 255.0;
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let v = (norm.powf(gamma) * 4095.0).round().clamp(0.0, 4095.0) as u16;
            *slot = v;
        }
        let mut from_linear = [0u8; 4096];
        for (i, slot) in from_linear.iter_mut().enumerate() {
            #[expect(clippy::cast_precision_loss)]
            let norm = (i as f64) / 4095.0;
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let v = (norm.powf(inv_gamma) * 255.0).round().clamp(0.0, 255.0) as u8;
            *slot = v;
        }
        Self {
            to_linear,
            from_linear,
        }
    }

    /// Returns the cached default LUT (`contrast = 140`, matching `OpenJDK` default).
    #[must_use]
    pub(crate) fn default_lut() -> &'static Self {
        static DEFAULT: OnceLock<LcdGammaLut> = OnceLock::new();
        DEFAULT.get_or_init(|| Self::new(140))
    }

    #[inline]
    #[must_use]
    pub(crate) fn blend_channel(&self, dst: u32, src: u32, cov: u8) -> u32 {
        if cov == 0 {
            return dst;
        }
        if cov == 255 {
            return src;
        }
        let dl = u32::from(
            self.to_linear
                .get(usize::try_from(dst & 0xFF).unwrap_or(0))
                .copied()
                .unwrap_or(0),
        );
        let sl = u32::from(
            self.to_linear
                .get(usize::try_from(src & 0xFF).unwrap_or(0))
                .copied()
                .unwrap_or(0),
        );
        let au = u32::from(cov);
        let lin = ((dl * (255 - au) + sl * au + 127) / 255).min(4095) as usize;
        u32::from(self.from_linear.get(lin).copied().unwrap_or(0))
    }
}

/// Backing array storage type for a raster surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BackingKind {
    Int,
    Short,
    Byte,
    OffHeapColorGlyph,
    DisplaySurface,
}

/// Handle linking a `SurfaceDesc` to an AWT display window or offscreen pixmap.
#[derive(Clone, Debug)]
pub(crate) struct DisplaySurfaceRef {
    pub state: Arc<AwtDisplayState>,
    pub backend: Option<Arc<dyn DisplayBackend>>,
    pub target: SurfaceTarget,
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
    pub display_surface: Option<DisplaySurfaceRef>,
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
        let (is_color_glyph, buf_img, p_data) = {
            let obj = surface_data.as_object_ref()?;
            let buf_img = obj.value("bufImg").ok().filter(|v| !v.is_null());
            if buf_img.is_some() {
                (false, buf_img, 0)
            } else {
                let is_color_glyph = obj.class().name() == "sun/font/ColorGlyphSurfaceData";
                let p_data = obj
                    .value("pData")
                    .ok()
                    .and_then(|v| v.as_i64().ok())
                    .unwrap_or(0);
                (is_color_glyph, None, p_data)
            }
        };

        if let Some(bi) = buf_img {
            return Self::from_buffered_image(&bi);
        }

        // Check ColorGlyphSurfaceData backed by StrikeCache off-heap GlyphInfo pixels.
        if is_color_glyph
            && let Ok(engine) = FontEngine::for_vm(vm)
            && let Some(glyph_ptr) = engine.get_color_surface_glyph(p_data)
            && let Some(info) = strikecache::read_glyph_info(vm, glyph_ptr)
            && let Some(bytes) = strikecache::read_glyph_pixels(vm, &info)
        {
            let width = usize::from(info.width);
            let height = usize::from(info.height);
            let row_bytes = usize::from(info.row_bytes);
            if row_bytes < width * size_of::<u32>() {
                return Ok(None);
            }
            let mut pixels = Vec::with_capacity(width * height);
            for row in bytes.chunks_exact(row_bytes) {
                pixels.extend(
                    row.as_chunks::<4>()
                        .0
                        .iter()
                        .take(width)
                        .copied()
                        .map(u32::from_ne_bytes),
                );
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
                display_surface: None,
            }));
        }

        // Check registered headful AWT display surfaces (X11SurfaceData, GDIWindowSurfaceData,
        // OSXOffScreenSurfaceData, MTLSurfaceData, CGLSurfaceData, offscreen pixmaps).
        if let Some(desc) = Self::from_display_p_data(vm, p_data) {
            return Ok(Some(desc));
        }

        Ok(None)
    }

    /// Opens a `SurfaceDesc` directly from a registered headful AWT display surface `pData` handle.
    #[must_use]
    pub(crate) fn from_display_p_data<V: VM + ?Sized>(vm: &V, p_data: i64) -> Option<Self> {
        if p_data == 0 {
            return None;
        }
        let state = AwtDisplayState::try_for_vm(vm)?;
        let target = state.surfaces.read().get(&p_data).copied()?;
        let (w, h) = state.surface_dimensions(vm, p_data)?;
        let width = w as usize;
        let height = h as usize;
        Some(Self {
            width,
            height,
            pixel_stride: 1,
            scanline_stride: width,
            base_offset: 0,
            format: PixelFormat::IntArgb,
            backing_kind: BackingKind::DisplaySurface,
            data_array: Value::Object(None),
            off_heap_argb_pre: None,
            display_surface: Some(DisplaySurfaceRef {
                state,
                backend: AwtDisplayState::backend(vm),
                target,
            }),
        })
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
            is_byte_packed,
            width,
            height,
            pixel_stride,
            scanline_stride,
            data_val,
            data_offsets,
            data_offsets_len,
            base_offset,
            data_bit_offset,
            pixel_bit_stride,
            bit_mask,
        ) = {
            let obj = raster.as_object_ref()?;
            let is_byte_packed = obj.class().name() == "sun/awt/image/BytePackedRaster";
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
                .unwrap_or_else(Value::null);
            let mut offsets = [0usize; 4];
            let mut offsets_len = 0usize;
            let mut min_offset = usize::MAX;
            if let Ok(v) = obj.value("dataOffsets")
                && !v.is_null()
                && let Ok(s) = v.as_int_vec_ref()
            {
                offsets_len = s.len().min(4);
                for (i, &x) in s.iter().enumerate() {
                    let ux = usize::try_from(x.max(0)).unwrap_or(0);
                    if let Some(slot) = offsets.get_mut(i) {
                        *slot = ux;
                    }
                    if ux < min_offset {
                        min_offset = ux;
                    }
                }
            }
            let base_offset = if min_offset == usize::MAX {
                0
            } else {
                min_offset
            };
            let (data_bit_offset, pixel_bit_stride, bit_mask) = if is_byte_packed {
                let dbo = usize::try_from(
                    obj.value("dataBitOffset")
                        .ok()
                        .and_then(|v| v.as_i32().ok())
                        .unwrap_or(0)
                        .max(0),
                )
                .unwrap_or(0);
                let pbs = usize::try_from(
                    obj.value("pixelBitStride")
                        .ok()
                        .and_then(|v| v.as_i32().ok())
                        .unwrap_or(1)
                        .max(1),
                )
                .unwrap_or(1);
                let bm = u8::try_from(
                    obj.value("bitMask")
                        .ok()
                        .and_then(|v| v.as_i32().ok())
                        .unwrap_or(1)
                        & 0xFF,
                )
                .unwrap_or(1);
                (dbo, pbs, bm)
            } else {
                (0, 1, 1)
            };
            (
                is_byte_packed,
                width,
                height,
                pixel_stride,
                scanline_stride,
                data_val,
                offsets,
                offsets_len,
                base_offset,
                data_bit_offset,
                pixel_bit_stride,
                bit_mask,
            )
        };

        if data_val.is_null() || width == 0 || height == 0 {
            return Ok(None);
        }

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

        let format = match (backing_kind, image_type) {
            (BackingKind::Int, 2) | (BackingKind::DisplaySurface, _) => PixelFormat::IntArgb,
            (BackingKind::Int, 3) | (BackingKind::OffHeapColorGlyph, _) => PixelFormat::IntArgbPre,
            (BackingKind::Int, 1) => PixelFormat::IntRgb,
            (BackingKind::Int, 4) => PixelFormat::IntBgr,
            (BackingKind::Int, _) => {
                let cm_info = extract_color_model_info(color_model);
                if let Some(masks) = cm_info.direct_masks {
                    match masks {
                        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000) => {
                            if cm_info.is_premultiplied {
                                PixelFormat::IntArgbPre
                            } else {
                                PixelFormat::IntArgb
                            }
                        }
                        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0) => PixelFormat::IntRgb,
                        _ => PixelFormat::direct(masks, cm_info.is_premultiplied),
                    }
                } else {
                    PixelFormat::IntArgb
                }
            }
            (BackingKind::Short, 8) => PixelFormat::Ushort565Rgb,
            (BackingKind::Short, 9) => PixelFormat::Ushort555Rgb,
            (BackingKind::Short, 11) => PixelFormat::UshortGray,
            (BackingKind::Short, _) => {
                let cm_info = extract_color_model_info(color_model);
                if let Some((rgb, _, trans)) = cm_info.indexed {
                    PixelFormat::UshortIndexed {
                        rgb,
                        transparent_index: trans,
                    }
                } else if let Some(masks) = cm_info.direct_masks {
                    match masks {
                        (0xF800, 0x07E0, 0x001F, 0) => PixelFormat::Ushort565Rgb,
                        (0x7C00, 0x03E0, 0x001F, 0) => PixelFormat::Ushort555Rgb,
                        (0x0F00, 0x00F0, 0x000F, 0xF000) if !cm_info.is_premultiplied => {
                            PixelFormat::Ushort4444Argb
                        }
                        _ => PixelFormat::direct(masks, cm_info.is_premultiplied),
                    }
                } else {
                    PixelFormat::UshortGray
                }
            }
            (BackingKind::Byte, _) if is_byte_packed => {
                let cm_info = extract_color_model_info(color_model);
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
                let r_off = if data_offsets_len > 0 {
                    data_offsets[0] - base_offset
                } else {
                    2
                };
                let g_off = if data_offsets_len > 1 {
                    data_offsets[1] - base_offset
                } else {
                    1
                };
                let b_off = if data_offsets_len > 2 {
                    data_offsets[2] - base_offset
                } else {
                    0
                };
                PixelFormat::ThreeByteBgr {
                    offsets: [r_off, g_off, b_off],
                }
            }
            (BackingKind::Byte, 6) => {
                let r_off = if data_offsets_len > 0 {
                    data_offsets[0] - base_offset
                } else {
                    3
                };
                let g_off = if data_offsets_len > 1 {
                    data_offsets[1] - base_offset
                } else {
                    2
                };
                let b_off = if data_offsets_len > 2 {
                    data_offsets[2] - base_offset
                } else {
                    1
                };
                let a_off = if data_offsets_len > 3 {
                    data_offsets[3] - base_offset
                } else {
                    0
                };
                PixelFormat::FourByteAbgr {
                    offsets: [r_off, g_off, b_off, a_off],
                    premultiplied: false,
                }
            }
            (BackingKind::Byte, 7) => {
                let r_off = if data_offsets_len > 0 {
                    data_offsets[0] - base_offset
                } else {
                    3
                };
                let g_off = if data_offsets_len > 1 {
                    data_offsets[1] - base_offset
                } else {
                    2
                };
                let b_off = if data_offsets_len > 2 {
                    data_offsets[2] - base_offset
                } else {
                    1
                };
                let a_off = if data_offsets_len > 3 {
                    data_offsets[3] - base_offset
                } else {
                    0
                };
                PixelFormat::FourByteAbgr {
                    offsets: [r_off, g_off, b_off, a_off],
                    premultiplied: true,
                }
            }
            (BackingKind::Byte, 10) => PixelFormat::ByteGray,
            (BackingKind::Byte, 13) => {
                let cm_info = extract_color_model_info(color_model);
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
                let cm_info = extract_color_model_info(color_model);
                if let Some((rgb, mask, trans)) = cm_info.indexed {
                    PixelFormat::ByteIndexed {
                        rgb,
                        pixel_mask: mask,
                        transparent_index: trans,
                    }
                } else if data_offsets_len >= 4 {
                    let r_off = data_offsets[0] - base_offset;
                    let g_off = data_offsets[1] - base_offset;
                    let b_off = data_offsets[2] - base_offset;
                    let a_off = data_offsets[3] - base_offset;
                    PixelFormat::FourByteAbgr {
                        offsets: [r_off, g_off, b_off, a_off],
                        premultiplied: cm_info.is_premultiplied,
                    }
                } else if data_offsets_len == 3 {
                    let r_off = data_offsets[0] - base_offset;
                    let g_off = data_offsets[1] - base_offset;
                    let b_off = data_offsets[2] - base_offset;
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
            display_surface: None,
        }))
    }

    /// Snapshots only the clamped sub-rectangle `[rx, ry, rw, rh]` into a flat straight-ARGB
    /// buffer (`0xAARRGGBB`), avoiding full-surface copies during partial blits.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be accessed.
    #[expect(clippy::too_many_lines)]
    pub(crate) fn snapshot_argb_rect(
        &self,
        rx: i32,
        ry: i32,
        rw: i32,
        rh: i32,
    ) -> Result<(i32, i32, ArgbBuffer)> {
        let sx0 = rx.max(0);
        let sy0 = ry.max(0);
        let sx1 = rx
            .saturating_add(rw.max(0))
            .min(i32::try_from(self.width).unwrap_or(i32::MAX));
        let sy1 = ry
            .saturating_add(rh.max(0))
            .min(i32::try_from(self.height).unwrap_or(i32::MAX));
        if sx0 >= sx1 || sy0 >= sy1 {
            return Ok((
                sx0,
                sy0,
                ArgbBuffer {
                    width: 0,
                    height: 0,
                    pixels: Vec::new(),
                },
            ));
        }
        let ux0 = usize::try_from(sx0).unwrap_or(0);
        let uy0 = usize::try_from(sy0).unwrap_or(0);
        let cw = usize::try_from(sx1 - sx0).unwrap_or(0);
        let ch = usize::try_from(sy1 - sy0).unwrap_or(0);
        let mut pixels = vec![0u32; cw.saturating_mul(ch)];

        match self.backing_kind {
            BackingKind::OffHeapColorGlyph => {
                if let Some(pre) = self.off_heap_argb_pre.as_deref() {
                    for row in 0..ch {
                        let s_base = (uy0 + row) * self.width + ux0;
                        let d_base = row * cw;
                        for col in 0..cw {
                            if let (Some(&raw), Some(slot)) =
                                (pre.get(s_base + col), pixels.get_mut(d_base + col))
                            {
                                *slot = unpremultiply_argb(raw);
                            }
                        }
                    }
                }
            }
            BackingKind::Int => {
                let data = self.data_array.as_int_vec_ref()?;
                if self.pixel_stride == 1 {
                    match self.format {
                        PixelFormat::IntArgb => {
                            for row in 0..ch {
                                let s_start =
                                    self.base_offset + (uy0 + row) * self.scanline_stride + ux0;
                                let d_start = row * cw;
                                if let (Some(src), Some(dst)) = (
                                    data.get(s_start..s_start + cw),
                                    pixels.get_mut(d_start..d_start + cw),
                                ) {
                                    for (d, &s) in dst.iter_mut().zip(src.iter()) {
                                        *d = s.cast_unsigned();
                                    }
                                }
                            }
                        }
                        PixelFormat::IntRgb => {
                            for row in 0..ch {
                                let s_start =
                                    self.base_offset + (uy0 + row) * self.scanline_stride + ux0;
                                let d_start = row * cw;
                                if let (Some(src), Some(dst)) = (
                                    data.get(s_start..s_start + cw),
                                    pixels.get_mut(d_start..d_start + cw),
                                ) {
                                    for (d, &s) in dst.iter_mut().zip(src.iter()) {
                                        *d = 0xFF00_0000 | (s.cast_unsigned() & 0x00FF_FFFF);
                                    }
                                }
                            }
                        }
                        _ => {
                            for row in 0..ch {
                                let s_base =
                                    self.base_offset + (uy0 + row) * self.scanline_stride + ux0;
                                let d_base = row * cw;
                                for col in 0..cw {
                                    let raw = data
                                        .get(s_base + col)
                                        .copied()
                                        .unwrap_or(0)
                                        .cast_unsigned();
                                    if let Some(slot) = pixels.get_mut(d_base + col) {
                                        *slot = decode_int_pixel(&self.format, raw);
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for row in 0..ch {
                        let s_base = self.base_offset + (uy0 + row) * self.scanline_stride;
                        let d_base = row * cw;
                        for col in 0..cw {
                            let raw = data
                                .get(s_base + (ux0 + col) * self.pixel_stride)
                                .copied()
                                .unwrap_or(0)
                                .cast_unsigned();
                            if let Some(slot) = pixels.get_mut(d_base + col) {
                                *slot = decode_int_pixel(&self.format, raw);
                            }
                        }
                    }
                }
            }
            BackingKind::Short => {
                let data = self.data_array.as_short_vec_ref()?;
                for row in 0..ch {
                    let s_base = self.base_offset + (uy0 + row) * self.scanline_stride;
                    let d_base = row * cw;
                    for col in 0..cw {
                        let raw = data
                            .get(s_base + (ux0 + col) * self.pixel_stride)
                            .copied()
                            .unwrap_or(0)
                            .cast_unsigned();
                        if let Some(slot) = pixels.get_mut(d_base + col) {
                            *slot = decode_short_pixel(&self.format, raw);
                        }
                    }
                }
            }
            BackingKind::Byte => {
                let data = self.data_array.as_byte_vec_ref()?;
                for row in 0..ch {
                    let d_base = row * cw;
                    for col in 0..cw {
                        if let Some(slot) = pixels.get_mut(d_base + col) {
                            *slot = decode_byte_pixel(self, &data, ux0 + col, uy0 + row);
                        }
                    }
                }
            }
            BackingKind::DisplaySurface => {
                if let Some(ds) = &self.display_surface {
                    Self::snapshot_display_surface_rect(ds, ux0, uy0, cw, ch, &mut pixels);
                }
            }
        }
        Ok((
            sx0,
            sy0,
            ArgbBuffer {
                width: cw,
                height: ch,
                pixels,
            },
        ))
    }

    fn snapshot_display_surface_rect(
        ds: &DisplaySurfaceRef,
        ux0: usize,
        uy0: usize,
        cw: usize,
        ch: usize,
        pixels: &mut [u32],
    ) {
        match ds.target {
            SurfaceTarget::Pixmap { id } => {
                if let Some(pix) = ds.state.pixmaps.read().get(&id) {
                    let pw = pix.width as usize;
                    for row in 0..ch {
                        let s_start = (uy0 + row) * pw + ux0;
                        let d_start = row * cw;
                        if let (Some(src), Some(dst)) = (
                            pix.pixels.get(s_start..s_start + cw),
                            pixels.get_mut(d_start..d_start + cw),
                        ) {
                            dst.copy_from_slice(src);
                        }
                    }
                }
            }
            SurfaceTarget::Window { handle } => {
                let Some((wid, ox, oy, _, _)) = ds.state.resolve_window_target(handle) else {
                    return;
                };
                let Some(backend) = &ds.backend else {
                    return;
                };
                backend.with_surface(wid, &mut |src, bw, bh| {
                    let src_width = bw as usize;
                    let src_height = bh as usize;
                    for row in 0..ch {
                        let sy = oy.saturating_add(i32::try_from(uy0 + row).unwrap_or(0));
                        let Ok(src_row) = usize::try_from(sy) else {
                            continue;
                        };
                        if src_row >= src_height {
                            continue;
                        }
                        let sx_start = ox.saturating_add(i32::try_from(ux0).unwrap_or(0));
                        if sx_start >= 0 {
                            let u_sx = usize::try_from(sx_start).unwrap_or(0);
                            if u_sx + cw <= src_width {
                                let s_off = src_row * src_width + u_sx;
                                let d_off = row * cw;
                                if let (Some(s_slice), Some(d_slice)) = (
                                    src.get(s_off..s_off + cw),
                                    pixels.get_mut(d_off..d_off + cw),
                                ) {
                                    d_slice.copy_from_slice(s_slice);
                                    continue;
                                }
                            }
                        }
                        for col in 0..cw {
                            let sx = ox.saturating_add(i32::try_from(ux0 + col).unwrap_or(0));
                            let Ok(src_col) = usize::try_from(sx) else {
                                continue;
                            };
                            if src_col >= src_width {
                                continue;
                            }
                            if let (Some(&px), Some(slot)) = (
                                src.get(src_row * src_width + src_col),
                                pixels.get_mut(row * cw + col),
                            ) {
                                *slot = px;
                            }
                        }
                    }
                });
            }
        }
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
            BackingKind::DisplaySurface => {
                if let Some(ds) = &self.display_surface {
                    self.snapshot_display_surface(ds, &mut pixels);
                }
            }
        }
        Ok(ArgbBuffer {
            width: self.width,
            height: self.height,
            pixels,
        })
    }

    fn snapshot_display_surface(&self, ds: &DisplaySurfaceRef, pixels: &mut [u32]) {
        match ds.target {
            SurfaceTarget::Pixmap { id } => {
                if let Some(pix) = ds.state.pixmaps.read().get(&id) {
                    let copy_len = pixels.len().min(pix.pixels.len());
                    if let (Some(dst), Some(src)) =
                        (pixels.get_mut(..copy_len), pix.pixels.get(..copy_len))
                    {
                        dst.copy_from_slice(src);
                    }
                }
            }
            SurfaceTarget::Window { handle } => {
                let Some((wid, ox, oy, _, _)) = ds.state.resolve_window_target(handle) else {
                    return;
                };
                let Some(backend) = &ds.backend else {
                    return;
                };
                backend.with_surface(wid, &mut |src, bw, bh| {
                    let src_width = bw as usize;
                    let src_height = bh as usize;
                    for y in 0..self.height {
                        let sy = oy.saturating_add(i32::try_from(y).unwrap_or(0));
                        let Ok(src_row) = usize::try_from(sy) else {
                            continue;
                        };
                        if src_row >= src_height {
                            continue;
                        }
                        for x in 0..self.width {
                            let sx = ox.saturating_add(i32::try_from(x).unwrap_or(0));
                            let Ok(src_col) = usize::try_from(sx) else {
                                continue;
                            };
                            if src_col >= src_width {
                                continue;
                            }
                            if let (Some(&px), Some(slot)) = (
                                src.get(src_row * src_width + src_col),
                                pixels.get_mut(y * self.width + x),
                            ) {
                                *slot = px;
                            }
                        }
                    }
                });
            }
        }
    }

    /// Byte range of an addressable native pixel. `OpenJDK` supports 1, 2 and 4 bytes per pixel.
    fn raw_pixel_range(&self, x: i32, y: i32) -> Option<std::ops::Range<usize>> {
        let x = usize::try_from(x).ok()?;
        let y = usize::try_from(y).ok()?;
        if x >= self.width
            || y >= self.height
            || matches!(self.format, PixelFormat::BytePacked { .. })
        {
            return None;
        }
        let element_size = match self.backing_kind {
            BackingKind::Int | BackingKind::OffHeapColorGlyph | BackingKind::DisplaySurface => 4,
            BackingKind::Short => 2,
            BackingKind::Byte => 1,
        };
        let pixel_bytes = self.pixel_stride.checked_mul(element_size)?;
        if !matches!(pixel_bytes, 1 | 2 | 4) {
            return None;
        }
        let row = self
            .base_offset
            .checked_add(y.checked_mul(self.scanline_stride)?)?;
        let element = row.checked_add(x.checked_mul(self.pixel_stride)?)?;
        let start = element.checked_mul(element_size)?;
        Some(start..start.checked_add(pixel_bytes)?)
    }

    /// Reads a single raw integer pixel value at `(x, y)` (for `DataBufferNative.getElem`).
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be accessed.
    pub(crate) fn read_pixel_raw(&self, x: i32, y: i32) -> Result<i32> {
        let Some(range) = self.raw_pixel_range(x, y) else {
            return Ok(-1);
        };
        if self.backing_kind == BackingKind::OffHeapColorGlyph {
            return Ok(self
                .off_heap_argb_pre
                .as_ref()
                .and_then(|pixels| pixels.get(range.start / 4))
                .map_or(-1, |pixel| pixel.cast_signed()));
        }
        if self.backing_kind == BackingKind::DisplaySurface {
            return Ok(self
                .snapshot_argb()?
                .pixels
                .get(range.start / 4)
                .map_or(-1, |p| p.cast_signed()));
        }
        let data = self.data_array.as_bytes()?;
        Ok(match data.get(range) {
            Some(&[byte]) => i32::from(byte),
            Some(&[first, second]) => i32::from(u16::from_ne_bytes([first, second])),
            Some(&[first, second, third, fourth]) => {
                i32::from_ne_bytes([first, second, third, fourth])
            }
            _ => -1,
        })
    }

    /// Writes a single raw integer pixel value at `(x, y)` (for `DataBufferNative.setElem`).
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be accessed.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "narrow pixels store the low bits"
    )]
    pub(crate) fn write_pixel_raw(&self, x: i32, y: i32, val: i32) -> Result<()> {
        if self.backing_kind == BackingKind::OffHeapColorGlyph {
            return Ok(());
        }
        if self.backing_kind == BackingKind::DisplaySurface {
            self.with_writer(|writer| {
                writer.write_argb(x, y, val.cast_unsigned());
            })?;
            return Ok(());
        }
        let Some(range) = self.raw_pixel_range(x, y) else {
            return Ok(());
        };
        let mut data = self.data_array.as_bytes_mut()?;
        match data.get_mut(range) {
            Some([byte]) => *byte = val.cast_unsigned() as u8,
            Some(pixel @ [_, _]) => {
                pixel.copy_from_slice(&(val.cast_unsigned() as u16).to_ne_bytes());
            }
            Some(pixel @ [_, _, _, _]) => pixel.copy_from_slice(&val.to_ne_bytes()),
            _ => {}
        }
        Ok(())
    }

    /// Returns `true` if `self` is a unit-stride `IntArgb` or `IntRgb` backing whose array is
    /// distinct from `dst`, enabling zero-copy direct row reads without snapshotting.
    #[must_use]
    pub(crate) fn can_direct_read_int_for(&self, dst: &Self) -> Option<bool> {
        if self.backing_kind != BackingKind::Int || self.pixel_stride != 1 {
            return None;
        }
        let is_argb = match self.format {
            PixelFormat::IntArgb => true,
            PixelFormat::IntRgb => false,
            _ => return None,
        };
        if dst.backing_kind == BackingKind::Int && self.data_array == dst.data_array {
            return None;
        }
        Some(is_argb)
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
            BackingKind::DisplaySurface => self.with_display_surface_writer(f),
        }
    }

    /// Acquires a mutable pixel writer scoped to this surface's backing array, reporting an
    /// optional dirty sub-rectangle `dirty_rect` in surface coordinates for display surfaces.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing array cannot be mutably locked.
    pub(crate) fn with_writer_dirty<R>(
        &self,
        dirty_rect: Option<Rect>,
        f: impl FnOnce(&mut SurfaceWriter<'_>) -> R,
    ) -> Result<R> {
        let (res, flush_target) = self.with_writer_dirty_deferred_flush(dirty_rect, f)?;
        if let Some((backend, wid)) = flush_target {
            backend.flush(Some(wid));
        }
        Ok(res)
    }

    pub(crate) fn with_writer_dirty_deferred_flush<R>(
        &self,
        dirty_rect: Option<Rect>,
        f: impl FnOnce(&mut SurfaceWriter<'_>) -> R,
    ) -> Result<(R, DeferredFlush)> {
        if self.backing_kind == BackingKind::DisplaySurface {
            self.with_display_surface_writer_dirty_deferred(dirty_rect, f)
        } else {
            Ok((self.with_writer(f)?, None))
        }
    }

    fn with_display_surface_writer<R>(
        &self,
        f: impl FnOnce(&mut SurfaceWriter<'_>) -> R,
    ) -> Result<R> {
        let (res, flush_target) = self.with_display_surface_writer_dirty_deferred(None, f)?;
        if let Some((backend, wid)) = flush_target {
            backend.flush(Some(wid));
        }
        Ok(res)
    }

    fn with_display_surface_writer_dirty_deferred<R>(
        &self,
        dirty_rect: Option<Rect>,
        f: impl FnOnce(&mut SurfaceWriter<'_>) -> R,
    ) -> Result<(R, DeferredFlush)> {
        if let Some(ds) = &self.display_surface {
            match ds.target {
                SurfaceTarget::Pixmap { id } => {
                    let mut pixmaps = ds.state.pixmaps.write();
                    if let Some(pix) = pixmaps.get_mut(&id) {
                        let stride = pix.width as usize;
                        let height = pix.height as usize;
                        let mut writer = SurfaceWriter {
                            desc: self,
                            storage: WriterStorage::Argb {
                                pixels: &mut pix.pixels,
                                fb_stride: stride,
                                fb_height: height,
                                offset_x: 0,
                                offset_y: 0,
                            },
                        };
                        return Ok((f(&mut writer), None));
                    }
                }
                SurfaceTarget::Window { handle } => {
                    if let Some((wid, ox, oy, _, _)) = ds.state.resolve_window_target(handle)
                        && let Some(backend) = &ds.backend
                    {
                        let mut call = Some(f);
                        let mut out: Option<R> = None;
                        let mapped_dirty = dirty_rect.map(|r| {
                            Rect::new(
                                r.x.saturating_add(ox),
                                r.y.saturating_add(oy),
                                r.width,
                                r.height,
                            )
                        });
                        backend.with_surface_mut_dirty(wid, mapped_dirty, &mut |pixels, bw, bh| {
                            if let Some(cb) = call.take() {
                                let mut writer = SurfaceWriter {
                                    desc: self,
                                    storage: WriterStorage::Argb {
                                        pixels,
                                        fb_stride: bw as usize,
                                        fb_height: bh as usize,
                                        offset_x: ox,
                                        offset_y: oy,
                                    },
                                };
                                out = Some(cb(&mut writer));
                            }
                        });
                        let flush_target = Some((Arc::clone(backend), wid));
                        return match (out, call) {
                            (Some(val), _) => Ok((val, flush_target)),
                            (None, Some(cb)) => {
                                let mut writer = SurfaceWriter {
                                    desc: self,
                                    storage: WriterStorage::None,
                                };
                                Ok((cb(&mut writer), flush_target))
                            }
                            (None, None) => Err(ristretto_types::Error::InternalError(
                                "surface writer closure consumed without result".to_string(),
                            )),
                        };
                    }
                }
            }
        }
        let mut writer = SurfaceWriter {
            desc: self,
            storage: WriterStorage::None,
        };
        Ok((f(&mut writer), None))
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

#[cfg(test)]
mod tests {
    use super::super::composite::CompositeOp;
    use super::{BackingKind, PixelFormat, SurfaceDesc, SurfaceWriter, Value, WriterStorage};

    fn dummy_desc(width: usize, height: usize, format: PixelFormat) -> SurfaceDesc {
        SurfaceDesc {
            width,
            height,
            pixel_stride: 1,
            scanline_stride: width,
            base_offset: 0,
            format,
            backing_kind: BackingKind::Int,
            data_array: Value::Object(None),
            off_heap_argb_pre: None,
            display_surface: None,
        }
    }

    #[test]
    fn blit_int_rect_coalesced_int_and_display_surface_paths() {
        let comp = CompositeOp::default();
        // 1. Full-stride IntRgb -> IntRgb coalesced single-slice copy.
        let src_rgb: Vec<i32> = (0..18 * 4).map(|i| 0x0010_0000 + i).collect();
        let mut dst_rgb = vec![0i32; 18 * 4];
        let desc_rgb = dummy_desc(18, 4, PixelFormat::IntRgb);
        {
            let mut writer = SurfaceWriter {
                desc: &desc_rgb,
                storage: WriterStorage::Int(&mut dst_rgb),
            };
            writer.blit_int_rect(&src_rgb, 0, 18, 4, false, 0, 0, 18, 0, 4, 0, comp);
        }
        assert_eq!(dst_rgb, src_rgb);

        // 2. IntRgb -> IntArgb sets opaque alpha byte on every pixel.
        let mut out_argb = vec![0i32; 18 * 4];
        let argb_desc = dummy_desc(18, 4, PixelFormat::IntArgb);
        {
            let mut writer = SurfaceWriter {
                desc: &argb_desc,
                storage: WriterStorage::Int(&mut out_argb),
            };
            writer.blit_int_rect(&src_rgb, 0, 18, 4, false, 1, 2, 11, 1, 3, -1, comp);
        }
        for row in 0..2usize {
            for col in 0..11usize {
                let expected = src_rgb
                    .get(row * 18 + 1 + col)
                    .map(|&s| (s.cast_unsigned() | 0xFF00_0000).cast_signed());
                assert_eq!(out_argb.get((row + 1) * 18 + 2 + col).copied(), expected);
            }
        }
        assert_eq!(out_argb.first().copied(), Some(0));

        // 3. IntRgb -> DisplaySurface (WriterStorage::Argb) exercises 8-wide chunk + remainder.
        let mut fb = vec![0u32; 24 * 6];
        let disp_desc = dummy_desc(18, 4, PixelFormat::IntArgb);
        {
            let mut writer = SurfaceWriter {
                desc: &disp_desc,
                storage: WriterStorage::Argb {
                    pixels: &mut fb,
                    fb_stride: 24,
                    fb_height: 6,
                    offset_x: 3,
                    offset_y: 1,
                },
            };
            writer.blit_int_rect(&src_rgb, 0, 18, 4, false, 0, 0, 18, 0, 4, 0, comp);
        }
        for y in 0..4usize {
            for x in 0..18usize {
                let expected = src_rgb
                    .get(y * 18 + x)
                    .map(|&s| s.cast_unsigned() | 0xFF00_0000);
                assert_eq!(fb.get((y + 1) * 24 + (x + 3)).copied(), expected);
            }
        }
        assert_eq!(fb.first().copied(), Some(0));
    }
}
