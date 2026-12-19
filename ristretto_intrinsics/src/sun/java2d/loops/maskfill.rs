use crate::sun::java2d::software::rasterizer::{
    offset_parallelogram, parallelogram_aa_coverage, parallelogram_bounds,
};
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc, SurfaceWriter};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[inline]
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn axis_coverage_u8(lo: f64, hi: f64) -> u8 {
    let cov = (hi - lo).clamp(0.0, 1.0);
    f64::mul_add(cov, 255.0, 0.5) as u8
}

fn fill_aa_pgram_axis_aligned(
    writer: &mut SurfaceWriter<'_>,
    ctx: &Sg2dDrawContext,
    bounds: [i32; 4],
    axis_bounds: [f64; 4],
) {
    let [rx0, ry0, rx1, ry1] = bounds;
    let [ax0, ax1, ay0, ay1] = axis_bounds;
    #[expect(clippy::cast_possible_truncation)]
    let core_left = ax0.ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let core_right = ax1.floor() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let core_top = ay0.ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let core_bottom = ay1.floor() as i32;

    let has_core = core_left < core_right && core_top < core_bottom;
    if has_core {
        writer.fill_rect_clipped(
            &ctx.clip,
            core_left,
            core_top,
            core_right - core_left,
            core_bottom - core_top,
            ctx.color_argb,
            ctx.composite,
        );
        // Integer-aligned rectangles are 100% covered by the core fill; skip the border scan.
        if (f64::from(core_left) - ax0).abs() <= f64::EPSILON
            && (f64::from(core_right) - ax1).abs() <= f64::EPSILON
            && (f64::from(core_top) - ay0).abs() <= f64::EPSILON
            && (f64::from(core_bottom) - ay1).abs() <= f64::EPSILON
        {
            return;
        }
    }
    let blend_span = |writer: &mut SurfaceWriter<'_>, py: i32, cov_y: u8, sx0: i32, sx1: i32| {
        for px in sx0..sx1 {
            let fx = f64::from(px);
            let cov_x = axis_coverage_u8(ax0.max(fx), ax1.min(fx + 1.0));
            let cov = if cov_x == 255 {
                cov_y
            } else if cov_y == 255 {
                cov_x
            } else {
                #[expect(clippy::cast_possible_truncation)]
                {
                    ((u32::from(cov_x) * u32::from(cov_y) + 127) / 255) as u8
                }
            };
            if cov != 0 {
                writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, cov);
            }
        }
    };
    ctx.clip
        .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for py in cy0..cy1 {
                let fy = f64::from(py);
                let cov_y = axis_coverage_u8(ay0.max(fy), ay1.min(fy + 1.0));
                if cov_y == 0 {
                    continue;
                }
                if has_core && py >= core_top && py < core_bottom {
                    let left_end = core_left.min(cx1);
                    if cx0 < left_end {
                        blend_span(writer, py, cov_y, cx0, left_end);
                    }
                    let right_start = core_right.max(cx0);
                    if right_start < cx1 {
                        blend_span(writer, py, cov_y, right_start, cx1);
                    }
                } else {
                    blend_span(writer, py, cov_y, cx0, cx1);
                }
            }
        });
}

fn draw_aa_pgram_axis_aligned_hollow(
    writer: &mut SurfaceWriter<'_>,
    ctx: &Sg2dDrawContext,
    bounds: [i32; 4],
    outer_bounds: [f64; 4],
    inner_bounds: [f64; 4],
) {
    let [rx0, ry0, rx1, ry1] = bounds;
    let [ox0, ox1, oy0, oy1] = outer_bounds;
    let [ix0, ix1, iy0, iy1] = inner_bounds;
    #[expect(clippy::cast_possible_truncation)]
    let hole_left = ix0.ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let hole_right = ix1.floor() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let hole_top = iy0.ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let hole_bottom = iy1.floor() as i32;
    let has_hole = hole_left < hole_right && hole_top < hole_bottom;

    let blend_span =
        |writer: &mut SurfaceWriter<'_>, py: i32, out_y: u8, in_y: u8, sx0: i32, sx1: i32| {
            for px in sx0..sx1 {
                let fx = f64::from(px);
                let out_x = axis_coverage_u8(ox0.max(fx), ox1.min(fx + 1.0));
                let outer_cov = if out_x == 255 {
                    out_y
                } else if out_y == 255 {
                    out_x
                } else {
                    #[expect(clippy::cast_possible_truncation)]
                    {
                        ((u32::from(out_x) * u32::from(out_y) + 127) / 255) as u8
                    }
                };
                if outer_cov == 0 {
                    continue;
                }
                let cov = if in_y == 0 {
                    outer_cov
                } else {
                    let in_x = axis_coverage_u8(ix0.max(fx), ix1.min(fx + 1.0));
                    let inner_cov = if in_x == 255 {
                        in_y
                    } else if in_y == 255 {
                        in_x
                    } else {
                        #[expect(clippy::cast_possible_truncation)]
                        {
                            ((u32::from(in_x) * u32::from(in_y) + 127) / 255) as u8
                        }
                    };
                    outer_cov.saturating_sub(inner_cov)
                };
                if cov != 0 {
                    writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, cov);
                }
            }
        };

    ctx.clip
        .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for py in cy0..cy1 {
                let fy = f64::from(py);
                let out_y = axis_coverage_u8(oy0.max(fy), oy1.min(fy + 1.0));
                if out_y == 0 {
                    continue;
                }
                let in_y = axis_coverage_u8(iy0.max(fy), iy1.min(fy + 1.0));
                if has_hole && py >= hole_top && py < hole_bottom {
                    let left_end = hole_left.min(cx1);
                    if cx0 < left_end {
                        blend_span(writer, py, out_y, in_y, cx0, left_end);
                    }
                    let right_start = hole_right.max(cx0);
                    if right_start < cx1 {
                        blend_span(writer, py, out_y, in_y, right_start, cx1);
                    }
                } else {
                    blend_span(writer, py, out_y, in_y, cx0, cx1);
                }
            }
        });
}

