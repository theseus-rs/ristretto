use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Modifiers, Parameters, Result, Thread};
use std::sync::Arc;

/// Cocoa `NSEventModifierFlags` bitmasks.
pub(crate) const NS_ALPHA_SHIFT_KEY_MASK: i32 = 1 << 16;
pub(crate) const NS_SHIFT_KEY_MASK: i32 = 1 << 17;
pub(crate) const NS_CONTROL_KEY_MASK: i32 = 1 << 18;
pub(crate) const NS_ALTERNATE_KEY_MASK: i32 = 1 << 19;
pub(crate) const NS_COMMAND_KEY_MASK: i32 = 1 << 20;

/// Button-down masks carried alongside NS modifier flags for mouse events.
pub(crate) const NS_BUTTON1_MASK: i32 = 1 << 10;
pub(crate) const NS_BUTTON2_MASK: i32 = 1 << 11;
pub(crate) const NS_BUTTON3_MASK: i32 = 1 << 12;

/// Java `InputEvent` extended modifier masks.
const JAVA_SHIFT_DOWN_MASK: i32 = 1 << 6;
const JAVA_CTRL_DOWN_MASK: i32 = 1 << 7;
const JAVA_META_DOWN_MASK: i32 = 1 << 8;
const JAVA_ALT_DOWN_MASK: i32 = 1 << 9;
const JAVA_BUTTON1_DOWN_MASK: i32 = 1 << 10;
const JAVA_BUTTON2_DOWN_MASK: i32 = 1 << 11;
const JAVA_BUTTON3_DOWN_MASK: i32 = 1 << 12;

/// Java `KeyEvent` constants.
const KEY_PRESSED: i32 = 401;
const KEY_RELEASED: i32 = 402;
const KEY_LOCATION_STANDARD: i32 = 1;
const KEY_LOCATION_LEFT: i32 = 2;
const KEY_LOCATION_RIGHT: i32 = 3;
const KEY_LOCATION_NUMPAD: i32 = 4;
const CHAR_UNDEFINED: i32 = 0xFFFF;

/// Converts unified [`Modifiers`] to Cocoa `NSEventModifierFlags` (preserving mouse button bits).
#[must_use]
pub(crate) const fn modifiers_to_ns_flags(mods: Modifiers) -> i32 {
    let mut flags = 0i32;
    if mods.contains(Modifiers::CAPS_LOCK) {
        flags |= NS_ALPHA_SHIFT_KEY_MASK;
    }
    if mods.contains(Modifiers::SHIFT) {
        flags |= NS_SHIFT_KEY_MASK;
    }
    if mods.contains(Modifiers::CTRL) {
        flags |= NS_CONTROL_KEY_MASK;
    }
    if mods.contains(Modifiers::ALT) || mods.contains(Modifiers::ALT_GRAPH) {
        flags |= NS_ALTERNATE_KEY_MASK;
    }
    if mods.contains(Modifiers::META) {
        flags |= NS_COMMAND_KEY_MASK;
    }
    if mods.contains(Modifiers::BUTTON1) {
        flags |= NS_BUTTON1_MASK;
    }
    if mods.contains(Modifiers::BUTTON2) {
        flags |= NS_BUTTON2_MASK;
    }
    if mods.contains(Modifiers::BUTTON3) {
        flags |= NS_BUTTON3_MASK;
    }
    flags
}

/// Converts Cocoa `NSEventModifierFlags` into Java `InputEvent` extended modifier masks.
#[must_use]
pub(crate) const fn ns_flags_to_java_modifiers(flags: i32) -> i32 {
    let mut mods = 0i32;
    if (flags & NS_SHIFT_KEY_MASK) != 0 {
        mods |= JAVA_SHIFT_DOWN_MASK;
    }
    if (flags & NS_CONTROL_KEY_MASK) != 0 {
        mods |= JAVA_CTRL_DOWN_MASK;
    }
    if (flags & NS_ALTERNATE_KEY_MASK) != 0 {
        mods |= JAVA_ALT_DOWN_MASK;
    }
    if (flags & NS_COMMAND_KEY_MASK) != 0 {
        mods |= JAVA_META_DOWN_MASK;
    }
    if (flags & NS_BUTTON1_MASK) != 0 {
        mods |= JAVA_BUTTON1_DOWN_MASK;
    }
    if (flags & NS_BUTTON2_MASK) != 0 {
        mods |= JAVA_BUTTON2_DOWN_MASK;
    }
    if (flags & NS_BUTTON3_MASK) != 0 {
        mods |= JAVA_BUTTON3_DOWN_MASK;
    }
    mods
}

