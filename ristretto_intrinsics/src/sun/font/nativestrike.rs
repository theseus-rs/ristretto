use crate::sun::font::engine::{
    AA_OFF, FM_OFF, FontEngine, IDENTITY_2X2, NULL_SCALER_CONTEXT_HANDLE, ScalerContext,
};
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

fn create_null_scaler_context_impl(mut parameters: Parameters) -> Value {
    let _this = parameters.pop().ok();
    Value::Long(NULL_SCALER_CONTEXT_HANDLE)
}

fn create_scaler_context_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let scale = parameters.pop_double()?;
    let pt_size = parameters.pop_int()?;
    let name_bytes = parameters.pop()?;
    let _this = parameters.pop().ok();

    if name_bytes.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let bytes = name_bytes.as_byte_vec_ref()?;
    let raw: Vec<u8> = bytes.iter().map(|&b| b.cast_unsigned()).collect();
    let trimmed = raw
        .iter()
        .position(|&b| b == 0)
        .map_or(raw.as_slice(), |pos| raw.get(..pos).unwrap_or_default());
    let xlfd = String::from_utf8_lossy(trimmed);

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(face) = engine.load_xlfd_font(&xlfd, Some(vm.java_home())) else {
        return Ok(Some(Value::Long(0)));
    };
    let eff_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let size = f64::from(pt_size.max(1)) * eff_scale;
    let ctx = Arc::new(ScalerContext {
        face,
        glyph_tx: [size, 0.0, 0.0, size],
        inv_dev_tx: IDENTITY_2X2,
        aa_hint: AA_OFF,
        fm_hint: FM_OFF,
        boldness: 1.0,
        italic: 0.0,
    });
    let ptr = engine.insert_context(ctx);
    Ok(Some(Value::Long(ptr)))
}

fn get_max_glyph_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_scaler_context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let max_glyph = engine
        .get_context(p_scaler_context)
        .map_or(0, |ctx| i32::from(ctx.face.num_glyphs));
    Ok(Some(Value::Int(max_glyph)))
}

#[intrinsic_method(
    "sun/font/NativeStrike.createNullScalerContext()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn create_null_scaler_context<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(create_null_scaler_context_impl(parameters)))
}

#[intrinsic_method(
    "sun/font/NativeStrike.createScalerContext([BID)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn create_scaler_context<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    create_scaler_context_impl(&thread, parameters)
}

#[intrinsic_method("sun/font/NativeStrike.getMaxGlyph(J)I", LessThanOrEqual(JAVA_8))]
pub fn get_max_glyph<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_max_glyph_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/NativeStrike.createNullScalerContext()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn create_null_scaler_context_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(create_null_scaler_context_impl(parameters)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/NativeStrike.createScalerContext([BID)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn create_scaler_context_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    create_scaler_context_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/font/NativeStrike.getMaxGlyph(J)I", GreaterThanOrEqual(JAVA_11))]
pub fn get_max_glyph_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_max_glyph_impl(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn registered_xlfd_font_scales_glyphs_and_releases_its_context() -> Result<()> {
        use crate::sun::font::{nativefont, nativestrikedisposer};
        use ristretto_classloader::Reference;
        use std::path::Path;

        let (vm, thread) = crate::test::java8_thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/RistrettoTestFont.ttf");
        assert_eq!(engine.register_extra_font_file(&path).len(), 1);
        let name = b"-misc-RistrettoTestFont-medium-r-normal--10-100-72-72-p-60-iso10646-1\0";
        let bytes: Vec<i8> = name.iter().map(|b| b.cast_signed()).collect();
        let xlfd = Value::new_object(vm.garbage_collector(), Reference::from(bytes));
        let exists = || Parameters::new(vec![xlfd.clone()]);
        assert_eq!(
            nativefont::font_exists(thread.clone(), exists())?,
            Some(true.into())
        );
        let count = nativefont::count_glyphs(
            thread.clone(),
            Parameters::new(vec![xlfd.clone(), 10.into()]),
        )?;
        assert_eq!(count, Some(Value::Int(5)));
        let context = create_scaler_context(
            thread.clone(),
            Parameters::new(vec![xlfd.clone(), 10.into(), Value::Double(2.0)]),
        )?
        .expect("registered font strike");
        let context_arg = || Parameters::new(vec![context.clone()]);
        assert_eq!(get_max_glyph(thread.clone(), context_arg())?, count);
        let glyph = || Parameters::new(vec![context.clone(), 2.into()]);
        assert_eq!(
            nativefont::get_glyph_advance(thread.clone(), glyph())?,
            Some(Value::Float(12.0))
        );
        let image =
            nativefont::get_glyph_image_no_default(thread.clone(), glyph())?.expect("rasterized A");
        assert_ne!(image, Value::Long(0));
        nativestrikedisposer::free_native_scaler_context(thread.clone(), context_arg())?;
        assert_eq!(
            get_max_glyph(thread.clone(), context_arg())?,
            Some(Value::Int(0))
        );
        engine.unregister_extra_font_file(&path);
        assert_eq!(
            nativefont::font_exists(thread, exists())?,
            Some(false.into())
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_create_null_scaler_context() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = create_null_scaler_context(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Long(NULL_SCALER_CONTEXT_HANDLE)));
        Ok(())
    }

    #[tokio::test]
    async fn test_create_scaler_context() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = create_scaler_context(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(12),
                Value::Double(1.0),
            ]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_max_glyph() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_max_glyph(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_create_null_scaler_context_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = create_null_scaler_context_linux_ge_v11(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Long(NULL_SCALER_CONTEXT_HANDLE)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_create_scaler_context_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = create_scaler_context_linux_ge_v11(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(12),
                Value::Double(1.0),
            ]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_max_glyph_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_max_glyph_linux_ge_v11(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_create_scaler_context_with_xlfd_and_nonpositive_scale() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::java8_thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let tmp = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        let font_path = tmp.path().join("RistrettoTestFont.ttf");
        std::fs::write(
            &font_path,
            include_bytes!("../../../tests/fixtures/RistrettoTestFont.ttf"),
        )?;
        let _ = engine.register_extra_font_file(&font_path);

        let xlfd_bytes: Vec<i8> = b"-*-RistrettoTestFont-medium-r-normal\0"
            .iter()
            .copied()
            .map(u8::cast_signed)
            .collect();
        let name_arr = Value::new_object(vm.garbage_collector(), Reference::from(xlfd_bytes));
        let ptr = create_scaler_context(
            thread.clone(),
            Parameters::new(vec![name_arr, Value::Int(12), Value::Double(0.0)]),
        )?
        .expect("ptr")
        .as_i64()?;
        assert_ne!(0, ptr);

        let max = get_max_glyph(thread, Parameters::new(vec![Value::Long(ptr)]))?
            .expect("max")
            .as_i32()?;
        assert!(max > 0);
        Ok(())
    }
}
