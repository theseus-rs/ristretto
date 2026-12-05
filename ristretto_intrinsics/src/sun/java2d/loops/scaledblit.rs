use crate::sun::java2d::software::{ClipRegion, CompositeOp, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/ScaledBlit.Scale(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;IIIIDDDD)V",
    Any
)]
pub fn scale<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dy2 = parameters.pop_double()?;
    let dx2 = parameters.pop_double()?;
    let dy1 = parameters.pop_double()?;
    let dx1 = parameters.pop_double()?;
    let sy2 = parameters.pop_int()?;
    let sx2 = parameters.pop_int()?;
    let sy1 = parameters.pop_int()?;
    let sx1 = parameters.pop_int()?;
    let clip_val = parameters.pop()?;
    let comp_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;
    let _this = parameters.pop().ok();

    if src_val.is_null()
        || dst_val.is_null()
        || sx2 <= sx1
        || sy2 <= sy1
        || (dx2 - dx1).abs() < 1e-9
        || (dy2 - dy1).abs() < 1e-9
    {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(src_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &src_val)? else {
        return Ok(None);
    };
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &dst_val)? else {
        return Ok(None);
    };
    let clip = ClipRegion::from_region_value(&clip_val)?;
    if clip.is_empty() {
        return Ok(None);
    }
    let comp = CompositeOp::from_composite_value(&comp_val);
    let src_snap = src_desc.snapshot_argb()?;

    let dmin_x = dx1.min(dx2);
    let dmax_x = dx1.max(dx2);
    let dmin_y = dy1.min(dy2);
    let dmax_y = dy1.max(dy2);
    #[expect(clippy::cast_possible_truncation)]
    let ix0 = (dmin_x - 0.5).ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let ix1 = (dmax_x - 0.5).ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let iy0 = (dmin_y - 0.5).ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let iy1 = (dmax_y - 0.5).ceil() as i32;

    let scale_x = f64::from(sx2 - sx1) / (dx2 - dx1);
    let scale_y = f64::from(sy2 - sy1) / (dy2 - dy1);

    dst_desc.with_writer(|writer| {
        let rx0 = ix0.max(0);
        let ry0 = iy0.max(0);
        let rx1 = ix1.min(writer.width());
        let ry1 = iy1.min(writer.height());
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for y in cy0..cy1 {
                let sample_y = f64::mul_add(f64::from(y) + 0.5 - dy1, scale_y, f64::from(sy1));
                #[expect(clippy::cast_possible_truncation)]
                let sy = (sample_y.floor() as i32).clamp(sy1, sy2 - 1);
                for x in cx0..cx1 {
                    let sample_x = f64::mul_add(f64::from(x) + 0.5 - dx1, scale_x, f64::from(sx1));
                    #[expect(clippy::cast_possible_truncation)]
                    let sx = (sample_x.floor() as i32).clamp(sx1, sx2 - 1);
                    let argb = src_snap.get_clamped(sx, sy);
                    writer.blend_pixel(x, y, argb, comp, 255);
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
    async fn test_scale_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = scale(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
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
