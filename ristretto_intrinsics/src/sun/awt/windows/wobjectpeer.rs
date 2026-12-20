use crate::sun::awt::display_state::{AwtDisplayState, ManagedWindowRecord, VIRTUAL_ROOT_WINDOW};
use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    CursorKind, Parameters, Rect, Result, ScreenInfo, Thread, VM, WindowConfig, WindowId,
    WindowKind,
};
use std::collections::VecDeque;
use std::sync::Arc;

/// Semantic kind of a Windows heavyweight AWT peer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Win32WidgetKind {
    #[default]
    Generic,
    Window,
    Frame,
    Dialog,
    Canvas,
    Panel,
    Button,
    Label,
    Checkbox,
    Choice,
    List,
    Scrollbar,
    ScrollPane,
    TextField,
    TextArea,
}

/// Software-rendered state for a Windows heavyweight AWT control (`W*Peer`).
#[derive(Clone, Debug)]
#[expect(clippy::struct_excessive_bools)]
pub(crate) struct Win32WidgetState {
    pub kind: Win32WidgetKind,
    pub label: String,
    pub checked: bool,
    pub is_radio: bool,
    pub alignment: i32,
    pub items: Vec<String>,
    pub selected: Vec<usize>,
    pub multiple_select: bool,
    pub scroll_value: i32,
    pub scroll_visible: i32,
    pub scroll_min: i32,
    pub scroll_max: i32,
    pub line_inc: i32,
    pub page_inc: i32,
    pub orientation: i32,
    pub scroll_pos_x: i32,
    pub scroll_pos_y: i32,
    pub sel_start: i32,
    pub sel_end: i32,
    pub editable: bool,
    pub echo_char: char,
    pub enabled: bool,
    pub pressed: bool,
    pub fg_argb: u32,
    pub bg_argb: u32,
}

impl Win32WidgetState {
    #[must_use]
    pub fn new(kind: Win32WidgetKind) -> Self {
        let bg_argb = match kind {
            Win32WidgetKind::TextField | Win32WidgetKind::TextArea | Win32WidgetKind::List => {
                0xFF_FF_FF_FF
            }
            _ => 0xFF_F0_F0_F0,
        };
        Self {
            kind,
            label: String::new(),
            checked: false,
            is_radio: false,
            alignment: 0,
            items: Vec::new(),
            selected: Vec::new(),
            multiple_select: false,
            scroll_value: 0,
            scroll_visible: 10,
            scroll_min: 0,
            scroll_max: 100,
            line_inc: 1,
            page_inc: 10,
            orientation: 1,
            scroll_pos_x: 0,
            scroll_pos_y: 0,
            sel_start: 0,
            sel_end: 0,
            editable: true,
            echo_char: '\0',
            enabled: true,
            pressed: false,
            fg_argb: 0xFF_00_00_00,
            bg_argb,
        }
    }
}

/// Stored metadata for a Windows AWT menu bar, menu, popup menu, or menu item.
#[derive(Clone, Debug)]
pub(crate) struct Win32MenuRecord {
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    pub is_checkbox: bool,
    pub parent: i64,
    pub children: Vec<i64>,
}

impl Default for Win32MenuRecord {
    fn default() -> Self {
        Self {
            label: String::new(),
            enabled: true,
            checked: false,
            is_checkbox: false,
            parent: 0,
            children: Vec::new(),
        }
    }
}

/// Windows clipboard format table and published format buffers.
#[derive(Debug)]
pub(crate) struct Win32ClipboardState {
    next_format_id: i64,
    pub formats_by_name: AHashMap<String, i64>,
    pub formats_by_id: AHashMap<i64, String>,
    pub published_data: AHashMap<i64, Vec<u8>>,
    pub is_open: bool,
}

impl Default for Win32ClipboardState {
    fn default() -> Self {
        let mut s = Self {
            next_format_id: 0xC000,
            formats_by_name: AHashMap::new(),
            formats_by_id: AHashMap::new(),
            published_data: AHashMap::new(),
            is_open: false,
        };
        let predefined: &[(i64, &str)] = &[
            (1, "TEXT"),
            (2, "BITMAP"),
            (3, "METAFILEPICT"),
            (7, "OEMTEXT"),
            (8, "DIB"),
            (13, "UNICODETEXT"),
            (14, "ENHMETAFILE"),
            (15, "HDROP"),
            (16, "LOCALE"),
        ];
        for &(id, name) in predefined {
            s.formats_by_name.insert(name.to_string(), id);
            s.formats_by_id.insert(id, name.to_string());
        }
        s
    }
}

impl Win32ClipboardState {
    pub fn register_format(&mut self, name: &str) -> i64 {
        if let Some(&id) = self.formats_by_name.get(name) {
            return id;
        }
        let id = self.next_format_id;
        self.next_format_id += 1;
        self.formats_by_name.insert(name.to_string(), id);
        self.formats_by_id.insert(id, name.to_string());
        id
    }

    #[must_use]
    pub fn format_name(&self, id: i64) -> Option<String> {
        self.formats_by_id.get(&id).cloned()
    }
}

