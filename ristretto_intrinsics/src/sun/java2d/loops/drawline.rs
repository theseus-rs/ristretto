use crate::sun::java2d::software::rasterizer::bresenham_line;
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/DrawLine.DrawLine(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;IIII)V",
    Any
)]
pub fn draw_line<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y2 = parameters.pop_int()?;
    let x2 = parameters.pop_int()?;
    let y1 = parameters.pop_int()?;
    let x1 = parameters.pop_int()?;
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

    let dst_w = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let dst_h = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let bx0 = x1.min(x2).max(0).max(ctx.clip.lox);
    let by0 = y1.min(y2).max(0).max(ctx.clip.loy);
    let bx1 = x1.max(x2).saturating_add(1).min(dst_w).min(ctx.clip.hix);
    let by1 = y1.max(y2).saturating_add(1).min(dst_h).min(ctx.clip.hiy);
    if bx0 >= bx1 || by0 >= by1 {
        return Ok(None);
    }
    let dirty = Rect::new(
        bx0,
        by0,
        (bx1 - bx0).cast_unsigned(),
        (by1 - by0).cast_unsigned(),
    );

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        if y1 == y2 {
            let lx = x1.min(x2);
            let w = x1.max(x2).saturating_sub(lx).saturating_add(1);
            writer.fill_rect_clipped(&ctx.clip, lx, y1, w, 1, ctx.color_argb, ctx.composite);
        } else if x1 == x2 {
            let ty = y1.min(y2);
            let h = y1.max(y2).saturating_sub(ty).saturating_add(1);
            writer.fill_rect_clipped(&ctx.clip, x1, ty, 1, h, ctx.color_argb, ctx.composite);
        } else {
            bresenham_line(x1, y1, x2, y2, true, |px, py| {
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
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_line_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = draw_line(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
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
