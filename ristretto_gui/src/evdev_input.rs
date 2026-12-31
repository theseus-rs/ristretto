//! Pure-Rust Linux `evdev` (`/dev/input/event*`) keyboard and gamepad (`DualShock` 2/3 / Sixaxis /
//! USB HID) input reader for [`VirtualDisplayBackend`].
//!
//! Translates Linux input events directly into AWT [`DisplayEvent`]s (`KeyPressed`, `KeyTyped`,
//! `KeyReleased`) with deterministic synthetic X11 keycodes ([`vk_to_x11_keycode`]), enabling
//! interactive DOOM gameplay under both direct `/dev/fb0` and lightweight X11 software sessions
//! without requiring `winit` or `libinput`. Decodes kernel `struct input_event` frames explicitly
//! (`16` bytes on standard 32-bit Linux / MIPS32, `24` bytes on 64-bit / x32) so 64-bit `time_t`
//! ABIs such as musl 1.2.5 never misalign kernel evdev reads.

pub use crate::keycodes::linux_key_to_vk;
use crate::keycodes::{vk, vk_to_x11_keycode};
use crate::virtual_backend::VirtualDisplayBackend;
use ristretto_types::{DisplayBackend, DisplayEvent, Modifiers, WindowId};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Linux `input-event-codes.h` event types.
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;

// Linux `ABS_*` axes for DualShock 3 / standard gamepads.
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;

// Linux `BTN_*` codes for DualShock 2/3 / Sixaxis / standard USB gamepads.
// Classic PS2 DualShock 2 (`ps2pad` / USB-to-PS2 HID adapters) often report `BTN_JOYSTICK`
// codes (`0x120..=0x12B`) instead of modern `BTN_GAMEPAD` (`0x130..=0x13E`).
pub const BTN_TRIGGER: u16 = 0x120; // Generic joystick trigger / BTN_JOYSTICK
pub const BTN_DS2_TRIANGLE: u16 = 0x120; // BTN_TRIGGER
pub const BTN_DS2_CIRCLE: u16 = 0x121; // BTN_THUMB
pub const BTN_DS2_CROSS: u16 = 0x122; // BTN_THUMB2
pub const BTN_DS2_SQUARE: u16 = 0x123; // BTN_TOP
pub const BTN_DS2_L2: u16 = 0x124; // BTN_TOP2
pub const BTN_DS2_R2: u16 = 0x125; // BTN_PINKIE
pub const BTN_DS2_L1: u16 = 0x126; // BTN_BASE
pub const BTN_DS2_R1: u16 = 0x127; // BTN_BASE2
pub const BTN_DS2_SELECT: u16 = 0x128; // BTN_BASE3
pub const BTN_DS2_START: u16 = 0x129; // BTN_BASE4
pub const BTN_DS2_L3: u16 = 0x12A; // BTN_BASE5
pub const BTN_DS2_R3: u16 = 0x12B; // BTN_BASE6

pub const BTN_SOUTH: u16 = 0x130; // Cross / A (BTN_GAMEPAD)
pub const BTN_EAST: u16 = 0x131; // Circle / B
pub const BTN_NORTH: u16 = 0x133; // Triangle / Y
pub const BTN_WEST: u16 = 0x134; // Square / X
pub const BTN_TL: u16 = 0x136; // L1
pub const BTN_TR: u16 = 0x137; // R1
pub const BTN_TL2: u16 = 0x138; // L2
pub const BTN_TR2: u16 = 0x139; // R2
pub const BTN_SELECT: u16 = 0x13A; // Select
pub const BTN_START: u16 = 0x13B; // Start
pub const BTN_MODE: u16 = 0x13C; // PS button
pub const BTN_THUMBL: u16 = 0x13D; // L3
pub const BTN_THUMBR: u16 = 0x13E; // R3
pub const BTN_DPAD_UP: u16 = 0x220;
pub const BTN_DPAD_DOWN: u16 = 0x221;
pub const BTN_DPAD_LEFT: u16 = 0x222;
pub const BTN_DPAD_RIGHT: u16 = 0x223;

// Linux `INPUT_PROP_*` device property bits.
const INPUT_PROP_ACCELEROMETER: u16 = 0x06;

/// Representative gamepad button codes used to distinguish gamepads from keyboards.
const GAMEPAD_PROBE_BUTTONS: [u16; 9] = [
    BTN_TRIGGER,
    BTN_DS2_CROSS,
    BTN_DS2_START,
    BTN_SOUTH,
    BTN_EAST,
    BTN_NORTH,
    BTN_WEST,
    BTN_START,
    BTN_DPAD_UP,
];

/// Controls which Linux `evdev` devices and events are forwarded by [`EvdevReader`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EvdevMode {
    /// Forward both keyboard and gamepad events (used for direct `/dev/fb0` console sessions).
    #[default]
    KeyboardAndGamepad,
    /// Forward only gamepad buttons, hats, and analog sticks, ignoring keyboards and keyboard
    /// scancodes (used under X11 where the X server delivers keyboard events).
    GamepadOnly,
}

/// Calibrated minimum, maximum, and flat deadzone for a Linux `evdev` absolute axis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AxisRange {
    pub minimum: i32,
    pub maximum: i32,
    pub flat: i32,
}

impl AxisRange {
    /// Unsigned 8-bit stick range (`0..=255`, center `128`, e.g., `DualShock` 3 / Sixaxis).
    pub const UNSIGNED_8BIT: Self = Self {
        minimum: 0,
        maximum: 255,
        flat: 0,
    };

    /// Signed 16-bit stick range (`-32768..=32767`, center `0`, e.g., `xpad` / modern HID).
    pub const SIGNED_16BIT: Self = Self {
        minimum: -32_768,
        maximum: 32_767,
        flat: 0,
    };
}

/// Decoded Linux `struct input_event`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RawInputEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
}

/// Byte size of kernel `struct input_event` on the target ABI (`24` on 64-bit Linux and Linux
/// `x32`, `16` on standard 32-bit Linux).
#[cfg(any(
    target_pointer_width = "64",
    all(target_arch = "x86_64", target_pointer_width = "32")
))]
pub const INPUT_EVENT_SIZE: usize = 24;
#[cfg(not(any(
    target_pointer_width = "64",
    all(target_arch = "x86_64", target_pointer_width = "32")
)))]
pub const INPUT_EVENT_SIZE: usize = 16;

