use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/CGraphicsConfig.nativeGetBounds(I)Ljava/awt/geom/Rectangle2D;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn native_get_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let screen = MacOsAwtState::screen_for_display_id(vm.as_ref(), display_id);
    let rect = thread
        .object(
            "java/awt/geom/Rectangle2D$Double",
            "DDDD",
            &[
                Value::Double(f64::from(screen.x)),
                Value::Double(f64::from(screen.y)),
                Value::Double(f64::from(screen.width)),
                Value::Double(f64::from(screen.height)),
            ],
        )
        .await?;
    Ok(Some(rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_native_get_bounds() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let val = native_get_bounds(thread, Parameters::new(vec![Value::Int(1)]))
            .await?
            .expect("bounds");
        assert!(!val.is_null());
        Ok(())
    }
}
