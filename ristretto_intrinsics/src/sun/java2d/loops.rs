pub mod blit;
pub mod blitbg;
pub mod drawglyphlist;
pub mod drawglyphlistaa;
pub mod drawglyphlistlcd;
pub mod drawline;
pub mod drawparallelogram;
pub mod drawpath;
pub mod drawpolygons;
pub mod drawrect;
pub mod fillparallelogram;
pub mod fillpath;
pub mod fillrect;
pub mod fillspans;
pub mod graphicsprimitivemgr;
pub mod maskblit;
pub mod maskfill;
pub mod scaledblit;
pub mod transformblit;
pub mod transformhelper;

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::{Reference, Value};
    use ristretto_types::{Parameters, Result, Thread, VM};
    use std::sync::Arc;

    async fn make_surface(
        vm: &Arc<ristretto_vm::VM>,
        w: i32,
        h: i32,
        img_type: i32,
        fill_argb: u32,
    ) -> Result<(Value, Value)> {
        let bi = vm
            .object(
                "java/awt/image/BufferedImage",
                "III",
                &[w, h, img_type].map(Value::Int),
            )
            .await?;
        let sd = vm
            .try_invoke(
                "sun/awt/image/BufImgSurfaceData",
                "createData(Ljava/awt/image/BufferedImage;)Lsun/java2d/SurfaceData;",
                std::slice::from_ref(&bi),
            )
            .await?;
        if fill_argb != 0
            && let Some(desc) = crate::sun::java2d::software::SurfaceDesc::from_buffered_image(&bi)?
        {
            desc.with_writer(|writer| {
                for y in 0..h {
                    for x in 0..w {
                        writer.write_argb(x, y, fill_argb);
                    }
                }
            })?;
        }
        Ok((bi, sd))
    }

    #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn exercise_transform_loops<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
        opaque_src: &Value,
        alpha_src: &Value,
        byte_src: &Value,
        dst_sd: &Value,
        clip: &Value,
        half_comp: &Value,
    ) -> Result<()> {
        let null = Value::Object(None);
        let scale_at = vm
            .try_invoke(
                "java/awt/geom/AffineTransform",
                "getScaleInstance(DD)Ljava/awt/geom/AffineTransform;",
                &[2.0, 2.0].map(Value::Double),
            )
            .await?;
        let rot_at = vm
            .try_invoke(
                "java/awt/geom/AffineTransform",
                "getRotateInstance(DDD)Ljava/awt/geom/AffineTransform;",
                &[0.5, 4.0, 4.0].map(Value::Double),
            )
            .await?;
        let id_at = vm.object("java/awt/geom/AffineTransform", "", &[]).await?;

        // TransformBlit: opaque IntRgb axis-aligned (nearest=1, bilinear=2, bicubic=3) with SrcOver and half alpha,
        // plus rotated general path and byte-backed source.
        for hint in [1, 2, 3] {
            for comp in [&null, half_comp] {
                transformblit::transform(
                    thread.clone(),
                    Parameters::new(vec![
                        null.clone(),
                        opaque_src.clone(),
                        dst_sd.clone(),
                        comp.clone(),
                        clip.clone(),
                        scale_at.clone(),
                        Value::Int(hint),
                        Value::Int(0),
                        Value::Int(0),
                        Value::Int(0),
                        Value::Int(0),
                        Value::Int(12),
                        Value::Int(12),
                    ]),
                )?;
            }
            transformblit::transform(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    alpha_src.clone(),
                    dst_sd.clone(),
                    null.clone(),
                    clip.clone(),
                    rot_at.clone(),
                    Value::Int(hint),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(12),
                    Value::Int(12),
                ]),
            )?;
        }

        // TransformHelper: 1:1 fast path (with edges & without edges), general scaled/rotated (with & without edges),
        // empty region, out-of-bounds edges.
        let edges = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 32]));
        for (src, at, edges_arg, txtype) in [
            (alpha_src, &id_at, &edges, 1),
            (alpha_src, &id_at, &null, 1),
            (byte_src, &scale_at, &edges, 2),
            (byte_src, &rot_at, &null, 3),
            (alpha_src, &rot_at, &edges, 2),
        ] {
            transformhelper::transform(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    null.clone(),
                    src.clone(),
                    dst_sd.clone(),
                    null.clone(),
                    clip.clone(),
                    at.clone(),
                    Value::Int(txtype),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(6),
                    Value::Int(6),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(12),
                    Value::Int(12),
                    edges_arg.clone(),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?;
        }
        // Empty bounds edge reset.
        transformhelper::transform(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                null.clone(),
                alpha_src.clone(),
                dst_sd.clone(),
                null.clone(),
                clip.clone(),
                id_at,
                Value::Int(1),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Int(50),
                Value::Int(50),
                Value::Int(60),
                Value::Int(60),
                edges,
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        Ok(())
    }

    #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
    fn exercise_mask_and_blit_loops<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
        sg2d: &Value,
        opaque_src: &Value,
        alpha_src: &Value,
        byte_src: &Value,
        dst_sd: &Value,
        clip: &Value,
        half_comp: &Value,
    ) -> Result<()> {
        let null = Value::Object(None);
        let mask_bytes = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![
                255u8.cast_signed(),
                128u8.cast_signed(),
                64,
                0,
                255u8.cast_signed(),
                255u8.cast_signed(),
                128u8.cast_signed(),
                0,
                255u8.cast_signed(),
                128u8.cast_signed(),
                64,
                32,
                0,
                64,
                128u8.cast_signed(),
                255u8.cast_signed(),
            ]),
        );

        // MaskFill: FillAAPgram (axis-aligned integer, axis-aligned fractional, swapped orientation, tilted),
        // DrawAAPgram (axis-aligned hollow, axis-aligned solid, tilted hollow, tilted solid),
        // MaskFill (with mask, with null mask, with out-of-range maskoff fallback).
        for (x, y, dx1, dy1, dx2, dy2) in [
            (2.0, 2.0, 6.0, 0.0, 0.0, 6.0),
            (2.3, 2.4, 5.4, 0.0, 0.0, 5.2),
            (2.2, 2.2, 0.0, 5.5, 5.5, 0.0),
            (3.0, 3.0, 5.0, 2.0, 1.0, 5.0),
        ] {
            maskfill::fill_aa_pgram(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    sg2d.clone(),
                    dst_sd.clone(),
                    null.clone(),
                    Value::Double(x),
                    Value::Double(y),
                    Value::Double(dx1),
                    Value::Double(dy1),
                    Value::Double(dx2),
                    Value::Double(dy2),
                ]),
            )?;
        }
        for (dx1, dy1, dx2, dy2, lw) in [
            (8.0, 0.0, 0.0, 8.0, 0.25),
            (8.0, 0.0, 0.0, 8.0, 1.2),
            (6.0, 2.0, 1.0, 6.0, 0.25),
            (6.0, 2.0, 1.0, 6.0, 1.2),
        ] {
            maskfill::draw_aa_pgram(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    sg2d.clone(),
                    dst_sd.clone(),
                    null.clone(),
                    Value::Double(2.2),
                    Value::Double(2.2),
                    Value::Double(dx1),
                    Value::Double(dy1),
                    Value::Double(dx2),
                    Value::Double(dy2),
                    Value::Double(lw),
                    Value::Double(lw),
                ]),
            )?;
        }
        for (m, off, scan) in [(&mask_bytes, 0, 4), (&null, 0, 0), (&mask_bytes, 100, 4)] {
            maskfill::mask_fill(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    sg2d.clone(),
                    dst_sd.clone(),
                    null.clone(),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(4),
                    Value::Int(4),
                    m.clone(),
                    Value::Int(off),
                    Value::Int(scan),
                ]),
            )?;
        }

        // MaskBlit: direct int path (with mask, without mask, out-of-range maskoff) and snapshot byte path.
        for (src, m, off) in [
            (alpha_src, &mask_bytes, 0),
            (opaque_src, &null, 0),
            (alpha_src, &mask_bytes, 100),
            (byte_src, &mask_bytes, 0),
            (byte_src, &null, 0),
            (byte_src, &mask_bytes, 100),
        ] {
            maskblit::mask_blit(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    src.clone(),
                    dst_sd.clone(),
                    null.clone(),
                    clip.clone(),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(4),
                    Value::Int(4),
                    m.clone(),
                    Value::Int(off),
                    Value::Int(4),
                ]),
            )?;
        }

        // ScaledBlit: 1:1 int fast path, scaled int path (opaque + translucent), scaled byte snapshot path.
        for (src, comp, dx2, dy2) in [
            (opaque_src, &null, 6.0, 6.0),
            (opaque_src, &null, 12.0, 12.0),
            (alpha_src, half_comp, 12.0, 12.0),
            (byte_src, &null, 12.0, 12.0),
        ] {
            scaledblit::scale(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    src.clone(),
                    dst_sd.clone(),
                    comp.clone(),
                    clip.clone(),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(6),
                    Value::Int(6),
                    Value::Double(0.0),
                    Value::Double(0.0),
                    Value::Double(dx2),
                    Value::Double(dy2),
                ]),
            )?;
        }

        // BlitBg.
        blitbg::blit_bg(
            thread.clone(),
            Parameters::new(vec![
                null,
                alpha_src.clone(),
                dst_sd.clone(),
                Value::Object(None),
                clip.clone(),
                Value::Int(0xFF_22_44_66u32.cast_signed()),
                Value::Int(0),
                Value::Int(0),
                Value::Int(1),
                Value::Int(1),
                Value::Int(6),
                Value::Int(6),
            ]),
        )?;
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    async fn exercise_geometry_loops<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
        sg2d: &Value,
        dst_sd: &Value,
    ) -> Result<()> {
        let null = Value::Object(None);
        // DrawPolygons: single-point, open polyline, closed polygon, zero-count polygon.
        let xs = Value::new_object(vm.garbage_collector(), Reference::from(vec![2i32, 1, 8, 5]));
        let ys = Value::new_object(vm.garbage_collector(), Reference::from(vec![2i32, 1, 2, 9]));
        let ns = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i32, 3, 0]));
        for close in [false, true] {
            drawpolygons::draw_polygons(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    sg2d.clone(),
                    dst_sd.clone(),
                    xs.clone(),
                    ys.clone(),
                    ns.clone(),
                    Value::Int(3),
                    Value::Int(1),
                    Value::Int(1),
                    Value::from(close),
                ]),
            )?;
        }

        // FillParallelogram (both axis-aligned orientations + tilted).
        for (dx1, dy1, dx2, dy2) in [
            (6.0, 0.0, 0.0, 6.0),
            (0.0, 6.0, 6.0, 0.0),
            (6.0, 2.0, 1.0, 6.0),
        ] {
            fillparallelogram::fill_parallelogram(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    sg2d.clone(),
                    dst_sd.clone(),
                    Value::Double(2.0),
                    Value::Double(2.0),
                    Value::Double(dx1),
                    Value::Double(dy1),
                    Value::Double(dx2),
                    Value::Double(dy2),
                ]),
            )?;
        }

        // DrawParallelogram (hollow & solid).
        for lw in [0.25, 1.2] {
            drawparallelogram::draw_parallelogram(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    sg2d.clone(),
                    dst_sd.clone(),
                    Value::Double(2.0),
                    Value::Double(2.0),
                    Value::Double(6.0),
                    Value::Double(1.0),
                    Value::Double(1.0),
                    Value::Double(6.0),
                    Value::Double(lw),
                    Value::Double(lw),
                ]),
            )?;
        }

        // DrawPath (single-point moveTo, lineTo, quadTo, curveTo, closePath, trailing open subpath).
        let path = vm.object("java/awt/geom/Path2D$Float", "", &[]).await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "moveTo(FF)V",
            &[path.clone(), Value::Float(1.0), Value::Float(1.0)],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "moveTo(FF)V",
            &[path.clone(), Value::Float(2.0), Value::Float(2.0)],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "lineTo(FF)V",
            &[path.clone(), Value::Float(10.0), Value::Float(2.0)],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "quadTo(FFFF)V",
            &[
                path.clone(),
                Value::Float(12.0),
                Value::Float(6.0),
                Value::Float(8.0),
                Value::Float(10.0),
            ],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "curveTo(FFFFFF)V",
            &[
                path.clone(),
                Value::Float(6.0),
                Value::Float(12.0),
                Value::Float(3.0),
                Value::Float(9.0),
                Value::Float(2.0),
                Value::Float(5.0),
            ],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "closePath()V",
            std::slice::from_ref(&path),
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "moveTo(FF)V",
            &[path.clone(), Value::Float(3.0), Value::Float(3.0)],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "lineTo(FF)V",
            &[path.clone(), Value::Float(7.0), Value::Float(7.0)],
        )
        .await?;
        drawpath::draw_path(
            thread.clone(),
            Parameters::new(vec![
                null,
                sg2d.clone(),
                dst_sd.clone(),
                Value::Int(0),
                Value::Int(0),
                path,
            ]),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_all_software_rendering_loops() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let (_, opaque_src) = make_surface(&vm, 6, 6, 1, 0xFF_CC_44_22).await?;
        let (_, alpha_src) = make_surface(&vm, 6, 6, 2, 0x80_22_88_EE).await?;
        let (_, byte_src) = make_surface(&vm, 6, 6, 5, 0xFF_44_AA_66).await?;
        let (dst_bi, dst_sd) = make_surface(&vm, 16, 16, 2, 0xFF_10_10_10).await?;

        let sg2d = vm
            .try_invoke(
                "java/awt/image/BufferedImage",
                "createGraphics()Ljava/awt/Graphics2D;",
                std::slice::from_ref(&dst_bi),
            )
            .await?;
        let red = vm.class("java/awt/Color").await?.static_value("RED")?;
        vm.invoke(
            "sun/java2d/SunGraphics2D",
            "setColor(Ljava/awt/Color;)V",
            &[sg2d.clone(), red],
        )
        .await?;
        let clip = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYWH(IIII)Lsun/java2d/pipe/Region;",
                &[0, 0, 16, 16].map(Value::Int),
            )
            .await?;
        let half_comp = vm
            .try_invoke(
                "java/awt/AlphaComposite",
                "getInstance(IF)Ljava/awt/AlphaComposite;",
                &[Value::Int(3), Value::Float(0.5)],
            )
            .await?;

        exercise_transform_loops(
            &vm,
            &thread,
            &opaque_src,
            &alpha_src,
            &byte_src,
            &dst_sd,
            &clip,
            &half_comp,
        )
        .await?;
        exercise_mask_and_blit_loops(
            &vm,
            &thread,
            &sg2d,
            &opaque_src,
            &alpha_src,
            &byte_src,
            &dst_sd,
            &clip,
            &half_comp,
        )?;
        exercise_geometry_loops(&vm, &thread, &sg2d, &dst_sd).await?;
        Ok(())
    }
}
