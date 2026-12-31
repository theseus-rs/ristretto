//! Keycode constants and cross-platform translations between `java.awt.event.KeyEvent.VK_*`,
//! DOM `KeyboardEvent.code`, X11 keysyms, macOS virtual keycodes, Win32 VK codes, and `winit`.

/// `java.awt.event.KeyEvent` virtual key constants.
pub mod vk {
    pub const UNDEFINED: i32 = 0x0;
    pub const BACK_SPACE: i32 = 0x08;
    pub const TAB: i32 = 0x09;
    pub const ENTER: i32 = 0x0A;
    pub const SHIFT: i32 = 0x10;
    pub const CONTROL: i32 = 0x11;
    pub const ALT: i32 = 0x12;
    pub const PAUSE: i32 = 0x13;
    pub const CAPS_LOCK: i32 = 0x14;
    pub const ESCAPE: i32 = 0x1B;
    pub const SPACE: i32 = 0x20;
    pub const PAGE_UP: i32 = 0x21;
    pub const PAGE_DOWN: i32 = 0x22;
    pub const END: i32 = 0x23;
    pub const HOME: i32 = 0x24;
    pub const LEFT: i32 = 0x25;
    pub const UP: i32 = 0x26;
    pub const RIGHT: i32 = 0x27;
    pub const DOWN: i32 = 0x28;
    pub const COMMA: i32 = 0x2C;
    pub const MINUS: i32 = 0x2D;
    pub const PERIOD: i32 = 0x2E;
    pub const SLASH: i32 = 0x2F;
    pub const KEY_0: i32 = 0x30;
    pub const KEY_1: i32 = 0x31;
    pub const KEY_2: i32 = 0x32;
    pub const KEY_3: i32 = 0x33;
    pub const KEY_4: i32 = 0x34;
    pub const KEY_5: i32 = 0x35;
    pub const KEY_6: i32 = 0x36;
    pub const KEY_7: i32 = 0x37;
    pub const KEY_8: i32 = 0x38;
    pub const KEY_9: i32 = 0x39;
    pub const SEMICOLON: i32 = 0x3B;
    pub const EQUALS: i32 = 0x3D;
    pub const A: i32 = 0x41;
    pub const B: i32 = 0x42;
    pub const C: i32 = 0x43;
    pub const D: i32 = 0x44;
    pub const E: i32 = 0x45;
    pub const F: i32 = 0x46;
    pub const G: i32 = 0x47;
    pub const H: i32 = 0x48;
    pub const I: i32 = 0x49;
    pub const J: i32 = 0x4A;
    pub const K: i32 = 0x4B;
    pub const L: i32 = 0x4C;
    pub const M: i32 = 0x4D;
    pub const N: i32 = 0x4E;
    pub const O: i32 = 0x4F;
    pub const P: i32 = 0x50;
    pub const Q: i32 = 0x51;
    pub const R: i32 = 0x52;
    pub const S: i32 = 0x53;
    pub const T: i32 = 0x54;
    pub const U: i32 = 0x55;
    pub const V: i32 = 0x56;
    pub const W: i32 = 0x57;
    pub const X: i32 = 0x58;
    pub const Y: i32 = 0x59;
    pub const Z: i32 = 0x5A;
    pub const OPEN_BRACKET: i32 = 0x5B;
    pub const BACK_SLASH: i32 = 0x5C;
    pub const CLOSE_BRACKET: i32 = 0x5D;
    pub const NUMPAD0: i32 = 0x60;
    pub const NUMPAD1: i32 = 0x61;
    pub const NUMPAD2: i32 = 0x62;
    pub const NUMPAD3: i32 = 0x63;
    pub const NUMPAD4: i32 = 0x64;
    pub const NUMPAD5: i32 = 0x65;
    pub const NUMPAD6: i32 = 0x66;
    pub const NUMPAD7: i32 = 0x67;
    pub const NUMPAD8: i32 = 0x68;
    pub const NUMPAD9: i32 = 0x69;
    pub const MULTIPLY: i32 = 0x6A;
    pub const ADD: i32 = 0x6B;
    pub const SUBTRACT: i32 = 0x6D;
    pub const DECIMAL: i32 = 0x6E;
    pub const DIVIDE: i32 = 0x6F;
    pub const F1: i32 = 0x70;
    pub const F2: i32 = 0x71;
    pub const F3: i32 = 0x72;
    pub const F4: i32 = 0x73;
    pub const F5: i32 = 0x74;
    pub const F6: i32 = 0x75;
    pub const F7: i32 = 0x76;
    pub const F8: i32 = 0x77;
    pub const F9: i32 = 0x78;
    pub const F10: i32 = 0x79;
    pub const F11: i32 = 0x7A;
    pub const F12: i32 = 0x7B;
    pub const DELETE: i32 = 0x7F;
    pub const NUM_LOCK: i32 = 0x90;
    pub const SCROLL_LOCK: i32 = 0x91;
    pub const PRINTSCREEN: i32 = 0x9A;
    pub const INSERT: i32 = 0x9B;
    pub const META: i32 = 0x9D;
    pub const BACK_QUOTE: i32 = 0xC0;
    pub const QUOTE: i32 = 0xDE;
    pub const CONTEXT_MENU: i32 = 0x020D;
    pub const ALT_GRAPH: i32 = 0xFF7E;

    /// Key location constants (`java.awt.event.KeyEvent.KEY_LOCATION_*`).
    pub const LOCATION_UNKNOWN: i32 = 0;
    pub const LOCATION_STANDARD: i32 = 1;
    pub const LOCATION_LEFT: i32 = 2;
    pub const LOCATION_RIGHT: i32 = 3;
    pub const LOCATION_NUMPAD: i32 = 4;
}

/// Maps an ASCII character to its corresponding Java `KeyEvent.VK_*` code.
#[must_use]
pub const fn char_to_vk(ch: char) -> i32 {
    match ch {
        '\n' | '\r' => vk::ENTER,
        '\t' => vk::TAB,
        '\x08' => vk::BACK_SPACE,
        '\x1B' => vk::ESCAPE,
        '\x7F' => vk::DELETE,
        ' ' => vk::SPACE,
        'a'..='z' => vk::A + (ch as i32 - 'a' as i32),
        'A'..='Z' => vk::A + (ch as i32 - 'A' as i32),
        '0'..='9' => vk::KEY_0 + (ch as i32 - '0' as i32),
        ',' | '<' => vk::COMMA,
        '-' | '_' => vk::MINUS,
        '.' | '>' => vk::PERIOD,
        '/' | '?' => vk::SLASH,
        ';' | ':' => vk::SEMICOLON,
        '=' | '+' => vk::EQUALS,
        '[' | '{' => vk::OPEN_BRACKET,
        '\\' | '|' => vk::BACK_SLASH,
        ']' | '}' => vk::CLOSE_BRACKET,
        '`' | '~' => vk::BACK_QUOTE,
        '\'' | '"' => vk::QUOTE,
        '!' => vk::KEY_1,
        '@' => vk::KEY_2,
        '#' => vk::KEY_3,
        '$' => vk::KEY_4,
        '%' => vk::KEY_5,
        '^' => vk::KEY_6,
        '&' => vk::KEY_7,
        '*' => vk::KEY_8,
        '(' => vk::KEY_9,
        ')' => vk::KEY_0,
        _ => vk::UNDEFINED,
    }
}

