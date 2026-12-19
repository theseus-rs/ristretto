use crate::apple::laf::jrsuiconstants::JRSUI_KEY_PTR_BASE;
use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{JrsuiControlState, MacOsAwtState};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// `JRSUIControl` return codes.
const SUCCESS: i32 = 0;

/// `JRSUIConstants$Key` constants.
const KEY_VALUE: i32 = 20;
const KEY_THUMB_PROPORTION: i32 = 24;
const KEY_THUMB_START: i32 = 25;

/// `JRSUIConstants$State` values (`(props >> 3) & 0xF`).
const STATE_DISABLED: u8 = 3;
const STATE_PRESSED: u8 = 4;
const STATE_PULSED: u8 = 5;

/// `JRSUIConstants$Orientation` values (`(props >> 11) & 0x3`).
const ORIENT_HORIZONTAL: u8 = 1;

/// `JRSUIConstants$Hit` / `ScrollBarHit` values.
const HIT_NONE: i32 = 0;
const HIT_GENERIC: i32 = 1;
const HIT_THUMB: i32 = 2;
const HIT_TRACK_MIN: i32 = 3;
const HIT_TRACK_MAX: i32 = 4;

/// `JRSUIConstants$ScrollBarPart` values.
const PART_THUMB: i32 = 2;
const PART_TRACK_MIN: i32 = 7;
const PART_TRACK_MAX: i32 = 8;

/// `JRSUIConstants$Widget` values (`(props >> 43) & 0x7F`).
const W_BACKGROUND: u8 = 1;
const W_BUTTON_CHECK_BOX: u8 = 5;
const W_BUTTON_COMBO_BOX: u8 = 6;
const W_BUTTON_COMBO_BOX_INSET: u8 = 7;
const W_BUTTON_DISCLOSURE: u8 = 8;
const W_BUTTON_POP_DOWN: u8 = 11;
const W_BUTTON_POP_DOWN_SQUARE: u8 = 13;
const W_BUTTON_POP_UP: u8 = 14;
const W_BUTTON_POP_UP_SQUARE: u8 = 16;
const W_BUTTON_RADIO: u8 = 23;
const W_DISCLOSURE_TRIANGLE: u8 = 37;
const W_DIVIDER_GRABBER: u8 = 38;
const W_DIVIDER_SPLITTER: u8 = 40;
const W_FRAME_GROUP_BOX: u8 = 42;
const W_FRAME_WELL: u8 = 48;
const W_GRADIENT: u8 = 51;
const W_MENU: u8 = 52;
const W_MENU_TITLE: u8 = 55;
const W_PROGRESS_BAR: u8 = 56;
const W_PROGRESS_INDETERMINATE: u8 = 57;
const W_SCROLL_BAR: u8 = 60;
const W_SLIDER: u8 = 62;
const W_SLIDER_THUMB: u8 = 63;
const W_TAB: u8 = 65;
const W_WINDOW_FRAME: u8 = 71;

fn decode_widget(props: i64) -> u8 {
    u8::try_from((props >> 43) & 0x7F).unwrap_or(0)
}

fn decode_state(props: i64) -> u8 {
    u8::try_from((props >> 3) & 0x0F).unwrap_or(0)
}

fn decode_orientation(props: i64) -> u8 {
    u8::try_from((props >> 11) & 0x03).unwrap_or(0)
}

fn sync_changes_from_buffer<V: VM + ?Sized>(
    vm: &V,
    mac: &MacOsAwtState,
    cf_dictionary_ptr: i64,
    byte_buffer_ptr: i64,
) {
    if cf_dictionary_ptr == 0 || byte_buffer_ptr == 0 {
        return;
    }
    let bytes = vm.native_memory().read_bytes(byte_buffer_ptr, 128);
    if bytes.len() < 8 {
        return;
    }
    let mut controls = mac.jrsui_controls.write();
    let entry = controls.entry(cf_dictionary_ptr).or_default();
    let mut off = 0usize;
    while let Some(key_bytes) = bytes
        .get(off..off.saturating_add(8))
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
    {
        let key_ptr = i64::from_ne_bytes(key_bytes);
        off += 8;
        if key_ptr == 0 {
            break;
        }
        let Some(&type_code) = bytes.get(off) else {
            break;
        };
        off += 1;
        if type_code == 1
            && let Some(val_bytes) = bytes
                .get(off..off.saturating_add(8))
                .and_then(|s| <[u8; 8]>::try_from(s).ok())
        {
            let val = f64::from_ne_bytes(val_bytes);
            off += 8;
            #[expect(clippy::cast_possible_truncation)]
            let key_const = (key_ptr - JRSUI_KEY_PTR_BASE) as i32;
            entry.values.insert(key_const, val);
        } else {
            break;
        }
    }
}

