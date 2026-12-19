//! Mono, antialiased, and subpixel LCD glyph list blitting for `Java2D` text rendering loops.

#![forbid(unsafe_code)]

use super::composite::{CompositeOp, RULE_SRC_OVER, Sg2dDrawContext};
use super::surface::{LcdGammaLut, SurfaceDesc};
use crate::sun::font::strikecache;
use ristretto_classloader::Value;
use ristretto_types::{Rect, Result, Thread};
use std::sync::Arc;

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
        let images = obj.value("images").unwrap_or_else(|_| Value::null());
        let positions = obj.value("positions").unwrap_or_else(|_| Value::null());
        (len, gx, gy, use_pos, rgb_order, images, positions)
    };

    if len <= 0 || images_val.is_null() {
        return Ok(());
    }
    let images_ref = images_val.as_long_vec_ref()?;
    let images: &[i64] = &images_ref;
    let positions_ref = if use_positions && !positions_val.is_null() {
        Some(positions_val.as_float_vec_ref()?)
    } else {
        None
    };
    let positions: &[f32] = positions_ref.as_deref().unwrap_or(&[]);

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

    let custom_lut = (mode == GlyphDrawMode::Lcd && ctx.lcd_contrast != 140)
        .then(|| LcdGammaLut::new(ctx.lcd_contrast));
    let lcd_lut: &LcdGammaLut = custom_lut
        .as_ref()
        .unwrap_or_else(|| LcdGammaLut::default_lut());
    let fast_opaque_src_over = matches!(
        ctx.composite,
        CompositeOp::Alpha {
            rule: RULE_SRC_OVER,
            extra_alpha,
        } if (extra_alpha - 1.0).abs() < 1e-6 && (ctx.color_argb >> 24) == 0xFF
    );
    let simple_clip = ctx.clip.rects.is_none();

    let dst_max_x = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let dst_max_y = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let dirty_left = ctx.clip.lox.max(0);
    let dirty_top = ctx.clip.loy.max(0);
    let dirty_right = ctx.clip.hix.min(dst_max_x);
    let dirty_bottom = ctx.clip.hiy.min(dst_max_y);
    if dirty_left >= dirty_right || dirty_top >= dirty_bottom {
        return Ok(());
    }
    let dirty = Rect::new(
        dirty_left,
        dirty_top,
        (dirty_right - dirty_left).cast_unsigned(),
        (dirty_bottom - dirty_top).cast_unsigned(),
    );

    let mut pixel_scratch: Vec<u8> = Vec::with_capacity(512);
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        let surf_w = writer.width();
        let surf_h = writer.height();
        let min_x = ctx.clip.lox.max(0);
        let min_y = ctx.clip.loy.max(0);
        let max_x = ctx.clip.hix.min(surf_w);
        let max_y = ctx.clip.hiy.min(surf_h);
        if min_x >= max_x || min_y >= max_y {
            return;
        }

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

            if !strikecache::read_glyph_pixels_into(vm.as_ref(), &info, &mut pixel_scratch) {
                continue;
            }
            let gw_u = usize::from(info.width);
            let rb = usize::from(info.row_bytes);
            let col_start_u = usize::try_from(col_start).unwrap_or(0);
            let col_end_u = usize::try_from(col_end).unwrap_or(0);
            let span_cols = col_end_u.saturating_sub(col_start_u);

            for row_i in row_start..row_end {
                let dy = gy + row_i;
                let row = usize::try_from(row_i).unwrap_or(0);
                let row_off = row * rb;
                if simple_clip {
                    match mode {
                        GlyphDrawMode::Lcd if rb >= gw_u * 3 => {
                            let start_idx = row_off + col_start_u * 3;
                            if let Some(rgb_slice) =
                                pixel_scratch.get(start_idx..start_idx + span_cols * 3)
                            {
                                writer.blend_glyph_lcd_row(
                                    gx + col_start,
                                    dy,
                                    rgb_slice,
                                    lcd_rgb_order,
                                    ctx.color_argb,
                                    lcd_lut,
                                );
                                continue;
                            }
                        }
                        GlyphDrawMode::Antialiased | GlyphDrawMode::Lcd if fast_opaque_src_over => {
                            let start_idx = row_off + col_start_u;
                            if let Some(cov_slice) =
                                pixel_scratch.get(start_idx..start_idx + span_cols)
                            {
                                writer.blend_glyph_aa_row_opaque_src_over(
                                    gx + col_start,
                                    dy,
                                    cov_slice,
                                    ctx.color_argb,
                                );
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
                for col_i in col_start..col_end {
                    let dx = gx + col_i;
                    if !simple_clip && !ctx.clip.contains(dx, dy) {
                        continue;
                    }
                    let col = usize::try_from(col_i).unwrap_or(0);
                    match mode {
                        GlyphDrawMode::Lcd if rb >= gw_u * 3 => {
                            let idx = row_off + col * 3;
                            let c0 = pixel_scratch.get(idx).copied().unwrap_or(0);
                            let c1 = pixel_scratch.get(idx + 1).copied().unwrap_or(0);
                            let c2 = pixel_scratch.get(idx + 2).copied().unwrap_or(0);
                            let coverage = if lcd_rgb_order {
                                [c0, c1, c2]
                            } else {
                                [c2, c1, c0]
                            };
                            writer.blend_pixel_lcd(dx, dy, ctx.color_argb, coverage, lcd_lut);
                        }
                        GlyphDrawMode::Mono => {
                            let cov = if rb >= gw_u {
                                if pixel_scratch.get(row_off + col).copied().unwrap_or(0) != 0 {
                                    255u8
                                } else {
                                    0u8
                                }
                            } else {
                                // 1-bit MSB-first packed bitmap fallback.
                                let byte =
                                    pixel_scratch.get(row_off + col / 8).copied().unwrap_or(0);
                                if (byte & (0x80 >> (col % 8))) != 0 {
                                    255u8
                                } else {
                                    0u8
                                }
                            };
                            if cov != 0 {
                                if fast_opaque_src_over {
                                    writer.write_argb(dx, dy, ctx.color_argb);
                                } else {
                                    writer.blend_pixel(dx, dy, ctx.color_argb, ctx.composite, cov);
                                }
                            }
                        }
                        GlyphDrawMode::Antialiased | GlyphDrawMode::Lcd => {
                            let cov = pixel_scratch.get(row_off + col).copied().unwrap_or(0);
                            if cov != 0 {
                                if fast_opaque_src_over {
                                    writer.blend_glyph_opaque_src_over(dx, dy, ctx.color_argb, cov);
                                } else {
                                    writer.blend_pixel(dx, dy, ctx.color_argb, ctx.composite, cov);
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}
