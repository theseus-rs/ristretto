use crate::sun::font::engine::FontEngine;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Preferred fallback font families for `CFont.getCascadeList`.
const CASCADE_CANDIDATES: &[&str] = &[
    "Lucida Grande",
    "Helvetica",
    "Arial Unicode MS",
    "Apple Symbols",
    "Geeza Pro",
    "Hiragino Sans",
    "PingFang SC",
    "Apple Color Emoji",
];

#[intrinsic_method("sun/font/CFont.createNativeFont(Ljava/lang/String;I)J", Any)]
pub fn create_native_font<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let style = parameters.pop_int()?;
    let native_font_name = parameters.pop()?;
    if native_font_name.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let name = native_font_name.as_string()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(face) = engine.load_named_font(&name, style, Some(vm.java_home())) else {
        return Ok(Some(Value::Long(0)));
    };
    let handle = engine.insert_face(face);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/font/CFont.disposeNativeFont(J)V", Any)]
pub fn dispose_native_font<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_font_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    engine.remove_face(native_font_ptr);
    Ok(None)
}

#[intrinsic_method("sun/font/CFont.getCGFontPtrNative(J)J", GreaterThan(JAVA_8))]
pub fn get_cg_font_ptr_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/font/CFont.getCascadeList(JLjava/util/ArrayList;)V", Any)]
pub async fn get_cascade_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let list_of_string = parameters.pop()?;
    let native_font_ptr = parameters.pop_long()?;
    if list_of_string.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let self_family = engine
        .get_face(native_font_ptr)
        .map_or_default(|f| f.family_name.to_ascii_lowercase());
    let catalog = engine.os_catalog(Some(vm.java_home()));

    let mut fallbacks = Vec::new();
    for &candidate in CASCADE_CANDIDATES {
        let lower = candidate.to_ascii_lowercase();
        if lower == self_family {
            continue;
        }
        if let Some(found) = catalog.faces.iter().find(|face| {
            face.family_name.eq_ignore_ascii_case(candidate)
                || face.full_name.eq_ignore_ascii_case(candidate)
        }) {
            let name = if found.ps_name.is_empty() {
                found.full_name.clone()
            } else {
                found.ps_name.clone()
            };
            if !fallbacks.contains(&name) {
                fallbacks.push(name);
            }
        }
    }

    if fallbacks.is_empty() {
        return Ok(None);
    }

    let array_list_class = list_of_string.as_object_ref()?.class().clone();
    let add_method = array_list_class.try_get_method("add", "(Ljava/lang/Object;)Z")?;
    for name in fallbacks {
        let name_obj = name.as_str().to_object(&thread).await?;
        thread
            .execute(
                &array_list_class,
                &add_method,
                &[list_of_string.clone(), name_obj],
            )
            .await?;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/font/CFont.getLayoutTableCacheNative(J)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_layout_table_cache_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Long(native_font_ptr)))
}

#[intrinsic_method("sun/font/CFont.getTableBytesNative(JI)[B", Any)]
pub fn get_table_bytes_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop_int()?;
    let native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let Some(face) = engine.get_face(native_font_ptr) else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(bytes) = face.table_bytes(tag) else {
        return Ok(Some(Value::Object(None)));
    };
    let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
    let arr = Value::try_new_object(vm.garbage_collector(), Reference::from(signed))?;
    Ok(Some(arr))
}

#[intrinsic_method("sun/font/CFont.getWeightNative(J)F", Any)]
pub fn get_weight_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let weight = engine.get_face(native_font_ptr).map_or(0.0f32, |face| {
        if face.weight_class == 400 {
            0.0
        } else {
            (f32::from(face.weight_class) / 500.0) - 1.0
        }
    });
    Ok(Some(Value::Float(weight)))
}

#[intrinsic_method("sun/font/CFont.getWidthNative(J)F", Any)]
pub fn get_width_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let width = engine
        .get_face(native_font_ptr)
        .map_or(0.0f32, |face| match face.width_class {
            1 => -0.5,
            2 => -0.375,
            3 => -0.25,
            4 => -0.125,
            6 => 0.125,
            7 => 0.25,
            8 => 0.5,
            9 => 0.75,
            _ => 0.0,
        });
    Ok(Some(Value::Float(width)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_create_and_dispose_native_font() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let name = "Helvetica".to_object(&thread).await?;
        let result =
            create_native_font(thread.clone(), Parameters::new(vec![name, Value::Int(0)]))?;
        let Some(Value::Long(ptr)) = result else {
            panic!("expected long handle");
        };
        assert_ne!(ptr, 0);

        let cg_ptr =
            get_cg_font_ptr_native(thread.clone(), Parameters::new(vec![Value::Long(ptr)]))?;
        assert_eq!(cg_ptr, Some(Value::Long(ptr)));

        let cmap_tag = i32::from_be_bytes(*b"cmap");
        let cmap = get_table_bytes_native(
            thread.clone(),
            Parameters::new(vec![Value::Long(ptr), Value::Int(cmap_tag)]),
        )?;
        assert!(matches!(cmap, Some(v) if !v.is_null()));

        let weight = get_weight_native(thread.clone(), Parameters::new(vec![Value::Long(ptr)]))?;
        assert!(matches!(weight, Some(Value::Float(_))));

        let width = get_width_native(thread.clone(), Parameters::new(vec![Value::Long(ptr)]))?;
        assert!(matches!(width, Some(Value::Float(_))));

        let disposed = dispose_native_font(thread, Parameters::new(vec![Value::Long(ptr)]))?;
        assert_eq!(disposed, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_cascade_list_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_cascade_list(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_layout_table_cache_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_layout_table_cache_native(thread, Parameters::new(vec![Value::Long(7)]))?;
        assert_eq!(result, Some(Value::Long(7)));
        Ok(())
    }

    #[tokio::test]
    async fn test_awt_bold_font_initialization() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let font_name = "SansSerif".to_object(&thread).await?;
        let font = vm
            .object(
                "java.awt.Font",
                "Ljava/lang/String;II",
                &[font_name, Value::Int(1), Value::Int(18)],
            )
            .await?;
        let family = vm
            .try_invoke(
                "java.awt.Font",
                "getFamily()Ljava/lang/String;",
                std::slice::from_ref(&font),
            )
            .await?
            .as_string()?;
        assert_eq!(family, "SansSerif");

        let description = vm
            .try_invoke("java.awt.Font", "toString()Ljava/lang/String;", &[font])
            .await?
            .as_string()?;
        assert!(description.contains("family=SansSerif"), "{description}");
        assert!(description.contains("style=bold"), "{description}");
        assert!(description.contains("size=18"), "{description}");
        Ok(())
    }
}