/// Stored metadata for a Windows system tray icon (`WTrayIconPeer`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Win32TrayRecord {
    pub backend_id: u64,
    pub tooltip: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Stored state for a Windows IME context (`WInputMethod`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Win32ImeContext {
    pub open: bool,
    pub conversion_mode: i32,
    pub composition: String,
}

/// Stored virtual printer job / GDI printer DC state (`WPrinterJob`).
#[derive(Clone, Debug)]
#[expect(clippy::struct_excessive_bools)]
pub(crate) struct Win32PrinterState {
    pub service_name: String,
    pub copies: i32,
    pub dc_handle: i64,
    pub devmode_handle: i64,
    pub devnames_handle: i64,
    pub page_width_pts: f64,
    pub page_height_pts: f64,
    pub x_res: i32,
    pub y_res: i32,
    pub in_doc: bool,
    pub in_page: bool,
    pub doc_name: String,
    pub output_file: Option<String>,
    pub page_index: i32,
    pub pen_x: f32,
    pub pen_y: f32,
    pub graphics_mode: i32,
    pub world_transform: [f64; 6],
    pub poly_fill_mode: i32,
    pub brush_rgb: (i32, i32, i32),
    pub pen_rgb: (i32, i32, i32),
    pub pen_width: f32,
    pub pen_cap: i64,
    pub pen_join: i64,
    pub text_rgb: (i32, i32, i32),
    pub font_name: String,
    pub font_size: f32,
    pub font_bold: bool,
    pub font_italic: bool,
    pub font_rotation: i32,
    pub font_aw_scale: f32,
    pub in_path: bool,
    pub path_points: Vec<(f32, f32)>,
}

impl Default for Win32PrinterState {
    fn default() -> Self {
        Self {
            service_name: "Microsoft Print to PDF".to_string(),
            copies: 1,
            dc_handle: 0,
            devmode_handle: 0,
            devnames_handle: 0,
            page_width_pts: 612.0,
            page_height_pts: 792.0,
            x_res: 600,
            y_res: 600,
            in_doc: false,
            in_page: false,
            doc_name: String::new(),
            output_file: None,
            page_index: 0,
            pen_x: 0.0,
            pen_y: 0.0,
            graphics_mode: 1, // GM_COMPATIBLE
            world_transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            poly_fill_mode: 1, // POLYFILL_ALTERNATE
            brush_rgb: (0, 0, 0),
            pen_rgb: (0, 0, 0),
            pen_width: 1.0,
            pen_cap: 0,
            pen_join: 0,
            text_rgb: (0, 0, 0),
            font_name: "Arial".to_string(),
            font_size: 12.0,
            font_bold: false,
            font_italic: false,
            font_rotation: 0,
            font_aw_scale: 1.0,
            in_path: false,
            path_points: Vec::new(),
        }
    }
}

/// Queued synthetic Windows event dispatched on the `WToolkit` event loop thread.
#[derive(Clone, Debug)]
pub(crate) enum Win32SyntheticEvent {
    Expose {
        hwnd: i64,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    Resize {
        hwnd: i64,
        width: i32,
        height: i32,
    },
    Move {
        hwnd: i64,
    },
}

/// Custom cursor pixel descriptor `(width, height, hot_x, hot_y, argb_pixels)`.
pub(crate) type Win32CustomCursor = (i32, i32, i32, i32, Vec<u32>);

/// Per-VM Windows AWT toolkit, peer, widget, theme, clipboard, IME, and printing state.
#[derive(Debug)]
pub(crate) struct Win32AwtState {
    next_win_id: AtomicI64,
    next_ime_id: AtomicI32,
    pub shutdown_requested: AtomicBool,
    pub dynamic_layout: AtomicBool,
    pub extra_mouse_buttons: AtomicBool,
    /// Native `hwnd` -> rooted Java `WComponentPeer` / `WWindowPeer` object.
    pub peers: RwLock<AHashMap<i64, Value>>,
    /// Native `hwnd` -> AWT `Frame` state bits.
    pub window_states: RwLock<AHashMap<i64, i32>>,
    /// Native `hwnd` -> minimum size `(min_w, min_h)`.
    pub window_min_sizes: RwLock<AHashMap<i64, (u32, u32)>>,
    /// Native `hwnd` -> maximized bounds `(x, y, w, h)`.
    pub window_max_bounds: RwLock<AHashMap<i64, (i32, i32, i32, i32)>>,
    /// Native `hwnd` -> focusable flag.
    pub window_focusable: RwLock<AHashMap<i64, bool>>,
    /// Native `hwnd` -> opacity `0.0..=1.0`.
    pub window_opacity: RwLock<AHashMap<i64, f32>>,
    /// Native `hwnd` -> opaque flag.
    pub window_opaque: RwLock<AHashMap<i64, bool>>,
    /// Native `hwnd` -> fullscreen flag.
    pub window_fullscreen: RwLock<AHashMap<i64, bool>>,
    /// Native `frame_hwnd` -> `menubar_p_data`.
    pub window_menubar: RwLock<AHashMap<i64, i64>>,
    /// Currently active/focused top-level window `hwnd`.
    pub focused_window_hwnd: RwLock<i64>,
    /// Currently focused component `hwnd`.
    pub focus_owner_hwnd: RwLock<i64>,
    /// Currently grabbed window `hwnd` (popup/menu grab).
    pub grabbed_hwnd: RwLock<i64>,
    /// Per-screen native DPI scale factors `(scale_x, scale_y)`.
    pub screen_scales: RwLock<AHashMap<i32, (f32, f32)>>,
    /// Per-screen configured display mode `(w, h, bpp, refresh)`.
    pub display_modes: RwLock<AHashMap<i32, (i32, i32, i32, i32)>>,
    /// Keyboard locking key states (`VK_CAPS_LOCK`, `VK_NUM_LOCK`, `VK_SCROLL_LOCK`).
    pub locking_keys: RwLock<AHashMap<i32, bool>>,
    /// Heavyweight widget states keyed by `hwnd`.
    pub widgets: RwLock<AHashMap<i64, Win32WidgetState>>,
    /// Menu records keyed by `pData`.
    pub menus: RwLock<AHashMap<i64, Win32MenuRecord>>,
    /// Clipboard format registry and published data.
    pub clipboard: RwLock<Win32ClipboardState>,
    /// Drop target handles keyed by `hwnd`.
    pub drop_targets: RwLock<AHashMap<i64, i64>>,
    /// In-memory `IStream` buffers for `DnD` (`istream_ptr -> (bytes, cursor)`).
    pub istreams: RwLock<AHashMap<i64, (Vec<u8>, usize)>>,
    /// Open `UxTheme` handles (`hTheme -> (widget_class, dpi)`).
    pub themes: RwLock<AHashMap<i64, (String, i32)>>,
    /// Custom cursor descriptors (`handle -> (w, h, hot_x, hot_y, argb)`).
    pub custom_cursors: RwLock<AHashMap<i64, Win32CustomCursor>>,
    /// Active system tray icons keyed by `WTrayIconPeer.pData`.
    pub tray_icons: RwLock<AHashMap<i64, Win32TrayRecord>>,
    /// IME contexts keyed by native context ID.
    pub ime_contexts: RwLock<AHashMap<i32, Win32ImeContext>>,
    /// Active IME locale tag (e.g. `"en-US"`).
    pub ime_locale: RwLock<String>,
    /// Virtual printer job records keyed by handle.
    pub printers: RwLock<AHashMap<i64, Win32PrinterState>>,
    /// Active file dialog filter string.
    pub file_dialog_filter: RwLock<String>,
    /// Last mouse press `(hwnd, x, y)` for synthesizing `MOUSE_CLICKED`.
    pub last_mouse_press: RwLock<Option<(i64, i32, i32)>>,
    /// Synthetic events queued for the `WToolkit` event loop.
    pub pending_events: RwLock<VecDeque<Win32SyntheticEvent>>,
    /// Active cursor kind cache.
    pub current_cursor: RwLock<CursorKind>,
}

impl Default for Win32AwtState {
    fn default() -> Self {
        Self {
            next_win_id: AtomicI64::new(0x10_000),
            next_ime_id: AtomicI32::new(1),
            shutdown_requested: AtomicBool::new(false),
            dynamic_layout: AtomicBool::new(true),
            extra_mouse_buttons: AtomicBool::new(true),
            peers: RwLock::new(AHashMap::new()),
            window_states: RwLock::new(AHashMap::new()),
            window_min_sizes: RwLock::new(AHashMap::new()),
            window_max_bounds: RwLock::new(AHashMap::new()),
            window_focusable: RwLock::new(AHashMap::new()),
            window_opacity: RwLock::new(AHashMap::new()),
            window_opaque: RwLock::new(AHashMap::new()),
            window_fullscreen: RwLock::new(AHashMap::new()),
            window_menubar: RwLock::new(AHashMap::new()),
            focused_window_hwnd: RwLock::new(0),
            focus_owner_hwnd: RwLock::new(0),
            grabbed_hwnd: RwLock::new(0),
            screen_scales: RwLock::new(AHashMap::new()),
            display_modes: RwLock::new(AHashMap::new()),
            locking_keys: RwLock::new(AHashMap::new()),
            widgets: RwLock::new(AHashMap::new()),
            menus: RwLock::new(AHashMap::new()),
            clipboard: RwLock::new(Win32ClipboardState::default()),
            drop_targets: RwLock::new(AHashMap::new()),
            istreams: RwLock::new(AHashMap::new()),
            themes: RwLock::new(AHashMap::new()),
            custom_cursors: RwLock::new(AHashMap::new()),
            tray_icons: RwLock::new(AHashMap::new()),
            ime_contexts: RwLock::new(AHashMap::new()),
            ime_locale: RwLock::new("en-US".to_string()),
            printers: RwLock::new(AHashMap::new()),
            file_dialog_filter: RwLock::new("*.*".to_string()),
            last_mouse_press: RwLock::new(None),
            pending_events: RwLock::new(VecDeque::new()),
            current_cursor: RwLock::new(CursorKind::Default),
        }
    }
}

impl Win32AwtState {
    /// Returns (or initializes) the per-VM [`Win32AwtState`].
    ///
    /// # Errors
    /// Returns an error if the VM resource manager fails.
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Returns the per-VM [`Win32AwtState`] if already initialized.
    #[must_use]
    pub(crate) fn try_for_vm<V: VM + ?Sized>(vm: &V) -> Option<Arc<Self>> {
        vm.resource_manager().get::<Self>()
    }

    #[must_use]
    pub(crate) fn next_handle(&self) -> i64 {
        self.next_win_id.fetch_add(1, Ordering::Relaxed)
    }

    #[must_use]
    pub(crate) fn next_ime_context_id(&self) -> i32 {
        self.next_ime_id.fetch_add(1, Ordering::Relaxed)
    }

    #[must_use]
    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    pub(crate) fn request_shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::Release);
    }

    pub(crate) fn push_event(&self, event: Win32SyntheticEvent) {
        self.pending_events.write().push_back(event);
    }

    pub(crate) fn pop_event(&self) -> Option<Win32SyntheticEvent> {
        self.pending_events.write().pop_front()
    }
}

