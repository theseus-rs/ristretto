use crate::java::lang::thread::{ThreadState, set_thread_status};
use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::nsevent::{java_vk_to_mac_keycode, modifiers_to_ns_flags};
use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicBool, AtomicI64, Ordering};
use ristretto_classfile::VersionSpecification::{Any, Equal, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::{GcObject, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::handles::ThreadHandle;
use ristretto_types::{
    DEFAULT_SYSTEM_COLORS, DisplayEvent, JavaObject, Modifiers, MouseButton, Parameters, Result,
    ScreenInfo, Thread, VM, VmExitState, WindowId, WindowState,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

/// Aqua `appleColors` default ARGB palette (5 entries).
const DEFAULT_APPLE_COLORS: [u32; 5] = [
    0xFF_3B_82_F6, // KEYBOARD_FOCUS_COLOR
    0xFF_D4_D4_D4, // INACTIVE_SELECTION_BACKGROUND_COLOR
    0xFF_00_00_00, // INACTIVE_SELECTION_FOREGROUND_COLOR
    0xFF_FF_FF_FF, // SELECTED_CONTROL_TEXT_COLOR
    0xFF_00_60_DF, // CELL_HIGHLIGHT_COLOR
];

/// Cocoa `NSEventType` constants matching `sun.lwawt.macosx.CocoaConstants`.
const NS_LEFT_MOUSE_DOWN: i32 = 1;
const NS_LEFT_MOUSE_UP: i32 = 2;
const NS_RIGHT_MOUSE_DOWN: i32 = 3;
const NS_RIGHT_MOUSE_UP: i32 = 4;
const NS_MOUSE_MOVED: i32 = 5;
const NS_LEFT_MOUSE_DRAGGED: i32 = 6;
const NS_RIGHT_MOUSE_DRAGGED: i32 = 7;
const NS_MOUSE_ENTERED: i32 = 8;
const NS_MOUSE_EXITED: i32 = 9;
const NS_KEY_DOWN: i32 = 10;
const NS_KEY_UP: i32 = 11;
const NS_SCROLL_WHEEL: i32 = 22;
const NS_OTHER_MOUSE_DOWN: i32 = 25;
const NS_OTHER_MOUSE_UP: i32 = 26;
const NS_OTHER_MOUSE_DRAGGED: i32 = 27;

/// Standard `CDataTransferer` pasteboard format IDs.
pub(crate) const CF_STRING: i64 = 1;
pub(crate) const CF_FILE: i64 = 2;
pub(crate) const CF_TIFF: i64 = 3;
pub(crate) const CF_RICH_TEXT: i64 = 4;
pub(crate) const CF_HTML: i64 = 5;
pub(crate) const CF_PDF: i64 = 6;
pub(crate) const CF_URL: i64 = 7;
pub(crate) const CF_PNG: i64 = 8;
pub(crate) const CF_JPEG: i64 = 9;
pub(crate) const CF_XPICT: i64 = 10;

/// Metadata for an `NSWindow` created via `CPlatformWindow.nativeCreateNSWindow`.
#[derive(Clone, Debug)]
#[expect(clippy::struct_excessive_bools)]
pub(crate) struct NsWindowRecord {
    pub backend_window: Option<WindowId>,
    pub ns_view_ptr: i64,
    pub owner_ptr: i64,
    pub style_bits: i32,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
    pub enabled: bool,
    pub zoomed: bool,
    pub iconified: bool,
    pub fullscreen: bool,
    pub opaque: bool,
    pub alpha: f32,
    pub background_argb: u32,
    pub level: i32,
    pub min_size: Option<(u32, u32)>,
    pub max_size: Option<(u32, u32)>,
    pub represented_filename: String,
    pub menu_bar_ptr: i64,
    pub children: Vec<i64>,
    pub first_responder: i64,
    pub platform_window: Option<Value>,
}

/// Metadata for an `NSView` created via `CPlatformView.nativeCreateView` or `CPlatformComponent`.
#[derive(Clone, Debug)]
pub(crate) struct NsViewRecord {
    pub ns_window_ptr: i64,
    pub window_layer_ptr: i64,
    pub superview_ptr: i64,
    pub subviews: Vec<i64>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub hidden: bool,
    pub auto_resizable: bool,
    pub tooltip: String,
    pub platform_view: Option<Value>,
}

/// In-memory `NSImage` representation for `CImage`.
#[derive(Clone, Debug)]
pub(crate) struct NsImageRecord {
    pub width: u32,
    pub height: u32,
    pub logical_width: f64,
    pub logical_height: f64,
    pub pixels: Vec<u32>,
}

/// In-memory Cocoa menu / menu bar / menu item record.
#[expect(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default)]
pub(crate) struct MacMenuRecord {
    pub parent: i64,
    pub label: String,
    pub tooltip: String,
    pub enabled: bool,
    pub checked: bool,
    pub is_checkbox: bool,
    pub is_separator: bool,
    pub image_ptr: i64,
    pub help_menu: i64,
    pub items: Vec<i64>,
    pub shortcut_char: u16,
    pub shortcut_keycode: i32,
    pub shortcut_mods: i32,
}

/// In-memory tray icon record.
#[derive(Clone, Debug, Default)]
pub(crate) struct MacTrayIconRecord {
    pub backend_id: u64,
    pub tooltip: String,
    pub image_ptr: i64,
}

/// State tracked per `JRSUIControl` native `CFDictionary` handle.
#[derive(Clone, Debug, Default)]
pub(crate) struct JrsuiControlState {
    pub flipped: bool,
    pub encoded_state: i64,
    pub values: AHashMap<i32, f64>,
}

/// Stored override for `CGraphicsDevice.nativeSetDisplayMode`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DisplayModeOverride {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u32,
    pub refresh_rate: u32,
}

/// Cached `OSXOffScreenSurfaceData` graphics state buffers for a surface `pData`.
#[derive(Clone, Debug)]
pub(crate) struct OsxSurfaceBuffers {
    pub graphics_states: Value,
    pub graphics_states_object: Value,
    pub image_info: Value,
}

/// Per-VM macOS Cocoa / LWAWT / Aqua L&F state.
#[derive(Debug)]
pub(crate) struct MacOsAwtState {
    next_format_id: AtomicI64,
    pub app_active: AtomicBool,
    pub pump_started: AtomicBool,
    pub allow_automatic_tabbing: AtomicBool,
    pub allows_cursor_in_bg: AtomicBool,
    pub sudden_termination_disabled: AtomicBool,
    pub dock_icon_image: AtomicI64,
    pub dock_menu: AtomicI64,
    pub default_menu_bar: AtomicI64,
    pub pasteboard_change_count: AtomicI64,
    pub last_checked_change_count: AtomicI64,
    pub ns_windows: RwLock<AHashMap<i64, NsWindowRecord>>,
    pub ns_views: RwLock<AHashMap<i64, NsViewRecord>>,
    pub backend_to_ns_window: RwLock<AHashMap<WindowId, i64>>,
    pub images: RwLock<AHashMap<i64, NsImageRecord>>,
    pub menus: RwLock<AHashMap<i64, MacMenuRecord>>,
    pub tray_icons: RwLock<AHashMap<i64, MacTrayIconRecord>>,
    pub jrsui_controls: RwLock<AHashMap<i64, JrsuiControlState>>,
    pub pasteboard_formats: RwLock<AHashMap<i64, String>>,
    pub pasteboard_format_ids: RwLock<AHashMap<String, i64>>,
    pub pasteboard_data: RwLock<AHashMap<i64, Vec<u8>>>,
    pub declared_formats: RwLock<Vec<i64>>,
    pub mediators: RwLock<AHashMap<i64, (Arc<Notify>, bool)>>,
    pub dnd_handles: RwLock<AHashMap<i64, ()>>,
    pub print_infos: RwLock<AHashMap<i64, ()>>,
    pub display_modes: RwLock<AHashMap<i32, DisplayModeOverride>>,
    pub osx_surfaces: RwLock<AHashMap<i64, OsxSurfaceBuffers>>,
    pub buffered_image_surfaces: RwLock<Vec<(GcObject, Value)>>,
}

impl Default for MacOsAwtState {
    fn default() -> Self {
        let mut formats = AHashMap::new();
        let mut format_ids = AHashMap::new();
        let predefined: &[(i64, &str)] = &[
            (CF_STRING, "STRING"),
            (CF_FILE, "FILE_NAME"),
            (CF_TIFF, "TIFF"),
            (CF_RICH_TEXT, "RICH_TEXT"),
            (CF_HTML, "HTML"),
            (CF_PDF, "PDF"),
            (CF_URL, "URL"),
            (CF_PNG, "PNG"),
            (CF_JPEG, "JFIF"),
            (CF_XPICT, "XPICT"),
        ];
        for &(id, name) in predefined {
            formats.insert(id, name.to_string());
            format_ids.insert(name.to_string(), id);
        }
        Self {
            next_format_id: AtomicI64::new(100),
            app_active: AtomicBool::new(true),
            pump_started: AtomicBool::new(false),
            allow_automatic_tabbing: AtomicBool::new(false),
            allows_cursor_in_bg: AtomicBool::new(false),
            sudden_termination_disabled: AtomicBool::new(false),
            dock_icon_image: AtomicI64::new(0),
            dock_menu: AtomicI64::new(0),
            default_menu_bar: AtomicI64::new(0),
            pasteboard_change_count: AtomicI64::new(0),
            last_checked_change_count: AtomicI64::new(0),
            ns_windows: RwLock::new(AHashMap::new()),
            ns_views: RwLock::new(AHashMap::new()),
            backend_to_ns_window: RwLock::new(AHashMap::new()),
            images: RwLock::new(AHashMap::new()),
            menus: RwLock::new(AHashMap::new()),
            tray_icons: RwLock::new(AHashMap::new()),
            jrsui_controls: RwLock::new(AHashMap::new()),
            pasteboard_formats: RwLock::new(formats),
            pasteboard_format_ids: RwLock::new(format_ids),
            pasteboard_data: RwLock::new(AHashMap::new()),
            declared_formats: RwLock::new(Vec::new()),
            mediators: RwLock::new(AHashMap::new()),
            dnd_handles: RwLock::new(AHashMap::new()),
            print_infos: RwLock::new(AHashMap::new()),
            display_modes: RwLock::new(AHashMap::new()),
            osx_surfaces: RwLock::new(AHashMap::new()),
            buffered_image_surfaces: RwLock::new(Vec::new()),
        }
    }
}

impl MacOsAwtState {
    /// Returns (or initializes) the per-VM [`MacOsAwtState`].
    ///
    /// # Errors
    /// Returns an error if the VM resource manager fails.
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Returns the per-VM [`MacOsAwtState`] if already initialized.
    #[must_use]
    pub(crate) fn try_for_vm<V: VM + ?Sized>(vm: &V) -> Option<Arc<Self>> {
        vm.resource_manager().get::<Self>()
    }

    /// Registers a pasteboard format name and returns its unique non-zero ID.
    pub(crate) fn register_pasteboard_format(&self, name: &str) -> i64 {
        if let Some(&id) = self.pasteboard_format_ids.read().get(name) {
            return id;
        }
        let mut by_name = self.pasteboard_format_ids.write();
        if let Some(&id) = by_name.get(name) {
            return id;
        }
        let id = self.next_format_id.fetch_add(1, Ordering::Relaxed);
        by_name.insert(name.to_string(), id);
        self.pasteboard_formats.write().insert(id, name.to_string());
        id
    }

    /// Looks up a screen by macOS `CGDirectDisplayID` (1-based non-zero IDs, also tolerating 0-based).
    #[must_use]
    pub(crate) fn screen_for_display_id<V: VM + ?Sized>(vm: &V, display_id: i32) -> ScreenInfo {
        let screens = AwtDisplayState::backend(vm).map_or_default(|b| b.screens());
        if screens.is_empty() {
            return ScreenInfo::default();
        }
        if let Some(found) = screens
            .iter()
            .find(|s| s.id.saturating_add(1).cast_signed() == display_id)
        {
            return found.clone();
        }
        if let Some(found) = screens.iter().find(|s| s.id.cast_signed() == display_id) {
            return found.clone();
        }
        screens.into_iter().next().unwrap_or_default()
    }
}

/// Converts a [`MouseButton`] into Cocoa `NSEvent.buttonNumber` (`0` = left, `1` = right, `2` = center).
#[must_use]
const fn button_to_cocoa_number(btn: MouseButton) -> i32 {
    match btn {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
        MouseButton::Other(n) => {
            if n > 0 {
                (n - 1) as i32
            } else {
                0
            }
        }
    }
}

/// Dispatches a single [`DisplayEvent`] from the [`DisplayBackend`] into macOS LWAWT Java callbacks
/// on `CPlatformWindow` / `CPlatformView`.
#[expect(clippy::too_many_lines)]
pub(crate) async fn dispatch_display_event<T: Thread + 'static>(
    thread: &Arc<T>,
    awt_state: &AwtDisplayState,
    mac_state: &MacOsAwtState,
    event: DisplayEvent,
) {
    awt_state.sync_record_from_display_event(&event);
    match event {
        DisplayEvent::WindowResized {
            window,
            width,
            height,
            ..
        } => {
            let info = {
                let ns_ptr = mac_state.backend_to_ns_window.read().get(&window).copied();
                ns_ptr.and_then(|ptr| {
                    let mut wins = mac_state.ns_windows.write();
                    let rec = wins.get_mut(&ptr)?;
                    rec.width = width;
                    rec.height = height;
                    Some((rec.x, rec.y, rec.ns_view_ptr, rec.platform_window.clone()))
                })
            };
            if let Some((x, y, view_ptr, platform_window)) = info {
                if view_ptr != 0
                    && let Some(vrec) = mac_state.ns_views.write().get_mut(&view_ptr)
                    && vrec.auto_resizable
                {
                    vrec.width = width;
                    vrec.height = height;
                }
                if let Some(pw) = platform_window {
                    let _ = thread
                        .invoke(
                            "sun/lwawt/macosx/CPlatformWindow",
                            "deliverMoveResizeEvent(IIIIZ)V",
                            &[
                                pw,
                                Value::Int(x),
                                Value::Int(y),
                                Value::Int(width.cast_signed()),
                                Value::Int(height.cast_signed()),
                                Value::from(true),
                            ],
                        )
                        .await;
                }
            }
        }
        DisplayEvent::WindowMoved { window, x, y } => {
            let info = {
                let ns_ptr = mac_state.backend_to_ns_window.read().get(&window).copied();
                ns_ptr.and_then(|ptr| {
                    let mut wins = mac_state.ns_windows.write();
                    let rec = wins.get_mut(&ptr)?;
                    rec.x = x;
                    rec.y = y;
                    Some((rec.width, rec.height, rec.platform_window.clone()))
                })
            };
            if let Some((w, h, Some(pw))) = info {
                let _ = thread
                    .invoke(
                        "sun/lwawt/macosx/CPlatformWindow",
                        "deliverMoveResizeEvent(IIIIZ)V",
                        &[
                            pw,
                            Value::Int(x),
                            Value::Int(y),
                            Value::Int(w.cast_signed()),
                            Value::Int(h.cast_signed()),
                            Value::from(true),
                        ],
                    )
                    .await;
            }
        }
        DisplayEvent::WindowExposed { window, .. } => {
            let pv = lookup_view_for_window(mac_state, window).map(|(v, _)| v);
            if let Some(pv) = pv {
                let _ = thread
                    .invoke(
                        "sun/lwawt/macosx/CPlatformView",
                        "deliverWindowDidExposeEvent()V",
                        &[pv],
                    )
                    .await;
            }
        }
        DisplayEvent::WindowCloseRequested { window } => {
            let pw = lookup_window_object(mac_state, window);
            if let Some(pw) = pw {
                let _ = thread
                    .invoke(
                        "sun/lwawt/macosx/CPlatformWindow",
                        "deliverWindowClosingEvent()V",
                        &[pw],
                    )
                    .await;
            }
        }
        DisplayEvent::WindowFocused { window, focused } => {
            let pw = lookup_window_object(mac_state, window);
            if let Some(pw) = pw {
                let _ = thread
                    .invoke(
                        "sun/lwawt/macosx/CPlatformWindow",
                        "deliverWindowFocusEvent(ZLsun/lwawt/macosx/CPlatformWindow;)V",
                        &[pw, Value::from(focused), Value::Object(None)],
                    )
                    .await;
            }
        }
        DisplayEvent::WindowStateChanged { window, state } => {
            let transition = {
                let ns_ptr = mac_state.backend_to_ns_window.read().get(&window).copied();
                ns_ptr.and_then(|ptr| {
                    let mut wins = mac_state.ns_windows.write();
                    let rec = wins.get_mut(&ptr)?;
                    let was_iconified = rec.iconified;
                    let was_zoomed = rec.zoomed;
                    rec.iconified = state == WindowState::Iconified;
                    rec.zoomed = state == WindowState::MaximizedBoth;
                    rec.fullscreen = state == WindowState::Fullscreen;
                    Some((
                        rec.platform_window.clone(),
                        was_iconified,
                        rec.iconified,
                        was_zoomed,
                        rec.zoomed,
                    ))
                })
            };
            if let Some((Some(pw), was_iconified, is_iconified, was_zoomed, is_zoomed)) = transition
            {
                if was_iconified != is_iconified {
                    let _ = thread
                        .invoke(
                            "sun/lwawt/macosx/CPlatformWindow",
                            "deliverIconify(Z)V",
                            &[pw.clone(), Value::from(is_iconified)],
                        )
                        .await;
                }
                if was_zoomed != is_zoomed {
                    let _ = thread
                        .invoke(
                            "sun/lwawt/macosx/CPlatformWindow",
                            "deliverZoom(Z)V",
                            &[pw, Value::from(is_zoomed)],
                        )
                        .await;
                }
            }
        }
        DisplayEvent::MouseMoved {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            ..
        } => {
            let (ns_type, button_num) = if modifiers.contains(Modifiers::BUTTON1) {
                (NS_LEFT_MOUSE_DRAGGED, 0)
            } else if modifiers.contains(Modifiers::BUTTON3) {
                (NS_RIGHT_MOUSE_DRAGGED, 1)
            } else if modifiers.contains(Modifiers::BUTTON2) {
                (NS_OTHER_MOUSE_DRAGGED, 2)
            } else {
                (NS_MOUSE_MOVED, 0)
            };
            deliver_mouse_ns_event(
                thread,
                mac_state,
                window,
                ns_type,
                modifiers_to_ns_flags(modifiers),
                0,
                button_num,
                x,
                y,
                screen_x,
                screen_y,
                0.0,
                0.0,
            )
            .await;
        }
        DisplayEvent::MouseEntered {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            ..
        } => {
            deliver_mouse_ns_event(
                thread,
                mac_state,
                window,
                NS_MOUSE_ENTERED,
                modifiers_to_ns_flags(modifiers),
                0,
                0,
                x,
                y,
                screen_x,
                screen_y,
                0.0,
                0.0,
            )
            .await;
        }
        DisplayEvent::MouseExited {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            ..
        } => {
            deliver_mouse_ns_event(
                thread,
                mac_state,
                window,
                NS_MOUSE_EXITED,
                modifiers_to_ns_flags(modifiers),
                0,
                0,
                x,
                y,
                screen_x,
                screen_y,
                0.0,
                0.0,
            )
            .await;
        }
        DisplayEvent::MousePressed {
            window,
            x,
            y,
            screen_x,
            screen_y,
            button,
            click_count,
            modifiers,
            ..
        } => {
            let ns_type = match button {
                MouseButton::Left => NS_LEFT_MOUSE_DOWN,
                MouseButton::Right => NS_RIGHT_MOUSE_DOWN,
                _ => NS_OTHER_MOUSE_DOWN,
            };
            deliver_mouse_ns_event(
                thread,
                mac_state,
                window,
                ns_type,
                modifiers_to_ns_flags(modifiers | button.to_modifier_bit()),
                click_count.cast_signed().max(1),
                button_to_cocoa_number(button),
                x,
                y,
                screen_x,
                screen_y,
                0.0,
                0.0,
            )
            .await;
        }
        DisplayEvent::MouseReleased {
            window,
            x,
            y,
            screen_x,
            screen_y,
            button,
            click_count,
            modifiers,
            ..
        } => {
            let ns_type = match button {
                MouseButton::Left => NS_LEFT_MOUSE_UP,
                MouseButton::Right => NS_RIGHT_MOUSE_UP,
                _ => NS_OTHER_MOUSE_UP,
            };
            deliver_mouse_ns_event(
                thread,
                mac_state,
                window,
                ns_type,
                modifiers_to_ns_flags(modifiers),
                click_count.cast_signed().max(1),
                button_to_cocoa_number(button),
                x,
                y,
                screen_x,
                screen_y,
                0.0,
                0.0,
            )
            .await;
        }
        DisplayEvent::MouseWheel {
            window,
            x,
            y,
            screen_x,
            screen_y,
            delta_x,
            delta_y,
            modifiers,
            ..
        } => {
            deliver_mouse_ns_event(
                thread,
                mac_state,
                window,
                NS_SCROLL_WHEEL,
                modifiers_to_ns_flags(modifiers),
                0,
                0,
                x,
                y,
                screen_x,
                screen_y,
                -delta_y,
                -delta_x,
            )
            .await;
        }
        DisplayEvent::KeyPressed {
            window,
            key_code,
            key_location,
            key_char,
            modifiers,
            ..
        } => {
            deliver_key_ns_event(
                thread,
                mac_state,
                window,
                NS_KEY_DOWN,
                modifiers_to_ns_flags(modifiers),
                java_vk_to_mac_keycode_with_location(key_code, key_location),
                key_char,
            )
            .await;
        }
        DisplayEvent::KeyReleased {
            window,
            key_code,
            key_location,
            key_char,
            modifiers,
            ..
        } => {
            deliver_key_ns_event(
                thread,
                mac_state,
                window,
                NS_KEY_UP,
                modifiers_to_ns_flags(modifiers),
                java_vk_to_mac_keycode_with_location(key_code, key_location),
                key_char,
            )
            .await;
        }
        DisplayEvent::ClipboardChanged => {
            mac_state
                .pasteboard_change_count
                .fetch_add(1, Ordering::Relaxed);
        }
        DisplayEvent::KeyTyped { .. }
        | DisplayEvent::DragDropFiles { .. }
        | DisplayEvent::TrayIconActivated { .. }
        | DisplayEvent::MenuAction { .. }
        | DisplayEvent::Wakeup => {}
    }
}

fn lookup_window_object(mac_state: &MacOsAwtState, wid: WindowId) -> Option<Value> {
    let ns_ptr = mac_state.backend_to_ns_window.read().get(&wid).copied()?;
    mac_state
        .ns_windows
        .read()
        .get(&ns_ptr)
        .and_then(|r| r.platform_window.clone())
}

fn lookup_view_for_window(mac_state: &MacOsAwtState, wid: WindowId) -> Option<(Value, u32)> {
    let ns_ptr = mac_state.backend_to_ns_window.read().get(&wid).copied()?;
    let (view_ptr, win_h) = {
        let wins = mac_state.ns_windows.read();
        let rec = wins.get(&ns_ptr)?;
        (rec.ns_view_ptr, rec.height)
    };
    let views = mac_state.ns_views.read();
    let vrec = views.get(&view_ptr)?;
    let pv = vrec.platform_view.clone()?;
    let h = if vrec.height > 0 { vrec.height } else { win_h };
    Some((pv, h))
}

#[expect(clippy::too_many_arguments)]
async fn deliver_mouse_ns_event<T: Thread + 'static>(
    thread: &Arc<T>,
    mac_state: &MacOsAwtState,
    window: WindowId,
    ns_type: i32,
    modifier_flags: i32,
    click_count: i32,
    button_number: i32,
    x: i32,
    y: i32,
    abs_x: i32,
    abs_y: i32,
    scroll_delta_y: f64,
    scroll_delta_x: f64,
) {
    let Some((pv, view_h)) = lookup_view_for_window(mac_state, window) else {
        return;
    };
    // CPlatformView.deliverMouseEvent flips Y via `getBounds().height - event.getY()`,
    // so pass Cocoa bottom-up Y here.
    let cocoa_y = view_h.cast_signed().saturating_sub(y);
    let Ok(ns_event) = thread
        .object(
            "sun/lwawt/macosx/NSEvent",
            "IIIIIIIIDDI",
            &[
                Value::Int(ns_type),
                Value::Int(modifier_flags),
                Value::Int(click_count),
                Value::Int(button_number),
                Value::Int(x),
                Value::Int(cocoa_y),
                Value::Int(abs_x),
                Value::Int(abs_y),
                Value::Double(scroll_delta_y),
                Value::Double(scroll_delta_x),
                Value::Int(0), // SCROLL_PHASE_UNSUPPORTED
            ],
        )
        .await
    else {
        return;
    };
    let _ = thread
        .invoke(
            "sun/lwawt/macosx/CPlatformView",
            "deliverMouseEvent(Lsun/lwawt/macosx/NSEvent;)V",
            &[pv, ns_event],
        )
        .await;
}