fn lerp_u8(a: u8, b: u8, num: i32, den: i32) -> u8 {
    if den <= 0 {
        return a;
    }
    let t = num.clamp(0, den);
    let v = (i32::from(a) * (den - t) + i32::from(b) * t) / den;
    u8::try_from(v.clamp(0, 255)).unwrap_or(0)
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> i32 {
    ((u32::from(a) << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)).cast_signed()
}

fn put_px(buf: &mut [i32], stride: i32, img_h: i32, x: i32, y: i32, color: i32) {
    if x < 0 || y < 0 || x >= stride || y >= img_h {
        return;
    }
    if let (Ok(ux), Ok(uy), Ok(us)) = (
        usize::try_from(x),
        usize::try_from(y),
        usize::try_from(stride),
    ) && let Some(slot) = buf.get_mut(uy * us + ux)
    {
        *slot = color;
    }
}

#[derive(Clone, Copy)]
struct IntRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Clone, Copy)]
struct CanvasInfo {
    width: i32,
    height: i32,
}

#[derive(Clone, Copy)]
struct AquaStyle {
    widget: u8,
    state: u8,
    orientation: u8,
    bool_val: bool,
    focused: bool,
}

impl AquaStyle {
    const fn is_disabled(self) -> bool {
        self.state == STATE_DISABLED
    }

    const fn is_pressed(self) -> bool {
        self.state == STATE_PRESSED
    }

    const fn is_pulsed(self) -> bool {
        self.state == STATE_PULSED
    }
}

const ACCENT_TOP: (u8, u8, u8) = (0x3A, 0x8F, 0xF7);
const ACCENT_BOT: (u8, u8, u8) = (0x0A, 0x66, 0xE6);
const ACCENT_BORDER: (u8, u8, u8) = (0x08, 0x54, 0xC4);

fn fill_rounded_gradient_rect(
    buf: &mut [i32],
    canvas: CanvasInfo,
    rect: IntRect,
    radius: i32,
    top_rgb: (u8, u8, u8),
    bot_rgb: (u8, u8, u8),
    border_rgb: (u8, u8, u8),
) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    let rad = radius.min(rect.w / 2).min(rect.h / 2).max(0);
    let border_col = argb(255, border_rgb.0, border_rgb.1, border_rgb.2);
    for row in 0..rect.h {
        let cr = lerp_u8(top_rgb.0, bot_rgb.0, row, (rect.h - 1).max(1));
        let cg = lerp_u8(top_rgb.1, bot_rgb.1, row, (rect.h - 1).max(1));
        let cb = lerp_u8(top_rgb.2, bot_rgb.2, row, (rect.h - 1).max(1));
        let fill_col = argb(255, cr, cg, cb);
        for col in 0..rect.w {
            let mut inside = true;
            let mut is_border = row == 0 || row == rect.h - 1 || col == 0 || col == rect.w - 1;
            if rad > 0 {
                let dx = if col < rad {
                    rad - col
                } else if col >= rect.w - rad {
                    col - (rect.w - 1 - rad)
                } else {
                    0
                };
                let dy = if row < rad {
                    rad - row
                } else if row >= rect.h - rad {
                    row - (rect.h - 1 - rad)
                } else {
                    0
                };
                if dx > 0 && dy > 0 {
                    let dist2 = dx * dx + dy * dy;
                    if dist2 > rad * rad {
                        inside = false;
                    } else if dist2 >= (rad - 1).max(0) * (rad - 1).max(0) {
                        is_border = true;
                    }
                }
            }
            if inside {
                put_px(
                    buf,
                    canvas.width,
                    canvas.height,
                    rect.x + col,
                    rect.y + row,
                    if is_border { border_col } else { fill_col },
                );
            }
        }
    }
}

fn paint_checkbox(buf: &mut [i32], canvas: CanvasInfo, rect: IntRect, style: AquaStyle) {
    let side = rect.w.min(rect.h).clamp(10, 16);
    let bx = rect.x + (rect.w - side) / 2;
    let by = rect.y + (rect.h - side) / 2;
    let (top, bot, border) = if style.bool_val && !style.is_disabled() {
        (ACCENT_TOP, ACCENT_BOT, ACCENT_BORDER)
    } else if style.is_disabled() {
        ((0xF0, 0xF0, 0xF0), (0xE8, 0xE8, 0xE8), (0xC8, 0xC8, 0xC8))
    } else {
        ((0xFF, 0xFF, 0xFF), (0xF2, 0xF2, 0xF2), (0xA8, 0xA8, 0xA8))
    };
    let box_rect = IntRect {
        x: bx,
        y: by,
        w: side,
        h: side,
    };
    fill_rounded_gradient_rect(buf, canvas, box_rect, 3, top, bot, border);
    if style.bool_val {
        let mark = argb(255, 0xFF, 0xFF, 0xFF);
        for i in 0..3 {
            put_px(
                buf,
                canvas.width,
                canvas.height,
                bx + 3 + i,
                by + side / 2 + i,
                mark,
            );
            put_px(
                buf,
                canvas.width,
                canvas.height,
                bx + 3 + i,
                by + side / 2 + i - 1,
                mark,
            );
        }
        for i in 0..5 {
            put_px(
                buf,
                canvas.width,
                canvas.height,
                bx + 5 + i,
                by + side / 2 + 2 - i,
                mark,
            );
            put_px(
                buf,
                canvas.width,
                canvas.height,
                bx + 5 + i,
                by + side / 2 + 1 - i,
                mark,
            );
        }
    }
}

