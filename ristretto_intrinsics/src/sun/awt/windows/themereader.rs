use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::{Any, Equal, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn open_theme_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    widget_val: &Value,
    dpi: i32,
) -> Result<Option<Value>> {
    if widget_val.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let widget = widget_val.as_string()?.to_ascii_lowercase();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let handle = win_state.next_handle();
    win_state
        .themes
        .write()
        .insert(handle, (widget, dpi.max(96)));
    Ok(Some(Value::Long(handle)))
}

fn theme_widget_name<T: Thread + 'static>(thread: &Arc<T>, theme: i64) -> String {
    thread
        .vm()
        .ok()
        .and_then(|vm| Win32AwtState::try_for_vm(vm.as_ref()))
        .and_then(|ws| ws.themes.read().get(&theme).map(|(w, _)| w.clone()))
        .unwrap_or_default()
}

fn fill_buf_rect(buf: &mut [i32], stride: usize, x: i32, y: i32, w: i32, h: i32, argb: u32) {
    if w <= 0 || h <= 0 || stride == 0 {
        return;
    }
    let signed = argb.cast_signed();
    let x0 = usize::try_from(x.max(0)).unwrap_or(0);
    let y0 = usize::try_from(y.max(0)).unwrap_or(0);
    let x1 = usize::try_from(x.saturating_add(w).max(0))
        .unwrap_or(0)
        .min(stride);
    let y1 = usize::try_from(y.saturating_add(h).max(0)).unwrap_or(0);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    for py in y0..y1 {
        let row = py * stride;
        if let Some(slice) = buf.get_mut(row + x0..row + x1) {
            slice.fill(signed);
        }
    }
}

fn draw_buf_border(buf: &mut [i32], stride: usize, w: i32, h: i32, argb: u32) {
    fill_buf_rect(buf, stride, 0, 0, w, 1, argb);
    fill_buf_rect(buf, stride, 0, h - 1, w, 1, argb);
    fill_buf_rect(buf, stride, 0, 0, 1, h, argb);
    fill_buf_rect(buf, stride, w - 1, 0, 1, h, argb);
}

#[intrinsic_method("sun/awt/windows/ThemeReader.closeTheme(J)V", Any)]
pub fn close_theme<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let theme = parameters.pop_long()?;
    if theme != 0 {
        let vm = thread.vm()?;
        if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
            ws.themes.write().remove(&theme);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/ThemeReader.getBoolean(JIII)Z", Any)]
pub fn get_boolean<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _prop = parameters.pop_int()?;
    let _state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.getColor(JIII)Ljava/awt/Color;", Any)]
pub async fn get_color<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = parameters.pop_int()?;
    let state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let theme = parameters.pop_long()?;
    let widget = theme_widget_name(&thread, theme);

    // TMT_TEXTCOLOR = 3803, TMT_FILLCOLOR = 3802, TMT_BORDERCOLOR = 3801
    let (r, g, b) = match prop {
        3801 => (0xAD, 0xAD, 0xAD),
        3802 => {
            if widget.contains("edit") || widget.contains("list") || widget.contains("tree") {
                (0xFF, 0xFF, 0xFF)
            } else {
                (0xF0, 0xF0, 0xF0)
            }
        }
        3803 => {
            if state == 4 {
                (0x80, 0x80, 0x80)
            } else {
                (0x00, 0x00, 0x00)
            }
        }
        _ => (0xF0, 0xF0, 0xF0),
    };
    let color = thread
        .object(
            "java/awt/Color",
            "III",
            &[Value::Int(r), Value::Int(g), Value::Int(b)],
        )
        .await?;
    Ok(Some(color))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.getEnum(JIII)I", Any)]
pub fn get_enum<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _prop = parameters.pop_int()?;
    let _state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.getInt(JIII)I", Any)]
pub fn get_int<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = parameters.pop_int()?;
    let _state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    // TMT_BORDERSIZE = 2403, TMT_PROGRESSCHUNKSIZE = 2411, TMT_PROGRESSSPACESIZE = 2412
    let val = match prop {
        2403 => 1,
        2411 => 8,
        2412 => 2,
        _ => 0,
    };
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method(
    "sun/awt/windows/ThemeReader.getPartSize(JII)Ljava/awt/Dimension;",
    Any
)]
pub async fn get_part_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _state = parameters.pop_int()?;
    let part = parameters.pop_int()?;
    let theme = parameters.pop_long()?;
    let widget = theme_widget_name(&thread, theme);
    let (w, h) = if widget.contains("button") && (part == 2 || part == 3) {
        (13, 13)
    } else if widget.contains("scrollbar") {
        (17, 17)
    } else if widget.contains("treeview") {
        (9, 9)
    } else if widget.contains("menu") {
        (16, 16)
    } else if widget.contains("trackbar") {
        (11, 21)
    } else {
        (16, 16)
    };
    let dim = thread
        .object("java/awt/Dimension", "II", &[Value::Int(w), Value::Int(h)])
        .await?;
    Ok(Some(dim))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.getPoint(JIII)Ljava/awt/Point;", Any)]