/// Parses a single native-endian Linux `struct input_event` packet.
#[must_use]
pub fn parse_input_event(buf: &[u8; INPUT_EVENT_SIZE]) -> RawInputEvent {
    #[cfg(any(
        target_pointer_width = "64",
        all(target_arch = "x86_64", target_pointer_width = "32")
    ))]
    let base = 16usize;
    #[cfg(not(any(
        target_pointer_width = "64",
        all(target_arch = "x86_64", target_pointer_width = "32")
    )))]
    let base = 8usize;
    let payload: [u8; 8] = buf
        .get(base..base + 8)
        .and_then(|s| s.try_into().ok())
        .unwrap_or([0; 8]);
    let [b0, b1, b2, b3, b4, b5, b6, b7] = payload;
    let ev_type = u16::from_ne_bytes([b0, b1]);
    let code = u16::from_ne_bytes([b2, b3]);
    let value = i32::from_ne_bytes([b4, b5, b6, b7]);
    RawInputEvent {
        ev_type,
        code,
        value,
    }
}

/// Maps `DualShock` 2/3 / Sixaxis / standard Linux gamepad buttons directly to DOOM AWT keys.
///
/// - D-pad -> Arrow keys (move/turn)
/// - Cross (`BTN_SOUTH` / `BTN_DS2_CROSS`) / R2 (`BTN_TR2` / `BTN_DS2_R2`) -> `VK_CONTROL` (Fire)
/// - Circle (`BTN_EAST` / `BTN_DS2_CIRCLE`) / Square (`BTN_WEST` / `BTN_DS2_SQUARE`) -> `VK_SPACE` (Use / Open doors)
/// - Triangle (`BTN_NORTH` / `BTN_DS2_TRIANGLE`) / L2 (`BTN_TL2` / `BTN_DS2_L2`) -> `VK_SHIFT` (Run)
/// - L1 (`BTN_TL` / `BTN_DS2_L1`) -> `VK_COMMA` (Strafe Left)
/// - R1 (`BTN_TR` / `BTN_DS2_R1`) -> `VK_PERIOD` (Strafe Right)
/// - Start (`BTN_START` / `BTN_DS2_START`) -> `VK_ENTER` (Confirm / Start game)
/// - Select (`BTN_SELECT` / `BTN_DS2_SELECT`) -> `VK_TAB` (Automap)
/// - PS button (`BTN_MODE`) -> `VK_ESCAPE` (Menu)
#[must_use]
pub const fn gamepad_button_to_vk(code: u16) -> Option<(i32, i32, Option<char>)> {
    use vk::{
        COMMA, CONTROL, DOWN, ENTER, ESCAPE, LEFT, LOCATION_LEFT, LOCATION_STANDARD, PERIOD, RIGHT,
        SHIFT, SPACE, TAB, UP,
    };
    let entry = match code {
        BTN_DPAD_UP => (UP, LOCATION_STANDARD, None),
        BTN_DPAD_DOWN => (DOWN, LOCATION_STANDARD, None),
        BTN_DPAD_LEFT => (LEFT, LOCATION_STANDARD, None),
        BTN_DPAD_RIGHT => (RIGHT, LOCATION_STANDARD, None),
        BTN_SOUTH | BTN_TR2 | BTN_DS2_CROSS | BTN_DS2_R2 => (CONTROL, LOCATION_LEFT, None),
        BTN_EAST | BTN_WEST | BTN_DS2_CIRCLE | BTN_DS2_SQUARE => {
            (SPACE, LOCATION_STANDARD, Some(' '))
        }
        BTN_NORTH | BTN_TL2 | BTN_DS2_TRIANGLE | BTN_DS2_L2 => (SHIFT, LOCATION_LEFT, None),
        BTN_TL | BTN_DS2_L1 => (COMMA, LOCATION_STANDARD, Some(',')),
        BTN_TR | BTN_DS2_R1 => (PERIOD, LOCATION_STANDARD, Some('.')),
        BTN_START | BTN_DS2_START => (ENTER, LOCATION_STANDARD, Some('\n')),
        BTN_SELECT | BTN_DS2_SELECT => (TAB, LOCATION_STANDARD, Some('\t')),
        BTN_MODE => (ESCAPE, LOCATION_STANDARD, Some('\x1B')),
        _ => return None,
    };
    Some(entry)
}

/// Classifies an analog stick value into `(negative_active, positive_active)` using the axis's
/// calibrated [`AxisRange`] (center at `(minimum + maximum) / 2`, deadzone `max(3/16 * span, flat)`).
#[must_use]
pub fn classify_axis_value(val: i32, range: AxisRange) -> (bool, bool) {
    if range.maximum <= range.minimum {
        return (false, false);
    }
    let min = i64::from(range.minimum);
    let max = i64::from(range.maximum);
    let span = max - min;
    let center = i64::midpoint(min, max);
    let flat = i64::from(range.flat).max(0);
    let deadzone = ((span * 3) / 16).max(flat).max(1);
    let delta = i64::from(val) - center;
    (delta < -deadzone, delta > deadzone)
}

/// Tracks keyboard modifiers and analog stick/hat virtual key states for an `evdev` device.
#[derive(Debug)]
pub struct EvdevTranslator {
    mode: EvdevMode,
    abs_axes_enabled: bool,
    modifiers: Modifiers,
    mod_keys: u8,
    axis_x_range: AxisRange,
    axis_y_range: AxisRange,
    axis_rx_range: AxisRange,
    left_sources: u8,
    right_sources: u8,
    up_sources: u8,
    down_sources: u8,
    weapon_slot: u8,
    held_keys: Vec<(u16, i32, i32, Option<char>)>,
}

impl Default for EvdevTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl EvdevTranslator {
    const MOD_LSHIFT: u8 = 1 << 0;
    const MOD_RSHIFT: u8 = 1 << 1;
    const MOD_LCTRL: u8 = 1 << 2;
    const MOD_RCTRL: u8 = 1 << 3;
    const MOD_LALT: u8 = 1 << 4;
    const MOD_RALT: u8 = 1 << 5;
    const MOD_LMETA: u8 = 1 << 6;
    const MOD_RMETA: u8 = 1 << 7;

    const SRC_HAT: u8 = 1 << 0;
    const SRC_PRIMARY_STICK: u8 = 1 << 1;
    const SRC_SECONDARY_STICK: u8 = 1 << 2;