fn paint_radio(buf: &mut [i32], canvas: CanvasInfo, rect: IntRect, style: AquaStyle) {
    let side = rect.w.min(rect.h).clamp(10, 16);
    let rad = side / 2;
    let cx = rect.x + rect.w / 2;
    let cy = rect.y + rect.h / 2;
    let fill = if style.bool_val && !style.is_disabled() {
        argb(255, 0x1A, 0x73, 0xE8)
    } else {
        argb(255, 0xFF, 0xFF, 0xFF)
    };
    let border = if style.bool_val && !style.is_disabled() {
        argb(255, 0x08, 0x54, 0xC4)
    } else {
        argb(255, 0xA0, 0xA0, 0xA0)
    };
    let dot = argb(255, 0xFF, 0xFF, 0xFF);
    for dy in -rad..=rad {
        for dx in -rad..=rad {
            let d2 = dx * dx + dy * dy;
            if d2 <= rad * rad {
                let col = if d2 >= (rad - 1).max(0) * (rad - 1).max(0) {
                    border
                } else if style.bool_val && d2 <= (rad / 2).max(1) * (rad / 2).max(1) {
                    dot
                } else {
                    fill
                };
                put_px(buf, canvas.width, canvas.height, cx + dx, cy + dy, col);
            }
        }
    }
}

#[expect(clippy::cast_possible_truncation)]
fn paint_scrollbar(
    buf: &mut [i32],
    canvas: CanvasInfo,
    rect: IntRect,
    style: AquaStyle,
    values: &ahash::AHashMap<i32, f64>,
) {
    fill_rounded_gradient_rect(
        buf,
        canvas,
        rect,
        0,
        (0xF5, 0xF5, 0xF5),
        (0xF0, 0xF0, 0xF0),
        (0xDD, 0xDD, 0xDD),
    );
    let prop = values
        .get(&KEY_THUMB_PROPORTION)
        .copied()
        .unwrap_or(0.25)
        .clamp(0.08, 1.0);
    let start = values
        .get(&KEY_THUMB_START)
        .copied()
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let horiz = style.orientation == ORIENT_HORIZONTAL || rect.w > rect.h;
    let thumb_rect = if horiz {
        let thumb_w = ((f64::from(rect.w) * prop).round() as i32).clamp(16, rect.w.max(1));
        let avail = (rect.w - thumb_w).max(0);
        let off = (f64::from(avail) * start).round() as i32;
        IntRect {
            x: rect.x + off,
            y: rect.y + 2,
            w: thumb_w,
            h: (rect.h - 4).max(4),
        }
    } else {
        let thumb_h = ((f64::from(rect.h) * prop).round() as i32).clamp(16, rect.h.max(1));
        let avail = (rect.h - thumb_h).max(0);
        let off = (f64::from(avail) * start).round() as i32;
        IntRect {
            x: rect.x + 2,
            y: rect.y + off,
            w: (rect.w - 4).max(4),
            h: thumb_h,
        }
    };
    let thumb_rgb = if style.is_pressed() {
        (0x78, 0x78, 0x78)
    } else {
        (0xAA, 0xAA, 0xAA)
    };
    fill_rounded_gradient_rect(
        buf,
        canvas,
        thumb_rect,
        thumb_rect.w.min(thumb_rect.h) / 2,
        thumb_rgb,
        thumb_rgb,
        (0x88, 0x88, 0x88),
    );
}

