use crate::sun::font::engine::{
    FontEngine, FontFace, IDENTITY_2X2, INVISIBLE_GLYPH_THRESHOLD, ScalerContext,
    StrikeMetricsData, build_general_path, build_point_2d_float, build_rect_2d_float,
    build_strike_metrics, rasterize_to_glyph_info_ptr, read_font_bytes_from_font2d,
};
use crate::sun::font::strikecache;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

const TRUETYPE_FONT: i32 = 1;

#[intrinsic_method("sun/font/FreetypeFontScaler.createScalerContextNative(J[DIIFF)J", Any)]
pub fn create_scaler_context_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let italic = parameters.pop_float()?;
    let boldness = parameters.pop_float()?;
    let fm = parameters.pop_int()?;
    let aa = parameters.pop_int()?;
    let matrix_val = parameters.pop()?;
    let p_scaler = parameters.pop_long()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(face) = engine.get_face(p_scaler) else {
        return Ok(Some(Value::Long(0)));
    };
    if matrix_val.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let matrix = {
        let vec = matrix_val.as_double_vec_ref()?;
        if vec.len() < 4 {
            return Ok(Some(Value::Long(0)));
        }
        [
            vec.first().copied().unwrap_or(0.0),
            vec.get(1).copied().unwrap_or(0.0),
            vec.get(2).copied().unwrap_or(0.0),
            vec.get(3).copied().unwrap_or(0.0),
        ]
    };
    if !matrix.iter().all(|v| v.is_finite()) {
        return Ok(Some(Value::Long(0)));
    }
    let det = f64::mul_add(matrix[1], -matrix[2], matrix[0] * matrix[3]);
    if det.abs() < 1e-12 {
        return Ok(Some(Value::Long(0)));
    }

    let ctx = Arc::new(ScalerContext {
        face,
        glyph_tx: matrix,
        inv_dev_tx: IDENTITY_2X2,
        aa_hint: aa,
        fm_hint: fm,
        boldness,
        italic,
    });
    let handle = engine.insert_context(ctx);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.disposeNativeScaler(Lsun/font/Font2D;J)V",
    Any
)]
pub fn dispose_native_scaler<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_scaler = parameters.pop_long()?;
    let _font2_d = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    engine.remove_face(p_scaler);
    Ok(None)
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getFontMetricsNative(Lsun/font/Font2D;JJ)Lsun/font/StrikeMetrics;",
    Any
)]
pub async fn get_font_metrics_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let metrics = engine
        .get_context(p_scaler_context)
        .map_or_else(StrikeMetricsData::default, |ctx| {
            ctx.compute_strike_metrics(false)
        });
    let obj = build_strike_metrics(&thread, &metrics).await?;
    Ok(Some(obj))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphAdvanceNative(Lsun/font/Font2D;JJI)F",
    Any
)]
pub fn get_glyph_advance_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let glyph_code = parameters.pop_int()?;
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    if !(0..INVISIBLE_GLYPH_THRESHOLD).contains(&glyph_code) {
        return Ok(Some(Value::Float(0.0)));
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let adv_x = engine
        .get_context(p_scaler_context)
        .and_then(|ctx| {
            u16::try_from(glyph_code)
                .ok()
                .map(|gid| ctx.glyph_advance(gid, false).0)
        })
        .unwrap_or(0.0);
    Ok(Some(Value::Float(adv_x)))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphCodeNative(Lsun/font/Font2D;JC)I",
    Any
)]
pub fn get_glyph_code_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let char_code = parameters.pop_int()?;
    let p_scaler = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let gid = engine
        .get_face(p_scaler)
        .and_then(|face| {
            u32::try_from(char_code)
                .ok()
                .map(|cp| i32::from(face.map_char(cp)))
        })
        .unwrap_or(0);
    Ok(Some(Value::Int(gid)))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphImageNative(Lsun/font/Font2D;JJI)J",
    Any
)]
pub fn get_glyph_image_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let glyph_code = parameters.pop_int()?;
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    if !(0..INVISIBLE_GLYPH_THRESHOLD).contains(&glyph_code) {
        return Ok(Some(Value::Long(strikecache::invisible_glyph_pointer(
            vm.as_ref(),
        )?)));
    }
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let ptr = match engine.get_context(p_scaler_context) {
        Some(ctx) => rasterize_to_glyph_info_ptr(vm.as_ref(), &ctx, glyph_code, (0.0, 0.0))?,
        None => strikecache::invisible_glyph_pointer(vm.as_ref())?,
    };
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphMetricsNative(Lsun/font/Font2D;JJILjava/awt/geom/Point2D$Float;)V",
    Any
)]
pub fn get_glyph_metrics_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let metrics_val = parameters.pop()?;
    let glyph_code = parameters.pop_int()?;
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font2_d = parameters.pop()?;
    let _this = parameters.pop().ok();

    if metrics_val.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let (adv_x, adv_y) = if (0..INVISIBLE_GLYPH_THRESHOLD).contains(&glyph_code) {
        engine
            .get_context(p_scaler_context)
            .and_then(|ctx| {
                u16::try_from(glyph_code)
                    .ok()
                    .map(|gid| ctx.glyph_advance(gid, false))
            })
            .unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };
    let mut metrics = metrics_val.as_object_mut()?;
    metrics.set_value("x", Value::Float(adv_x))?;
    metrics.set_value("y", Value::Float(adv_y))?;
    Ok(None)
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphOutlineBoundsNative(Lsun/font/Font2D;JJI)Ljava/awt/geom/Rectangle2D$Float;",
    Any
)]
pub async fn get_glyph_outline_bounds_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let glyph_code = parameters.pop_int()?;
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let bounds = if (0..INVISIBLE_GLYPH_THRESHOLD).contains(&glyph_code) {
        engine
            .get_context(p_scaler_context)
            .and_then(|ctx| {
                u16::try_from(glyph_code)
                    .ok()
                    .map(|gid| ctx.glyph_outline_bounds(gid))
            })
            .unwrap_or([0.0; 4])
    } else {
        [0.0; 4]
    };
    let rect = build_rect_2d_float(&thread, bounds).await?;
    Ok(Some(rect))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphOutlineNative(Lsun/font/Font2D;JJIFF)Ljava/awt/geom/GeneralPath;",
    Any
)]
pub async fn get_glyph_outline_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let glyph_code = parameters.pop_int()?;
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let (types, coords) = if (0..INVISIBLE_GLYPH_THRESHOLD).contains(&glyph_code) {
        engine
            .get_context(p_scaler_context)
            .and_then(|ctx| {
                u16::try_from(glyph_code)
                    .ok()
                    .map(|gid| ctx.glyph_outline(gid, x, y))
            })
            .unwrap_or_default()
    } else {
        (Vec::new(), Vec::new())
    };
    let gp = build_general_path(&thread, types, coords).await?;
    Ok(Some(gp))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphPointNative(Lsun/font/Font2D;JJII)Ljava/awt/geom/Point2D$Float;",
    Any
)]
pub async fn get_glyph_point_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pt_number = parameters.pop_int()?;
    let glyph_code = parameters.pop_int()?;
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let (px, py) = if (0..INVISIBLE_GLYPH_THRESHOLD).contains(&glyph_code) && pt_number >= 0 {
        let pt_idx = usize::try_from(pt_number).unwrap_or(usize::MAX);
        engine
            .get_context(p_scaler_context)
            .and_then(|ctx| {
                let gid = u16::try_from(glyph_code).ok()?;
                ctx.glyph_contour_point(gid, pt_idx)
            })
            .unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };
    let pt = build_point_2d_float(&thread, px, py).await?;
    Ok(Some(pt))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getGlyphVectorOutlineNative(Lsun/font/Font2D;JJ[IIFF)Ljava/awt/geom/GeneralPath;",
    Any
)]
pub async fn get_glyph_vector_outline_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let num_glyphs = parameters.pop_int()?;
    let glyphs_val = parameters.pop()?;
    let _p_scaler = parameters.pop_long()?;
    let p_scaler_context = parameters.pop_long()?;
    let _font = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let mut all_types = Vec::new();
    let mut all_coords = Vec::new();
    if let Some(ctx) = engine.get_context(p_scaler_context)
        && !glyphs_val.is_null()
        && num_glyphs > 0
    {
        let glyphs: Vec<i32> = glyphs_val.as_int_vec_ref()?.to_vec();
        let count = usize::try_from(num_glyphs).unwrap_or(0).min(glyphs.len());
        let mut cur_x = x;
        let mut cur_y = y;
        for &code in glyphs.iter().take(count) {
            if (0..INVISIBLE_GLYPH_THRESHOLD).contains(&code)
                && let Ok(gid) = u16::try_from(code)
            {
                let (t, c) = ctx.glyph_outline(gid, cur_x, cur_y);
                all_types.extend_from_slice(&t);
                all_coords.extend_from_slice(&c);
                let (adv_x, adv_y) = ctx.glyph_advance(gid, false);
                cur_x += adv_x;
                cur_y += adv_y;
            }
        }
    }
    let gp = build_general_path(&thread, all_types, all_coords).await?;
    Ok(Some(gp))
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.getLayoutTableCacheNative(J)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_layout_table_cache_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_scaler = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Long(p_scaler)))
}

