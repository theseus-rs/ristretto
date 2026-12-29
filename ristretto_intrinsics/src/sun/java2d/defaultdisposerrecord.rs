use crate::sun::java2d::software::{
    DISPOSE_BUFIMG_SD, DISPOSE_NATIVE_MEM, DISPOSE_SHAPE_SPAN_ITER, Java2DState,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("sun/java2d/DefaultDisposerRecord.invokeNativeDispose(JJ)V", Any)]
pub fn invoke_native_dispose<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data_pointer = parameters.pop_long()?;
    let disposer_method_pointer = parameters.pop_long()?;
    if data_pointer == 0 || disposer_method_pointer == 0 {
        return Ok(None);
    }

    let vm = thread.vm()?;
    match disposer_method_pointer {
        DISPOSE_BUFIMG_SD => {
            if let Ok(state) = Java2DState::for_vm(vm.as_ref()) {
                state.surfaces.write().remove(&data_pointer);
                state.remove_surface_object(data_pointer);
            }
        }
        DISPOSE_SHAPE_SPAN_ITER => {
            if let Ok(state) = Java2DState::for_vm(vm.as_ref()) {
                state.span_iterators.write().remove(&data_pointer);
            }
        }
        DISPOSE_NATIVE_MEM => {
            vm.native_memory().free(data_pointer);
        }
        _ => {}
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_invoke_native_dispose() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert_eq!(
            invoke_native_dispose(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(0)]),
            )?,
            None
        );
        let state = Java2DState::for_vm(vm.as_ref())?;
        let h1 = state.next_handle();
        state.register_surface_object(h1, Value::Object(None));
        invoke_native_dispose(
            thread.clone(),
            Parameters::new(vec![Value::Long(DISPOSE_BUFIMG_SD), Value::Long(h1)]),
        )?;
        assert!(state.lookup_surface_object(h1).is_none());

        let h2 = state.next_handle();
        state.span_iterators.write().insert(
            h2,
            crate::sun::java2d::software::rasterizer::ShapeSpanIteratorState::default(),
        );
        invoke_native_dispose(
            thread.clone(),
            Parameters::new(vec![Value::Long(DISPOSE_SHAPE_SPAN_ITER), Value::Long(h2)]),
        )?;
        assert!(!state.span_iterators.read().contains_key(&h2));

        let mem = vm.native_memory().allocate(16).expect("alloc");
        invoke_native_dispose(
            thread.clone(),
            Parameters::new(vec![Value::Long(DISPOSE_NATIVE_MEM), Value::Long(mem)]),
        )?;
        invoke_native_dispose(
            thread,
            Parameters::new(vec![Value::Long(999), Value::Long(1)]),
        )?;
        Ok(())
    }
}