#[expect(clippy::cast_possible_truncation)]
fn paint_progress_bar(
    buf: &mut [i32],
    canvas: CanvasInfo,
    rect: IntRect,
    values: &ahash::AHashMap<i32, f64>,
) {
    let track_h = rect.h.clamp(4, 8);
    let ty = rect.y + (rect.h - track_h) / 2;
    let track = IntRect {
        x: rect.x,
        y: ty,
        w: rect.w,
        h: track_h,
    };
    fill_rounded_gradient_rect(
        buf,
        canvas,
        track,
        track_h / 2,
        (0xDC, 0xDC, 0xDC),
        (0xE8, 0xE8, 0xE8),
        (0xC0, 0xC0, 0xC0),
    );
    let val = values
        .get(&KEY_VALUE)
        .copied()
        .unwrap_or(0.5)
        .clamp(0.0, 1.0);
    let fill_w = (f64::from(rect.w) * val).round() as i32;
    if fill_w > 0 {
        let filled = IntRect {
            x: rect.x,
            y: ty,
            w: fill_w,
            h: track_h,
        };
        fill_rounded_gradient_rect(
            buf,
            canvas,
            filled,
            track_h / 2,
            ACCENT_TOP,
            ACCENT_BOT,
            ACCENT_BORDER,
        );
    }
}

fn paint_slider(buf: &mut [i32], canvas: CanvasInfo, rect: IntRect, style: AquaStyle) {
    let horiz = style.orientation == ORIENT_HORIZONTAL || rect.w >= rect.h;
    let track = if horiz {
        IntRect {
            x: rect.x + 4,
            y: rect.y + rect.h / 2 - 2,
            w: (rect.w - 8).max(2),
            h: 4,
        }
    } else {
        IntRect {
            x: rect.x + rect.w / 2 - 2,
            y: rect.y + 4,
            w: 4,
            h: (rect.h - 8).max(2),
        }
    };
    fill_rounded_gradient_rect(
        buf,
        canvas,
        track,
        2,
        (0xC8, 0xC8, 0xC8),
        (0xDC, 0xDC, 0xDC),
        (0xAA, 0xAA, 0xAA),
    );
}

fn paint_standard_button(buf: &mut [i32], canvas: CanvasInfo, rect: IntRect, style: AquaStyle) {
    let (top, bot, border) = if style.is_disabled() {
        ((0xF4, 0xF4, 0xF4), (0xEC, 0xEC, 0xEC), (0xCC, 0xCC, 0xCC))
    } else if style.is_pressed() {
        ((0x1E, 0x70, 0xE8), (0x08, 0x52, 0xC8), ACCENT_BORDER)
    } else if style.is_pulsed() {
        (ACCENT_TOP, ACCENT_BOT, ACCENT_BORDER)
    } else {
        (
            (0xFF, 0xFF, 0xFF),
            (0xEC, 0xEC, 0xEC),
            if style.focused {
                (0x4A, 0x90, 0xE2)
            } else {
                (0xB4, 0xB4, 0xB4)
            },
        )
    };
    fill_rounded_gradient_rect(buf, canvas, rect, 5, top, bot, border);
    let is_dropdown = matches!(
        style.widget,
        W_BUTTON_COMBO_BOX
            | W_BUTTON_COMBO_BOX_INSET
            | W_BUTTON_POP_DOWN..=W_BUTTON_POP_DOWN_SQUARE
            | W_BUTTON_POP_UP..=W_BUTTON_POP_UP_SQUARE
    );
    if is_dropdown && rect.w >= 16 && rect.h >= 12 {
        let ax = rect.x + rect.w - 10;
        let ay = rect.y + rect.h / 2;
        let arrow_col = argb(255, 0x44, 0x44, 0x44);
        for d in 0..3 {
            put_px(
                buf,
                canvas.width,
                canvas.height,
                ax - d,
                ay - 2 + d,
                arrow_col,
            );
            put_px(
                buf,
                canvas.width,
                canvas.height,
                ax + d,
                ay - 2 + d,
                arrow_col,
            );
            put_px(
                buf,
                canvas.width,
                canvas.height,
                ax - d,
                ay + 3 - d,
                arrow_col,
            );
            put_px(
                buf,
                canvas.width,
                canvas.height,
                ax + d,
                ay + 3 - d,
                arrow_col,
            );
        }
    }
}

fn paint_disclosure(buf: &mut [i32], canvas: CanvasInfo, rect: IntRect, style: AquaStyle) {
    let cx = rect.x + rect.w / 2;
    let cy = rect.y + rect.h / 2;
    let col = argb(255, 0x60, 0x60, 0x60);
    for d in 0..4 {
        for s in -d..=d {
            let (px, py) = if style.bool_val {
                (cx + s, cy - 2 + d)
            } else {
                (cx - 2 + d, cy + s)
            };
            put_px(buf, canvas.width, canvas.height, px, py, col);
        }
    }
}

fn paint_slider_thumb(buf: &mut [i32], canvas: CanvasInfo, rect: IntRect) {
    let side = rect.w.min(rect.h).clamp(10, 18);
    let thumb = IntRect {
        x: rect.x + (rect.w - side) / 2,
        y: rect.y + (rect.h - side) / 2,
        w: side,
        h: side,
    };
    fill_rounded_gradient_rect(
        buf,
        canvas,
        thumb,
        side / 2,
        (0xFF, 0xFF, 0xFF),
        (0xE8, 0xE8, 0xE8),
        (0x98, 0x98, 0x98),
    );
}