/// Maps a DOM `KeyboardEvent.code` string to `(vk_code, key_location)`.
#[must_use]
pub fn dom_code_to_vk(code: &str) -> (i32, i32) {
    match code {
        "Backspace" => (vk::BACK_SPACE, vk::LOCATION_STANDARD),
        "Tab" => (vk::TAB, vk::LOCATION_STANDARD),
        "Enter" => (vk::ENTER, vk::LOCATION_STANDARD),
        "NumpadEnter" => (vk::ENTER, vk::LOCATION_NUMPAD),
        "ShiftLeft" => (vk::SHIFT, vk::LOCATION_LEFT),
        "ShiftRight" => (vk::SHIFT, vk::LOCATION_RIGHT),
        "ControlLeft" => (vk::CONTROL, vk::LOCATION_LEFT),
        "ControlRight" => (vk::CONTROL, vk::LOCATION_RIGHT),
        "AltLeft" => (vk::ALT, vk::LOCATION_LEFT),
        "AltRight" => (vk::ALT, vk::LOCATION_RIGHT),
        "MetaLeft" | "OSLeft" => (vk::META, vk::LOCATION_LEFT),
        "MetaRight" | "OSRight" => (vk::META, vk::LOCATION_RIGHT),
        "Pause" => (vk::PAUSE, vk::LOCATION_STANDARD),
        "CapsLock" => (vk::CAPS_LOCK, vk::LOCATION_STANDARD),
        "Escape" => (vk::ESCAPE, vk::LOCATION_STANDARD),
        "Space" => (vk::SPACE, vk::LOCATION_STANDARD),
        "PageUp" => (vk::PAGE_UP, vk::LOCATION_STANDARD),
        "PageDown" => (vk::PAGE_DOWN, vk::LOCATION_STANDARD),
        "End" => (vk::END, vk::LOCATION_STANDARD),
        "Home" => (vk::HOME, vk::LOCATION_STANDARD),
        "ArrowLeft" => (vk::LEFT, vk::LOCATION_STANDARD),
        "ArrowUp" => (vk::UP, vk::LOCATION_STANDARD),
        "ArrowRight" => (vk::RIGHT, vk::LOCATION_STANDARD),
        "ArrowDown" => (vk::DOWN, vk::LOCATION_STANDARD),
        "Insert" => (vk::INSERT, vk::LOCATION_STANDARD),
        "Delete" => (vk::DELETE, vk::LOCATION_STANDARD),
        "PrintScreen" => (vk::PRINTSCREEN, vk::LOCATION_STANDARD),
        "ContextMenu" => (vk::CONTEXT_MENU, vk::LOCATION_STANDARD),
        "NumLock" => (vk::NUM_LOCK, vk::LOCATION_NUMPAD),
        "ScrollLock" => (vk::SCROLL_LOCK, vk::LOCATION_STANDARD),
        "Comma" => (vk::COMMA, vk::LOCATION_STANDARD),
        "Minus" => (vk::MINUS, vk::LOCATION_STANDARD),
        "Period" => (vk::PERIOD, vk::LOCATION_STANDARD),
        "Slash" => (vk::SLASH, vk::LOCATION_STANDARD),
        "Semicolon" => (vk::SEMICOLON, vk::LOCATION_STANDARD),
        "Equal" => (vk::EQUALS, vk::LOCATION_STANDARD),
        "BracketLeft" => (vk::OPEN_BRACKET, vk::LOCATION_STANDARD),
        "Backslash" => (vk::BACK_SLASH, vk::LOCATION_STANDARD),
        "BracketRight" => (vk::CLOSE_BRACKET, vk::LOCATION_STANDARD),
        "Backquote" => (vk::BACK_QUOTE, vk::LOCATION_STANDARD),
        "Quote" => (vk::QUOTE, vk::LOCATION_STANDARD),
        "Numpad0" => (vk::NUMPAD0, vk::LOCATION_NUMPAD),
        "Numpad1" => (vk::NUMPAD1, vk::LOCATION_NUMPAD),
        "Numpad2" => (vk::NUMPAD2, vk::LOCATION_NUMPAD),
        "Numpad3" => (vk::NUMPAD3, vk::LOCATION_NUMPAD),
        "Numpad4" => (vk::NUMPAD4, vk::LOCATION_NUMPAD),
        "Numpad5" => (vk::NUMPAD5, vk::LOCATION_NUMPAD),
        "Numpad6" => (vk::NUMPAD6, vk::LOCATION_NUMPAD),
        "Numpad7" => (vk::NUMPAD7, vk::LOCATION_NUMPAD),
        "Numpad8" => (vk::NUMPAD8, vk::LOCATION_NUMPAD),
        "Numpad9" => (vk::NUMPAD9, vk::LOCATION_NUMPAD),
        "NumpadMultiply" => (vk::MULTIPLY, vk::LOCATION_NUMPAD),
        "NumpadAdd" => (vk::ADD, vk::LOCATION_NUMPAD),
        "NumpadSubtract" => (vk::SUBTRACT, vk::LOCATION_NUMPAD),
        "NumpadDecimal" => (vk::DECIMAL, vk::LOCATION_NUMPAD),
        "NumpadDivide" => (vk::DIVIDE, vk::LOCATION_NUMPAD),
        "F1" => (vk::F1, vk::LOCATION_STANDARD),
        "F2" => (vk::F2, vk::LOCATION_STANDARD),
        "F3" => (vk::F3, vk::LOCATION_STANDARD),
        "F4" => (vk::F4, vk::LOCATION_STANDARD),
        "F5" => (vk::F5, vk::LOCATION_STANDARD),
        "F6" => (vk::F6, vk::LOCATION_STANDARD),
        "F7" => (vk::F7, vk::LOCATION_STANDARD),
        "F8" => (vk::F8, vk::LOCATION_STANDARD),
        "F9" => (vk::F9, vk::LOCATION_STANDARD),
        "F10" => (vk::F10, vk::LOCATION_STANDARD),
        "F11" => (vk::F11, vk::LOCATION_STANDARD),
        "F12" => (vk::F12, vk::LOCATION_STANDARD),
        other => {
            if let Some(letter) = other.strip_prefix("Key")
                && let Some(ch) = letter.chars().next()
                && letter.len() == 1
                && ch.is_ascii_uppercase()
            {
                return (vk::A + (ch as i32 - 'A' as i32), vk::LOCATION_STANDARD);
            }
            if let Some(digit) = other.strip_prefix("Digit")
                && let Some(ch) = digit.chars().next()
                && digit.len() == 1
                && ch.is_ascii_digit()
            {
                return (vk::KEY_0 + (ch as i32 - '0' as i32), vk::LOCATION_STANDARD);
            }
            (vk::UNDEFINED, vk::LOCATION_UNKNOWN)
        }
    }
}

/// Converts a Java `KeyEvent.VK_*` code to an X11 `KeySym` (`XK_*`) for `XToolkit` event delivery.
#[must_use]
pub const fn vk_to_x11_keysym(vk_code: i32, shifted: bool) -> u64 {
    match vk_code {
        vk::BACK_SPACE => 0xFF08,
        vk::TAB => 0xFF09,
        vk::ENTER => 0xFF0D,
        vk::PAUSE => 0xFF13,
        vk::SCROLL_LOCK => 0xFF14,
        vk::ESCAPE => 0xFF1B,
        vk::DELETE => 0xFFFF,
        vk::HOME => 0xFF50,
        vk::LEFT => 0xFF51,
        vk::UP => 0xFF52,
        vk::RIGHT => 0xFF53,
        vk::DOWN => 0xFF54,
        vk::PAGE_UP => 0xFF55,
        vk::PAGE_DOWN => 0xFF56,
        vk::END => 0xFF57,
        vk::PRINTSCREEN => 0xFF61,
        vk::INSERT => 0xFF63,
        vk::CONTEXT_MENU => 0xFF67,
        vk::NUM_LOCK => 0xFF7F,
        vk::SHIFT => 0xFFE1,
        vk::CONTROL => 0xFFE3,
        vk::CAPS_LOCK => 0xFFE5,
        vk::META => 0xFFE7,
        vk::ALT => 0xFFE9,
        vk::ALT_GRAPH => 0xFE03,
        vk::SPACE => 0x0020,
        vk::F1..=vk::F12 => (0xFFBE + (vk_code - vk::F1)).cast_unsigned() as u64,
        vk::A..=vk::Z => {
            let base = if shifted { 0x41 } else { 0x61 };
            (base + (vk_code - vk::A)).cast_unsigned() as u64
        }
        vk::KEY_0..=vk::KEY_9 => (0x30 + (vk_code - vk::KEY_0)).cast_unsigned() as u64,
        vk::NUMPAD0..=vk::NUMPAD9 => (0xFFB0 + (vk_code - vk::NUMPAD0)).cast_unsigned() as u64,
        vk::MULTIPLY => 0xFFAA,
        vk::ADD => 0xFFAB,
        vk::SUBTRACT => 0xFFAD,
        vk::DECIMAL => 0xFFAE,
        vk::DIVIDE => 0xFFAF,
        vk::COMMA => 0x002C,
        vk::MINUS => 0x002D,
        vk::PERIOD => 0x002E,
        vk::SLASH => 0x002F,
        vk::SEMICOLON => 0x003B,
        vk::EQUALS => 0x003D,
        vk::OPEN_BRACKET => 0x005B,
        vk::BACK_SLASH => 0x005C,
        vk::CLOSE_BRACKET => 0x005D,
        vk::BACK_QUOTE => 0x0060,
        vk::QUOTE => 0x0027,
        _ => 0,
    }
}

