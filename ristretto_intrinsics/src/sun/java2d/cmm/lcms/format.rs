//! `LittleCMS2` `pixelType` bitfield decoding and scanline pixel unpacking/packing.

#![forbid(unsafe_code)]

use crate::sun::java2d::cmm::lcms::icc::{
    CS_CMY, CS_CMYK, CS_GRAY, CS_HLS, CS_HSV, CS_LAB, CS_LUV, CS_RGB, CS_XYZ, CS_YCBCR, CS_YXY,
};

/// `DOSWAP_SH(1)` bit (`1 << 10`), `XORed` on little-endian packed `int[]` layouts on JDK ≤ 17.
pub(crate) const LCMS_DOSWAP_BIT: u32 = 1 << 10;

/// Maximum channels per pixel supported by ICC profiles (15 color + 7 extra).
pub(crate) const MAX_CHANNELS: usize = 16;

/// Decoded `LittleCMS2` pixel format descriptor.
#[expect(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct PixelFormat {
    pub(crate) sample_bytes: usize,
    pub(crate) channels: usize,
    pub(crate) extra: usize,
    pub(crate) doswap: bool,
    pub(crate) endian16: bool,
    pub(crate) planar: bool,
    pub(crate) flavor: bool,
    pub(crate) swapfirst: bool,
    pub(crate) colorspace_code: u32,
    pub(crate) is_float: bool,
    pub(crate) premul: bool,
}

impl PixelFormat {
    #[must_use]
    pub(crate) const fn from_raw(raw: u32) -> Self {
        let raw_bytes = (raw & 0x7) as usize;
        let sample_bytes = if raw_bytes == 0 { 8 } else { raw_bytes };
        Self {
            sample_bytes,
            channels: ((raw >> 3) & 0xF) as usize,
            extra: ((raw >> 7) & 0x7) as usize,
            doswap: ((raw >> 10) & 1) != 0,
            endian16: ((raw >> 11) & 1) != 0,
            planar: ((raw >> 12) & 1) != 0,
            flavor: ((raw >> 13) & 1) != 0,
            swapfirst: ((raw >> 14) & 1) != 0,
            colorspace_code: (raw >> 16) & 0x1F,
            is_float: ((raw >> 22) & 1) != 0,
            premul: ((raw >> 23) & 1) != 0,
        }
    }

    #[must_use]
    pub(crate) const fn total_samples(self) -> usize {
        self.channels + self.extra
    }

    #[must_use]
    pub(crate) const fn bytes_per_pixel(self) -> usize {
        self.total_samples() * self.sample_bytes
    }

    /// Check `LittleCMS2` `COLORSPACE_SH` code compatibility with an ICC color space signature.
    #[must_use]
    pub(crate) const fn matches_icc_colorspace(self, icc_cs: u32) -> bool {
        if self.colorspace_code == 0 {
            return true; // PT_ANY
        }
        match self.colorspace_code {
            3 => icc_cs == CS_GRAY,
            4 => icc_cs == CS_RGB,
            5 => icc_cs == CS_CMY,
            6 => icc_cs == CS_CMYK,
            7 => icc_cs == CS_YCBCR,
            8 => icc_cs == CS_YXY,
            9 => icc_cs == CS_XYZ,
            10 => icc_cs == CS_LAB,
            14 => icc_cs == CS_LUV,
            15 => icc_cs == CS_HLS,
            16 => icc_cs == CS_HSV,
            _ => true,
        }
    }

