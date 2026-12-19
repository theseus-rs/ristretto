use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "com/apple/laf/ScreenPopupFactory._getHeavyWeightPopup(Ljava/awt/Component;Ljava/awt/Component;II)Ljavax/swing/Popup;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_heavy_weight_popup<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let contents = parameters.pop()?;
    let owner = parameters.pop()?;
    let _this = parameters.pop().ok();
    if contents.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let popup = thread
        .object(
            "javax/swing/Popup",
            "Ljava/awt/Component;Ljava/awt/Component;II",
            &[owner, contents, Value::Int(x), Value::Int(y)],
        )
        .await?;
    Ok(Some(popup))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_heavy_weight_popup() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_heavy_weight_popup(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }
}
