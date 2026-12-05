use ristretto_classfile::VersionSpecification::Between;
use ristretto_classfile::{JAVA_11, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{IllegalArgumentException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread};
use std::mem::MaybeUninit;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
use windows_sys::Win32::System::Console::{
    CHAR_INFO, CHAR_INFO_0, CONSOLE_SCREEN_BUFFER_INFO, COORD, FOCUS_EVENT,
    FillConsoleOutputAttribute, FillConsoleOutputCharacterW, GetConsoleMode,
    GetConsoleScreenBufferInfo, GetStdHandle, INPUT_RECORD, KEY_EVENT, MENU_EVENT, MOUSE_EVENT,
    ReadConsoleInputW, SMALL_RECT, ScrollConsoleScreenBufferW, SetConsoleCursorPosition,
    SetConsoleMode, SetConsoleTextAttribute, SetConsoleTitleW, WINDOW_BUFFER_SIZE_EVENT,
    WriteConsoleW,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

const WIN_PKG: &str = "jdk.internal.org.jline.terminal.impl.jna.win";

#[expect(unsafe_code)]
fn last_win32_error() -> i64 {
    // SAFETY: `GetLastError` takes no parameters and returns the calling thread's error code.
    let error = unsafe { GetLastError() };
    i64::from(error)
}

async fn throw_last_error<T: Thread + 'static>(
    thread: &Arc<T>,
    error_code: i64,
) -> ristretto_types::Error {
    match thread
        .object(
            "jdk.internal.org.jline.terminal.impl.jna.LastErrorException",
            "J",
            &[Value::Long(error_code)],
        )
        .await
    {
        Ok(exception) => ristretto_types::Error::Throwable(exception),
        Err(error) => error,
    }
}

fn pointer_to_handle(value: &Value) -> Result<HANDLE> {
    if value.is_null() {
        return Ok(std::ptr::null_mut());
    }
    let raw = value.as_object_ref()?.value("value")?.as_i64()?;
    #[expect(clippy::cast_possible_truncation)]
    Ok((raw as isize) as HANDLE)
}

fn read_coord(value: &Value) -> Result<COORD> {
    if value.is_null() {
        return Err(NullPointerException(Some("COORD is null".to_string())).into());
    }
    let object = value.as_object_ref()?;
    Ok(COORD {
        X: object.value("X")?.as_i16()?,
        Y: object.value("Y")?.as_i16()?,
    })
}

async fn new_coord<T: Thread + 'static>(thread: &Arc<T>, coord: COORD) -> Result<Value> {
    thread
        .object(
            &format!("{WIN_PKG}.Kernel32$COORD"),
            "SS",
            &[Value::from(coord.X), Value::from(coord.Y)],
        )
        .await
}

fn read_small_rect(value: &Value) -> Result<SMALL_RECT> {
    if value.is_null() {
        return Err(NullPointerException(Some("SMALL_RECT is null".to_string())).into());
    }
    let object = value.as_object_ref()?;
    Ok(SMALL_RECT {
        Left: object.value("Left")?.as_i16()?,
        Top: object.value("Top")?.as_i16()?,
        Right: object.value("Right")?.as_i16()?,
        Bottom: object.value("Bottom")?.as_i16()?,
    })
}

async fn new_small_rect<T: Thread + 'static>(thread: &Arc<T>, rect: SMALL_RECT) -> Result<Value> {
    // Kernel32$SMALL_RECT(short Top, short Left, short Bottom, short Right)
    thread
        .object(
            &format!("{WIN_PKG}.Kernel32$SMALL_RECT"),
            "SSSS",
            &[
                Value::from(rect.Top),
                Value::from(rect.Left),
                Value::from(rect.Bottom),
                Value::from(rect.Right),
            ],
        )
        .await
}