/// Maps a Java `KeyEvent.VK_*` code to a macOS Carbon/Cocoa virtual keycode (`kVK_*`).
#[must_use]
pub(crate) const fn java_vk_to_mac_keycode(vk: i32) -> i16 {
    match vk {
        0x41 => 0x00, // A
        0x53 => 0x01, // S
        0x44 => 0x02, // D
        0x46 => 0x03, // F
        0x48 => 0x04, // H
        0x47 => 0x05, // G
        0x5A => 0x06, // Z
        0x58 => 0x07, // X
        0x43 => 0x08, // C
        0x56 => 0x09, // V
        0x42 => 0x0B, // B
        0x51 => 0x0C, // Q
        0x57 => 0x0D, // W
        0x45 => 0x0E, // E
        0x52 => 0x0F, // R
        0x59 => 0x10, // Y
        0x54 => 0x11, // T
        0x31 => 0x12, // 1
        0x32 => 0x13, // 2
        0x33 => 0x14, // 3
        0x34 => 0x15, // 4
        0x36 => 0x16, // 6
        0x35 => 0x17, // 5
        0x3D => 0x18, // =
        0x39 => 0x19, // 9
        0x37 => 0x1A, // 7
        0x2D => 0x1B, // -
        0x38 => 0x1C, // 8
        0x30 => 0x1D, // 0
        0x5D => 0x1E, // ]
        0x4F => 0x1F, // O
        0x55 => 0x20, // U
        0x5B => 0x21, // [
        0x49 => 0x22, // I
        0x50 => 0x23, // P
        0x0A => 0x24, // Enter / Return
        0x4C => 0x25, // L
        0x4A => 0x26, // J
        0xDE => 0x27, // '
        0x4B => 0x28, // K
        0x3B => 0x29, // ;
        0x5C => 0x2A, // \
        0x2C => 0x2B, // ,
        0x2F => 0x2C, // /
        0x4E => 0x2D, // N
        0x4D => 0x2E, // M
        0x2E => 0x2F, // .
        0x09 => 0x30, // Tab
        0x20 => 0x31, // Space
        0xC0 => 0x32, // `
        0x08 => 0x33, // BackSpace
        0x1B => 0x35, // Escape
        0x9D => 0x37, // Meta / Command
        0x10 => 0x38, // Shift
        0x14 => 0x39, // CapsLock
        0x12 => 0x3A, // Alt / Option
        0x11 => 0x3B, // Control
        0x70 => 0x7A, // F1
        0x71 => 0x78, // F2
        0x72 => 0x63, // F3
        0x73 => 0x76, // F4
        0x74 => 0x60, // F5
        0x75 => 0x61, // F6
        0x76 => 0x62, // F7
        0x77 => 0x64, // F8
        0x78 => 0x65, // F9
        0x79 => 0x6D, // F10
        0x7A => 0x67, // F11
        0x7B => 0x6F, // F12
        0x24 => 0x73, // Home
        0x21 => 0x74, // Page Up
        0x7F => 0x75, // Delete (forward)
        0x23 => 0x77, // End
        0x22 => 0x79, // Page Down
        0x25 => 0x7B, // Left
        0x27 => 0x7C, // Right
        0x28 => 0x7D, // Down
        0x26 => 0x7E, // Up
        _ => {
            // Encode unmapped Java VK codes above 0x1000 so mac_keycode_to_java_vk recovers them losslessly.
            if vk > 0 && vk < 0x6FFF {
                #[expect(clippy::cast_possible_truncation)]
                let encoded = (0x1000 + vk) as i16;
                encoded
            } else {
                0
            }
        }
    }
}

