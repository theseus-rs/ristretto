use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

async fn set_bool_prop<T: Thread + 'static>(
    thread: &Arc<T>,
    this: &Value,
    key: &str,
    val: bool,
) -> Result<()> {
    let k = key.to_object(thread).await?;
    let _ = thread
        .invoke(
            "sun/awt/windows/WDesktopProperties",
            "setBooleanProperty(Ljava/lang/String;Z)V",
            &[this.clone(), k, Value::from(val)],
        )
        .await;
    Ok(())
}

async fn set_int_prop<T: Thread + 'static>(
    thread: &Arc<T>,
    this: &Value,
    key: &str,
    val: i32,
) -> Result<()> {
    let k = key.to_object(thread).await?;
    let _ = thread
        .invoke(
            "sun/awt/windows/WDesktopProperties",
            "setIntegerProperty(Ljava/lang/String;I)V",
            &[this.clone(), k, Value::Int(val)],
        )
        .await;
    Ok(())
}

async fn set_str_prop<T: Thread + 'static>(
    thread: &Arc<T>,
    this: &Value,
    key: &str,
    val: &str,
) -> Result<()> {
    let k = key.to_object(thread).await?;
    let v = val.to_object(thread).await?;
    let _ = thread
        .invoke(
            "sun/awt/windows/WDesktopProperties",
            "setStringProperty(Ljava/lang/String;Ljava/lang/String;)V",
            &[this.clone(), k, v],
        )
        .await;
    Ok(())
}

async fn set_color_prop<T: Thread + 'static>(
    thread: &Arc<T>,
    this: &Value,
    key: &str,
    r: i32,
    g: i32,
    b: i32,
) -> Result<()> {
    let k = key.to_object(thread).await?;
    let _ = thread
        .invoke(
            "sun/awt/windows/WDesktopProperties",
            "setColorProperty(Ljava/lang/String;III)V",
            &[this.clone(), k, Value::Int(r), Value::Int(g), Value::Int(b)],
        )
        .await;
    Ok(())
}

async fn set_font_prop<T: Thread + 'static>(
    thread: &Arc<T>,
    this: &Value,
    key: &str,
    face: &str,
    style: i32,
    size: i32,
) -> Result<()> {
    let k = key.to_object(thread).await?;
    let f = face.to_object(thread).await?;
    let _ = thread
        .invoke(
            "sun/awt/windows/WDesktopProperties",
            "setFontProperty(Ljava/lang/String;Ljava/lang/String;II)V",
            &[this.clone(), k, f, Value::Int(style), Value::Int(size)],
        )
        .await;
    Ok(())
}

#[intrinsic_method("sun/awt/windows/WDesktopProperties.getWindowsParameters()V", Any)]
pub async fn get_windows_parameters<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if this.is_null() {
        return Ok(None);
    }

    // Visual style / theme & font smoothing flags
    set_bool_prop(&thread, &this, "win.xpstyle.themeActive", true).await?;
    set_str_prop(&thread, &this, "win.xpstyle.colorName", "NormalColor").await?;
    set_str_prop(&thread, &this, "win.xpstyle.sizeName", "NormalSize").await?;
    set_bool_prop(&thread, &this, "win.text.fontSmoothingOn", true).await?;
    set_int_prop(&thread, &this, "win.text.fontSmoothingType", 2).await?;
    set_int_prop(&thread, &this, "win.text.fontSmoothingContrast", 1200).await?;
    set_int_prop(&thread, &this, "win.text.fontSmoothingOrientation", 1).await?;
    set_bool_prop(&thread, &this, "win.highContrast.on", false).await?;
    set_bool_prop(&thread, &this, "win.menu.keyboardCuesOn", true).await?;
    set_bool_prop(&thread, &this, "win.frame.fullWindowDragsOn", true).await?;
    set_int_prop(&thread, &this, "awt.multiClickInterval", 500).await?;
    set_int_prop(&thread, &this, "win.scrollbar.width", 17).await?;
    set_int_prop(&thread, &this, "win.scrollbar.height", 17).await?;
    set_int_prop(&thread, &this, "win.frame.captionHeight", 22).await?;
    set_int_prop(&thread, &this, "win.frame.sizingBorderWidth", 4).await?;

    // Standard Windows 10 palette colors
    for &(key, r, g, b) in &[
        ("win.desktop.backgroundColor", 0, 120, 215),
        ("win.frame.activeCaptionColor", 153, 180, 209),
        ("win.frame.captionTextColor", 0, 0, 0),
        ("win.frame.inactiveCaptionColor", 191, 205, 219),
        ("win.frame.inactiveCaptionTextColor", 0, 0, 0),
        ("win.frame.backgroundColor", 255, 255, 255),
        ("win.frame.textColor", 0, 0, 0),
        ("win.menu.backgroundColor", 240, 240, 240),
        ("win.menu.textColor", 0, 0, 0),
        ("win.menubar.backgroundColor", 240, 240, 240),
        ("win.text.backgroundColor", 255, 255, 255),
        ("win.text.textColor", 0, 0, 0),
        ("win.item.highlightColor", 0, 120, 215),
        ("win.item.highlightTextColor", 255, 255, 255),
        ("win.text.grayedTextColor", 109, 109, 109),
        ("win.3d.backgroundColor", 240, 240, 240),
        ("win.3d.highlightColor", 255, 255, 255),
        ("win.3d.lightColor", 227, 227, 227),
        ("win.3d.shadowColor", 160, 160, 160),
        ("win.3d.darkShadowColor", 105, 105, 105),
        ("win.button.textColor", 0, 0, 0),
        ("win.scrollbar.backgroundColor", 200, 200, 200),
        ("win.tooltip.backgroundColor", 255, 255, 225),
        ("win.tooltip.textColor", 0, 0, 0),
        ("win.mdi.backgroundColor", 171, 171, 171),
    ] {
        set_color_prop(&thread, &this, key, r, g, b).await?;
    }

    // Standard Windows UI fonts
    for &(key, face, style, size) in &[
        ("win.defaultGUI.font", "Segoe UI", 0, 12),
        ("win.frame.captionFont", "Segoe UI", 0, 12),
        ("win.frame.smallCaptionFont", "Segoe UI", 0, 11),
        ("win.menu.font", "Segoe UI", 0, 12),
        ("win.messagebox.font", "Segoe UI", 0, 12),
        ("win.status.font", "Segoe UI", 0, 12),
        ("win.icon.font", "Segoe UI", 0, 12),
        ("win.ansiVar.font", "SansSerif", 0, 12),
        ("win.ansiFixed.font", "Monospaced", 0, 12),
        ("win.oemFixed.font", "Monospaced", 0, 12),
        ("win.deviceDefault.font", "SansSerif", 0, 12),
    ] {
        set_font_prop(&thread, &this, key, face, style, size).await?;
    }

    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WDesktopProperties.init()V", Any)]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if !this.is_null()
        && let Ok(mut obj) = this.as_object_mut()
    {
        let _ = obj.set_value("pData", Value::Long(1));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WDesktopProperties.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WDesktopProperties.playWindowsSound(Ljava/lang/String;)V",
    Any
)]
pub fn play_windows_sound<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.beep();
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wdesktopproperties_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(init(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            get_windows_parameters(thread.clone(), Parameters::default()).await?,
            None
        );
        assert_eq!(
            play_windows_sound(thread, Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        Ok(())
    }
}
