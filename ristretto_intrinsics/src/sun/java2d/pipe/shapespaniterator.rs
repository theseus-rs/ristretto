use crate::sun::java2d::software::Java2DState;
use crate::sun::java2d::software::rasterizer::{
    SEG_CLOSE, SEG_CUBICTO, SEG_LINETO, SEG_MOVETO, SEG_QUADTO, ShapeSpanIteratorState,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

fn get_or_create_handle<T: Thread + 'static>(
    thread: &Arc<T>,
    this: &Value,
) -> Result<Option<(Arc<Java2DState>, i64)>> {
    if this.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = Java2DState::for_vm(vm.as_ref())?;
    let existing = this
        .as_object_ref()?
        .value("pData")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0);
    if existing != 0 && state.span_iterators.read().contains_key(&existing) {
        return Ok(Some((state, existing)));
    }
    let handle = state.next_handle();
    state
        .span_iterators
        .write()
        .insert(handle, ShapeSpanIteratorState::default());
    this.as_object_mut()?
        .set_value("pData", Value::Long(handle))?;
    Ok(Some((state, handle)))
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.addSegment(I[F)V", Any)]
pub fn add_segment<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let coords_val = parameters.pop()?;
    let seg_type = parameters.pop_int()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    let Some((state, handle)) = get_or_create_handle(&thread, &this)? else {
        return Ok(None);
    };
    let coords: Vec<f32> = if coords_val.is_null() {
        Vec::new()
    } else {
        coords_val.as_float_vec_ref()?.to_vec()
    };
    if let Some(st) = state.span_iterators.write().get_mut(&handle) {
        match seg_type {
            SEG_MOVETO => {
                if let (Some(&x), Some(&y)) = (coords.first(), coords.get(1)) {
                    st.move_to(x, y);
                }
            }
            SEG_LINETO => {
                if let (Some(&x), Some(&y)) = (coords.first(), coords.get(1)) {
                    st.line_to(x, y);
                }
            }
            SEG_QUADTO => {
                if let (Some(&x1), Some(&y1), Some(&x2), Some(&y2)) =
                    (coords.first(), coords.get(1), coords.get(2), coords.get(3))
                {
                    st.quad_to(x1, y1, x2, y2);
                }
            }
            SEG_CUBICTO => {
                if let (Some(&x1), Some(&y1), Some(&x2), Some(&y2), Some(&x3), Some(&y3)) = (
                    coords.first(),
                    coords.get(1),
                    coords.get(2),
                    coords.get(3),
                    coords.get(4),
                    coords.get(5),
                ) {
                    st.curve_to(x1, y1, x2, y2, x3, y3);
                }
            }
            SEG_CLOSE => st.close_path(),
            _ => {}
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.appendPoly([I[IIII)V", Any)]
pub fn append_poly<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let yoff = parameters.pop_int()?;
    let xoff = parameters.pop_int()?;
    let n_points = parameters.pop_int()?;
    let y_points_val = parameters.pop()?;
    let x_points_val = parameters.pop()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if n_points <= 0 || x_points_val.is_null() || y_points_val.is_null() {
        return Ok(None);
    }
    let Some((state, handle)) = get_or_create_handle(&thread, &this)? else {
        return Ok(None);
    };
    let xs: Vec<i32> = x_points_val.as_int_vec_ref()?.to_vec();
    let ys: Vec<i32> = y_points_val.as_int_vec_ref()?.to_vec();
    let count = usize::try_from(n_points)
        .unwrap_or(0)
        .min(xs.len())
        .min(ys.len());
    if count > 0
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        #[expect(clippy::cast_precision_loss)]
        let x0 = (xs.first().copied().unwrap_or(0).saturating_add(xoff)) as f32;
        #[expect(clippy::cast_precision_loss)]
        let y0 = (ys.first().copied().unwrap_or(0).saturating_add(yoff)) as f32;
        st.move_to(x0, y0);
        for i in 1..count {
            #[expect(clippy::cast_precision_loss)]
            let px = (xs.get(i).copied().unwrap_or(0).saturating_add(xoff)) as f32;
            #[expect(clippy::cast_precision_loss)]
            let py = (ys.get(i).copied().unwrap_or(0).saturating_add(yoff)) as f32;
            st.line_to(px, py);
        }
        st.close_path();
        st.path_done();
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.closePath()V", Any)]
pub fn close_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.close_path();
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.curveTo(FFFFFF)V", Any)]
pub fn curve_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y3 = parameters.pop_float()?;
    let x3 = parameters.pop_float()?;
    let y2 = parameters.pop_float()?;
    let x2 = parameters.pop_float()?;
    let y1 = parameters.pop_float()?;
    let x1 = parameters.pop_float()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.curve_to(x1, y1, x2, y2, x3, y3);
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.dispose()V", Any)]
pub fn dispose<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if this.is_null() {
        return Ok(None);
    }
    let p_data = this
        .as_object_ref()?
        .value("pData")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0);
    if p_data != 0 {
        let vm = thread.vm()?;
        let state = Java2DState::for_vm(vm.as_ref())?;
        state.span_iterators.write().remove(&p_data);
        this.as_object_mut()?.set_value("pData", Value::Long(0))?;
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.getNativeConsumer()J", Any)]
pub fn get_native_consumer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(Some(Value::Long(0)));
    };
    let handle = get_or_create_handle(&thread, &this)?.map_or(0, |(_, h)| h);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.getNativeIterator()J", Any)]
pub fn get_native_iterator<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(Some(Value::Long(0)));
    };
    let handle = get_or_create_handle(&thread, &this)?.map_or(0, |(_, h)| h);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.getPathBox([I)V", Any)]
pub fn get_path_box<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pathbox_val = parameters.pop()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if pathbox_val.is_null() {
        return Ok(None);
    }
    let bounds = if let Some((state, handle)) = get_or_create_handle(&thread, &this)? {
        let mut map = state.span_iterators.write();
        if let Some(st) = map.get_mut(&handle) {
            st.ensure_built();
            st.bounds
        } else {
            [0; 4]
        }
    } else {
        [0; 4]
    };
    let mut pathbox = pathbox_val.as_int_vec_mut()?;
    for (slot, val) in pathbox.iter_mut().zip(bounds) {
        *slot = val;
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.intersectClipBox(IIII)V", Any)]
pub fn intersect_clip_box<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hiy = parameters.pop_int()?;
    let hix = parameters.pop_int()?;
    let loy = parameters.pop_int()?;
    let lox = parameters.pop_int()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.intersect_clip_box(lox, loy, hix, hiy);
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.lineTo(FF)V", Any)]
pub fn line_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.line_to(x, y);
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.moveTo(FF)V", Any)]
pub fn move_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.move_to(x, y);
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.nextSpan([I)Z", Any)]
pub fn next_span<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let spanbox_val = parameters.pop()?;
    let Ok(this) = parameters.pop() else {
        return Ok(Some(Value::from(false)));
    };
    if spanbox_val.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let Some((state, handle)) = get_or_create_handle(&thread, &this)? else {
        return Ok(Some(Value::from(false)));
    };
    let next = state
        .span_iterators
        .write()
        .get_mut(&handle)
        .and_then(ShapeSpanIteratorState::next_span);
    if let Some(span) = next {
        let mut spanbox = spanbox_val.as_int_vec_mut()?;
        for (slot, val) in spanbox.iter_mut().zip(span) {
            *slot = val;
        }
        Ok(Some(Value::from(true)))
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.pathDone()V", Any)]
pub fn path_done<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.path_done();
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.quadTo(FFFF)V", Any)]
pub fn quad_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y2 = parameters.pop_float()?;
    let x2 = parameters.pop_float()?;
    let y1 = parameters.pop_float()?;
    let x1 = parameters.pop_float()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.quad_to(x1, y1, x2, y2);
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.setNormalize(Z)V", Any)]
pub fn set_normalize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let adjust = parameters.pop_bool()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.normalize = adjust;
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.setOutputAreaXYXY(IIII)V", Any)]
pub fn set_output_area_xyxy<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hiy = parameters.pop_int()?;
    let hix = parameters.pop_int()?;
    let loy = parameters.pop_int()?;
    let lox = parameters.pop_int()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.set_clip_box(lox, loy, hix, hiy);
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.setRule(I)V", Any)]
pub fn set_rule<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let rule = parameters.pop_int()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.rule = rule;
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/pipe/ShapeSpanIterator.skipDownTo(I)V", Any)]
pub fn skip_down_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_int()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if let Some((state, handle)) = get_or_create_handle(&thread, &this)?
        && let Some(st) = state.span_iterators.write().get_mut(&handle)
    {
        st.skip_down_to(y);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_shape_span_iterator_smoke() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            add_segment(
                thread.clone(),
                Parameters::new(vec![Value::Int(0), Value::Object(None)])
            )?,
            None
        );
        assert_eq!(
            append_poly(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ])
            )?,
            None
        );
        assert_eq!(close_path(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            curve_to(thread.clone(), Parameters::new(vec![Value::Float(0.0); 6]))?,
            None
        );
        assert_eq!(dispose(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            get_native_consumer(thread.clone(), Parameters::default())?,
            Some(Value::Long(0))
        );
        assert_eq!(
            get_native_iterator(thread.clone(), Parameters::default())?,
            Some(Value::Long(0))
        );
        assert_eq!(
            get_path_box(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            intersect_clip_box(thread.clone(), Parameters::new(vec![Value::Int(0); 4]))?,
            None
        );
        assert_eq!(
            line_to(thread.clone(), Parameters::new(vec![Value::Float(0.0); 2]))?,
            None
        );
        assert_eq!(
            move_to(thread.clone(), Parameters::new(vec![Value::Float(0.0); 2]))?,
            None
        );
        assert_eq!(
            next_span(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::from(false))
        );
        assert_eq!(path_done(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            quad_to(thread.clone(), Parameters::new(vec![Value::Float(0.0); 4]))?,
            None
        );
        assert_eq!(
            set_normalize(thread.clone(), Parameters::new(vec![Value::from(false)]))?,
            None
        );
        assert_eq!(
            set_output_area_xyxy(thread.clone(), Parameters::new(vec![Value::Int(0); 4]))?,
            None
        );
        assert_eq!(
            set_rule(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            skip_down_to(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );

        // Exercise all ShapeSpanIterator methods on a real instance.
        let vm = thread.vm()?;
        let ssi = vm
            .object(
                "sun/java2d/pipe/ShapeSpanIterator",
                "Z",
                &[Value::from(false)],
            )
            .await?;
        let gc = vm.garbage_collector();
        set_rule(
            thread.clone(),
            Parameters::new(vec![ssi.clone(), Value::Int(1)]),
        )?;
        set_normalize(
            thread.clone(),
            Parameters::new(vec![ssi.clone(), Value::from(true)]),
        )?;
        set_output_area_xyxy(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Int(0),
                Value::Int(0),
                Value::Int(20),
                Value::Int(20),
            ]),
        )?;
        intersect_clip_box(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Int(0),
                Value::Int(0),
                Value::Int(16),
                Value::Int(16),
            ]),
        )?;
        let f_arr = |v: Vec<f32>| Value::new_object(gc, ristretto_classloader::Reference::from(v));
        add_segment(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Int(SEG_MOVETO),
                f_arr(vec![1.0, 1.0]),
            ]),
        )?;
        add_segment(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Int(SEG_LINETO),
                f_arr(vec![10.0, 1.0]),
            ]),
        )?;
        add_segment(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Int(SEG_QUADTO),
                f_arr(vec![12.0, 5.0, 10.0, 10.0]),
            ]),
        )?;
        add_segment(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Int(SEG_CUBICTO),
                f_arr(vec![8.0, 12.0, 4.0, 12.0, 1.0, 10.0]),
            ]),
        )?;
        add_segment(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Int(SEG_CLOSE),
                Value::Object(None),
            ]),
        )?;
        move_to(
            thread.clone(),
            Parameters::new(vec![ssi.clone(), Value::Float(2.0), Value::Float(2.0)]),
        )?;
        line_to(
            thread.clone(),
            Parameters::new(vec![ssi.clone(), Value::Float(8.0), Value::Float(2.0)]),
        )?;
        quad_to(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Float(9.0),
                Value::Float(5.0),
                Value::Float(8.0),
                Value::Float(8.0),
            ]),
        )?;
        curve_to(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                Value::Float(6.0),
                Value::Float(9.0),
                Value::Float(4.0),
                Value::Float(9.0),
                Value::Float(2.0),
                Value::Float(8.0),
            ]),
        )?;
        close_path(thread.clone(), Parameters::new(vec![ssi.clone()]))?;
        let xs = Value::new_object(gc, ristretto_classloader::Reference::from(vec![1i32, 9, 5]));
        let ys = Value::new_object(gc, ristretto_classloader::Reference::from(vec![1i32, 1, 9]));
        append_poly(
            thread.clone(),
            Parameters::new(vec![
                ssi.clone(),
                xs,
                ys,
                Value::Int(3),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        path_done(thread.clone(), Parameters::new(vec![ssi.clone()]))?;
        let c_handle = get_native_consumer(thread.clone(), Parameters::new(vec![ssi.clone()]))?
            .expect("consumer")
            .as_i64()?;
        let i_handle = get_native_iterator(thread.clone(), Parameters::new(vec![ssi.clone()]))?
            .expect("iter")
            .as_i64()?;
        assert_eq!(c_handle, i_handle);
        assert_ne!(c_handle, 0);

        let pbox = Value::new_object(gc, ristretto_classloader::Reference::from(vec![0i32; 4]));
        get_path_box(thread.clone(), Parameters::new(vec![ssi.clone(), pbox]))?;
        skip_down_to(
            thread.clone(),
            Parameters::new(vec![ssi.clone(), Value::Int(2)]),
        )?;
        let span = Value::new_object(gc, ristretto_classloader::Reference::from(vec![0i32; 4]));
        let mut count = 0usize;
        while next_span(
            thread.clone(),
            Parameters::new(vec![ssi.clone(), span.clone()]),
        )? == Some(Value::from(true))
        {
            count += 1;
        }
        assert!(count > 0);
        dispose(thread, Parameters::new(vec![ssi]))?;
        Ok(())
    }
}