/// Maps a macOS Carbon/Cocoa virtual keycode (`kVK_*`) to `(java_vk, key_location, posts_typed)`.
#[must_use]
fn mac_keycode_to_java_vk(key_code: i32) -> (i32, i32, bool) {
    if key_code >= 0x1000 {
        let vk = key_code - 0x1000;
        let typed = matches!(vk, 0x08..=0x0A | 0x1B | 0x20..=0x7F);
        return (vk, KEY_LOCATION_STANDARD, typed);
    }
    match key_code {
        0x00 => (0x41, KEY_LOCATION_STANDARD, true),  // A
        0x01 => (0x53, KEY_LOCATION_STANDARD, true),  // S
        0x02 => (0x44, KEY_LOCATION_STANDARD, true),  // D
        0x03 => (0x46, KEY_LOCATION_STANDARD, true),  // F
        0x04 => (0x48, KEY_LOCATION_STANDARD, true),  // H
        0x05 => (0x47, KEY_LOCATION_STANDARD, true),  // G
        0x06 => (0x5A, KEY_LOCATION_STANDARD, true),  // Z
        0x07 => (0x58, KEY_LOCATION_STANDARD, true),  // X
        0x08 => (0x43, KEY_LOCATION_STANDARD, true),  // C
        0x09 => (0x56, KEY_LOCATION_STANDARD, true),  // V
        0x0B => (0x42, KEY_LOCATION_STANDARD, true),  // B
        0x0C => (0x51, KEY_LOCATION_STANDARD, true),  // Q
        0x0D => (0x57, KEY_LOCATION_STANDARD, true),  // W
        0x0E => (0x45, KEY_LOCATION_STANDARD, true),  // E
        0x0F => (0x52, KEY_LOCATION_STANDARD, true),  // R
        0x10 => (0x59, KEY_LOCATION_STANDARD, true),  // Y
        0x11 => (0x54, KEY_LOCATION_STANDARD, true),  // T
        0x12 => (0x31, KEY_LOCATION_STANDARD, true),  // 1
        0x13 => (0x32, KEY_LOCATION_STANDARD, true),  // 2
        0x14 => (0x33, KEY_LOCATION_STANDARD, true),  // 3
        0x15 => (0x34, KEY_LOCATION_STANDARD, true),  // 4
        0x16 => (0x36, KEY_LOCATION_STANDARD, true),  // 6
        0x17 => (0x35, KEY_LOCATION_STANDARD, true),  // 5
        0x18 => (0x3D, KEY_LOCATION_STANDARD, true),  // =
        0x19 => (0x39, KEY_LOCATION_STANDARD, true),  // 9
        0x1A => (0x37, KEY_LOCATION_STANDARD, true),  // 7
        0x1B => (0x2D, KEY_LOCATION_STANDARD, true),  // -
        0x1C => (0x38, KEY_LOCATION_STANDARD, true),  // 8
        0x1D => (0x30, KEY_LOCATION_STANDARD, true),  // 0
        0x1E => (0x5D, KEY_LOCATION_STANDARD, true),  // ]
        0x1F => (0x4F, KEY_LOCATION_STANDARD, true),  // O
        0x20 => (0x55, KEY_LOCATION_STANDARD, true),  // U
        0x21 => (0x5B, KEY_LOCATION_STANDARD, true),  // [
        0x22 => (0x49, KEY_LOCATION_STANDARD, true),  // I
        0x23 => (0x50, KEY_LOCATION_STANDARD, true),  // P
        0x24 => (0x0A, KEY_LOCATION_STANDARD, true),  // Return -> VK_ENTER
        0x25 => (0x4C, KEY_LOCATION_STANDARD, true),  // L
        0x26 => (0x4A, KEY_LOCATION_STANDARD, true),  // J
        0x27 => (0xDE, KEY_LOCATION_STANDARD, true),  // '
        0x28 => (0x4B, KEY_LOCATION_STANDARD, true),  // K
        0x29 => (0x3B, KEY_LOCATION_STANDARD, true),  // ;
        0x2A => (0x5C, KEY_LOCATION_STANDARD, true),  // \
        0x2B => (0x2C, KEY_LOCATION_STANDARD, true),  // ,
        0x2C => (0x2F, KEY_LOCATION_STANDARD, true),  // /
        0x2D => (0x4E, KEY_LOCATION_STANDARD, true),  // N
        0x2E => (0x4D, KEY_LOCATION_STANDARD, true),  // M
        0x2F => (0x2E, KEY_LOCATION_STANDARD, true),  // .
        0x30 => (0x09, KEY_LOCATION_STANDARD, true),  // Tab
        0x31 => (0x20, KEY_LOCATION_STANDARD, true),  // Space
        0x32 => (0xC0, KEY_LOCATION_STANDARD, true),  // `
        0x33 => (0x08, KEY_LOCATION_STANDARD, true),  // BackSpace
        0x35 => (0x1B, KEY_LOCATION_STANDARD, true),  // Escape
        0x36 => (0x9D, KEY_LOCATION_RIGHT, false),    // Right Command
        0x37 => (0x9D, KEY_LOCATION_LEFT, false),     // Left Command
        0x38 => (0x10, KEY_LOCATION_LEFT, false),     // Left Shift
        0x39 => (0x14, KEY_LOCATION_STANDARD, false), // CapsLock
        0x3A => (0x12, KEY_LOCATION_LEFT, false),     // Left Option
        0x3B => (0x11, KEY_LOCATION_LEFT, false),     // Left Control
        0x3C => (0x10, KEY_LOCATION_RIGHT, false),    // Right Shift
        0x3D => (0x12, KEY_LOCATION_RIGHT, false),    // Right Option
        0x3E => (0x11, KEY_LOCATION_RIGHT, false),    // Right Control
        other => mac_extended_keycode_to_java_vk(other),
    }
}