/// Returns [`ScreenInfo`] for `screen_index` (falling back to primary screen or default).
#[must_use]
pub(crate) fn screen_info_for_index<V: VM + ?Sized>(vm: &V, screen: i32) -> ScreenInfo {
    let idx = usize::try_from(screen.max(0)).unwrap_or(0);
    AwtDisplayState::backend(vm)
        .and_then(|b| {
            let screens = b.screens();
            screens
                .get(idx)
                .cloned()
                .or_else(|| screens.into_iter().next())
        })
        .unwrap_or_default()
}

/// Reads the `hwnd` (or fallback `pData`) field from a `WComponentPeer` / `WObjectPeer`.
#[must_use]
pub(crate) fn peer_hwnd(peer: &Value) -> i64 {
    if peer.is_null() {
        return 0;
    }
    let Ok(obj) = peer.as_object_ref() else {
        return 0;
    };
    if let Ok(v) = obj.value("hwnd")
        && let Ok(h) = v.as_i64()
        && h != 0
    {
        return h;
    }
    obj.value("pData")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

/// Reads the `pData` field from a `WObjectPeer` / `WMenuItemPeer` / `WTrayIconPeer`.
#[must_use]
pub(crate) fn peer_pdata(peer: &Value) -> i64 {
    if peer.is_null() {
        return 0;
    }
    let Ok(obj) = peer.as_object_ref() else {
        return 0;
    };
    obj.value("pData")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

/// Sets `pData` (and `hwnd` if present on the object) on a `WObjectPeer` / `WComponentPeer`.
pub(crate) fn set_peer_handles(peer: &Value, handle: i64) {
    if peer.is_null() {
        return;
    }
    if let Ok(mut obj) = peer.as_object_mut() {
        let _ = obj.set_value("pData", Value::Long(handle));
        let _ = obj.set_value("hwnd", Value::Long(handle));
    }
}

/// Populates `WComponentPeer.winGraphicsConfig` from `peer.target` (walking `Component.parent`
/// up to the enclosing `Window`), falling back to `parent_peer.winGraphicsConfig`.
///
/// Native `awt.dll` (`AwtComponent::CreateHWnd` / `AwtWindow::Create`) initializes this field
/// during peer creation; `WWindowPeer.updateGC()` and `WComponentPeer.applyShape()` dereference
/// `winGraphicsConfig` directly.
pub(crate) fn set_peer_graphics_config(peer: &Value, parent_peer: &Value) {
    if peer.is_null() {
        return;
    }
    let mut gc = None;
    let mut current = peer_target(peer);
    for _ in 0..64 {
        let Some(component) = current else {
            break;
        };
        let Ok(obj) = component.as_object_ref() else {
            break;
        };
        if let Ok(val) = obj.value("graphicsConfig")
            && !val.is_null()
        {
            gc = Some(val);
            break;
        }
        current = obj.value("parent").ok().filter(|v| !v.is_null());
    }
    if gc.is_none()
        && !parent_peer.is_null()
        && let Ok(parent_obj) = parent_peer.as_object_ref()
        && let Ok(val) = parent_obj.value("winGraphicsConfig")
        && !val.is_null()
    {
        gc = Some(val);
    }
    if let Some(gc_val) = gc
        && let Ok(mut obj) = peer.as_object_mut()
    {
        let _ = obj.set_value("winGraphicsConfig", gc_val);
    }
}

/// Extracts `(x, y, width, height)` from a `WComponentPeer.target` (`java.awt.Component`).
#[must_use]
pub(crate) fn peer_target_bounds(peer: &Value) -> (i32, i32, u32, u32) {
    let default_bounds = (0, 0, 100, 30);
    if peer.is_null() {
        return default_bounds;
    }
    let Ok(obj) = peer.as_object_ref() else {
        return default_bounds;
    };
    let Ok(target) = obj.value("target") else {
        return default_bounds;
    };
    if target.is_null() {
        return default_bounds;
    }
    let Ok(tobj) = target.as_object_ref() else {
        return default_bounds;
    };
    let x = tobj
        .value("x")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0);
    let y = tobj
        .value("y")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0);
    let w = tobj
        .value("width")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(100);
    let h = tobj
        .value("height")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(30);
    (
        x,
        y,
        u32::try_from(w.max(1)).unwrap_or(1),
        u32::try_from(h.max(1)).unwrap_or(1),
    )
}

