use crate::sun::font::engine::{FontEngine, INVISIBLE_GLYPH_ID};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/font/CCharToGlyphMapper.countGlyphs(J)I", Any)]
pub fn count_glyphs<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_font_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let count = engine
        .get_face(native_font_ptr)
        .map_or(0, |face| i32::from(face.num_glyphs));
    Ok(Some(Value::Int(count)))
}

#[intrinsic_method("sun/font/CCharToGlyphMapper.nativeCharsToGlyphs(JI[C[I)V", Any)]
pub fn native_chars_to_glyphs<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let glyphs_val = parameters.pop()?;
    let unicodes_val = parameters.pop()?;
    let count = parameters.pop_int()?;
    let native_font_ptr = parameters.pop_long()?;

    if count <= 0 || unicodes_val.is_null() || glyphs_val.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let face = engine.get_face(native_font_ptr);
    let chars: Vec<u16> = unicodes_val.as_char_vec_ref()?.to_vec();
    let n = usize::try_from(count).unwrap_or(0).min(chars.len());
    let invisible = i32::try_from(INVISIBLE_GLYPH_ID).unwrap_or(0xFFFF);

    let mut glyphs = glyphs_val.as_int_vec_mut()?;
    let mut i = 0usize;
    while i < n {
        let code = chars.get(i).copied().unwrap_or(0);
        if (0xD800..=0xDBFF).contains(&code)
            && i + 1 < n
            && let Some(&low) = chars.get(i + 1)
            && (0xDC00..=0xDFFF).contains(&low)
        {
            let cp = 0x1_0000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
            let gid = face.as_ref().map_or(0, |f| i32::from(f.map_char(cp)));
            if let Some(slot) = glyphs.get_mut(i) {
                *slot = gid;
            }
            if let Some(slot) = glyphs.get_mut(i + 1) {
                *slot = invisible;
            }
            i += 2;
        } else {
            let gid = face
                .as_ref()
                .map_or(0, |f| i32::from(f.map_char(u32::from(code))));
            if let Some(slot) = glyphs.get_mut(i) {
                *slot = gid;
            }
            i += 1;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_count_glyphs() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = count_glyphs(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_native_chars_to_glyphs() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = native_chars_to_glyphs(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
