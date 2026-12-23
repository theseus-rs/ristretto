//! Fast-path scanline `SRC_OVER` blending helpers for integer and ARGB raster rows.

use super::super::composite::src_over_argb_cov;

/// Branchless SIMD-friendly solid-color `SRC_OVER` blend over a `u32` ARGB row.
#[inline]
pub(super) fn blend_solid_src_over_argb_row(row: &mut [u32], eff_src_argb: u32) {
    let sa = eff_src_argb >> 24;
    if sa == 0 {
        return;
    }
    if sa == 255 {
        row.fill(eff_src_argb);
        return;
    }
    let inv = 255 - sa;
    let red_term = ((eff_src_argb >> 16) & 0xFF)
        .wrapping_mul(sa)
        .wrapping_add(128);
    let green_term = ((eff_src_argb >> 8) & 0xFF)
        .wrapping_mul(sa)
        .wrapping_add(128);
    let blue_term = (eff_src_argb & 0xFF).wrapping_mul(sa).wrapping_add(128);
    if row.iter().fold(0xFF00_0000u32, |acc, &p| acc & p) == 0xFF00_0000 {
        for d in row {
            let cur = *d;
            let tr = red_term.wrapping_add(((cur >> 16) & 0xFF).wrapping_mul(inv));
            let tg = green_term.wrapping_add(((cur >> 8) & 0xFF).wrapping_mul(inv));
            let tb = blue_term.wrapping_add((cur & 0xFF).wrapping_mul(inv));
            let nr = tr.wrapping_add(tr >> 8) >> 8;
            let ng = tg.wrapping_add(tg >> 8) >> 8;
            let nb = tb.wrapping_add(tb >> 8) >> 8;
            *d = 0xFF00_0000 | (nr << 16) | (ng << 8) | nb;
        }
        return;
    }
    for d in row {
        let cur = *d;
        if (cur >> 24) == 255 {
            let tr = red_term.wrapping_add(((cur >> 16) & 0xFF).wrapping_mul(inv));
            let tg = green_term.wrapping_add(((cur >> 8) & 0xFF).wrapping_mul(inv));
            let tb = blue_term.wrapping_add((cur & 0xFF).wrapping_mul(inv));
            let nr = tr.wrapping_add(tr >> 8) >> 8;
            let ng = tg.wrapping_add(tg >> 8) >> 8;
            let nb = tb.wrapping_add(tb >> 8) >> 8;
            *d = 0xFF00_0000 | (nr << 16) | (ng << 8) | nb;
        } else {
            *d = src_over_argb_cov(eff_src_argb, cur, 255);
        }
    }
}

/// Branchless SIMD-friendly solid-color `SRC_OVER` blend over an `i32` (`IntArgb`/`IntRgb`) row.
#[inline]
pub(super) fn blend_solid_src_over_int_row(dst_is_argb: bool, row: &mut [i32], eff_src_argb: u32) {
    let sa = eff_src_argb >> 24;
    if sa == 0 {
        return;
    }
    if sa == 255 {
        let fill = if dst_is_argb {
            eff_src_argb.cast_signed()
        } else {
            (eff_src_argb & 0x00FF_FFFF).cast_signed()
        };
        row.fill(fill);
        return;
    }
    let inv = 255 - sa;
    let red_term = ((eff_src_argb >> 16) & 0xFF)
        .wrapping_mul(sa)
        .wrapping_add(128);
    let green_term = ((eff_src_argb >> 8) & 0xFF)
        .wrapping_mul(sa)
        .wrapping_add(128);
    let blue_term = (eff_src_argb & 0xFF).wrapping_mul(sa).wrapping_add(128);
    if !dst_is_argb {
        for d in row {
            let cur = d.cast_unsigned();
            let tr = red_term.wrapping_add(((cur >> 16) & 0xFF).wrapping_mul(inv));
            let tg = green_term.wrapping_add(((cur >> 8) & 0xFF).wrapping_mul(inv));
            let tb = blue_term.wrapping_add((cur & 0xFF).wrapping_mul(inv));
            let nr = tr.wrapping_add(tr >> 8) >> 8;
            let ng = tg.wrapping_add(tg >> 8) >> 8;
            let nb = tb.wrapping_add(tb >> 8) >> 8;
            *d = ((nr << 16) | (ng << 8) | nb).cast_signed();
        }
        return;
    }
    if row
        .iter()
        .fold(0xFF00_0000u32, |acc, &p| acc & p.cast_unsigned())
        == 0xFF00_0000
    {
        for d in row {
            let cur = d.cast_unsigned();
            let tr = red_term.wrapping_add(((cur >> 16) & 0xFF).wrapping_mul(inv));
            let tg = green_term.wrapping_add(((cur >> 8) & 0xFF).wrapping_mul(inv));
            let tb = blue_term.wrapping_add((cur & 0xFF).wrapping_mul(inv));
            let nr = tr.wrapping_add(tr >> 8) >> 8;
            let ng = tg.wrapping_add(tg >> 8) >> 8;
            let nb = tb.wrapping_add(tb >> 8) >> 8;
            *d = (0xFF00_0000 | (nr << 16) | (ng << 8) | nb).cast_signed();
        }
        return;
    }
    for d in row {
        let cur = d.cast_unsigned();
        if (cur >> 24) == 255 {
            let tr = red_term.wrapping_add(((cur >> 16) & 0xFF).wrapping_mul(inv));
            let tg = green_term.wrapping_add(((cur >> 8) & 0xFF).wrapping_mul(inv));
            let tb = blue_term.wrapping_add((cur & 0xFF).wrapping_mul(inv));
            let nr = tr.wrapping_add(tr >> 8) >> 8;
            let ng = tg.wrapping_add(tg >> 8) >> 8;
            let nb = tb.wrapping_add(tb >> 8) >> 8;
            *d = (0xFF00_0000 | (nr << 16) | (ng << 8) | nb).cast_signed();
        } else {
            *d = src_over_argb_cov(eff_src_argb, cur, 255).cast_signed();
        }
    }
}

