use crate::sun::font::engine::FontEngine;
use crate::sun::font::strikecache;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/font/CStrikeDisposer.freeNativeScalerContext(J)V", Any)]
pub fn free_native_scaler_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    engine.remove_context(p_context);
    Ok(None)
}

#[intrinsic_method("sun/font/CStrikeDisposer.removeGlyphInfoFromCache(J)V", Any)]
pub fn remove_glyph_info_from_cache<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let glyph_info = parameters.pop_long()?;
    if glyph_info != 0 {
        let vm = thread.vm()?;
        // Clear cellInfo without freeing glyph_info itself; CStrike$GlyphInfoCache.dispose()
        // calls StrikeCache.freeLongPointer(glyphInfo) immediately after this call.
        strikecache::clear_glyph_cell_info(vm.as_ref(), glyph_info);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_free_native_scaler_context() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = free_native_scaler_context(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_remove_glyph_info_from_cache() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = remove_glyph_info_from_cache(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }
}