fn mac_extended_keycode_to_java_vk(key_code: i32) -> (i32, i32, bool) {
    match key_code {
        0x41 => (0x6E, KEY_LOCATION_NUMPAD, true),    // Numpad .
        0x43 => (0x6A, KEY_LOCATION_NUMPAD, true),    // Numpad *
        0x45 => (0x6B, KEY_LOCATION_NUMPAD, true),    // Numpad +
        0x47 => (0x0C, KEY_LOCATION_NUMPAD, false),   // Clear
        0x4B => (0x6F, KEY_LOCATION_NUMPAD, true),    // Numpad /
        0x4C => (0x0A, KEY_LOCATION_NUMPAD, true),    // Numpad Enter
        0x4E => (0x6D, KEY_LOCATION_NUMPAD, true),    // Numpad -
        0x52 => (0x60, KEY_LOCATION_NUMPAD, true),    // Numpad 0
        0x53 => (0x61, KEY_LOCATION_NUMPAD, true),    // Numpad 1
        0x54 => (0x62, KEY_LOCATION_NUMPAD, true),    // Numpad 2
        0x55 => (0x63, KEY_LOCATION_NUMPAD, true),    // Numpad 3
        0x56 => (0x64, KEY_LOCATION_NUMPAD, true),    // Numpad 4
        0x57 => (0x65, KEY_LOCATION_NUMPAD, true),    // Numpad 5
        0x58 => (0x66, KEY_LOCATION_NUMPAD, true),    // Numpad 6
        0x59 => (0x67, KEY_LOCATION_NUMPAD, true),    // Numpad 7
        0x5B => (0x68, KEY_LOCATION_NUMPAD, true),    // Numpad 8
        0x5C => (0x69, KEY_LOCATION_NUMPAD, true),    // Numpad 9
        0x60 => (0x74, KEY_LOCATION_STANDARD, false), // F5
        0x61 => (0x75, KEY_LOCATION_STANDARD, false), // F6
        0x62 => (0x76, KEY_LOCATION_STANDARD, false), // F7
        0x63 => (0x72, KEY_LOCATION_STANDARD, false), // F3
        0x64 => (0x77, KEY_LOCATION_STANDARD, false), // F8
        0x65 => (0x78, KEY_LOCATION_STANDARD, false), // F9
        0x67 => (0x7A, KEY_LOCATION_STANDARD, false), // F11
        0x6D => (0x79, KEY_LOCATION_STANDARD, false), // F10
        0x6F => (0x7B, KEY_LOCATION_STANDARD, false), // F12
        0x73 => (0x24, KEY_LOCATION_STANDARD, false), // Home
        0x74 => (0x21, KEY_LOCATION_STANDARD, false), // PageUp
        0x75 => (0x7F, KEY_LOCATION_STANDARD, true),  // Delete
        0x76 => (0x73, KEY_LOCATION_STANDARD, false), // F4
        0x77 => (0x23, KEY_LOCATION_STANDARD, false), // End
        0x78 => (0x71, KEY_LOCATION_STANDARD, false), // F2
        0x79 => (0x22, KEY_LOCATION_STANDARD, false), // PageDown
        0x7A => (0x70, KEY_LOCATION_STANDARD, false), // F1
        0x7B => (0x25, KEY_LOCATION_STANDARD, false), // Left
        0x7C => (0x27, KEY_LOCATION_STANDARD, false), // Right
        0x7D => (0x28, KEY_LOCATION_STANDARD, false), // Down
        0x7E => (0x26, KEY_LOCATION_STANDARD, false), // Up
        _ => (0, KEY_LOCATION_STANDARD, false),
    }
}

