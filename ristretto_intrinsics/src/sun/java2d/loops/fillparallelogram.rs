use crate::sun::java2d::software::rasterizer::{parallelogram_bounds, point_in_parallelogram};
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/FillParallelogram.FillParallelogram(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;DDDDDD)V",
    Any
)]
pub fn fill_parallelogram<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dy2 = parameters.pop_double()?;
    let dx2 = parameters.pop_double()?;
    let dy1 = parameters.pop_double()?;
    let dx1 = parameters.pop_double()?;
    let y0 = parameters.pop_double()?;
    let x0 = parameters.pop_double()?;
    let dest = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if sg2d.is_null() || dest.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &dest)? else {
        return Ok(None);
    };
    let ctx = Sg2dDrawContext::from_sg2d(&sg2d, None)?;
    if ctx.clip.is_empty() {
        return Ok(None);
    }

    let [bx0, by0, bx1, by1] = parallelogram_bounds(x0, y0, dx1, dy1, dx2, dy2);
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
                        if point_in_parallelogram(cx, cy, x0, y0, dx1, dy1, dx2, dy2) {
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
    async fn test_fill_parallelogram_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = fill_parallelogram(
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
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
