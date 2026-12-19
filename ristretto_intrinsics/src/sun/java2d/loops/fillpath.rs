use crate::sun::java2d::software::rasterizer::{ShapeSpanIteratorState, feed_path2d_float};
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/FillPath.FillPath(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;IILjava/awt/geom/Path2D$Float;)V",
    Any
)]
pub fn fill_path<T: Thread + 'static>(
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

    let (winding_rule, num_types, pt_val, fc_val) = {
        let obj = p2df.as_object_ref()?;
        let rule = obj
            .value("windingRule")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(1);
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
        (rule, num_types, pt_val, fc_val)
    };
    let point_types = pt_val.as_byte_vec_ref()?;
    let coords = fc_val.as_float_vec_ref()?;

    let dst_w = i32::try_from(dst_desc.width).unwrap_or(0);
    let dst_h = i32::try_from(dst_desc.height).unwrap_or(0);
    let mut iter = ShapeSpanIteratorState::default();
    iter.rule = winding_rule;
    iter.set_clip_box(
        ctx.clip.lox.max(0),
        ctx.clip.loy.max(0),
        ctx.clip.hix.min(dst_w),
        ctx.clip.hiy.min(dst_h),
    );
    #[expect(clippy::cast_precision_loss)]
    feed_path2d_float(
        &mut iter,
        &point_types,
        num_types,
        &coords,
        trans_x as f32,
        trans_y as f32,
    );

    let mut spans = Vec::new();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    while let Some(span @ [x0, y0, x1, y1]) = iter.next_span() {
        min_x = min_x.min(x0);
        min_y = min_y.min(y0);
        max_x = max_x.max(x1);
        max_y = max_y.max(y1);
        spans.push(span);
    }
    if spans.is_empty() {
        return Ok(None);
    }
    let Some((_, dirty)) =
        ctx.clip
            .clipped_bounds(min_x, min_y, max_x, max_y, dst_desc.width, dst_desc.height)
    else {
        return Ok(None);
    };

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        for [x0, y0, x1, y1] in spans {
            writer.fill_rect_clipped(
                &ctx.clip,
                x0,
                y0,
                x1 - x0,
                y1 - y0,
                ctx.color_argb,
                ctx.composite,
            );
        }
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_fill_path_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = fill_path(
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
