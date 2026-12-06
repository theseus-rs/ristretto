//! Software raster surface descriptors (`SurfaceDesc`) and scoped in-place pixel writers.

#![forbid(unsafe_code)]

use super::composite::{ClipRegion, CompositeOp};
use super::pixel::{
    PixelFormat, decode_byte_pixel, decode_int_pixel, decode_short_pixel, encode_byte_pixel,
    encode_int_pixel, encode_short_pixel, unpremultiply_argb,
};
use super::rasterizer::ArgbBuffer;
use crate::sun::font::engine::FontEngine;
use crate::sun::font::strikecache;
use ristretto_classloader::Value;
use ristretto_types::{Result, VM};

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