    /// Creates a new translator accepting both keyboard and gamepad events, starting on DOOM
    /// weapon slot `2` (pistol).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_mode(EvdevMode::KeyboardAndGamepad)
    }

    /// Creates a new translator configured with the given [`EvdevMode`].
    #[must_use]
    pub const fn with_mode(mode: EvdevMode) -> Self {
        Self {
            mode,
            abs_axes_enabled: true,
            modifiers: Modifiers::empty(),
            mod_keys: 0,
            axis_x_range: AxisRange::UNSIGNED_8BIT,
            axis_y_range: AxisRange::UNSIGNED_8BIT,
            axis_rx_range: AxisRange::UNSIGNED_8BIT,
            left_sources: 0,
            right_sources: 0,
            up_sources: 0,
            down_sources: 0,
            weapon_slot: 2,
            held_keys: Vec::new(),
        }
    }

    /// Sets the calibrated [`AxisRange`] for an absolute stick axis (`ABS_X`, `ABS_Y`, `ABS_RX`).
    pub fn set_axis_range(&mut self, axis: u16, range: AxisRange) {
        if range.maximum <= range.minimum {
            return;
        }
        match axis {
            ABS_X => self.axis_x_range = range,
            ABS_Y => self.axis_y_range = range,
            ABS_RX => self.axis_rx_range = range,
            _ => {}
        }
    }

    /// Enables or disables `EV_ABS` stick/hat axis translation on this translator.
    ///
    /// Disabled automatically for non-gamepad devices (such as touchpads or touchscreens) so
    /// pointer coordinates are never translated into arrow keys.
    pub fn set_abs_axes_enabled(&mut self, enabled: bool) {
        self.abs_axes_enabled = enabled;
    }

    fn update_modifier(&mut self, vk_code: i32, key_location: i32, pressed: bool) {
        let bit = match (vk_code, key_location) {
            (vk::SHIFT, vk::LOCATION_RIGHT) => Self::MOD_RSHIFT,
            (vk::SHIFT, _) => Self::MOD_LSHIFT,
            (vk::CONTROL, vk::LOCATION_RIGHT) => Self::MOD_RCTRL,
            (vk::CONTROL, _) => Self::MOD_LCTRL,
            (vk::ALT, vk::LOCATION_RIGHT) => Self::MOD_RALT,
            (vk::ALT, _) => Self::MOD_LALT,
            (vk::META, vk::LOCATION_RIGHT) => Self::MOD_RMETA,
            (vk::META, _) => Self::MOD_LMETA,
            _ => return,
        };
        if pressed {
            self.mod_keys |= bit;
        } else {
            self.mod_keys &= !bit;
        }
        let mut mods = Modifiers::empty();
        if (self.mod_keys & (Self::MOD_LSHIFT | Self::MOD_RSHIFT)) != 0 {
            mods |= Modifiers::SHIFT;
        }
        if (self.mod_keys & (Self::MOD_LCTRL | Self::MOD_RCTRL)) != 0 {
            mods |= Modifiers::CTRL;
        }
        if (self.mod_keys & (Self::MOD_LALT | Self::MOD_RALT)) != 0 {
            mods |= Modifiers::ALT;
        }
        if (self.mod_keys & (Self::MOD_LMETA | Self::MOD_RMETA)) != 0 {
            mods |= Modifiers::META;
        }
        self.modifiers = mods;
    }

    fn emit_key(
        &mut self,
        window: WindowId,
        key: (i32, i32, Option<char>),
        pressed: bool,
        ts: i64,
        out: &mut Vec<DisplayEvent>,
    ) {
        let (vk_code, key_location, key_char) = key;
        self.update_modifier(vk_code, key_location, pressed);
        let modifiers = self.modifiers;
        let raw_code = vk_to_x11_keycode(vk_code);
        if pressed {
            out.push(DisplayEvent::KeyPressed {
                window,
                key_code: vk_code,
                key_location,
                key_char,
                raw_code,
                modifiers,
                timestamp_ms: ts,
            });
            if let Some(ch) = key_char {
                out.push(DisplayEvent::KeyTyped {
                    window,
                    ch,
                    modifiers,
                    timestamp_ms: ts,
                });
            }
        } else {
            out.push(DisplayEvent::KeyReleased {
                window,
                key_code: vk_code,
                key_location,
                key_char,
                raw_code,
                modifiers,
                timestamp_ms: ts,
            });
        }
    }

    fn record_held_key(&mut self, ev_code: u16, key: (i32, i32, Option<char>), pressed: bool) {
        if pressed {
            if let Some(entry) = self.held_keys.iter_mut().find(|(c, _, _, _)| *c == ev_code) {
                entry.1 = key.0;
                entry.2 = key.1;
                entry.3 = key.2;
            } else {
                self.held_keys.push((ev_code, key.0, key.1, key.2));
            }
        } else {
            self.held_keys.retain(|(c, _, _, _)| *c != ev_code);
        }
    }

    fn sync_axis_pair(
        &mut self,
        window: WindowId,
        axis_is_y: bool,
        source_bit: u8,
        active: (bool, bool),
        ts: i64,
        out: &mut Vec<DisplayEvent>,
    ) {
        let (neg_state, pos_state) = active;
        let (neg_vk, pos_vk, prev_neg, next_neg, prev_pos, next_pos) = if axis_is_y {
            let prev_u = self.up_sources != 0;
            if neg_state {
                self.up_sources |= source_bit;
            } else {
                self.up_sources &= !source_bit;
            }
            let next_u = self.up_sources != 0;

            let prev_d = self.down_sources != 0;
            if pos_state {
                self.down_sources |= source_bit;
            } else {
                self.down_sources &= !source_bit;
            }
            let next_d = self.down_sources != 0;
            (vk::UP, vk::DOWN, prev_u, next_u, prev_d, next_d)
        } else {
            let prev_l = self.left_sources != 0;
            if neg_state {
                self.left_sources |= source_bit;
            } else {
                self.left_sources &= !source_bit;
            }
            let next_l = self.left_sources != 0;

            let prev_r = self.right_sources != 0;
            if pos_state {
                self.right_sources |= source_bit;
            } else {
                self.right_sources &= !source_bit;
            }
            let next_r = self.right_sources != 0;
            (vk::LEFT, vk::RIGHT, prev_l, next_l, prev_r, next_r)
        };

        if next_neg != prev_neg {
            self.emit_key(
                window,
                (neg_vk, vk::LOCATION_STANDARD, None),
                next_neg,
                ts,
                out,
            );
        }
        if next_pos != prev_pos {
            self.emit_key(
                window,
                (pos_vk, vk::LOCATION_STANDARD, None),
                next_pos,
                ts,
                out,
            );
        }
    }

    /// Releases all currently held keys, buttons, and active stick/hat directions (for example,
    /// when a device disconnects or an X11 window loses focus).
    pub fn release_all(
        &mut self,
        window: WindowId,
        timestamp_ms: i64,
        out: &mut Vec<DisplayEvent>,
    ) {
        let held = std::mem::take(&mut self.held_keys);
        for (_, vk_code, loc, ch) in held {
            self.emit_key(window, (vk_code, loc, ch), false, timestamp_ms, out);
        }
        if self.up_sources != 0 {
            self.up_sources = 0;
            self.emit_key(
                window,
                (vk::UP, vk::LOCATION_STANDARD, None),
                false,
                timestamp_ms,
                out,
            );
        }
        if self.down_sources != 0 {
            self.down_sources = 0;
            self.emit_key(
                window,
                (vk::DOWN, vk::LOCATION_STANDARD, None),
                false,
                timestamp_ms,
                out,
            );
        }
        if self.left_sources != 0 {
            self.left_sources = 0;
            self.emit_key(
                window,
                (vk::LEFT, vk::LOCATION_STANDARD, None),
                false,
                timestamp_ms,
                out,
            );
        }
        if self.right_sources != 0 {
            self.right_sources = 0;
            self.emit_key(
                window,
                (vk::RIGHT, vk::LOCATION_STANDARD, None),
                false,
                timestamp_ms,
                out,
            );
        }
        self.mod_keys = 0;
        self.modifiers = Modifiers::empty();
    }

    fn translate_key(
        &mut self,
        window: WindowId,
        ev: RawInputEvent,
        timestamp_ms: i64,
        out: &mut Vec<DisplayEvent>,
    ) {
        // `value == 0`: release, `value == 1`: press, `value == 2`: auto-repeat.
        let pressed = ev.value != 0;
        if self.mode == EvdevMode::KeyboardAndGamepad
            && let Some((vk_code, loc, ch_lo, ch_hi)) = linux_key_to_vk(ev.code)
        {
            let ch = if self.modifiers.contains(Modifiers::SHIFT) {
                ch_hi
            } else {
                ch_lo
            };
            let key = (vk_code, loc, ch);
            self.record_held_key(ev.code, key, pressed);
            self.emit_key(window, key, pressed, timestamp_ms, out);
        } else if let Some(key) = gamepad_button_to_vk(ev.code) {
            if ev.value != 2 {
                self.record_held_key(ev.code, key, pressed);
                self.emit_key(window, key, pressed, timestamp_ms, out);
            }
        } else if matches!(ev.code, BTN_THUMBL | BTN_THUMBR | BTN_DS2_L3 | BTN_DS2_R3)
            && ev.value == 1
        {
            // Cycle DOOM weapon keys `1..=7` on L3/R3 click.
            if matches!(ev.code, BTN_THUMBR | BTN_DS2_R3) {
                self.weapon_slot = if self.weapon_slot >= 7 {
                    1
                } else {
                    self.weapon_slot + 1
                };
            } else {
                self.weapon_slot = if self.weapon_slot <= 1 {
                    7
                } else {
                    self.weapon_slot - 1
                };
            }
            let vk_code = vk::KEY_1 + i32::from(self.weapon_slot - 1);
            let ch = char::from(b'0' + self.weapon_slot);
            let key = (vk_code, vk::LOCATION_STANDARD, Some(ch));
            self.emit_key(window, key, true, timestamp_ms, out);
            self.emit_key(window, key, false, timestamp_ms, out);
        }
    }

    fn translate_abs(
        &mut self,
        window: WindowId,
        ev: RawInputEvent,
        timestamp_ms: i64,
        out: &mut Vec<DisplayEvent>,
    ) {
        if !self.abs_axes_enabled {
            return;
        }
        match ev.code {
            ABS_HAT0X => {
                self.sync_axis_pair(
                    window,
                    false,
                    Self::SRC_HAT,
                    (ev.value < 0, ev.value > 0),
                    timestamp_ms,
                    out,
                );
            }
            ABS_HAT0Y => {
                self.sync_axis_pair(
                    window,
                    true,
                    Self::SRC_HAT,
                    (ev.value < 0, ev.value > 0),
                    timestamp_ms,
                    out,
                );
            }
            ABS_X => {
                let active = classify_axis_value(ev.value, self.axis_x_range);
                self.sync_axis_pair(
                    window,
                    false,
                    Self::SRC_PRIMARY_STICK,
                    active,
                    timestamp_ms,
                    out,
                );
            }
            ABS_RX => {
                let active = classify_axis_value(ev.value, self.axis_rx_range);
                self.sync_axis_pair(
                    window,
                    false,
                    Self::SRC_SECONDARY_STICK,
                    active,
                    timestamp_ms,
                    out,
                );
            }
            ABS_Y => {
                let active = classify_axis_value(ev.value, self.axis_y_range);
                self.sync_axis_pair(
                    window,
                    true,
                    Self::SRC_PRIMARY_STICK,
                    active,
                    timestamp_ms,
                    out,
                );
            }
            _ => {}
        }
    }

    /// Translates a single Linux [`RawInputEvent`] into zero or more AWT [`DisplayEvent`]s.
    pub fn translate(
        &mut self,
        window: WindowId,
        ev: RawInputEvent,
        timestamp_ms: i64,
        out: &mut Vec<DisplayEvent>,
    ) {
        match ev.ev_type {
            EV_KEY => self.translate_key(window, ev, timestamp_ms, out),
            EV_ABS => self.translate_abs(window, ev, timestamp_ms, out),
            _ => {}
        }
    }
}

