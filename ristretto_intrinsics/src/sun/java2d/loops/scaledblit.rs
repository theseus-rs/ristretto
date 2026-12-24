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
#[expect(clippy::too_many_lines)]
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

    let Some(([rx0, ry0, rx1, ry1], dirty)) =
        clip.clipped_bounds(ix0, iy0, ix1, iy1, dst_desc.width, dst_desc.height)
    else {
        return Ok(None);
    };

    let scale_x = f64::from(sx2 - sx1) / (dx2 - dx1);
    let scale_y = f64::from(sy2 - sy1) / (dy2 - dy1);
    let is_src_copy = comp.is_opaque_src();
    let is_src_over_full = comp.is_full_src_over();

    if let Some(src_is_argb) = src_desc.can_direct_read_int_for(&dst_desc) {
        if (scale_x - 1.0).abs() < 1e-6
            && (scale_y - 1.0).abs() < 1e-6
            && (dx1 - dx1.round()).abs() < 1e-6
            && (dy1 - dy1.round()).abs() < 1e-6
        {
            #[expect(clippy::cast_possible_truncation)]
            let origin_col = dx1.round() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let origin_row = dy1.round() as i32;
            super::blit::blit_int_direct(
                &src_desc,
                &dst_desc,
                src_is_argb,
                &clip,
                comp,
                sx1,
                sy1,
                origin_col,
                origin_row,
                [rx0, ry0, rx1, ry1],
                dirty,
            )?;
            return Ok(None);
        }

        let src_data = src_desc.data_array.as_int_vec_ref()?;
        let src_w = i32::try_from(src_desc.width).unwrap_or(0);
        let src_h = i32::try_from(src_desc.height).unwrap_or(0);
        if src_w == 0 || src_h == 0 {
            return Ok(None);
        }
        let col_max = (sx2 - 1).min(src_w - 1).max(0);
        let row_max = (sy2 - 1).min(src_h - 1).max(0);
        let col_min = sx1.clamp(0, col_max);
        let row_min = sy1.clamp(0, row_max);
        let alpha_mask = if src_is_argb { 0u32 } else { 0xFF00_0000u32 };
        let direct_write = is_src_copy || (is_src_over_full && !src_is_argb);
        let mut row_buf = Vec::new();
        let mut sx_lut = Vec::new();

        dst_desc.with_writer_dirty(Some(dirty), |writer| {
            clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                let span_len = usize::try_from(cx1 - cx0).unwrap_or(0);
                if span_len == 0 {
                    return;
                }
                sx_lut.clear();
                sx_lut.reserve(span_len);
                for x in cx0..cx1 {
                    let sample_x = f64::mul_add(f64::from(x) + 0.5 - dx1, scale_x, f64::from(sx1));
                    #[expect(clippy::cast_possible_truncation)]
                    let sx = (sample_x.floor() as i32).clamp(col_min, col_max);
                    sx_lut.push(usize::try_from(sx).unwrap_or(0));
                }
                row_buf.resize(span_len, 0);
                let mut prev_sy: Option<i32> = None;
                let mut prev_row_valid = false;
                for y in cy0..cy1 {
                    let sample_y = f64::mul_add(f64::from(y) + 0.5 - dy1, scale_y, f64::from(sy1));
                    #[expect(clippy::cast_possible_truncation)]
                    let sy = (sample_y.floor() as i32).clamp(row_min, row_max);
                    if prev_sy != Some(sy) {
                        prev_sy = Some(sy);
                        let row_base = src_desc.base_offset
                            + usize::try_from(sy).unwrap_or(0) * src_desc.scanline_stride;
                        if let Some(src_row) = src_data.get(row_base..row_base + src_desc.width) {
                            for (dst_px, &col) in row_buf.iter_mut().zip(sx_lut.iter()) {
                                *dst_px = src_row.get(col).copied().unwrap_or(0).cast_unsigned()
                                    | alpha_mask;
                            }
                            prev_row_valid = true;
                        } else {
                            prev_row_valid = false;
                        }
                    }
                    if prev_row_valid {
                        if direct_write {
                            writer.write_argb_scanline(cx0, y, &row_buf);
                        } else {
                            writer.blend_argb_scanline(cx0, y, &row_buf, comp);
                        }
                    }
                }
            });
        })?;
        return Ok(None);
    }

    let (patch_left, patch_top, src_snap) =
        src_desc.snapshot_argb_rect(sx1, sy1, sx2 - sx1, sy2 - sy1)?;
    if src_snap.width == 0 || src_snap.height == 0 {
        return Ok(None);
    }
    let snap_max_x = i32::try_from(src_snap.width).unwrap_or(1) - 1;
    let snap_max_y = i32::try_from(src_snap.height).unwrap_or(1) - 1;

    let mut row_buf = Vec::new();
    let mut sx_lut = Vec::new();

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            let span_len = usize::try_from(cx1 - cx0).unwrap_or(0);
            if span_len == 0 {
                return;
            }
            sx_lut.clear();
            sx_lut.reserve(span_len);
            for x in cx0..cx1 {
                let sample_x = f64::mul_add(f64::from(x) + 0.5 - dx1, scale_x, f64::from(sx1));
                #[expect(clippy::cast_possible_truncation)]
                let sx = ((sample_x.floor() as i32).clamp(sx1, sx2 - 1) - patch_left)
                    .clamp(0, snap_max_x);
                sx_lut.push(usize::try_from(sx).unwrap_or(0));
            }
            row_buf.resize(span_len, 0);
            for y in cy0..cy1 {
                let sample_y = f64::mul_add(f64::from(y) + 0.5 - dy1, scale_y, f64::from(sy1));
                #[expect(clippy::cast_possible_truncation)]
                let sy = ((sample_y.floor() as i32).clamp(sy1, sy2 - 1) - patch_top)
                    .clamp(0, snap_max_y);
                let row_base = usize::try_from(sy).unwrap_or(0) * src_snap.width;
                if let Some(src_row) = src_snap.pixels.get(row_base..row_base + src_snap.width) {
                    for (dst_px, &col) in row_buf.iter_mut().zip(sx_lut.iter()) {
                        *dst_px = src_row.get(col).copied().unwrap_or(0);
                    }
                    writer.blend_argb_scanline(cx0, y, &row_buf, comp);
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