    /// Compute `(color_slot_indices[0..channels], extra_slot_indices[0..extra])` within a pixel.
    fn channel_slots(self) -> ([usize; MAX_CHANNELS], [usize; 8]) {
        let c = self.channels.min(MAX_CHANNELS);
        let e = self.extra.min(8);
        let mut color_slots = [0usize; MAX_CHANNELS];
        let mut extra_slots = [0usize; 8];

        match (self.doswap, self.swapfirst) {
            (false, false) => {
                // [c0, ..., c_{C-1}, e0, ..., e_{E-1}]
                for (i, slot) in color_slots.iter_mut().take(c).enumerate() {
                    *slot = i;
                }
                for (i, slot) in extra_slots.iter_mut().take(e).enumerate() {
                    *slot = c + i;
                }
            }
            (false, true) => {
                if e > 0 {
                    // [e0, ..., e_{E-1}, c0, ..., c_{C-1}] (e.g. ARGB)
                    for (i, slot) in extra_slots.iter_mut().take(e).enumerate() {
                        *slot = i;
                    }
                    for (i, slot) in color_slots.iter_mut().take(c).enumerate() {
                        *slot = e + i;
                    }
                } else if c > 0 {
                    // [c_{C-1}, c0, ..., c_{C-2}] (e.g. KCMY)
                    if let Some(last) = color_slots.get_mut(c - 1) {
                        *last = 0;
                    }
                    for (i, slot) in color_slots.iter_mut().take(c - 1).enumerate() {
                        *slot = i + 1;
                    }
                }
            }
            (true, false) => {
                // Full reverse: [e_{E-1}, ..., e0, c_{C-1}, ..., c0] (e.g. BGR, ABGR)
                for (i, slot) in extra_slots.iter_mut().take(e).enumerate() {
                    *slot = e - 1 - i;
                }
                for (i, slot) in color_slots.iter_mut().take(c).enumerate() {
                    *slot = e + (c - 1 - i);
                }
            }
            (true, true) => {
                if e > 0 {
                    // [c_{C-1}, ..., c0, e0, ..., e_{E-1}] (e.g. BGRA)
                    for (i, slot) in color_slots.iter_mut().take(c).enumerate() {
                        *slot = c - 1 - i;
                    }
                    for (i, slot) in extra_slots.iter_mut().take(e).enumerate() {
                        *slot = c + i;
                    }
                } else if c > 0 {
                    // [c0, c_{C-1}, ..., c1]
                    if let Some(first) = color_slots.first_mut() {
                        *first = 0;
                    }
                    for i in 1..c {
                        if let Some(slot) = color_slots.get_mut(i) {
                            *slot = c - i;
                        }
                    }
                }
            }
        }
        (color_slots, extra_slots)
    }

    fn decode_sample(self, bytes: &[u8], byte_offset: usize) -> f64 {
        let mut val = if self.is_float {
            match self.sample_bytes {
                4 => bytes
                    .get(byte_offset..byte_offset + 4)
                    .and_then(|s| s.try_into().ok())
                    .map_or(0.0, |arr| f64::from(f32::from_ne_bytes(arr))),
                8 => bytes
                    .get(byte_offset..byte_offset + 8)
                    .and_then(|s| s.try_into().ok())
                    .map_or(0.0, f64::from_ne_bytes),
                _ => 0.0,
            }
        } else {
            match self.sample_bytes {
                1 => f64::from(bytes.get(byte_offset).copied().unwrap_or(0)) / 255.0,
                2 => {
                    let raw = bytes
                        .get(byte_offset..byte_offset + 2)
                        .and_then(|s| s.try_into().ok())
                        .map_or(0u16, u16::from_ne_bytes);
                    let u = if self.endian16 { raw.swap_bytes() } else { raw };
                    f64::from(u) / 65535.0
                }
                4 => {
                    let raw = bytes
                        .get(byte_offset..byte_offset + 4)
                        .and_then(|s| s.try_into().ok())
                        .map_or(0u32, u32::from_ne_bytes);
                    f64::from(raw) / f64::from(u32::MAX)
                }
                _ => 0.0,
            }
        };
        if self.flavor {
            val = 1.0 - val;
        }
        val
    }

    fn encode_sample(self, mut val: f64, bytes: &mut [u8], byte_offset: usize) {
        if self.flavor {
            val = 1.0 - val;
        }
        if self.is_float {
            match self.sample_bytes {
                4 => {
                    #[expect(clippy::cast_possible_truncation)]
                    let f = val as f32;
                    if let Some(dst) = bytes.get_mut(byte_offset..byte_offset + 4) {
                        dst.copy_from_slice(&f.to_ne_bytes());
                    }
                }
                8 => {
                    if let Some(dst) = bytes.get_mut(byte_offset..byte_offset + 8) {
                        dst.copy_from_slice(&val.to_ne_bytes());
                    }
                }
                _ => {}
            }
        } else {
            let clamped = val.clamp(0.0, 1.0);
            match self.sample_bytes {
                1 => {
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let b = clamped.mul_add(255.0, 0.5).floor() as u8;
                    if let Some(dst) = bytes.get_mut(byte_offset) {
                        *dst = b;
                    }
                }
                2 => {
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let mut u = clamped.mul_add(65535.0, 0.5).floor() as u16;
                    if self.endian16 {
                        u = u.swap_bytes();
                    }
                    if let Some(dst) = bytes.get_mut(byte_offset..byte_offset + 2) {
                        dst.copy_from_slice(&u.to_ne_bytes());
                    }
                }
                4 => {
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let u = clamped.mul_add(f64::from(u32::MAX), 0.5).floor() as u32;
                    if let Some(dst) = bytes.get_mut(byte_offset..byte_offset + 4) {
                        dst.copy_from_slice(&u.to_ne_bytes());
                    }
                }
                _ => {}
            }
        }
    }

