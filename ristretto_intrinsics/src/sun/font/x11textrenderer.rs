use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::font::strikecache;
use crate::sun::java2d::software::{ClipRegion, LcdGammaLut};
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[expect(clippy::too_many_lines)]
fn do_draw_glyph_list_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gl = parameters.pop()?;
    let clip = parameters.pop()?;
    let xgc = parameters.pop_long()?;
    let dst_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();

    if gl.is_null() {
        return Ok(None);
    }

    let vm = thread.vm()?;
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
        return Ok(None);
    }

    let images: Vec<i64> = images_val.as_long_vec_ref()?.to_vec();
    let positions: Vec<f32> = if use_positions && !positions_val.is_null() {
        positions_val.as_float_vec_ref()?.to_vec()
    } else {
        Vec::new()
    };
    let count = usize::try_from(len).unwrap_or(0).min(images.len());

    let Some(state) = (dst_data != 0)
        .then(|| AwtDisplayState::try_for_vm(vm.as_ref()))
        .flatten()
    else {
        // Headless fallback: validate glyph image pointers in StrikeCache.
        for &ptr in images.iter().take(count) {
            let _ = strikecache::read_glyph_info(vm.as_ref(), ptr);
        }
        return Ok(None);
    };

    let clip_region = ClipRegion::from_region_value(&clip)?;
    if clip_region.is_empty() {
        return Ok(None);
    }
    let simple_clip = clip_region.rects.is_none();

    let (fg_argb, xor_pixel) = state
        .gcs
        .read()
        .get(&xgc)
        .map_or((0xFF00_0000u32, None), |gc| {
            (
                gc.foreground | 0xFF00_0000,
                gc.xor_mode.then_some(gc.xor_pixel),
            )
        });
    let sr = (fg_argb >> 16) & 0xFF;
    let sg = (fg_argb >> 8) & 0xFF;
    let sb = fg_argb & 0xFF;
    let lcd_lut = LcdGammaLut::default_lut();

    let mut cx = origin_x + 0.5;
    let mut cy = origin_y + 0.5;
    let mut pixel_scratch: Vec<u8> = Vec::with_capacity(512);
    let dirty = (clip_region.hix < 1_000_000 && clip_region.hiy < 1_000_000).then(|| {
        let bx0 = clip_region.lox.max(0);
        let by0 = clip_region.loy.max(0);
        let bw = clip_region.hix.saturating_sub(bx0).max(0).cast_unsigned();
        let bh = clip_region.hiy.saturating_sub(by0).max(0).cast_unsigned();
        Rect::new(bx0, by0, bw, bh)
    });
    let _ =
        state.with_surface_pixels_mut_rect(vm.as_ref(), dst_data, dirty, |dst, dw, dh, ox, oy| {
            let surface_width = dw.cast_signed();
            let surface_height = dh.cast_signed();
            let stride = dw as usize;
            let min_x = clip_region.lox.max(-ox);
            let min_y = clip_region.loy.max(-oy);
            let max_x = clip_region.hix.min(surface_width - ox);
            let max_y = clip_region.hiy.min(surface_height - oy);
            if min_x >= max_x || min_y >= max_y {
                return;
            }
            for (i, &ptr) in images.iter().take(count).enumerate() {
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
                let glyph_w = i32::from(info.width);
                let glyph_h = i32::from(info.height);
                let row_start = (min_y - gy).max(0);
                let row_end = (max_y - gy).min(glyph_h);
                let col_start = (min_x - gx).max(0);
                let col_end = (max_x - gx).min(glyph_w);
                if row_start >= row_end || col_start >= col_end {
                    continue;
                }
                if !strikecache::read_glyph_pixels_into(vm.as_ref(), &info, &mut pixel_scratch) {
                    continue;
                }
                let gw = usize::from(info.width);
                let rb = usize::from(info.row_bytes);
                let is_lcd = rb >= gw * 3;
                for row_i in row_start..row_end {
                    let ly = gy + row_i;
                    let dy = oy + ly;
                    let row = usize::try_from(row_i).unwrap_or(0);
                    let row_off = row * rb;
                    let dst_row = usize::try_from(dy).unwrap_or(0) * stride;
                    for col_i in col_start..col_end {
                        let lx = gx + col_i;
                        if !simple_clip && !clip_region.contains(lx, ly) {
                            continue;
                        }
                        let dx = ox + lx;
                        let col = usize::try_from(col_i).unwrap_or(0);
                        let idx = dst_row + usize::try_from(dx).unwrap_or(0);
                        let Some(slot) = dst.get_mut(idx) else {
                            continue;
                        };
                        if is_lcd {
                            let off = row_off + col * 3;
                            let c0 = pixel_scratch.get(off).copied().unwrap_or(0);
                            let c1 = pixel_scratch.get(off + 1).copied().unwrap_or(0);
                            let c2 = pixel_scratch.get(off + 2).copied().unwrap_or(0);
                            if c0 == 0 && c1 == 0 && c2 == 0 {
                                continue;
                            }
                            let (ar, ag, ab) = if lcd_rgb_order {
                                (c0, c1, c2)
                            } else {
                                (c2, c1, c0)
                            };
                            if let Some(xor) = xor_pixel {
                                if ar.max(ag).max(ab) >= 128 {
                                    *slot = (*slot ^ (fg_argb ^ xor)) | 0xFF00_0000;
                                }
                            } else {
                                let dr = (*slot >> 16) & 0xFF;
                                let dg = (*slot >> 8) & 0xFF;
                                let db = *slot & 0xFF;
                                let rr = lcd_lut.blend_channel(dr, sr, ar);
                                let rg = lcd_lut.blend_channel(dg, sg, ag);
                                let rb_c = lcd_lut.blend_channel(db, sb, ab);
                                *slot = 0xFF00_0000 | (rr << 16) | (rg << 8) | rb_c;
                            }
                        } else {
                            let cov = if rb >= gw {
                                pixel_scratch.get(row_off + col).copied().unwrap_or(0)
                            } else {
                                let byte =
                                    pixel_scratch.get(row_off + col / 8).copied().unwrap_or(0);
                                if (byte & (0x80 >> (col % 8))) != 0 {
                                    255
                                } else {
                                    0
                                }
                            };
                            if cov == 0 {
                                continue;
                            }
                            if let Some(xor) = xor_pixel {
                                if cov >= 128 {
                                    *slot = (*slot ^ (fg_argb ^ xor)) | 0xFF00_0000;
                                }
                            } else if cov == 255 {
                                *slot = fg_argb;
                            } else {
                                let a = u32::from(cov);
                                let inv = 255 - a;
                                let dr = (*slot >> 16) & 0xFF;
                                let dg = (*slot >> 8) & 0xFF;
                                let db = *slot & 0xFF;
                                let rr = (sr * a + dr * inv + 127) / 255;
                                let rg = (sg * a + dg * inv + 127) / 255;
                                let rb_c = (sb * a + db * inv + 127) / 255;
                                *slot = 0xFF00_0000 | (rr << 16) | (rg << 8) | rb_c;
                            }
                        }
                    }
                }
            }
        });
    Ok(None)
}