pub(super) fn blend_int_from_int_src_over(dst_is_argb: bool, dst: &mut [i32], src: &[i32]) {
    // Fast solid-color translucent row path (e.g. AlphaPaintPipe / ColorPaintContext 32x32 tiles).
    if let Some(&first) = src.first()
        && src.iter().all(|&p| p == first)
    {
        blend_solid_src_over_int_row(dst_is_argb, dst, first.cast_unsigned());
        return;
    }
    if dst_is_argb {
        for (d, &s_raw) in dst.iter_mut().zip(src.iter()) {
            let s = s_raw.cast_unsigned();
            let sa = s >> 24;
            if sa == 255 {
                *d = s_raw;
            } else if sa != 0 {
                *d = src_over_argb_cov(s, d.cast_unsigned(), 255).cast_signed();
            }
        }
    } else {
        for (d, &s_raw) in dst.iter_mut().zip(src.iter()) {
            let s = s_raw.cast_unsigned();
            let sa = s >> 24;
            if sa == 255 {
                *d = (s & 0x00FF_FFFF).cast_signed();
            } else if sa != 0 {
                let bg = 0xFF00_0000 | (d.cast_unsigned() & 0x00FF_FFFF);
                *d = (src_over_argb_cov(s, bg, 255) & 0x00FF_FFFF).cast_signed();
            }
        }
    }
}

pub(super) fn blend_int_mask_blit_from_int_src_over(
    dst_is_argb: bool,
    src_is_argb: bool,
    dst: &mut [i32],
    src: &[i32],
    mask: &[i8],
) {
    if dst_is_argb {
        for ((d, &s_raw), &m) in dst.iter_mut().zip(src.iter()).zip(mask.iter()) {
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
                *d = s.cast_signed();
            } else {
                *d = src_over_argb_cov(s, d.cast_unsigned(), cov).cast_signed();
            }
        }
    } else {
        for ((d, &s_raw), &m) in dst.iter_mut().zip(src.iter()).zip(mask.iter()) {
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
                *d = (s & 0x00FF_FFFF).cast_signed();
            } else {
                let bg = 0xFF00_0000 | (d.cast_unsigned() & 0x00FF_FFFF);
                *d = (src_over_argb_cov(s, bg, cov) & 0x00FF_FFFF).cast_signed();
            }
        }
    }
}

pub(super) fn blend_int_scanline_src_over(is_argb: bool, dst: &mut [i32], src: &[u32]) {
    if is_argb {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            let sa = s >> 24;
            if sa == 255 {
                *d = s.cast_signed();
            } else if sa != 0 {
                *d = src_over_argb_cov(s, d.cast_unsigned(), 255).cast_signed();
            }
        }
    } else {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            let sa = s >> 24;
            if sa == 255 {
                *d = (s & 0x00FF_FFFF).cast_signed();
            } else if sa != 0 {
                let bg = 0xFF00_0000 | (d.cast_unsigned() & 0x00FF_FFFF);
                *d = (src_over_argb_cov(s, bg, 255) & 0x00FF_FFFF).cast_signed();
            }
        }
    }
}

pub(super) fn blend_int_mask_fill_src_over(
    is_argb: bool,
    dst: &mut [i32],
    mask: &[i8],
    src_argb: u32,
) {
    let opaque_src = (src_argb >> 24) == 0xFF;
    if is_argb {
        let solid_signed = src_argb.cast_signed();
        for (d, &m) in dst.iter_mut().zip(mask.iter()) {
            let cov = m.cast_unsigned();
            if cov == 255 && opaque_src {
                *d = solid_signed;
            } else if cov != 0 {
                *d = src_over_argb_cov(src_argb, d.cast_unsigned(), cov).cast_signed();
            }
        }
    } else {
        let solid_rgb = (src_argb & 0x00FF_FFFF).cast_signed();
        for (d, &m) in dst.iter_mut().zip(mask.iter()) {
            let cov = m.cast_unsigned();
            if cov == 255 && opaque_src {
                *d = solid_rgb;
            } else if cov != 0 {
                let bg = 0xFF00_0000 | (d.cast_unsigned() & 0x00FF_FFFF);
                *d = (src_over_argb_cov(src_argb, bg, cov) & 0x00FF_FFFF).cast_signed();
            }
        }
    }
}

pub(super) fn blend_int_mask_blit_src_over(
    is_argb: bool,
    dst: &mut [i32],
    src: &[u32],
    mask: &[i8],
) {
    if is_argb {
        for ((d, &s), &m) in dst.iter_mut().zip(src.iter()).zip(mask.iter()) {
            let cov = m.cast_unsigned();
            if cov == 255 && (s >> 24) == 0xFF {
                *d = s.cast_signed();
            } else if cov != 0 {
                *d = src_over_argb_cov(s, d.cast_unsigned(), cov).cast_signed();
            }
        }
    } else {
        for ((d, &s), &m) in dst.iter_mut().zip(src.iter()).zip(mask.iter()) {
            let cov = m.cast_unsigned();
            if cov == 255 && (s >> 24) == 0xFF {
                *d = (s & 0x00FF_FFFF).cast_signed();
            } else if cov != 0 {
                let bg = 0xFF00_0000 | (d.cast_unsigned() & 0x00FF_FFFF);
                *d = (src_over_argb_cov(s, bg, cov) & 0x00FF_FFFF).cast_signed();
            }
        }
    }
}