#[expect(clippy::too_many_arguments, clippy::cast_possible_truncation)]
fn paint_aqua_control(
    buf: &mut [i32],
    img_w: i32,
    img_h: i32,
    props: i64,
    values: &ahash::AHashMap<i32, f64>,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
) {
    let canvas = CanvasInfo {
        width: img_w,
        height: img_h,
    };
    let rect = IntRect {
        x: left.round() as i32,
        y: top.round() as i32,
        w: (width.round() as i32).max(1),
        h: (height.round() as i32).max(1),
    };
    let style = AquaStyle {
        widget: decode_widget(props),
        state: decode_state(props),
        orientation: decode_orientation(props),
        bool_val: ((props >> 41) & 0x01) != 0,
        focused: ((props >> 30) & 0x01) != 0,
    };

    match style.widget {
        W_BACKGROUND | W_GRADIENT | W_WINDOW_FRAME => fill_rounded_gradient_rect(
            buf,
            canvas,
            rect,
            0,
            (0xEE, 0xEE, 0xEE),
            (0xE8, 0xE8, 0xE8),
            (0xE8, 0xE8, 0xE8),
        ),
        W_BUTTON_CHECK_BOX => paint_checkbox(buf, canvas, rect, style),
        W_BUTTON_RADIO => paint_radio(buf, canvas, rect, style),
        W_SCROLL_BAR => paint_scrollbar(buf, canvas, rect, style, values),
        W_PROGRESS_BAR | W_PROGRESS_INDETERMINATE => paint_progress_bar(buf, canvas, rect, values),
        W_SLIDER => paint_slider(buf, canvas, rect, style),
        W_SLIDER_THUMB => paint_slider_thumb(buf, canvas, rect),
        W_FRAME_GROUP_BOX..=W_FRAME_WELL => {
            let bg = if style.widget == W_FRAME_GROUP_BOX {
                (0xE8, 0xE8, 0xE8)
            } else {
                (0xFF, 0xFF, 0xFF)
            };
            let border = if style.focused {
                (0x4A, 0x90, 0xE2)
            } else {
                (0xBE, 0xBE, 0xBE)
            };
            fill_rounded_gradient_rect(buf, canvas, rect, 3, bg, bg, border);
        }
        W_MENU..=W_MENU_TITLE => {
            let (top_c, bot_c, border_c) = if style.is_pressed() {
                (ACCENT_TOP, ACCENT_BOT, ACCENT_BORDER)
            } else {
                ((0xF4, 0xF4, 0xF4), (0xEC, 0xEC, 0xEC), (0xD8, 0xD8, 0xD8))
            };
            fill_rounded_gradient_rect(buf, canvas, rect, 0, top_c, bot_c, border_c);
        }
        W_DIVIDER_GRABBER..=W_DIVIDER_SPLITTER => fill_rounded_gradient_rect(
            buf,
            canvas,
            rect,
            0,
            (0xE2, 0xE2, 0xE2),
            (0xD8, 0xD8, 0xD8),
            (0xC4, 0xC4, 0xC4),
        ),
        W_DISCLOSURE_TRIANGLE | W_BUTTON_DISCLOSURE => paint_disclosure(buf, canvas, rect, style),
        W_TAB => {
            let (top_c, bot_c, border_c) = if style.is_pressed() || style.bool_val {
                (ACCENT_TOP, ACCENT_BOT, ACCENT_BORDER)
            } else {
                ((0xFC, 0xFC, 0xFC), (0xE8, 0xE8, 0xE8), (0xB8, 0xB8, 0xB8))
            };
            fill_rounded_gradient_rect(buf, canvas, rect, 5, top_c, bot_c, border_c);
        }
        _ => paint_standard_button(buf, canvas, rect, style),
    }
}

#[intrinsic_method("apple/laf/JRSUIControl.disposeCFDictionary(J)V", Any)]
pub fn dispose_cf_dictionary<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cf_dictionary_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        mac.jrsui_controls.write().remove(&cf_dictionary_ptr);
    }
    Ok(None)
}

