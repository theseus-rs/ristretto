use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/FillRect.FillRect(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;IIII)V",
    Any
)]
pub fn fill_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let dest = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if w <= 0 || h <= 0 || sg2d.is_null() || dest.is_null() {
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
    let dst_max_x = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let dst_max_y = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let dx0 = x.max(0).max(ctx.clip.lox);
    let dy0 = y.max(0).max(ctx.clip.loy);
    let dx1 = x.saturating_add(w).min(dst_max_x).min(ctx.clip.hix);
    let dy1 = y.saturating_add(h).min(dst_max_y).min(ctx.clip.hiy);
    if dx0 >= dx1 || dy0 >= dy1 {
        return Ok(None);
    }
    let dirty = Rect::new(
        dx0,
        dy0,
        (dx1 - dx0).cast_unsigned(),
        (dy1 - dy0).cast_unsigned(),
    );
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        writer.fill_rect_clipped(&ctx.clip, x, y, w, h, ctx.color_argb, ctx.composite);
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_fill_rect_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = fill_rect(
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
