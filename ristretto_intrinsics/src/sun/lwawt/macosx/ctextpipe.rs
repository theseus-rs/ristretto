use crate::sun::font::engine::{FontEngine, ScalerContext, rasterize_to_glyph_info_ptr};
use crate::sun::font::strikecache;
use crate::sun::java2d::crenderer::extract_quartz_state;
use crate::sun::java2d::software::SurfaceDesc;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[expect(clippy::cast_possible_truncation)]
fn blit_glyph_codes<V: VM + ?Sized>(
    vm: &V,
    s_data: &Value,
    ctx: &ScalerContext,
    glyph_codes: &[i32],
    positions: Option<&[f32]>,
    origin_x: f64,
    origin_y: f64,
) -> Result<()> {
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm, s_data)? else {
        return Ok(());
    };
    let q = extract_quartz_state(vm, s_data)?;
    if q.clip.is_empty() {
        return Ok(());
    }
    let (base_x, base_y) = q.transform_point(origin_x, origin_y);
    let mut cx = base_x + 0.5;
    let mut cy = base_y + 0.5;

    let mut glyph_ptrs = Vec::with_capacity(glyph_codes.len());
    for &gid in glyph_codes {
        let ptr = rasterize_to_glyph_info_ptr(vm, ctx, gid, (0.0, 0.0))?;
        glyph_ptrs.push(ptr);
    }

    dst_desc.with_writer(|writer| {
        for (i, &ptr) in glyph_ptrs.iter().enumerate() {
            let Some(info) = strikecache::read_glyph_info(vm, ptr) else {
                continue;
            };
            let (gx, gy) = if let Some(pos) = positions
                && let (Some(&px), Some(&py)) = (pos.get(i * 2), pos.get(i * 2 + 1))
            {
                (
                    (base_x + f64::from(px) + f64::from(info.top_left_x) + 0.5).floor() as i32,
                    (base_y + f64::from(py) + f64::from(info.top_left_y) + 0.5).floor() as i32,
                )
            } else {
                let p = (
                    (cx + f64::from(info.top_left_x)).floor() as i32,
                    (cy + f64::from(info.top_left_y)).floor() as i32,
                );
                cx += f64::from(info.advance_x);
                cy += f64::from(info.advance_y);
                p
            };
            let Some(pixels) = strikecache::read_glyph_pixels(vm, &info) else {
                continue;
            };
            let gw = usize::from(info.width);
            let gh = usize::from(info.height);
            let rb = usize::from(info.row_bytes);
            for row in 0..gh {
                let dy = gy.saturating_add(i32::try_from(row).unwrap_or(0));
                if dy < 0 || dy >= writer.height() {
                    continue;
                }
                let row_off = row * rb;
                for col in 0..gw {
                    let dx = gx.saturating_add(i32::try_from(col).unwrap_or(0));
                    if dx < 0 || dx >= writer.width() || !q.clip.contains(dx, dy) {
                        continue;
                    }
                    let cov = if rb >= gw {
                        pixels.get(row_off + col).copied().unwrap_or(0)
                    } else {
                        let byte = pixels.get(row_off + col / 8).copied().unwrap_or(0);
                        if (byte & (0x80 >> (col % 8))) != 0 {
                            255
                        } else {
                            0
                        }
                    };
                    if cov != 0 {
                        writer.blend_pixel(dx, dy, q.color_argb, q.composite, cov);
                    }
                }
            }
        }
    })
}