/// Converts a Java `KeyEvent.VK_*` code into a deterministic synthetic X11 keycode (`8..=255`).
#[must_use]
pub const fn vk_to_x11_keycode(vk_code: i32) -> u32 {
    match vk_code {
        vk::ESCAPE => 9,
        vk::KEY_1..=vk::KEY_9 => (10 + (vk_code - vk::KEY_1)).cast_unsigned(),
        vk::KEY_0 => 19,
        vk::MINUS => 20,
        vk::EQUALS => 21,
        vk::BACK_SPACE => 22,
        vk::TAB => 23,
        vk::Q => 24,
        vk::W => 25,
        vk::E => 26,
        vk::R => 27,
        vk::T => 28,
        vk::Y => 29,
        vk::U => 30,
        vk::I => 31,
        vk::O => 32,
        vk::P => 33,
        vk::OPEN_BRACKET => 34,
        vk::CLOSE_BRACKET => 35,
        vk::ENTER => 36,
        vk::CONTROL => 37,
        vk::A => 38,
        vk::S => 39,
        vk::D => 40,
        vk::F => 41,
        vk::G => 42,
        vk::H => 43,
        vk::J => 44,
        vk::K => 45,
        vk::L => 46,
        vk::SEMICOLON => 47,
        vk::QUOTE => 48,
        vk::BACK_QUOTE => 49,
        vk::SHIFT => 50,
        vk::BACK_SLASH => 51,
        vk::Z => 52,
        vk::X => 53,
        vk::C => 54,
        vk::V => 55,
        vk::B => 56,
        vk::N => 57,
        vk::M => 58,
        vk::COMMA => 59,
        vk::PERIOD => 60,
        vk::SLASH => 61,
        vk::ALT => 64,
        vk::SPACE => 65,
        vk::CAPS_LOCK => 66,
        vk::F1..=vk::F10 => (67 + (vk_code - vk::F1)).cast_unsigned(),
        vk::NUM_LOCK => 77,
        vk::SCROLL_LOCK => 78,
        vk::F11 => 95,
        vk::F12 => 96,
        vk::HOME => 110,
        vk::UP => 111,
        vk::PAGE_UP => 112,
        vk::LEFT => 113,
        vk::RIGHT => 114,
        vk::END => 115,
        vk::DOWN => 116,
        vk::PAGE_DOWN => 117,
        vk::INSERT => 118,
        vk::DELETE => 119,
        vk::META => 133,
        vk::CONTEXT_MENU => 135,
        _ => 0,
    }
}

/// Converts a synthetic X11 keycode back into an X11 `KeySym`.
#[must_use]
pub const fn x11_keycode_to_keysym(keycode: u32, shifted: bool) -> u64 {
    let vk_code = match keycode {
        9 => vk::ESCAPE,
        10..=18 => vk::KEY_1 + (keycode - 10).cast_signed(),
        19 => vk::KEY_0,
        20 => vk::MINUS,
        21 => vk::EQUALS,
        22 => vk::BACK_SPACE,
        23 => vk::TAB,
        24 => vk::Q,
        25 => vk::W,
        26 => vk::E,
        27 => vk::R,
        28 => vk::T,
        29 => vk::Y,
        30 => vk::U,
        31 => vk::I,
        32 => vk::O,
        33 => vk::P,
        34 => vk::OPEN_BRACKET,
        35 => vk::CLOSE_BRACKET,
        36 => vk::ENTER,
        37 => vk::CONTROL,
        38 => vk::A,
        39 => vk::S,
        40 => vk::D,
        41 => vk::F,
        42 => vk::G,
        43 => vk::H,
        44 => vk::J,
        45 => vk::K,
        46 => vk::L,
        47 => vk::SEMICOLON,
        48 => vk::QUOTE,
        49 => vk::BACK_QUOTE,
        50 => vk::SHIFT,
        51 => vk::BACK_SLASH,
        52 => vk::Z,
        53 => vk::X,
        54 => vk::C,
        55 => vk::V,
        56 => vk::B,
        57 => vk::N,
        58 => vk::M,
        59 => vk::COMMA,
        60 => vk::PERIOD,
        61 => vk::SLASH,
        64 => vk::ALT,
        65 => vk::SPACE,
        66 => vk::CAPS_LOCK,
        67..=76 => vk::F1 + (keycode - 67).cast_signed(),
        77 => vk::NUM_LOCK,
        78 => vk::SCROLL_LOCK,
        95 => vk::F11,
        96 => vk::F12,
        110 => vk::HOME,
        111 => vk::UP,
        112 => vk::PAGE_UP,
        113 => vk::LEFT,
        114 => vk::RIGHT,
        115 => vk::END,
        116 => vk::DOWN,
        117 => vk::PAGE_DOWN,
        118 => vk::INSERT,
        119 => vk::DELETE,
        133 => vk::META,
        135 => vk::CONTEXT_MENU,
        _ => vk::UNDEFINED,
    };
    vk_to_x11_keysym(vk_code, shifted)
}

/// Converts a numpad `winit::keyboard::KeyCode` to its Java `KeyEvent.VK_*` constant.
#[cfg(all(feature = "native", not(target_family = "wasm")))]
const fn winit_numpad_keycode_to_vk(code: winit::keyboard::KeyCode) -> Option<i32> {
    use winit::keyboard::KeyCode;
    Some(match code {
        KeyCode::NumpadEnter => vk::ENTER,
        KeyCode::NumLock => vk::NUM_LOCK,
        KeyCode::Numpad0 => vk::NUMPAD0,
        KeyCode::Numpad1 => vk::NUMPAD1,
        KeyCode::Numpad2 => vk::NUMPAD2,
        KeyCode::Numpad3 => vk::NUMPAD3,
        KeyCode::Numpad4 => vk::NUMPAD4,
        KeyCode::Numpad5 => vk::NUMPAD5,
        KeyCode::Numpad6 => vk::NUMPAD6,
        KeyCode::Numpad7 => vk::NUMPAD7,
        KeyCode::Numpad8 => vk::NUMPAD8,
        KeyCode::Numpad9 => vk::NUMPAD9,
        KeyCode::NumpadMultiply => vk::MULTIPLY,
        KeyCode::NumpadAdd => vk::ADD,
        KeyCode::NumpadSubtract => vk::SUBTRACT,
        KeyCode::NumpadDecimal => vk::DECIMAL,
        KeyCode::NumpadDivide => vk::DIVIDE,
        _ => return None,
    })
}

