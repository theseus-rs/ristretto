use crate::sun::font::engine::{
    AA_OFF, FM_OFF, FontEngine, IDENTITY_2X2, NULL_SCALER_CONTEXT_HANDLE, ScalerContext,
};
use ristretto_classfile::JAVA_8;
#[cfg(target_os = "linux")]
use ristretto_classfile::JAVA_11;
#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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
}
