use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("apple/laf/JRSUIFocus.beginNativeFocus(JI)I", Any)]
pub fn begin_native_focus<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ring_style = parameters.pop_int()?;
    let _cg_context = parameters.pop_long()?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("apple/laf/JRSUIFocus.endNativeFocus(J)I", Any)]
pub fn end_native_focus<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _cg_context = parameters.pop_long()?;
    Ok(Some(Value::Int(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_jrsui_focus() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            begin_native_focus(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Int(0)]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            end_native_focus(thread, Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Int(0))
        );
        Ok(())
    }
}
