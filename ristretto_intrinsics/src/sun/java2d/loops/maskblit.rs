use crate::sun::java2d::software::{ClipRegion, CompositeOp, SurfaceDesc, SurfaceWriter};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[expect(clippy::too_many_arguments)]
fn blend_masked_row(
    writer: &mut SurfaceWriter<'_>,
    span_x0: i32,
    y: i32,
    dst_x: i32,
    dst_y: i32,
    src_row: &[u32],
    mask_slice: Option<&[i8]>,
    maskoff: i32,
    maskscan: i32,
    comp: CompositeOp,
) {
    let Some(mask) = mask_slice else {
        writer.blend_mask_blit_row(span_x0, y, src_row, None, comp);
        return;
    };
    let mrow = y - dst_y;
    let m_start = maskoff
        .saturating_add(mrow.saturating_mul(maskscan))
        .saturating_add(span_x0 - dst_x);
    if let Ok(start) = usize::try_from(m_start)
        && let Some(row_mask) = mask.get(start..start + src_row.len())
    {
        writer.blend_mask_blit_row(span_x0, y, src_row, Some(row_mask), comp);
        return;
    }
    for (offset, &argb) in src_row.iter().enumerate() {
        let x = span_x0 + i32::try_from(offset).unwrap_or(0);
        let idx = maskoff + mrow * maskscan + (x - dst_x);
        let cov = usize::try_from(idx)
            .ok()
            .and_then(|i| mask.get(i).copied())
            .map_or(0, i8::cast_unsigned);
        if cov != 0 {
            writer.blend_pixel(x, y, argb, comp, cov);
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn blend_masked_int_row(
    writer: &mut SurfaceWriter<'_>,
    span_x0: i32,
    y: i32,
    dst_x: i32,
    dst_y: i32,
    src_is_argb: bool,
    src_row: &[i32],
    mask_slice: Option<&[i8]>,
    maskoff: i32,
    maskscan: i32,
    comp: CompositeOp,
) {
    let Some(mask) = mask_slice else {
        writer.blit_int_row(span_x0, y, src_is_argb, src_row, comp);
        return;
    };
    let mrow = y - dst_y;
    let m_start = maskoff
        .saturating_add(mrow.saturating_mul(maskscan))
        .saturating_add(span_x0 - dst_x);
    if let Ok(start) = usize::try_from(m_start)
        && let Some(row_mask) = mask.get(start..start + src_row.len())
    {
        writer.mask_blit_int_row(span_x0, y, src_is_argb, src_row, Some(row_mask), comp);
        return;
    }
    for (offset, &s_raw) in src_row.iter().enumerate() {
        let x = span_x0 + i32::try_from(offset).unwrap_or(0);
        let idx = maskoff + mrow * maskscan + (x - dst_x);
        let cov = usize::try_from(idx)
            .ok()
            .and_then(|i| mask.get(i).copied())
            .map_or(0, i8::cast_unsigned);
        if cov != 0 {
            let argb = if src_is_argb {
                s_raw.cast_unsigned()
            } else {
                s_raw.cast_unsigned() | 0xFF00_0000
            };
            writer.blend_pixel(x, y, argb, comp, cov);
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn mask_blit_int_direct(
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
    dirty: ristretto_types::Rect,
    mask_slice: Option<&[i8]>,
    maskoff: i32,
    maskscan: i32,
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
                    blend_masked_int_row(
                        writer,
                        span_x0,
                        y,
                        dst_x,
                        dst_y,
                        src_is_argb,
                        src_row,
                        mask_slice,
                        maskoff,
                        maskscan,
                        comp,
                    );
                }
            }
        });
    })
}

#[intrinsic_method(
    "sun/java2d/loops/MaskBlit.MaskBlit(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;IIIIII[BII)V",
    Any
)]
pub fn mask_blit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let maskscan = parameters.pop_int()?;
    let maskoff = parameters.pop_int()?;
    let mask_val = parameters.pop()?;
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

    let mask_guard = (!mask_val.is_null())
        .then(|| mask_val.as_byte_vec_ref())
        .transpose()?;
    let mask_slice: Option<&[i8]> = mask_guard.as_deref();

    if let Some(src_is_argb) = src_desc.can_direct_read_int_for(&dst_desc) {
        mask_blit_int_direct(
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
            mask_slice,
            maskoff,
            maskscan,
        )?;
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
                if let Some(src_row) = src_snap
                    .pixels
                    .get(row_base + src_col0..row_base + src_col0 + span_len)
                {
                    blend_masked_row(
                        writer, span_x0, y, dst_x, dst_y, src_row, mask_slice, maskoff, maskscan,
                        comp,
                    );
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
    async fn test_mask_blit_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = mask_blit(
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
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