const fn java_vk_to_mac_keycode_with_location(vk: i32, location: i32) -> i16 {
    if location == 3 {
        // KeyEvent.KEY_LOCATION_RIGHT
        match vk {
            0x10 => return 0x3C, // Right Shift
            0x11 => return 0x3E, // Right Control
            0x12 => return 0x3D, // Right Option
            0x9D => return 0x36, // Right Command
            _ => {}
        }
    }
    java_vk_to_mac_keycode(vk)
}

async fn deliver_key_ns_event<T: Thread + 'static>(
    thread: &Arc<T>,
    mac_state: &MacOsAwtState,
    window: WindowId,
    ns_type: i32,
    modifier_flags: i32,
    key_code: i16,
    key_char: Option<char>,
) {
    let Some((pv, _)) = lookup_view_for_window(mac_state, window) else {
        return;
    };
    // CPlatformResponder.handleKeyEvent treats a non-null empty string ("") as a dead key and
    // drops the event if out[2] == 0. Pass null for non-character keys (arrows, modifiers, F-keys).
    let chars_obj = if let Some(ch) = key_char {
        let s = ch.to_string();
        let Ok(obj) = s.as_str().to_object(thread).await else {
            return;
        };
        obj
    } else {
        Value::Object(None)
    };
    let Ok(ns_event) = thread
        .object(
            "sun/lwawt/macosx/NSEvent",
            "IISLjava/lang/String;Ljava/lang/String;",
            &[
                Value::Int(ns_type),
                Value::Int(modifier_flags),
                Value::Int(i32::from(key_code)),
                chars_obj.clone(),
                chars_obj,
            ],
        )
        .await
    else {
        return;
    };
    let _ = thread
        .invoke(
            "sun/lwawt/macosx/CPlatformView",
            "deliverKeyEvent(Lsun/lwawt/macosx/NSEvent;)V",
            &[pv, ns_event],
        )
        .await;
}

