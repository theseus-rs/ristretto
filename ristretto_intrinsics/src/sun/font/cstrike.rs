use crate::sun::font::engine::{
    FontEngine, IDENTITY_2X2, ScalerContext, StrikeMetricsData, build_general_path,
    build_strike_metrics, rasterize_to_glyph_info_ptr,
};
use crate::sun::font::strikecache;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn read_matrix_2x2(val: &Value, default: [f64; 4]) -> Result<[f64; 4]> {
    if val.is_null() {
        return Ok(default);
    }
    let vec = val.as_double_vec_ref()?;
    if vec.len() < 4 {
        return Ok(default);
    }
    Ok([
        vec.first().copied().unwrap_or(default[0]),
        vec.get(1).copied().unwrap_or(default[1]),
        vec.get(2).copied().unwrap_or(default[2]),
        vec.get(3).copied().unwrap_or(default[3]),
    ])
}

#[intrinsic_method("sun/font/CStrike.createNativeStrikePtr(J[D[DII)J", Any)]
pub fn create_native_strike_ptr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fm_hint = parameters.pop_int()?;
    let aa_hint = parameters.pop_int()?;
    let inv_dev_tx_val = parameters.pop()?;
    let glyph_tx_val = parameters.pop()?;
    let native_font_ptr = parameters.pop_long()?;

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(face) = engine.get_face(native_font_ptr) else {
        return Ok(Some(Value::Long(0)));
    };
    let glyph_tx = read_matrix_2x2(&glyph_tx_val, [12.0, 0.0, 0.0, 12.0])?;
    let inv_dev_tx = read_matrix_2x2(&inv_dev_tx_val, IDENTITY_2X2)?;

    let ctx = Arc::new(ScalerContext {
        face,
        glyph_tx,
        inv_dev_tx,
        aa_hint,
        fm_hint,
        boldness: 1.0,
        italic: 0.0,
    });
    let ptr = engine.insert_context(ctx);
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/font/CStrike.disposeNativeStrikePtr(J)V", Any)]
pub fn dispose_native_strike_ptr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_strike_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    engine.remove_context(native_strike_ptr);
    Ok(None)
}

#[intrinsic_method("sun/font/CStrike.getFontMetrics(J)Lsun/font/StrikeMetrics;", Any)]
pub async fn get_font_metrics<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_strike_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    // CStrike.java multiplies the returned StrikeMetrics by both invDevTx and glyphTx,
    // so native getFontMetrics returns 1.0-EM normalized metrics.
    let metrics = engine
        .get_context(native_strike_ptr)
        .map_or_else(StrikeMetricsData::default, |ctx| {
            ctx.compute_strike_metrics(true)
        });
    let obj = build_strike_metrics(&thread, &metrics).await?;
    Ok(Some(obj))
}

#[intrinsic_method("sun/font/CStrike.getGlyphImagePtrsNative(J[J[II)V", Any)]
pub fn get_glyph_image_ptrs_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let glyph_codes_val = parameters.pop()?;
    let glyph_infos_val = parameters.pop()?;
    let native_strike_ptr = parameters.pop_long()?;

    if len <= 0 || glyph_codes_val.is_null() || glyph_infos_val.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let codes: Vec<i32> = glyph_codes_val.as_int_vec_ref()?.to_vec();
    let count = usize::try_from(len).unwrap_or(0).min(codes.len());
    let ctx = engine.get_context(native_strike_ptr);

    let mut ptrs = Vec::with_capacity(count);
    for &code in codes.iter().take(count) {
        let ptr = match &ctx {
            Some(c) => rasterize_to_glyph_info_ptr(vm.as_ref(), c, code, (0.0, 0.0))?,
            None => strikecache::invisible_glyph_pointer(vm.as_ref())?,
        };
        ptrs.push(ptr);
    }

    let mut infos = glyph_infos_val.as_long_vec_mut()?;
    for (dst, src) in infos.iter_mut().zip(ptrs) {
        *dst = src;
    }
    Ok(None)
}

#[intrinsic_method("sun/font/CStrike.getNativeGlyphAdvance(JI)F", Any)]
pub fn get_native_glyph_advance<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let glyph_code = parameters.pop_int()?;
    let native_strike_ptr = parameters.pop_long()?;

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let adv_x = engine
        .get_context(native_strike_ptr)
        .and_then(|ctx| {
            ctx.resolve_glyph_id(glyph_code)
                .map(|gid| ctx.glyph_advance(gid, true).0)
        })
        .unwrap_or(0.0);
    Ok(Some(Value::Float(adv_x)))
}

#[intrinsic_method(
    "sun/font/CStrike.getNativeGlyphImageBounds(JILjava/awt/geom/Rectangle2D$Float;DD)V",
    Any
)]
pub fn get_native_glyph_image_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let result_val = parameters.pop()?;
    let glyph_code = parameters.pop_int()?;
    let native_strike_ptr = parameters.pop_long()?;

    if result_val.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let (bx, by, bw, bh) = engine
        .get_context(native_strike_ptr)
        .and_then(|ctx| {
            let gid = ctx.resolve_glyph_id(glyph_code)?;
            #[expect(clippy::cast_possible_truncation)]
            let sub = ((x - x.floor()) as f32, (y - y.floor()) as f32);
            let raster = ctx.rasterize_glyph(gid, sub);
            if raster.width == 0 || raster.height == 0 {
                None
            } else {
                Some((
                    raster.top_left_x,
                    raster.top_left_y,
                    f32::from(raster.width),
                    f32::from(raster.height),
                ))
            }
        })
        .unwrap_or((0.0, 0.0, 0.0, 0.0));

    let mut rect = result_val.as_object_mut()?;
    rect.set_value("x", Value::Float(bx))?;
    rect.set_value("y", Value::Float(by))?;
    rect.set_value("width", Value::Float(bw))?;
    rect.set_value("height", Value::Float(bh))?;
    Ok(None)
}

#[intrinsic_method(
    "sun/font/CStrike.getNativeGlyphOutline(JIDD)Ljava/awt/geom/GeneralPath;",
    Any
)]
pub async fn get_native_glyph_outline<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let glyph_code = parameters.pop_int()?;
    let native_strike_ptr = parameters.pop_long()?;

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    #[expect(clippy::cast_possible_truncation)]
    let (ox, oy) = (x as f32, y as f32);
    let (types, coords) = engine
        .get_context(native_strike_ptr)
        .and_then(|ctx| {
            ctx.resolve_glyph_id(glyph_code)
                .map(|gid| ctx.glyph_outline(gid, ox, oy))
        })
        .unwrap_or_default();
    let gp = build_general_path(&thread, types, coords).await?;
    Ok(Some(gp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_create_native_strike_ptr_invalid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = create_native_strike_ptr(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_dispose_native_strike_ptr() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = dispose_native_strike_ptr(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_font_metrics() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_metrics(thread, Parameters::new(vec![Value::Long(0)])).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_image_ptrs_native_empty() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_image_ptrs_native(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_native_glyph_advance() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            get_native_glyph_advance(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))?;
        assert_eq!(result, Some(Value::Float(0.0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_native_glyph_image_bounds() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_native_glyph_image_bounds(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(0),
                Value::Object(None),
                Value::Double(0.0),
                Value::Double(0.0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_native_glyph_outline() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_native_glyph_outline(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(0),
                Value::Double(0.0),
                Value::Double(0.0),
            ]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }
}