pub async fn get_point<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _prop = parameters.pop_int()?;
    let _state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    let pt = thread
        .object("java/awt/Point", "II", &[Value::Int(0), Value::Int(0)])
        .await?;
    Ok(Some(pt))
}

#[intrinsic_method(
    "sun/awt/windows/ThemeReader.getPosition(JIII)Ljava/awt/Dimension;",
    Any
)]
pub async fn get_position<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _prop = parameters.pop_int()?;
    let _state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    let dim = thread
        .object("java/awt/Dimension", "II", &[Value::Int(0), Value::Int(0)])
        .await?;
    Ok(Some(dim))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.getSysBoolean(JI)Z", Any)]
pub fn get_sys_boolean<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    // TMT_FLATMENUS = 1001
    Ok(Some(Value::from(prop == 1001)))
}

#[intrinsic_method(
    "sun/awt/windows/ThemeReader.getThemeBackgroundContentMargins(JIIII)Ljava/awt/Insets;",
    Any
)]
pub async fn get_theme_background_content_margins<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _bounding_height = parameters.pop_int()?;
    let _bounding_width = parameters.pop_int()?;
    let _state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _h_theme = parameters.pop_long()?;
    let insets = thread
        .object(
            "java/awt/Insets",
            "IIII",
            &[Value::Int(2), Value::Int(3), Value::Int(2), Value::Int(3)],
        )
        .await?;
    Ok(Some(insets))
}

#[intrinsic_method(
    "sun/awt/windows/ThemeReader.getThemeMargins(JIII)Ljava/awt/Insets;",
    Any
)]
pub async fn get_theme_margins<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _property = parameters.pop_int()?;
    let _state = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    let insets = thread
        .object(
            "java/awt/Insets",
            "IIII",
            &[Value::Int(2), Value::Int(3), Value::Int(2), Value::Int(3)],
        )
        .await?;
    Ok(Some(insets))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.getThemeTransitionDuration(JIIII)J", Any)]
pub fn get_theme_transition_duration<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _prop_id = parameters.pop_int()?;
    let _state_to = parameters.pop_int()?;
    let _state_from = parameters.pop_int()?;
    let _part = parameters.pop_int()?;
    let _theme = parameters.pop_long()?;
    Ok(Some(Value::Long(0)))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.initThemes()Z", Any)]
pub fn init_themes<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/awt/windows/ThemeReader.isGetThemeTransitionDurationDefined()Z",
    LessThanOrEqual(JAVA_11)
)]
pub fn is_get_theme_transition_duration_defined<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/windows/ThemeReader.isThemePartDefined(JII)Z", Any)]
pub fn is_theme_part_defined<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _state = parameters.pop_int()?;
    let part = parameters.pop_int()?;
    let theme = parameters.pop_long()?;
    Ok(Some(Value::from(theme != 0 && part > 0)))
}

#[intrinsic_method(
    "sun/awt/windows/ThemeReader.openTheme(Ljava/lang/String;)J",
    Equal(JAVA_8)
)]
pub fn open_theme<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let widget = parameters.pop()?;
    open_theme_impl(&thread, &widget, 96)
}

#[intrinsic_method(
    "sun/awt/windows/ThemeReader.openTheme(Ljava/lang/String;I)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn open_theme_windows_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dpi = parameters.pop_int()?;
    let widget = parameters.pop()?;
    open_theme_impl(&thread, &widget, dpi)
}

