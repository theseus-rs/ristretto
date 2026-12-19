use crate::sun::java2d::software::{ClipRegion, CompositeOp, SurfaceDesc, blend_over_bg};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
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

    let dst_max_x = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let dst_max_y = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let dx0 = dst_x.max(0).max(clip.lox);
    let dy0 = dst_y.max(0).max(clip.loy);
    let dx1 = dst_x.saturating_add(width).min(dst_max_x).min(clip.hix);
    let dy1 = dst_y.saturating_add(height).min(dst_max_y).min(clip.hiy);
    if dx0 >= dx1 || dy0 >= dy1 {
        return Ok(None);
    }

    let patch_origin_x = src_x.saturating_add(dx0 - dst_x);
    let patch_origin_y = src_y.saturating_add(dy0 - dst_y);
    let (patch_left, patch_top, src_snap) =
        src_desc.snapshot_argb_rect(patch_origin_x, patch_origin_y, dx1 - dx0, dy1 - dy0)?;
    let snap_w = i32::try_from(src_snap.width).unwrap_or(0);
    let snap_h = i32::try_from(src_snap.height).unwrap_or(0);
    if snap_w == 0 || snap_h == 0 {
        return Ok(None);
    }

    let dirty = Rect::new(
        dx0,
        dy0,
        (dx1 - dx0).cast_unsigned(),
        (dy1 - dy0).cast_unsigned(),
    );
    let mut row_buf = Vec::new();

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(dx0, dy0, dx1, dy1, |rx0, ry0, rx1, ry1| {
            let span_x0 = rx0.max(dst_x + (patch_left - src_x));
            let span_x1 = rx1.min(dst_x + (patch_left + snap_w - src_x));
            if span_x0 >= span_x1 {
                return;
            }
            let src_col0 = usize::try_from(src_x + (span_x0 - dst_x) - patch_left).unwrap_or(0);
            let span_len = usize::try_from(span_x1 - span_x0).unwrap_or(0);
            row_buf.resize(span_len, 0);
            for y in ry0..ry1 {
                let sy = src_y + (y - dst_y) - patch_top;
                if sy < 0 || sy >= snap_h {
                    continue;
                }
                let row_base = usize::try_from(sy).unwrap_or(0) * src_snap.width;
                if let Some(src_row) = src_snap
                    .pixels
                    .get(row_base + src_col0..row_base + src_col0 + span_len)
                {
                    for (dst_px, &src_px) in row_buf.iter_mut().zip(src_row.iter()) {
                        *dst_px = blend_over_bg(src_px, bg_color);
                    }
                    writer.blend_argb_scanline(span_x0, y, &row_buf, comp);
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
