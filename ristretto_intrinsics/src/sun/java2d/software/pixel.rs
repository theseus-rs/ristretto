//! Raster pixel formats, ARGB premultiplication, channel codecs, and palette quantization.

#![forbid(unsafe_code)]

use super::surface::SurfaceDesc;

/// Supported raster pixel encodings.
#[derive(Clone, Debug)]
pub(crate) enum PixelFormat {
    IntArgb,
    IntArgbPre,
    IntRgb,
    IntBgr,
    Direct {
        r_mask: u32,
        g_mask: u32,
        b_mask: u32,
        a_mask: u32,
        r_shift: u32,
        g_shift: u32,
        b_shift: u32,
        a_shift: u32,
        premultiplied: bool,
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

impl PixelFormat {
    pub(super) fn direct(
        (r_mask, g_mask, b_mask, a_mask): (u32, u32, u32, u32),
        premultiplied: bool,
    ) -> Self {
        Self::Direct {
            r_mask,
            g_mask,
            b_mask,
            a_mask,
            r_shift: r_mask.trailing_zeros(),
            g_shift: g_mask.trailing_zeros(),
            b_shift: b_mask.trailing_zeros(),
            a_shift: a_mask.trailing_zeros(),
            premultiplied,
        }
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

// Round once when converting between a packed component and its ARGB representation.
// Non-overlapping masks bound the product of the color and alpha channel maxima.
fn scale_component(value: u32, numerator: u64, denominator: u64) -> u32 {
    let rounded = u64::from(value) * numerator + denominator / 2;
    u32::try_from(rounded.checked_div(denominator).unwrap_or(0)).unwrap_or(u32::MAX)
}

#[inline]
pub(super) fn decode_int_pixel(fmt: &PixelFormat, raw: u32) -> u32 {
    match *fmt {
        PixelFormat::IntArgbPre => unpremultiply_argb(raw),
        PixelFormat::IntRgb => 0xFF00_0000 | (raw & 0x00FF_FFFF),
        PixelFormat::IntBgr => {
            let b = (raw >> 16) & 0xFF;
            let g = (raw >> 8) & 0xFF;
            let r = raw & 0xFF;
            0xFF00_0000 | (r << 16) | (g << 8) | b
        }
        PixelFormat::Direct {
            r_mask,
            g_mask,
            b_mask,
            a_mask,
            r_shift,
            g_shift,
            b_shift,
            a_shift,
            premultiplied,
        } => {
            let (alpha, alpha_max) = if a_mask == 0 {
                (1, 1)
            } else {
                ((raw & a_mask) >> a_shift, a_mask >> a_shift)
            };
            let a = scale_component(alpha, 255, u64::from(alpha_max));
            let (numerator, denominator) = if premultiplied {
                (255 * u64::from(alpha_max), u64::from(alpha))
            } else {
                (255, 1)
            };
            let extract = |mask: u32, shift: u32| -> u32 {
                if mask == 0 {
                    return 0;
                }
                scale_component(
                    (raw & mask) >> shift,
                    numerator,
                    u64::from(mask >> shift) * denominator,
                )
                .min(255)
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
pub(super) fn encode_int_pixel(fmt: &PixelFormat, argb: u32) -> u32 {
    match *fmt {
        PixelFormat::IntArgbPre => premultiply_argb(argb),
        PixelFormat::IntRgb => argb & 0x00FF_FFFF,
        PixelFormat::IntBgr => {
            let r = (argb >> 16) & 0xFF;
            let g = (argb >> 8) & 0xFF;
            let b = argb & 0xFF;
            (b << 16) | (g << 8) | r
        }
        PixelFormat::Direct {
            r_mask,
            g_mask,
            b_mask,
            a_mask,
            r_shift,
            g_shift,
            b_shift,
            a_shift,
            premultiplied,
        } => {
            let alpha = argb >> 24;
            let color_alpha = if premultiplied { alpha } else { 255 };
            let pack = |value: u32, mask: u32, shift: u32, multiplier: u32| -> u32 {
                if mask == 0 {
                    return 0;
                }
                let scaled = scale_component(
                    value,
                    u64::from(multiplier) * u64::from(mask >> shift),
                    255 * 255,
                );
                (scaled << shift) & mask
            };
            pack(alpha, a_mask, a_shift, 255)
                | pack((argb >> 16) & 0xFF, r_mask, r_shift, color_alpha)
                | pack((argb >> 8) & 0xFF, g_mask, g_shift, color_alpha)
                | pack(argb & 0xFF, b_mask, b_shift, color_alpha)
        }
        _ => argb,
    }
}

#[inline]
pub(super) fn decode_short_pixel(fmt: &PixelFormat, raw: u16) -> u32 {
    let pixel = u32::from(raw);
    match fmt {
        PixelFormat::Direct { .. } => decode_int_pixel(fmt, pixel),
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
pub(super) fn encode_short_pixel(fmt: &PixelFormat, argb: u32) -> u16 {
    let a = (argb >> 24) & 0xFF;
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    match fmt {
        PixelFormat::Direct { .. } => u16::try_from(encode_int_pixel(fmt, argb)).unwrap_or(0),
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
pub(super) fn decode_byte_pixel(desc: &SurfaceDesc, data: &[i8], px: usize, py: usize) -> u32 {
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
pub(super) fn encode_byte_pixel(
    desc: &SurfaceDesc,
    data: &mut [i8],
    px: usize,
    py: usize,
    argb: u32,
) {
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