#[intrinsic_method("apple/laf/JRSUIControl.getCFDictionary(Z)J", Any)]
pub fn get_cf_dictionary<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flipped = parameters.pop_bool()?;
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.jrsui_controls.write().insert(
        handle,
        JrsuiControlState {
            flipped,
            encoded_state: 0,
            values: ahash::AHashMap::new(),
        },
    );
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("apple/laf/JRSUIControl.getNativeHitPart(JJJDDDDDD)I", Any)]
pub fn get_native_hit_part<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hit_y = parameters.pop_double()?;
    let hit_x = parameters.pop_double()?;
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let new_properties = parameters.pop_long()?;
    let _old_properties = parameters.pop_long()?;
    let cf_dictionary_ptr = parameters.pop_long()?;

    if hit_x < x || hit_y < y || hit_x > x + w || hit_y > y + h {
        return Ok(Some(Value::Int(HIT_NONE)));
    }
    let widget = decode_widget(new_properties);
    if widget == W_SCROLL_BAR {
        let vm = thread.vm()?;
        let (prop, start) = MacOsAwtState::try_for_vm(vm.as_ref())
            .and_then(|mac| {
                mac.jrsui_controls.read().get(&cf_dictionary_ptr).map(|c| {
                    (
                        c.values.get(&KEY_THUMB_PROPORTION).copied().unwrap_or(0.25),
                        c.values.get(&KEY_THUMB_START).copied().unwrap_or(0.0),
                    )
                })
            })
            .unwrap_or((0.25, 0.0));
        let horiz = decode_orientation(new_properties) == ORIENT_HORIZONTAL || w > h;
        let (pos, len) = if horiz {
            (hit_x - x, w)
        } else {
            (hit_y - y, h)
        };
        let thumb_len = (len * prop.clamp(0.08, 1.0)).max(16.0).min(len);
        let thumb_start = (len - thumb_len).max(0.0) * start.clamp(0.0, 1.0);
        let hit = if pos < thumb_start {
            HIT_TRACK_MIN
        } else if pos <= thumb_start + thumb_len {
            HIT_THUMB
        } else {
            HIT_TRACK_MAX
        };
        return Ok(Some(Value::Int(hit)));
    }
    Ok(Some(Value::Int(HIT_GENERIC)))
}

#[intrinsic_method("apple/laf/JRSUIControl.getNativePartBounds([DJJJDDDDI)V", Any)]
pub fn get_native_part_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let part = parameters.pop_int()?;
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let new_properties = parameters.pop_long()?;
    let _old_properties = parameters.pop_long()?;
    let cf_dictionary_ptr = parameters.pop_long()?;
    let rect = parameters.pop()?;
    if rect.is_null() {
        return Ok(None);
    }

    let mut out = [x, y, w, h];
    let widget = decode_widget(new_properties);
    if widget == W_SCROLL_BAR {
        let vm = thread.vm()?;
        let (prop, start) = MacOsAwtState::try_for_vm(vm.as_ref())
            .and_then(|mac| {
                mac.jrsui_controls.read().get(&cf_dictionary_ptr).map(|c| {
                    (
                        c.values.get(&KEY_THUMB_PROPORTION).copied().unwrap_or(0.25),
                        c.values.get(&KEY_THUMB_START).copied().unwrap_or(0.0),
                    )
                })
            })
            .unwrap_or((0.25, 0.0));
        let horiz = decode_orientation(new_properties) == ORIENT_HORIZONTAL || w > h;
        let len = if horiz { w } else { h };
        let thumb_len = (len * prop.clamp(0.08, 1.0)).max(16.0).min(len);
        let thumb_start = (len - thumb_len).max(0.0) * start.clamp(0.0, 1.0);
        match part {
            PART_THUMB => {
                out = if horiz {
                    [x + thumb_start, y, thumb_len, h]
                } else {
                    [x, y + thumb_start, w, thumb_len]
                };
            }
            PART_TRACK_MIN => {
                out = if horiz {
                    [x, y, thumb_start, h]
                } else {
                    [x, y, w, thumb_start]
                };
            }
            PART_TRACK_MAX => {
                let after = (len - thumb_start - thumb_len).max(0.0);
                out = if horiz {
                    [x + thumb_start + thumb_len, y, after, h]
                } else {
                    [x, y + thumb_start + thumb_len, w, after]
                };
            }
            _ => {}
        }
    }

    let mut dst = rect.as_double_vec_mut()?;
    for (slot, &val) in dst.iter_mut().zip(out.iter()) {
        *slot = val;
    }
    Ok(None)
}

#[intrinsic_method(
    "apple/laf/JRSUIControl.getNativeScrollBarOffsetChange(JJJDDDDIII)D",
    Any
)]
pub fn get_native_scroll_bar_offset_change<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let extent = parameters.pop_int()?;
    let visible_amount = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let _y = parameters.pop_double()?;
    let _x = parameters.pop_double()?;
    let new_properties = parameters.pop_long()?;
    let _old_properties = parameters.pop_long()?;
    let _cf_dictionary_ptr = parameters.pop_long()?;

    let horiz = decode_orientation(new_properties) == ORIENT_HORIZONTAL || w > h;
    let track_len = if horiz { w } else { h };
    let range = f64::from((extent - visible_amount).max(1));
    let delta = if track_len > 1.0 {
        f64::from(offset) * range / track_len
    } else {
        0.0
    };
    Ok(Some(Value::Double(delta)))
}