    /// Unpack pixel `pixel_idx` from a scanline (chunky or planar) into normalized `[0..1]` color
    /// channels and extra channels, applying unpremultiplication if `self.premul && self.extra == 1`.
    pub(crate) fn unpack_pixel(
        self,
        row: &[u8],
        pixel_idx: usize,
        width: usize,
        color_out: &mut [f64; MAX_CHANNELS],
        extra_out: &mut [f64; 8],
    ) {
        let (color_slots, extra_slots) = self.channel_slots();
        let bpp = self.bytes_per_pixel();
        let sb = self.sample_bytes;

        for (ci, &slot) in color_slots.iter().take(self.channels).enumerate() {
            let off = if self.planar {
                slot * width * sb + pixel_idx * sb
            } else {
                pixel_idx * bpp + slot * sb
            };
            if let Some(dst) = color_out.get_mut(ci) {
                *dst = self.decode_sample(row, off);
            }
        }
        for (ei, &slot) in extra_slots.iter().take(self.extra).enumerate() {
            let off = if self.planar {
                slot * width * sb + pixel_idx * sb
            } else {
                pixel_idx * bpp + slot * sb
            };
            if let Some(dst) = extra_out.get_mut(ei) {
                *dst = self.decode_sample(row, off);
            }
        }

        if self.premul && self.extra == 1 {
            let alpha = extra_out.first().copied().unwrap_or(1.0);
            if alpha > 0.0 {
                for v in color_out.iter_mut().take(self.channels) {
                    *v = (*v / alpha).clamp(0.0, 1.0);
                }
            } else {
                for v in color_out.iter_mut().take(self.channels) {
                    *v = 0.0;
                }
            }
        }
    }