/// Encodes a Linux `_IOR(ty, nr, size)` ioctl request number, respecting architecture-specific
/// `_IOC_DIRSHIFT` (`29` on `PowerPC`/MIPS/SPARC, `30` on generic Linux architectures).
const fn linux_ior(ty: u8, nr: u8, size: u32) -> u32 {
    #[cfg(any(
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "sparc64",
    ))]
    const DIR_SHIFT: u32 = 29;
    #[cfg(not(any(
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "sparc64",
    )))]
    const DIR_SHIFT: u32 = 30;
    const IOC_READ: u32 = 2;
    (IOC_READ << DIR_SHIFT) | (size << 16) | ((ty as u32) << 8) | (nr as u32)
}

#[cfg(any(target_env = "musl", target_env = "ohos", target_os = "android"))]
const fn to_ioctl_req(raw: u32) -> libc::Ioctl {
    raw.cast_signed()
}

#[cfg(all(
    not(any(target_env = "musl", target_env = "ohos", target_os = "android")),
    target_pointer_width = "64"
))]
fn to_ioctl_req(raw: u32) -> libc::Ioctl {
    libc::Ioctl::from(raw)
}

#[cfg(all(
    not(any(target_env = "musl", target_env = "ohos", target_os = "android")),
    target_pointer_width = "32"
))]
const fn to_ioctl_req(raw: u32) -> libc::Ioctl {
    raw
}