fn axis_aligned_rect(p: [f64; 6]) -> [f64; 4] {
    let [rx, ry, first_x, first_y, second_x, second_y] = p;
    if first_y == 0.0 && second_x == 0.0 {
        [
            rx.min(rx + first_x),
            rx.max(rx + first_x),
            ry.min(ry + second_y),
            ry.max(ry + second_y),
        ]
    } else {
        [
            rx.min(rx + second_x),
            rx.max(rx + second_x),
            ry.min(ry + first_y),
            ry.max(ry + first_y),
        ]
    }
}

fn draw_aa_pgram_general(
    writer: &mut SurfaceWriter<'_>,
    ctx: &Sg2dDrawContext,
    bounds: [i32; 4],
    outer: [f64; 6],
    inner: [f64; 6],
    solid_fill: bool,
) {
    let [rx0, ry0, rx1, ry1] = bounds;
    ctx.clip
        .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for py in cy0..cy1 {
                for px in cx0..cx1 {
                    let outer_cov = parallelogram_aa_coverage(
                        px, py, outer[0], outer[1], outer[2], outer[3], outer[4], outer[5],
                    );
                    if outer_cov == 0 {
                        continue;
                    }
                    let cov = if solid_fill {
                        outer_cov
                    } else {
                        let inner_cov = parallelogram_aa_coverage(
                            px, py, inner[0], inner[1], inner[2], inner[3], inner[4], inner[5],
                        );
                        outer_cov.saturating_sub(inner_cov)
                    };
                    if cov != 0 {
                        writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, cov);
                    }
                }
            }
        });
}

