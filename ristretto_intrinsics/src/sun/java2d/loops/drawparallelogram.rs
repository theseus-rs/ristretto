use crate::sun::java2d::software::rasterizer::{parallelogram_bounds, point_in_parallelogram};
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/DrawParallelogram.DrawParallelogram(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;DDDDDDDD)V",
    Any
)]
pub fn draw_parallelogram<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let lw2 = parameters.pop_double()?;
    let lw1 = parameters.pop_double()?;
    let dy2 = parameters.pop_double()?;
    let dx2 = parameters.pop_double()?;
    let dy1 = parameters.pop_double()?;
    let dx1 = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let dest = parameters.pop()?;
    let sg = parameters.pop()?;
    let _this = parameters.pop().ok();

    if sg.is_null() || dest.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &dest)? else {
        return Ok(None);
    };
    let ctx = Sg2dDrawContext::from_sg2d(&sg, None)?;
    if ctx.clip.is_empty() {
        return Ok(None);
    }

    // Java2D centers the pen on each edge. Each side extends by half its width
    // outside the supplied parallelogram and half inside it.
    let half_stroke_x = (dx1.mul_add(lw1, dx2 * lw2)) * 0.5;
    let half_stroke_y = (dy1.mul_add(lw1, dy2 * lw2)) * 0.5;
    let outer_x = x - half_stroke_x;
    let outer_y = y - half_stroke_y;
    let outer_first_x = dx1 * (1.0 + lw1);
    let outer_first_y = dy1 * (1.0 + lw1);
    let outer_second_x = dx2 * (1.0 + lw2);
    let outer_second_y = dy2 * (1.0 + lw2);
    let solid_fill = lw1 >= 1.0 || lw2 >= 1.0;
    let inner_x = x + half_stroke_x;
    let inner_y = y + half_stroke_y;
    let inner_first_x = dx1 * (1.0 - lw1);
    let inner_first_y = dy1 * (1.0 - lw1);
    let inner_second_x = dx2 * (1.0 - lw2);
    let inner_second_y = dy2 * (1.0 - lw2);

    let [bx0, by0, bx1, by1] = parallelogram_bounds(
        outer_x,
        outer_y,
        outer_first_x,
        outer_first_y,
        outer_second_x,
        outer_second_y,
    );
    dst_desc.with_writer(|writer| {
        let rx0 = bx0.max(0);
        let ry0 = by0.max(0);
        let rx1 = bx1.min(writer.width());
        let ry1 = by1.min(writer.height());
        ctx.clip
            .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    let cy = f64::from(py) + 0.5;
                    for px in cx0..cx1 {
                        let cx = f64::from(px) + 0.5;
                        if point_in_parallelogram(
                            cx,
                            cy,
                            outer_x,
                            outer_y,
                            outer_first_x,
                            outer_first_y,
                            outer_second_x,
                            outer_second_y,
                        ) && (solid_fill
                            || !point_in_parallelogram(
                                cx,
                                cy,
                                inner_x,
                                inner_y,
                                inner_first_x,
                                inner_first_y,
                                inner_second_x,
                                inner_second_y,
                            ))
                        {
                            writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, 255);
                        }
                    }
                }
            });
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_parallelogram_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = draw_parallelogram(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
