use crate::sun::java2d::software::{
    ClipRegion, CompositeOp, SurfaceDesc, extract_affine_transform,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[expect(clippy::too_many_lines)]
#[intrinsic_method(
    "sun/java2d/loops/TransformHelper.Transform(Lsun/java2d/loops/MaskBlit;Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;Ljava/awt/geom/AffineTransform;IIIIIIIII[III)V",
    Any
)]
pub fn transform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let offset_y = parameters.pop_int()?;
    let offset_x = parameters.pop_int()?;
    let edges_val = parameters.pop()?;
    let dy2 = parameters.pop_int()?;
    let dx2 = parameters.pop_int()?;
    let dy1 = parameters.pop_int()?;
    let dx1 = parameters.pop_int()?;
    let sy2 = parameters.pop_int()?;
    let sx2 = parameters.pop_int()?;
    let sy1 = parameters.pop_int()?;
    let sx1 = parameters.pop_int()?;
    let txtype = parameters.pop_int()?;
    let itx_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let comp_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;
    let _output = parameters.pop()?;
    let _this = parameters.pop().ok();

    if src_val.is_null()
        || dst_val.is_null()
        || dx2 <= dx1
        || dy2 <= dy1
        || sx2 <= sx1
        || sy2 <= sy1
    {
        if !edges_val.is_null() {
            let mut edges = edges_val.as_int_vec_mut()?;
            if let Some(s) = edges.first_mut() {
                *s = 0;
            }
            if let Some(s) = edges.get_mut(1) {
                *s = 0;
            }
        }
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
    let itx = extract_affine_transform(&itx_val);

    let dst_w = i32::try_from(dst_desc.width).unwrap_or(i32::MAX);
    let dst_h = i32::try_from(dst_desc.height).unwrap_or(i32::MAX);
    let rx0 = dx1.max(0);
    let ry0 = dy1.max(0);
    let rx1 = dx2.min(dst_w);
    let ry1 = dy2.min(dst_h);
    if rx0 >= rx1 || ry0 >= ry1 {
        if !edges_val.is_null() {
            let mut edges = edges_val.as_int_vec_mut()?;
            if let Some(s) = edges.first_mut() {
                *s = 0;
            }
            if let Some(s) = edges.get_mut(1) {
                *s = 0;
            }
        }
        return Ok(None);
    }

    // Pad snapshot by 1px around [sx1..sx2, sy1..sy2] for bilinear/bicubic edge filtering.
    let pad = if txtype > 1 { 2 } else { 1 };
    let (patch_left, patch_top, src_snap) = src_desc.snapshot_argb_rect(
        sx1.saturating_sub(pad),
        sy1.saturating_sub(pad),
        (sx2 - sx1).saturating_add(pad * 2),
        (sy2 - sy1).saturating_add(pad * 2),
    )?;
    if src_snap.width == 0 || src_snap.height == 0 {
        return Ok(None);
    }

    let s_min_x = f64::from(sx1);
    let s_min_y = f64::from(sy1);
    let s_max_x = f64::from(sx2);
    let s_max_y = f64::from(sy2);
    let p_off_x = f64::from(patch_left);
    let p_off_y = f64::from(patch_top);

    let has_edges = !edges_val.is_null();
    let row_count = usize::try_from((dy2 - dy1).max(0)).unwrap_or(0);
    let mut row_spans: Vec<(i32, i32)> = if has_edges {
        vec![(0, 0); row_count]
    } else {
        Vec::new()
    };
    let dirty = Rect::new(
        rx0,
        ry0,
        (rx1 - rx0).cast_unsigned(),
        (ry1 - ry0).cast_unsigned(),
    );
    let mut row_buf = Vec::new();

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        if has_edges {
            for y in ry0..ry1 {
                let d_y = f64::from(y + offset_y) + 0.5;
                let origin_u = s_min_x + itx[2].mul_add(d_y, itx[4]);
                let origin_v = s_min_y + itx[3].mul_add(d_y, itx[5]);
                let mut r_min_x = i32::MAX;
                let mut r_max_x = i32::MIN;
                let mut run_start = rx0;
                row_buf.clear();
                for x in rx0..rx1 {
                    let d_x = f64::from(x + offset_x) + 0.5;
                    let sx = itx[0].mul_add(d_x, origin_u);
                    let sy = itx[1].mul_add(d_x, origin_v);
                    if sx >= s_min_x && sx < s_max_x && sy >= s_min_y && sy < s_max_y {
                        if row_buf.is_empty() {
                            run_start = x;
                        }
                        row_buf.push(src_snap.sample(sx - p_off_x, sy - p_off_y, txtype));
                        r_min_x = r_min_x.min(x);
                        r_max_x = r_max_x.max(x + 1);
                    } else if !row_buf.is_empty() {
                        writer.blend_argb_scanline(run_start, y, &row_buf, comp);
                        row_buf.clear();
                    }
                }
                if !row_buf.is_empty() {
                    writer.blend_argb_scanline(run_start, y, &row_buf, comp);
                    row_buf.clear();
                }
                if r_min_x < r_max_x
                    && let Ok(row_idx) = usize::try_from(y - dy1)
                    && let Some(slot) = row_spans.get_mut(row_idx)
                {
                    *slot = (r_min_x, r_max_x);
                }
            }
        } else {
            clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for y in cy0..cy1 {
                    let d_y = f64::from(y + offset_y) + 0.5;
                    let origin_u = s_min_x + itx[2].mul_add(d_y, itx[4]);
                    let origin_v = s_min_y + itx[3].mul_add(d_y, itx[5]);
                    let mut run_start = cx0;
                    row_buf.clear();
                    for x in cx0..cx1 {
                        let d_x = f64::from(x + offset_x) + 0.5;
                        let sx = itx[0].mul_add(d_x, origin_u);
                        let sy = itx[1].mul_add(d_x, origin_v);
                        if sx >= s_min_x && sx < s_max_x && sy >= s_min_y && sy < s_max_y {
                            if row_buf.is_empty() {
                                run_start = x;
                            }
                            row_buf.push(src_snap.sample(sx - p_off_x, sy - p_off_y, txtype));
                        } else if !row_buf.is_empty() {
                            writer.blend_argb_scanline(run_start, y, &row_buf, comp);
                            row_buf.clear();
                        }
                    }
                    if !row_buf.is_empty() {
                        writer.blend_argb_scanline(run_start, y, &row_buf, comp);
                        row_buf.clear();
                    }
                }
            });
        }
    })?;

    if has_edges {
        let first_non_empty = row_spans.iter().position(|&(a, b)| a < b);
        let last_non_empty = row_spans.iter().rposition(|&(a, b)| a < b);
        let mut edges = edges_val.as_int_vec_mut()?;
        if let (Some(first), Some(last)) = (first_non_empty, last_non_empty) {
            let y_min = dy1 + i32::try_from(first).unwrap_or(0);
            let y_max = dy1 + i32::try_from(last + 1).unwrap_or(0);
            if let Some(s) = edges.first_mut() {
                *s = y_min;
            }
            if let Some(s) = edges.get_mut(1) {
                *s = y_max;
            }
            for (rel_y, &(lx, rx)) in row_spans
                .get(first..=last)
                .unwrap_or_default()
                .iter()
                .enumerate()
            {
                let base = 2 + rel_y * 2;
                if let Some(s) = edges.get_mut(base) {
                    *s = lx;
                }
                if let Some(s) = edges.get_mut(base + 1) {
                    *s = rx;
                }
            }
        } else {
            if let Some(s) = edges.first_mut() {
                *s = 0;
            }
            if let Some(s) = edges.get_mut(1) {
                *s = 0;
            }
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_transform_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = transform(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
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