fn translate_ns_char(ns_char: i32, modifier_flags: i32, space_key_typed: bool) -> i32 {
    if space_key_typed && ns_char == 0x20 {
        return 0x20;
    }
    match ns_char {
        0x000D | 0x0003 => 0x000A, // CR / Enter -> LF
        0x007F => 0x0008,          // macOS backspace -> BS
        0xF728 => 0x007F,          // NSDeleteFunctionKey -> DEL
        0x0019 => 0x0009,          // NSBackTabCharacter -> Tab
        0xF700..=0xF8FF | 0xFFFF => CHAR_UNDEFINED,
        ch => {
            if (modifier_flags & NS_CONTROL_KEY_MASK) != 0 && (0x40..=0x7E).contains(&ch) {
                ch & 0x1F
            } else {
                ch
            }
        }
    }
}

#[intrinsic_method("sun/lwawt/macosx/NSEvent.nsKeyModifiersToJavaKeyInfo([I[I)V", Any)]
pub fn ns_key_modifiers_to_java_key_info<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_val = parameters.pop()?;
    let in_val = parameters.pop()?;
    if in_val.is_null() || out_val.is_null() {
        return Ok(None);
    }
    let inp = in_val.as_int_vec_ref()?.to_vec();
    let mods = inp.first().copied().unwrap_or(0);
    let key_code = inp.get(1).copied().unwrap_or(0);
    let (vk, loc, mask) = match key_code {
        0x38 => (0x10, KEY_LOCATION_LEFT, NS_SHIFT_KEY_MASK),
        0x3C => (0x10, KEY_LOCATION_RIGHT, NS_SHIFT_KEY_MASK),
        0x3B => (0x11, KEY_LOCATION_LEFT, NS_CONTROL_KEY_MASK),
        0x3E => (0x11, KEY_LOCATION_RIGHT, NS_CONTROL_KEY_MASK),
        0x3A => (0x12, KEY_LOCATION_LEFT, NS_ALTERNATE_KEY_MASK),
        0x3D => (0x12, KEY_LOCATION_RIGHT, NS_ALTERNATE_KEY_MASK),
        0x37 => (0x9D, KEY_LOCATION_LEFT, NS_COMMAND_KEY_MASK),
        0x36 => (0x9D, KEY_LOCATION_RIGHT, NS_COMMAND_KEY_MASK),
        0x39 => (0x14, KEY_LOCATION_STANDARD, NS_ALPHA_SHIFT_KEY_MASK),
        _ => {
            let (v, l, _) = mac_keycode_to_java_vk(key_code);
            (v, l, 0)
        }
    };
    let event_type = if mask == 0 || (mods & mask) != 0 {
        KEY_PRESSED
    } else {
        KEY_RELEASED
    };
    let mut out = out_val.as_int_vec_mut()?;
    if let Some(slot) = out.get_mut(0) {
        *slot = vk;
    }
    if let Some(slot) = out.get_mut(1) {
        *slot = loc;
    }
    if let Some(slot) = out.get_mut(2) {
        *slot = event_type;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/NSEvent.nsToJavaChar(CI)C", LessThanOrEqual(JAVA_8))]
pub fn ns_to_java_char_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modifier_flags = parameters.pop_int()?;
    let ns_char = parameters.pop_int()?;
    Ok(Some(Value::Int(translate_ns_char(
        ns_char,
        modifier_flags,
        false,
    ))))
}

#[intrinsic_method("sun/lwawt/macosx/NSEvent.nsToJavaChar(CIZ)C", GreaterThan(JAVA_8))]
pub fn ns_to_java_char_1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let space_key_typed = parameters.pop_bool()?;
    let modifier_flags = parameters.pop_int()?;
    let ns_char = parameters.pop_int()?;
    Ok(Some(Value::Int(translate_ns_char(
        ns_char,
        modifier_flags,
        space_key_typed,
    ))))
}

