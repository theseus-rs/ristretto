use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

/// Base offset so every `JRSUIConstants$Key` maps to a non-zero deterministic native pointer.
pub(crate) const JRSUI_KEY_PTR_BASE: i64 = 0x1000_0000;

#[intrinsic_method("apple/laf/JRSUIConstants.getPtrForConstant(I)J", Any)]
pub fn get_ptr_for_constant<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let constant = parameters.pop_int()?;
    Ok(Some(Value::Long(JRSUI_KEY_PTR_BASE + i64::from(constant))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_ptr_for_constant() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_ptr_for_constant(thread, Parameters::new(vec![Value::Int(20)]))?;
        assert_eq!(result, Some(Value::Long(JRSUI_KEY_PTR_BASE + 20)));
        Ok(())
    }
}
