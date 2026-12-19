use crate::sun::java2d::software::{ClipRegion, CompositeOp, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[expect(clippy::too_many_arguments)]
pub(super) fn blit_int_direct(
    src_desc: &SurfaceDesc,
    dst_desc: &SurfaceDesc,
    src_is_argb: bool,
    clip: &ClipRegion,
    comp: CompositeOp,
    src_x: i32,
    src_y: i32,
    dst_x: i32,
    dst_y: i32,
    bounds: [i32; 4],
    dirty: Rect,
) -> Result<()> {
    let [dx0, dy0, dx1, dy1] = bounds;
    let src_data = src_desc.data_array.as_int_vec_ref()?;
    let src_w = i32::try_from(src_desc.width).unwrap_or(0);
    let src_h = i32::try_from(src_desc.height).unwrap_or(0);
    if src_w == 0 || src_h == 0 {
        return Ok(());
    }
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(dx0, dy0, dx1, dy1, |rx0, ry0, rx1, ry1| {
            let span_x0 = rx0.max(dst_x.saturating_sub(src_x));
            let span_x1 = rx1.min(dst_x.saturating_add(src_w.saturating_sub(src_x)));
            if span_x0 >= span_x1 {
                return;
            }
            let src_col0 = usize::try_from(src_x + (span_x0 - dst_x)).unwrap_or(0);
            let span_len = usize::try_from(span_x1 - span_x0).unwrap_or(0);
            for y in ry0..ry1 {
                let sy = src_y + (y - dst_y);
                if sy < 0 || sy >= src_h {
                    continue;
                }
                let row_base = src_desc.base_offset
                    + usize::try_from(sy).unwrap_or(0) * src_desc.scanline_stride
                    + src_col0;
                if let Some(src_row) = src_data.get(row_base..row_base + span_len) {
                    writer.blit_int_row(span_x0, y, src_is_argb, src_row, comp);
                }
            }
        });
    })
}

#[intrinsic_method(
    "sun/java2d/loops/Blit.Blit(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;IIIIII)V",
    Any
)]
pub fn blit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dst_y = parameters.pop_int()?;
    let dst_x = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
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

    let Some((bounds @ [dx0, dy0, dx1, dy1], dirty)) = clip.clipped_bounds(
        dst_x,
        dst_y,
        dst_x.saturating_add(width),
        dst_y.saturating_add(height),
        dst_desc.width,
        dst_desc.height,
    ) else {
        return Ok(None);
    };

    if let Some(src_is_argb) = src_desc.can_direct_read_int_for(&dst_desc) {
        blit_int_direct(
            &src_desc,
            &dst_desc,
            src_is_argb,
            &clip,
            comp,
            src_x,
            src_y,
            dst_x,
            dst_y,
            bounds,
            dirty,
        )?;
        return Ok(None);
    }

    // Snapshot only the clipped source sub-rectangle before acquiring mutable lock on dst
    // (handles src == dst self-blits and non-int formats safely without copying the whole surface).
    let patch_origin_x = src_x.saturating_add(dx0 - dst_x);
    let patch_origin_y = src_y.saturating_add(dy0 - dst_y);
    let (patch_left, patch_top, src_snap) =
        src_desc.snapshot_argb_rect(patch_origin_x, patch_origin_y, dx1 - dx0, dy1 - dy0)?;
    let snap_w = i32::try_from(src_snap.width).unwrap_or(0);
    let snap_h = i32::try_from(src_snap.height).unwrap_or(0);
    if snap_w == 0 || snap_h == 0 {
        return Ok(None);
    }

    let is_src_copy = comp.is_opaque_src();
    let is_src_over_full = comp.is_full_src_over();

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(dx0, dy0, dx1, dy1, |rx0, ry0, rx1, ry1| {
            let span_x0 = rx0.max(dst_x + (patch_left - src_x));
            let span_x1 = rx1.min(dst_x + (patch_left + snap_w - src_x));
            if span_x0 >= span_x1 {
                return;
            }
            let src_col0 = usize::try_from(src_x + (span_x0 - dst_x) - patch_left).unwrap_or(0);
            let span_len = usize::try_from(span_x1 - span_x0).unwrap_or(0);
            for y in ry0..ry1 {
                let sy = src_y + (y - dst_y) - patch_top;
                if sy < 0 || sy >= snap_h {
                    continue;
                }
                let row_base = usize::try_from(sy).unwrap_or(0) * src_snap.width;
                let Some(src_row) = src_snap
                    .pixels
                    .get(row_base + src_col0..row_base + src_col0 + span_len)
                else {
                    continue;
                };
                if is_src_copy || (is_src_over_full && src_row.iter().all(|&p| (p >> 24) == 0xFF)) {
                    writer.write_argb_scanline(span_x0, y, src_row);
                } else {
                    writer.blend_argb_scanline(span_x0, y, src_row, comp);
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
    async fn test_blit_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = blit(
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
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