#[intrinsic_method("sun/lwawt/macosx/NSEvent.nsToJavaKeyInfo([I[I)Z", Any)]
pub fn ns_to_java_key_info<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_val = parameters.pop()?;
    let in_val = parameters.pop()?;
    if in_val.is_null() || out_val.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let inp = in_val.as_int_vec_ref()?.to_vec();
    let ch_ignoring = inp.first().copied().unwrap_or(CHAR_UNDEFINED);
    let _is_dead = inp.get(1).copied().unwrap_or(0) != 0;
    let _mods = inp.get(2).copied().unwrap_or(0);
    let key_code = inp.get(3).copied().unwrap_or(0);

    let (mut vk, loc, mut posts_typed) = mac_keycode_to_java_vk(key_code);
    if vk == 0 && ch_ignoring != CHAR_UNDEFINED && ch_ignoring > 0 {
        let ch = u32::try_from(ch_ignoring).ok().and_then(char::from_u32);
        if let Some(c) = ch {
            if c.is_ascii_alphanumeric() {
                vk = i32::from(c.to_ascii_uppercase() as u8);
            }
            posts_typed = !c.is_control() || matches!(c, '\n' | '\r' | '\t' | '\x08' | '\x1B');
        }
    }
    let extended_vk = if ch_ignoring != CHAR_UNDEFINED && (0x20..0xF700).contains(&ch_ignoring) {
        if vk != 0 {
            vk
        } else {
            0x0100_0000 + ch_ignoring
        }
    } else {
        vk
    };

    let mut out = out_val.as_int_vec_mut()?;
    if let Some(slot) = out.get_mut(0) {
        *slot = vk;
    }
    if let Some(slot) = out.get_mut(1) {
        *slot = loc;
    }
    if let Some(slot) = out.get_mut(2) {
        *slot = 0; // dead char
    }
    if let Some(slot) = out.get_mut(3) {
        *slot = extended_vk;
    }
    Ok(Some(Value::from(posts_typed)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/NSEvent.nsToJavaKeyModifiers(I)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn ns_to_java_key_modifiers<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modifier_flags = parameters.pop_int()?;
    Ok(Some(Value::Int(ns_flags_to_java_modifiers(modifier_flags))))
}

#[intrinsic_method("sun/lwawt/macosx/NSEvent.nsToJavaModifiers(I)I", GreaterThan(JAVA_8))]
pub fn ns_to_java_modifiers<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modifier_flags = parameters.pop_int()?;
    Ok(Some(Value::Int(ns_flags_to_java_modifiers(modifier_flags))))
}

#[intrinsic_method(
    "sun/lwawt/macosx/NSEvent.nsToJavaMouseModifiers(II)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn ns_to_java_mouse_modifiers<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modifier_flags = parameters.pop_int()?;
    let button = parameters.pop_int()?;
    let mut mods = ns_flags_to_java_modifiers(modifier_flags);
    match button {
        0 => mods |= JAVA_BUTTON1_DOWN_MASK,
        1 => mods |= JAVA_BUTTON3_DOWN_MASK,
        2 => mods |= JAVA_BUTTON2_DOWN_MASK,
        _ => {}
    }
    Ok(Some(Value::Int(mods)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ns_key_modifiers_to_java_key_info() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = ns_key_modifiers_to_java_key_info(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_ns_to_java_char_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = ns_to_java_char_0(
            thread,
            Parameters::new(vec![Value::Int(0x0D), Value::Int(0)]),
        )?;
        assert_eq!(result, Some(Value::Int(0x0A)));
        Ok(())
    }

    #[tokio::test]
    async fn test_ns_to_java_char_1() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = ns_to_java_char_1(
            thread,
            Parameters::new(vec![Value::Int(0x7F), Value::Int(0), Value::from(false)]),
        )?;
        assert_eq!(result, Some(Value::Int(0x08)));
        Ok(())
    }

    #[tokio::test]
    async fn test_ns_to_java_key_info() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = ns_to_java_key_info(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_ns_to_java_key_modifiers() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = ns_to_java_key_modifiers(
            thread,
            Parameters::new(vec![Value::Int(NS_SHIFT_KEY_MASK | NS_COMMAND_KEY_MASK)]),
        )?;
        assert_eq!(
            result,
            Some(Value::Int(JAVA_SHIFT_DOWN_MASK | JAVA_META_DOWN_MASK))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_ns_to_java_modifiers() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = ns_to_java_modifiers(
            thread,
            Parameters::new(vec![Value::Int(
                NS_CONTROL_KEY_MASK | NS_ALTERNATE_KEY_MASK,
            )]),
        )?;
        assert_eq!(
            result,
            Some(Value::Int(JAVA_CTRL_DOWN_MASK | JAVA_ALT_DOWN_MASK))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_ns_to_java_mouse_modifiers() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = ns_to_java_mouse_modifiers(
            thread,
            Parameters::new(vec![Value::Int(0), Value::Int(NS_SHIFT_KEY_MASK)]),
        )?;
        assert_eq!(
            result,
            Some(Value::Int(JAVA_SHIFT_DOWN_MASK | JAVA_BUTTON1_DOWN_MASK))
        );
        Ok(())
    }
}