/// Drains and dispatches any currently pending [`DisplayEvent`]s from the backend.
/// Returns `true` if at least one non-wakeup event was processed.
pub(crate) async fn pump_pending_events<T: Thread + 'static>(thread: &Arc<T>) -> bool {
    let Ok(vm) = thread.vm() else {
        return false;
    };
    let Some(backend) = AwtDisplayState::backend(vm.as_ref()) else {
        return false;
    };
    let Ok(awt_state) = AwtDisplayState::for_vm(vm.as_ref()) else {
        return false;
    };
    let Ok(mac_state) = MacOsAwtState::for_vm(vm.as_ref()) else {
        return false;
    };
    let mut processed = false;
    while let Some(ev) = backend.poll_event() {
        if matches!(ev, DisplayEvent::Wakeup) {
            continue;
        }
        processed = true;
        dispatch_display_event(thread, &awt_state, &mac_state, ev).await;
    }
    processed
}

/// Assigns a distinct daemon `java.lang.Thread` object to `worker` and registers it in
/// `vm.thread_handles()` so concurrent `AppKit` callbacks never alias the caller's
/// `Thread.currentThread()` and `Unsafe.unpark()` can always wake this worker if it parks on a
/// Java lock (`ReentrantLock`, `ReentrantReadWriteLock`, `EventQueue.pushPopLock`).
async fn attach_distinct_java_thread<T: Thread + 'static>(
    caller: &Arc<T>,
    worker: &Arc<<<T as Thread>::Vm as VM>::ThreadType>,
    worker_id: u64,
    name: &str,
    thread_group: Option<Value>,
) {
    let group_val = thread_group.unwrap_or(Value::Object(None));
    if let Ok(name_val) = name.to_object(caller).await
        && let Ok(java_thread) = caller
            .object(
                "java/lang/Thread",
                "Ljava/lang/ThreadGroup;Ljava/lang/String;",
                &[group_val, name_val],
            )
            .await
    {
        let _ = caller
            .invoke(
                "java/lang/Thread",
                "setDaemon(Z)V",
                &[java_thread.clone(), Value::from(true)],
            )
            .await;
        if let Ok(mut obj) = java_thread.as_object_mut() {
            let _ = obj.set_value("eetop", Value::Long(worker_id.cast_signed()));
        }
        let _ = set_thread_status(&java_thread, ThreadState::RUNNABLE);
        worker.set_java_object(java_thread).await;
    } else {
        let caller_obj = caller.java_object().await;
        if !caller_obj.is_null() {
            worker.set_java_object(caller_obj).await;
        }
    }
    if let Ok(vm) = caller.vm() {
        let _ = vm
            .thread_handles()
            .insert(
                worker_id,
                ThreadHandle {
                    thread: worker.clone(),
                    daemon: true,
                    join_handle: None,
                    abort_handle: None,
                    #[cfg(not(target_family = "wasm"))]
                    completed: None,
                },
            )
            .await;
    }
}

