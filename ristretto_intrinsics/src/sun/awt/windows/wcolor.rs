use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WColor.getDefaultColor(I)Ljava/awt/Color;",
    Equal(JAVA_8)
)]
pub async fn get_default_color<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let (r, g, b) = match index {
        1 => (0xFF, 0xFF, 0xFF),             // WINDOW_BKGND
        2 | 3 | 6 | 8 => (0x00, 0x00, 0x00), // WINDOW_TEXT, FRAME, MENU_TEXT, BUTTON_TEXT
        4 => (0xE0, 0xE0, 0xE0),             // SCROLLBAR
        9 => (0x00, 0x78, 0xD7),             // HIGHLIGHT
        // MENU_BKGND (5), BUTTON_BKGND (7), and fallback control face
        _ => (0xF0, 0xF0, 0xF0),
    };
    let color = thread
        .object(
            "java/awt/Color",
            "III",
            &[Value::Int(r), Value::Int(g), Value::Int(b)],
        )
        .await?;
    Ok(Some(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_default_color() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_default_color(thread, Parameters::new(vec![Value::Int(1)])).await?;
        assert!(result.is_some());
        Ok(())
    }
}