#[intrinsic_method("apple/laf/JRSUIControl.getPtrOfBuffer(Ljava/nio/ByteBuffer;)J", Any)]
pub fn get_ptr_of_buffer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let byte_buffer = parameters.pop()?;
    if byte_buffer.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let addr = byte_buffer
        .as_object_ref()?
        .value("address")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0);
    Ok(Some(Value::Long(addr)))
}

#[intrinsic_method("apple/laf/JRSUIControl.initNativeJRSUI()I", Any)]
pub fn init_native_jrsui<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(SUCCESS)))
}

#[intrinsic_method("apple/laf/JRSUIControl.paintChangesImage([IIIJJJDDDDJ)I", Any)]
pub fn paint_changes_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let byte_buffer_ptr = parameters.pop_long()?;
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let new_properties = parameters.pop_long()?;
    let _old_properties = parameters.pop_long()?;
    let cf_dictionary_ptr = parameters.pop_long()?;
    let img_h = parameters.pop_int()?;
    let img_w = parameters.pop_int()?;
    let data = parameters.pop()?;

    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    sync_changes_from_buffer(vm.as_ref(), &mac, cf_dictionary_ptr, byte_buffer_ptr);
    if !data.is_null() && img_w > 0 && img_h > 0 {
        let values = mac
            .jrsui_controls
            .read()
            .get(&cf_dictionary_ptr)
            .map_or_default(|c| c.values.clone());
        let mut buf = data.as_int_vec_mut()?;
        paint_aqua_control(&mut buf, img_w, img_h, new_properties, &values, x, y, w, h);
    }
    Ok(Some(Value::Int(SUCCESS)))
}

#[intrinsic_method("apple/laf/JRSUIControl.paintChangesToCGContext(JJJJDDDDJ)I", Any)]
pub fn paint_changes_to_cg_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let byte_buffer_ptr = parameters.pop_long()?;
    let _h = parameters.pop_double()?;
    let _w = parameters.pop_double()?;
    let _y = parameters.pop_double()?;
    let _x = parameters.pop_double()?;
    let new_properties = parameters.pop_long()?;
    let _old_properties = parameters.pop_long()?;
    let cf_dictionary_ptr = parameters.pop_long()?;
    let _cg_context = parameters.pop_long()?;

    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    sync_changes_from_buffer(vm.as_ref(), &mac, cf_dictionary_ptr, byte_buffer_ptr);
    if let Some(ctrl) = mac.jrsui_controls.write().get_mut(&cf_dictionary_ptr) {
        ctrl.encoded_state = new_properties;
    }
    Ok(Some(Value::Int(SUCCESS)))
}

#[intrinsic_method("apple/laf/JRSUIControl.paintImage([IIIJJJDDDD)I", Any)]
pub fn paint_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let new_properties = parameters.pop_long()?;
    let _old_properties = parameters.pop_long()?;
    let cf_dictionary_ptr = parameters.pop_long()?;
    let img_h = parameters.pop_int()?;
    let img_w = parameters.pop_int()?;
    let data = parameters.pop()?;

    let vm = thread.vm()?;
    if !data.is_null() && img_w > 0 && img_h > 0 {
        let values = MacOsAwtState::try_for_vm(vm.as_ref())
            .and_then(|mac| {
                mac.jrsui_controls
                    .read()
                    .get(&cf_dictionary_ptr)
                    .map(|c| c.values.clone())
            })
            .unwrap_or_default();
        let mut buf = data.as_int_vec_mut()?;
        paint_aqua_control(&mut buf, img_w, img_h, new_properties, &values, x, y, w, h);
    }
    Ok(Some(Value::Int(SUCCESS)))
}

#[intrinsic_method("apple/laf/JRSUIControl.paintToCGContext(JJJJDDDD)I", Any)]
pub fn paint_to_cg_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _h = parameters.pop_double()?;
    let _w = parameters.pop_double()?;
    let _y = parameters.pop_double()?;
    let _x = parameters.pop_double()?;
    let new_properties = parameters.pop_long()?;
    let _old_properties = parameters.pop_long()?;
    let cf_dictionary_ptr = parameters.pop_long()?;
    let _cg_context = parameters.pop_long()?;

    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(ctrl) = mac.jrsui_controls.write().get_mut(&cf_dictionary_ptr)
    {
        ctrl.encoded_state = new_properties;
    }
    Ok(Some(Value::Int(SUCCESS)))
}

