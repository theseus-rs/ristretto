use crate::sun::font::engine::{
    FontEngine, INVISIBLE_GLYPH_THRESHOLD, StrikeMetricsData, build_strike_metrics,
    rasterize_to_glyph_info_ptr,
};
use crate::sun::font::strikecache;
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

fn decode_byte_array_str(val: &Value) -> Result<Option<String>> {
    if val.is_null() {
        return Ok(None);
    }
    let bytes = val.as_byte_vec_ref()?;
    let raw: Vec<u8> = bytes.iter().map(|&b| b.cast_unsigned()).collect();
    let trimmed = raw
        .iter()
        .position(|&b| b == 0)
        .map_or(raw.as_slice(), |pos| raw.get(..pos).unwrap_or_default());
    Ok(Some(String::from_utf8_lossy(trimmed).into_owned()))
}

fn count_glyphs_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _pt_size = parameters.pop_int()?;
    let platform_name_bytes = parameters.pop()?;
    let _this = parameters.pop().ok();

    let Some(xlfd) = decode_byte_array_str(&platform_name_bytes)? else {
        return Ok(Some(Value::Int(0)));
    };
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let count = engine
        .load_xlfd_font(&xlfd, Some(vm.java_home()))
        .map_or(0, |face| i32::from(face.num_glyphs.min(256)));
    Ok(Some(Value::Int(count)))
}

fn font_exists_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let xlfd_val = parameters.pop()?;
    let Some(xlfd) = decode_byte_array_str(&xlfd_val)? else {
        return Ok(Some(Value::from(false)));
    };
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let exists = engine.xlfd_exists(&xlfd, Some(vm.java_home()));
    Ok(Some(Value::from(exists)))
}

async fn get_font_metrics_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_scaler_context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let metrics = engine
        .get_context(p_scaler_context)
        .map_or_else(StrikeMetricsData::default, |ctx| {
            ctx.compute_strike_metrics(false)
        });
    let obj = build_strike_metrics(thread, &metrics).await?;
    Ok(Some(obj))
}

fn get_glyph_advance_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let glyph_code = parameters.pop_int()?;
    let p_context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if !(0..INVISIBLE_GLYPH_THRESHOLD).contains(&glyph_code) {
        return Ok(Some(Value::Float(0.0)));
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let adv = engine
        .get_context(p_context)
        .and_then(|ctx| {
            u16::try_from(glyph_code)
                .ok()
                .map(|gid| ctx.glyph_advance(gid, false).0)
        })
        .unwrap_or(0.0);
    Ok(Some(Value::Float(adv)))
}

fn get_glyph_image_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
    allow_default: bool,
) -> Result<Option<Value>> {
    let glyph_code = parameters.pop_int()?;
    let p_scaler_context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(ctx) = engine.get_context(p_scaler_context) else {
        return if allow_default {
            Ok(Some(Value::Long(strikecache::invisible_glyph_pointer(
                vm.as_ref(),
            )?)))
        } else {
            Ok(Some(Value::Long(0)))
        };
    };
    if !allow_default && glyph_code <= 0 {
        return Ok(Some(Value::Long(0)));
    }
    let ptr = rasterize_to_glyph_info_ptr(vm.as_ref(), &ctx, glyph_code, (0.0, 0.0))?;
    Ok(Some(Value::Long(ptr)))
}

fn have_bitmap_fonts_impl(mut parameters: Parameters) -> Result<Option<Value>> {
    let _xlfd = parameters.pop()?;
    // Prefer TrueType/OpenType rasterization via FreetypeFontScaler over legacy X11 bitmap fonts.
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/font/NativeFont.countGlyphs([BI)I", LessThanOrEqual(JAVA_8))]
pub fn count_glyphs<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    count_glyphs_impl(&thread, parameters)
}

#[intrinsic_method("sun/font/NativeFont.fontExists([B)Z", LessThanOrEqual(JAVA_8))]
pub fn font_exists<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    font_exists_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/font/NativeFont.getFontMetrics(J)Lsun/font/StrikeMetrics;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_font_metrics<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_font_metrics_impl(&thread, parameters).await
}

#[intrinsic_method("sun/font/NativeFont.getGlyphAdvance(JI)F", LessThanOrEqual(JAVA_8))]
pub fn get_glyph_advance<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_glyph_advance_impl(&thread, parameters)
}

#[intrinsic_method("sun/font/NativeFont.getGlyphImage(JI)J", LessThanOrEqual(JAVA_8))]
pub fn get_glyph_image<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_glyph_image_impl(&thread, parameters, true)
}

