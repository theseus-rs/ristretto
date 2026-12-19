use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/DrawRect.DrawRect(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;IIII)V",
    Any
)]
pub fn draw_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y1 = parameters.pop_int()?;
    let x1 = parameters.pop_int()?;
    let dest = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if w < 0 || h < 0 || sg2d.is_null() || dest.is_null() {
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
    let bx0 = x1.max(0).max(ctx.clip.lox);
    let by0 = y1.max(0).max(ctx.clip.loy);
    let bx1 = x1
        .saturating_add(w)
        .saturating_add(1)
        .min(dst_w)
        .min(ctx.clip.hix);
    let by1 = y1
        .saturating_add(h)
        .saturating_add(1)
        .min(dst_h)
        .min(ctx.clip.hiy);
    if bx0 >= bx1 || by0 >= by1 {
        return Ok(None);
    }
    let dirty = Rect::new(
        bx0,
        by0,
        (bx1 - bx0).cast_unsigned(),
        (by1 - by0).cast_unsigned(),
    );

    // Java2D drawRect(x, y, w, h) outlines [x..=x+w, y..=y+h] without double-plotting corners.
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        let top_w = w.saturating_add(1);
        writer.fill_rect_clipped(&ctx.clip, x1, y1, top_w, 1, ctx.color_argb, ctx.composite);
        if h > 0 {
            writer.fill_rect_clipped(
                &ctx.clip,
                x1,
                y1.saturating_add(h),
                top_w,
                1,
                ctx.color_argb,
                ctx.composite,
            );
        }
        if h > 1 {
            let side_h = h - 1;
            writer.fill_rect_clipped(
                &ctx.clip,
                x1,
                y1.saturating_add(1),
                1,
                side_h,
                ctx.color_argb,
                ctx.composite,
            );
            if w > 0 {
                writer.fill_rect_clipped(
                    &ctx.clip,
                    x1.saturating_add(w),
                    y1.saturating_add(1),
                    1,
                    side_h,
                    ctx.color_argb,
                    ctx.composite,
                );
            }
        }
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_rect_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = draw_rect(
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