/// Extracts the `target` field from a `WObjectPeer`.
#[must_use]
pub(crate) fn peer_target(peer: &Value) -> Option<Value> {
    if peer.is_null() {
        return None;
    }
    let obj = peer.as_object_ref().ok()?;
    let target = obj.value("target").ok()?;
    if target.is_null() { None } else { Some(target) }
}

/// Extracts a string field from `peer.target` if present and non-null.
#[must_use]
pub(crate) fn target_string_field(peer: &Value, field: &str) -> String {
    let Some(target) = peer_target(peer) else {
        return String::new();
    };
    let Ok(obj) = target.as_object_ref() else {
        return String::new();
    };
    let Ok(val) = obj.value(field) else {
        return String::new();
    };
    if val.is_null() {
        return String::new();
    }
    val.as_string().unwrap_or_default()
}

/// Extracts a bool field from `peer.target` if present.
#[must_use]
pub(crate) fn target_bool_field(peer: &Value, field: &str, default_val: bool) -> bool {
    let Some(target) = peer_target(peer) else {
        return default_val;
    };
    let Ok(obj) = target.as_object_ref() else {
        return default_val;
    };
    obj.value(field)
        .ok()
        .and_then(|v| v.as_bool().ok())
        .unwrap_or(default_val)
}

/// Extracts an i32 field from `peer.target` if present.
#[must_use]
pub(crate) fn target_int_field(peer: &Value, field: &str, default_val: i32) -> i32 {
    let Some(target) = peer_target(peer) else {
        return default_val;
    };
    let Ok(obj) = target.as_object_ref() else {
        return default_val;
    };
    obj.value(field)
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(default_val)
}