/// Converts a `winit::keyboard::KeyCode` to `(java_vk, key_location)`.
#[cfg(all(feature = "native", not(target_family = "wasm")))]
#[must_use]
pub const fn winit_keycode_to_vk(code: winit::keyboard::KeyCode) -> (i32, i32) {
    use winit::keyboard::KeyCode;
    if let Some(numpad_vk) = winit_numpad_keycode_to_vk(code) {
        return (numpad_vk, vk::LOCATION_NUMPAD);
    }
    match code {
        KeyCode::Backspace => (vk::BACK_SPACE, vk::LOCATION_STANDARD),
        KeyCode::Tab => (vk::TAB, vk::LOCATION_STANDARD),
        KeyCode::Enter => (vk::ENTER, vk::LOCATION_STANDARD),
        KeyCode::ShiftLeft => (vk::SHIFT, vk::LOCATION_LEFT),
        KeyCode::ShiftRight => (vk::SHIFT, vk::LOCATION_RIGHT),
        KeyCode::ControlLeft => (vk::CONTROL, vk::LOCATION_LEFT),
        KeyCode::ControlRight => (vk::CONTROL, vk::LOCATION_RIGHT),
        KeyCode::AltLeft => (vk::ALT, vk::LOCATION_LEFT),
        KeyCode::AltRight => (vk::ALT, vk::LOCATION_RIGHT),
        KeyCode::SuperLeft => (vk::META, vk::LOCATION_LEFT),
        KeyCode::SuperRight => (vk::META, vk::LOCATION_RIGHT),
        KeyCode::Pause => (vk::PAUSE, vk::LOCATION_STANDARD),
        KeyCode::CapsLock => (vk::CAPS_LOCK, vk::LOCATION_STANDARD),
        KeyCode::Escape => (vk::ESCAPE, vk::LOCATION_STANDARD),
        KeyCode::Space => (vk::SPACE, vk::LOCATION_STANDARD),
        KeyCode::PageUp => (vk::PAGE_UP, vk::LOCATION_STANDARD),
        KeyCode::PageDown => (vk::PAGE_DOWN, vk::LOCATION_STANDARD),
        KeyCode::End => (vk::END, vk::LOCATION_STANDARD),
        KeyCode::Home => (vk::HOME, vk::LOCATION_STANDARD),
        KeyCode::ArrowLeft => (vk::LEFT, vk::LOCATION_STANDARD),
        KeyCode::ArrowUp => (vk::UP, vk::LOCATION_STANDARD),
        KeyCode::ArrowRight => (vk::RIGHT, vk::LOCATION_STANDARD),
        KeyCode::ArrowDown => (vk::DOWN, vk::LOCATION_STANDARD),
        KeyCode::Insert => (vk::INSERT, vk::LOCATION_STANDARD),
        KeyCode::Delete => (vk::DELETE, vk::LOCATION_STANDARD),
        KeyCode::PrintScreen => (vk::PRINTSCREEN, vk::LOCATION_STANDARD),
        KeyCode::ContextMenu => (vk::CONTEXT_MENU, vk::LOCATION_STANDARD),
        KeyCode::ScrollLock => (vk::SCROLL_LOCK, vk::LOCATION_STANDARD),
        KeyCode::Comma => (vk::COMMA, vk::LOCATION_STANDARD),
        KeyCode::Minus => (vk::MINUS, vk::LOCATION_STANDARD),
        KeyCode::Period => (vk::PERIOD, vk::LOCATION_STANDARD),
        KeyCode::Slash => (vk::SLASH, vk::LOCATION_STANDARD),
        KeyCode::Semicolon => (vk::SEMICOLON, vk::LOCATION_STANDARD),
        KeyCode::Equal => (vk::EQUALS, vk::LOCATION_STANDARD),
        KeyCode::BracketLeft => (vk::OPEN_BRACKET, vk::LOCATION_STANDARD),
        KeyCode::Backslash => (vk::BACK_SLASH, vk::LOCATION_STANDARD),
        KeyCode::BracketRight => (vk::CLOSE_BRACKET, vk::LOCATION_STANDARD),
        KeyCode::Backquote => (vk::BACK_QUOTE, vk::LOCATION_STANDARD),
        KeyCode::Quote => (vk::QUOTE, vk::LOCATION_STANDARD),
        KeyCode::Digit0 => (vk::KEY_0, vk::LOCATION_STANDARD),
        KeyCode::Digit1 => (vk::KEY_1, vk::LOCATION_STANDARD),
        KeyCode::Digit2 => (vk::KEY_2, vk::LOCATION_STANDARD),
        KeyCode::Digit3 => (vk::KEY_3, vk::LOCATION_STANDARD),
        KeyCode::Digit4 => (vk::KEY_4, vk::LOCATION_STANDARD),
        KeyCode::Digit5 => (vk::KEY_5, vk::LOCATION_STANDARD),
        KeyCode::Digit6 => (vk::KEY_6, vk::LOCATION_STANDARD),
        KeyCode::Digit7 => (vk::KEY_7, vk::LOCATION_STANDARD),
        KeyCode::Digit8 => (vk::KEY_8, vk::LOCATION_STANDARD),
        KeyCode::Digit9 => (vk::KEY_9, vk::LOCATION_STANDARD),
        KeyCode::KeyA => (vk::A, vk::LOCATION_STANDARD),
        KeyCode::KeyB => (vk::B, vk::LOCATION_STANDARD),
        KeyCode::KeyC => (vk::C, vk::LOCATION_STANDARD),
        KeyCode::KeyD => (vk::D, vk::LOCATION_STANDARD),
        KeyCode::KeyE => (vk::E, vk::LOCATION_STANDARD),
        KeyCode::KeyF => (vk::F, vk::LOCATION_STANDARD),
        KeyCode::KeyG => (vk::G, vk::LOCATION_STANDARD),
        KeyCode::KeyH => (vk::H, vk::LOCATION_STANDARD),
        KeyCode::KeyI => (vk::I, vk::LOCATION_STANDARD),
        KeyCode::KeyJ => (vk::J, vk::LOCATION_STANDARD),
        KeyCode::KeyK => (vk::K, vk::LOCATION_STANDARD),
        KeyCode::KeyL => (vk::L, vk::LOCATION_STANDARD),
        KeyCode::KeyM => (vk::M, vk::LOCATION_STANDARD),
        KeyCode::KeyN => (vk::N, vk::LOCATION_STANDARD),
        KeyCode::KeyO => (vk::O, vk::LOCATION_STANDARD),
        KeyCode::KeyP => (vk::P, vk::LOCATION_STANDARD),
        KeyCode::KeyQ => (vk::Q, vk::LOCATION_STANDARD),
        KeyCode::KeyR => (vk::R, vk::LOCATION_STANDARD),
        KeyCode::KeyS => (vk::S, vk::LOCATION_STANDARD),
        KeyCode::KeyT => (vk::T, vk::LOCATION_STANDARD),
        KeyCode::KeyU => (vk::U, vk::LOCATION_STANDARD),
        KeyCode::KeyV => (vk::V, vk::LOCATION_STANDARD),
        KeyCode::KeyW => (vk::W, vk::LOCATION_STANDARD),
        KeyCode::KeyX => (vk::X, vk::LOCATION_STANDARD),
        KeyCode::KeyY => (vk::Y, vk::LOCATION_STANDARD),
        KeyCode::KeyZ => (vk::Z, vk::LOCATION_STANDARD),
        KeyCode::F1 => (vk::F1, vk::LOCATION_STANDARD),
        KeyCode::F2 => (vk::F2, vk::LOCATION_STANDARD),
        KeyCode::F3 => (vk::F3, vk::LOCATION_STANDARD),
        KeyCode::F4 => (vk::F4, vk::LOCATION_STANDARD),
        KeyCode::F5 => (vk::F5, vk::LOCATION_STANDARD),
        KeyCode::F6 => (vk::F6, vk::LOCATION_STANDARD),
        KeyCode::F7 => (vk::F7, vk::LOCATION_STANDARD),
        KeyCode::F8 => (vk::F8, vk::LOCATION_STANDARD),
        KeyCode::F9 => (vk::F9, vk::LOCATION_STANDARD),
        KeyCode::F10 => (vk::F10, vk::LOCATION_STANDARD),
        KeyCode::F11 => (vk::F11, vk::LOCATION_STANDARD),
        KeyCode::F12 => (vk::F12, vk::LOCATION_STANDARD),
        _ => (vk::UNDEFINED, vk::LOCATION_UNKNOWN),
    }
}

