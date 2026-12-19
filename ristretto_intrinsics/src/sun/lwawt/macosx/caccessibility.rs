use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CAccessibility.focusChanged()V", Any)]
pub fn focus_changed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CAccessibility.roleKey(Ljavax/accessibility/AccessibleRole;)Ljava/lang/String;",
    Any
)]
pub fn role_key<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let a_role = parameters.pop()?;
    if a_role.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let key = a_role
        .as_object_ref()?
        .value("key")
        .unwrap_or(Value::Object(None));
    Ok(Some(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_caccessibility() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(focus_changed(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            role_key(thread, Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Object(None))
        );
        Ok(())
    }
}
