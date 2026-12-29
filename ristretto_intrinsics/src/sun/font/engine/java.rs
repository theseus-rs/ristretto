//! Java object construction and `Font2D` byte resolution helpers for the font engine.

#![forbid(unsafe_code)]

use super::FontEngine;
use super::face::FontFace;
use super::scaler::StrikeMetricsData;
use ristretto_classloader::{Object, Reference, Value};
use ristretto_types::{Result, Thread, VM};
use std::path::Path;
use std::sync::Arc;

/// `Path2D` non-zero winding rule constant.
const WIND_NON_ZERO: i32 = 1;

/// Extracts raw font bytes from a `sun.font.Font2D` / `sun.font.FileFont` Java object.
///
/// Fast path: reads `platName` from disk through `FontEngine::file_cache`.
/// Fallback (custom `FileFont` or `wasm32`): invokes `FileFont.readBlock(II)Ljava/nio/ByteBuffer;`.
///
/// # Errors
///
/// Returns an error if a Java callback fails unexpectedly.
pub(crate) async fn read_font_bytes_from_font2d<T: Thread + 'static>(
    thread: &Arc<T>,
    engine: &FontEngine,
    font: &Value,
    filesize_hint: i32,
) -> Result<Option<Arc<[u8]>>> {
    if font.is_null() {
        return Ok(None);
    }
    let plat_name = {
        let obj = font.as_object_ref()?;
        obj.value("platName")
            .ok()
            .and_then(|v| v.as_string().ok())
            .filter(|s| !s.is_empty())
    };

    if let Some(path_str) = plat_name.as_deref() {
        let path = Path::new(path_str);
        if let Some(bytes) = engine.load_file_bytes(path) {
            return Ok(Some(bytes));
        }
    }

    let _ = (&engine, &plat_name);

    // Fallback: invoke FileFont.readBlock(int offset, int length) if present.
    let file_size = if filesize_hint > 0 {
        filesize_hint
    } else {
        let obj = font.as_object_ref()?;
        obj.value("fileSize")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0)
    };
    if file_size <= 0 {
        return Ok(None);
    }

    let class = font.as_object_ref()?.class().clone();
    let Ok(resolved) = class.resolve_method("readBlock", "(II)Ljava/nio/ByteBuffer;") else {
        return Ok(None);
    };
    let Ok(read_block) = class.select_concrete_method(&resolved) else {
        return Ok(None);
    };
    let total = usize::try_from(file_size).unwrap_or(0);
    let mut out = Vec::with_capacity(total);
    let mut offset = 0usize;
    let chunk_size = 65_536usize;
    while offset < total {
        let len = (total - offset).min(chunk_size);
        let Ok(off_i32) = i32::try_from(offset) else {
            break;
        };
        let Ok(len_i32) = i32::try_from(len) else {
            break;
        };
        let Some(bb) = thread
            .execute(
                &read_block.declaring_class,
                &read_block.method,
                &[font.clone(), Value::Int(off_i32), Value::Int(len_i32)],
            )
            .await?
        else {
            break;
        };
        if bb.is_null() {
            break;
        }
        let chunk_bytes = {
            let bb_obj = bb.as_object_ref()?;
            let hb = bb_obj.value("hb")?;
            let pos = usize::try_from(bb_obj.value("position")?.as_i32().unwrap_or(0)).unwrap_or(0);
            let lim = usize::try_from(bb_obj.value("limit")?.as_i32().unwrap_or(0)).unwrap_or(0);
            let off = usize::try_from(bb_obj.value("offset")?.as_i32().unwrap_or(0)).unwrap_or(0);
            let hb_vec = hb.as_byte_vec_ref()?;
            let start = off.saturating_add(pos).min(hb_vec.len());
            let end = off.saturating_add(lim).min(hb_vec.len());
            hb_vec
                .get(start..end)
                .map_or_default(|s| s.iter().map(|&b| b.cast_unsigned()).collect::<Vec<u8>>())
        };
        if chunk_bytes.is_empty() {
            break;
        }
        offset += chunk_bytes.len();
        out.extend_from_slice(&chunk_bytes);
    }

    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Arc::from(out)))
    }
}

