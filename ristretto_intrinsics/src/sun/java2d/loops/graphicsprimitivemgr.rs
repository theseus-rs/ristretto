use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{ObjectArray, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

const PRIM_CTOR_DESC: &str =
    "JLsun/java2d/loops/SurfaceType;Lsun/java2d/loops/CompositeType;Lsun/java2d/loops/SurfaceType;";

/// Non-zero native primitive handle required by `MaskFill.canDoParallelograms()` and
/// `DrawImage.renderImageXform()`.
const NATIVE_PRIM_HANDLE: i64 = 1;

#[intrinsic_method(
    "sun/java2d/loops/GraphicsPrimitiveMgr.initIDs(Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;)V",
    Any
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _s_hints = parameters.pop_reference()?;
    let _path2_d_float = parameters.pop_reference()?;
    let _path2_d = parameters.pop_reference()?;
    let _alpha_comp = parameters.pop_reference()?;
    let _xor_comp = parameters.pop_reference()?;
    let _at = parameters.pop_reference()?;
    let _color = parameters.pop_reference()?;
    let _sg2_d = parameters.pop_reference()?;
    let _ct = parameters.pop_reference()?;
    let _st = parameters.pop_reference()?;
    let _gp = parameters.pop_reference()?;
    Ok(None)
}

async fn new_prim<T: Thread + 'static>(
    thread: &Arc<T>,
    class_name: &str,
    src: &Value,
    comp: &Value,
    dst: &Value,
) -> Result<Value> {
    thread
        .object(
            class_name,
            PRIM_CTOR_DESC,
            &[
                Value::Long(NATIVE_PRIM_HANDLE),
                src.clone(),
                comp.clone(),
                dst.clone(),
            ],
        )
        .await
}

