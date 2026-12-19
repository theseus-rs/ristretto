use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, MacTrayIconRecord};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, TrayIconConfig};
use std::sync::Arc;

fn update_tray_icon_backend<V: ristretto_types::VM + ?Sized>(
    vm: &V,
    mac: &MacOsAwtState,
    model: i64,
) {
    let Some(backend) = AwtDisplayState::backend(vm) else {
        return;
    };
    let Some(rec) = mac.tray_icons.read().get(&model).cloned() else {
        return;
    };
    let (width, height, rgba) = if rec.image_ptr != 0
        && let Some(img) = mac.images.read().get(&rec.image_ptr)
    {
        let mut bytes = Vec::with_capacity(img.pixels.len().saturating_mul(4));
        for &px in &img.pixels {
            bytes.push(((px >> 16) & 0xFF) as u8);
            bytes.push(((px >> 8) & 0xFF) as u8);
            bytes.push((px & 0xFF) as u8);
            bytes.push(((px >> 24) & 0xFF) as u8);
        }
        (img.width, img.height, bytes)
    } else {
        (0, 0, Vec::new())
    };
    let _ = backend.tray_update(TrayIconConfig {
        id: rec.backend_id,
        tooltip: rec.tooltip,
        width,
        height,
        rgba,
    });
}

#[intrinsic_method("sun/lwawt/macosx/CTrayIcon.nativeCreate()J", Any)]
pub fn native_create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    let backend_id = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend
            .tray_add(TrayIconConfig {
                id: 0,
                tooltip: String::new(),
                width: 0,
                height: 0,
                rgba: Vec::new(),
            })
            .unwrap_or(0)
    } else {
        0
    };
    mac.tray_icons.write().insert(
        handle,
        MacTrayIconRecord {
            backend_id,
            tooltip: String::new(),
            image_ptr: 0,
        },
    );
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTrayIcon.nativeGetIconLocation(J)Ljava/awt/geom/Point2D;",
    Any
)]
pub async fn native_get_icon_location<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _tray_icon_model = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let screen = AwtDisplayState::primary_screen(vm.as_ref());
    let x = f64::from(screen.width.saturating_sub(40));
    let pt = thread
        .object(
            "java/awt/geom/Point2D$Double",
            "DD",
            &[Value::Double(x), Value::Double(12.0)],
        )
        .await?;
    Ok(Some(pt))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTrayIcon.nativeSetToolTip(JLjava/lang/String;)V",
    Any
)]
pub fn native_set_tool_tip<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let jtooltip = parameters.pop()?;
    let model = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let tip = if jtooltip.is_null() {
        String::new()
    } else {
        jtooltip.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        if let Some(rec) = mac.tray_icons.write().get_mut(&model) {
            rec.tooltip = tip;
        }
        update_tray_icon_backend(vm.as_ref(), &mac, model);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTrayIcon.nativeShowNotification(JLjava/lang/String;Ljava/lang/String;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn native_show_notification<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _nsimage = parameters.pop_long()?;
    let jtext = parameters.pop()?;
    let jcaption = parameters.pop()?;
    let model = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let caption = if jcaption.is_null() {
        String::new()
    } else {
        jcaption.as_string()?
    };
    let text = if jtext.is_null() {
        String::new()
    } else {
        jtext.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.tray_icons.read().get(&model)
        && rec.backend_id != 0
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.tray_notify(rec.backend_id, &caption, &text);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTrayIcon.setNativeImage(JJZ)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn set_native_image_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _autosize = parameters.pop_bool()?;
    let nsimage = parameters.pop_long()?;
    let model = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        if let Some(rec) = mac.tray_icons.write().get_mut(&model) {
            rec.image_ptr = nsimage;
        }
        update_tray_icon_backend(vm.as_ref(), &mac, model);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CTrayIcon.setNativeImage(JJZZ)V",
    GreaterThan(JAVA_11)
)]
pub fn set_native_image_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _template = parameters.pop_bool()?;
    let _autosize = parameters.pop_bool()?;
    let nsimage = parameters.pop_long()?;
    let model = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        if let Some(rec) = mac.tray_icons.write().get_mut(&model) {
            rec.image_ptr = nsimage;
        }
        update_tray_icon_backend(vm.as_ref(), &mac, model);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_tray_icon() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(model)) = native_create(thread.clone(), Parameters::default())? else {
            panic!("expected tray handle");
        };
        assert_ne!(model, 0);
        let loc =
            native_get_icon_location(thread.clone(), Parameters::new(vec![Value::Long(model)]))
                .await?
                .expect("point");
        assert!(!loc.is_null());
        assert_eq!(
            native_set_tool_tip(
                thread.clone(),
                Parameters::new(vec![Value::Long(model), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            native_show_notification(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(model),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Long(0),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_native_image_1(
                thread,
                Parameters::new(vec![
                    Value::Long(model),
                    Value::Long(0),
                    Value::from(true),
                    Value::from(false),
                ]),
            )?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_set_native_image_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        assert_eq!(
            set_native_image_0(
                thread,
                Parameters::new(vec![Value::Long(0), Value::Long(0), Value::from(false)]),
            )?,
            None
        );
        Ok(())
    }
}