/// Resolves a `FontFace` from a `sun.font.Font2D` object and optional platform native font pointer.
///
/// # Errors
///
/// Returns an error if Java field access fails unexpectedly.
pub(crate) async fn resolve_font_face<T: Thread + 'static>(
    thread: &Arc<T>,
    engine: &FontEngine,
    font: &Value,
    platform_ptr: i64,
) -> Result<Option<Arc<FontFace>>> {
    if let Some(face) = engine.get_face(platform_ptr) {
        return Ok(Some(face));
    }
    if font.is_null() {
        return Ok(None);
    }
    // Check FileFont.scaler.nativeScaler or CFont.nativeFontPtr if present.
    let (scaler_ptr, native_ptr, font_index, family_name, style) = {
        let obj = font.as_object_ref()?;
        let scaler_ptr = obj
            .value("scaler")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| {
                let s = v.as_object_ref().ok()?;
                s.value("nativeScaler").ok()
            })
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        let native_ptr = obj
            .value("nativeFontPtr")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        let font_index = obj
            .value("fontIndex")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let family_name = obj
            .value("fullName")
            .ok()
            .and_then(|v| v.as_string().ok())
            .or_else(|| {
                let v = obj.value("familyName").ok()?;
                v.as_string().ok()
            })
            .unwrap_or_default();
        let style = obj
            .value("style")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        (scaler_ptr, native_ptr, font_index, family_name, style)
    };

    if let Some(face) = engine.get_face(scaler_ptr) {
        return Ok(Some(face));
    }
    if let Some(face) = engine.get_face(native_ptr) {
        return Ok(Some(face));
    }
    if let Some(bytes) = read_font_bytes_from_font2d(thread, engine, font, 0).await? {
        let idx = u32::try_from(font_index.max(0)).unwrap_or(0);
        if let Some(face) = FontFace::from_bytes(bytes, idx) {
            return Ok(Some(Arc::new(face)));
        }
    }
    if !family_name.is_empty() {
        let vm = thread.vm()?;
        if let Some(face) = engine.load_named_font(&family_name, style, Some(vm.java_home())) {
            return Ok(Some(face));
        }
    }
    Ok(None)
}

/// Allocates and populates a `sun/font/StrikeMetrics` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_strike_metrics<T: Thread + 'static>(
    thread: &Arc<T>,
    metrics: &StrikeMetricsData,
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("sun/font/StrikeMetrics").await?;
    let mut object = Object::new(class)?;
    object.set_value("ascentX", Value::Float(metrics.ascent_x))?;
    object.set_value("ascentY", Value::Float(metrics.ascent_y))?;
    object.set_value("descentX", Value::Float(metrics.descent_x))?;
    object.set_value("descentY", Value::Float(metrics.descent_y))?;
    object.set_value("baselineX", Value::Float(metrics.baseline_x))?;
    object.set_value("baselineY", Value::Float(metrics.baseline_y))?;
    object.set_value("leadingX", Value::Float(metrics.leading_x))?;
    object.set_value("leadingY", Value::Float(metrics.leading_y))?;
    object.set_value("maxAdvanceX", Value::Float(metrics.max_advance_x))?;
    object.set_value("maxAdvanceY", Value::Float(metrics.max_advance_y))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::Object(object)).await?)
}

/// Allocates and populates a `java/awt/geom/GeneralPath` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_general_path<T: Thread + 'static>(
    thread: &Arc<T>,
    point_types: Vec<i8>,
    float_coords: Vec<f32>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("java/awt/geom/GeneralPath").await?;
    let mut object = Object::new(class)?;
    let num_types = i32::try_from(point_types.len()).unwrap_or(0);
    let num_coords = i32::try_from(float_coords.len()).unwrap_or(0);
    // Ensure non-empty backing arrays matching GeneralPath() invariants so append/path ops never NPE.
    let types_vec = if point_types.is_empty() {
        vec![0i8; 20]
    } else {
        point_types
    };
    let coords_vec = if float_coords.is_empty() {
        vec![0.0f32; 40]
    } else {
        float_coords
    };
    let types_val =
        Value::try_new_object_async(vm.garbage_collector(), Reference::from(types_vec)).await?;
    let coords_val =
        Value::try_new_object_async(vm.garbage_collector(), Reference::from(coords_vec)).await?;
    object.set_value("windingRule", Value::Int(WIND_NON_ZERO))?;
    object.set_value("pointTypes", types_val)?;
    object.set_value("numTypes", Value::Int(num_types))?;
    object.set_value("floatCoords", coords_val)?;
    object.set_value("numCoords", Value::Int(num_coords))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::Object(object)).await?)
}

/// Allocates and populates a `java/awt/geom/Rectangle2D$Float` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_rect_2d_float<T: Thread + 'static>(
    thread: &Arc<T>,
    bounds: [f32; 4],
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("java/awt/geom/Rectangle2D$Float").await?;
    let mut object = Object::new(class)?;
    object.set_value("x", Value::Float(bounds[0]))?;
    object.set_value("y", Value::Float(bounds[1]))?;
    object.set_value("width", Value::Float(bounds[2]))?;
    object.set_value("height", Value::Float(bounds[3]))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::Object(object)).await?)
}

