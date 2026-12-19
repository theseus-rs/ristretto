use crate::sun::java2d::software::rasterizer::{
    SEG_CLOSE, SEG_CUBICTO, SEG_LINETO, SEG_MOVETO, SEG_QUADTO, bresenham_line, flatten_cubic,
    flatten_quad,
};
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[expect(clippy::too_many_lines)]
#[intrinsic_method(
    "sun/java2d/loops/DrawPath.DrawPath(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;IILjava/awt/geom/Path2D$Float;)V",
    Any
)]
pub fn draw_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p2df = parameters.pop()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let s_data = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if sg2d.is_null() || s_data.is_null() || p2df.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let ctx = Sg2dDrawContext::from_sg2d(&sg2d, None)?;
    if ctx.clip.is_empty() {
        return Ok(None);
    }

    let (num_types, pt_val, fc_val) = {
        let obj = p2df.as_object_ref()?;
        let num_types = usize::try_from(
            obj.value("numTypes")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0);
        let pt_val = obj.value("pointTypes")?;
        let fc_val = obj.value("floatCoords")?;
        if pt_val.is_null() || fc_val.is_null() {
            return Ok(None);
        }
        (num_types, pt_val, fc_val)
    };
    let point_types = pt_val.as_byte_vec_ref()?;
    let coords = fc_val.as_float_vec_ref()?;

    #[expect(clippy::cast_precision_loss)]
    let tx = trans_x as f32;
    #[expect(clippy::cast_precision_loss)]
    let ty = trans_y as f32;

    // Collect flattened polylines as (points, closed).
    let mut polylines: Vec<(Vec<(f32, f32)>, bool)> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut cur_x = 0.0f32;
    let mut cur_y = 0.0f32;
    let mut start_x = 0.0f32;
    let mut start_y = 0.0f32;
    let mut ci = 0usize;

    for &raw_type in point_types.iter().take(num_types) {
        match i32::from(raw_type) {
            SEG_MOVETO => {
                if !current.is_empty() {
                    polylines.push((std::mem::take(&mut current), false));
                }
                if let (Some(&x), Some(&y)) = (coords.get(ci), coords.get(ci + 1)) {
                    cur_x = x + tx;
                    cur_y = y + ty;
                    start_x = cur_x;
                    start_y = cur_y;
                    current.push((cur_x, cur_y));
                }
                ci += 2;
            }
            SEG_LINETO => {
                if let (Some(&x), Some(&y)) = (coords.get(ci), coords.get(ci + 1)) {
                    cur_x = x + tx;
                    cur_y = y + ty;
                    current.push((cur_x, cur_y));
                }
                ci += 2;
            }
            SEG_QUADTO => {
                if let (Some(&x1), Some(&y1), Some(&x2), Some(&y2)) = (
                    coords.get(ci),
                    coords.get(ci + 1),
                    coords.get(ci + 2),
                    coords.get(ci + 3),
                ) {
                    flatten_quad(
                        cur_x,
                        cur_y,
                        x1 + tx,
                        y1 + ty,
                        x2 + tx,
                        y2 + ty,
                        0,
                        &mut current,
                    );
                    cur_x = x2 + tx;
                    cur_y = y2 + ty;
                }
                ci += 4;
            }
            SEG_CUBICTO => {
                if let (Some(&x1), Some(&y1), Some(&x2), Some(&y2), Some(&x3), Some(&y3)) = (
                    coords.get(ci),
                    coords.get(ci + 1),
                    coords.get(ci + 2),
                    coords.get(ci + 3),
                    coords.get(ci + 4),
                    coords.get(ci + 5),
                ) {
                    flatten_cubic(
                        cur_x,
                        cur_y,
                        x1 + tx,
                        y1 + ty,
                        x2 + tx,
                        y2 + ty,
                        x3 + tx,
                        y3 + ty,
                        0,
                        &mut current,
                    );
                    cur_x = x3 + tx;
                    cur_y = y3 + ty;
                }
                ci += 6;
            }
            SEG_CLOSE => {
                if !current.is_empty() {
                    current.push((start_x, start_y));
                    polylines.push((std::mem::take(&mut current), true));
                }
                cur_x = start_x;
                cur_y = start_y;
            }
            _ => {}
        }
    }
    if !current.is_empty() {
        polylines.push((current, false));
    }

    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for (pts, _) in &polylines {
        for &(x, y) in pts {
            #[expect(clippy::cast_possible_truncation)]
            let ix = x.floor() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let iy = y.floor() as i32;
            min_x = min_x.min(ix);
            min_y = min_y.min(iy);
            max_x = max_x.max(ix.saturating_add(1));
            max_y = max_y.max(iy.saturating_add(1));
        }
    }
    let dst_w = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let dst_h = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let rx0 = min_x.max(0).max(ctx.clip.lox);
    let ry0 = min_y.max(0).max(ctx.clip.loy);
    let rx1 = max_x.min(dst_w).min(ctx.clip.hix);
    let ry1 = max_y.min(dst_h).min(ctx.clip.hiy);
    if rx0 >= rx1 || ry0 >= ry1 {
        return Ok(None);
    }
    let dirty = Rect::new(
        rx0,
        ry0,
        (rx1 - rx0).cast_unsigned(),
        (ry1 - ry0).cast_unsigned(),
    );

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        for (pts, closed) in &polylines {
            if pts.len() == 1 {
                if let Some(&(x, y)) = pts.first() {
                    #[expect(clippy::cast_possible_truncation)]
                    let px = x.floor() as i32;
                    #[expect(clippy::cast_possible_truncation)]
                    let py = y.floor() as i32;
                    if px >= 0
                        && py >= 0
                        && px < writer.width()
                        && py < writer.height()
                        && ctx.clip.contains(px, py)
                    {
                        writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, 255);
                    }
                }
                continue;
            }
            let segs = pts.len().saturating_sub(1);
            for i in 0..segs {
                let (x0, y0) = pts.get(i).copied().unwrap_or((0.0, 0.0));
                let (x1, y1) = pts.get(i + 1).copied().unwrap_or((0.0, 0.0));
                #[expect(clippy::cast_possible_truncation)]
                let ix0 = x0.floor() as i32;
                #[expect(clippy::cast_possible_truncation)]
                let iy0 = y0.floor() as i32;
                #[expect(clippy::cast_possible_truncation)]
                let ix1 = x1.floor() as i32;
                #[expect(clippy::cast_possible_truncation)]
                let iy1 = y1.floor() as i32;
                let include_last = !closed && i + 1 == segs;
                bresenham_line(ix0, iy0, ix1, iy1, include_last, |px, py| {
                    if px >= 0
                        && py >= 0
                        && px < writer.width()
                        && py < writer.height()
                        && ctx.clip.contains(px, py)
                    {
                        writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, 255);
                    }
                });
            }
        }
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_path_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = draw_path(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