#[intrinsic_method("apple/laf/JRSUIControl.syncChanges(JJ)I", Any)]
pub fn sync_changes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let byte_buffer_ptr = parameters.pop_long()?;
    let cf_dictionary_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    sync_changes_from_buffer(vm.as_ref(), &mac, cf_dictionary_ptr, byte_buffer_ptr);
    Ok(Some(Value::Int(SUCCESS)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_jrsui_control_painting_and_hit_testing() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert_eq!(
            init_native_jrsui(thread.clone(), Parameters::default())?,
            Some(Value::Int(SUCCESS))
        );
        let Some(Value::Long(dict)) =
            get_cf_dictionary(thread.clone(), Parameters::new(vec![Value::from(false)]))?
        else {
            panic!("expected dictionary handle");
        };
        assert_ne!(dict, 0);

        let pixels =
            Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 64 * 24]));
        let push_button_props = 17i64 << 43;
        assert_eq!(
            paint_image(
                thread.clone(),
                Parameters::new(vec![
                    pixels.clone(),
                    Value::Int(64),
                    Value::Int(24),
                    Value::Long(dict),
                    Value::Long(0),
                    Value::Long(push_button_props),
                    Value::Double(0.0),
                    Value::Double(0.0),
                    Value::Double(64.0),
                    Value::Double(24.0),
                ]),
            )?,
            Some(Value::Int(SUCCESS))
        );
        // Verify real non-zero Aqua pixels were painted.
        assert!(pixels.as_int_vec_ref()?.iter().any(|&p| p != 0));

        assert_eq!(
            paint_changes_image(
                thread.clone(),
                Parameters::new(vec![
                    pixels,
                    Value::Int(64),
                    Value::Int(24),
                    Value::Long(dict),
                    Value::Long(0),
                    Value::Long(i64::from(W_SCROLL_BAR) << 43),
                    Value::Double(0.0),
                    Value::Double(0.0),
                    Value::Double(64.0),
                    Value::Double(24.0),
                    Value::Long(0),
                ]),
            )?,
            Some(Value::Int(SUCCESS))
        );

        let hit = get_native_hit_part(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(dict),
                Value::Long(0),
                Value::Long(i64::from(W_SCROLL_BAR) << 43),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(100.0),
                Value::Double(16.0),
                Value::Double(10.0),
                Value::Double(8.0),
            ]),
        )?;
        assert_eq!(hit, Some(Value::Int(HIT_THUMB)));

        let rect = Value::new_object(vm.garbage_collector(), Reference::from(vec![0.0f64; 4]));
        assert_eq!(
            get_native_part_bounds(
                thread.clone(),
                Parameters::new(vec![
                    rect.clone(),
                    Value::Long(dict),
                    Value::Long(0),
                    Value::Long(i64::from(W_SCROLL_BAR) << 43),
                    Value::Double(0.0),
                    Value::Double(0.0),
                    Value::Double(100.0),
                    Value::Double(16.0),
                    Value::Int(PART_THUMB),
                ]),
            )?,
            None
        );
        assert!(rect.as_double_vec_ref()?.get(2).copied().unwrap_or(0.0) >= 16.0);

        let offset = get_native_scroll_bar_offset_change(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(dict),
                Value::Long(0),
                Value::Long(i64::from(W_SCROLL_BAR) << 43),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(100.0),
                Value::Double(16.0),
                Value::Int(10),
                Value::Int(20),
                Value::Int(100),
            ]),
        )?;
        assert_eq!(offset, Some(Value::Double(8.0)));

        assert_eq!(
            get_ptr_of_buffer(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Long(0))
        );
        assert_eq!(
            sync_changes(
                thread.clone(),
                Parameters::new(vec![Value::Long(dict), Value::Long(0)]),
            )?,
            Some(Value::Int(SUCCESS))
        );
        assert_eq!(
            paint_to_cg_context(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(0),
                    Value::Long(dict),
                    Value::Long(0),
                    Value::Long(0),
                    Value::Double(0.0),
                    Value::Double(0.0),
                    Value::Double(10.0),
                    Value::Double(10.0),
                ]),
            )?,
            Some(Value::Int(SUCCESS))
        );
        assert_eq!(
            paint_changes_to_cg_context(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(0),
                    Value::Long(dict),
                    Value::Long(0),
                    Value::Long(0),
                    Value::Double(0.0),
                    Value::Double(0.0),
                    Value::Double(10.0),
                    Value::Double(10.0),
                    Value::Long(0),
                ]),
            )?,
            Some(Value::Int(SUCCESS))
        );
        assert_eq!(
            dispose_cf_dictionary(thread, Parameters::new(vec![Value::Long(dict)]))?,
            None
        );
        Ok(())
    }
}
