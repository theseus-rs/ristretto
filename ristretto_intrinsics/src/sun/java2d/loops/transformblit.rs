use crate::sun::java2d::software::{
    ClipRegion, CompositeOp, SurfaceDesc, extract_affine_transform, invert_affine,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/TransformBlit.Transform(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;Ljava/awt/geom/AffineTransform;IIIIIII)V",
    Any
)]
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
    let Some(inv) = invert_affine(extract_affine_transform(&at_val)) else {
        return Ok(None);
    };
    let comp = CompositeOp::from_composite_value(&comp_val);
    let src_snap = src_desc.snapshot_argb()?;
    let min_src_x = f64::from(src_x.max(0));
    let min_src_y = f64::from(src_y.max(0));
    let max_src_x = f64::from(i32::try_from(src_snap.width).unwrap_or(0));
    let max_src_y = f64::from(i32::try_from(src_snap.height).unwrap_or(0));

    dst_desc.with_writer(|writer| {
        let rx0 = dst_x.max(0);
        let ry0 = dst_y.max(0);
        let rx1 = dst_x.saturating_add(width).min(writer.width());
        let ry1 = dst_y.saturating_add(height).min(writer.height());
        clip.for_each_clipped_rect(rx0, ry0, rx1, ry1, |cx0, cy0, cx1, cy1| {
            for y in cy0..cy1 {
                let dy = f64::from(y) + 0.5;
                for x in cx0..cx1 {
                    let dx = f64::from(x) + 0.5;
                    let sx = f64::mul_add(inv[2], dy, inv[0] * dx) + inv[4] + f64::from(src_x);
                    let sy = f64::mul_add(inv[3], dy, inv[1] * dx) + inv[5] + f64::from(src_y);
                    if sx >= min_src_x && sx < max_src_x && sy >= min_src_y && sy < max_src_y {
                        let argb = src_snap.sample(sx, sy, hint);
                        writer.blend_pixel(x, y, argb, comp, 255);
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