/// Creates a top-level Windows window (`WWindowPeer`, `WFramePeer`, `WDialogPeer`,
/// `WEmbeddedFramePeer`) in `AwtDisplayState`, `DisplayBackend`, and `Win32AwtState`.
///
/// # Errors
/// Returns an error if state initialization fails.
pub(crate) fn create_top_level_peer<V: VM + ?Sized>(
    vm: &V,
    peer: &Value,
    owner_peer: &Value,
    widget_kind: Win32WidgetKind,
    window_kind: WindowKind,
    decorated: bool,
    modal: bool,
) -> Result<i64> {
    let state = AwtDisplayState::for_vm(vm)?;
    let win_state = Win32AwtState::for_vm(vm)?;

    let (x, y, width, height) = peer_target_bounds(peer);
    let title = target_string_field(peer, "title");
    let resizable = target_bool_field(peer, "resizable", widget_kind == Win32WidgetKind::Frame);
    let owner_hwnd = peer_hwnd(owner_peer);
    let owner_wid = if owner_hwnd != 0 {
        state
            .windows
            .read()
            .get(&owner_hwnd)
            .and_then(|r| r.backend_window)
    } else {
        None
    };

    let handle = state.next_handle();
    let backend_window = if let Some(backend) = AwtDisplayState::backend(vm) {
        let cfg = WindowConfig {
            title: title.clone(),
            x,
            y,
            width: width.max(1),
            height: height.max(1),
            resizable,
            decorated,
            always_on_top: false,
            visible: false,
            modal,
            transparent: false,
            parent: owner_wid,
            kind: window_kind,
        };
        let wid = backend.create_window(cfg)?;
        state.backend_to_native.write().insert(wid, handle);
        state.peer_windows.write().insert(handle, wid);
        Some(wid)
    } else {
        None
    };

    let record = ManagedWindowRecord {
        backend_window,
        parent: VIRTUAL_ROOT_WINDOW,
        children: Vec::new(),
        x,
        y,
        width: width.max(1),
        height: height.max(1),
        mapped: false,
        override_redirect: !decorated && window_kind == WindowKind::Popup,
        background: 0xFF_F0_F0_F0,
        event_mask: 0,
        properties: AHashMap::new(),
        back_buffer: None,
        title,
        widget_label: String::new(),
        widget_checked: false,
    };

    {
        let mut windows = state.windows.write();
        windows.insert(handle, record);
        if let Some(root) = windows.get_mut(&VIRTUAL_ROOT_WINDOW) {
            root.children.push(handle);
        }
    }

    set_peer_handles(peer, handle);
    set_peer_graphics_config(peer, owner_peer);
    if !peer.is_null() {
        win_state.peers.write().insert(handle, peer.clone());
    }
    win_state
        .widgets
        .write()
        .insert(handle, Win32WidgetState::new(widget_kind));
    win_state.window_states.write().insert(handle, 0);
    win_state.window_focusable.write().insert(handle, true);
    win_state.window_opacity.write().insert(handle, 1.0);
    win_state.window_opaque.write().insert(handle, true);
    Ok(handle)
}

/// Creates a child Windows component peer (`WCanvasPeer`, `WPanelPeer`, `WButtonPeer`, etc.)
/// attached to `parent_peer` in `AwtDisplayState` and `Win32AwtState`.
///
/// # Errors
/// Returns an error if state initialization fails.
pub(crate) fn create_child_peer<V: VM + ?Sized>(
    vm: &V,
    peer: &Value,
    parent_peer: &Value,
    widget_kind: Win32WidgetKind,
) -> Result<i64> {
    let state = AwtDisplayState::for_vm(vm)?;
    let win_state = Win32AwtState::for_vm(vm)?;

    let (x, y, width, height) = peer_target_bounds(peer);
    let parent_hwnd = peer_hwnd(parent_peer);
    let parent = if parent_hwnd != 0 {
        parent_hwnd
    } else {
        VIRTUAL_ROOT_WINDOW
    };

    let handle = state.next_handle();
    let label = target_string_field(peer, "label");
    let text = if label.is_empty() {
        target_string_field(peer, "text")
    } else {
        label
    };
    let checked = target_bool_field(peer, "state", false);
    let record = ManagedWindowRecord {
        backend_window: None,
        parent,
        children: Vec::new(),
        x,
        y,
        width: width.max(1),
        height: height.max(1),
        mapped: true,
        override_redirect: false,
        background: 0xFF_F0_F0_F0,
        event_mask: 0,
        properties: AHashMap::new(),
        back_buffer: None,
        title: String::new(),
        widget_label: text.clone(),
        widget_checked: checked,
    };

    {
        let mut windows = state.windows.write();
        windows.insert(handle, record);
        if let Some(p) = windows.get_mut(&parent) {
            p.children.push(handle);
        }
    }

    let mut widget = Win32WidgetState::new(widget_kind);
    widget.label = text;
    widget.checked = checked;
    widget.enabled = target_bool_field(peer, "enabled", true);
    widget.alignment = target_int_field(peer, "alignment", 0);
    widget.editable = target_bool_field(peer, "editable", true);

    set_peer_handles(peer, handle);
    set_peer_graphics_config(peer, parent_peer);
    if !peer.is_null() {
        win_state.peers.write().insert(handle, peer.clone());
    }
    win_state.widgets.write().insert(handle, widget);
    Ok(handle)
}

/// Resolves the backing [`WindowId`] for a native `hwnd` (either directly on the window or via its
/// enclosing top-level ancestor).
#[must_use]
pub(crate) fn backend_window_for_hwnd(state: &AwtDisplayState, hwnd: i64) -> Option<WindowId> {
    if hwnd == 0 {
        return None;
    }
    state
        .windows
        .read()
        .get(&hwnd)
        .and_then(|r| r.backend_window)
        .or_else(|| {
            state
                .resolve_window_target(hwnd)
                .map(|(wid, _, _, _, _)| wid)
        })
}