/// Maps a Linux `evdev` `KEY_*` scancode to `(vk_code, key_location, unshifted_char, shifted_char)`.
///
/// Also used by software X11 (`x11-soft`), where standard Xorg evdev keycodes are `scancode + 8`.
#[must_use]
pub const fn linux_key_to_vk(code: u16) -> Option<(i32, i32, Option<char>, Option<char>)> {
    use vk::{
        A, ALT, B, BACK_QUOTE, BACK_SLASH, BACK_SPACE, C, CAPS_LOCK, CLOSE_BRACKET, COMMA, CONTROL,
        D, DELETE, DOWN, E, END, ENTER, EQUALS, ESCAPE, F, F1, F2, F3, F4, F5, F6, F7, F8, F9, F10,
        F11, F12, G, H, HOME, I, INSERT, J, K, KEY_0, KEY_1, KEY_2, KEY_3, KEY_4, KEY_5, KEY_6,
        KEY_7, KEY_8, KEY_9, L, LEFT, LOCATION_LEFT, LOCATION_NUMPAD, LOCATION_RIGHT,
        LOCATION_STANDARD, M, META, MINUS, N, O, OPEN_BRACKET, P, PAGE_DOWN, PAGE_UP, PAUSE,
        PERIOD, Q, QUOTE, R, RIGHT, S, SEMICOLON, SHIFT, SLASH, SPACE, T, TAB, U, UP, V, W, X, Y,
        Z,
    };
    let entry = match code {
        1 => (ESCAPE, LOCATION_STANDARD, Some('\x1B'), Some('\x1B')),
        2 => (KEY_1, LOCATION_STANDARD, Some('1'), Some('!')),
        3 => (KEY_2, LOCATION_STANDARD, Some('2'), Some('@')),
        4 => (KEY_3, LOCATION_STANDARD, Some('3'), Some('#')),
        5 => (KEY_4, LOCATION_STANDARD, Some('4'), Some('$')),
        6 => (KEY_5, LOCATION_STANDARD, Some('5'), Some('%')),
        7 => (KEY_6, LOCATION_STANDARD, Some('6'), Some('^')),
        8 => (KEY_7, LOCATION_STANDARD, Some('7'), Some('&')),
        9 => (KEY_8, LOCATION_STANDARD, Some('8'), Some('*')),
        10 => (KEY_9, LOCATION_STANDARD, Some('9'), Some('(')),
        11 => (KEY_0, LOCATION_STANDARD, Some('0'), Some(')')),
        12 => (MINUS, LOCATION_STANDARD, Some('-'), Some('_')),
        13 => (EQUALS, LOCATION_STANDARD, Some('='), Some('+')),
        14 => (BACK_SPACE, LOCATION_STANDARD, Some('\x08'), Some('\x08')),
        15 => (TAB, LOCATION_STANDARD, Some('\t'), Some('\t')),
        16 => (Q, LOCATION_STANDARD, Some('q'), Some('Q')),
        17 => (W, LOCATION_STANDARD, Some('w'), Some('W')),
        18 => (E, LOCATION_STANDARD, Some('e'), Some('E')),
        19 => (R, LOCATION_STANDARD, Some('r'), Some('R')),
        20 => (T, LOCATION_STANDARD, Some('t'), Some('T')),
        21 => (Y, LOCATION_STANDARD, Some('y'), Some('Y')),
        22 => (U, LOCATION_STANDARD, Some('u'), Some('U')),
        23 => (I, LOCATION_STANDARD, Some('i'), Some('I')),
        24 => (O, LOCATION_STANDARD, Some('o'), Some('O')),
        25 => (P, LOCATION_STANDARD, Some('p'), Some('P')),
        26 => (OPEN_BRACKET, LOCATION_STANDARD, Some('['), Some('{')),
        27 => (CLOSE_BRACKET, LOCATION_STANDARD, Some(']'), Some('}')),
        28 => (ENTER, LOCATION_STANDARD, Some('\n'), Some('\n')),
        29 => (CONTROL, LOCATION_LEFT, None, None),
        30 => (A, LOCATION_STANDARD, Some('a'), Some('A')),
        31 => (S, LOCATION_STANDARD, Some('s'), Some('S')),
        32 => (D, LOCATION_STANDARD, Some('d'), Some('D')),
        33 => (F, LOCATION_STANDARD, Some('f'), Some('F')),
        34 => (G, LOCATION_STANDARD, Some('g'), Some('G')),
        35 => (H, LOCATION_STANDARD, Some('h'), Some('H')),
        36 => (J, LOCATION_STANDARD, Some('j'), Some('J')),
        37 => (K, LOCATION_STANDARD, Some('k'), Some('K')),
        38 => (L, LOCATION_STANDARD, Some('l'), Some('L')),
        39 => (SEMICOLON, LOCATION_STANDARD, Some(';'), Some(':')),
        40 => (QUOTE, LOCATION_STANDARD, Some('\''), Some('"')),
        41 => (BACK_QUOTE, LOCATION_STANDARD, Some('`'), Some('~')),
        42 => (SHIFT, LOCATION_LEFT, None, None),
        43 => (BACK_SLASH, LOCATION_STANDARD, Some('\\'), Some('|')),
        44 => (Z, LOCATION_STANDARD, Some('z'), Some('Z')),
        45 => (X, LOCATION_STANDARD, Some('x'), Some('X')),
        46 => (C, LOCATION_STANDARD, Some('c'), Some('C')),
        47 => (V, LOCATION_STANDARD, Some('v'), Some('V')),
        48 => (B, LOCATION_STANDARD, Some('b'), Some('B')),
        49 => (N, LOCATION_STANDARD, Some('n'), Some('N')),
        50 => (M, LOCATION_STANDARD, Some('m'), Some('M')),
        51 => (COMMA, LOCATION_STANDARD, Some(','), Some('<')),
        52 => (PERIOD, LOCATION_STANDARD, Some('.'), Some('>')),
        53 => (SLASH, LOCATION_STANDARD, Some('/'), Some('?')),
        54 => (SHIFT, LOCATION_RIGHT, None, None),
        56 => (ALT, LOCATION_LEFT, None, None),
        57 => (SPACE, LOCATION_STANDARD, Some(' '), Some(' ')),
        58 => (CAPS_LOCK, LOCATION_STANDARD, None, None),
        59 => (F1, LOCATION_STANDARD, None, None),
        60 => (F2, LOCATION_STANDARD, None, None),
        61 => (F3, LOCATION_STANDARD, None, None),
        62 => (F4, LOCATION_STANDARD, None, None),
        63 => (F5, LOCATION_STANDARD, None, None),
        64 => (F6, LOCATION_STANDARD, None, None),
        65 => (F7, LOCATION_STANDARD, None, None),
        66 => (F8, LOCATION_STANDARD, None, None),
        67 => (F9, LOCATION_STANDARD, None, None),
        68 => (F10, LOCATION_STANDARD, None, None),
        87 => (F11, LOCATION_STANDARD, None, None),
        88 => (F12, LOCATION_STANDARD, None, None),
        96 => (ENTER, LOCATION_NUMPAD, Some('\n'), Some('\n')),
        97 => (CONTROL, LOCATION_RIGHT, None, None),
        100 => (ALT, LOCATION_RIGHT, None, None),
        102 => (HOME, LOCATION_STANDARD, None, None),
        103 => (UP, LOCATION_STANDARD, None, None),
        104 => (PAGE_UP, LOCATION_STANDARD, None, None),
        105 => (LEFT, LOCATION_STANDARD, None, None),
        106 => (RIGHT, LOCATION_STANDARD, None, None),
        107 => (END, LOCATION_STANDARD, None, None),
        108 => (DOWN, LOCATION_STANDARD, None, None),
        109 => (PAGE_DOWN, LOCATION_STANDARD, None, None),
        110 => (INSERT, LOCATION_STANDARD, None, None),
        111 => (DELETE, LOCATION_STANDARD, Some('\x7F'), Some('\x7F')),
        119 => (PAUSE, LOCATION_STANDARD, None, None),
        125 => (META, LOCATION_LEFT, None, None),
        126 => (META, LOCATION_RIGHT, None, None),
        _ => return None,
    };
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_char_to_vk_all_ascii_and_fallback() {
        let cases = [
            ('\n', vk::ENTER),
            ('\r', vk::ENTER),
            ('\t', vk::TAB),
            ('\x08', vk::BACK_SPACE),
            ('\x1B', vk::ESCAPE),
            ('\x7F', vk::DELETE),
            (' ', vk::SPACE),
            (',', vk::COMMA),
            ('<', vk::COMMA),
            ('-', vk::MINUS),
            ('_', vk::MINUS),
            ('.', vk::PERIOD),
            ('>', vk::PERIOD),
            ('/', vk::SLASH),
            ('?', vk::SLASH),
            (';', vk::SEMICOLON),
            (':', vk::SEMICOLON),
            ('=', vk::EQUALS),
            ('+', vk::EQUALS),
            ('[', vk::OPEN_BRACKET),
            ('{', vk::OPEN_BRACKET),
            ('\\', vk::BACK_SLASH),
            ('|', vk::BACK_SLASH),
            (']', vk::CLOSE_BRACKET),
            ('}', vk::CLOSE_BRACKET),
            ('`', vk::BACK_QUOTE),
            ('~', vk::BACK_QUOTE),
            ('\'', vk::QUOTE),
            ('"', vk::QUOTE),
            ('!', vk::KEY_1),
            ('@', vk::KEY_2),
            ('#', vk::KEY_3),
            ('$', vk::KEY_4),
            ('%', vk::KEY_5),
            ('^', vk::KEY_6),
            ('&', vk::KEY_7),
            ('*', vk::KEY_8),
            ('(', vk::KEY_9),
            (')', vk::KEY_0),
            ('\0', vk::UNDEFINED),
            ('é', vk::UNDEFINED),
        ];
        for (ch, expected) in cases {
            assert_eq!(char_to_vk(ch), expected, "char={ch:?}");
        }
        for offset in 0..26 {
            let lower = char::from(b'a' + u8::try_from(offset).unwrap_or(0));
            let upper = char::from(b'A' + u8::try_from(offset).unwrap_or(0));
            assert_eq!(char_to_vk(lower), vk::A + offset);
            assert_eq!(char_to_vk(upper), vk::A + offset);
        }
        for offset in 0..10 {
            let digit = char::from(b'0' + u8::try_from(offset).unwrap_or(0));
            assert_eq!(char_to_vk(digit), vk::KEY_0 + offset);
        }
    }

    #[test]
    fn test_dom_code_mapping_exhaustive() {
        let cases = [
            ("Backspace", (vk::BACK_SPACE, vk::LOCATION_STANDARD)),
            ("Tab", (vk::TAB, vk::LOCATION_STANDARD)),
            ("Enter", (vk::ENTER, vk::LOCATION_STANDARD)),
            ("NumpadEnter", (vk::ENTER, vk::LOCATION_NUMPAD)),
            ("ShiftLeft", (vk::SHIFT, vk::LOCATION_LEFT)),
            ("ShiftRight", (vk::SHIFT, vk::LOCATION_RIGHT)),
            ("ControlLeft", (vk::CONTROL, vk::LOCATION_LEFT)),
            ("ControlRight", (vk::CONTROL, vk::LOCATION_RIGHT)),
            ("AltLeft", (vk::ALT, vk::LOCATION_LEFT)),
            ("AltRight", (vk::ALT, vk::LOCATION_RIGHT)),
            ("MetaLeft", (vk::META, vk::LOCATION_LEFT)),
            ("OSLeft", (vk::META, vk::LOCATION_LEFT)),
            ("MetaRight", (vk::META, vk::LOCATION_RIGHT)),
            ("OSRight", (vk::META, vk::LOCATION_RIGHT)),
            ("Pause", (vk::PAUSE, vk::LOCATION_STANDARD)),
            ("CapsLock", (vk::CAPS_LOCK, vk::LOCATION_STANDARD)),
            ("Escape", (vk::ESCAPE, vk::LOCATION_STANDARD)),
            ("Space", (vk::SPACE, vk::LOCATION_STANDARD)),
            ("PageUp", (vk::PAGE_UP, vk::LOCATION_STANDARD)),
            ("PageDown", (vk::PAGE_DOWN, vk::LOCATION_STANDARD)),
            ("End", (vk::END, vk::LOCATION_STANDARD)),
            ("Home", (vk::HOME, vk::LOCATION_STANDARD)),
            ("ArrowLeft", (vk::LEFT, vk::LOCATION_STANDARD)),
            ("ArrowUp", (vk::UP, vk::LOCATION_STANDARD)),
            ("ArrowRight", (vk::RIGHT, vk::LOCATION_STANDARD)),
            ("ArrowDown", (vk::DOWN, vk::LOCATION_STANDARD)),
            ("Insert", (vk::INSERT, vk::LOCATION_STANDARD)),
            ("Delete", (vk::DELETE, vk::LOCATION_STANDARD)),
            ("PrintScreen", (vk::PRINTSCREEN, vk::LOCATION_STANDARD)),
            ("ContextMenu", (vk::CONTEXT_MENU, vk::LOCATION_STANDARD)),
            ("NumLock", (vk::NUM_LOCK, vk::LOCATION_NUMPAD)),
            ("ScrollLock", (vk::SCROLL_LOCK, vk::LOCATION_STANDARD)),
            ("Comma", (vk::COMMA, vk::LOCATION_STANDARD)),
            ("Minus", (vk::MINUS, vk::LOCATION_STANDARD)),
            ("Period", (vk::PERIOD, vk::LOCATION_STANDARD)),
            ("Slash", (vk::SLASH, vk::LOCATION_STANDARD)),
            ("Semicolon", (vk::SEMICOLON, vk::LOCATION_STANDARD)),
            ("Equal", (vk::EQUALS, vk::LOCATION_STANDARD)),
            ("BracketLeft", (vk::OPEN_BRACKET, vk::LOCATION_STANDARD)),
            ("Backslash", (vk::BACK_SLASH, vk::LOCATION_STANDARD)),
            ("BracketRight", (vk::CLOSE_BRACKET, vk::LOCATION_STANDARD)),
            ("Backquote", (vk::BACK_QUOTE, vk::LOCATION_STANDARD)),
            ("Quote", (vk::QUOTE, vk::LOCATION_STANDARD)),
            ("Numpad0", (vk::NUMPAD0, vk::LOCATION_NUMPAD)),
            ("Numpad1", (vk::NUMPAD1, vk::LOCATION_NUMPAD)),
            ("Numpad2", (vk::NUMPAD2, vk::LOCATION_NUMPAD)),
            ("Numpad3", (vk::NUMPAD3, vk::LOCATION_NUMPAD)),
            ("Numpad4", (vk::NUMPAD4, vk::LOCATION_NUMPAD)),
            ("Numpad5", (vk::NUMPAD5, vk::LOCATION_NUMPAD)),
            ("Numpad6", (vk::NUMPAD6, vk::LOCATION_NUMPAD)),
            ("Numpad7", (vk::NUMPAD7, vk::LOCATION_NUMPAD)),
            ("Numpad8", (vk::NUMPAD8, vk::LOCATION_NUMPAD)),
            ("Numpad9", (vk::NUMPAD9, vk::LOCATION_NUMPAD)),
            ("NumpadMultiply", (vk::MULTIPLY, vk::LOCATION_NUMPAD)),
            ("NumpadAdd", (vk::ADD, vk::LOCATION_NUMPAD)),
            ("NumpadSubtract", (vk::SUBTRACT, vk::LOCATION_NUMPAD)),
            ("NumpadDecimal", (vk::DECIMAL, vk::LOCATION_NUMPAD)),
            ("NumpadDivide", (vk::DIVIDE, vk::LOCATION_NUMPAD)),
            ("F1", (vk::F1, vk::LOCATION_STANDARD)),
            ("F2", (vk::F2, vk::LOCATION_STANDARD)),
            ("F3", (vk::F3, vk::LOCATION_STANDARD)),
            ("F4", (vk::F4, vk::LOCATION_STANDARD)),
            ("F5", (vk::F5, vk::LOCATION_STANDARD)),
            ("F6", (vk::F6, vk::LOCATION_STANDARD)),
            ("F7", (vk::F7, vk::LOCATION_STANDARD)),
            ("F8", (vk::F8, vk::LOCATION_STANDARD)),
            ("F9", (vk::F9, vk::LOCATION_STANDARD)),
            ("F10", (vk::F10, vk::LOCATION_STANDARD)),
            ("F11", (vk::F11, vk::LOCATION_STANDARD)),
            ("F12", (vk::F12, vk::LOCATION_STANDARD)),
            ("KeyA", (vk::A, vk::LOCATION_STANDARD)),
            ("KeyZ", (vk::Z, vk::LOCATION_STANDARD)),
            ("Digit0", (vk::KEY_0, vk::LOCATION_STANDARD)),
            ("Digit7", (vk::KEY_7, vk::LOCATION_STANDARD)),
            ("Key", (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
            ("KeyAB", (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
            ("Keya", (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
            ("Digit", (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
            ("Digit12", (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
            ("DigitA", (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
            ("Unrecognized", (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
        ];
        for (code, expected) in cases {
            assert_eq!(dom_code_to_vk(code), expected, "code={code}");
        }
    }

    #[test]
    fn test_vk_to_x11_keysym_exhaustive() {
        let cases = [
            (vk::BACK_SPACE, 0xFF08u64),
            (vk::TAB, 0xFF09),
            (vk::ENTER, 0xFF0D),
            (vk::PAUSE, 0xFF13),
            (vk::SCROLL_LOCK, 0xFF14),
            (vk::ESCAPE, 0xFF1B),
            (vk::DELETE, 0xFFFF),
            (vk::HOME, 0xFF50),
            (vk::LEFT, 0xFF51),
            (vk::UP, 0xFF52),
            (vk::RIGHT, 0xFF53),
            (vk::DOWN, 0xFF54),
            (vk::PAGE_UP, 0xFF55),
            (vk::PAGE_DOWN, 0xFF56),
            (vk::END, 0xFF57),
            (vk::PRINTSCREEN, 0xFF61),
            (vk::INSERT, 0xFF63),
            (vk::CONTEXT_MENU, 0xFF67),
            (vk::NUM_LOCK, 0xFF7F),
            (vk::SHIFT, 0xFFE1),
            (vk::CONTROL, 0xFFE3),
            (vk::CAPS_LOCK, 0xFFE5),
            (vk::META, 0xFFE7),
            (vk::ALT, 0xFFE9),
            (vk::ALT_GRAPH, 0xFE03),
            (vk::SPACE, 0x0020),
            (vk::F1, 0xFFBE),
            (vk::F12, 0xFFC9),
            (vk::KEY_0, 0x0030),
            (vk::KEY_9, 0x0039),
            (vk::NUMPAD0, 0xFFB0),
            (vk::NUMPAD9, 0xFFB9),
            (vk::MULTIPLY, 0xFFAA),
            (vk::ADD, 0xFFAB),
            (vk::SUBTRACT, 0xFFAD),
            (vk::DECIMAL, 0xFFAE),
            (vk::DIVIDE, 0xFFAF),
            (vk::COMMA, 0x002C),
            (vk::MINUS, 0x002D),
            (vk::PERIOD, 0x002E),
            (vk::SLASH, 0x002F),
            (vk::SEMICOLON, 0x003B),
            (vk::EQUALS, 0x003D),
            (vk::OPEN_BRACKET, 0x005B),
            (vk::BACK_SLASH, 0x005C),
            (vk::CLOSE_BRACKET, 0x005D),
            (vk::BACK_QUOTE, 0x0060),
            (vk::QUOTE, 0x0027),
            (vk::UNDEFINED, 0),
        ];
        for (code, expected) in cases {
            assert_eq!(vk_to_x11_keysym(code, false), expected, "vk={code:#X}");
        }
        for offset in 0..26 {
            assert_eq!(
                vk_to_x11_keysym(vk::A + offset, false),
                u64::from(b'a') + u64::try_from(offset).unwrap_or(0)
            );
            assert_eq!(
                vk_to_x11_keysym(vk::A + offset, true),
                u64::from(b'A') + u64::try_from(offset).unwrap_or(0)
            );
        }
    }

    #[test]
    fn test_x11_keycode_roundtrip_exhaustive() {
        let all_vks = [
            vk::ESCAPE,
            vk::KEY_1,
            vk::KEY_2,
            vk::KEY_3,
            vk::KEY_4,
            vk::KEY_5,
            vk::KEY_6,
            vk::KEY_7,
            vk::KEY_8,
            vk::KEY_9,
            vk::KEY_0,
            vk::MINUS,
            vk::EQUALS,
            vk::BACK_SPACE,
            vk::TAB,
            vk::Q,
            vk::W,
            vk::E,
            vk::R,
            vk::T,
            vk::Y,
            vk::U,
            vk::I,
            vk::O,
            vk::P,
            vk::OPEN_BRACKET,
            vk::CLOSE_BRACKET,
            vk::ENTER,
            vk::CONTROL,
            vk::A,
            vk::S,
            vk::D,
            vk::F,
            vk::G,
            vk::H,
            vk::J,
            vk::K,
            vk::L,
            vk::SEMICOLON,
            vk::QUOTE,
            vk::BACK_QUOTE,
            vk::SHIFT,
            vk::BACK_SLASH,
            vk::Z,
            vk::X,
            vk::C,
            vk::V,
            vk::B,
            vk::N,
            vk::M,
            vk::COMMA,
            vk::PERIOD,
            vk::SLASH,
            vk::ALT,
            vk::SPACE,
            vk::CAPS_LOCK,
            vk::F1,
            vk::F2,
            vk::F3,
            vk::F4,
            vk::F5,
            vk::F6,
            vk::F7,
            vk::F8,
            vk::F9,
            vk::F10,
            vk::NUM_LOCK,
            vk::SCROLL_LOCK,
            vk::F11,
            vk::F12,
            vk::HOME,
            vk::UP,
            vk::PAGE_UP,
            vk::LEFT,
            vk::RIGHT,
            vk::END,
            vk::DOWN,
            vk::PAGE_DOWN,
            vk::INSERT,
            vk::DELETE,
            vk::META,
            vk::CONTEXT_MENU,
        ];
        for code in all_vks {
            let kc = vk_to_x11_keycode(code);
            assert_ne!(kc, 0, "expected non-zero keycode for vk={code:#X}");
            assert_eq!(
                x11_keycode_to_keysym(kc, false),
                vk_to_x11_keysym(code, false)
            );
            assert_eq!(
                x11_keycode_to_keysym(kc, true),
                vk_to_x11_keysym(code, true)
            );
        }
        assert_eq!(vk_to_x11_keycode(vk::UNDEFINED), 0);
        assert_eq!(x11_keycode_to_keysym(0, false), 0);
        assert_eq!(x11_keycode_to_keysym(255, true), 0);
    }

    #[cfg(all(feature = "native", not(target_family = "wasm")))]
    #[test]
    fn test_winit_keycode_to_vk_numpad_and_navigation() {
        use winit::keyboard::KeyCode;

        let cases = [
            (KeyCode::NumpadEnter, (vk::ENTER, vk::LOCATION_NUMPAD)),
            (KeyCode::NumLock, (vk::NUM_LOCK, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad0, (vk::NUMPAD0, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad1, (vk::NUMPAD1, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad2, (vk::NUMPAD2, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad3, (vk::NUMPAD3, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad4, (vk::NUMPAD4, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad5, (vk::NUMPAD5, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad6, (vk::NUMPAD6, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad7, (vk::NUMPAD7, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad8, (vk::NUMPAD8, vk::LOCATION_NUMPAD)),
            (KeyCode::Numpad9, (vk::NUMPAD9, vk::LOCATION_NUMPAD)),
            (KeyCode::NumpadMultiply, (vk::MULTIPLY, vk::LOCATION_NUMPAD)),
            (KeyCode::NumpadAdd, (vk::ADD, vk::LOCATION_NUMPAD)),
            (KeyCode::NumpadSubtract, (vk::SUBTRACT, vk::LOCATION_NUMPAD)),
            (KeyCode::NumpadDecimal, (vk::DECIMAL, vk::LOCATION_NUMPAD)),
            (KeyCode::NumpadDivide, (vk::DIVIDE, vk::LOCATION_NUMPAD)),
            (KeyCode::Backspace, (vk::BACK_SPACE, vk::LOCATION_STANDARD)),
            (KeyCode::Tab, (vk::TAB, vk::LOCATION_STANDARD)),
            (KeyCode::Enter, (vk::ENTER, vk::LOCATION_STANDARD)),
            (KeyCode::ShiftLeft, (vk::SHIFT, vk::LOCATION_LEFT)),
            (KeyCode::ShiftRight, (vk::SHIFT, vk::LOCATION_RIGHT)),
            (KeyCode::ControlLeft, (vk::CONTROL, vk::LOCATION_LEFT)),
            (KeyCode::ControlRight, (vk::CONTROL, vk::LOCATION_RIGHT)),
            (KeyCode::AltLeft, (vk::ALT, vk::LOCATION_LEFT)),
            (KeyCode::AltRight, (vk::ALT, vk::LOCATION_RIGHT)),
            (KeyCode::SuperLeft, (vk::META, vk::LOCATION_LEFT)),
            (KeyCode::SuperRight, (vk::META, vk::LOCATION_RIGHT)),
            (KeyCode::Pause, (vk::PAUSE, vk::LOCATION_STANDARD)),
            (KeyCode::CapsLock, (vk::CAPS_LOCK, vk::LOCATION_STANDARD)),
            (KeyCode::Escape, (vk::ESCAPE, vk::LOCATION_STANDARD)),
            (KeyCode::Space, (vk::SPACE, vk::LOCATION_STANDARD)),
            (KeyCode::PageUp, (vk::PAGE_UP, vk::LOCATION_STANDARD)),
            (KeyCode::PageDown, (vk::PAGE_DOWN, vk::LOCATION_STANDARD)),
            (KeyCode::End, (vk::END, vk::LOCATION_STANDARD)),
            (KeyCode::Home, (vk::HOME, vk::LOCATION_STANDARD)),
            (KeyCode::ArrowLeft, (vk::LEFT, vk::LOCATION_STANDARD)),
            (KeyCode::ArrowUp, (vk::UP, vk::LOCATION_STANDARD)),
            (KeyCode::ArrowRight, (vk::RIGHT, vk::LOCATION_STANDARD)),
            (KeyCode::ArrowDown, (vk::DOWN, vk::LOCATION_STANDARD)),
            (KeyCode::Insert, (vk::INSERT, vk::LOCATION_STANDARD)),
            (KeyCode::Delete, (vk::DELETE, vk::LOCATION_STANDARD)),
            (
                KeyCode::PrintScreen,
                (vk::PRINTSCREEN, vk::LOCATION_STANDARD),
            ),
            (
                KeyCode::ContextMenu,
                (vk::CONTEXT_MENU, vk::LOCATION_STANDARD),
            ),
            (
                KeyCode::ScrollLock,
                (vk::SCROLL_LOCK, vk::LOCATION_STANDARD),
            ),
            (KeyCode::Comma, (vk::COMMA, vk::LOCATION_STANDARD)),
            (KeyCode::Minus, (vk::MINUS, vk::LOCATION_STANDARD)),
            (KeyCode::Period, (vk::PERIOD, vk::LOCATION_STANDARD)),
            (KeyCode::Slash, (vk::SLASH, vk::LOCATION_STANDARD)),
            (KeyCode::Semicolon, (vk::SEMICOLON, vk::LOCATION_STANDARD)),
            (KeyCode::Equal, (vk::EQUALS, vk::LOCATION_STANDARD)),
            (
                KeyCode::BracketLeft,
                (vk::OPEN_BRACKET, vk::LOCATION_STANDARD),
            ),
            (KeyCode::Backslash, (vk::BACK_SLASH, vk::LOCATION_STANDARD)),
            (
                KeyCode::BracketRight,
                (vk::CLOSE_BRACKET, vk::LOCATION_STANDARD),
            ),
            (KeyCode::Backquote, (vk::BACK_QUOTE, vk::LOCATION_STANDARD)),
            (KeyCode::Quote, (vk::QUOTE, vk::LOCATION_STANDARD)),
        ];
        for (code, expected) in cases {
            assert_eq!(winit_keycode_to_vk(code), expected, "code={code:?}");
        }
    }

    #[cfg(all(feature = "native", not(target_family = "wasm")))]
    #[test]
    fn test_winit_keycode_to_vk_alphanumeric_and_function() {
        use winit::keyboard::KeyCode;

        let cases = [
            (KeyCode::Digit0, (vk::KEY_0, vk::LOCATION_STANDARD)),
            (KeyCode::Digit1, (vk::KEY_1, vk::LOCATION_STANDARD)),
            (KeyCode::Digit2, (vk::KEY_2, vk::LOCATION_STANDARD)),
            (KeyCode::Digit3, (vk::KEY_3, vk::LOCATION_STANDARD)),
            (KeyCode::Digit4, (vk::KEY_4, vk::LOCATION_STANDARD)),
            (KeyCode::Digit5, (vk::KEY_5, vk::LOCATION_STANDARD)),
            (KeyCode::Digit6, (vk::KEY_6, vk::LOCATION_STANDARD)),
            (KeyCode::Digit7, (vk::KEY_7, vk::LOCATION_STANDARD)),
            (KeyCode::Digit8, (vk::KEY_8, vk::LOCATION_STANDARD)),
            (KeyCode::Digit9, (vk::KEY_9, vk::LOCATION_STANDARD)),
            (KeyCode::KeyA, (vk::A, vk::LOCATION_STANDARD)),
            (KeyCode::KeyB, (vk::B, vk::LOCATION_STANDARD)),
            (KeyCode::KeyC, (vk::C, vk::LOCATION_STANDARD)),
            (KeyCode::KeyD, (vk::D, vk::LOCATION_STANDARD)),
            (KeyCode::KeyE, (vk::E, vk::LOCATION_STANDARD)),
            (KeyCode::KeyF, (vk::F, vk::LOCATION_STANDARD)),
            (KeyCode::KeyG, (vk::G, vk::LOCATION_STANDARD)),
            (KeyCode::KeyH, (vk::H, vk::LOCATION_STANDARD)),
            (KeyCode::KeyI, (vk::I, vk::LOCATION_STANDARD)),
            (KeyCode::KeyJ, (vk::J, vk::LOCATION_STANDARD)),
            (KeyCode::KeyK, (vk::K, vk::LOCATION_STANDARD)),
            (KeyCode::KeyL, (vk::L, vk::LOCATION_STANDARD)),
            (KeyCode::KeyM, (vk::M, vk::LOCATION_STANDARD)),
            (KeyCode::KeyN, (vk::N, vk::LOCATION_STANDARD)),
            (KeyCode::KeyO, (vk::O, vk::LOCATION_STANDARD)),
            (KeyCode::KeyP, (vk::P, vk::LOCATION_STANDARD)),
            (KeyCode::KeyQ, (vk::Q, vk::LOCATION_STANDARD)),
            (KeyCode::KeyR, (vk::R, vk::LOCATION_STANDARD)),
            (KeyCode::KeyS, (vk::S, vk::LOCATION_STANDARD)),
            (KeyCode::KeyT, (vk::T, vk::LOCATION_STANDARD)),
            (KeyCode::KeyU, (vk::U, vk::LOCATION_STANDARD)),
            (KeyCode::KeyV, (vk::V, vk::LOCATION_STANDARD)),
            (KeyCode::KeyW, (vk::W, vk::LOCATION_STANDARD)),
            (KeyCode::KeyX, (vk::X, vk::LOCATION_STANDARD)),
            (KeyCode::KeyY, (vk::Y, vk::LOCATION_STANDARD)),
            (KeyCode::KeyZ, (vk::Z, vk::LOCATION_STANDARD)),
            (KeyCode::F1, (vk::F1, vk::LOCATION_STANDARD)),
            (KeyCode::F2, (vk::F2, vk::LOCATION_STANDARD)),
            (KeyCode::F3, (vk::F3, vk::LOCATION_STANDARD)),
            (KeyCode::F4, (vk::F4, vk::LOCATION_STANDARD)),
            (KeyCode::F5, (vk::F5, vk::LOCATION_STANDARD)),
            (KeyCode::F6, (vk::F6, vk::LOCATION_STANDARD)),
            (KeyCode::F7, (vk::F7, vk::LOCATION_STANDARD)),
            (KeyCode::F8, (vk::F8, vk::LOCATION_STANDARD)),
            (KeyCode::F9, (vk::F9, vk::LOCATION_STANDARD)),
            (KeyCode::F10, (vk::F10, vk::LOCATION_STANDARD)),
            (KeyCode::F11, (vk::F11, vk::LOCATION_STANDARD)),
            (KeyCode::F12, (vk::F12, vk::LOCATION_STANDARD)),
            (KeyCode::F13, (vk::UNDEFINED, vk::LOCATION_UNKNOWN)),
        ];
        for (code, expected) in cases {
            assert_eq!(winit_keycode_to_vk(code), expected, "code={code:?}");
        }
    }
}