fn draw_codepoints<V: VM + ?Sized>(
    vm: &V,
    s_data: &Value,
    awt_strike_ptr: i64,
    codepoints: &[u32],
    x: f64,
    y: f64,
) -> Result<()> {
    if s_data.is_null() || codepoints.is_empty() {
        return Ok(());
    }
    let engine = FontEngine::for_vm(vm)?;
    let Some(ctx) = engine.get_context(awt_strike_ptr) else {
        return Ok(());
    };
    let gids: Vec<i32> = codepoints
        .iter()
        .map(|&cp| i32::from(ctx.face.map_char(cp)))
        .collect();
    blit_glyph_codes(vm, s_data, &ctx, &gids, None, x, y)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTextPipe.doDrawGlyphs(Lsun/java2d/SurfaceData;JLjava/awt/font/GlyphVector;FF)V",
    Any
)]
pub fn do_draw_glyphs<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = f64::from(parameters.pop_float()?);
    let x = f64::from(parameters.pop_float()?);
    let g_vector = parameters.pop()?;
    let awt_strike_ptr = parameters.pop_long()?;
    let jsurfacedata = parameters.pop()?;
    let _this = parameters.pop().ok();

    if jsurfacedata.is_null() || g_vector.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(ctx) = engine.get_context(awt_strike_ptr) else {
        return Ok(None);
    };
    let (glyphs_val, positions_val) = {
        let obj = g_vector.as_object_ref()?;
        let g = obj.value("glyphs").unwrap_or(Value::Object(None));
        let p = obj.value("positions").unwrap_or(Value::Object(None));
        (g, p)
    };
    if glyphs_val.is_null() {
        return Ok(None);
    }
    let glyphs = glyphs_val.as_int_vec_ref()?.to_vec();
    let positions = if positions_val.is_null() {
        None
    } else {
        positions_val.as_float_vec_ref().ok().map(|v| v.to_vec())
    };
    blit_glyph_codes(
        vm.as_ref(),
        &jsurfacedata,
        &ctx,
        &glyphs,
        positions.as_deref(),
        x,
        y,
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTextPipe.doDrawString(Lsun/java2d/SurfaceData;JLjava/lang/String;DD)V",
    Any
)]
pub fn do_draw_string<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let str_val = parameters.pop()?;
    let awt_strike_ptr = parameters.pop_long()?;
    let jsurfacedata = parameters.pop()?;
    let _this = parameters.pop().ok();

    if jsurfacedata.is_null() || str_val.is_null() {
        return Ok(None);
    }
    let text = str_val.as_string()?;
    let cps: Vec<u32> = text.chars().map(|c| c as u32).collect();
    let vm = thread.vm()?;
    draw_codepoints(vm.as_ref(), &jsurfacedata, awt_strike_ptr, &cps, x, y)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTextPipe.doOneUnicode(Lsun/java2d/SurfaceData;JCFF)V",
    Any
)]
pub fn do_one_unicode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = f64::from(parameters.pop_float()?);
    let x = f64::from(parameters.pop_float()?);
    let a_unicode = parameters.pop_int()?;
    let awt_strike_ptr = parameters.pop_long()?;
    let jsurfacedata = parameters.pop()?;
    let _this = parameters.pop().ok();

    if jsurfacedata.is_null() {
        return Ok(None);
    }
    let cp = u32::try_from(a_unicode & 0xFFFF).unwrap_or(0);
    let vm = thread.vm()?;
    draw_codepoints(vm.as_ref(), &jsurfacedata, awt_strike_ptr, &[cp], x, y)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTextPipe.doUnicodes(Lsun/java2d/SurfaceData;J[CIIFF)V",
    Any
)]
pub fn do_unicodes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = f64::from(parameters.pop_float()?);
    let x = f64::from(parameters.pop_float()?);
    let length = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let offset = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let unicodes = parameters.pop()?;
    let awt_strike_ptr = parameters.pop_long()?;
    let jsurfacedata = parameters.pop()?;
    let _this = parameters.pop().ok();

    if jsurfacedata.is_null() || unicodes.is_null() || length == 0 {
        return Ok(None);
    }
    let chars = unicodes.as_char_vec_ref()?.to_vec();
    let end = offset.saturating_add(length).min(chars.len());
    if offset >= end {
        return Ok(None);
    }
    let mut cps = Vec::with_capacity(end - offset);
    let mut i = offset;
    while let Some(&code) = chars.get(i) {
        if i >= end {
            break;
        }
        if (0xD800..=0xDBFF).contains(&code)
            && i + 1 < end
            && let Some(&low) = chars.get(i + 1)
            && (0xDC00..=0xDFFF).contains(&low)
        {
            let cp = 0x1_0000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
            cps.push(cp);
            i += 2;
        } else {
            cps.push(u32::from(code));
            i += 1;
        }
    }
    let vm = thread.vm()?;
    draw_codepoints(vm.as_ref(), &jsurfacedata, awt_strike_ptr, &cps, x, y)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ctextpipe_null_safe() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            do_draw_glyphs(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(0),
                    Value::Object(None),
                    Value::Float(0.0),
                    Value::Float(0.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_draw_string(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(0),
                    Value::Object(None),
                    Value::Double(0.0),
                    Value::Double(0.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_one_unicode(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(0),
                    Value::Int(65),
                    Value::Float(0.0),
                    Value::Float(0.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_unicodes(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(0),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Float(0.0),
                    Value::Float(0.0),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
