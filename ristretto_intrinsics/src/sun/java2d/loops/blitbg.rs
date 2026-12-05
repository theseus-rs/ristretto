use crate::sun::java2d::software::{ClipRegion, CompositeOp, SurfaceDesc, blend_over_bg};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/BlitBg.BlitBg(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;IIIIIII)V",
    Any
)]
pub fn blit_bg<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dst_y = parameters.pop_int()?;
    let dst_x = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let bg_color = parameters.pop_int()?.cast_unsigned();
    let clip_val = parameters.pop()?;
    let comp_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;
    let _this = parameters.pop().ok();

    if width <= 0 || height <= 0 || src_val.is_null() || dst_val.is_null() {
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
    let src_w = i32::try_from(src_snap.width).unwrap_or(0);
    let src_h = i32::try_from(src_snap.height).unwrap_or(0);

    dst_desc.with_writer(|writer| {
        let dx0 = dst_x.max(0);
        let dy0 = dst_y.max(0);
        let dx1 = dst_x.saturating_add(width).min(writer.width());
        let dy1 = dst_y.saturating_add(height).min(writer.height());
        clip.for_each_clipped_rect(dx0, dy0, dx1, dy1, |rx0, ry0, rx1, ry1| {
            for y in ry0..ry1 {
                let sy = src_y + (y - dst_y);
                if sy < 0 || sy >= src_h {
                    continue;
                }
                for x in rx0..rx1 {
                    let sx = src_x + (x - dst_x);
                    if sx < 0 || sx >= src_w {
                        continue;
                    }
                    let flattened = blend_over_bg(src_snap.get(sx, sy), bg_color);
                    writer.blend_pixel(x, y, flattened, comp, 255);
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
    async fn test_blit_bg_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = blit_bg(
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
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