#[repr(C)]
#[derive(Default)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

fn query_abs_range(file: &File, axis: u16) -> Option<AxisRange> {
    if axis >= 0x40 {
        return None;
    }
    let axis_u8 = u8::try_from(axis).ok()?;
    let size = u32::try_from(size_of::<InputAbsInfo>()).ok()?;
    let req = to_ioctl_req(linux_ior(b'E', 0x40 + axis_u8, size));
    let mut info = InputAbsInfo::default();
    #[expect(
        unsafe_code,
        reason = "query Linux evdev EVIOCGABS for calibrated analog axis min/max/flat"
    )]
    // SAFETY: `file` is a valid open descriptor and `info` is a properly aligned
    // `struct input_absinfo` matching the kernel ABI for `EVIOCGABS`.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), req, &raw mut info) };
    (rc >= 0 && info.maximum > info.minimum).then_some(AxisRange {
        minimum: info.minimum,
        maximum: info.maximum,
        flat: info.flat,
    })
}

fn query_is_accelerometer(file: &File) -> Option<bool> {
    let bytes = u32::try_from(size_of::<usize>()).ok()?;
    let mut props = 0usize;
    let req = to_ioctl_req(linux_ior(b'E', 0x09, bytes));
    #[expect(
        unsafe_code,
        reason = "query Linux evdev EVIOCGPROP to reject accelerometer motion-sensor nodes"
    )]
    // SAFETY: `file` is a valid open descriptor and `props` is a single `unsigned long`
    // (`usize`) matching the kernel's `EVIOCGPROP` bitmap word layout.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), req, &raw mut props) };
    (rc >= 0).then_some((props & (1usize << INPUT_PROP_ACCELEROMETER)) != 0)
}

fn query_ev_key_is_gamepad(file: &File) -> Option<bool> {
    const BITS_PER_WORD: usize = usize::BITS as usize;
    const BITMAP_WORDS: usize = 768usize.div_ceil(BITS_PER_WORD);
    const BITMAP_BYTES: u32 = 96;
    let mut words = [0usize; BITMAP_WORDS];
    let req = to_ioctl_req(linux_ior(b'E', 0x20 + 1, BITMAP_BYTES));
    #[expect(
        unsafe_code,
        reason = "query Linux evdev EVIOCGBIT(EV_KEY) to filter gamepad devices from keyboards"
    )]
    // SAFETY: `file` is a valid open descriptor and `words` provides `BITMAP_BYTES` writable
    // bytes aligned to `unsigned long` (`usize`), matching the kernel's `bits_to_user` layout.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), req, words.as_mut_ptr()) };
    if rc < 0 {
        return None;
    }
    let has_gamepad_btn = GAMEPAD_PROBE_BUTTONS.iter().any(|&bit| {
        let idx = usize::from(bit) / BITS_PER_WORD;
        let shift = usize::from(bit) % BITS_PER_WORD;
        words
            .get(idx)
            .is_some_and(|&w| (w & (1usize << shift)) != 0)
    });
    Some(has_gamepad_btn)
}

/// Checks whether a Linux sysfs `capabilities/*` space-separated hexadecimal bitmap has `bit` set.
///
/// Linux prints kernel `unsigned long` words from most-significant to least-significant word
/// (word 0 is rightmost). When all words fit within 8 hex digits, this helper assumes the current
/// target's `usize::BITS` word width; for exact 32-bit-on-64-bit-kernel queries, opened `evdev`
/// descriptors are additionally checked via `EVIOCGBIT`/`EVIOCGPROP`.
#[must_use]
pub fn sysfs_bitmap_has_bit(hex_words: &str, bit: u16) -> bool {
    let words: Vec<&str> = hex_words.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let word_bits = if words.iter().any(|w| w.len() > 8) {
        64usize
    } else {
        usize::try_from(usize::BITS).unwrap_or(64)
    };
    let word_idx = usize::from(bit) / word_bits;
    let bit_in_word = usize::from(bit) % word_bits;
    let Some(word) = words.iter().rev().nth(word_idx) else {
        return false;
    };
    let Ok(val) = u64::from_str_radix(word, 16) else {
        return false;
    };
    (val & (1u64 << bit_in_word)) != 0
}

fn sysfs_key_bitmap_is_gamepad(key_hex: &str) -> bool {
    GAMEPAD_PROBE_BUTTONS
        .iter()
        .any(|&bit| sysfs_bitmap_has_bit(key_hex, bit))
}

/// Discovers readable Linux `/dev/input/event*` keyboard and gamepad device paths via sysfs.
#[must_use]
pub fn discover_evdev_devices() -> Vec<PathBuf> {
    discover_evdev_devices_for_mode(EvdevMode::KeyboardAndGamepad)
}

/// Discovers readable Linux `/dev/input/event*` device paths matching `mode` via sysfs.
#[must_use]
pub fn discover_evdev_devices_for_mode(mode: EvdevMode) -> Vec<PathBuf> {
    if let Ok(explicit) = std::env::var("RISTRETTO_EVDEV_DEVICES") {
        let paths: Vec<PathBuf> = explicit
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        if !paths.is_empty() {
            return paths;
        }
    }
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/input") else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("event") {
            continue;
        }
        let dev_dir = entry.path().join("device");
        let props_hex = std::fs::read_to_string(dev_dir.join("properties")).unwrap_or_default();
        if sysfs_bitmap_has_bit(&props_hex, INPUT_PROP_ACCELEROMETER) {
            continue;
        }
        let caps_dir = dev_dir.join("capabilities");
        let ev_hex = std::fs::read_to_string(caps_dir.join("ev")).unwrap_or_default();
        // Both keyboards and gamepads advertise `EV_KEY`; `EV_ABS`-only nodes are sensors
        // (such as the DualShock 3 `Motion Sensors` accelerometer node).
        if !sysfs_bitmap_has_bit(&ev_hex, EV_KEY) {
            continue;
        }
        if mode == EvdevMode::GamepadOnly {
            let key_hex = std::fs::read_to_string(caps_dir.join("key")).unwrap_or_default();
            if !sysfs_key_bitmap_is_gamepad(&key_hex) {
                continue;
            }
        }
        let dev_path = Path::new("/dev/input").join(name_str.as_ref());
        if dev_path.exists() {
            found.push(dev_path);
        }
    }
    found.sort();
    found
}