/// Ensures the background `AppKit` event pump task is running when the VM is headful.
pub(crate) async fn ensure_event_pump_started<T: Thread + 'static>(
    thread: &Arc<T>,
    thread_group: Option<Value>,
) {
    let Ok(vm) = thread.vm() else {
        return;
    };
    if !AwtDisplayState::is_headful(vm.as_ref()) {
        return;
    }
    let _ = AwtDisplayState::for_vm(vm.as_ref());
    let Ok(mac_state) = MacOsAwtState::for_vm(vm.as_ref()) else {
        return;
    };
    if mac_state
        .pump_started
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let Ok(worker_id) = vm.next_thread_id() else {
        mac_state.pump_started.store(false, Ordering::Release);
        return;
    };
    let Ok(worker_thread) = vm.create_thread(worker_id) else {
        mac_state.pump_started.store(false, Ordering::Release);
        return;
    };
    attach_distinct_java_thread(
        thread,
        &worker_thread,
        worker_id,
        "AWT-AppKit",
        thread_group,
    )
    .await;
    // Note: intentionally do NOT capture `Arc<VM>` inside the task so VM teardown cleanly
    // ends the pump when `worker_thread.vm()` returns `Err`.
    let join_handle = tokio::spawn(async move {
        loop {
            let Ok(vm) = worker_thread.vm() else {
                break;
            };
            if VmExitState::for_vm(vm.as_ref())
                .is_ok_and(|state| state.is_shutting_down_for(worker_id))
            {
                let _ = vm.thread_handles().remove(&worker_id).await;
                break;
            }
            drop(vm);
            let had_events = pump_pending_events(&worker_thread).await;
            if !had_events {
                tokio::time::sleep(Duration::from_millis(4)).await;
            }
        }
    });
    #[cfg(not(target_family = "wasm"))]
    {
        if let Some(mut handle) = vm.thread_handles().get_mut(&worker_id).await {
            handle.abort_handle = Some(join_handle.abort_handle());
            handle.join_handle = Some(join_handle);
        }
    }
    #[cfg(target_family = "wasm")]
    let _ = join_handle;
}

