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

    let has_edges = !edges_val.is_null();
    let dirty = Rect::new(
        rx0,
        ry0,
        (rx1 - rx0).cast_unsigned(),
        (ry1 - ry0).cast_unsigned(),
    );

    // Zero-allocation 1:1 integer-translation fast path: sampling an axis-aligned pixel center
    // `(src_col + 0.5, src_row + 0.5)` produces the exact source pixel under every interpolation
    // mode (nearest, bilinear, and bicubic), avoiding a full snapshot and 16-tap filtering.
    if (itx[0] - 1.0).abs() < 1e-6
        && (itx[3] - 1.0).abs() < 1e-6
        && itx[1].abs() < 1e-6
        && itx[2].abs() < 1e-6
        && (itx[4] - itx[4].round()).abs() < 1e-6
        && (itx[5] - itx[5].round()).abs() < 1e-6
        && let Some(src_is_argb) = src_desc.can_direct_read_int_for(&dst_desc)
    {
        #[expect(clippy::cast_possible_truncation)]
        let shift_x = sx1
            .saturating_add(offset_x)
            .saturating_add(itx[4].round() as i32);
        #[expect(clippy::cast_possible_truncation)]
        let shift_y = sy1
            .saturating_add(offset_y)
            .saturating_add(itx[5].round() as i32);
        let x_lo = rx0.max(sx1.saturating_sub(shift_x));
        let x_hi = rx1.min(sx2.saturating_sub(shift_x));
        let y_lo = ry0.max(sy1.saturating_sub(shift_y));
        let y_hi = ry1.min(sy2.saturating_sub(shift_y));
        if x_lo < x_hi && y_lo < y_hi {
            if has_edges {
                let src_data = src_desc.data_array.as_int_vec_ref()?;
                let src_w = i32::try_from(src_desc.width).unwrap_or(0);
                let src_h = i32::try_from(src_desc.height).unwrap_or(0);
                let col_lo = x_lo.max(-shift_x);
                let col_hi = x_hi.min(src_w.saturating_sub(shift_x));
                let row_lo = y_lo.max(-shift_y);
                let row_hi = y_hi.min(src_h.saturating_sub(shift_y));
                if col_lo < col_hi && row_lo < row_hi {
                    let span_len = usize::try_from(col_hi - col_lo).unwrap_or(0);
                    let src_col0 = usize::try_from(col_lo + shift_x).unwrap_or(0);
                    let fast_dirty = Rect::new(
                        col_lo,
                        row_lo,
                        (col_hi - col_lo).cast_unsigned(),
                        (row_hi - row_lo).cast_unsigned(),
                    );
                    dst_desc.with_writer_dirty(Some(fast_dirty), |writer| {
                        for y in row_lo..row_hi {
                            let sy = usize::try_from(y + shift_y).unwrap_or(0);
                            let row_base =
                                src_desc.base_offset + sy * src_desc.scanline_stride + src_col0;
                            if let Some(src_row) = src_data.get(row_base..row_base + span_len) {
                                writer.blit_int_row(col_lo, y, src_is_argb, src_row, comp);
                            }
                        }
                    })?;
                    let mut edges = edges_val.as_int_vec_mut()?;
                    if let Some(s) = edges.first_mut() {
                        *s = row_lo;
                    }
                    if let Some(s) = edges.get_mut(1) {
                        *s = row_hi;
                    }
                    for rel_y in 0..usize::try_from(row_hi - row_lo).unwrap_or(0) {
                        let base = 2 + rel_y * 2;
                        if let Some(s) = edges.get_mut(base) {
                            *s = col_lo;
                        }
                        if let Some(s) = edges.get_mut(base + 1) {
                            *s = col_hi;
                        }
                    }
                    return Ok(None);
                }
            } else {
                let fast_dirty = Rect::new(
                    x_lo,
                    y_lo,
                    (x_hi - x_lo).cast_unsigned(),
                    (y_hi - y_lo).cast_unsigned(),
                );
                super::blit::blit_int_direct(
                    &src_desc,
                    &dst_desc,
                    src_is_argb,
                    &clip,
                    comp,
                    sx1,
                    sy1,
                    sx1.saturating_sub(shift_x),
                    sy1.saturating_sub(shift_y),
                    [x_lo, y_lo, x_hi, y_hi],
                    fast_dirty,
                )?;
                return Ok(None);
            }
        }
        if has_edges {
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

    let row_count = usize::try_from((dy2 - dy1).max(0)).unwrap_or(0);
    let mut row_spans: Vec<(i32, i32)> = if has_edges {
        vec![(0, 0); row_count]
    } else {
        Vec::new()
    };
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

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_transform_fast_general_and_edge_paths() -> Result<()> {
        use ristretto_classloader::Reference;
        use ristretto_types::VM;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let make_sd = |w: i32, h: i32| {
            let vm = vm.clone();
            async move {
                let bi = vm
                    .object(
                        "java/awt/image/BufferedImage",
                        "III",
                        &[Value::Int(w), Value::Int(h), Value::Int(2)],
                    )
                    .await?;
                vm.try_invoke(
                    "sun/awt/image/BufImgSurfaceData",
                    "createData(Ljava/awt/image/BufferedImage;)Lsun/java2d/SurfaceData;",
                    &[bi],
                )
                .await
            }
        };

        let src_sd = make_sd(4, 4).await?;
        let dst_sd = make_sd(6, 6).await?;
        let edges = Value::try_new_object_async(gc, Reference::from(vec![-1i32; 20])).await?;

        // 1. Null src with non-null edges -> resets edges[0..2] = 0 (lines 47-53)
        transform(
            thread.clone(),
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
                edges.clone(),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(edges.as_int_vec_ref()?.get(..2), Some([0, 0].as_slice()));

        // 2. Invalid SurfaceData objects -> early returns (lines 60, 63)
        let dummy_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        for (s, d) in [
            (dummy_obj.clone(), dst_sd.clone()),
            (src_sd.clone(), dummy_obj),
        ] {
            transform(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    s,
                    d,
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(4),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(4),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?;
        }

        // 3. Empty ClipRegion (line 67)
        let empty_clip = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYXY(IIII)Lsun/java2d/pipe/Region;",
                &[Value::Int(5), Value::Int(5), Value::Int(5), Value::Int(5)],
            )
            .await?;
        transform(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                src_sd.clone(),
                dst_sd.clone(),
                Value::Object(None),
                empty_clip,
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;

        // 4. Out-of-bounds dst rect (dx1=10..dx2=12) with non-null edges (lines 81-87)
        transform(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                src_sd.clone(),
                dst_sd.clone(),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(10),
                Value::Int(10),
                Value::Int(12),
                Value::Int(12),
                edges.clone(),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(edges.as_int_vec_ref()?.get(..2), Some([0, 0].as_slice()));

        // 5. Fast 1:1 integer-translation path WITH edges (overlapping -> lines 147-167)
        let id_tx = thread
            .object("java/awt/geom/AffineTransform", "", &[] as &[Value])
            .await?;
        transform(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                src_sd.clone(),
                dst_sd.clone(),
                Value::Object(None),
                Value::Object(None),
                id_tx.clone(),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                edges.clone(),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(edges.as_int_vec_ref()?.get(..2), Some([0, 4].as_slice()));

        // 6. Fast 1:1 path with non-overlapping offset AND edges (lines 191-200)
        transform(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                src_sd.clone(),
                dst_sd.clone(),
                Value::Object(None),
                Value::Object(None),
                id_tx,
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                edges.clone(),
                Value::Int(20),
                Value::Int(20),
            ]),
        )?;
        assert_eq!(edges.as_int_vec_ref()?.get(..2), Some([0, 0].as_slice()));

        // 7. General (scaled/rotated) path WITH edges: both overlapping (lines 257-324)
        //    and out-of-source (lines 326-331)
        let scale_tx = vm
            .try_invoke(
                "java/awt/geom/AffineTransform",
                "getScaleInstance(DD)Ljava/awt/geom/AffineTransform;",
                &[Value::Double(0.5), Value::Double(0.5)],
            )
            .await?;
        transform(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                src_sd.clone(),
                dst_sd.clone(),
                Value::Object(None),
                Value::Object(None),
                scale_tx.clone(),
                Value::Int(1), // bilinear
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(0),
                Value::Int(0),
                Value::Int(6),
                Value::Int(6),
                edges.clone(),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        // Also general path with non-empty row_buf flush at row end (with a clip smaller than dst)
        let clip_rect = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYXY(IIII)Lsun/java2d/pipe/Region;",
                &[Value::Int(1), Value::Int(1), Value::Int(5), Value::Int(5)],
            )
            .await?;
        transform(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                src_sd.clone(),
                dst_sd.clone(),
                Value::Object(None),
                clip_rect,
                scale_tx.clone(),
                Value::Int(2), // bicubic
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(0),
                Value::Int(0),
                Value::Int(6),
                Value::Int(6),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        // General path with edges where mapped coords fall completely outside src (lines 326-331)
        let far_tx = vm
            .try_invoke(
                "java/awt/geom/AffineTransform",
                "getTranslateInstance(DD)Ljava/awt/geom/AffineTransform;",
                &[Value::Double(50.5), Value::Double(50.5)],
            )
            .await?;
        transform(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                src_sd,
                dst_sd,
                Value::Object(None),
                Value::Object(None),
                far_tx,
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                edges.clone(),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(edges.as_int_vec_ref()?.get(..2), Some([0, 0].as_slice()));
        Ok(())
    }
}