#[expect(clippy::too_many_lines)]
#[intrinsic_method("sun/java2d/loops/GraphicsPrimitiveMgr.registerNativeLoops()V", Any)]
pub async fn register_native_loops<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let st_class = thread.class("sun/java2d/loops/SurfaceType").await?;
    let ct_class = thread.class("sun/java2d/loops/CompositeType").await?;

    let st_any_color = st_class.static_value("AnyColor")?;
    let st_opaque_color = st_class.static_value("OpaqueColor")?;
    let opaque_int_rgb = st_class.static_value("IntRgb")?;
    let alpha_int_argb = st_class.static_value("IntArgb")?;
    let premul_int_argb = st_class.static_value("IntArgbPre")?;
    let hot_int_surfaces = [
        opaque_int_rgb.clone(),
        alpha_int_argb.clone(),
        premul_int_argb.clone(),
    ];
    let raster_branches = [
        st_class.static_value("AnyInt")?,
        st_class.static_value("AnyShort")?,
        st_class.static_value("AnyByte")?,
        st_class.static_value("AnyByteBinary")?,
        st_class.static_value("Any3Byte")?,
        st_class.static_value("Any4Byte")?,
        st_class.static_value("Index12Gray")?,
    ];
    let dst_blit_branches = [
        alpha_int_argb.clone(),
        raster_branches[0].clone(),
        raster_branches[1].clone(),
        raster_branches[2].clone(),
        raster_branches[3].clone(),
        raster_branches[4].clone(),
        raster_branches[5].clone(),
        raster_branches[6].clone(),
    ];

    let ct_any_alpha = ct_class.static_value("AnyAlpha")?;
    let ct_xor = ct_class.static_value("Xor")?;
    let ct_src_no_ea = ct_class.static_value("SrcNoEa")?;
    let ct_src_over_no_ea = ct_class.static_value("SrcOverNoEa")?;
    let ct_src_over = ct_class.static_value("SrcOver")?;
    let ct_src = ct_class.static_value("Src")?;
    let alpha_and_xor = [ct_any_alpha.clone(), ct_xor];
    let hot_alpha_comps = [
        ct_src_over_no_ea.clone(),
        ct_src_over.clone(),
        ct_src_no_ea.clone(),
        ct_src.clone(),
    ];
    let hot_src_over_comps = [ct_src_over_no_ea.clone(), ct_src_over.clone()];
    let hot_color_srcs = [st_opaque_color, st_any_color.clone()];

    let mut primitives: Vec<Value> = Vec::with_capacity(880);

    // Blit: raster -> (IntArgb + raster) x (AnyAlpha, Xor).
    // Including IntArgb in dst ensures raster->IntArgb beats CustomComponent's (Any, SrcNoEa, IntArgb).
    for src in &raster_branches {
        for comp in &alpha_and_xor {
            for dst in &dst_blit_branches {
                primitives.push(new_prim(&thread, "sun/java2d/loops/Blit", src, comp, dst).await?);
            }
        }
    }
    // Concrete fast-path Blit registrations so GraphicsPrimitiveMgr.locate() hits on the first
    // binary search instead of walking SurfaceType/CompositeType supertype chains ~30 times.
    for src in &hot_int_surfaces {
        for comp in &hot_alpha_comps {
            for dst in &hot_int_surfaces {
                primitives.push(new_prim(&thread, "sun/java2d/loops/Blit", src, comp, dst).await?);
            }
        }
    }

    // BlitBg, MaskBlit, TransformBlit: raster -> raster x AnyAlpha.
    for class_name in [
        "sun/java2d/loops/BlitBg",
        "sun/java2d/loops/MaskBlit",
        "sun/java2d/loops/TransformBlit",
    ] {
        for src in &raster_branches {
            for dst in &raster_branches {
                primitives.push(new_prim(&thread, class_name, src, &ct_any_alpha, dst).await?);
            }
        }
    }
    for class_name in [
        "sun/java2d/loops/MaskBlit",
        "sun/java2d/loops/TransformBlit",
    ] {
        for src in &hot_int_surfaces {
            for comp in &hot_src_over_comps {
                for dst in &hot_int_surfaces {
                    primitives.push(new_prim(&thread, class_name, src, comp, dst).await?);
                }
            }
        }
    }

    // ScaledBlit: raster -> raster x (AnyAlpha, Xor) + concrete hot-path triples.
    for src in &raster_branches {
        for comp in &alpha_and_xor {
            for dst in &raster_branches {
                primitives
                    .push(new_prim(&thread, "sun/java2d/loops/ScaledBlit", src, comp, dst).await?);
            }
        }
    }
    for src in &hot_int_surfaces {
        for comp in [&ct_src_over_no_ea, &ct_src_over, &ct_src_no_ea] {
            for dst in &hot_int_surfaces {
                primitives
                    .push(new_prim(&thread, "sun/java2d/loops/ScaledBlit", src, comp, dst).await?);
            }
        }
    }

    // TransformHelper: raster + hot int surfaces -> (SrcNoEa, IntArgbPre).
    for src in raster_branches.iter().chain(hot_int_surfaces.iter()) {
        primitives.push(
            new_prim(
                &thread,
                "sun/java2d/loops/TransformHelper",
                src,
                &ct_src_no_ea,
                &premul_int_argb,
            )
            .await?,
        );
    }

    // MaskFill: AnyColor x AnyAlpha -> raster (do not register Xor) + concrete hot-path triples.
    for dst in &raster_branches {
        primitives.push(
            new_prim(
                &thread,
                "sun/java2d/loops/MaskFill",
                &st_any_color,
                &ct_any_alpha,
                dst,
            )
            .await?,
        );
    }
    for src in &hot_color_srcs {
        for comp in &hot_alpha_comps {
            for dst in &hot_int_surfaces {
                primitives
                    .push(new_prim(&thread, "sun/java2d/loops/MaskFill", src, comp, dst).await?);
            }
        }
    }

    // Solid vector/shape/glyph loops: AnyColor x (AnyAlpha, Xor) -> raster + concrete hot-path triples.
    let hot_solid_comps = [&ct_src_over_no_ea, &ct_src_over, &ct_src_no_ea];
    for class_name in [
        "sun/java2d/loops/FillRect",
        "sun/java2d/loops/FillPath",
        "sun/java2d/loops/FillSpans",
        "sun/java2d/loops/FillParallelogram",
        "sun/java2d/loops/DrawLine",
        "sun/java2d/loops/DrawRect",
        "sun/java2d/loops/DrawPolygons",
        "sun/java2d/loops/DrawPath",
        "sun/java2d/loops/DrawParallelogram",
        "sun/java2d/loops/DrawGlyphList",
        "sun/java2d/loops/DrawGlyphListAA",
    ] {
        for comp in &alpha_and_xor {
            for dst in &raster_branches {
                primitives.push(new_prim(&thread, class_name, &st_any_color, comp, dst).await?);
            }
        }
        for src in &hot_color_srcs {
            for comp in hot_solid_comps {
                for dst in &hot_int_surfaces {
                    primitives.push(new_prim(&thread, class_name, src, comp, dst).await?);
                }
            }
        }
    }

    // DrawGlyphListLCD: AnyColor x SrcNoEa -> raster + concrete hot-path triples.
    for dst in &raster_branches {
        primitives.push(
            new_prim(
                &thread,
                "sun/java2d/loops/DrawGlyphListLCD",
                &st_any_color,
                &ct_src_no_ea,
                dst,
            )
            .await?,
        );
    }
    for src in &hot_color_srcs {
        for dst in &hot_int_surfaces {
            primitives.push(
                new_prim(
                    &thread,
                    "sun/java2d/loops/DrawGlyphListLCD",
                    src,
                    &ct_src_no_ea,
                    dst,
                )
                .await?,
            );
        }
    }

    let vm = thread.vm()?;
    let array_class = thread
        .class("[Lsun/java2d/loops/GraphicsPrimitive;")
        .await?;
    let prim_array = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::Array(ObjectArray {
            class: array_class,
            elements: primitives,
        }),
    )
    .await?;

    let mgr_class = thread
        .class("sun/java2d/loops/GraphicsPrimitiveMgr")
        .await?;
    let register =
        mgr_class.try_get_method("register", "([Lsun/java2d/loops/GraphicsPrimitive;)V")?;
    thread.execute(&mgr_class, &register, &[prim_array]).await?;

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::new(vec![Value::Object(None); 11]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_native_loops() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        // Trigger GraphicsPrimitiveMgr.<clinit> via GraphicsPrimitiveMgr.locate on primordial thread.
        let st_class = vm.class("sun/java2d/loops/SurfaceType").await?;
        let ct_class = vm.class("sun/java2d/loops/CompositeType").await?;
        let fill_rect_class = vm.class("sun/java2d/loops/FillRect").await?;
        let prim_id = fill_rect_class.static_value("primTypeID")?;
        let any_color = st_class.static_value("AnyColor")?;
        let src_over = ct_class.static_value("SrcOverNoEa")?;
        let int_argb = st_class.static_value("IntArgb")?;
        let prim = vm
            .invoke(
                "sun.java2d.loops.GraphicsPrimitiveMgr",
                "locate(ILsun/java2d/loops/SurfaceType;Lsun/java2d/loops/CompositeType;Lsun/java2d/loops/SurfaceType;)Lsun/java2d/loops/GraphicsPrimitive;",
                &[prim_id, any_color, src_over, int_argb],
            )
            .await?;
        assert!(matches!(prim, Some(v) if !v.is_null()));
        Ok(())
    }
}
