use crate::sun::font::engine::FontEngine;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/font/ColorGlyphSurfaceData.initOps()V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn init_ops<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if this.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let surface_id = engine.create_color_surface();
    this.as_object_mut()?
        .set_value("pData", Value::Long(surface_id))?;
    Ok(None)
}

#[intrinsic_method(
    "sun/font/ColorGlyphSurfaceData.setCurrentGlyph(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn set_current_glyph<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let img_ptr = parameters.pop_long()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if this.is_null() {
        return Ok(None);
    }
    let p_data = this.as_object_ref()?.value("pData")?.as_i64()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    engine.set_color_surface_glyph(p_data, img_ptr);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ops() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ops(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_current_glyph() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = set_current_glyph(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }
}