#[intrinsic_method("sun/awt/windows/ThemeReader.paintBackground([IJIIIIIII)V", Any)]
pub fn paint_background<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let stride = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let _rect_bottom = parameters.pop_int()?;
    let _rect_right = parameters.pop_int()?;
    let state = parameters.pop_int()?;
    let part = parameters.pop_int()?;
    let theme = parameters.pop_long()?;
    let array = parameters.pop()?;

    if array.is_null() || w <= 0 || h <= 0 || stride == 0 {
        return Ok(None);
    }
    let widget = theme_widget_name(&thread, theme);
    let mut buf = array.as_int_vec_mut()?;

    let (fill, border) = if widget.contains("edit") {
        (0xFF_FF_FF_FF, 0xFF_7A_7A_7A)
    } else if widget.contains("progress") && (part == 3 || part == 4 || part == 5 || part == 6) {
        (0xFF_06_B0_25, 0xFF_06_B0_25)
    } else if widget.contains("progress") {
        (0xFF_E6_E6_E6, 0xFF_BC_BC_BC)
    } else if widget.contains("button") {
        match state {
            2 | 6 | 10 => (0xFF_E5_F1_FB, 0xFF_00_78_D7), // hot
            3 | 7 | 11 => (0xFF_CC_E4_F7, 0xFF_00_54_99), // pressed
            4 | 8 | 12 => (0xFF_CC_CC_CC, 0xFF_BF_BF_BF), // disabled
            _ => (0xFF_E1_E1_E1, 0xFF_AD_AD_AD),
        }
    } else if widget.contains("tab") {
        if state == 3 {
            (0xFF_FF_FF_FF, 0xFF_AD_AD_AD)
        } else {
            (0xFF_F0_F0_F0, 0xFF_BC_BC_BC)
        }
    } else if widget.contains("scrollbar") {
        (0xFF_E8_E8_E8, 0xFF_C0_C0_C0)
    } else if widget.contains("tooltip") {
        (0xFF_FF_FF_E1, 0xFF_76_76_76)
    } else {
        (0xFF_F0_F0_F0, 0xFF_AD_AD_AD)
    };

    fill_buf_rect(&mut buf, stride, 0, 0, w, h, fill);
    draw_buf_border(&mut buf, stride, w, h, border);

    // Draw checkmark or radio dot for BP_RADIOBUTTON (2) / BP_CHECKBOX (3) in checked states (5..=8)
    if widget.contains("button") && (part == 2 || part == 3) {
        fill_buf_rect(
            &mut buf,
            stride,
            1,
            1,
            (w - 2).max(0),
            (h - 2).max(0),
            0xFF_FF_FF_FF,
        );
        draw_buf_border(&mut buf, stride, w, h, 0xFF_33_33_33);
        if (5..=8).contains(&state) {
            fill_buf_rect(
                &mut buf,
                stride,
                3,
                3,
                (w - 6).max(1),
                (h - 6).max(1),
                0xFF_00_78_D7,
            );
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/ThemeReader.setWindowTheme(Ljava/lang/String;)V", Any)]
pub fn set_window_theme<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _sub_app_name = parameters.pop_reference()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_themereader_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            init_themes(thread.clone(), Parameters::default())?,
            Some(Value::from(true))
        );
        assert_eq!(
            is_get_theme_transition_duration_defined(thread.clone(), Parameters::default())?,
            Some(Value::from(true))
        );
        let btn_str = "button".to_object(&thread).await?;
        let handle = open_theme(thread.clone(), Parameters::new(vec![btn_str.clone()]))?
            .expect("handle")
            .as_i64()?;
        assert!(handle > 0);
        let handle11 = open_theme_windows_ge_v11(
            thread.clone(),
            Parameters::new(vec![btn_str, Value::Int(96)]),
        )?
        .expect("handle11")
        .as_i64()?;
        assert!(handle11 > 0);
        assert_eq!(
            is_theme_part_defined(
                thread.clone(),
                Parameters::new(vec![Value::Long(handle), Value::Int(1), Value::Int(1)]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            get_boolean(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(1),
                ]),
            )?,
            Some(Value::from(false))
        );
        assert!(
            get_color(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(3803),
                ]),
            )
            .await?
            .is_some()
        );
        assert_eq!(
            get_enum(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(1),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            get_int(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(2403),
                ]),
            )?,
            Some(Value::Int(1))
        );
        assert!(
            get_part_size(
                thread.clone(),
                Parameters::new(vec![Value::Long(handle), Value::Int(3), Value::Int(1)]),
            )
            .await?
            .is_some()
        );
        assert!(
            get_point(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(1),
                ]),
            )
            .await?
            .is_some()
        );
        assert!(
            get_position(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(1),
                ]),
            )
            .await?
            .is_some()
        );
        assert_eq!(
            get_sys_boolean(
                thread.clone(),
                Parameters::new(vec![Value::Long(handle), Value::Int(1001)]),
            )?,
            Some(Value::from(true))
        );
        assert!(
            get_theme_background_content_margins(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(100),
                    Value::Int(30),
                ]),
            )
            .await?
            .is_some()
        );
        assert!(
            get_theme_margins(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(1),
                ]),
            )
            .await?
            .is_some()
        );
        assert_eq!(
            get_theme_transition_duration(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(2),
                    Value::Int(1),
                ]),
            )?,
            Some(Value::Long(0))
        );
        assert_eq!(
            paint_background(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(handle),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(10),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_window_theme(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            close_theme(thread, Parameters::new(vec![Value::Long(handle)]))?,
            None
        );
        Ok(())
    }
}
