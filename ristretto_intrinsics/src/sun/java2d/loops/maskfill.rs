use crate::sun::java2d::software::rasterizer::{
    offset_parallelogram, parallelogram_aa_coverage, parallelogram_bounds,
};
use crate::sun::java2d::software::{Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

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
    let [
        outer_x,
        outer_y,
        outer_first_x,
        outer_first_y,
        outer_second_x,
        outer_second_y,
    ] = offset_parallelogram(shape, lw1, lw2);
    let [
        inner_x,
        inner_y,
        inner_first_x,
        inner_first_y,
        inner_second_x,
        inner_second_y,
    ] = offset_parallelogram(shape, -lw1, -lw2);
    let solid_fill = lw1 >= 1.0 || lw2 >= 1.0;

    let [bx0, by0, bx1, by1] = parallelogram_bounds(
        outer_x,
        outer_y,
        outer_first_x,
        outer_first_y,
        outer_second_x,
        outer_second_y,
    );
    dst_desc.with_writer(|writer| {
        let rx0 = bx0.max(0);
        let ry0 = by0.max(0);
        let rx1 = bx1.min(writer.width());
        let ry1 = by1.min(writer.height());
        ctx.clip
            .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    for px in cx0..cx1 {
                        let outer = parallelogram_aa_coverage(
                            px,
                            py,
                            outer_x,
                            outer_y,
                            outer_first_x,
                            outer_first_y,
                            outer_second_x,
                            outer_second_y,
                        );
                        if outer == 0 {
                            continue;
                        }
                        let cov = if solid_fill {
                            outer
                        } else {
                            let inner = parallelogram_aa_coverage(
                                px,
                                py,
                                inner_x,
                                inner_y,
                                inner_first_x,
                                inner_first_y,
                                inner_second_x,
                                inner_second_y,
                            );
                            outer.saturating_sub(inner)
                        };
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
    dst_desc.with_writer(|writer| {
        let rx0 = bx0.max(0);
        let ry0 = by0.max(0);
        let rx1 = bx1.min(writer.width());
        let ry1 = by1.min(writer.height());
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
    let mask_bytes: Option<Vec<u8>> = if mask_val.is_null() {
        None
    } else {
        let vec = mask_val.as_byte_vec_ref()?;
        Some(vec.iter().map(|&b| b.cast_unsigned()).collect())
    };

    dst_desc.with_writer(|writer| {
        let rx0 = x.max(0);
        let ry0 = y.max(0);
        let rx1 = x.saturating_add(w).min(writer.width());
        let ry1 = y.saturating_add(h).min(writer.height());
        ctx.clip
            .for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
                for py in cy0..cy1 {
                    let mrow = py - y;
                    for px in cx0..cx1 {
                        let cov = match &mask_bytes {
                            None => 255u8,
                            Some(mask) => {
                                let idx = maskoff + mrow * maskscan + (px - x);
                                usize::try_from(idx)
                                    .ok()
                                    .and_then(|i| mask.get(i).copied())
                                    .unwrap_or(0)
                            }
                        };
                        if cov != 0 {
                            writer.blend_pixel(px, py, ctx.color_argb, ctx.composite, cov);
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
