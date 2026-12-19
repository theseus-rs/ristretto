use crate::sun::java2d::pipe::buffered_pipeline::draw_glyph_list_direct;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/metal/MTLTextRenderer.drawGlyphList(IZZZIFF[J[F)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn draw_glyph_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let positions_val = parameters.pop()?;
    let images_val = parameters.pop()?;
    let gl_orig_y = parameters.pop_float()?;
    let gl_orig_x = parameters.pop_float()?;
    let lcd_contrast = parameters.pop_int()?;
    let rgb_order = parameters.pop_bool()?;
    let _sub_pix_pos = parameters.pop_bool()?;
    let use_positions = parameters.pop_bool()?;
    let num_glyphs = parameters.pop_int()?;
    let _this = parameters.pop().ok();

    if num_glyphs <= 0 || images_val.is_null() {
        return Ok(None);
    }
    let images = images_val.as_long_vec_ref()?.to_vec();
    let positions = if use_positions && !positions_val.is_null() {
        positions_val.as_float_vec_ref()?.to_vec()
    } else {
        Vec::new()
    };
    let vm = thread.vm()?;
    draw_glyph_list_direct(
        vm.as_ref(),
        num_glyphs,
        use_positions,
        rgb_order,
        lcd_contrast,
        gl_orig_x,
        gl_orig_y,
        &images,
        &positions,
    )?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_glyph_list() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            draw_glyph_list(
                thread,
                Parameters::new(vec![
                    Value::Int(0),
                    Value::from(false),
                    Value::from(false),
                    Value::from(false),
                    Value::Int(0),
                    Value::Float(0.0),
                    Value::Float(0.0),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