/// Paints a heavyweight classic Windows AWT widget (`WButtonPeer`, `WLabelPeer`, `WCheckboxPeer`,
/// `WChoicePeer`, `WListPeer`, `WScrollbarPeer`, `WScrollPanePeer`, `WTextFieldPeer`,
/// `WTextAreaPeer`) directly into its enclosing top-level window's ARGB framebuffer.
pub(crate) fn paint_widget<V: VM + ?Sized>(vm: &V, hwnd: i64) {
    let Some(state) = AwtDisplayState::try_for_vm(vm) else {
        return;
    };
    let Some(win_state) = Win32AwtState::try_for_vm(vm) else {
        return;
    };
    let Some(widget) = win_state.widgets.read().get(&hwnd).cloned() else {
        return;
    };
    if matches!(
        widget.kind,
        Win32WidgetKind::Generic
            | Win32WidgetKind::Window
            | Win32WidgetKind::Frame
            | Win32WidgetKind::Dialog
            | Win32WidgetKind::Canvas
            | Win32WidgetKind::Panel
    ) {
        return;
    }
    let Some((wid, ox, oy, w, h)) = state.resolve_window_target(hwnd) else {
        return;
    };
    let Some(backend) = AwtDisplayState::backend(vm) else {
        return;
    };
    let rw = w.cast_signed();
    let rh = h.cast_signed();
    if rw <= 0 || rh <= 0 {
        return;
    }

    backend.with_surface_mut(wid, &mut |pixels, bw, bh| {
        paint_widget_into_buffer(pixels, bw, bh, ox, oy, rw, rh, &widget);
    });
    backend.mark_dirty(wid, Some(Rect::new(ox, oy, w, h)));
    backend.flush(Some(wid));
}

/// Repaints all mapped heavyweight child widgets belonging to a top-level window `top_hwnd`.
pub(crate) fn paint_child_widgets<V: VM + ?Sized>(vm: &V, top_hwnd: i64) {
    let Some(state) = AwtDisplayState::try_for_vm(vm) else {
        return;
    };
    let mut stack = vec![top_hwnd];
    let mut descendants = Vec::new();
    {
        let windows = state.windows.read();
        while let Some(cur) = stack.pop() {
            if let Some(rec) = windows.get(&cur) {
                for &child in &rec.children {
                    if let Some(crec) = windows.get(&child)
                        && crec.mapped
                    {
                        descendants.push(child);
                        stack.push(child);
                    }
                }
            }
        }
    }
    for child in descendants {
        paint_widget(vm, child);
    }
}

/// Paints a classic Windows menubar strip at the top of a `WFramePeer` surface if one is attached.
pub(crate) fn paint_menubar_for_frame<V: VM + ?Sized>(vm: &V, frame_hwnd: i64) {
    let Some(state) = AwtDisplayState::try_for_vm(vm) else {
        return;
    };
    let Some(win_state) = Win32AwtState::try_for_vm(vm) else {
        return;
    };
    let Some(&mb_id) = win_state.window_menubar.read().get(&frame_hwnd) else {
        return;
    };
    if mb_id == 0 {
        return;
    }
    let labels: Vec<String> = {
        let menus = win_state.menus.read();
        menus.get(&mb_id).map_or_else(Vec::new, |mb| {
            mb.children
                .iter()
                .filter_map(|id| menus.get(id).map(|m| m.label.clone()))
                .collect()
        })
    };
    let Some((wid, ox, oy, w, _h)) = state.resolve_window_target(frame_hwnd) else {
        return;
    };
    let Some(backend) = AwtDisplayState::backend(vm) else {
        return;
    };
    let bar_h = 20i32;
    let rw = w.cast_signed();
    backend.with_surface_mut(wid, &mut |pixels, bw, bh| {
        fill_rect(pixels, bw, bh, ox, oy, rw, bar_h, 0xFF_F0_F0_F0);
        fill_rect(pixels, bw, bh, ox, oy + bar_h - 1, rw, 1, 0xFF_A0_A0_A0);
        let mut cx = ox + 8;
        for lbl in &labels {
            draw_text_5x7(pixels, bw, bh, cx, oy + 6, lbl, 0xFF_00_00_00);
            let adv = i32::try_from(lbl.chars().count()).unwrap_or(0) * 6 + 14;
            cx = cx.saturating_add(adv);
        }
    });
    backend.mark_dirty(wid, Some(Rect::new(ox, oy, w, 20)));
    backend.flush(Some(wid));
}