#[intrinsic_method("sun/font/FreetypeFontScaler.getMissingGlyphCodeNative(J)I", Any)]
pub fn get_missing_glyph_code_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _p_scaler = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    // In TrueType/OpenType, .notdef is always glyph index 0.
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/font/FreetypeFontScaler.getNumGlyphsNative(J)I", Any)]
pub fn get_num_glyphs_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_scaler = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let count = engine
        .get_face(p_scaler)
        .map_or(1, |face| i32::from(face.num_glyphs));
    Ok(Some(Value::Int(count)))
}

#[intrinsic_method("sun/font/FreetypeFontScaler.getUnitsPerEMNative(J)J", Any)]
pub fn get_units_per_em_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_scaler = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let upem = engine
        .get_face(p_scaler)
        .map_or(2048, |face| i64::from(face.units_per_em));
    Ok(Some(Value::Long(upem)))
}

#[intrinsic_method("sun/font/FreetypeFontScaler.initIDs(Ljava/lang/Class;)V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/font/FreetypeFontScaler.initNativeScaler(Lsun/font/Font2D;IIZI)J",
    Any
)]
pub async fn init_native_scaler<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let filesize = parameters.pop_int()?;
    let _supports_cjk = parameters.pop_bool()?;
    let index_in_collection = parameters.pop_int()?;
    let font_type = parameters.pop_int()?;
    let font = parameters.pop()?;
    let _this = parameters.pop().ok();

    if font_type != TRUETYPE_FONT || font.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(bytes) = read_font_bytes_from_font2d(&thread, &engine, &font, filesize).await? else {
        return Ok(Some(Value::Long(0)));
    };
    let face_index = u32::try_from(index_in_collection.max(0)).unwrap_or(0);
    let Some(face) = FontFace::from_bytes(bytes, face_index) else {
        return Ok(Some(Value::Long(0)));
    };
    let handle = engine.insert_face(Arc::new(face));
    Ok(Some(Value::Long(handle)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scaled_glyph_vector_preserves_advances_and_contour_points() -> Result<()> {
        use crate::sun::font::engine::{AA_ON, TEST_FONT};
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("fixture face");
        let a = i32::from(face.map_char(u32::from('A')));
        let space = i32::from(face.map_char(u32::from(' ')));
        let handle = Value::Long(engine.insert_face(Arc::new(face)));
        let matrix = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![20.0, 0.0, 0.0, 20.0]),
        );
        let context = create_scaler_context_native(
            thread.clone(),
            Parameters::new(vec![
                handle.clone(),
                matrix,
                AA_ON.into(),
                2.into(),
                Value::Float(1.0),
                Value::Float(0.0),
            ]),
        )?
        .expect("scaler context");
        assert_ne!(context, Value::Long(0));
        let point = vm
            .object("java/awt/geom/Point2D$Float", "", &[] as &[Value])
            .await?;
        for (glyph, advance) in [(a, 12.0), (space, 8.0)] {
            get_glyph_metrics_native(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    context.clone(),
                    handle.clone(),
                    Value::Int(glyph),
                    point.clone(),
                ]),
            )?;
            let metrics = point.as_object_ref()?;
            assert_eq!(metrics.value("x")?, Value::Float(advance));
            assert_eq!(metrics.value("y")?, Value::Float(0.0));
        }
        let contour = get_glyph_point_native(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                context.clone(),
                handle.clone(),
                Value::Int(a),
                1.into(),
            ]),
        )
        .await?
        .expect("second contour point");
        let contour = contour.as_object_ref()?;
        assert_eq!(contour.value("x")?, Value::Float(1.0));
        assert_eq!(contour.value("y")?, Value::Float(-14.0));
        drop(contour);

        // The two 10 x 14 outlines are separated by the advances of the A and the space.
        let glyphs = Value::new_object(vm.garbage_collector(), Reference::from(vec![a, space, a]));
        let path = get_glyph_vector_outline_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                context,
                handle,
                glyphs,
                3.into(),
                Value::Float(3.0),
                Value::Float(5.0),
            ]),
        )
        .await?
        .expect("positioned outline");
        let bounds = vm
            .try_invoke(
                "java/awt/geom/Path2D$Float",
                "getBounds2D()Ljava/awt/geom/Rectangle2D;",
                &[path],
            )
            .await?;
        for (getter, expected) in [
            ("getX()D", 4.0),
            ("getY()D", -9.0),
            ("getWidth()D", 30.0),
            ("getHeight()D", 14.0),
        ] {
            let value = vm
                .try_invoke(
                    "java/awt/geom/Rectangle2D",
                    getter,
                    std::slice::from_ref(&bounds),
                )
                .await?;
            assert_eq!(value, Value::Double(expected), "{getter}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_create_scaler_context_native_invalid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = create_scaler_context_native(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Float(0.0),
                Value::Float(0.0),
            ]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_dispose_native_scaler() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = dispose_native_scaler(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_font_metrics_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_metrics_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Long(0)]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_advance_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_advance_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, Some(Value::Float(0.0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_code_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_code_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Int(65)]),
        )?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_image_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_image_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
            ]),
        )?;
        assert!(matches!(result, Some(Value::Long(ptr)) if ptr != 0));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_metrics_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_metrics_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_outline_bounds_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_outline_bounds_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
            ]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_outline_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_outline_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Float(0.0),
                Value::Float(0.0),
            ]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_point_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_point_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_vector_outline_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_vector_outline_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::Object(None),
                Value::Int(0),
                Value::Float(0.0),
                Value::Float(0.0),
            ]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_layout_table_cache_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_layout_table_cache_native(thread, Parameters::new(vec![Value::Long(42)]))?;
        assert_eq!(result, Some(Value::Long(42)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_missing_glyph_code_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_missing_glyph_code_native(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_num_glyphs_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_num_glyphs_native(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::Int(1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_units_per_em_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_units_per_em_native(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::Long(2048)));
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_init_native_scaler_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_native_scaler(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(TRUETYPE_FONT),
                Value::Int(0),
                Value::from(false),
                Value::Int(0),
            ]),
        )
        .await?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_freetype_scaler_context_validation_and_advance() -> Result<()> {
        use crate::sun::font::engine::{AA_ON, TEST_FONT};
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("face");
        let a = i32::from(face.map_char(u32::from('A')));
        let face_handle = engine.insert_face(Arc::new(face));
        let gc = vm.garbage_collector();

        for mat in [
            Value::Object(None),
            Value::new_object(gc, Reference::from(vec![1.0, 2.0])),
            Value::new_object(gc, Reference::from(vec![f64::NAN, 0.0, 0.0, 1.0])),
            Value::new_object(gc, Reference::from(vec![1.0, 0.0, 0.0, 0.0])),
        ] {
            let params = Parameters::new(vec![
                Value::Long(face_handle),
                mat,
                Value::Int(AA_ON),
                Value::Int(0),
                Value::Float(1.0),
                Value::Float(0.0),
            ]);
            assert_eq!(
                Some(Value::Long(0)),
                create_scaler_context_native(thread.clone(), params)?
            );
        }

        let mat = Value::new_object(gc, Reference::from(vec![20.0, 0.0, 0.0, 20.0]));
        let ctx = create_scaler_context_native(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(face_handle),
                mat,
                Value::Int(AA_ON),
                Value::Int(0),
                Value::Float(1.0),
                Value::Float(0.0),
            ]),
        )?
        .expect("ctx");

        assert_eq!(
            Some(Value::Int(a)),
            get_glyph_code_native(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(face_handle),
                    Value::Int(i32::from(b'A'))
                ]),
            )?
        );
        assert_eq!(
            Some(Value::Float(0.0)),
            get_glyph_advance_native(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    ctx.clone(),
                    Value::Long(face_handle),
                    Value::Int(INVISIBLE_GLYPH_THRESHOLD)
                ]),
            )?
        );
        let adv = get_glyph_advance_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                ctx,
                Value::Long(face_handle),
                Value::Int(a),
            ]),
        )?
        .expect("float")
        .as_f32()?;
        assert!(adv > 0.0);
        Ok(())
    }

    #[tokio::test]
    async fn test_freetype_scaler_images_outlines_and_metrics_edges() -> Result<()> {
        use crate::sun::font::engine::{AA_ON, TEST_FONT};
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("face");
        let a = i32::from(face.map_char(u32::from('A')));
        let face_handle = engine.insert_face(Arc::new(face));
        let mat = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![20.0, 0.0, 0.0, 20.0]),
        );
        let ctx = create_scaler_context_native(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(face_handle),
                mat,
                Value::Int(AA_ON),
                Value::Int(0),
                Value::Float(1.0),
                Value::Float(0.0),
            ]),
        )?
        .expect("ctx");

        for gc in [INVISIBLE_GLYPH_THRESHOLD, a] {
            let base = vec![
                Value::Object(None),
                ctx.clone(),
                Value::Long(face_handle),
                Value::Int(gc),
            ];
            let img = get_glyph_image_native(thread.clone(), Parameters::new(base.clone()))?
                .expect("ptr")
                .as_i64()?;
            assert_ne!(0, img);
            let _ = get_glyph_outline_bounds_native(thread.clone(), Parameters::new(base.clone()))
                .await?;
            let mut out_args = base;
            out_args.extend([Value::Float(0.0), Value::Float(0.0)]);
            let _ = get_glyph_outline_native(thread.clone(), Parameters::new(out_args)).await?;
        }

        let point = vm
            .object("java/awt/geom/Point2D$Float", "", &[] as &[Value])
            .await?;
        get_glyph_metrics_native(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                ctx.clone(),
                Value::Long(face_handle),
                Value::Int(INVISIBLE_GLYPH_THRESHOLD),
                point,
            ]),
        )?;
        let _ = get_glyph_point_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                ctx,
                Value::Long(face_handle),
                Value::Int(a),
                Value::Int(-1),
            ]),
        )
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn test_init_native_scaler_valid_and_corrupt_files() -> Result<()> {
        use crate::sun::font::engine::TEST_FONT;
        use ristretto_classloader::Object;
        use ristretto_types::JavaObject;

        let (vm, thread) = crate::test::thread().await?;
        let tmp = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        let good_path = tmp.path().join("good.ttf");
        let bad_path = tmp.path().join("bad.ttf");
        std::fs::write(&good_path, TEST_FONT)?;
        std::fs::write(&bad_path, b"not a font")?;
        let font_cls = thread.class("sun/font/TrueTypeFont").await?;
        for (path, expect_nonzero) in [(&good_path, true), (&bad_path, false)] {
            let mut f = Object::new(font_cls.clone())?;
            let path_val = path.to_string_lossy().as_ref().to_object(&thread).await?;
            let _ = f.set_value("platName", path_val);
            let f_val = Value::from_object(vm.garbage_collector(), f);
            let handle = init_native_scaler(
                thread.clone(),
                Parameters::new(vec![
                    f_val,
                    Value::Int(TRUETYPE_FONT),
                    Value::Int(0),
                    Value::from(false),
                    Value::Int(0),
                ]),
            )
            .await?
            .expect("handle")
            .as_i64()?;
            assert_eq!(expect_nonzero, handle != 0);
        }
        Ok(())
    }
}