    /// Pack normalized `[0..1]` color channels (and optionally copied extra channels) into pixel
    /// `pixel_idx` of a scanline, applying premultiplication if `self.premul && self.extra == 1`.
    pub(crate) fn pack_pixel(
        self,
        color_in: &[f64; MAX_CHANNELS],
        extra_in: &[f64; 8],
        copy_extra_count: usize,
        row: &mut [u8],
        pixel_idx: usize,
        width: usize,
    ) {
        let (color_slots, extra_slots) = self.channel_slots();
        let bpp = self.bytes_per_pixel();
        let sb = self.sample_bytes;

        let alpha = if self.premul && self.extra == 1 && copy_extra_count >= 1 {
            extra_in.first().copied().unwrap_or(1.0).clamp(0.0, 1.0)
        } else {
            1.0
        };

        for (ci, &slot) in color_slots.iter().take(self.channels).enumerate() {
            let off = if self.planar {
                slot * width * sb + pixel_idx * sb
            } else {
                pixel_idx * bpp + slot * sb
            };
            let mut v = color_in.get(ci).copied().unwrap_or(0.0);
            if self.premul && self.extra == 1 {
                v = (v * alpha).clamp(0.0, 1.0);
            }
            self.encode_sample(v, row, off);
        }

        let extras_to_write = copy_extra_count.min(self.extra);
        for (ei, &slot) in extra_slots.iter().take(extras_to_write).enumerate() {
            let off = if self.planar {
                slot * width * sb + pixel_idx * sb
            } else {
                pixel_idx * bpp + slot * sb
            };
            let v = extra_in.get(ei).copied().unwrap_or(1.0);
            self.encode_sample(v, row, off);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_pixel_orders_preserve_color_and_alpha() {
        const RGBA: u32 = (4 << 16) | (1 << 7) | (3 << 3) | 1;
        for (flags, pixel) in [
            (0, [10, 20, 30, 128]),
            (1 << 14, [128, 10, 20, 30]),
            (LCMS_DOSWAP_BIT, [128, 30, 20, 10]),
            (LCMS_DOSWAP_BIT | (1 << 14), [30, 20, 10, 128]),
        ] {
            let fmt = PixelFormat::from_raw(RGBA | flags);
            let mut color = [0.0; MAX_CHANNELS];
            let mut alpha = [0.0; 8];
            fmt.unpack_pixel(&pixel, 0, 1, &mut color, &mut alpha);
            for (actual, sample) in color.iter().zip([10, 20, 30]) {
                assert!((actual * 255.0 - f64::from(sample)).abs() < 1e-10);
            }
            assert!(alpha[0].mul_add(255.0, -128.0).abs() < 1e-10);
            let mut row = [255; 8];
            fmt.pack_pixel(&color, &alpha, 1, &mut row, 1, 2);
            assert_eq!(&row[..4], &[255; 4]);
            assert_eq!(&row[4..], &pixel);
        }
    }

    #[test]
    fn planar_premultiplied_pixels_handle_zero_and_partial_alpha() {
        const PLANAR_PREMUL_RGBA: u32 = (1 << 23) | (1 << 12) | (1 << 7) | (3 << 3) | 1;
        let format = PixelFormat::from_raw(PLANAR_PREMUL_RGBA);
        let row = [0, 128, 0, 64, 0, 32, 0, 128];
        let mut roundtrip = [255; 8];
        for (pixel, expected) in [[0.0; 3], [1.0, 0.5, 0.25]].into_iter().enumerate() {
            let mut color = [0.0; MAX_CHANNELS];
            let mut alpha = [0.0; 8];
            format.unpack_pixel(&row, pixel, 2, &mut color, &mut alpha);
            for (actual, sample) in color.iter().zip(expected) {
                assert!((actual - sample).abs() < 1e-10);
            }
            format.pack_pixel(&color, &alpha, 1, &mut roundtrip, pixel, 2);
        }
        assert_eq!(row, roundtrip);
    }

    #[test]
    fn grayscale_sample_encodings_use_the_declared_width_and_endianness() {
        const GRAY: u32 = (3 << 16) | (1 << 3);
        const FLOAT: u32 = 1 << 22;
        let cases: &[(u32, &[u8], f64)] = &[
            (2, &0x4000u16.to_ne_bytes(), 16384.0 / 65535.0),
            (
                2 | (1 << 11),
                &0x4000u16.swap_bytes().to_ne_bytes(),
                16384.0 / 65535.0,
            ),
            (
                4,
                &0x8000_0000u32.to_ne_bytes(),
                2_147_483_648.0 / 4_294_967_295.0,
            ),
            (FLOAT | 4, &0.25f32.to_ne_bytes(), 0.25),
            (FLOAT, &0.125f64.to_ne_bytes(), 0.125),
            (1 | (1 << 13), &[255], 0.0),
        ];
        for &(flags, bytes, expected) in cases {
            let format = PixelFormat::from_raw(GRAY | flags);
            let mut colors = [0.0; MAX_CHANNELS];
            let mut extras = [0.0; 8];
            assert_eq!(format.bytes_per_pixel(), bytes.len());
            format.unpack_pixel(bytes, 0, 1, &mut colors, &mut extras);
            assert!((colors[0] - expected).abs() < 1e-12);
            let mut output = vec![0; bytes.len()];
            format.pack_pixel(&colors, &extras, 0, &mut output, 0, 1);
            assert_eq!(output, bytes);
        }
    }

    #[test]
    fn colorspace_matching_and_no_extra_swapfirst_orders() {
        const CMYK_BASE: u32 = (6 << 16) | (4 << 3) | 1;
        for (code, sig) in [
            (0, CS_RGB),
            (3, CS_GRAY),
            (4, CS_RGB),
            (5, CS_CMY),
            (6, CS_CMYK),
            (7, CS_YCBCR),
            (8, CS_YXY),
            (9, CS_XYZ),
            (10, CS_LAB),
            (14, CS_LUV),
            (15, CS_HLS),
            (16, CS_HSV),
            (31, CS_RGB),
        ] {
            let fmt = PixelFormat::from_raw((code << 16) | (3 << 3) | 1);
            assert!(fmt.matches_icc_colorspace(sig));
        }

        // No-extra swapfirst modes: (false, true) => KCMY, (true, true) => [c0, c3, c2, c1].
        for flags in [1 << 14, LCMS_DOSWAP_BIT | (1 << 14)] {
            let fmt = PixelFormat::from_raw(CMYK_BASE | flags);
            let mut color = [0.0; MAX_CHANNELS];
            let mut extra = [0.0; 8];
            let pixel = [10u8, 20, 30, 40];
            fmt.unpack_pixel(&pixel, 0, 1, &mut color, &mut extra);
            let mut out = [0u8; 4];
            fmt.pack_pixel(&color, &extra, 0, &mut out, 0, 1);
            assert_eq!(out, pixel);
        }

        // Unsupported sample byte width fallback (e.g. 3 bytes, float 1 byte).
        for raw in [(3 << 3) | 3, (1 << 22) | (3 << 3) | 1] {
            let fmt = PixelFormat::from_raw(raw);
            let mut color = [0.0; MAX_CHANNELS];
            let mut extra = [0.0; 8];
            let mut buf = [0u8; 16];
            fmt.unpack_pixel(&buf, 0, 1, &mut color, &mut extra);
            fmt.pack_pixel(&color, &extra, 0, &mut buf, 0, 1);
        }
    }
}
