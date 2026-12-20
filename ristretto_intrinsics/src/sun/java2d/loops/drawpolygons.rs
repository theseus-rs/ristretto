use crate::sun::java2d::software::rasterizer::bresenham_line;
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/DrawPolygons.DrawPolygons(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;[I[I[IIIIZ)V",
    Any
)]
pub fn draw_polygons<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let close = parameters.pop_bool()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let num_polys = parameters.pop_int()?;
    let n_points_val = parameters.pop()?;
    let y_points_val = parameters.pop()?;
    let x_points_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if num_polys <= 0
        || sg2d.is_null()
        || s_data.is_null()
        || x_points_val.is_null()
        || y_points_val.is_null()
        || n_points_val.is_null()
    {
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

    let xs = x_points_val.as_int_vec_ref()?;
    let ys = y_points_val.as_int_vec_ref()?;
    let ns = n_points_val.as_int_vec_ref()?;
    let poly_count = usize::try_from(num_polys).unwrap_or(0).min(ns.len());
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut scan_off = 0usize;
    let total_pts = xs.len().min(ys.len());
    for &raw_n in ns.iter().take(poly_count) {
        let n = usize::try_from(raw_n.max(0)).unwrap_or(0);
        if n > 0 && scan_off + n <= total_pts {
            for idx in scan_off..scan_off + n {
                let px = xs.get(idx).copied().unwrap_or(0).saturating_add(trans_x);
                let py = ys.get(idx).copied().unwrap_or(0).saturating_add(trans_y);
                min_x = min_x.min(px);
                min_y = min_y.min(py);
                max_x = max_x.max(px.saturating_add(1));
                max_y = max_y.max(py.saturating_add(1));
            }
        }
        scan_off = scan_off.saturating_add(n);
    }
    let Some((_, dirty)) =
        ctx.clip
            .clipped_bounds(min_x, min_y, max_x, max_y, dst_desc.width, dst_desc.height)
    else {
        return Ok(None);
    };

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        let mut offset = 0usize;
        for &raw_n in ns.iter().take(poly_count) {
            let n = usize::try_from(raw_n.max(0)).unwrap_or(0);
            if n == 0 || offset + n > xs.len().min(ys.len()) {
                offset = offset.saturating_add(n);
                continue;
            }
            if n == 1 {
                let px = xs.get(offset).copied().unwrap_or(0).saturating_add(trans_x);
                let py = ys.get(offset).copied().unwrap_or(0).saturating_add(trans_y);
                if px >= 0
                    && py >= 0
                    && px < writer.width()
                    && py < writer.height()
                    && ctx.clip.contains(px, py)
                {
                    writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, 255);
                }
                offset += 1;
                continue;
            }

            let seg_count = if close && n > 2 { n } else { n - 1 };
            for i in 0..seg_count {
                let i0 = offset + i;
                let i1 = offset + ((i + 1) % n);
                let x0 = xs.get(i0).copied().unwrap_or(0).saturating_add(trans_x);
                let y0 = ys.get(i0).copied().unwrap_or(0).saturating_add(trans_y);
                let x1 = xs.get(i1).copied().unwrap_or(0).saturating_add(trans_x);
                let y1 = ys.get(i1).copied().unwrap_or(0).saturating_add(trans_y);
                let include_last = !close && i + 1 == seg_count;
                bresenham_line(x0, y0, x1, y1, include_last, |px, py| {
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
            offset += n;
        }
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_polygons_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = draw_polygons(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::from(false),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
