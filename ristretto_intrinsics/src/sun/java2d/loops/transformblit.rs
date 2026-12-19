use crate::sun::java2d::software::rasterizer::{INTERP_BICUBIC, INTERP_BILINEAR};
use crate::sun::java2d::software::{
    ClipRegion, CompositeOp, SurfaceDesc, extract_affine_transform, invert_affine,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[inline]
fn cubic_weight_fixed10(d: f64) -> i32 {
    let x = d.abs();
    let w = if x < 1.0 {
        (1.5f64.mul_add(x, -2.5) * x).mul_add(x, 1.0)
    } else if x < 2.0 {
        (-0.5f64).mul_add(x, 2.5).mul_add(x, -4.0).mul_add(x, 2.0)
    } else {
        0.0
    };
    #[expect(clippy::cast_possible_truncation)]
    let fixed = (w * 1024.0).round() as i32;
    fixed
}

/// Fast axis-aligned scale blit for opaque `IntRgb` source surfaces (such as emulator VGA
/// framebuffers and opaque offscreen `BufferedImage`s). Uses precomputed X LUTs and integer
/// fixed-point nearest / bilinear / separable bicubic resampling with zero snapshot allocation.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]
fn transform_axis_aligned_opaque_rgb(
    src_desc: &SurfaceDesc,
    dst_desc: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    inv: [f64; 6],
    hint: i32,
    src_x: i32,
    src_y: i32,
    bounds: [i32; 4],
    dirty: Rect,
) -> Result<()> {
    let [rx0, ry0, rx1, ry1] = bounds;
    let src_data = src_desc.data_array.as_int_vec_ref()?;
    let src_w = i32::try_from(src_desc.width).unwrap_or(0);
    let src_h = i32::try_from(src_desc.height).unwrap_or(0);
    if src_w <= 0 || src_h <= 0 {
        return Ok(());
    }
    let min_src_x = f64::from(src_x.max(0));
    let min_src_y = f64::from(src_y.max(0));
    let max_src_x = f64::from(src_w);
    let max_src_y = f64::from(src_h);
    let max_col = src_w - 1;
    let max_row = src_h - 1;
    let direct_write = comp.is_opaque_src() || comp.is_full_src_over();
    let stride = src_desc.scanline_stride;
    let base_off = src_desc.base_offset;

    let mut row_buf: Vec<u32> = Vec::new();

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            // Find exact inclusive destination X range [vx0, vx1) that maps into valid source X.
            let mut vx0 = cx1;
            let mut vx1 = cx0;
            for x in cx0..cx1 {
                let sx = f64::mul_add(inv[0], f64::from(x) + 0.5, inv[4]) + f64::from(src_x);
                if sx >= min_src_x && sx < max_src_x {
                    if x < vx0 {
                        vx0 = x;
                    }
                    vx1 = x + 1;
                }
            }
            if vx0 >= vx1 {
                return;
            }
            let span_len = usize::try_from(vx1 - vx0).unwrap_or(0);
            row_buf.resize(span_len, 0);

            match hint {
                INTERP_BILINEAR => {
                    let mut x_taps: Vec<(usize, usize, u32)> = Vec::with_capacity(span_len);
                    for x in vx0..vx1 {
                        let sx =
                            f64::mul_add(inv[0], f64::from(x) + 0.5, inv[4]) + f64::from(src_x);
                        let pos_x = sx - 0.5;
                        #[expect(clippy::cast_possible_truncation)]
                        let x0 = pos_x.floor() as i32;
                        let frac = (pos_x - f64::from(x0)).clamp(0.0, 1.0);
                        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let wx = frac.mul_add(256.0, 0.5) as u32;
                        let c0 = usize::try_from(x0.clamp(0, max_col)).unwrap_or(0);
                        let c1 = usize::try_from((x0 + 1).clamp(0, max_col)).unwrap_or(0);
                        x_taps.push((c0, c1, wx));
                    }
                    for y in cy0..cy1 {
                        let sy =
                            f64::mul_add(inv[3], f64::from(y) + 0.5, inv[5]) + f64::from(src_y);
                        if sy < min_src_y || sy >= max_src_y {
                            continue;
                        }
                        let pos_y = sy - 0.5;
                        #[expect(clippy::cast_possible_truncation)]
                        let y0 = pos_y.floor() as i32;
                        let frac_y = (pos_y - f64::from(y0)).clamp(0.0, 1.0);
                        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let wy = frac_y.mul_add(256.0, 0.5) as u32;
                        let wy0 = 256 - wy;
                        let r0_idx = usize::try_from(y0.clamp(0, max_row)).unwrap_or(0);
                        let r1_idx = usize::try_from((y0 + 1).clamp(0, max_row)).unwrap_or(0);
                        let Some(row0) = src_data.get(
                            base_off + r0_idx * stride..base_off + r0_idx * stride + src_desc.width,
                        ) else {
                            continue;
                        };
                        let Some(row1) = src_data.get(
                            base_off + r1_idx * stride..base_off + r1_idx * stride + src_desc.width,
                        ) else {
                            continue;
                        };
                        for (dst_px, &(c0, c1, wx)) in row_buf.iter_mut().zip(x_taps.iter()) {
                            let wx0 = 256 - wx;
                            let p00 = row0[c0].cast_unsigned();
                            let p10 = row0[c1].cast_unsigned();
                            let p01 = row1[c0].cast_unsigned();
                            let p11 = row1[c1].cast_unsigned();
                            let rb0 = ((p00 & 0x00FF_00FF) * wx0 + (p10 & 0x00FF_00FF) * wx) >> 8;
                            let g0 = (((p00 >> 8) & 0xFF) * wx0 + ((p10 >> 8) & 0xFF) * wx) >> 8;
                            let rb1 = ((p01 & 0x00FF_00FF) * wx0 + (p11 & 0x00FF_00FF) * wx) >> 8;
                            let g1 = (((p01 >> 8) & 0xFF) * wx0 + ((p11 >> 8) & 0xFF) * wx) >> 8;
                            let rb = ((rb0 & 0x00FF_00FF) * wy0 + (rb1 & 0x00FF_00FF) * wy) >> 8;
                            let g = (g0 * wy0 + g1 * wy) >> 8;
                            *dst_px = 0xFF00_0000 | (rb & 0x00FF_00FF) | ((g & 0xFF) << 8);
                        }
                        if direct_write {
                            writer.write_argb_scanline(vx0, y, &row_buf);
                        } else {
                            writer.blend_argb_scanline(vx0, y, &row_buf, comp);
                        }
                    }
                }
                INTERP_BICUBIC => {
                    // Precompute 4-tap horizontal cubic weights once per clip rect, then cache
                    // horizontally-filtered source rows across adjacent destination scanlines.
                    let mut x_taps: Vec<([usize; 4], [i32; 4])> = Vec::with_capacity(span_len);
                    for x in vx0..vx1 {
                        let sx =
                            f64::mul_add(inv[0], f64::from(x) + 0.5, inv[4]) + f64::from(src_x);
                        let pos_x = sx - 0.5;
                        #[expect(clippy::cast_possible_truncation)]
                        let x0 = pos_x.floor() as i32;
                        let tx = pos_x - f64::from(x0);
                        let cols = [
                            usize::try_from((x0 - 1).clamp(0, max_col)).unwrap_or(0),
                            usize::try_from(x0.clamp(0, max_col)).unwrap_or(0),
                            usize::try_from((x0 + 1).clamp(0, max_col)).unwrap_or(0),
                            usize::try_from((x0 + 2).clamp(0, max_col)).unwrap_or(0),
                        ];
                        let w = [
                            cubic_weight_fixed10(1.0 + tx),
                            cubic_weight_fixed10(tx),
                            cubic_weight_fixed10(1.0 - tx),
                            cubic_weight_fixed10(2.0 - tx),
                        ];
                        x_taps.push((cols, w));
                    }
                    // 4-slot cache of horizontally filtered source rows (packed R, G, B in 10-bit fixed).
                    let mut cache_rows: [i32; 4] = [i32::MIN; 4];
                    let mut cache_rgb: [Vec<[i32; 3]>; 4] = [
                        vec![[0; 3]; span_len],
                        vec![[0; 3]; span_len],
                        vec![[0; 3]; span_len],
                        vec![[0; 3]; span_len],
                    ];

                    for y in cy0..cy1 {
                        let sy =
                            f64::mul_add(inv[3], f64::from(y) + 0.5, inv[5]) + f64::from(src_y);
                        if sy < min_src_y || sy >= max_src_y {
                            continue;
                        }
                        let pos_y = sy - 0.5;
                        #[expect(clippy::cast_possible_truncation)]
                        let y0 = pos_y.floor() as i32;
                        let ty = pos_y - f64::from(y0);
                        let wy = [
                            cubic_weight_fixed10(1.0 + ty),
                            cubic_weight_fixed10(ty),
                            cubic_weight_fixed10(1.0 - ty),
                            cubic_weight_fixed10(2.0 - ty),
                        ];
                        let rows = [
                            (y0 - 1).clamp(0, max_row),
                            y0.clamp(0, max_row),
                            (y0 + 1).clamp(0, max_row),
                            (y0 + 2).clamp(0, max_row),
                        ];
                        for &sy_clamped in &rows {
                            let slot = usize::try_from(sy_clamped & 3).unwrap_or(0);
                            if cache_rows[slot] == sy_clamped {
                                continue;
                            }
                            cache_rows[slot] = sy_clamped;
                            let r_idx = usize::try_from(sy_clamped).unwrap_or(0);
                            let Some(src_row) = src_data.get(
                                base_off + r_idx * stride
                                    ..base_off + r_idx * stride + src_desc.width,
                            ) else {
                                continue;
                            };
                            let dst_h = &mut cache_rgb[slot];
                            for (out, &(cols, w)) in dst_h.iter_mut().zip(x_taps.iter()) {
                                let p0 = src_row[cols[0]].cast_unsigned();
                                let p1 = src_row[cols[1]].cast_unsigned();
                                let p2 = src_row[cols[2]].cast_unsigned();
                                let p3 = src_row[cols[3]].cast_unsigned();
                                let r = (((p0 >> 16) & 0xFF).cast_signed() * w[0]
                                    + ((p1 >> 16) & 0xFF).cast_signed() * w[1]
                                    + ((p2 >> 16) & 0xFF).cast_signed() * w[2]
                                    + ((p3 >> 16) & 0xFF).cast_signed() * w[3])
                                    >> 2;
                                let g = (((p0 >> 8) & 0xFF).cast_signed() * w[0]
                                    + ((p1 >> 8) & 0xFF).cast_signed() * w[1]
                                    + ((p2 >> 8) & 0xFF).cast_signed() * w[2]
                                    + ((p3 >> 8) & 0xFF).cast_signed() * w[3])
                                    >> 2;
                                let b = ((p0 & 0xFF).cast_signed() * w[0]
                                    + (p1 & 0xFF).cast_signed() * w[1]
                                    + (p2 & 0xFF).cast_signed() * w[2]
                                    + (p3 & 0xFF).cast_signed() * w[3])
                                    >> 2;
                                *out = [r, g, b];
                            }
                        }
                        let s0 = usize::try_from(rows[0] & 3).unwrap_or(0);
                        let s1 = usize::try_from(rows[1] & 3).unwrap_or(0);
                        let s2 = usize::try_from(rows[2] & 3).unwrap_or(0);
                        let s3 = usize::try_from(rows[3] & 3).unwrap_or(0);
                        let [wy0, wy1, wy2, wy3] = wy;
                        for x in 0..span_len {
                            let c0 = cache_rgb[s0][x];
                            let c1 = cache_rgb[s1][x];
                            let c2 = cache_rgb[s2][x];
                            let c3 = cache_rgb[s3][x];
                            let r = ((c0[0] * wy0
                                + c1[0] * wy1
                                + c2[0] * wy2
                                + c3[0] * wy3
                                + (1 << 17))
                                >> 18)
                                .clamp(0, 255)
                                .cast_unsigned();
                            let g = ((c0[1] * wy0
                                + c1[1] * wy1
                                + c2[1] * wy2
                                + c3[1] * wy3
                                + (1 << 17))
                                >> 18)
                                .clamp(0, 255)
                                .cast_unsigned();
                            let b = ((c0[2] * wy0
                                + c1[2] * wy1
                                + c2[2] * wy2
                                + c3[2] * wy3
                                + (1 << 17))
                                >> 18)
                                .clamp(0, 255)
                                .cast_unsigned();
                            row_buf[x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                        }
                        if direct_write {
                            writer.write_argb_scanline(vx0, y, &row_buf);
                        } else {
                            writer.blend_argb_scanline(vx0, y, &row_buf, comp);
                        }
                    }
                }
                _ => {
                    let mut sx_lut: Vec<usize> = Vec::with_capacity(span_len);
                    for x in vx0..vx1 {
                        let sx =
                            f64::mul_add(inv[0], f64::from(x) + 0.5, inv[4]) + f64::from(src_x);
                        #[expect(clippy::cast_possible_truncation)]
                        let col = (sx.floor() as i32).clamp(0, max_col);
                        sx_lut.push(usize::try_from(col).unwrap_or(0));
                    }
                    for y in cy0..cy1 {
                        let sy =
                            f64::mul_add(inv[3], f64::from(y) + 0.5, inv[5]) + f64::from(src_y);
                        if sy < min_src_y || sy >= max_src_y {
                            continue;
                        }
                        #[expect(clippy::cast_possible_truncation)]
                        let row = (sy.floor() as i32).clamp(0, max_row);
                        let r_idx = usize::try_from(row).unwrap_or(0);
                        let Some(src_row) = src_data.get(
                            base_off + r_idx * stride..base_off + r_idx * stride + src_desc.width,
                        ) else {
                            continue;
                        };
                        for (dst_px, &col) in row_buf.iter_mut().zip(sx_lut.iter()) {
                            *dst_px = src_row[col].cast_unsigned() | 0xFF00_0000;
                        }
                        if direct_write {
                            writer.write_argb_scanline(vx0, y, &row_buf);
                        } else {
                            writer.blend_argb_scanline(vx0, y, &row_buf, comp);
                        }
                    }
                }
            }
        });
    })
}