#[expect(clippy::too_many_arguments, clippy::too_many_lines)]
fn paint_widget_into_buffer(
    pixels: &mut [u32],
    bw: u32,
    bh: u32,
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
    widget: &Win32WidgetState,
) {
    let text_color = if widget.enabled {
        widget.fg_argb
    } else {
        0xFF_80_80_80
    };
    match widget.kind {
        Win32WidgetKind::Button => {
            fill_rect(pixels, bw, bh, ox, oy, w, h, widget.bg_argb);
            draw_3d_border(pixels, bw, bh, ox, oy, w, h, !widget.pressed);
            let text_w = i32::try_from(widget.label.chars().count()).unwrap_or(0) * 6;
            let shift = i32::from(widget.pressed);
            let tx = ox + ((w - text_w) / 2).max(4) + shift;
            let ty = oy + ((h - 7) / 2).max(2) + shift;
            draw_text_5x7(pixels, bw, bh, tx, ty, &widget.label, text_color);
        }
        Win32WidgetKind::Label => {
            fill_rect(pixels, bw, bh, ox, oy, w, h, widget.bg_argb);
            let text_w = i32::try_from(widget.label.chars().count()).unwrap_or(0) * 6;
            let tx = match widget.alignment {
                1 => ox + ((w - text_w) / 2).max(2),
                2 => ox + (w - text_w - 4).max(2),
                _ => ox + 4,
            };
            let ty = oy + ((h - 7) / 2).max(2);
            draw_text_5x7(pixels, bw, bh, tx, ty, &widget.label, text_color);
        }
        Win32WidgetKind::Checkbox => {
            fill_rect(pixels, bw, bh, ox, oy, w, h, widget.bg_argb);
            let box_size = 13;
            let bx = ox + 4;
            let by = oy + ((h - box_size) / 2).max(1);
            fill_rect(pixels, bw, bh, bx, by, box_size, box_size, 0xFF_FF_FF_FF);
            draw_3d_border(pixels, bw, bh, bx, by, box_size, box_size, false);
            if widget.checked {
                if widget.is_radio {
                    fill_rect(pixels, bw, bh, bx + 4, by + 4, 5, 5, text_color);
                } else {
                    for i in 0..3 {
                        set_pixel(pixels, bw, bh, bx + 3 + i, by + 6 + i, text_color);
                        set_pixel(pixels, bw, bh, bx + 3 + i, by + 7 + i, text_color);
                    }
                    for i in 0..5 {
                        set_pixel(pixels, bw, bh, bx + 5 + i, by + 8 - i, text_color);
                        set_pixel(pixels, bw, bh, bx + 5 + i, by + 9 - i, text_color);
                    }
                }
            }
            let ty = oy + ((h - 7) / 2).max(2);
            draw_text_5x7(
                pixels,
                bw,
                bh,
                bx + box_size + 6,
                ty,
                &widget.label,
                text_color,
            );
        }
        Win32WidgetKind::Choice => {
            fill_rect(pixels, bw, bh, ox, oy, w, h, 0xFF_FF_FF_FF);
            draw_3d_border(pixels, bw, bh, ox, oy, w, h, false);
            let btn_w = 16.min(w / 2);
            let bx = ox + w - btn_w - 1;
            fill_rect(pixels, bw, bh, bx, oy + 1, btn_w, h - 2, 0xFF_E0_E0_E0);
            draw_3d_border(pixels, bw, bh, bx, oy + 1, btn_w, h - 2, true);
            // Down arrow glyph
            let ax = bx + btn_w / 2;
            let ay = oy + h / 2;
            for row in 0..4 {
                let half = 3 - row;
                fill_rect(
                    pixels,
                    bw,
                    bh,
                    ax - half,
                    ay - 1 + row,
                    half * 2 + 1,
                    1,
                    text_color,
                );
            }
            let active = widget
                .selected
                .first()
                .and_then(|&idx| widget.items.get(idx))
                .map_or("", String::as_str);
            let ty = oy + ((h - 7) / 2).max(2);
            draw_text_5x7(pixels, bw, bh, ox + 5, ty, active, text_color);
        }
        Win32WidgetKind::List => {
            fill_rect(pixels, bw, bh, ox, oy, w, h, 0xFF_FF_FF_FF);
            draw_3d_border(pixels, bw, bh, ox, oy, w, h, false);
            let row_h = 15;
            let mut y = oy + 3;
            for (idx, item) in widget.items.iter().enumerate() {
                if y + row_h > oy + h - 2 {
                    break;
                }
                let is_sel = widget.selected.contains(&idx);
                if is_sel {
                    fill_rect(pixels, bw, bh, ox + 2, y, w - 4, row_h, 0xFF_00_78_D7);
                }
                let col = if is_sel { 0xFF_FF_FF_FF } else { text_color };
                draw_text_5x7(pixels, bw, bh, ox + 5, y + 4, item, col);
                y += row_h;
            }
        }
        Win32WidgetKind::Scrollbar => {
            fill_rect(pixels, bw, bh, ox, oy, w, h, 0xFF_E6_E6_E6);
            draw_rect_outline(pixels, bw, bh, ox, oy, w, h, 0xFF_B0_B0_B0);
            let range = (widget.scroll_max - widget.scroll_min).max(1);
            let frac_pos =
                f64::from((widget.scroll_value - widget.scroll_min).max(0)) / f64::from(range);
            let frac_vis =
                (f64::from(widget.scroll_visible.max(1)) / f64::from(range)).clamp(0.15, 1.0);
            if widget.orientation == 0 {
                // Horizontal
                #[expect(clippy::cast_possible_truncation)]
                let thumb_w = ((f64::from((w - 4).max(8)) * frac_vis).round() as i32).max(12);
                #[expect(clippy::cast_possible_truncation)]
                let thumb_x =
                    ox + 2 + ((f64::from((w - 4 - thumb_w).max(0)) * frac_pos).round() as i32);
                fill_rect(
                    pixels,
                    bw,
                    bh,
                    thumb_x,
                    oy + 2,
                    thumb_w,
                    h - 4,
                    0xFF_C4_C4_C4,
                );
                draw_3d_border(pixels, bw, bh, thumb_x, oy + 2, thumb_w, h - 4, true);
            } else {
                // Vertical
                #[expect(clippy::cast_possible_truncation)]
                let thumb_h = ((f64::from((h - 4).max(8)) * frac_vis).round() as i32).max(12);
                #[expect(clippy::cast_possible_truncation)]
                let thumb_y =
                    oy + 2 + ((f64::from((h - 4 - thumb_h).max(0)) * frac_pos).round() as i32);
                fill_rect(
                    pixels,
                    bw,
                    bh,
                    ox + 2,
                    thumb_y,
                    w - 4,
                    thumb_h,
                    0xFF_C4_C4_C4,
                );
                draw_3d_border(pixels, bw, bh, ox + 2, thumb_y, w - 4, thumb_h, true);
            }
        }
        Win32WidgetKind::ScrollPane => {
            fill_rect(pixels, bw, bh, ox, oy, w, h, widget.bg_argb);
            draw_3d_border(pixels, bw, bh, ox, oy, w, h, false);
        }
        Win32WidgetKind::TextField | Win32WidgetKind::TextArea => {
            let bg = if widget.editable && widget.enabled {
                0xFF_FF_FF_FF
            } else {
                0xFF_F0_F0_F0
            };
            fill_rect(pixels, bw, bh, ox, oy, w, h, bg);
            draw_3d_border(pixels, bw, bh, ox, oy, w, h, false);
            let displayed: String =
                if widget.kind == Win32WidgetKind::TextField && widget.echo_char != '\0' {
                    std::iter::repeat_n(widget.echo_char, widget.label.chars().count()).collect()
                } else {
                    widget.label.clone()
                };
            if widget.kind == Win32WidgetKind::TextArea {
                let mut ty = oy + 5;
                for line in displayed.lines() {
                    if ty + 9 > oy + h - 2 {
                        break;
                    }
                    draw_text_5x7(pixels, bw, bh, ox + 5, ty, line, text_color);
                    ty += 11;
                }
            } else {
                let ty = oy + ((h - 7) / 2).max(2);
                draw_text_5x7(pixels, bw, bh, ox + 5, ty, &displayed, text_color);
            }
        }
        _ => {}
    }
}

