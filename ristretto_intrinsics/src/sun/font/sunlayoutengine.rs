use crate::sun::font::engine::{FontEngine, resolve_font_face, shape_run};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/font/SunLayoutEngine.createFace(Lsun/font/Font2D;J)J",
    GreaterThan(JAVA_8)
)]
pub async fn create_face<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let platform_native_font_ptr = parameters.pop_long()?;
    let font = parameters.pop()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(face) = resolve_font_face(&thread, &engine, &font, platform_native_font_ptr).await?
    else {
        return Ok(Some(Value::Long(0)));
    };
    let handle = engine.insert_face(face);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/font/SunLayoutEngine.disposeFace(J)V", GreaterThan(JAVA_8))]
pub fn dispose_face<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let face_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    engine.remove_face(face_ptr);
    Ok(None)
}

#[intrinsic_method("sun/font/SunLayoutEngine.initGVIDs()V", LessThanOrEqual(JAVA_8))]
pub fn init_gv_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[expect(clippy::too_many_arguments, clippy::too_many_lines)]
async fn layout_into_gvdata<T: Thread + 'static>(
    thread: &Arc<T>,
    font: &Value,
    p_face: i64,
    pt_size: f32,
    matrix_val: &Value,
    text_val: &Value,
    gvdata: &Value,
    script: i32,
    offset: i32,
    limit: i32,
    base_index: i32,
    start_pt: &Value,
    flags: i32,
    slot_mask: i32,
) -> Result<bool> {
    if text_val.is_null() || gvdata.is_null() || offset < 0 || limit < offset {
        return Ok(false);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(face) = resolve_font_face(thread, &engine, font, p_face).await? else {
        return Ok(false);
    };

    let matrix = if matrix_val.is_null() {
        [pt_size, 0.0, 0.0, pt_size]
    } else {
        let vec = matrix_val.as_float_vec_ref()?;
        [
            vec.first().copied().unwrap_or(pt_size),
            vec.get(1).copied().unwrap_or(0.0),
            vec.get(2).copied().unwrap_or(0.0),
            vec.get(3).copied().unwrap_or(pt_size),
        ]
    };

    let text: Vec<u16> = text_val.as_char_vec_ref()?.to_vec();
    let start_idx = usize::try_from(offset).unwrap_or(0);
    let end_idx = usize::try_from(limit).unwrap_or(0).min(text.len());
    let shaped = shape_run(
        &face, &text, start_idx, end_idx, script, pt_size, matrix, flags,
    );

    let initial_count = {
        let gv_obj = gvdata.as_object_ref()?;
        usize::try_from(gv_obj.value("_count")?.as_i32().unwrap_or(0)).unwrap_or(0)
    };
    let required = initial_count + shaped.len();
    let needs_grow = {
        let gv_obj = gvdata.as_object_ref()?;
        let glyphs_len = gv_obj
            .value("_glyphs")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_int_vec_ref().ok().map(|s| s.len()))
            .unwrap_or(0);
        let positions_len = gv_obj
            .value("_positions")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_float_vec_ref().ok().map(|s| s.len()))
            .unwrap_or(0);
        let indices_len = gv_obj
            .value("_indices")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_int_vec_ref().ok().map(|s| s.len()))
            .unwrap_or(0);
        required > glyphs_len || required * 2 + 2 > positions_len || required > indices_len
    };
    if needs_grow {
        let gv_class = gvdata.as_object_ref()?.class().clone();
        let grow_method = gv_class.try_get_method("grow", "(I)V")?;
        let delta = i32::try_from(shaped.len().max(end_idx.saturating_sub(start_idx))).unwrap_or(0);
        thread
            .execute(
                &gv_class,
                &grow_method,
                &[gvdata.clone(), Value::Int(delta)],
            )
            .await?;
    }

    let (start_x, start_y) = if start_pt.is_null() {
        (0.0f32, 0.0f32)
    } else {
        let pt_obj = start_pt.as_object_ref()?;
        (
            pt_obj.value("x")?.as_f32().unwrap_or(0.0),
            pt_obj.value("y")?.as_f32().unwrap_or(0.0),
        )
    };

    let (glyphs_val, positions_val, indices_val) = {
        let gv_obj = gvdata.as_object_ref()?;
        (
            gv_obj.value("_glyphs")?,
            gv_obj.value("_positions")?,
            gv_obj.value("_indices")?,
        )
    };

    let mut pen_x = 0.0f32;
    let mut pen_y = 0.0f32;
    {
        let mut glyphs_arr = glyphs_val.as_int_vec_mut()?;
        let mut positions_arr = positions_val.as_float_vec_mut()?;
        let mut indices_arr = indices_val.as_int_vec_mut()?;

        for (i, g) in shaped.iter().enumerate() {
            let idx = initial_count + i;
            if let Some(slot) = glyphs_arr.get_mut(idx) {
                *slot = slot_mask | i32::from(g.glyph_id);
            }
            if let Some(slot) = indices_arr.get_mut(idx) {
                let rel = i32::try_from(g.cluster_utf16.saturating_sub(start_idx)).unwrap_or(0);
                *slot = base_index.saturating_add(rel);
            }
            if let Some(slot) = positions_arr.get_mut(idx * 2) {
                *slot = start_x + pen_x + g.x_offset;
            }
            if let Some(slot) = positions_arr.get_mut(idx * 2 + 1) {
                *slot = start_y + pen_y + g.y_offset;
            }
            pen_x += g.x_advance;
            pen_y += g.y_advance;
        }

        let final_count = initial_count + shaped.len();
        if let Some(slot) = positions_arr.get_mut(final_count * 2) {
            *slot = start_x + pen_x;
        }
        if let Some(slot) = positions_arr.get_mut(final_count * 2 + 1) {
            *slot = start_y + pen_y;
        }
    }

    let final_count_i32 = i32::try_from(initial_count + shaped.len()).unwrap_or(i32::MAX);
    gvdata
        .as_object_mut()?
        .set_value("_count", Value::Int(final_count_i32))?;
    if !start_pt.is_null() {
        let mut pt_obj = start_pt.as_object_mut()?;
        pt_obj.set_value("x", Value::Float(start_x + pen_x))?;
        pt_obj.set_value("y", Value::Float(start_y + pen_y))?;
    }

    Ok(true)
}

