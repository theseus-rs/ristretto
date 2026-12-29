use crate::sun::java2d::software::Java2DState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// `sun.java2d.pipe.BufferedOpCodes.FILL_SPANS`.
const OP_FILL_SPANS: i32 = 21;

#[intrinsic_method(
    "sun/java2d/pipe/BufferedRenderPipe.fillSpans(Lsun/java2d/pipe/RenderQueue;JIILsun/java2d/pipe/SpanIterator;JII)I",
    Any
)]
pub async fn fill_spans<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let iterator = parameters.pop_long()?;
    let si = parameters.pop()?;
    let limit = parameters.pop_int()?;
    let mut pos = parameters.pop_int()?;
    let buf = parameters.pop_long()?;
    let rq = parameters.pop()?;
    let _this = parameters.pop().ok();

    if buf == 0 || limit <= 0 {
        return Ok(Some(Value::Int(pos)));
    }
    let vm = thread.vm()?;
    let mut spans: Vec<[i32; 4]> = Vec::new();

    if iterator != 0 {
        let state = Java2DState::for_vm(vm.as_ref())?;
        if let Some(st) = state.span_iterators.write().get_mut(&iterator) {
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

    if spans.is_empty() {
        return Ok(Some(Value::Int(pos)));
    }

    let mut idx = 0usize;
    while idx < spans.len() {
        if limit - pos < 24 {
            if !rq.is_null() {
                let rq_class = rq.as_object_ref()?.class().clone();
                let flush_resolved = rq_class.resolve_method("flushNow", "(I)V")?;
                let flush_now = rq_class.select_concrete_method(&flush_resolved)?;
                thread
                    .execute(
                        &flush_now.declaring_class,
                        &flush_now.method,
                        &[rq.clone(), Value::Int(pos)],
                    )
                    .await?;
            }
            pos = 0;
            if limit < 24 {
                break;
            }
        }
        let max_spans = usize::try_from((limit - pos - 8) / 16).unwrap_or(0);
        if max_spans == 0 {
            break;
        }
        let batch_end = (idx + max_spans).min(spans.len());
        let count = i32::try_from(batch_end - idx).unwrap_or(0);
        let mut packet = Vec::with_capacity(8 + (batch_end - idx) * 16);
        packet.extend_from_slice(&OP_FILL_SPANS.to_ne_bytes());
        packet.extend_from_slice(&count.to_ne_bytes());
        for span in spans.get(idx..batch_end).unwrap_or_default() {
            packet.extend_from_slice(&span[0].saturating_add(trans_x).to_ne_bytes());
            packet.extend_from_slice(&span[1].saturating_add(trans_y).to_ne_bytes());
            packet.extend_from_slice(&span[2].saturating_add(trans_x).to_ne_bytes());
            packet.extend_from_slice(&span[3].saturating_add(trans_y).to_ne_bytes());
        }
        if let Some(addr) = buf.checked_add(i64::from(pos)) {
            vm.native_memory().write_bytes(addr, &packet);
        }
        pos = pos.saturating_add(i32::try_from(packet.len()).unwrap_or(0));
        idx = batch_end;
    }

    Ok(Some(Value::Int(pos)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn buffered_region_spans_preserve_queue_position_and_translation() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let region = thread
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYXY(IIII)Lsun/java2d/pipe/Region;",
                &[1.into(), 2.into(), 5.into(), 7.into()],
            )
            .await?;
        let iter = thread
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getSpanIterator()Lsun/java2d/pipe/SpanIterator;",
                &[region],
            )
            .await?;
        let memory = vm.native_memory();
        let address = memory.allocate(32).expect("render buffer");
        memory.write_bytes(address, &[0x55; 32]);
        for expected_end in [28, 4] {
            let position = fill_spans(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    address.into(),
                    4.into(),
                    32.into(),
                    iter.clone(),
                    0i64.into(),
                    (-3).into(),
                    9.into(),
                ]),
            )
            .await?;
            assert_eq!(position, Some(Value::Int(expected_end)));
        }
        // A second call sees the exhausted iterator. Both guard words stay intact.
        let words = [0x5555_5555, OP_FILL_SPANS, 1, -2, 11, 2, 16, 0x5555_5555];
        let expected: Vec<_> = words.into_iter().flat_map(i32::to_ne_bytes).collect();
        assert_eq!(memory.read_bytes(address, 32), expected);
        memory.free(address);
        Ok(())
    }

    #[tokio::test]
    async fn test_fill_spans() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = fill_spans(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_fill_spans_native_iterator_and_wrap() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let state = Java2DState::for_vm(vm.as_ref())?;
        let handle = state.next_handle();
        let mut iter_state =
            crate::sun::java2d::software::rasterizer::ShapeSpanIteratorState::default();
        iter_state.move_to(0.0, 0.0);
        iter_state.line_to(4.0, 0.0);
        iter_state.line_to(4.0, 2.0);
        iter_state.line_to(0.0, 2.0);
        iter_state.close_path();
        iter_state.move_to(6.0, 0.0);
        iter_state.line_to(10.0, 0.0);
        iter_state.line_to(10.0, 2.0);
        iter_state.line_to(6.0, 2.0);
        iter_state.close_path();
        iter_state.path_done();
        state.span_iterators.write().insert(handle, iter_state);

        let memory = vm.native_memory();
        let addr = memory.allocate(40).expect("alloc");
        let res = fill_spans(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Long(addr),
                Value::Int(20),
                Value::Int(32),
                Value::Object(None),
                Value::Long(handle),
                Value::Int(1),
                Value::Int(2),
            ]),
        )
        .await?;
        assert!(res.is_some());
        memory.free(addr);
        Ok(())
    }
}
