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
        let box_val = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 4]));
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