#[intrinsic_method(
    "sun/font/NativeFont.getGlyphImageNoDefault(JI)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_glyph_image_no_default<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_glyph_image_impl(&thread, parameters, false)
}

#[intrinsic_method("sun/font/NativeFont.haveBitmapFonts([B)Z", LessThanOrEqual(JAVA_8))]
pub fn have_bitmap_fonts<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    have_bitmap_fonts_impl(parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/font/NativeFont.countGlyphs([BI)I", GreaterThanOrEqual(JAVA_11))]
pub fn count_glyphs_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    count_glyphs_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/font/NativeFont.fontExists([B)Z", GreaterThanOrEqual(JAVA_11))]
pub fn font_exists_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    font_exists_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/NativeFont.getFontMetrics(J)Lsun/font/StrikeMetrics;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_font_metrics_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_font_metrics_impl(&thread, parameters).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/NativeFont.getGlyphAdvance(JI)F",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_glyph_advance_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_glyph_advance_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/font/NativeFont.getGlyphImage(JI)J", GreaterThanOrEqual(JAVA_11))]
pub fn get_glyph_image_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_glyph_image_impl(&thread, parameters, true)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/NativeFont.getGlyphImageNoDefault(JI)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_glyph_image_no_default_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_glyph_image_impl(&thread, parameters, false)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/NativeFont.haveBitmapFonts([B)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn have_bitmap_fonts_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    have_bitmap_fonts_impl(parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_count_glyphs() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = count_glyphs(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Int(12)]),
        )?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_font_exists() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = font_exists(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_font_metrics() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_font_metrics(thread, Parameters::new(vec![Value::Long(0)])).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_advance() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result =
            get_glyph_advance(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))?;
        assert_eq!(result, Some(Value::Float(0.0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_image() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_glyph_image(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))?;
        assert!(matches!(result, Some(Value::Long(ptr)) if ptr != 0));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_image_no_default() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_glyph_image_no_default(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Int(0)]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_have_bitmap_fonts() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = have_bitmap_fonts(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_count_glyphs_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = count_glyphs_linux_ge_v11(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Int(12)]),
        )?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_font_exists_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = font_exists_linux_ge_v11(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_font_metrics_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            get_font_metrics_linux_ge_v11(thread, Parameters::new(vec![Value::Long(0)])).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_glyph_advance_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_advance_linux_ge_v11(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Int(0)]),
        )?;
        assert_eq!(result, Some(Value::Float(0.0)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_glyph_image_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_image_linux_ge_v11(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Int(0)]),
        )?;
        assert!(matches!(result, Some(Value::Long(ptr)) if ptr != 0));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_glyph_image_no_default_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_image_no_default_linux_ge_v11(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Int(0)]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_have_bitmap_fonts_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            have_bitmap_fonts_linux_ge_v11(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_native_font_with_valid_context_and_invisible_glyph() -> Result<()> {
        use crate::sun::font::engine::{AA_ON, FM_OFF, FontFace, IDENTITY_2X2, ScalerContext};

        let (vm, thread) = crate::test::java8_thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let bytes = include_bytes!("../../../tests/fixtures/RistrettoTestFont.ttf");
        let face = Arc::new(FontFace::from_bytes(Arc::from(bytes.as_slice()), 0).expect("face"));
        let ctx = Arc::new(ScalerContext {
            face,
            glyph_tx: [16.0, 0.0, 0.0, 16.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_ON,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        });
        let p_ctx = engine.insert_context(ctx);

        let metrics = get_font_metrics(thread.clone(), Parameters::new(vec![Value::Long(p_ctx)]))
            .await?
            .expect("metrics");
        assert!(!metrics.is_null());

        assert_eq!(
            Some(Value::Float(0.0)),
            get_glyph_advance(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(p_ctx),
                    Value::Int(INVISIBLE_GLYPH_THRESHOLD)
                ]),
            )?
        );
        let adv = get_glyph_advance(
            thread.clone(),
            Parameters::new(vec![Value::Long(p_ctx), Value::Int(2)]),
        )?
        .expect("adv")
        .as_f32()?;
        assert!(adv > 0.0);

        assert_eq!(
            Some(Value::Long(0)),
            get_glyph_image_no_default(
                thread.clone(),
                Parameters::new(vec![Value::Long(p_ctx), Value::Int(0)]),
            )?
        );
        let img = get_glyph_image_no_default(
            thread,
            Parameters::new(vec![Value::Long(p_ctx), Value::Int(2)]),
        )?
        .expect("ptr")
        .as_i64()?;
        assert_ne!(0, img);
        Ok(())
    }
}
