//! Pure-Rust Linux `evdev` (`/dev/input/event*`) keyboard and gamepad (`DualShock` 3 / Sixaxis /
//! USB HID) input reader for [`VirtualDisplayBackend`].
//!
//! Translates Linux input events directly into AWT [`DisplayEvent`]s (`KeyPressed`, `KeyTyped`,
//! `KeyReleased`) with deterministic synthetic X11 keycodes ([`vk_to_x11_keycode`]), enabling
//! interactive DOOM gameplay under both direct `/dev/fb0` and lightweight X11 software sessions
//! without requiring `winit` or `libinput`.

#![forbid(unsafe_code)]

use crate::keycodes::{vk, vk_to_x11_keycode};
use crate::virtual_backend::VirtualDisplayBackend;
use ristretto_types::{DisplayBackend, DisplayEvent, Modifiers, WindowId};
use std::fs::{File, OpenOptions};
use std::io::Read;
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

// Linux `BTN_*` codes for DualShock 3 / Sixaxis / standard USB gamepads.
pub const BTN_SOUTH: u16 = 0x130; // Cross / A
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

/// Decoded Linux `struct input_event`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RawInputEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
}

/// Byte size of kernel `struct input_event` on the target pointer width (`24` on 64-bit Linux,
/// `16` on 32-bit Linux).
#[cfg(target_pointer_width = "64")]
pub const INPUT_EVENT_SIZE: usize = 24;
#[cfg(target_pointer_width = "32")]
pub const INPUT_EVENT_SIZE: usize = 16;

/// Parses a single native-endian Linux `struct input_event` packet.
#[must_use]
pub fn parse_input_event(buf: &[u8; INPUT_EVENT_SIZE]) -> RawInputEvent {
    #[cfg(target_pointer_width = "64")]
    let base = 16usize;
    #[cfg(target_pointer_width = "32")]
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

/// Maps a Linux `evdev` `KEY_*` scancode to `(vk_code, key_location, unshifted_char, shifted_char)`.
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

/// Maps `DualShock` 3 / Sixaxis / standard Linux gamepad buttons directly to DOOM AWT keys.
///
/// - D-pad -> Arrow keys (move/turn)
/// - Cross (`BTN_SOUTH`) / R2 (`BTN_TR2`) -> `VK_CONTROL` (Fire)
/// - Circle (`BTN_EAST`) / Square (`BTN_WEST`) -> `VK_SPACE` (Use / Open doors)
/// - Triangle (`BTN_NORTH`) / L2 (`BTN_TL2`) -> `VK_SHIFT` (Run)
/// - L1 (`BTN_TL`) -> `VK_COMMA` (Strafe Left)
/// - R1 (`BTN_TR`) -> `VK_PERIOD` (Strafe Right)
/// - Start (`BTN_START`) -> `VK_ENTER` (Confirm / Start game)
/// - Select (`BTN_SELECT`) -> `VK_TAB` (Automap)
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
        BTN_SOUTH | BTN_TR2 => (CONTROL, LOCATION_LEFT, None),
        BTN_EAST | BTN_WEST => (SPACE, LOCATION_STANDARD, Some(' ')),
        BTN_NORTH | BTN_TL2 => (SHIFT, LOCATION_LEFT, None),
        BTN_TL => (COMMA, LOCATION_STANDARD, Some(',')),
        BTN_TR => (PERIOD, LOCATION_STANDARD, Some('.')),
        BTN_START => (ENTER, LOCATION_STANDARD, Some('\n')),
        BTN_SELECT => (TAB, LOCATION_STANDARD, Some('\t')),
        BTN_MODE => (ESCAPE, LOCATION_STANDARD, Some('\x1B')),
        _ => return None,
    };
    Some(entry)
}

/// Tracks keyboard modifiers and analog stick/hat virtual key states for an `evdev` session.
#[derive(Debug, Default)]
pub struct EvdevTranslator {
    modifiers: Modifiers,
    stick_bits: u8,
    weapon_slot: u8,
}

impl EvdevTranslator {
    const STICK_UP: u8 = 1 << 0;
    const STICK_DOWN: u8 = 1 << 1;
    const STICK_LEFT: u8 = 1 << 2;
    const STICK_RIGHT: u8 = 1 << 3;