/// Background Linux `evdev` reader thread handle that stops cleanly on [`Drop`].
#[derive(Debug)]
pub struct EvdevReader {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EvdevReader {
    /// Spawns a background non-blocking `evdev` polling thread pushing translated keyboard and
    /// `DualShock` 3 / USB gamepad events into `virtual_backend`.
    #[must_use]
    pub fn spawn(virtual_backend: Arc<VirtualDisplayBackend>) -> Self {
        Self::spawn_with_mode(virtual_backend, EvdevMode::KeyboardAndGamepad, None)
    }

    /// Spawns a background non-blocking `evdev` polling thread that only opens gamepad devices,
    /// ignores keyboard scancodes, and only delivers input while `focus_gate` is `true`.
    #[must_use]
    pub fn spawn_gamepad_only(
        virtual_backend: Arc<VirtualDisplayBackend>,
        focus_gate: Arc<AtomicBool>,
    ) -> Self {
        Self::spawn_with_mode(virtual_backend, EvdevMode::GamepadOnly, Some(focus_gate))
    }

    #[must_use]
    fn spawn_with_mode(
        virtual_backend: Arc<VirtualDisplayBackend>,
        mode: EvdevMode,
        focus_gate: Option<Arc<AtomicBool>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("ristretto-evdev".to_owned())
            .spawn(move || {
                run_evdev_loop(&virtual_backend, &stop_flag, mode, focus_gate.as_deref());
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for EvdevReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(0)
}

fn open_nonblocking(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()
}

struct OpenEvdevDevice {
    path: PathBuf,
    file: File,
    translator: EvdevTranslator,
}

fn open_evdev_device(path: PathBuf, mode: EvdevMode) -> Option<OpenEvdevDevice> {
    let file = open_nonblocking(&path)?;
    if query_is_accelerometer(&file) == Some(true) {
        return None;
    }
    let is_gamepad = query_ev_key_is_gamepad(&file);
    if mode == EvdevMode::GamepadOnly && is_gamepad == Some(false) {
        return None;
    }
    let mut translator = EvdevTranslator::with_mode(mode);
    // Only translate `EV_ABS` stick/hat axes for confirmed gamepads (or synthetic non-ioctl test
    // files); non-gamepad `EV_KEY + EV_ABS` devices like touchpads/touchscreens must not emit
    // phantom arrow keys.
    let enable_abs = is_gamepad != Some(false);
    translator.set_abs_axes_enabled(enable_abs);
    if enable_abs {
        for axis in [ABS_X, ABS_Y, ABS_RX] {
            if let Some(range) = query_abs_range(&file, axis) {
                translator.set_axis_range(axis, range);
            }
        }
    }
    Some(OpenEvdevDevice {
        path,
        file,
        translator,
    })
}

fn poll_open_devices(
    devices: &mut Vec<OpenEvdevDevice>,
    target_window: Option<WindowId>,
    allow_dispatch: bool,
    ts: i64,
    pending: &mut Vec<DisplayEvent>,
) -> bool {
    let mut packet = [0u8; INPUT_EVENT_SIZE];
    let mut any_read = false;
    let mut idx = 0;
    while idx < devices.len() {
        let mut disconnected = false;
        if let Some(dev) = devices.get_mut(idx) {
            loop {
                match dev.file.read_exact(&mut packet) {
                    Ok(()) => {
                        any_read = true;
                        if allow_dispatch && let Some(win) = target_window {
                            let ev = parse_input_event(&packet);
                            dev.translator.translate(win, ev, ts, pending);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            let mut removed = devices.swap_remove(idx);
            if let Some(win) = target_window {
                removed.translator.release_all(win, ts, pending);
            }
        } else {
            idx += 1;
        }
    }
    any_read
}

fn run_evdev_loop(
    backend: &VirtualDisplayBackend,
    stop: &AtomicBool,
    mode: EvdevMode,
    focus_gate: Option<&AtomicBool>,
) {
    let mut devices: Vec<OpenEvdevDevice> = Vec::new();
    for path in discover_evdev_devices_for_mode(mode) {
        if let Some(dev) = open_evdev_device(path, mode) {
            devices.push(dev);
        }
    }

    let mut pending = Vec::with_capacity(8);
    let mut rescan_ticks = 0u32;
    let mut last_target: Option<WindowId> = None;
    let mut was_focused = focus_gate.is_none_or(|g| g.load(Ordering::Acquire));

    while !stop.load(Ordering::Relaxed) {
        // Periodically rescan for hot-plugged Bluetooth DualShock 3 or USB keyboards (~2s).
        rescan_ticks = rescan_ticks.wrapping_add(1);
        if rescan_ticks.is_multiple_of(500) {
            for path in discover_evdev_devices_for_mode(mode) {
                if !devices.iter().any(|d| d.path == path)
                    && let Some(dev) = open_evdev_device(path, mode)
                {
                    devices.push(dev);
                }
            }
        }

        let is_focused = focus_gate.is_none_or(|g| g.load(Ordering::Acquire));
        let target_window = backend.focused_window().or_else(|| {
            if focus_gate.is_some() {
                None
            } else {
                backend
                    .all_window_snapshots()
                    .into_iter()
                    .rev()
                    .find(|w| w.visible)
                    .map(|w| w.id)
            }
        });

        let ts = now_ms();
        if was_focused
            && !is_focused
            && let Some(win) = last_target.or(target_window)
        {
            for dev in &mut devices {
                dev.translator.release_all(win, ts, &mut pending);
            }
        }
        was_focused = is_focused;
        if let Some(win) = target_window {
            last_target = Some(win);
        }

        let any_read = poll_open_devices(&mut devices, target_window, is_focused, ts, &mut pending);

        if !pending.is_empty() {
            for event in pending.drain(..) {
                backend.push_event(event);
            }
        }

        if !any_read {
            thread::sleep(Duration::from_millis(4));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::DisplayBackend;

    fn make_raw_packet(ev_type: u16, code: u16, value: i32) -> [u8; INPUT_EVENT_SIZE] {
        let mut buf = [0u8; INPUT_EVENT_SIZE];
        #[cfg(any(
            target_pointer_width = "64",
            all(target_arch = "x86_64", target_pointer_width = "32")
        ))]
        let base = 16usize;
        #[cfg(not(any(
            target_pointer_width = "64",
            all(target_arch = "x86_64", target_pointer_width = "32")
        )))]
        let base = 8usize;
        if let Some(payload) = buf.get_mut(base..base + 8) {
            let (ty_dst, rest) = payload.split_at_mut(2);
            let (code_dst, val_dst) = rest.split_at_mut(2);
            ty_dst.copy_from_slice(&ev_type.to_ne_bytes());
            code_dst.copy_from_slice(&code.to_ne_bytes());
            val_dst.copy_from_slice(&value.to_ne_bytes());
        }
        buf
    }

    #[test]
    fn test_evdev_keyboard_and_dualshock3_translation() {
        let win = WindowId(1);
        let mut tr = EvdevTranslator::new();
        let mut out = Vec::new();

        // Keyboard press 'a' (KEY_A = 30) -> KeyPressed + KeyTyped
        let pkt = make_raw_packet(EV_KEY, 30, 1);
        let ev = parse_input_event(&pkt);
        tr.translate(win, ev, 100, &mut out);
        assert_eq!(out.len(), 2);
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyPressed {
                key_code: vk::A,
                raw_code: 38,
                ..
            })
        ));
        assert!(matches!(
            out.get(1),
            Some(DisplayEvent::KeyTyped { ch: 'a', .. })
        ));
        out.clear();