fn set_pixel(pixels: &mut [u32], bw: u32, bh: u32, x: i32, y: i32, color: u32) {
    if x < 0 || y < 0 {
        return;
    }
    let ux = usize::try_from(x).unwrap_or(usize::MAX);
    let uy = usize::try_from(y).unwrap_or(usize::MAX);
    let w = bw as usize;
    let h = bh as usize;
    if ux >= w || uy >= h {
        return;
    }
    if let Some(slot) = pixels.get_mut(uy * w + ux) {
        *slot = color;
    }
}

#[expect(clippy::too_many_arguments)]
fn fill_rect(pixels: &mut [u32], bw: u32, bh: u32, x: i32, y: i32, w: i32, h: i32, color: u32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = x.saturating_add(w).min(bw.cast_signed());
    let y1 = y.saturating_add(h).min(bh.cast_signed());
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = bw as usize;
    for py in y0..y1 {
        let row = usize::try_from(py).unwrap_or(0) * stride;
        let sx = usize::try_from(x0).unwrap_or(0);
        let ex = usize::try_from(x1).unwrap_or(0);
        if let Some(slice) = pixels.get_mut(row + sx..row + ex) {
            slice.fill(color);
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn draw_rect_outline(
    pixels: &mut [u32],
    bw: u32,
    bh: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: u32,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    fill_rect(pixels, bw, bh, x, y, w, 1, color);
    fill_rect(pixels, bw, bh, x, y + h - 1, w, 1, color);
    fill_rect(pixels, bw, bh, x, y, 1, h, color);
    fill_rect(pixels, bw, bh, x + w - 1, y, 1, h, color);
}

#[expect(clippy::too_many_arguments)]
fn draw_3d_border(
    pixels: &mut [u32],
    bw: u32,
    bh: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    raised: bool,
) {
    if w < 2 || h < 2 {
        return;
    }
    let (tl_outer, br_outer, tl_inner, br_inner) = if raised {
        (0xFF_FF_FF_FF, 0xFF_69_69_69, 0xFF_E3_E3_E3, 0xFF_A0_A0_A0)
    } else {
        (0xFF_80_80_80, 0xFF_FF_FF_FF, 0xFF_40_40_40, 0xFF_E3_E3_E3)
    };
    fill_rect(pixels, bw, bh, x, y, w, 1, tl_outer);
    fill_rect(pixels, bw, bh, x, y, 1, h, tl_outer);
    fill_rect(pixels, bw, bh, x, y + h - 1, w, 1, br_outer);
    fill_rect(pixels, bw, bh, x + w - 1, y, 1, h, br_outer);
    if w >= 4 && h >= 4 {
        fill_rect(pixels, bw, bh, x + 1, y + 1, w - 2, 1, tl_inner);
        fill_rect(pixels, bw, bh, x + 1, y + 1, 1, h - 2, tl_inner);
        fill_rect(pixels, bw, bh, x + 1, y + h - 2, w - 2, 1, br_inner);
        fill_rect(pixels, bw, bh, x + w - 2, y + 1, 1, h - 2, br_inner);
    }
}

/// Crisp built-in 5x7 ASCII bitmap text renderer for heavyweight Windows controls.
fn draw_text_5x7(pixels: &mut [u32], bw: u32, bh: u32, x: i32, y: i32, text: &str, color: u32) {
    let mut cx = x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits & (1 << (4 - rx))) != 0 {
                    set_pixel(
                        pixels,
                        bw,
                        bh,
                        cx + rx,
                        y + i32::try_from(ry).unwrap_or(0),
                        color,
                    );
                }
            }
        }
        cx = cx.saturating_add(6);
    }
}

#[must_use]
const fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' | 'a' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' | 'b' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' | 'c' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' | 'd' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' | 'e' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' | 'f' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' | 'g' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' | 'h' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' | 'i' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' | 'j' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' | 'k' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' | 'l' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' | 'm' => [0x11, 0x1B, 0x15, 0x11, 0x11, 0x11, 0x11],
        'N' | 'n' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' | 'o' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' | 'p' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' | 'q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' | 'r' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' | 's' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' | 't' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' | 'u' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' | 'v' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' | 'w' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' | 'x' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' | 'y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' | 'z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        '*' => [0x00, 0x15, 0x0E, 0x1F, 0x0E, 0x15, 0x00],
        ' ' => [0x00; 7],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

#[intrinsic_method("sun/awt/windows/WObjectPeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = Win32AwtState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
