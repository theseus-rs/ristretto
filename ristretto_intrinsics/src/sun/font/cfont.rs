use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// `java.awt.Font.BOLD` bit mask.
const FONT_STYLE_BOLD: i32 = 1;

/// Per-VM headless native font handle registry for `sun.font.CFont`.
#[derive(Debug)]
struct CFontRegistry {
    next_id: AtomicI64,
    styles: RwLock<AHashMap<i64, i32>>,
}

impl Default for CFontRegistry {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(1),
            styles: RwLock::new(AHashMap::new()),
        }
    }
}

impl CFontRegistry {
    fn create(&self, style: i32) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.styles.write().insert(id, style);
        id
    }

    fn dispose(&self, handle: i64) {
        self.styles.write().remove(&handle);
    }

    fn style(&self, handle: i64) -> Option<i32> {
        self.styles.read().get(&handle).copied()
    }
}

fn registry<T: Thread + 'static>(thread: &Arc<T>) -> Result<Arc<CFontRegistry>> {
    let vm = thread.vm()?;
    vm.resource_manager().get_or_init(CFontRegistry::default)
}

#[intrinsic_method("sun/font/CFont.createNativeFont(Ljava/lang/String;I)J", Any)]
pub fn create_native_font<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let style = parameters.pop_int()?;
    let _native_font_name = parameters.pop_reference()?;
    let handle = registry(&thread)?.create(style);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/font/CFont.disposeNativeFont(J)V", Any)]
pub fn dispose_native_font<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_font_ptr = parameters.pop_long()?;
    if native_font_ptr != 0 {
        registry(&thread)?.dispose(native_font_ptr);
    }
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
pub fn get_cascade_list<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _list_of_string = parameters.pop_reference()?;
    let _native_font_ptr = parameters.pop_long()?;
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
    let _native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Long(0)))
}

#[intrinsic_method("sun/font/CFont.getTableBytesNative(JI)[B", Any)]
pub fn get_table_bytes_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _tag = parameters.pop_int()?;
    let _native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/font/CFont.getWeightNative(J)F", Any)]
pub fn get_weight_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let is_bold = registry(&thread)?
        .style(native_font_ptr)
        .is_some_and(|style| (style & FONT_STYLE_BOLD) != 0);
    // CFont.getWeight() maps 0.0f -> 400 (normal) and (w + 1.0f) * 500.0f -> 700 (bold) for 0.4f.
    let weight = if is_bold { 0.4f32 } else { 0.0f32 };
    Ok(Some(Value::Float(weight)))
}

#[intrinsic_method("sun/font/CFont.getWidthNative(J)F", Any)]
pub fn get_width_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _native_font_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    // CFont.getWidth() maps 0.0f to Font2D.FWIDTH_NORMAL (5).
    Ok(Some(Value::Float(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_create_and_dispose_native_font() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let created = create_native_font(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Int(FONT_STYLE_BOLD)]),
        )?;
        let handle = created.expect("native font handle").as_i64()?;
        assert!(handle > 0);

        let weight = get_weight_native(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(handle)]),
        )?;
        assert_eq!(weight, Some(Value::Float(0.4)));

        let disposed =
            dispose_native_font(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(disposed, None);

        let weight_after_dispose = get_weight_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(handle)]),
        )?;
        assert_eq!(weight_after_dispose, Some(Value::Float(0.0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_cg_font_ptr_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_cg_font_ptr_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(42)]),
        )?;
        assert_eq!(result, Some(Value::Long(42)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_cascade_list() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_cascade_list(
            thread,
            Parameters::new(vec![Value::Long(1), Value::Object(None)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_layout_table_cache_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_layout_table_cache_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(1)]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_table_bytes_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_table_bytes_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(1), Value::Int(0)]),
        )?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_weight_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_weight_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?;
        assert_eq!(result, Some(Value::Float(0.0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_width_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_width_native(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?;
        assert_eq!(result, Some(Value::Float(0.0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_font_styles_and_independent_handles() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let styles = [0, FONT_STYLE_BOLD, 2, FONT_STYLE_BOLD | 2];
        let mut handles = Vec::new();
        for style in styles {
            let handle = create_native_font(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Int(style)]),
            )?
            .expect("native font handle")
            .as_i64()?;
            assert!(handle > 0);
            handles.push(handle);
        }

        // All handles are unique
        let mut unique = handles.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), handles.len());

        // Plain and italic map to 0.0; bold and bold-italic map to 0.4
        let expected_weights = [0.0f32, 0.4f32, 0.0f32, 0.4f32];
        for (&handle, &expected) in handles.iter().zip(&expected_weights) {
            let weight = get_weight_native(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(handle)]),
            )?;
            assert_eq!(weight, Some(Value::Float(expected)));
        }

        // Disposing one handle does not affect others, and double-dispose is safe
        let [_, bold_handle, _, bold_italic_handle] = handles.as_slice() else {
            return Err(ristretto_types::Error::InternalError(
                "expected 4 font handles".to_string(),
            ));
        };
        let bold_handle = *bold_handle;
        let bold_italic_handle = *bold_italic_handle;
        assert_eq!(
            dispose_native_font(
                thread.clone(),
                Parameters::new(vec![Value::Long(bold_handle)])
            )?,
            None
        );
        assert_eq!(
            dispose_native_font(
                thread.clone(),
                Parameters::new(vec![Value::Long(bold_handle)])
            )?,
            None
        );
        assert_eq!(
            get_weight_native(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(bold_handle)]),
            )?,
            Some(Value::Float(0.0))
        );
        assert_eq!(
            get_weight_native(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Long(bold_italic_handle)]),
            )?,
            Some(Value::Float(0.4))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_awt_bold_font_initialization() -> Result<()> {
        use ristretto_types::JavaObject;

        let (vm, thread) = crate::test::thread().await?;
        let font_name = "SansSerif".to_object(&thread).await?;
        let font = vm
            .object(
                "java.awt.Font",
                "Ljava/lang/String;II",
                &[font_name, Value::Int(FONT_STYLE_BOLD), Value::Int(18)],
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
