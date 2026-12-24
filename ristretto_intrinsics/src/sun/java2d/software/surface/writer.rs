//! Scoped in-place pixel reader/writer (`SurfaceWriter`) over locked raster backing storage.

use super::super::composite::{ClipRegion, CompositeOp, src_over_argb_cov};
use super::super::pixel::{
    PixelFormat, decode_byte_pixel, decode_int_pixel, decode_short_pixel, encode_byte_pixel,
    encode_int_pixel, encode_short_pixel,
};
use super::blend::{
    blend_int_from_int_src_over, blend_int_mask_blit_from_int_src_over,
    blend_int_mask_blit_src_over, blend_int_mask_fill_src_over, blend_int_scanline_src_over,
    blend_solid_src_over_argb_row, blend_solid_src_over_int_row,
};
use super::{LcdGammaLut, SurfaceDesc};

pub(super) enum WriterStorage<'a> {
    Int(&'a mut [i32]),
    Short(&'a mut [i16]),
    Byte(&'a mut [i8]),
    Argb {
        pixels: &'a mut [u32],
        fb_stride: usize,
        fb_height: usize,
        offset_x: i32,
        offset_y: i32,
    },
    None,
}

/// Scoped in-place pixel reader/writer over a locked destination raster backing array.
pub(crate) struct SurfaceWriter<'a> {
    pub(super) desc: &'a SurfaceDesc,
    pub(super) storage: WriterStorage<'a>,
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
            WriterStorage::Argb {
                pixels,
                fb_stride,
                fb_height,
                offset_x,
                offset_y,
            } => {
                let sx = x.saturating_add(*offset_x);
                let sy = y.saturating_add(*offset_y);
                if sx < 0 || sy < 0 {
                    return 0;
                }
                let usx = usize::try_from(sx).unwrap_or(usize::MAX);
                let usy = usize::try_from(sy).unwrap_or(usize::MAX);
                if usx >= *fb_stride || usy >= *fb_height {
                    return 0;
                }
                pixels.get(usy * *fb_stride + usx).copied().unwrap_or(0)
            }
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
            WriterStorage::Argb {
                pixels,
                fb_stride,
                fb_height,
                offset_x,
                offset_y,
            } => {
                let sx = x.saturating_add(*offset_x);
                let sy = y.saturating_add(*offset_y);
                if sx < 0 || sy < 0 {
                    return;
                }
                let usx = usize::try_from(sx).unwrap_or(usize::MAX);
                let usy = usize::try_from(sy).unwrap_or(usize::MAX);
                if usx >= *fb_stride || usy >= *fb_height {
                    return;
                }
                if let Some(slot) = pixels.get_mut(usy * *fb_stride + usx) {
                    *slot = argb;
                }
            }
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

    /// Per-channel subpixel LCD glyph blend onto `(x, y)` using `OpenJDK`'s gamma-corrected
    /// contrast LUT (`lcd_contrast` in `100..=250`, default `140`).
    #[inline]
    pub(crate) fn blend_pixel_lcd(
        &mut self,
        x: i32,
        y: i32,
        src_argb: u32,
        coverage: [u8; 3],
        lut: &LcdGammaLut,
    ) {
        let [ar, ag, ab] = coverage;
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

        let nr = lut.blend_channel(dr, sr, ar);
        let ng = lut.blend_channel(dg, sg, ag);
        let nb = lut.blend_channel(db, sb, ab);
        let na = da.max(u32::from(ar.max(ag).max(ab)));
        self.write_argb(x, y, (na << 24) | (nr << 16) | (ng << 8) | nb);
    }

    /// Fast-path opaque `SRC_OVER` grayscale coverage blend for common 32-bit targets.
    #[inline]
    pub(crate) fn blend_glyph_opaque_src_over(&mut self, x: i32, y: i32, src_argb: u32, cov: u8) {
        if cov == 0 {
            return;
        }
        if cov == 255 {
            self.write_argb(x, y, src_argb);
            return;
        }
        let dst = self.read_argb(x, y);
        let a = u32::from(cov);
        let inv = 255 - a;
        let sr = (src_argb >> 16) & 0xFF;
        let sg = (src_argb >> 8) & 0xFF;
        let sb = src_argb & 0xFF;
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let da = (dst >> 24) & 0xFF;
        let nr = (sr * a + dr * inv + 127) / 255;
        let ng = (sg * a + dg * inv + 127) / 255;
        let nb = (sb * a + db * inv + 127) / 255;
        let na = (255 * a + da * inv + 127) / 255;
        self.write_argb(x, y, (na << 24) | (nr << 16) | (ng << 8) | nb);
    }

    /// Copies a contiguous row of straight-ARGB pixels directly into `(dst_x, dst_y)` when the
    /// composite is an opaque overwrite (`SRC`, or `SRC_OVER` with opaque source pixels).
    pub(crate) fn write_argb_scanline(&mut self, dst_x: i32, dst_y: i32, src_row: &[u32]) {
        if dst_x < 0 || dst_y < 0 || src_row.is_empty() {
            return;
        }
        let ux = usize::try_from(dst_x).unwrap_or(usize::MAX);
        let uy = usize::try_from(dst_y).unwrap_or(usize::MAX);
        if uy >= self.desc.height || ux >= self.desc.width {
            return;
        }
        let count = src_row.len().min(self.desc.width - ux);
        let Some(src_slice) = src_row.get(..count) else {
            return;
        };
        match &mut self.storage {
            WriterStorage::Int(data) if self.desc.pixel_stride == 1 => {
                let start = self.desc.base_offset + uy * self.desc.scanline_stride + ux;
                if let Some(dst) = data.get_mut(start..start + count) {
                    match self.desc.format {
                        PixelFormat::IntArgb => {
                            for (d, &s) in dst.iter_mut().zip(src_slice.iter()) {
                                *d = s.cast_signed();
                            }
                        }
                        PixelFormat::IntRgb => {
                            for (d, &s) in dst.iter_mut().zip(src_slice.iter()) {
                                *d = (s & 0x00FF_FFFF).cast_signed();
                            }
                        }
                        _ => {
                            for (d, &s) in dst.iter_mut().zip(src_slice.iter()) {
                                *d = encode_int_pixel(&self.desc.format, s).cast_signed();
                            }
                        }
                    }
                }
            }
            WriterStorage::Argb {
                pixels,
                fb_stride,
                fb_height,
                offset_x,
                offset_y,
            } => {
                let sy = dst_y.saturating_add(*offset_y);
                let sx = dst_x.saturating_add(*offset_x);
                if sy < 0 || sx < 0 {
                    for (i, &px) in src_slice.iter().enumerate() {
                        self.write_argb(dst_x + i32::try_from(i).unwrap_or(0), dst_y, px);
                    }
                    return;
                }
                let usy = usize::try_from(sy).unwrap_or(usize::MAX);
                let usx = usize::try_from(sx).unwrap_or(usize::MAX);
                if usy >= *fb_height || usx >= *fb_stride {
                    return;
                }
                let copy_len = count.min(*fb_stride - usx);
                let start = usy * *fb_stride + usx;
                if let (Some(dst), Some(src)) = (
                    pixels.get_mut(start..start + copy_len),
                    src_slice.get(..copy_len),
                ) {
                    dst.copy_from_slice(src);
                }
            }
            _ => {
                for (i, &px) in src_slice.iter().enumerate() {
                    self.write_argb(dst_x + i32::try_from(i).unwrap_or(0), dst_y, px);
                }
            }
        }
    }

    /// Returns a mutable slice of the row starting at `(dst_x, dst_y)` of length up to `count`
    /// when backed by `WriterStorage::Argb`.
    #[inline]
    fn argb_row_slice_mut(&mut self, dst_x: i32, dst_y: i32, count: usize) -> Option<&mut [u32]> {
        let WriterStorage::Argb {
            pixels,
            fb_stride,
            fb_height,
            offset_x,
            offset_y,
        } = &mut self.storage
        else {
            return None;
        };
        let sy = dst_y.saturating_add(*offset_y);
        let sx = dst_x.saturating_add(*offset_x);
        if sy < 0 || sx < 0 {
            return None;
        }
        let usy = usize::try_from(sy).ok()?;
        let usx = usize::try_from(sx).ok()?;
        if usy >= *fb_height || usx >= *fb_stride {
            return None;
        }
        let len = count.min(*fb_stride - usx);
        let start = usy * *fb_stride + usx;
        pixels.get_mut(start..start + len)
    }

    /// Returns a mutable slice of the row starting at `(ux, uy)` of length `count` together with
    /// whether it is `IntArgb` (`true`) or `IntRgb` (`false`) when backed by unit-stride `Int`.
    #[inline]
    fn int_row_slice_mut(
        &mut self,
        ux: usize,
        uy: usize,
        count: usize,
    ) -> Option<(bool, &mut [i32])> {
        if self.desc.pixel_stride != 1 {
            return None;
        }
        let is_argb = match self.desc.format {
            PixelFormat::IntArgb => true,
            PixelFormat::IntRgb => false,
            _ => return None,
        };
        let WriterStorage::Int(data) = &mut self.storage else {
            return None;
        };
        let start = self.desc.base_offset + uy * self.desc.scanline_stride + ux;
        data.get_mut(start..start + count).map(|s| (is_argb, s))
    }

    /// Blends a contiguous row of straight-ARGB pixels into `(dst_x, dst_y)` using `comp`,
    /// taking direct slice-backed integer fast paths for `IntArgb`/`IntRgb`/`Argb` targets.
    pub(crate) fn blend_argb_scanline(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_row: &[u32],
        comp: CompositeOp,
    ) {
        if comp.is_opaque_src() {
            self.write_argb_scanline(dst_x, dst_y, src_row);
            return;
        }
        let (Ok(ux), Ok(uy)) = (usize::try_from(dst_x), usize::try_from(dst_y)) else {
            return;
        };
        if uy >= self.desc.height || ux >= self.desc.width || src_row.is_empty() {
            return;
        }
        let count = src_row.len().min(self.desc.width - ux);
        let Some(src_slice) = src_row.get(..count) else {
            return;
        };
        if comp.is_full_src_over() {
            if let Some((is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
                blend_int_scanline_src_over(is_argb, dst, src_slice);
                return;
            }
            if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
                for (d, &s) in dst.iter_mut().zip(src_slice.iter()) {
                    let sa = s >> 24;
                    if sa == 255 {
                        *d = s;
                    } else if sa != 0 {
                        *d = src_over_argb_cov(s, *d, 255);
                    }
                }
                return;
            }
        }
        for (i, &argb) in src_slice.iter().enumerate() {
            self.blend_pixel(
                dst_x + i32::try_from(i).unwrap_or(0),
                dst_y,
                argb,
                comp,
                255,
            );
        }
    }

    /// Blends a solid color `src_argb` through a borrowed Java `byte[]` mask row directly onto
    /// `(dst_x, dst_y)` without per-pixel storage/format dispatch or mask copies.
    pub(crate) fn blend_mask_fill_row(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        mask_row: &[i8],
        src_argb: u32,
        comp: CompositeOp,
    ) {
        let (Ok(ux), Ok(uy)) = (usize::try_from(dst_x), usize::try_from(dst_y)) else {
            return;
        };
        if uy >= self.desc.height || ux >= self.desc.width || mask_row.is_empty() {
            return;
        }
        let count = mask_row.len().min(self.desc.width - ux);
        let Some(mask) = mask_row.get(..count) else {
            return;
        };
        if comp.is_full_src_over() {
            if let Some((is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
                blend_int_mask_fill_src_over(is_argb, dst, mask, src_argb);
                return;
            }
            if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
                let opaque_src = (src_argb >> 24) == 0xFF;
                for (d, &m) in dst.iter_mut().zip(mask.iter()) {
                    let cov = m.cast_unsigned();
                    if cov == 255 && opaque_src {
                        *d = src_argb;
                    } else if cov != 0 {
                        *d = src_over_argb_cov(src_argb, *d, cov);
                    }
                }
                return;
            }
        }
        for (i, &m) in mask.iter().enumerate() {
            let cov = m.cast_unsigned();
            if cov != 0 {
                self.blend_pixel(
                    dst_x + i32::try_from(i).unwrap_or(0),
                    dst_y,
                    src_argb,
                    comp,
                    cov,
                );
            }
        }
    }

    /// Blends a source ARGB row through an optional borrowed Java `byte[]` mask row directly onto
    /// `(dst_x, dst_y)` without per-pixel storage/format dispatch or mask copies.
    pub(crate) fn blend_mask_blit_row(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_row: &[u32],
        mask_row: Option<&[i8]>,
        comp: CompositeOp,
    ) {
        let Some(mask) = mask_row else {
            self.blend_argb_scanline(dst_x, dst_y, src_row, comp);
            return;
        };
        let (Ok(ux), Ok(uy)) = (usize::try_from(dst_x), usize::try_from(dst_y)) else {
            return;
        };
        if uy >= self.desc.height || ux >= self.desc.width || src_row.is_empty() || mask.is_empty()
        {
            return;
        }
        let count = src_row.len().min(mask.len()).min(self.desc.width - ux);
        let (Some(src_slice), Some(mask_slice)) = (src_row.get(..count), mask.get(..count)) else {
            return;
        };
        if comp.is_full_src_over() {
            if let Some((is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
                blend_int_mask_blit_src_over(is_argb, dst, src_slice, mask_slice);
                return;
            }
            if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
                for ((d, &s), &m) in dst.iter_mut().zip(src_slice.iter()).zip(mask_slice.iter()) {
                    let cov = m.cast_unsigned();
                    if cov == 255 && (s >> 24) == 0xFF {
                        *d = s;
                    } else if cov != 0 {
                        *d = src_over_argb_cov(s, *d, cov);
                    }
                }
                return;
            }
        }
        for (i, (&argb, &m)) in src_slice.iter().zip(mask_slice.iter()).enumerate() {
            let cov = m.cast_unsigned();
            if cov != 0 {
                self.blend_pixel(
                    dst_x + i32::try_from(i).unwrap_or(0),
                    dst_y,
                    argb,
                    comp,
                    cov,
                );
            }
        }
    }

    /// Blends a contiguous row of opaque-color grayscale glyph coverages directly onto
    /// `(dst_x, dst_y)` using `SRC_OVER`, avoiding per-pixel storage dispatch.
    pub(crate) fn blend_glyph_aa_row_opaque_src_over(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        cov_row: &[u8],
        src_argb: u32,
    ) {
        let (Ok(ux), Ok(uy)) = (usize::try_from(dst_x), usize::try_from(dst_y)) else {
            return;
        };
        if uy >= self.desc.height || ux >= self.desc.width || cov_row.is_empty() {
            return;
        }
        let count = cov_row.len().min(self.desc.width - ux);
        let Some(covs) = cov_row.get(..count) else {
            return;
        };
        let sr = (src_argb >> 16) & 0xFF;
        let sg = (src_argb >> 8) & 0xFF;
        let sb = src_argb & 0xFF;
        if let Some((is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
            if is_argb {
                let solid = src_argb.cast_signed();
                for (d, &cov) in dst.iter_mut().zip(covs.iter()) {
                    if cov == 0 {
                        continue;
                    }
                    if cov == 255 {
                        *d = solid;
                        continue;
                    }
                    let cur = d.cast_unsigned();
                    let a = u32::from(cov);
                    let inv = 255 - a;
                    let dr = (cur >> 16) & 0xFF;
                    let dg = (cur >> 8) & 0xFF;
                    let db = cur & 0xFF;
                    let da = (cur >> 24) & 0xFF;
                    let nr = (sr * a + dr * inv + 127) / 255;
                    let ng = (sg * a + dg * inv + 127) / 255;
                    let nb = (sb * a + db * inv + 127) / 255;
                    let na = (255 * a + da * inv + 127) / 255;
                    *d = ((na << 24) | (nr << 16) | (ng << 8) | nb).cast_signed();
                }
            } else {
                let solid = (src_argb & 0x00FF_FFFF).cast_signed();
                for (d, &cov) in dst.iter_mut().zip(covs.iter()) {
                    if cov == 0 {
                        continue;
                    }
                    if cov == 255 {
                        *d = solid;
                        continue;
                    }
                    let cur = d.cast_unsigned();
                    let a = u32::from(cov);
                    let inv = 255 - a;
                    let dr = (cur >> 16) & 0xFF;
                    let dg = (cur >> 8) & 0xFF;
                    let db = cur & 0xFF;
                    let nr = (sr * a + dr * inv + 127) / 255;
                    let ng = (sg * a + dg * inv + 127) / 255;
                    let nb = (sb * a + db * inv + 127) / 255;
                    *d = ((nr << 16) | (ng << 8) | nb).cast_signed();
                }
            }
            return;
        }
        if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
            for (d, &cov) in dst.iter_mut().zip(covs.iter()) {
                if cov == 0 {
                    continue;
                }
                if cov == 255 {
                    *d = src_argb;
                    continue;
                }
                let cur = *d;
                let a = u32::from(cov);
                let inv = 255 - a;
                let dr = (cur >> 16) & 0xFF;
                let dg = (cur >> 8) & 0xFF;
                let db = cur & 0xFF;
                let da = (cur >> 24) & 0xFF;
                let nr = (sr * a + dr * inv + 127) / 255;
                let ng = (sg * a + dg * inv + 127) / 255;
                let nb = (sb * a + db * inv + 127) / 255;
                let na = (255 * a + da * inv + 127) / 255;
                *d = (na << 24) | (nr << 16) | (ng << 8) | nb;
            }
            return;
        }
        for (i, &cov) in covs.iter().enumerate() {
            if cov != 0 {
                self.blend_glyph_opaque_src_over(
                    dst_x + i32::try_from(i).unwrap_or(0),
                    dst_y,
                    src_argb,
                    cov,
                );
            }
        }
    }

    /// Blends a contiguous row of 3-byte subpixel LCD coverages directly onto `(dst_x, dst_y)`.
    pub(crate) fn blend_glyph_lcd_row(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        rgb_row: &[u8],
        lcd_rgb_order: bool,
        src_argb: u32,
        lut: &LcdGammaLut,
    ) {
        let (Ok(ux), Ok(uy)) = (usize::try_from(dst_x), usize::try_from(dst_y)) else {
            return;
        };
        let cols = rgb_row.len() / 3;
        if uy >= self.desc.height || ux >= self.desc.width || cols == 0 {
            return;
        }
        let count = cols.min(self.desc.width - ux);
        let Some(rgb_slice) = rgb_row.get(..count * 3) else {
            return;
        };
        let sr = (src_argb >> 16) & 0xFF;
        let sg = (src_argb >> 8) & 0xFF;
        let sb = src_argb & 0xFF;
        if let Some((is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
            for (d, &[c0, c1, c2]) in dst.iter_mut().zip(rgb_slice.as_chunks::<3>().0) {
                let (ar, ag, ab) = if lcd_rgb_order {
                    (c0, c1, c2)
                } else {
                    (c2, c1, c0)
                };
                if ar == 0 && ag == 0 && ab == 0 {
                    continue;
                }
                let cur = d.cast_unsigned();
                let dr = (cur >> 16) & 0xFF;
                let dg = (cur >> 8) & 0xFF;
                let db = cur & 0xFF;
                let nr = lut.blend_channel(dr, sr, ar);
                let ng = lut.blend_channel(dg, sg, ag);
                let nb = lut.blend_channel(db, sb, ab);
                if is_argb {
                    let da = (cur >> 24) & 0xFF;
                    let na = da.max(u32::from(ar.max(ag).max(ab)));
                    *d = ((na << 24) | (nr << 16) | (ng << 8) | nb).cast_signed();
                } else {
                    *d = ((nr << 16) | (ng << 8) | nb).cast_signed();
                }
            }
            return;
        }
        if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
            for (d, &[c0, c1, c2]) in dst.iter_mut().zip(rgb_slice.as_chunks::<3>().0) {
                let (ar, ag, ab) = if lcd_rgb_order {
                    (c0, c1, c2)
                } else {
                    (c2, c1, c0)
                };
                if ar == 0 && ag == 0 && ab == 0 {
                    continue;
                }
                let cur = *d;
                let da = (cur >> 24) & 0xFF;
                let dr = (cur >> 16) & 0xFF;
                let dg = (cur >> 8) & 0xFF;
                let db = cur & 0xFF;
                let nr = lut.blend_channel(dr, sr, ar);
                let ng = lut.blend_channel(dg, sg, ag);
                let nb = lut.blend_channel(db, sb, ab);
                let na = da.max(u32::from(ar.max(ag).max(ab)));
                *d = (na << 24) | (nr << 16) | (ng << 8) | nb;
            }
            return;
        }
        for (i, &[c0, c1, c2]) in rgb_slice.as_chunks::<3>().0.iter().enumerate() {
            let coverage = if lcd_rgb_order {
                [c0, c1, c2]
            } else {
                [c2, c1, c0]
            };
            self.blend_pixel_lcd(
                dst_x + i32::try_from(i).unwrap_or(0),
                dst_y,
                src_argb,
                coverage,
                lut,
            );
        }
    }

    #[inline]
    fn copy_i32_to_int_slice(dst: &mut [i32], src: &[i32], src_is_argb: bool, dst_is_argb: bool) {
        if src_is_argb == dst_is_argb {
            dst.copy_from_slice(src);
        } else if dst_is_argb {
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d = (s.cast_unsigned() | 0xFF00_0000).cast_signed();
            }
        } else {
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d = (s.cast_unsigned() & 0x00FF_FFFF).cast_signed();
            }
        }
    }

    #[inline]
    fn copy_i32_to_argb_slice(dst: &mut [u32], src: &[i32], src_is_argb: bool) {
        let (dst_chunks, dst_rem) = dst.as_chunks_mut::<8>();
        let (src_chunks, src_rem) = src.as_chunks::<8>();
        if src_is_argb {
            for (dc, sc) in dst_chunks.iter_mut().zip(src_chunks.iter()) {
                for (d, &s) in dc.iter_mut().zip(sc.iter()) {
                    *d = s.cast_unsigned();
                }
            }
            for (d, &s) in dst_rem.iter_mut().zip(src_rem.iter()) {
                *d = s.cast_unsigned();
            }
        } else {
            for (dc, sc) in dst_chunks.iter_mut().zip(src_chunks.iter()) {
                for (d, &s) in dc.iter_mut().zip(sc.iter()) {
                    *d = s.cast_unsigned() | 0xFF00_0000;
                }
            }
            for (d, &s) in dst_rem.iter_mut().zip(src_rem.iter()) {
                *d = s.cast_unsigned() | 0xFF00_0000;
            }
        }
    }

    #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
    fn try_blit_int_rect_direct(
        &mut self,
        src_data: &[i32],
        src_base_offset: usize,
        src_scanline_stride: usize,
        src_h: i32,
        src_is_argb: bool,
        src_col0: usize,
        span_x0: i32,
        span_len: usize,
        ry0: i32,
        ry1: i32,
        src_y_offset: i64,
    ) -> bool {
        let dst_h64 = i64::try_from(self.desc.height).unwrap_or(i64::MAX);
        let y0_64 = i64::from(ry0).max(0).max(-src_y_offset);
        let y1_64 = i64::from(ry1)
            .min(dst_h64)
            .min(i64::from(src_h).saturating_sub(src_y_offset));
        if y0_64 >= y1_64 || span_x0 < 0 || span_len == 0 {
            return true;
        }
        let Ok(ux) = usize::try_from(span_x0) else {
            return true;
        };
        if ux >= self.desc.width {
            return true;
        }
        let count = span_len.min(self.desc.width - ux);
        let Ok(rows) = usize::try_from(y1_64 - y0_64) else {
            return true;
        };
        let Ok(sy0) = usize::try_from(y0_64 + src_y_offset) else {
            return true;
        };
        let Ok(uy0) = usize::try_from(y0_64) else {
            return true;
        };
        match &mut self.storage {
            WriterStorage::Int(dst_data)
                if self.desc.pixel_stride == 1
                    && matches!(self.desc.format, PixelFormat::IntArgb | PixelFormat::IntRgb) =>
            {
                let dst_is_argb = matches!(self.desc.format, PixelFormat::IntArgb);
                let dst_stride = self.desc.scanline_stride;
                let dst_base = self.desc.base_offset;
                if src_is_argb == dst_is_argb
                    && count == src_scanline_stride
                    && count == dst_stride
                    && src_col0 == 0
                    && ux == 0
                    && let Some(s_start) = sy0
                        .checked_mul(src_scanline_stride)
                        .and_then(|o| src_base_offset.checked_add(o))
                    && let Some(d_start) = uy0
                        .checked_mul(dst_stride)
                        .and_then(|o| dst_base.checked_add(o))
                    && let Some(total) = rows.checked_mul(count)
                    && let (Some(s_end), Some(d_end)) =
                        (s_start.checked_add(total), d_start.checked_add(total))
                    && let (Some(src), Some(dst)) = (
                        src_data.get(s_start..s_end),
                        dst_data.get_mut(d_start..d_end),
                    )
                {
                    dst.copy_from_slice(src);
                    return true;
                }
                for row in 0..rows {
                    let Some(s_start) = sy0
                        .checked_add(row)
                        .and_then(|r| r.checked_mul(src_scanline_stride))
                        .and_then(|o| src_base_offset.checked_add(o))
                        .and_then(|o| o.checked_add(src_col0))
                    else {
                        break;
                    };
                    let Some(d_start) = uy0
                        .checked_add(row)
                        .and_then(|r| r.checked_mul(dst_stride))
                        .and_then(|o| dst_base.checked_add(o))
                        .and_then(|o| o.checked_add(ux))
                    else {
                        break;
                    };
                    if let (Some(s_end), Some(d_end)) =
                        (s_start.checked_add(count), d_start.checked_add(count))
                        && let (Some(src), Some(dst)) = (
                            src_data.get(s_start..s_end),
                            dst_data.get_mut(d_start..d_end),
                        )
                    {
                        Self::copy_i32_to_int_slice(dst, src, src_is_argb, dst_is_argb);
                    }
                }
                true
            }
            WriterStorage::Argb {
                pixels,
                fb_stride,
                fb_height,
                offset_x,
                offset_y,
            } => {
                let bx = i64::from(span_x0) + i64::from(*offset_x);
                let Ok(ubx) = usize::try_from(bx) else {
                    return false;
                };
                if ubx.checked_add(count).is_none_or(|end| end > *fb_stride) {
                    return false;
                }
                let stride = *fb_stride;
                let fb_h = *fb_height;
                let oy = i64::from(*offset_y);
                for row in 0..rows {
                    let by = y0_64 + i64::try_from(row).unwrap_or(i64::MAX) + oy;
                    let Ok(uby) = usize::try_from(by) else {
                        continue;
                    };
                    if uby >= fb_h {
                        continue;
                    }
                    let Some(s_start) = sy0
                        .checked_add(row)
                        .and_then(|r| r.checked_mul(src_scanline_stride))
                        .and_then(|o| src_base_offset.checked_add(o))
                        .and_then(|o| o.checked_add(src_col0))
                    else {
                        break;
                    };
                    let Some(d_start) = uby.checked_mul(stride).and_then(|o| o.checked_add(ubx))
                    else {
                        break;
                    };
                    if let (Some(s_end), Some(d_end)) =
                        (s_start.checked_add(count), d_start.checked_add(count))
                        && let (Some(src), Some(dst)) =
                            (src_data.get(s_start..s_end), pixels.get_mut(d_start..d_end))
                    {
                        Self::copy_i32_to_argb_slice(dst, src, src_is_argb);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Blits a clipped rectangle from a unit-stride `IntArgb` (`src_is_argb == true`) or `IntRgb`
    /// (`false`) source array directly into this writer, hoisting storage/composite dispatch out
    /// of the scanline loop and coalescing contiguous full-stride copies.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn blit_int_rect(
        &mut self,
        src_data: &[i32],
        src_base_offset: usize,
        src_scanline_stride: usize,
        src_h: i32,
        src_is_argb: bool,
        src_col0: usize,
        span_x0: i32,
        span_len: usize,
        ry0: i32,
        ry1: i32,
        src_y_offset: i64,
        comp: CompositeOp,
    ) {
        let is_src_copy = comp.is_opaque_src();
        let is_src_over_full = comp.is_full_src_over();
        let direct_copy = is_src_copy || (is_src_over_full && !src_is_argb);
        if direct_copy
            && self.try_blit_int_rect_direct(
                src_data,
                src_base_offset,
                src_scanline_stride,
                src_h,
                src_is_argb,
                src_col0,
                span_x0,
                span_len,
                ry0,
                ry1,
                src_y_offset,
            )
        {
            return;
        }
        let src_h64 = i64::from(src_h);
        for y in ry0..ry1 {
            let sy = i64::from(y) + src_y_offset;
            if sy < 0 || sy >= src_h64 {
                continue;
            }
            let Some(row_base) = usize::try_from(sy)
                .ok()
                .and_then(|u| u.checked_mul(src_scanline_stride))
                .and_then(|o| src_base_offset.checked_add(o))
                .and_then(|o| o.checked_add(src_col0))
            else {
                continue;
            };
            let Some(row_end) = row_base.checked_add(span_len) else {
                continue;
            };
            if let Some(src_row) = src_data.get(row_base..row_end) {
                self.blit_int_row(span_x0, y, src_is_argb, src_row, comp);
            }
        }
    }

    /// Blits a row from a unit-stride `IntArgb` (`src_is_argb == true`) or `IntRgb` (`false`)
    /// source array directly into `(dst_x, dst_y)` with zero intermediate allocation.
    pub(crate) fn blit_int_row(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_is_argb: bool,
        src_row: &[i32],
        comp: CompositeOp,
    ) {
        let (Ok(ux), Ok(uy)) = (usize::try_from(dst_x), usize::try_from(dst_y)) else {
            return;
        };
        if uy >= self.desc.height || ux >= self.desc.width || src_row.is_empty() {
            return;
        }
        let count = src_row.len().min(self.desc.width - ux);
        let Some(src_slice) = src_row.get(..count) else {
            return;
        };
        let is_src_copy = comp.is_opaque_src();
        let is_src_over_full = comp.is_full_src_over();
        let direct_copy = is_src_copy || (is_src_over_full && !src_is_argb);

        if direct_copy {
            if let Some((dst_is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
                Self::copy_i32_to_int_slice(dst, src_slice, src_is_argb, dst_is_argb);
                return;
            }
            if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
                Self::copy_i32_to_argb_slice(dst, src_slice, src_is_argb);
                return;
            }
        } else if is_src_over_full {
            if let Some((dst_is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
                if src_slice
                    .iter()
                    .fold(0xFF00_0000u32, |acc, &p| acc & p.cast_unsigned())
                    == 0xFF00_0000
                {
                    if dst_is_argb {
                        dst.copy_from_slice(src_slice);
                    } else {
                        for (d, &s) in dst.iter_mut().zip(src_slice.iter()) {
                            *d = (s.cast_unsigned() & 0x00FF_FFFF).cast_signed();
                        }
                    }
                    return;
                }
                blend_int_from_int_src_over(dst_is_argb, dst, src_slice);
                return;
            }
            if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
                if src_slice
                    .iter()
                    .fold(0xFF00_0000u32, |acc, &p| acc & p.cast_unsigned())
                    == 0xFF00_0000
                {
                    for (d, &s) in dst.iter_mut().zip(src_slice.iter()) {
                        *d = s.cast_unsigned();
                    }
                    return;
                }
                for (d, &s_raw) in dst.iter_mut().zip(src_slice.iter()) {
                    let s = s_raw.cast_unsigned();
                    let sa = s >> 24;
                    if sa == 255 {
                        *d = s;
                    } else if sa != 0 {
                        *d = src_over_argb_cov(s, *d, 255);
                    }
                }
                return;
            }
        }

        for (i, &raw) in src_slice.iter().enumerate() {
            let argb = if src_is_argb {
                raw.cast_unsigned()
            } else {
                raw.cast_unsigned() | 0xFF00_0000
            };
            let px = dst_x + i32::try_from(i).unwrap_or(0);
            if direct_copy {
                self.write_argb(px, dst_y, argb);
            } else {
                self.blend_pixel(px, dst_y, argb, comp, 255);
            }
        }
    }

    /// Blends a row from a unit-stride `IntArgb`/`IntRgb` source array through an optional mask
    /// row directly into `(dst_x, dst_y)` with zero intermediate allocation.
    pub(crate) fn mask_blit_int_row(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_is_argb: bool,
        src_row: &[i32],
        mask_row: Option<&[i8]>,
        comp: CompositeOp,
    ) {
        let Some(mask) = mask_row else {
            self.blit_int_row(dst_x, dst_y, src_is_argb, src_row, comp);
            return;
        };
        let (Ok(ux), Ok(uy)) = (usize::try_from(dst_x), usize::try_from(dst_y)) else {
            return;
        };
        if uy >= self.desc.height || ux >= self.desc.width || src_row.is_empty() || mask.is_empty()
        {
            return;
        }
        let count = src_row.len().min(mask.len()).min(self.desc.width - ux);
        let (Some(src_slice), Some(mask_slice)) = (src_row.get(..count), mask.get(..count)) else {
            return;
        };
        if comp.is_full_src_over() {
            if let Some((dst_is_argb, dst)) = self.int_row_slice_mut(ux, uy, count) {
                blend_int_mask_blit_from_int_src_over(
                    dst_is_argb,
                    src_is_argb,
                    dst,
                    src_slice,
                    mask_slice,
                );
                return;
            }
            if let Some(dst) = self.argb_row_slice_mut(dst_x, dst_y, count) {
                for ((d, &s_raw), &m) in dst.iter_mut().zip(src_slice.iter()).zip(mask_slice.iter())
                {
                    let cov = m.cast_unsigned();
                    if cov == 0 {
                        continue;
                    }
                    let s = if src_is_argb {
                        s_raw.cast_unsigned()
                    } else {
                        s_raw.cast_unsigned() | 0xFF00_0000
                    };
                    if cov == 255 && (s >> 24) == 0xFF {
                        *d = s;
                    } else {
                        *d = src_over_argb_cov(s, *d, cov);
                    }
                }
                return;
            }
        }
        for (i, (&s_raw, &m)) in src_slice.iter().zip(mask_slice.iter()).enumerate() {
            let cov = m.cast_unsigned();
            if cov != 0 {
                let argb = if src_is_argb {
                    s_raw.cast_unsigned()
                } else {
                    s_raw.cast_unsigned() | 0xFF00_0000
                };
                self.blend_pixel(
                    dst_x + i32::try_from(i).unwrap_or(0),
                    dst_y,
                    argb,
                    comp,
                    cov,
                );
            }
        }
    }

    /// Fills a clipped rectangle with a solid color and composite.
    #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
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
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let src_over_alpha = comp.effective_src_over_alpha(src_argb);
        if src_over_alpha == Some(0) {
            return;
        }
        let direct_overwrite = comp.is_opaque_src() || src_over_alpha == Some(255);
        let overwrite_argb = if src_over_alpha == Some(255) {
            0xFF00_0000 | (src_argb & 0x00FF_FFFF)
        } else {
            src_argb
        };
        clip.for_each_clipped_rect(x0, y0, x1, y1, |rx0, ry0, rx1, ry1| {
            let ux0 = usize::try_from(rx0).unwrap_or(0);
            let ux1 = usize::try_from(rx1).unwrap_or(0);
            let span = ux1.saturating_sub(ux0);
            if span == 0 {
                return;
            }
            if direct_overwrite {
                match &mut self.storage {
                    WriterStorage::Int(data) if self.desc.pixel_stride == 1 => {
                        let encoded =
                            encode_int_pixel(&self.desc.format, overwrite_argb).cast_signed();
                        for py in ry0..ry1 {
                            let uy = usize::try_from(py).unwrap_or(0);
                            let start =
                                self.desc.base_offset + uy * self.desc.scanline_stride + ux0;
                            if let Some(row) = data.get_mut(start..start + span) {
                                row.fill(encoded);
                            }
                        }
                        return;
                    }
                    WriterStorage::Argb {
                        pixels,
                        fb_stride,
                        fb_height,
                        offset_x,
                        offset_y,
                    } => {
                        let sx0 = rx0.saturating_add(*offset_x).max(0);
                        let sx1 = rx1
                            .saturating_add(*offset_x)
                            .min(i32::try_from(*fb_stride).unwrap_or(i32::MAX));
                        let sy0 = ry0.saturating_add(*offset_y).max(0);
                        let sy1 = ry1
                            .saturating_add(*offset_y)
                            .min(i32::try_from(*fb_height).unwrap_or(i32::MAX));
                        if sx0 < sx1 && sy0 < sy1 {
                            let fb_col_start = usize::try_from(sx0).unwrap_or(0);
                            let fb_col_end = usize::try_from(sx1).unwrap_or(0);
                            for sy in sy0..sy1 {
                                let fb_row = usize::try_from(sy).unwrap_or(0);
                                let start = fb_row * *fb_stride + fb_col_start;
                                let end = fb_row * *fb_stride + fb_col_end;
                                if let Some(row) = pixels.get_mut(start..end) {
                                    row.fill(overwrite_argb);
                                }
                            }
                        }
                        return;
                    }
                    _ => {}
                }
            } else if let Some(eff_sa) = src_over_alpha {
                let eff_src_argb = (eff_sa << 24) | (src_argb & 0x00FF_FFFF);
                match &mut self.storage {
                    WriterStorage::Int(data)
                        if self.desc.pixel_stride == 1
                            && matches!(
                                self.desc.format,
                                PixelFormat::IntArgb | PixelFormat::IntRgb
                            ) =>
                    {
                        let is_argb = matches!(self.desc.format, PixelFormat::IntArgb);
                        for py in ry0..ry1 {
                            let uy = usize::try_from(py).unwrap_or(0);
                            let start =
                                self.desc.base_offset + uy * self.desc.scanline_stride + ux0;
                            if let Some(row) = data.get_mut(start..start + span) {
                                blend_solid_src_over_int_row(is_argb, row, eff_src_argb);
                            }
                        }
                        return;
                    }
                    WriterStorage::Argb {
                        pixels,
                        fb_stride,
                        fb_height,
                        offset_x,
                        offset_y,
                    } => {
                        let sx0 = rx0.saturating_add(*offset_x).max(0);
                        let sx1 = rx1
                            .saturating_add(*offset_x)
                            .min(i32::try_from(*fb_stride).unwrap_or(i32::MAX));
                        let sy0 = ry0.saturating_add(*offset_y).max(0);
                        let sy1 = ry1
                            .saturating_add(*offset_y)
                            .min(i32::try_from(*fb_height).unwrap_or(i32::MAX));
                        if sx0 < sx1 && sy0 < sy1 {
                            let fb_col_start = usize::try_from(sx0).unwrap_or(0);
                            let fb_col_end = usize::try_from(sx1).unwrap_or(0);
                            for sy in sy0..sy1 {
                                let fb_row = usize::try_from(sy).unwrap_or(0);
                                let start = fb_row * *fb_stride + fb_col_start;
                                let end = fb_row * *fb_stride + fb_col_end;
                                if let Some(row) = pixels.get_mut(start..end) {
                                    blend_solid_src_over_argb_row(row, eff_src_argb);
                                }
                            }
                        }
                        return;
                    }
                    _ => {}
                }
            }
            for py in ry0..ry1 {
                for px in rx0..rx1 {
                    self.blend_pixel(px, py, src_argb, comp, 255);
                }
            }
        });
    }
}