/// Allocates and populates a `java/awt/geom/Point2D$Float` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_point_2d_float<T: Thread + 'static>(
    thread: &Arc<T>,
    x: f32,
    y: f32,
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("java/awt/geom/Point2D$Float").await?;
    let mut object = Object::new(class)?;
    object.set_value("x", Value::Float(x))?;
    object.set_value("y", Value::Float(y))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::Object(object)).await?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn file_font_reads_from_its_open_channel_after_unlink() -> Result<()> {
        let (vm, _) = crate::test::java17_thread().await?;
        let thread = vm
            .thread_handles()
            .get(&1)
            .await
            .expect("main Java thread")
            .thread
            .clone();
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("open.ttf");
        let mut data = super::super::TEST_FONT.to_vec();
        // Trailing padding makes the fallback read two blocks. Keep the final bytes distinct.
        data.resize(70_000, 0);
        data.extend_from_slice(b"font trailer");
        std::fs::write(&path, &data)?;
        let font = thread
            .object(
                "sun/font/TrueTypeFont",
                "Ljava/lang/String;Ljava/lang/Object;IZ",
                &[
                    path.to_string_lossy().as_ref().to_object(&thread).await?,
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                ],
            )
            .await?;
        thread
            .invoke(
                "sun/font/TrueTypeFont",
                "readBlock(II)Ljava/nio/ByteBuffer;",
                &[font.clone(), Value::Int(0), Value::Int(4)],
            )
            .await?;
        std::fs::remove_file(path)?;
        let engine = FontEngine::default();
        let recovered = read_font_bytes_from_font2d(&thread, &engine, &font, 0).await?;
        assert_eq!(recovered.as_deref(), Some(data.as_slice()));
        let face = resolve_font_face(&thread, &engine, &font, 0)
            .await?
            .expect("open font face");
        assert_ne!(face.map_char(u32::from('A')), 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_read_font_bytes_null_plain_and_disk() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;

        assert!(
            read_font_bytes_from_font2d(&thread, &engine, &Value::null(), 0)
                .await?
                .is_none()
        );
        let obj_cls = thread.class("java/lang/Object").await?;
        let plain = Value::from_object(vm.garbage_collector(), Object::new(obj_cls)?);
        assert!(
            read_font_bytes_from_font2d(&thread, &engine, &plain, 16)
                .await?
                .is_none()
        );
        assert!(
            read_font_bytes_from_font2d(&thread, &engine, &plain, 0)
                .await?
                .is_none()
        );

        let tmp = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        let ttf_path = tmp.path().join("disk.ttf");
        std::fs::write(&ttf_path, super::super::TEST_FONT)?;
        let ttf_cls = thread.class("sun/font/TrueTypeFont").await?;
        let mut disk_font = Object::new(ttf_cls)?;
        let _ = disk_font.set_value(
            "platName",
            ttf_path
                .to_string_lossy()
                .as_ref()
                .to_object(&thread)
                .await?,
        );
        let disk_val = Value::from_object(vm.garbage_collector(), disk_font);
        assert!(
            read_font_bytes_from_font2d(&thread, &engine, &disk_val, 0)
                .await?
                .is_some()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_resolve_font_face_fallbacks() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;

        assert!(
            resolve_font_face(&thread, &engine, &Value::null(), 0)
                .await?
                .is_none()
        );
        let face = Arc::new(
            FontFace::from_bytes(Arc::from(super::super::TEST_FONT), 0).expect("test face"),
        );
        let handle = engine.insert_face(face);
        assert!(
            resolve_font_face(&thread, &engine, &Value::null(), handle)
                .await?
                .is_some()
        );

        let ttf_cls = thread.class("sun/font/TrueTypeFont").await?;
        let scaler_cls = thread.class("sun/font/FreetypeFontScaler").await?;
        let mut scaler_obj = Object::new(scaler_cls)?;
        let _ = scaler_obj.set_value("nativeScaler", Value::Long(handle));
        let mut scaled_font = Object::new(ttf_cls.clone())?;
        let _ = scaled_font.set_value(
            "scaler",
            Value::from_object(vm.garbage_collector(), scaler_obj),
        );
        let scaled_val = Value::from_object(vm.garbage_collector(), scaled_font);
        assert!(
            resolve_font_face(&thread, &engine, &scaled_val, 0)
                .await?
                .is_some()
        );

        let mut named_font = Object::new(ttf_cls.clone())?;
        let _ = named_font.set_value("familyName", "SansSerif".to_object(&thread).await?);
        let named_val = Value::from_object(vm.garbage_collector(), named_font);
        let _ = resolve_font_face(&thread, &engine, &named_val, 0).await?;

        let empty_font = Value::from_object(vm.garbage_collector(), Object::new(ttf_cls)?);
        assert!(
            resolve_font_face(&thread, &engine, &empty_font, 0)
                .await?
                .is_none()
        );
        Ok(())
    }
}