#[intrinsic_method(
    "sun/lwawt/macosx/LWCToolkit.activateApplicationIgnoringOtherApps()V",
    Any
)]
pub fn activate_application_ignoring_other_apps<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let mac_state = MacOsAwtState::for_vm(vm.as_ref())?;
    mac_state.app_active.store(true, Ordering::Release);
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(wid) = backend
            .focused_window()
            .or_else(|| backend.window_list().last().copied())
    {
        let _ = backend.to_front(wid);
        let _ = backend.focus_window(wid);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.beep()V", Any)]
pub fn beep<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.beep();
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.createAWTRunLoopMediator()J", Any)]
pub fn create_awt_run_loop_mediator<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let awt_state = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac_state = MacOsAwtState::for_vm(vm.as_ref())?;
    let id = awt_state.next_handle();
    mac_state
        .mediators
        .write()
        .insert(id, (Arc::new(Notify::new()), false));
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.doAWTRunLoopImpl(JZZ)V", Any)]
pub async fn do_awt_run_loop_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _in_awt = parameters.pop_bool()?;
    let process_events = parameters.pop_bool()?;
    let mediator = parameters.pop_long()?;
    if mediator == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let mac_state = MacOsAwtState::for_vm(vm.as_ref())?;
    let notify = {
        let map = mac_state.mediators.read();
        let Some((n, stopped)) = map.get(&mediator) else {
            return Ok(None);
        };
        if *stopped {
            return Ok(None);
        }
        Arc::clone(n)
    };
    loop {
        if process_events {
            let _ = pump_pending_events(&thread).await;
        }
        let stopped = mac_state
            .mediators
            .read()
            .get(&mediator)
            .is_none_or(|(_, s)| *s);
        if stopped {
            break;
        }
        let notified = notify.notified();
        tokio::select! {
            () = notified => {}
            () = tokio::time::sleep(Duration::from_millis(8)) => {}
        }
    }
    mac_state.mediators.write().remove(&mediator);
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.flushNativeSelectors()V", Any)]
pub async fn flush_native_selectors<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let _ = pump_pending_events(&thread).await;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/LWCToolkit.getMultiClickTime()I",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn get_multi_click_time<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(500)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/LWCToolkit.initAppkit(Ljava/lang/ThreadGroup;Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn init_appkit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let headless = parameters.pop_bool()?;
    let appkit_thread_group = parameters.pop().ok().filter(|v| !v.is_null());
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = MacOsAwtState::for_vm(vm.as_ref())?;
    if !headless {
        ensure_event_pump_started(&thread, appkit_thread_group).await;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.initIDs()V", Any)]
pub async fn init_ids<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = MacOsAwtState::for_vm(vm.as_ref())?;
    ensure_event_pump_started(&thread, None).await;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.isApplicationActive()Z", Any)]
pub fn is_application_active<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let active = MacOsAwtState::for_vm(vm.as_ref())?
        .app_active
        .load(Ordering::Acquire);
    Ok(Some(Value::from(active)))
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.isCapsLockOn()Z", Any)]
pub fn is_caps_lock_on<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let on = AwtDisplayState::backend(vm.as_ref())
        .is_some_and(|b| b.modifier_state().contains(Modifiers::CAPS_LOCK));
    Ok(Some(Value::from(on)))
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.isEmbedded()Z", Any)]
pub fn is_embedded<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.isInAquaSession()Z", Equal(JAVA_11))]
pub fn is_in_aqua_session<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::from(AwtDisplayState::is_headful(vm.as_ref()))))
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.loadNativeColors([I[I)V", Any)]
pub fn load_native_colors<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let apple_colors = parameters.pop()?;
    let system_colors = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let colors =
        AwtDisplayState::backend(vm.as_ref()).map_or(DEFAULT_SYSTEM_COLORS, |b| b.system_colors());
    if !system_colors.is_null() {
        let mut dst = system_colors.as_int_vec_mut()?;
        for (slot, &src) in dst.iter_mut().zip(colors.iter()) {
            *slot = src.cast_signed();
        }
    }
    if !apple_colors.is_null() {
        let mut dst = apple_colors.as_int_vec_mut()?;
        for (slot, &src) in dst.iter_mut().zip(DEFAULT_APPLE_COLORS.iter()) {
            *slot = src.cast_signed();
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.nativeSyncQueue(J)Z", Any)]
pub async fn native_sync_queue<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _timeout = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let processed = pump_pending_events(&thread).await;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(Some(Value::from(processed)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/LWCToolkit.performOnMainThreadAfterDelay(Ljava/lang/Runnable;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn perform_on_main_thread_after_delay<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let delay = parameters.pop_long()?;
    let runnable = parameters.pop()?;
    if runnable.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let worker_id = vm.next_thread_id()?;
    let worker_thread = vm.create_thread(worker_id)?;
    attach_distinct_java_thread(
        &thread,
        &worker_thread,
        worker_id,
        "AWT-AppKit-Selector",
        None,
    )
    .await;
    let delay_ms = u64::try_from(delay.max(0)).unwrap_or(0);
    let join_handle = tokio::spawn(async move {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        let class_name = runnable
            .as_object_ref()
            .ok()
            .map(|o| o.class().name().to_string());
        if let Some(cls) = class_name {
            let _ = worker_thread.invoke(&cls, "run()V", &[runnable]).await;
        }
        if let Ok(vm) = worker_thread.vm() {
            let _ = vm.thread_handles().remove(&worker_id).await;
        }
    });
    #[cfg(not(target_family = "wasm"))]
    {
        if let Some(mut handle) = vm.thread_handles().get_mut(&worker_id).await {
            handle.abort_handle = Some(join_handle.abort_handle());
            handle.join_handle = Some(join_handle);
        }
    }
    #[cfg(target_family = "wasm")]
    let _ = join_handle;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/LWCToolkit.stopAWTRunLoop(J)V", Any)]
pub fn stop_awt_run_loop<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mediator = parameters.pop_long()?;
    if mediator == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    if let Some(mac_state) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let notify = {
            let mut map = mac_state.mediators.write();
            if let Some((n, stopped)) = map.get_mut(&mediator) {
                *stopped = true;
                Some(Arc::clone(n))
            } else {
                None
            }
        };
        if let Some(n) = notify {
            n.notify_waiters();
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_activate_application_ignoring_other_apps() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = activate_application_ignoring_other_apps(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_beep() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = beep(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_run_loop_mediator_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(med)) =
            create_awt_run_loop_mediator(thread.clone(), Parameters::default())?
        else {
            panic!("expected long mediator handle");
        };
        assert_ne!(med, 0);
        assert_eq!(
            stop_awt_run_loop(thread.clone(), Parameters::new(vec![Value::Long(med)]))?,
            None
        );
        assert_eq!(
            do_awt_run_loop_impl(
                thread,
                Parameters::new(vec![Value::Long(med), Value::from(true), Value::from(true)]),
            )
            .await?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_flush_native_selectors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            flush_native_selectors(thread, Parameters::default()).await?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_multi_click_time() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_multi_click_time(thread, Parameters::default())?,
            Some(Value::Int(500))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_init_appkit() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_appkit(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::from(false)]),
        )
        .await?;
        assert_eq!(result, None);
        let headless_result = init_appkit(
            thread,
            Parameters::new(vec![Value::Object(None), Value::from(true)]),
        )
        .await?;
        assert_eq!(headless_result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread, Parameters::default()).await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_application_active() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            is_application_active(thread, Parameters::default())?,
            Some(Value::from(true))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_is_caps_lock_on() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            is_caps_lock_on(thread, Parameters::default())?,
            Some(Value::from(false))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_is_embedded() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            is_embedded(thread, Parameters::default())?,
            Some(Value::from(false))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_is_in_aqua_session() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        assert_eq!(
            is_in_aqua_session(thread, Parameters::default())?,
            Some(Value::from(false))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_load_native_colors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = load_native_colors(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_native_sync_queue() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_sync_queue(thread, Parameters::new(vec![Value::Long(0)])).await?,
            Some(Value::from(false))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_perform_on_main_thread_after_delay() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            perform_on_main_thread_after_delay(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            None
        );
        Ok(())
    }
}