/// Maps the 4 corners of destination rect `[rx0, ry0, rx1, ry1]` through `inv` into source space
/// with a 2px filter margin, returning `(col0, row0, width, height)`.
fn source_patch_rect(
    bounds: [i32; 4],
    inv: [f64; 6],
    src_x: i32,
    src_y: i32,
) -> (i32, i32, i32, i32) {
    let [rx0, ry0, rx1, ry1] = bounds;
    let corners = [
        (f64::from(rx0) + 0.5, f64::from(ry0) + 0.5),
        (f64::from(rx1) - 0.5, f64::from(ry0) + 0.5),
        (f64::from(rx0) + 0.5, f64::from(ry1) - 0.5),
        (f64::from(rx1) - 0.5, f64::from(ry1) - 0.5),
    ];
    let mut s_min_x = f64::INFINITY;
    let mut s_min_y = f64::INFINITY;
    let mut s_max_x = f64::NEG_INFINITY;
    let mut s_max_y = f64::NEG_INFINITY;
    for (dx, dy) in corners {
        let sx = f64::mul_add(inv[2], dy, inv[0] * dx) + inv[4] + f64::from(src_x);
        let sy = f64::mul_add(inv[3], dy, inv[1] * dx) + inv[5] + f64::from(src_y);
        s_min_x = s_min_x.min(sx);
        s_min_y = s_min_y.min(sy);
        s_max_x = s_max_x.max(sx);
        s_max_y = s_max_y.max(sy);
    }
    #[expect(clippy::cast_possible_truncation)]
    let col0 = (s_min_x.floor() as i32).saturating_sub(2);
    #[expect(clippy::cast_possible_truncation)]
    let row0 = (s_min_y.floor() as i32).saturating_sub(2);
    #[expect(clippy::cast_possible_truncation)]
    let col1 = (s_max_x.ceil() as i32).saturating_add(2);
    #[expect(clippy::cast_possible_truncation)]
    let row1 = (s_max_y.ceil() as i32).saturating_add(2);
    (
        col0,
        row0,
        col1.saturating_sub(col0),
        row1.saturating_sub(row0),
    )
}

