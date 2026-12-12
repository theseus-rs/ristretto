//! Mono, antialiased, and subpixel LCD glyph list blitting for `Java2D` text rendering loops.

#![forbid(unsafe_code)]

use super::composite::Sg2dDrawContext;
use super::surface::SurfaceDesc;
use crate::sun::font::strikecache;
use ristretto_classloader::Value;
use ristretto_types::{Result, Thread};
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
