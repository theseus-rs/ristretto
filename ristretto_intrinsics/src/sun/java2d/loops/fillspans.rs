use crate::sun::java2d::software::{Java2DState, Sg2dDrawContext, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/FillSpans.FillSpans(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;IJLsun/java2d/pipe/SpanIterator;)V",
    Any
)]
pub async fn fill_spans<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let si = parameters.pop()?;
    let p_iterator = parameters.pop_long()?;
    let _pixel = parameters.pop_int()?;
    let dest = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if sg2d.is_null() || dest.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &dest)? else {
        return Ok(None);
    };
    let ctx = Sg2dDrawContext::from_sg2d(&sg2d, None)?;
    if ctx.clip.is_empty() {
        return Ok(None);
    }

    let mut spans: Vec<[i32; 4]> = Vec::new();
    if p_iterator != 0 {
        let state = Java2DState::for_vm(vm.as_ref())?;
        if let Some(st) = state.span_iterators.write().get_mut(&p_iterator) {
            while let Some(span) = st.next_span() {
                spans.push(span);
            }
        }
    } else if !si.is_null() {
        let si_class = si.as_object_ref()?.class().clone();
        let next_resolved = si_class.resolve_method("nextSpan", "([I)Z")?;
        let next_span = si_class.select_concrete_method(&next_resolved)?;
        let box_val =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i32; 4]))
                .await?;
        loop {
            let Some(res) = thread
                .execute(
                    &next_span.declaring_class,
                    &next_span.method,
                    &[si.clone(), box_val.clone()],
                )
                .await?
            else {
                break;
            };
            if !res.as_bool().unwrap_or(false) {
                break;
            }
            let b = box_val.as_int_vec_ref()?;
            spans.push([
                b.first().copied().unwrap_or(0),
                b.get(1).copied().unwrap_or(0),
                b.get(2).copied().unwrap_or(0),
                b.get(3).copied().unwrap_or(0),
            ]);
        }
    }

    dst_desc.with_writer(|writer| {
        for [x0, y0, x1, y1] in spans {
            writer.fill_rect_clipped(
                &ctx.clip,
                x0,
                y0,
                x1 - x0,
                y1 - y0,
                ctx.color_argb,
                ctx.composite,
            );
        }
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn region_iterator_fills_disjoint_spans_inside_the_graphics_clip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let key = vm.to_object("java.awt.headless").await?;
        let value = vm.to_object("true").await?;
        vm.invoke(
            "java/lang/System",
            "setProperty(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[key, value],
        )
        .await?;
        let image_class = "java/awt/image/BufferedImage";
        let image = vm
            .object(image_class, "III", &[6, 4, 2].map(Value::Int))
            .await?;
        let graphics = vm
            .try_invoke(
                image_class,
                "createGraphics()Ljava/awt/Graphics2D;",
                std::slice::from_ref(&image),
            )
            .await?;
        let color = vm.class("java/awt/Color").await?.static_value("RED")?;
        let renderer = "sun/java2d/SunGraphics2D";
        vm.invoke(
            renderer,
            "setColor(Ljava/awt/Color;)V",
            &[graphics.clone(), color],
        )
        .await?;
        vm.invoke(
            renderer,
            "setClip(IIII)V",
            &[graphics.clone(), 1.into(), 0.into(), 4.into(), 3.into()],
        )
        .await?;
        let surface = vm
            .try_invoke(
                "sun/java2d/SurfaceData",
                "getPrimarySurfaceData(Ljava/awt/Image;)Lsun/java2d/SurfaceData;",
                std::slice::from_ref(&image),
            )
            .await?;

        let region_class = "sun/java2d/pipe/Region";
        let region = "getInstanceXYWH(IIII)Lsun/java2d/pipe/Region;";
        let left = vm
            .try_invoke(region_class, region, &[0, 0, 2, 4].map(Value::Int))
            .await?;
        let right = vm
            .try_invoke(region_class, region, &[4, 1, 2, 3].map(Value::Int))
            .await?;
        let union = vm
            .try_invoke(
                region_class,
                "getUnion(Lsun/java2d/pipe/Region;)Lsun/java2d/pipe/Region;",
                &[left, right],
            )
            .await?;
        let iterator = vm
            .try_invoke(
                region_class,
                "getSpanIterator()Lsun/java2d/pipe/SpanIterator;",
                &[union],
            )
            .await?;
        fill_spans(
            thread,
            Parameters::new(vec![graphics, surface, 0.into(), Value::Long(0), iterator]),
        )
        .await?;
        for y in 0..4 {
            for x in 0..6 {
                let pixel = vm
                    .try_invoke(
                        image_class,
                        "getRGB(II)I",
                        &[image.clone(), x.into(), y.into()],
                    )
                    .await?;
                let expected = if y < 3 && (x == 1 || (x == 4 && y >= 1)) {
                    0xffff_0000
                } else {
                    0
                };
                assert_eq!(
                    pixel.as_i32()?.cast_unsigned(),
                    expected,
                    "pixel ({x}, {y})"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_fill_spans_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = fill_spans(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Long(0),
                Value::Object(None),
            ]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }
}
