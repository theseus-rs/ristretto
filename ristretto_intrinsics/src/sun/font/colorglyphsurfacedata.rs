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
    use crate::sun::font::strikecache::write_glyph_info;
    use crate::sun::java2d::software::SurfaceDesc;
    use ristretto_types::VM;

    #[tokio::test]
    async fn color_glyph_surface_exposes_premultiplied_pixels_with_padded_rows() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let surface = thread
            .object("sun/font/ColorGlyphSurfaceData", "", &[])
            .await?;
        let raw: [u32; 4] = [0x8080_0000, 0xffab_cdef, 0xff00_ff00, 0xffab_cdef];
        let bytes: Vec<_> = raw.into_iter().flat_map(u32::to_ne_bytes).collect();
        let glyph = write_glyph_info(vm.as_ref(), 1.0, 0.0, 1, 2, 8, 0.0, 0.0, &bytes)?;
        let set_glyph = |address| Parameters::new(vec![surface.clone(), Value::Long(address)]);
        set_current_glyph(thread.clone(), set_glyph(glyph))?;
        let desc = SurfaceDesc::from_surface_data(vm.as_ref(), &surface)?.expect("color glyph");
        let image = desc.snapshot_argb()?;
        assert_eq!((image.width, image.height), (1, 2));
        assert_eq!(image.pixels, [0x80ff_0000, 0xff00_ff00]);
        assert_eq!(desc.read_pixel_raw(0, 0)?.cast_unsigned(), raw[0]);
        assert_eq!(desc.read_pixel_raw(0, 1)?.cast_unsigned(), raw[2]);
        set_current_glyph(thread, set_glyph(0))?;
        assert!(SurfaceDesc::from_surface_data(vm.as_ref(), &surface)?.is_none());
        vm.native_memory().free(glyph);
        Ok(())
    }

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
        let result = set_current_glyph(thread.clone(), Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        assert_eq!(
            None,
            init_ops(thread.clone(), Parameters::new(vec![Value::Object(None)]))?
        );
        assert_eq!(
            None,
            set_current_glyph(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )?
        );
        Ok(())
    }
}
