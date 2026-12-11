use crate::sun::font::strikecache;
use ristretto_classfile::JAVA_8;
#[cfg(target_os = "linux")]
use ristretto_classfile::JAVA_11;
#[cfg(target_os = "linux")]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn do_draw_glyph_list_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gl = parameters.pop()?;
    let _clip = parameters.pop()?;
    let _xgc = parameters.pop_long()?;
    let _dst_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();

    if gl.is_null() {
        return Ok(None);
    }

    // Validate GlyphList glyph image pointers in StrikeCache native memory; in headless/virtual
    // X11 mode there is no backing X11 server drawable, so this completes cleanly.
    let vm = thread.vm()?;
    let (len, images_val) = {
        let obj = gl.as_object_ref()?;
        let len = obj
            .value("len")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let images = obj.value("images").unwrap_or_else(|_| Value::null());
        (len, images)
    };
    if len > 0 && !images_val.is_null() {
        let images = images_val.as_long_vec_ref()?;
        let count = usize::try_from(len).unwrap_or(0).min(images.len());
        for &ptr in images.iter().take(count) {
            let _ = strikecache::read_glyph_info(vm.as_ref(), ptr);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/font/X11TextRenderer.doDrawGlyphList(JJLsun/java2d/pipe/Region;Lsun/font/GlyphList;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn do_draw_glyph_list<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    do_draw_glyph_list_impl(&thread, parameters)
}

#[cfg(target_os = "linux")]
#[intrinsic_method(
    "sun/font/X11TextRenderer.doDrawGlyphList(JJLsun/java2d/pipe/Region;Lsun/font/GlyphList;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn do_draw_glyph_list_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    do_draw_glyph_list_impl(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_do_draw_glyph_list() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = do_draw_glyph_list(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_do_draw_glyph_list_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = do_draw_glyph_list_linux_ge_v11(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