    /// Creates a new translator starting on DOOM weapon slot `2` (pistol).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            modifiers: Modifiers::empty(),
            stick_bits: 0,
            weapon_slot: 2,
        }
    }

    fn update_modifier(&mut self, vk_code: i32, pressed: bool) {
        let bit = match vk_code {
            vk::SHIFT => Modifiers::SHIFT,
            vk::CONTROL => Modifiers::CTRL,
            vk::ALT => Modifiers::ALT,
            vk::META => Modifiers::META,
            _ => return,
        };
        if pressed {
            self.modifiers |= bit;
        } else {
            self.modifiers.remove(bit);
        }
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
        self.update_modifier(vk_code, pressed);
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

    fn sync_axis_pair(
        &mut self,
        window: WindowId,
        axis_is_y: bool,
        active: (bool, bool),
        ts: i64,
        out: &mut Vec<DisplayEvent>,
    ) {
        let (neg_state, pos_state) = active;
        let (neg_vk, pos_vk, neg_bit, pos_bit) = if axis_is_y {
            (vk::UP, vk::DOWN, Self::STICK_UP, Self::STICK_DOWN)
        } else {
            (vk::LEFT, vk::RIGHT, Self::STICK_LEFT, Self::STICK_RIGHT)
        };
        let cur_neg = (self.stick_bits & neg_bit) != 0;
        if neg_state != cur_neg {
            if neg_state {
                self.stick_bits |= neg_bit;
            } else {
                self.stick_bits &= !neg_bit;
            }
            self.emit_key(
                window,
                (neg_vk, vk::LOCATION_STANDARD, None),
                neg_state,
                ts,
                out,
            );
        }
        let cur_pos = (self.stick_bits & pos_bit) != 0;
        if pos_state != cur_pos {
            if pos_state {
                self.stick_bits |= pos_bit;
            } else {
                self.stick_bits &= !pos_bit;
            }
            self.emit_key(
                window,
                (pos_vk, vk::LOCATION_STANDARD, None),
                pos_state,
                ts,
                out,
            );
        }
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
        if let Some((vk_code, loc, ch_lo, ch_hi)) = linux_key_to_vk(ev.code) {
            let ch = if self.modifiers.contains(Modifiers::SHIFT) {
                ch_hi
            } else {
                ch_lo
            };
            self.emit_key(window, (vk_code, loc, ch), pressed, timestamp_ms, out);
        } else if let Some(key) = gamepad_button_to_vk(ev.code) {
            if ev.value != 2 {
                self.emit_key(window, key, pressed, timestamp_ms, out);
            }
        } else if (ev.code == BTN_THUMBL || ev.code == BTN_THUMBR) && ev.value == 1 {
            // Cycle DOOM weapon keys `1..=7` on L3/R3 click.
            if ev.code == BTN_THUMBR {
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
        match ev.code {
            ABS_HAT0X => {
                self.sync_axis_pair(
                    window,
                    false,
                    (ev.value < 0, ev.value > 0),
                    timestamp_ms,
                    out,
                );
            }
            ABS_HAT0Y => {
                self.sync_axis_pair(
                    window,
                    true,
                    (ev.value < 0, ev.value > 0),
                    timestamp_ms,
                    out,
                );
            }
            // DualShock 3 uses unsigned 0..255 (center 128); modern HID often uses -32768..32767.
            ABS_X | ABS_RX | ABS_Z => {
                let active = classify_stick_axis(ev.value);
                self.sync_axis_pair(window, false, active, timestamp_ms, out);
            }
            ABS_Y => {
                let active = classify_stick_axis(ev.value);
                self.sync_axis_pair(window, true, active, timestamp_ms, out);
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

/// Classifies an analog stick value into `(negative_active, positive_active)` supporting both
/// `DualShock` 3's `0..=255` (center `128`, deadzone `±48`) and signed `-32768..=32767` (center `0`,
/// deadzone `±10000`).
#[must_use]
pub const fn classify_stick_axis(val: i32) -> (bool, bool) {
    if val >= 0 && val <= 255 {
        (val < 80, val > 176)
    } else {
        (val < -10_000, val > 10_000)
    }
}

/// Discovers readable Linux `/dev/input/event*` keyboard and gamepad device paths via sysfs
/// without requiring any `unsafe` `ioctl` calls.
#[must_use]
pub fn discover_evdev_devices() -> Vec<PathBuf> {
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
        let caps_dir = entry.path().join("device").join("capabilities");
        let ev_hex = std::fs::read_to_string(caps_dir.join("ev")).unwrap_or_default();
        let ev_bits = u64::from_str_radix(ev_hex.trim(), 16).unwrap_or(0);
        // Require `EV_KEY` (bit 1) or `EV_ABS` (bit 3).
        if (ev_bits & ((1 << EV_KEY) | (1 << EV_ABS))) == 0 {
            continue;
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
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("ristretto-evdev".to_owned())
            .spawn(move || run_evdev_loop(&virtual_backend, &stop_flag))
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
        .custom_flags(0x800) // O_NONBLOCK on Linux (same 04000 octal across x86_64 & powerpc64)
        .open(path)
        .ok()
}

fn run_evdev_loop(backend: &VirtualDisplayBackend, stop: &AtomicBool) {
    let mut devices: Vec<(PathBuf, File)> = Vec::new();
    for path in discover_evdev_devices() {
        if let Some(file) = open_nonblocking(&path) {
            devices.push((path, file));
        }
    }

    let mut translator = EvdevTranslator::new();
    let mut packet = [0u8; INPUT_EVENT_SIZE];
    let mut pending = Vec::with_capacity(8);
    let mut rescan_ticks = 0u32;

    while !stop.load(Ordering::Relaxed) {
        // Periodically rescan for hot-plugged Bluetooth DualShock 3 or USB keyboards (~2s).
        rescan_ticks = rescan_ticks.wrapping_add(1);
        if rescan_ticks.is_multiple_of(500) {
            for path in discover_evdev_devices() {
                if !devices.iter().any(|(p, _)| p == &path)
                    && let Some(file) = open_nonblocking(&path)
                {
                    devices.push((path, file));
                }
            }
        }

        let focused = backend
            .all_window_snapshots()
            .into_iter()
            .rev()
            .find(|w| w.visible)
            .map(|w| w.id);

        let mut any_read = false;
        let ts = now_ms();
        for (_, file) in &mut devices {
            while file.read_exact(&mut packet).is_ok() {
                any_read = true;
                if let Some(win) = focused {
                    let ev = parse_input_event(&packet);
                    translator.translate(win, ev, ts, &mut pending);
                }
            }
        }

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
        #[cfg(target_pointer_width = "64")]
        let base = 16usize;
        #[cfg(target_pointer_width = "32")]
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
}