#[intrinsic_method(
    "sun/font/SunLayoutEngine.nativeLayout(Lsun/font/Font2D;Lsun/font/FontStrike;[FII[CIIIIIIILjava/awt/geom/Point2D$Float;Lsun/font/GlyphLayout$GVData;JJ)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn native_layout<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let layout_tables = parameters.pop_long()?;
    let _upem = parameters.pop_long()?;
    let gvdata = parameters.pop()?;
    let pt = parameters.pop()?;
    let typo_flags = parameters.pop_int()?;
    let _lang = parameters.pop_int()?;
    let script = parameters.pop_int()?;
    let _max = parameters.pop_int()?;
    let _min = parameters.pop_int()?;
    let limit = parameters.pop_int()?;
    let start = parameters.pop_int()?;
    let chars = parameters.pop()?;
    let base_index = parameters.pop_int()?;
    let gmask = parameters.pop_int()?;
    let mat = parameters.pop()?;
    let _strike = parameters.pop()?;
    let font = parameters.pop()?;

    let pt_size = if mat.is_null() {
        12.0
    } else {
        let vec = mat.as_float_vec_ref()?;
        let m00 = vec.first().copied().unwrap_or(12.0);
        let m10 = vec.get(1).copied().unwrap_or(0.0);
        let m01 = vec.get(2).copied().unwrap_or(0.0);
        let m11 = vec.get(3).copied().unwrap_or(12.0);
        let sy = m01.hypot(m11);
        if sy > 1e-4 {
            sy
        } else {
            m00.hypot(m10).max(1.0)
        }
    };

    let _ = layout_into_gvdata(
        &thread,
        &font,
        layout_tables,
        pt_size,
        &mat,
        &chars,
        &gvdata,
        script,
        start,
        limit,
        base_index,
        &pt,
        typo_flags,
        gmask,
    )
    .await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/font/SunLayoutEngine.shape(Lsun/font/Font2D;Lsun/font/FontStrike;F[FJ[CLsun/font/GlyphLayout$GVData;IIIILjava/awt/geom/Point2D$Float;II)Z",
    GreaterThan(JAVA_8)
)]
pub async fn shape<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let slot = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let start_pt = parameters.pop()?;
    let base_index = parameters.pop_int()?;
    let limit = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let script = parameters.pop_int()?;
    let gvdata = parameters.pop()?;
    let text = parameters.pop()?;
    let p_face = parameters.pop_long()?;
    let matrix = parameters.pop()?;
    let pt_size = parameters.pop_float()?;
    let _font_strike = parameters.pop()?;
    let font2_d = parameters.pop()?;

    let ok = layout_into_gvdata(
        &thread, &font2_d, p_face, pt_size, &matrix, &text, &gvdata, script, offset, limit,
        base_index, &start_pt, flags, slot,
    )
    .await?;
    Ok(Some(Value::from(ok)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_create_face_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = create_face(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )
        .await?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_dispose_face() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = dispose_face(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_init_gv_ids() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = init_gv_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_native_layout_null() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = native_layout(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
            ]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_shape_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = shape(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Float(12.0),
                Value::Object(None),
                Value::Long(0),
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
        )
        .await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    async fn make_gvdata(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<ristretto_vm::Thread>,
    ) -> Result<Value> {
        use ristretto_classloader::{Object, Reference};

        let gv_cls = thread.class("sun/font/GlyphLayout$GVData").await?;
        let mut gv = Object::new(gv_cls)?;
        let gc = vm.garbage_collector();
        let _ = gv.set_value("_count", Value::Int(0));
        let _ = gv.set_value(
            "_glyphs",
            Value::new_object(gc, Reference::from(vec![0i32; 1])),
        );
        let _ = gv.set_value(
            "_positions",
            Value::new_object(gc, Reference::from(vec![0.0f32; 2])),
        );
        let _ = gv.set_value(
            "_indices",
            Value::new_object(gc, Reference::from(vec![0i32; 1])),
        );
        Ok(Value::from_object(gc, gv))
    }

    #[tokio::test]
    async fn test_create_face_and_shape_with_real_font() -> Result<()> {
        use crate::sun::font::engine::{FontFace, TEST_FONT};
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let face = Arc::new(FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("face"));
        let face_ptr = engine.insert_face(face);
        let created = create_face(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(face_ptr)]),
        )
        .await?
        .expect("handle")
        .as_i64()?;
        assert_ne!(0, created);

        let text = Value::new_object(
            vm.garbage_collector(),
            Reference::CharArray(vec![u16::from(b'A'), u16::from(b' '), u16::from(b'A')]),
        );
        let mat = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![20.0f32, 0.0, 0.0, 20.0]),
        );
        let pt = vm
            .object("java/awt/geom/Point2D$Float", "", &[] as &[Value])
            .await?;

        let run_shape = |p_face: i64, m: Value, start: Value, gv: Value| {
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Float(20.0),
                m,
                Value::Long(p_face),
                text.clone(),
                gv,
                Value::Int(25),
                Value::Int(0),
                Value::Int(3),
                Value::Int(0),
                start,
                Value::Int(0),
                Value::Int(0),
            ])
        };

        let gv = make_gvdata(&vm, &thread).await?;
        assert_eq!(
            Some(Value::from(false)),
            shape(
                thread.clone(),
                run_shape(
                    999_999,
                    Value::Object(None),
                    Value::Object(None),
                    gv.clone()
                )
            )
            .await?
        );
        assert_eq!(
            Some(Value::from(true)),
            shape(
                thread.clone(),
                run_shape(created, mat, pt.clone(), gv.clone())
            )
            .await?
        );
        assert!(gv.as_object_ref()?.value("_count")?.as_i32()? > 0);
        assert!(pt.as_object_ref()?.value("x")?.as_f32()? > 0.0);

        let gv2 = make_gvdata(&vm, &thread).await?;
        assert_eq!(
            Some(Value::from(true)),
            shape(
                thread,
                run_shape(created, Value::Object(None), Value::Object(None), gv2)
            )
            .await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_native_layout_java8_with_matrix_and_zero_sy() -> Result<()> {
        use crate::sun::font::engine::{FontFace, TEST_FONT};
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::java8_thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let face = Arc::new(FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("face"));
        let face_ptr = engine.insert_face(face);
        let text = Value::new_object(
            vm.garbage_collector(),
            Reference::CharArray(vec![u16::from(b'A')]),
        );

        for m in [vec![16.0f32, 0.0, 0.0, 16.0], vec![16.0f32, 0.0, 0.0, 0.0]] {
            let gv = make_gvdata(&vm, &thread).await?;
            let mat = Value::new_object(vm.garbage_collector(), Reference::from(m));
            let res = native_layout(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    mat,
                    Value::Int(0),
                    Value::Int(0),
                    text.clone(),
                    Value::Int(0),
                    Value::Int(1),
                    Value::Int(0),
                    Value::Int(1),
                    Value::Int(25),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Object(None),
                    gv,
                    Value::Long(1000),
                    Value::Long(face_ptr),
                ]),
            )
            .await?;
            assert!(res.is_none());
        }
        Ok(())
    }
}
