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
        let (_vm, thread) = crate::test::thread().await?;
        let result = invoke_native_dispose(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