fn write_int_by_reference(target: &Value, val: i32) -> Result<()> {
    if target.is_null() {
        return Ok(());
    }
    let mut object = target.as_object_mut()?;
    object.set_value("value", Value::Int(val))?;
    Ok(())
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.FillConsoleOutputAttribute(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;SILjdk/internal/org/jline/terminal/impl/jna/win/Kernel32$COORD;Ljdk/internal/org/jline/terminal/impl/jna/win/IntByReference;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn fill_console_output_attribute<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_lp_number_of_attrs_written = parameters.pop()?;
    let in_dw_write_coord = parameters.pop()?;
    let in_n_length = parameters.pop_int()?;
    let in_w_attribute = parameters.pop_int()?;
    let in_h_console_output = parameters.pop()?;

    let handle = pointer_to_handle(&in_h_console_output)?;
    let coord = read_coord(&in_dw_write_coord)?;
    let mut written: u32 = 0;

    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (attribute, length) = (in_w_attribute as u16, in_n_length as u32);
    #[expect(unsafe_code)]
    // SAFETY: `handle`, `coord`, and `&raw mut written` are valid Win32 API arguments.
    let rc =
        unsafe { FillConsoleOutputAttribute(handle, attribute, length, coord, &raw mut written) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    #[expect(clippy::cast_possible_wrap)]
    write_int_by_reference(&out_lp_number_of_attrs_written, written as i32)?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.FillConsoleOutputCharacter(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;CILjdk/internal/org/jline/terminal/impl/jna/win/Kernel32$COORD;Ljdk/internal/org/jline/terminal/impl/jna/win/IntByReference;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn fill_console_output_character<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_lp_number_of_chars_written = parameters.pop()?;
    let in_dw_write_coord = parameters.pop()?;
    let in_n_length = parameters.pop_int()?;
    let in_c_character = parameters.pop_int()?;
    let in_h_console_output = parameters.pop()?;

    let handle = pointer_to_handle(&in_h_console_output)?;
    let coord = read_coord(&in_dw_write_coord)?;
    let mut written: u32 = 0;

    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (character, length) = (in_c_character as u16, in_n_length as u32);
    #[expect(unsafe_code)]
    // SAFETY: `handle`, `coord`, and `&raw mut written` are valid Win32 API arguments.
    let rc =
        unsafe { FillConsoleOutputCharacterW(handle, character, length, coord, &raw mut written) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    #[expect(clippy::cast_possible_wrap)]
    write_int_by_reference(&out_lp_number_of_chars_written, written as i32)?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.GetConsoleMode(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;Ljdk/internal/org/jline/terminal/impl/jna/win/IntByReference;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn get_console_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_lp_mode = parameters.pop()?;
    let in_h_console_output = parameters.pop()?;

    if out_lp_mode.is_null() {
        return Err(NullPointerException(Some("out_lpMode is null".to_string())).into());
    }
    let handle = pointer_to_handle(&in_h_console_output)?;
    let mut mode: u32 = 0;
    #[expect(unsafe_code)]
    // SAFETY: `mode` is a valid writable `u32` output pointer for `GetConsoleMode`.
    let rc = unsafe { GetConsoleMode(handle, &raw mut mode) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    #[expect(clippy::cast_possible_wrap)]
    write_int_by_reference(&out_lp_mode, mode as i32)?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.GetConsoleScreenBufferInfo(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;Ljdk/internal/org/jline/terminal/impl/jna/win/Kernel32$CONSOLE_SCREEN_BUFFER_INFO;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn get_console_screen_buffer_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_info = parameters.pop()?;
    let in_h_console_output = parameters.pop()?;

    if out_info.is_null() {
        return Err(NullPointerException(Some(
            "out_lpConsoleScreenBufferInfo is null".to_string(),
        ))
        .into());
    }
    let handle = pointer_to_handle(&in_h_console_output)?;
    let mut info = MaybeUninit::<CONSOLE_SCREEN_BUFFER_INFO>::zeroed();
    #[expect(unsafe_code)]
    // SAFETY: `info` points to valid writable `CONSOLE_SCREEN_BUFFER_INFO` storage.
    let rc = unsafe { GetConsoleScreenBufferInfo(handle, info.as_mut_ptr()) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    #[expect(unsafe_code)]
    // SAFETY: `GetConsoleScreenBufferInfo` succeeded and initialized `info`.
    let info = unsafe { info.assume_init() };

    let dw_size = new_coord(&thread, info.dwSize).await?;
    let dw_cursor_position = new_coord(&thread, info.dwCursorPosition).await?;
    let sr_window = new_small_rect(&thread, info.srWindow).await?;
    let dw_maximum_window_size = new_coord(&thread, info.dwMaximumWindowSize).await?;
    #[expect(clippy::cast_possible_wrap)]
    let attributes = info.wAttributes as i16;

    let mut object = out_info.as_object_mut()?;
    object.set_value("dwSize", dw_size)?;
    object.set_value("dwCursorPosition", dw_cursor_position)?;
    object.set_value("wAttributes", Value::from(attributes))?;
    object.set_value("srWindow", sr_window)?;
    object.set_value("dwMaximumWindowSize", dw_maximum_window_size)?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.GetStdHandle(I)Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;",
    Between(JAVA_11, JAVA_21)
)]
pub async fn get_std_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let n_std_handle = parameters.pop_int()?;
    #[expect(clippy::cast_sign_loss)]
    let std_handle = n_std_handle as u32;
    #[expect(unsafe_code)]
    // SAFETY: `GetStdHandle` accepts any standard handle identifier integer.
    let handle = unsafe { GetStdHandle(std_handle) };
    let pointer = thread
        .object(
            &format!("{WIN_PKG}.Pointer"),
            "J",
            &[Value::Long(handle as isize as i64)],
        )
        .await?;
    Ok(Some(pointer))
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.ReadConsoleInput(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;[Ljdk/internal/org/jline/terminal/impl/jna/win/Kernel32$INPUT_RECORD;ILjdk/internal/org/jline/terminal/impl/jna/win/IntByReference;)V",
    Between(JAVA_11, JAVA_21)
)]
#[expect(clippy::too_many_lines)]
pub async fn read_console_input<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_lp_number_of_events_read = parameters.pop()?;
    let in_n_length = parameters.pop_int()?;
    let out_lp_buffer = parameters.pop()?;
    let in_h_console_output = parameters.pop()?;

    if out_lp_buffer.is_null() {
        return Err(NullPointerException(Some("out_lpBuffer is null".to_string())).into());
    }
    let Ok(requested) = usize::try_from(in_n_length) else {
        return Err(IllegalArgumentException(format!("Negative length: {in_n_length}")).into());
    };
    let handle = pointer_to_handle(&in_h_console_output)?;

    let array_len = {
        let (_class, elements) = out_lp_buffer.as_class_vec_ref()?;
        elements.len()
    };
    let effective_len = requested.min(array_len);
    let mut records = vec![INPUT_RECORD::default(); effective_len];
    let mut events_read: u32 = 0;

    #[expect(clippy::cast_possible_truncation)]
    let native_len = effective_len as u32;
    #[expect(unsafe_code)]
    // SAFETY: `records` provides `effective_len` writable `INPUT_RECORD` entries.
    let rc = unsafe {
        ReadConsoleInputW(
            handle,
            records.as_mut_ptr(),
            native_len,
            &raw mut events_read,
        )
    };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }

    let count = usize::try_from(events_read).unwrap_or(0).min(effective_len);
    let mut java_records = Vec::with_capacity(count);
    for record in records.iter().take(count) {
        let input_record = thread
            .object(
                &format!("{WIN_PKG}.Kernel32$INPUT_RECORD"),
                "",
                &[] as &[Value],
            )
            .await?;
        let event_union = thread
            .object(
                &format!("{WIN_PKG}.Kernel32$INPUT_RECORD$EventUnion"),
                "",
                &[] as &[Value],
            )
            .await?;

        match u32::from(record.EventType) {
            KEY_EVENT => {
                #[expect(unsafe_code)]
                // SAFETY: `record.EventType == KEY_EVENT`, so `Event.KeyEvent` is active.
                let key = unsafe { record.Event.KeyEvent };
                #[expect(unsafe_code)]
                // SAFETY: `ReadConsoleInputW` populates `uChar.UnicodeChar`.
                let unicode_char = unsafe { key.uChar.UnicodeChar };
                let union_char = thread
                    .object(
                        &format!("{WIN_PKG}.Kernel32$UnionChar"),
                        "C",
                        &[Value::from(unicode_char)],
                    )
                    .await?;
                let key_event = thread
                    .object(
                        &format!("{WIN_PKG}.Kernel32$KEY_EVENT_RECORD"),
                        "",
                        &[] as &[Value],
                    )
                    .await?;
                #[expect(clippy::cast_possible_wrap)]
                {
                    let mut obj = key_event.as_object_mut()?;
                    obj.set_value("bKeyDown", Value::from(key.bKeyDown != 0))?;
                    obj.set_value("wRepeatCount", Value::from(key.wRepeatCount as i16))?;
                    obj.set_value("wVirtualKeyCode", Value::from(key.wVirtualKeyCode as i16))?;
                    obj.set_value("wVirtualScanCode", Value::from(key.wVirtualScanCode as i16))?;
                    obj.set_value("uChar", union_char)?;
                    obj.set_value(
                        "dwControlKeyState",
                        Value::Int(key.dwControlKeyState as i32),
                    )?;
                }
                event_union
                    .as_object_mut()?
                    .set_value("KeyEvent", key_event)?;
            }
            MOUSE_EVENT => {
                #[expect(unsafe_code)]
                // SAFETY: `record.EventType == MOUSE_EVENT`, so `Event.MouseEvent` is active.
                let mouse = unsafe { record.Event.MouseEvent };
                let pos = new_coord(&thread, mouse.dwMousePosition).await?;
                let mouse_event = thread
                    .object(
                        &format!("{WIN_PKG}.Kernel32$MOUSE_EVENT_RECORD"),
                        "",
                        &[] as &[Value],
                    )
                    .await?;
                #[expect(clippy::cast_possible_wrap)]
                {
                    let mut obj = mouse_event.as_object_mut()?;
                    obj.set_value("dwMousePosition", pos)?;
                    obj.set_value("dwButtonState", Value::Int(mouse.dwButtonState as i32))?;
                    obj.set_value(
                        "dwControlKeyState",
                        Value::Int(mouse.dwControlKeyState as i32),
                    )?;
                    obj.set_value("dwEventFlags", Value::Int(mouse.dwEventFlags as i32))?;
                }
                event_union
                    .as_object_mut()?
                    .set_value("MouseEvent", mouse_event)?;
            }
            WINDOW_BUFFER_SIZE_EVENT => {
                #[expect(unsafe_code)]
                // SAFETY: `record.EventType == WINDOW_BUFFER_SIZE_EVENT`.
                let size_event_raw = unsafe { record.Event.WindowBufferSizeEvent };
                let size = new_coord(&thread, size_event_raw.dwSize).await?;
                let size_event = thread
                    .object(
                        &format!("{WIN_PKG}.Kernel32$WINDOW_BUFFER_SIZE_RECORD"),
                        "",
                        &[] as &[Value],
                    )
                    .await?;
                size_event.as_object_mut()?.set_value("dwSize", size)?;
                event_union
                    .as_object_mut()?
                    .set_value("WindowBufferSizeEvent", size_event)?;
            }
            MENU_EVENT => {
                #[expect(unsafe_code)]
                // SAFETY: `record.EventType == MENU_EVENT`.
                let menu = unsafe { record.Event.MenuEvent };
                let menu_event = thread
                    .object(
                        &format!("{WIN_PKG}.Kernel32$MENU_EVENT_RECORD"),
                        "",
                        &[] as &[Value],
                    )
                    .await?;
                #[expect(clippy::cast_possible_wrap)]
                menu_event
                    .as_object_mut()?
                    .set_value("dwCommandId", Value::Int(menu.dwCommandId as i32))?;
                event_union
                    .as_object_mut()?
                    .set_value("MenuEvent", menu_event)?;
            }
            FOCUS_EVENT => {
                #[expect(unsafe_code)]
                // SAFETY: `record.EventType == FOCUS_EVENT`.
                let focus = unsafe { record.Event.FocusEvent };
                let focus_event = thread
                    .object(
                        &format!("{WIN_PKG}.Kernel32$FOCUS_EVENT_RECORD"),
                        "",
                        &[] as &[Value],
                    )
                    .await?;
                focus_event
                    .as_object_mut()?
                    .set_value("bSetFocus", Value::from(focus.bSetFocus != 0))?;
                event_union
                    .as_object_mut()?
                    .set_value("FocusEvent", focus_event)?;
            }
            _ => {}
        }

        #[expect(clippy::cast_possible_wrap)]
        {
            let mut rec_obj = input_record.as_object_mut()?;
            rec_obj.set_value("EventType", Value::from(record.EventType as i16))?;
            rec_obj.set_value("Event", event_union)?;
        }
        java_records.push(input_record);
    }

    {
        let (_class, mut elements) = out_lp_buffer.as_class_vec_mut()?;
        for (dst, src) in elements.iter_mut().zip(java_records) {
            *dst = src;
        }
    }

    #[expect(clippy::cast_possible_wrap)]
    write_int_by_reference(&out_lp_number_of_events_read, events_read as i32)?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.ScrollConsoleScreenBuffer(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;Ljdk/internal/org/jline/terminal/impl/jna/win/Kernel32$SMALL_RECT;Ljdk/internal/org/jline/terminal/impl/jna/win/Kernel32$SMALL_RECT;Ljdk/internal/org/jline/terminal/impl/jna/win/Kernel32$COORD;Ljdk/internal/org/jline/terminal/impl/jna/win/Kernel32$CHAR_INFO;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn scroll_console_screen_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_lp_fill = parameters.pop()?;
    let in_dw_destination_origin = parameters.pop()?;
    let in_lp_clip_rectangle = parameters.pop()?;
    let in_lp_scroll_rectangle = parameters.pop()?;
    let in_h_console_output = parameters.pop()?;

    if in_lp_fill.is_null() {
        return Err(NullPointerException(Some("in_lpFill is null".to_string())).into());
    }

    let handle = pointer_to_handle(&in_h_console_output)?;
    let scroll_rect = read_small_rect(&in_lp_scroll_rectangle)?;
    let clip_rect = if in_lp_clip_rectangle.is_null() {
        None
    } else {
        Some(read_small_rect(&in_lp_clip_rectangle)?)
    };
    let origin = read_coord(&in_dw_destination_origin)?;

    let (unicode_char, attributes) = {
        let fill_obj = in_lp_fill.as_object_ref()?;
        let attributes = fill_obj.value("Attributes")?.as_i16()?;
        let u_char_val = fill_obj.value("uChar")?;
        let unicode_char = if u_char_val.is_null() {
            0u16
        } else {
            u_char_val.as_object_ref()?.value("UnicodeChar")?.as_u16()?
        };
        (unicode_char, attributes)
    };
    #[expect(clippy::cast_sign_loss)]
    let fill = CHAR_INFO {
        Char: CHAR_INFO_0 {
            UnicodeChar: unicode_char,
        },
        Attributes: attributes as u16,
    };

    let clip_ptr = clip_rect
        .as_ref()
        .map_or(std::ptr::null(), |rect| &raw const *rect);
    #[expect(unsafe_code)]
    // SAFETY: All rectangle, origin, and fill pointers refer to valid stack-allocated structs
    // (or null for the optional clip rectangle).
    let rc = unsafe {
        ScrollConsoleScreenBufferW(
            handle,
            &raw const scroll_rect,
            clip_ptr,
            origin,
            &raw const fill,
        )
    };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.SetConsoleCursorPosition(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;Ljdk/internal/org/jline/terminal/impl/jna/win/Kernel32$COORD;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn set_console_cursor_position<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_dw_cursor_position = parameters.pop()?;
    let in_h_console_output = parameters.pop()?;

    let handle = pointer_to_handle(&in_h_console_output)?;
    let coord = read_coord(&in_dw_cursor_position)?;
    #[expect(unsafe_code)]
    // SAFETY: `handle` and `coord` are valid Win32 API arguments.
    let rc = unsafe { SetConsoleCursorPosition(handle, coord) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.SetConsoleMode(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;I)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn set_console_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_dw_mode = parameters.pop_int()?;
    let in_h_console_output = parameters.pop()?;

    let handle = pointer_to_handle(&in_h_console_output)?;
    #[expect(clippy::cast_sign_loss)]
    let mode = in_dw_mode as u32;
    #[expect(unsafe_code)]
    // SAFETY: `handle` and `mode` are valid arguments to `SetConsoleMode`.
    let rc = unsafe { SetConsoleMode(handle, mode) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.SetConsoleTextAttribute(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;S)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn set_console_text_attribute<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_w_attributes = parameters.pop_int()?;
    let in_h_console_output = parameters.pop()?;

    let handle = pointer_to_handle(&in_h_console_output)?;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let attributes = in_w_attributes as u16;
    #[expect(unsafe_code)]
    // SAFETY: `handle` and `attributes` are valid arguments to `SetConsoleTextAttribute`.
    let rc = unsafe { SetConsoleTextAttribute(handle, attributes) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.SetConsoleTitle(Ljava/lang/String;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn set_console_title<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_lp_console_title = parameters.pop()?;
    if in_lp_console_title.is_null() {
        return Err(NullPointerException(Some("in_lpConsoleTitle is null".to_string())).into());
    }
    let title = in_lp_console_title.as_string()?;
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    #[expect(unsafe_code)]
    // SAFETY: `wide` is a null-terminated UTF-16 buffer valid for the duration of the call.
    let rc = unsafe { SetConsoleTitleW(wide.as_ptr()) };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.WaitForSingleObject(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;I)I",
    Between(JAVA_11, JAVA_21)
)]
pub fn wait_for_single_object<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_dw_milliseconds = parameters.pop_int()?;
    let in_h_handle = parameters.pop()?;

    let handle = pointer_to_handle(&in_h_handle)?;
    #[expect(clippy::cast_sign_loss)]
    let timeout = in_dw_milliseconds as u32;
    #[expect(unsafe_code)]
    // SAFETY: `WaitForSingleObject` safely validates the handle and timeout.
    let status = unsafe { WaitForSingleObject(handle, timeout) };
    #[expect(clippy::cast_possible_wrap)]
    Ok(Some(Value::Int(status as i32)))
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.WriteConsoleW(Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;[CILjdk/internal/org/jline/terminal/impl/jna/win/IntByReference;Ljdk/internal/org/jline/terminal/impl/jna/win/Pointer;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn write_console_w<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _reserved = parameters.pop()?;
    let out_lp_number_of_chars_written = parameters.pop()?;
    let in_n_number_of_chars_to_write = parameters.pop_int()?;
    let in_lp_buffer = parameters.pop()?;
    let in_h_console_output = parameters.pop()?;

    if in_lp_buffer.is_null() {
        return Err(NullPointerException(Some("in_lpBuffer is null".to_string())).into());
    }
    let Ok(requested) = usize::try_from(in_n_number_of_chars_to_write) else {
        return Err(IllegalArgumentException(format!(
            "Negative character count: {in_n_number_of_chars_to_write}"
        ))
        .into());
    };
    let handle = pointer_to_handle(&in_h_console_output)?;
    let chars: Vec<u16> = {
        let buffer = in_lp_buffer.as_char_vec_ref()?;
        let count = requested.min(buffer.len());
        buffer.iter().take(count).copied().collect()
    };
    let mut written: u32 = 0;

    #[expect(clippy::cast_possible_truncation)]
    let count = chars.len() as u32;
    #[expect(unsafe_code)]
    // SAFETY: `chars` holds `count` readable `u16` units and `written` is writable.
    let rc = unsafe {
        WriteConsoleW(
            handle,
            chars.as_ptr(),
            count,
            &raw mut written,
            std::ptr::null(),
        )
    };
    if rc == 0 {
        return Err(throw_last_error(&thread, last_win32_error()).await);
    }
    #[expect(clippy::cast_possible_wrap)]
    write_int_by_reference(&out_lp_number_of_chars_written, written as i32)?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/win/Kernel32Impl.initIDs()V",
    Between(JAVA_11, JAVA_21)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_std_handle() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        // STD_OUTPUT_HANDLE = -11
        let pointer = get_std_handle(thread, Parameters::new(vec![Value::Int(-11)]))
            .await?
            .expect("pointer");
        let _raw = pointer.as_object_ref()?.value("value")?.as_i64()?;
        Ok(())
    }

    #[tokio::test]
    async fn test_get_console_mode_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let pointer = thread
            .object(&format!("{WIN_PKG}.Pointer"), "J", &[Value::Long(-1)])
            .await?;
        let mode_ref = thread
            .object(&format!("{WIN_PKG}.IntByReference"), "", &[] as &[Value])
            .await?;
        let result = get_console_mode(thread, Parameters::new(vec![pointer, mode_ref])).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_console_mode_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let pointer = thread
            .object(&format!("{WIN_PKG}.Pointer"), "J", &[Value::Long(-1)])
            .await?;
        let result = set_console_mode(thread, Parameters::new(vec![pointer, Value::Int(0)])).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_console_screen_buffer_info_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let pointer = thread
            .object(&format!("{WIN_PKG}.Pointer"), "J", &[Value::Long(-1)])
            .await?;
        let info = thread
            .object(
                &format!("{WIN_PKG}.Kernel32$CONSOLE_SCREEN_BUFFER_INFO"),
                "",
                &[] as &[Value],
            )
            .await?;
        let result =
            get_console_screen_buffer_info(thread, Parameters::new(vec![pointer, info])).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_wait_for_single_object_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        // Use NULL (0) rather than -1, which is the GetCurrentProcess() pseudo-handle on Windows.
        let pointer = thread
            .object(&format!("{WIN_PKG}.Pointer"), "J", &[Value::Long(0)])
            .await?;
        let status = wait_for_single_object(thread, Parameters::new(vec![pointer, Value::Int(0)]))?
            .expect("status")
            .as_i32()?;
        // WAIT_FAILED = 0xFFFF_FFFF (-1)
        assert_eq!(-1, status);
        Ok(())
    }
}
