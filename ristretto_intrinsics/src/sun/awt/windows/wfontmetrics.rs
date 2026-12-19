use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

fn font_point_size(this: &Value) -> i32 {
    if this.is_null() {
        return 12;
    }
    let Ok(obj) = this.as_object_ref() else {
        return 12;
    };
    let Ok(font) = obj.value("font") else {
        return 12;
    };
    if font.is_null() {
        return 12;
    }
    font.as_object_ref()
        .ok()
        .and_then(|f| f.value("size").ok())
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(12)
        .max(6)
}

fn char_advance(ch: u32, size: i32) -> i32 {
    let base = (size * 6 + 5) / 10;
    match ch {
        0..=31 => 0,
        32 | 105 | 108 | 73 | 46 | 44 | 58 | 59 | 33 | 124 => (base / 2).max(2),
        109 | 119 | 77 | 87 => (base * 3) / 2,
        _ => base.max(4),
    }
}

#[intrinsic_method("sun/awt/windows/WFontMetrics.bytesWidth([BII)I", Any)]
pub fn bytes_width<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let data = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if data.is_null() || len <= 0 || off < 0 {
        return Ok(Some(Value::Int(0)));
    }
    let size = font_point_size(&this);
    let bytes = data.as_byte_vec_ref()?;
    let start = usize::try_from(off).unwrap_or(0).min(bytes.len());
    let end = start
        .saturating_add(usize::try_from(len).unwrap_or(0))
        .min(bytes.len());
    let mut total = 0i32;
    if let Some(slice) = bytes.get(start..end) {
        for &b in slice {
            total = total.saturating_add(char_advance(u32::from(b.cast_unsigned()), size));
        }
    }
    Ok(Some(Value::Int(total)))
}

#[intrinsic_method("sun/awt/windows/WFontMetrics.charsWidth([CII)I", Any)]
pub fn chars_width<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let data = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if data.is_null() || len <= 0 || off < 0 {
        return Ok(Some(Value::Int(0)));
    }
    let size = font_point_size(&this);
    let chars = data.as_char_vec_ref()?;
    let start = usize::try_from(off).unwrap_or(0).min(chars.len());
    let end = start
        .saturating_add(usize::try_from(len).unwrap_or(0))
        .min(chars.len());
    let mut total = 0i32;
    if let Some(slice) = chars.get(start..end) {
        for &ch in slice {
            total = total.saturating_add(char_advance(u32::from(ch), size));
        }
    }
    Ok(Some(Value::Int(total)))
}

#[intrinsic_method("sun/awt/windows/WFontMetrics.init()V", Any)]
pub async fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if this.is_null() {
        return Ok(None);
    }
    let size = font_point_size(&this);
    let ascent = (size * 8 + 5) / 10;
    let descent = (size * 2 + 5) / 10;
    let leading = (size / 8).max(1);
    let height = ascent + descent + leading;
    let max_advance = ((size * 9 + 5) / 10).max(6);
    let widths: Vec<i32> = (0u32..256).map(|c| char_advance(c, size)).collect();
    let vm = thread.vm()?;
    let widths_val =
        Value::try_new_object_async(vm.garbage_collector(), Reference::from(widths)).await?;
    let mut obj = this.as_object_mut()?;
    let _ = obj.set_value("widths", widths_val);
    let _ = obj.set_value("ascent", Value::Int(ascent));
    let _ = obj.set_value("descent", Value::Int(descent));
    let _ = obj.set_value("leading", Value::Int(leading));
    let _ = obj.set_value("height", Value::Int(height));
    let _ = obj.set_value("maxAscent", Value::Int(ascent));
    let _ = obj.set_value("maxDescent", Value::Int(descent));
    let _ = obj.set_value("maxHeight", Value::Int(height));
    let _ = obj.set_value("maxAdvance", Value::Int(max_advance));
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFontMetrics.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFontMetrics.stringWidth(Ljava/lang/String;)I", Any)]
pub fn string_width<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let str_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if str_val.is_null() {
        return Ok(Some(Value::Int(0)));
    }
    let size = font_point_size(&this);
    let s = str_val.as_string()?;
    let mut total = 0i32;
    for ch in s.chars() {
        total = total.saturating_add(char_advance(u32::from(ch), size));
    }
    Ok(Some(Value::Int(total)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_wfontmetrics_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(init(thread.clone(), Parameters::default()).await?, None);
        assert_eq!(
            bytes_width(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(0)]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            chars_width(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(0)]),
            )?,
            Some(Value::Int(0))
        );
        let hello = "Hello".to_object(&thread).await?;
        let w = string_width(thread, Parameters::new(vec![hello]))?
            .expect("width")
            .as_i32()?;
        assert!(w > 0);
        Ok(())
    }
}