        // DualShock 3 Cross button (BTN_SOUTH) -> DOOM Fire (VK_CONTROL)
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_KEY,
                code: BTN_SOUTH,
                value: 1,
            },
            110,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyPressed {
                key_code: vk::CONTROL,
                ..
            })
        ));
        out.clear();

        // DualShock 3 left stick pushed up (0..255 range, value = 10 -> VK_UP)
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_ABS,
                code: ABS_Y,
                value: 10,
            },
            120,
            &mut out,
        );
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyPressed {
                key_code: vk::UP,
                ..
            })
        ));
        out.clear();

        // Center stick (128) -> releases VK_UP
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_ABS,
                code: ABS_Y,
                value: 128,
            },
            130,
            &mut out,
        );
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyReleased {
                key_code: vk::UP,
                ..
            })
        ));
        out.clear();

        // Verify VirtualDisplayBackend accepts pushed events cleanly.
        let vb = VirtualDisplayBackend::new(640, 400);
        vb.push_event(DisplayEvent::KeyPressed {
            window: win,
            key_code: vk::ENTER,
            key_char: Some('\n'),
            modifiers: Modifiers::empty(),
            key_location: vk::LOCATION_STANDARD,
            raw_code: vk_to_x11_keycode(vk::ENTER),
            timestamp_ms: 140,
        });
        assert!(vb.poll_event().is_some());
    }

    #[test]
    fn test_signed_stick_calibration_trigger_and_independent_axes() {
        let win = WindowId(1);
        let mut tr = EvdevTranslator::with_mode(EvdevMode::GamepadOnly);
        tr.set_axis_range(ABS_X, AxisRange::SIGNED_16BIT);
        tr.set_axis_range(ABS_RX, AxisRange::SIGNED_16BIT);
        tr.set_axis_range(ABS_Y, AxisRange::SIGNED_16BIT);
        let mut out = Vec::new();

        // Centered signed stick (0) and slight positive drift (50, 200) must stay neutral.
        for val in [0, 50, 79, 200, -500] {
            assert_eq!(
                classify_axis_value(val, AxisRange::SIGNED_16BIT),
                (false, false)
            );
            tr.translate(
                win,
                RawInputEvent {
                    ev_type: EV_ABS,
                    code: ABS_X,
                    value: val,
                },
                10,
                &mut out,
            );
        }
        // Released L2 analog trigger (ABS_Z == 0) must NOT emit VK_LEFT.
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_ABS,
                code: ABS_Z,
                value: 0,
            },
            20,
            &mut out,
        );
        // Keyboard scancodes must be ignored in GamepadOnly mode.
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_KEY,
                code: 30, // KEY_A
                value: 1,
            },
            25,
            &mut out,
        );
        assert_eq!(out, Vec::new());

        // Push ABS_X left -> emits VK_LEFT pressed.
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_ABS,
                code: ABS_X,
                value: -25_000,
            },
            30,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyPressed {
                key_code: vk::LEFT,
                ..
            })
        ));
        out.clear();

        // Neutral report on ABS_RX must NOT release VK_LEFT held by ABS_X.
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_ABS,
                code: ABS_RX,
                value: 0,
            },
            40,
            &mut out,
        );
        assert_eq!(out, Vec::new());

        // release_all cleanly releases held VK_LEFT.
        tr.release_all(win, 50, &mut out);
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyReleased {
                key_code: vk::LEFT,
                ..
            })
        ));
    }

    #[test]
    fn test_left_right_shift_modifiers_and_sysfs_gamepad_filter() {
        let win = WindowId(1);
        let mut tr = EvdevTranslator::new();
        let mut out = Vec::new();

        // Press Left Shift (42), press Right Shift (54), release Right Shift -> SHIFT stays active.
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_KEY,
                code: 42,
                value: 1,
            },
            1,
            &mut out,
        );
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_KEY,
                code: 54,
                value: 1,
            },
            2,
            &mut out,
        );
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_KEY,
                code: 54,
                value: 0,
            },
            3,
            &mut out,
        );
        out.clear();

        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_KEY,
                code: 30, // KEY_A -> should still be uppercase 'A'
                value: 1,
            },
            4,
            &mut out,
        );
        assert!(matches!(
            out.get(1),
            Some(DisplayEvent::KeyTyped { ch: 'A', modifiers, .. })
                if modifiers.contains(Modifiers::SHIFT)
        ));

        // Sysfs key bitmap checks: 64-bit keyboard vs DualShock 3 (BTN_SOUTH = 0x130 = 4*64 + 48).
        let keyboard_caps = "120013";
        assert!(!sysfs_key_bitmap_is_gamepad(keyboard_caps));
        let gamepad_caps_64 = "1000000000000 0 0 0 0";
        assert!(sysfs_bitmap_has_bit(gamepad_caps_64, BTN_SOUTH));
        assert!(sysfs_key_bitmap_is_gamepad(gamepad_caps_64));
        // Accelerometer property bit (bit 6 = 0x40) detection.
        assert!(sysfs_bitmap_has_bit("40", INPUT_PROP_ACCELEROMETER));
        assert!(!sysfs_bitmap_has_bit("0", INPUT_PROP_ACCELEROMETER));

        // Disabling EV_ABS translation (touchpads/touchscreens) suppresses phantom arrow keys
        // while keeping keyboard events intact.
        let mut touchpad_tr = EvdevTranslator::new();
        touchpad_tr.set_abs_axes_enabled(false);
        let mut tp_out = Vec::new();
        touchpad_tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_ABS,
                code: ABS_X,
                value: 10,
            },
            5,
            &mut tp_out,
        );
        assert_eq!(tp_out, Vec::new());
    }

    #[test]
    fn test_dualshock2_buttons_weapon_cycling_and_gamepad_probe() {
        let win = WindowId(3);
        let mut tr = EvdevTranslator::with_mode(EvdevMode::GamepadOnly);
        let mut out = Vec::new();

        // Verify all DualShock 2 BTN_JOYSTICK button mappings (0x120..=0x129).
        let expected_buttons = [
            (BTN_DS2_TRIANGLE, vk::SHIFT, vk::LOCATION_LEFT, None),
            (BTN_DS2_L2, vk::SHIFT, vk::LOCATION_LEFT, None),
            (BTN_DS2_CIRCLE, vk::SPACE, vk::LOCATION_STANDARD, Some(' ')),
            (BTN_DS2_SQUARE, vk::SPACE, vk::LOCATION_STANDARD, Some(' ')),
            (BTN_DS2_CROSS, vk::CONTROL, vk::LOCATION_LEFT, None),
            (BTN_DS2_R2, vk::CONTROL, vk::LOCATION_LEFT, None),
            (BTN_DS2_L1, vk::COMMA, vk::LOCATION_STANDARD, Some(',')),
            (BTN_DS2_R1, vk::PERIOD, vk::LOCATION_STANDARD, Some('.')),
            (BTN_DS2_SELECT, vk::TAB, vk::LOCATION_STANDARD, Some('\t')),
            (BTN_DS2_START, vk::ENTER, vk::LOCATION_STANDARD, Some('\n')),
        ];
        for (btn, exp_vk, exp_loc, exp_ch) in expected_buttons {
            assert_eq!(gamepad_button_to_vk(btn), Some((exp_vk, exp_loc, exp_ch)));
        }

        // Press DualShock 2 Cross (0x122) via parsed raw packet -> VK_CONTROL pressed.
        let pkt = make_raw_packet(EV_KEY, BTN_DS2_CROSS, 1);
        tr.translate(win, parse_input_event(&pkt), 10, &mut out);
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyPressed {
                key_code: vk::CONTROL,
                key_location: vk::LOCATION_LEFT,
                ..
            })
        ));
        out.clear();

        // release_all cleanly releases held DualShock 2 Cross button.
        tr.release_all(win, 20, &mut out);
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyReleased {
                key_code: vk::CONTROL,
                ..
            })
        ));
        out.clear();

        // DualShock 2 R3 cycles weapon slot 2 -> 3 ('3'); L3 cycles back 3 -> 2 ('2') -> 1 -> 7.
        tr.translate(
            win,
            RawInputEvent {
                ev_type: EV_KEY,
                code: BTN_DS2_R3,
                value: 1,
            },
            30,
            &mut out,
        );
        assert!(matches!(
            out.first(),
            Some(DisplayEvent::KeyPressed {
                key_code: vk::KEY_3,
                key_char: Some('3'),
                ..
            })
        ));
        assert!(matches!(
            out.last(),
            Some(DisplayEvent::KeyReleased {
                key_code: vk::KEY_3,
                ..
            })
        ));
        out.clear();

        for expected_slot in [(vk::KEY_2, '2'), (vk::KEY_1, '1'), (vk::KEY_7, '7')] {
            tr.translate(
                win,
                RawInputEvent {
                    ev_type: EV_KEY,
                    code: BTN_DS2_L3,
                    value: 1,
                },
                40,
                &mut out,
            );
            assert!(matches!(
                out.first(),
                Some(DisplayEvent::KeyPressed {
                    key_code,
                    key_char: Some(ch),
                    ..
                }) if *key_code == expected_slot.0 && *ch == expected_slot.1
            ));
            out.clear();
        }

        // Sysfs DualShock 2 capability bitmap containing only BTN_DS2_CROSS (0x122):
        // On 64-bit word width: 0x122 = 290 = 4 * 64 + 34 -> bit 34 = 0x4_0000_0000 in word 4.
        let ds2_caps_64 = "400000000 0 0 0 0";
        assert!(sysfs_bitmap_has_bit(ds2_caps_64, BTN_DS2_CROSS));
        assert!(sysfs_key_bitmap_is_gamepad(ds2_caps_64));
    }

    #[test]
    fn test_poll_open_devices_drops_disconnected_eof_device_and_releases_keys() -> io::Result<()> {
        let tmp =
            std::env::temp_dir().join(format!("ristretto-evdev-eof-{}.bin", std::process::id()));
        let pkt = make_raw_packet(EV_KEY, BTN_SOUTH, 1);
        std::fs::write(&tmp, pkt)?;
        let dev = open_evdev_device(tmp.clone(), EvdevMode::GamepadOnly)
            .ok_or_else(|| io::Error::other("failed to open temp evdev file"))?;
        let mut devices = vec![dev];
        let mut pending = Vec::new();
        let read_any = poll_open_devices(&mut devices, Some(WindowId(7)), true, 100, &mut pending);
        let _ = std::fs::remove_file(&tmp);

        assert!(read_any);
        assert!(
            devices.is_empty(),
            "device returning EOF/ENODEV must be dropped so hot-replug can reopen it"
        );
        assert_eq!(pending.len(), 2);
        assert!(matches!(
            pending.first(),
            Some(DisplayEvent::KeyPressed {
                key_code: vk::CONTROL,
                ..
            })
        ));
        assert!(matches!(
            pending.get(1),
            Some(DisplayEvent::KeyReleased {
                key_code: vk::CONTROL,
                ..
            })
        ));
        Ok(())
    }
}