#[intrinsic_method(
    "sun/font/X11TextRenderer.doDrawGlyphList(JJLsun/java2d/pipe/Region;Lsun/font/GlyphList;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn do_draw_glyph_list<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    do_draw_glyph_list_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/X11TextRenderer.doDrawGlyphList(JJLsun/java2d/pipe/Region;Lsun/font/GlyphList;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn do_draw_glyph_list_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    do_draw_glyph_list_impl(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::VM;

    #[tokio::test]
    async fn test_do_draw_glyph_list() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = do_draw_glyph_list(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_do_draw_glyph_list_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = do_draw_glyph_list_linux_ge_v11(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    async fn make_glyph_list(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<ristretto_vm::Thread>,
        images: Vec<i64>,
        positions: Option<Vec<f32>>,
        lcd_rgb_order: bool,
    ) -> Result<Value> {
        use ristretto_classloader::{Object, Reference};

        let gl_cls = thread.class("sun/font/GlyphList").await?;
        let mut gl = Object::new(gl_cls)?;
        let len = i32::try_from(images.len())?;
        let _ = gl.set_value("len", Value::Int(len));
        let _ = gl.set_value("x", Value::Float(2.0));
        let _ = gl.set_value("y", Value::Float(2.0));
        let _ = gl.set_value("usePositions", Value::from(positions.is_some()));
        let _ = gl.set_value("lcdRGBOrder", Value::from(lcd_rgb_order));
        let img_val = Value::new_object(vm.garbage_collector(), Reference::from(images));
        let _ = gl.set_value("images", img_val);
        if let Some(pos) = positions {
            let pos_val = Value::new_object(vm.garbage_collector(), Reference::from(pos));
            let _ = gl.set_value("positions", pos_val);
        }
        Ok(Value::from_object(vm.garbage_collector(), gl))
    }

    async fn make_region(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<ristretto_vm::Thread>,
        bounds: [i32; 4],
        bands: Option<Vec<i32>>,
    ) -> Result<Value> {
        use ristretto_classloader::{Object, Reference};

        let [lox, loy, hix, hiy] = bounds;
        let reg_cls = thread.class("sun/java2d/pipe/Region").await?;
        let mut reg = Object::new(reg_cls)?;
        let _ = reg.set_value("lox", Value::Int(lox));
        let _ = reg.set_value("loy", Value::Int(loy));
        let _ = reg.set_value("hix", Value::Int(hix));
        let _ = reg.set_value("hiy", Value::Int(hiy));
        if let Some(b) = bands {
            let b_val = Value::new_object(vm.garbage_collector(), Reference::from(b));
            let _ = reg.set_value("bands", b_val);
        }
        Ok(Value::from_object(vm.garbage_collector(), reg))
    }

    #[tokio::test]
    async fn test_do_draw_glyph_list_gray_mono_and_clip_paths() -> Result<()> {
        use crate::sun::awt::display_state::X11GcState;

        let (vm, thread) = crate::test::thread().await?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let pixmap = state.create_pixmap(32, 32, 32);
        let surface = state.register_surface_for_drawable(pixmap);
        let xgc = 77i64;
        state.gcs.write().insert(
            xgc,
            X11GcState {
                drawable: pixmap,
                foreground: 0x00FF_4020,
                ..X11GcState::default()
            },
        );

        let gray_ptr = strikecache::write_glyph_info(
            vm.as_ref(),
            4.0,
            0.0,
            4,
            2,
            4,
            0.0,
            0.0,
            &[0, 128, 255, 64, 255, 0, 192, 32],
        )?;
        let mono_ptr = strikecache::write_glyph_info(
            vm.as_ref(),
            8.0,
            0.0,
            8,
            2,
            1,
            0.0,
            0.0,
            &[0b1010_0101, 0b0101_1010],
        )?;
        let empty_ptr =
            strikecache::write_glyph_info(vm.as_ref(), 4.0, 0.0, 0, 0, 0, 0.0, 0.0, &[])?;
        let oob_ptr =
            strikecache::write_glyph_info(vm.as_ref(), 4.0, 0.0, 2, 2, 2, 100.0, 100.0, &[255; 4])?;

        let empty_gl = make_glyph_list(&vm, &thread, Vec::new(), None, true).await?;
        do_draw_glyph_list_impl(
            &thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(xgc),
                Value::Object(None),
                empty_gl,
            ]),
        )?;
        let gl = make_glyph_list(
            &vm,
            &thread,
            vec![0, empty_ptr, gray_ptr, mono_ptr, oob_ptr],
            None,
            true,
        )
        .await?;
        do_draw_glyph_list_impl(
            &thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(xgc),
                Value::Object(None),
                gl.clone(),
            ]),
        )?;

        let empty_reg = make_region(&vm, &thread, [10, 10, 5, 5], None).await?;
        do_draw_glyph_list_impl(
            &thread,
            Parameters::new(vec![
                Value::Long(surface),
                Value::Long(xgc),
                empty_reg,
                gl.clone(),
            ]),
        )?;

        let band_reg =
            make_region(&vm, &thread, [0, 0, 32, 32], Some(vec![0, 32, 1, 2, 24])).await?;
        do_draw_glyph_list_impl(
            &thread,
            Parameters::new(vec![Value::Long(surface), Value::Long(xgc), band_reg, gl]),
        )?;

        for ptr in [gray_ptr, mono_ptr, empty_ptr, oob_ptr] {
            vm.native_memory().free(ptr);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_do_draw_glyph_list_xor_and_positions() -> Result<()> {
        use crate::sun::awt::display_state::X11GcState;

        let (vm, thread) = crate::test::thread().await?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let pixmap = state.create_pixmap(32, 32, 32);
        let surface = state.register_surface_for_drawable(pixmap);
        let xgc = 78i64;
        state.gcs.write().insert(
            xgc,
            X11GcState {
                drawable: pixmap,
                foreground: 0x00FF_00FF,
                xor_mode: true,
                xor_pixel: 0x0011_2233,
                ..X11GcState::default()
            },
        );

        let gray_ptr = strikecache::write_glyph_info(
            vm.as_ref(),
            4.0,
            0.0,
            4,
            2,
            4,
            0.0,
            0.0,
            &[0, 128, 255, 64, 255, 0, 192, 32],
        )?;
        let mono_ptr = strikecache::write_glyph_info(
            vm.as_ref(),
            8.0,
            0.0,
            8,
            2,
            1,
            0.0,
            0.0,
            &[0b1010_0101, 0b0101_1010],
        )?;
        let pos_gl = make_glyph_list(
            &vm,
            &thread,
            vec![gray_ptr, mono_ptr],
            Some(vec![1.0, 1.0, 6.0, 1.0]),
            true,
        )
        .await?;
        do_draw_glyph_list_impl(
            &thread,
            Parameters::new(vec![
                Value::Long(surface),
                Value::Long(xgc),
                Value::Object(None),
                pos_gl,
            ]),
        )?;
        vm.native_memory().free(gray_ptr);
        vm.native_memory().free(mono_ptr);
        Ok(())
    }

    #[tokio::test]
    async fn test_do_draw_glyph_list_lcd_rgb_bgr_and_xor() -> Result<()> {
        use crate::sun::awt::display_state::X11GcState;

        let (vm, thread) = crate::test::thread().await?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let pixmap = state.create_pixmap(24, 24, 32);
        let surface = state.register_surface_for_drawable(pixmap);
        let xgc = 88i64;
        let lcd_ptr = strikecache::write_glyph_info(
            vm.as_ref(),
            4.0,
            0.0,
            2,
            2,
            6,
            0.0,
            0.0,
            &[0, 0, 0, 200, 128, 64, 255, 255, 255, 10, 20, 30],
        )?;

        for (xor_mode, rgb_order) in [(false, true), (false, false), (true, true)] {
            state.gcs.write().insert(
                xgc,
                X11GcState {
                    drawable: pixmap,
                    foreground: 0x0022_88EE,
                    xor_mode,
                    xor_pixel: 0x0055_5555,
                    ..X11GcState::default()
                },
            );
            let gl = make_glyph_list(&vm, &thread, vec![lcd_ptr], Some(vec![2.0, 2.0]), rgb_order)
                .await?;
            do_draw_glyph_list_impl(
                &thread,
                Parameters::new(vec![
                    Value::Long(surface),
                    Value::Long(xgc),
                    Value::Object(None),
                    gl,
                ]),
            )?;
        }

        vm.native_memory().free(lcd_ptr);
        Ok(())
    }
}