#[intrinsic_method(
    "sun/java2d/loops/TransformBlit.Transform(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;Ljava/awt/geom/AffineTransform;IIIIIII)V",
    Any
)]
#[expect(clippy::too_many_lines)]
pub fn transform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dst_y = parameters.pop_int()?;
    let dst_x = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let hint = parameters.pop_int()?;
    let at_val = parameters.pop()?;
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
    let at = extract_affine_transform(&at_val);
    let Some(inv) = invert_affine(at) else {
        return Ok(None);
    };
    let comp = CompositeOp::from_composite_value(&comp_val);
    let Some((bounds @ [rx0, ry0, rx1, ry1], dirty)) = clip.clipped_bounds(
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
        let axis_aligned = at[1].abs() < 1e-6 && at[2].abs() < 1e-6 && at[0] > 0.0 && at[3] > 0.0;
        if axis_aligned
            && (at[0] - 1.0).abs() < 1e-6
            && (at[3] - 1.0).abs() < 1e-6
            && (at[4] - at[4].round()).abs() < 1e-6
            && (at[5] - at[5].round()).abs() < 1e-6
        {
            #[expect(clippy::cast_possible_truncation)]
            let tx = at[4].round() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let ty = at[5].round() as i32;
            super::blit::blit_int_direct(
                &src_desc,
                &dst_desc,
                src_is_argb,
                &clip,
                comp,
                src_x,
                src_y,
                tx,
                ty,
                bounds,
                dirty,
            )?;
            return Ok(None);
        }
        if axis_aligned && !src_is_argb {
            transform_axis_aligned_opaque_rgb(
                &src_desc, &dst_desc, &clip, comp, inv, hint, src_x, src_y, bounds, dirty,
            )?;
            return Ok(None);
        }
    }

    let (col0, row0, patch_w, patch_h) = source_patch_rect(bounds, inv, src_x, src_y);
    let (patch_left, patch_top, src_snap) =
        src_desc.snapshot_argb_rect(col0, row0, patch_w, patch_h)?;
    if src_snap.width == 0 || src_snap.height == 0 {
        return Ok(None);
    }
    let min_src_x = f64::from(src_x.max(0));
    let min_src_y = f64::from(src_y.max(0));
    let max_src_x = f64::from(i32::try_from(src_desc.width).unwrap_or(0));
    let max_src_y = f64::from(i32::try_from(src_desc.height).unwrap_or(0));
    let off_x = f64::from(patch_left);
    let off_y = f64::from(patch_top);
    let mut row_buf: Vec<u32> = Vec::with_capacity(usize::try_from(rx1 - rx0).unwrap_or(0));

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for y in cy0..cy1 {
                let dy = f64::from(y) + 0.5;
                let base_u = f64::mul_add(inv[2], dy, inv[4]) + f64::from(src_x);
                let base_v = f64::mul_add(inv[3], dy, inv[5]) + f64::from(src_y);
                let mut run_start = cx0;
                row_buf.clear();
                for x in cx0..cx1 {
                    let dx = f64::from(x) + 0.5;
                    let sx = f64::mul_add(inv[0], dx, base_u);
                    let sy = f64::mul_add(inv[1], dx, base_v);
                    if sx >= min_src_x && sx < max_src_x && sy >= min_src_y && sy < max_src_y {
                        if row_buf.is_empty() {
                            run_start = x;
                        }
                        row_buf.push(src_snap.sample(sx - off_x, sy - off_y, hint));
                    } else if !row_buf.is_empty() {
                        writer.blend_argb_scanline(run_start, y, &row_buf, comp);
                        row_buf.clear();
                    }
                }
                if !row_buf.is_empty() {
                    writer.blend_argb_scanline(run_start, y, &row_buf, comp);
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
    async fn translated_blit_respects_the_destination_clip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let image_class = "java/awt/image/BufferedImage";
        let src = vm
            .object(image_class, "III", &[4, 2, 2].map(Value::Int))
            .await?;
        let dst = vm
            .object(image_class, "III", &[4, 2, 2].map(Value::Int))
            .await?;
        for (x, rgb) in [(0, 0xffff_0000u32), (1, 0xff00_ff00), (2, 0xff00_00ff)] {
            vm.invoke(
                image_class,
                "setRGB(III)V",
                &[
                    src.clone(),
                    Value::Int(x),
                    Value::Int(0),
                    Value::Int(rgb.cast_signed()),
                ],
            )
            .await?;
        }
        let create_data = "createData(Ljava/awt/image/BufferedImage;)Lsun/java2d/SurfaceData;";
        let src_data = vm
            .try_invoke("sun/awt/image/BufImgSurfaceData", create_data, &[src])
            .await?;
        let dst_data = vm
            .try_invoke(
                "sun/awt/image/BufImgSurfaceData",
                create_data,
                std::slice::from_ref(&dst),
            )
            .await?;
        let clip = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYWH(IIII)Lsun/java2d/pipe/Region;",
                &[1, 0, 2, 1].map(Value::Int),
            )
            .await?;
        let translate = vm
            .try_invoke(
                "java/awt/geom/AffineTransform",
                "getTranslateInstance(DD)Ljava/awt/geom/AffineTransform;",
                &[1.0, 0.0].map(Value::Double),
            )
            .await?;
        transform(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                src_data,
                dst_data,
                Value::Object(None),
                clip,
                translate,
                Value::Int(1),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(2),
            ]),
        )?;
        let mut pixels = Vec::new();
        for y in 0..2 {
            for x in 0..4 {
                let pixel = vm
                    .try_invoke(
                        image_class,
                        "getRGB(II)I",
                        &[dst.clone(), Value::Int(x), Value::Int(y)],
                    )
                    .await?;
                pixels.push(pixel.as_i32()?.cast_unsigned());
            }
        }
        assert_eq!(pixels, [0, 0xffff_0000, 0xff00_ff00, 0, 0, 0, 0, 0]);
        Ok(())
    }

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