#[intrinsic_method(
    "sun/java2d/loops/MaskFill.DrawAAPgram(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;Ljava/awt/Composite;DDDDDDDD)V",
    Any
)]
pub fn draw_aa_pgram<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let lw2 = parameters.pop_double()?;
    let lw1 = parameters.pop_double()?;
    let dy2 = parameters.pop_double()?;
    let dx2 = parameters.pop_double()?;
    let dy1 = parameters.pop_double()?;
    let dx1 = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let comp_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if sg2d.is_null() || s_data.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let ctx = Sg2dDrawContext::from_sg2d(&sg2d, Some(&comp_val))?;
    if ctx.clip.is_empty() {
        return Ok(None);
    }

    let shape = [x, y, dx1, dy1, dx2, dy2];
    let outer = offset_parallelogram(shape, lw1, lw2);
    let inner = offset_parallelogram(shape, -lw1, -lw2);
    let solid_fill = lw1 >= 1.0 || lw2 >= 1.0;

    let [bx0, by0, bx1, by1] =
        parallelogram_bounds(outer[0], outer[1], outer[2], outer[3], outer[4], outer[5]);
    let Some((bounds, dirty)) =
        ctx.clip
            .clipped_bounds(bx0, by0, bx1, by1, dst_desc.width, dst_desc.height)
    else {
        return Ok(None);
    };

    let axis_aligned = (dy1 == 0.0 && dx2 == 0.0) || (dx1 == 0.0 && dy2 == 0.0);

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        if axis_aligned {
            let outer_bounds = axis_aligned_rect(outer);
            if solid_fill {
                fill_aa_pgram_axis_aligned(writer, &ctx, bounds, outer_bounds);
            } else {
                let inner_bounds = axis_aligned_rect(inner);
                draw_aa_pgram_axis_aligned_hollow(writer, &ctx, bounds, outer_bounds, inner_bounds);
            }
            return;
        }
        draw_aa_pgram_general(writer, &ctx, bounds, outer, inner, solid_fill);
    })?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/loops/MaskFill.FillAAPgram(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;Ljava/awt/Composite;DDDDDD)V",
    Any
)]
pub fn fill_aa_pgram<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dy2 = parameters.pop_double()?;
    let dx2 = parameters.pop_double()?;
    let dy1 = parameters.pop_double()?;
    let dx1 = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let comp_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if sg2d.is_null() || s_data.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let ctx = Sg2dDrawContext::from_sg2d(&sg2d, Some(&comp_val))?;
    if ctx.clip.is_empty() {
        return Ok(None);
    }

    let [bx0, by0, bx1, by1] = parallelogram_bounds(x, y, dx1, dy1, dx2, dy2);
    let Some((bounds @ [rx0, ry0, rx1, ry1], dirty)) =
        ctx.clip
            .clipped_bounds(bx0, by0, bx1, by1, dst_desc.width, dst_desc.height)
    else {
        return Ok(None);
    };

    let axis_aligned = (dy1 == 0.0 && dx2 == 0.0) || (dx1 == 0.0 && dy2 == 0.0);
    let axis_bounds = if dy1 == 0.0 && dx2 == 0.0 {
        [
            x.min(x + dx1),
            x.max(x + dx1),
            y.min(y + dy2),
            y.max(y + dy2),
        ]
    } else {
        [
            x.min(x + dx2),
            x.max(x + dx2),
            y.min(y + dy1),
            y.max(y + dy1),
        ]
    };

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        if axis_aligned {
            fill_aa_pgram_axis_aligned(writer, &ctx, bounds, axis_bounds);
            return;
        }

        ctx.clip
            .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    for px in cx0..cx1 {
                        let cov = parallelogram_aa_coverage(px, py, x, y, dx1, dy1, dx2, dy2);
                        if cov != 0 {
                            writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, cov);
                        }
                    }
                }
            });
    })?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/loops/MaskFill.MaskFill(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;Ljava/awt/Composite;IIII[BII)V",
    Any
)]
pub fn mask_fill<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let maskscan = parameters.pop_int()?;
    let maskoff = parameters.pop_int()?;
    let mask_val = parameters.pop()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let comp_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if w <= 0 || h <= 0 || sg2d.is_null() || s_data.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let ctx = Sg2dDrawContext::from_sg2d(&sg2d, Some(&comp_val))?;
    if ctx.clip.is_empty() {
        return Ok(None);
    }

    let Some(([rx0, ry0, rx1, ry1], dirty)) = ctx.clip.clipped_bounds(
        x,
        y,
        x.saturating_add(w),
        y.saturating_add(h),
        dst_desc.width,
        dst_desc.height,
    ) else {
        return Ok(None);
    };

    if mask_val.is_null() {
        dst_desc.with_writer_dirty(Some(dirty), |writer| {
            writer.fill_rect_clipped(
                &ctx.clip,
                rx0,
                ry0,
                rx1 - rx0,
                ry1 - ry0,
                ctx.color_argb,
                ctx.composite,
            );
        })?;
        return Ok(None);
    }

    let mask_guard = mask_val.as_byte_vec_ref()?;
    let mask_slice: &[i8] = &mask_guard;

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        ctx.clip
            .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                let span_len = usize::try_from(cx1 - cx0).unwrap_or(0);
                let col_off = cx0 - x;
                for py in cy0..cy1 {
                    let row_idx = maskoff
                        .saturating_add((py - y).saturating_mul(maskscan))
                        .saturating_add(col_off);
                    if let Ok(start) = usize::try_from(row_idx)
                        && let Some(row_mask) = mask_slice.get(start..start + span_len)
                    {
                        writer.blend_mask_fill_row(
                            cx0,
                            py,
                            row_mask,
                            ctx.color_argb,
                            ctx.composite,
                        );
                    } else {
                        for px in cx0..cx1 {
                            let idx = maskoff + (py - y) * maskscan + (px - x);
                            let cov = usize::try_from(idx)
                                .ok()
                                .and_then(|i| mask_slice.get(i).copied())
                                .map_or(0, i8::cast_unsigned);
                            if cov != 0 {
                                writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, cov);
                            }
                        }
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
    async fn test_draw_aa_pgram_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = draw_aa_pgram(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_fill_aa_pgram_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = fill_aa_pgram(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(0.0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_mask_fill_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = mask_fill(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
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
