use crate::sun::java2d::software::{GlyphDrawMode, draw_glyph_list};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/loops/DrawGlyphListAA.DrawGlyphListAA(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;Lsun/font/GlyphList;)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn draw_glyph_list_aa_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gl = parameters.pop()?;
    let dest = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();
    draw_glyph_list(
        &thread,
        &sg2d,
        &dest,
        &gl,
        None,
        None,
        GlyphDrawMode::Antialiased,
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/loops/DrawGlyphListAA.DrawGlyphListAA(Lsun/java2d/SunGraphics2D;Lsun/java2d/SurfaceData;Lsun/font/GlyphList;II)V",
    GreaterThan(JAVA_11)
)]
pub fn draw_glyph_list_aa_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let to_glyph = parameters.pop_int()?;
    let from_glyph = parameters.pop_int()?;
    let gl = parameters.pop()?;
    let dest = parameters.pop()?;
    let sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();
    draw_glyph_list(
        &thread,
        &sg2d,
        &dest,
        &gl,
        Some(from_glyph),
        Some(to_glyph),
        GlyphDrawMode::Antialiased,
    )?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_glyph_list_aa_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let result = draw_glyph_list_aa_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_draw_glyph_list_aa_1() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = draw_glyph_list_aa_1(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
