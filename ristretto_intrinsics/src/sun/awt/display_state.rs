//! Unified per-VM AWT display state shared across Linux/WASM (`XToolkit`), macOS (`LWCToolkit`),
//! Windows (`WToolkit`), and `Java2D` screen surface rendering.

use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_types::{
    DisplayBackend, DisplayEvent, Modifiers, MouseButton, Rect, Result, ScreenInfo, VM,
    WindowConfig, WindowGeometry, WindowId, WindowKind,
};
use std::collections::VecDeque;
use std::sync::Arc;

/// Virtual X11 display handle (`Display*`).
pub(crate) const VIRTUAL_DISPLAY_PTR: i64 = 0x1000;
/// Virtual X11 root window ID.
pub(crate) const VIRTUAL_ROOT_WINDOW: i64 = 1;
/// Virtual X11 owner window for the `_XSETTINGS_S0` desktop-settings selection.
pub(crate) const VIRTUAL_XSETTINGS_WINDOW: i64 = 2;
/// Virtual X11 default visual ID (24/32-bit `TrueColor` ARGB).
pub(crate) const VIRTUAL_VISUAL_ID: i32 = 0x21;
/// Virtual X11 default colormap ID.
pub(crate) const VIRTUAL_COLORMAP_ID: i64 = 0x20;

/// Offscreen software pixmap (used for X11 pixmaps, `VolatileImage`, DBE back buffers, and cursors).
#[derive(Clone, Debug)]
pub(crate) struct OffscreenPixmap {
    pub width: u32,
    pub height: u32,
    pub depth: i32,
    pub pixels: Vec<u32>,
}

impl OffscreenPixmap {
    #[must_use]
    pub fn new(width: u32, height: u32, depth: i32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            depth,
            pixels: vec![0xFF_EE_EE_EE; (w as usize).saturating_mul(h as usize)],
        }
    }
}

/// Graphics context state (`XCreateGC` / `XSetForeground` / `XSetCopyMode`).
#[derive(Clone, Debug)]
pub(crate) struct X11GcState {
    pub drawable: i64,
    pub foreground: u32,
    pub background: u32,
    pub xor_mode: bool,
    pub xor_pixel: u32,
    /// Optional clip region (rectangular or multi-band `Region`) in drawable coordinates.
    pub clip: Option<Arc<crate::sun::java2d::software::ClipRegion>>,
}

impl Default for X11GcState {
    fn default() -> Self {
        Self {
            drawable: 0,
            foreground: 0xFF_00_00_00,
            background: 0xFF_FF_FF_FF,
            xor_mode: false,
            xor_pixel: 0,
            clip: None,
        }
    }
}

/// Window metadata tracked for X11/Win32/Cocoa hierarchy, properties, and child subwindows.
#[derive(Clone, Debug)]
pub(crate) struct ManagedWindowRecord {
    /// Handle in the backing [`DisplayBackend`] (`None` for child/offscreen subwindows that paint
    /// onto their ancestor top-level window).
    pub backend_window: Option<WindowId>,
    /// Parent native window handle (`VIRTUAL_ROOT_WINDOW` for top-level windows).
    pub parent: i64,
    /// Child native window handles in stacking order.
    pub children: Vec<i64>,
    /// Position relative to parent.
    pub x: i32,
    pub y: i32,
    /// Dimensions in pixels.
    pub width: u32,
    pub height: u32,
    /// Whether the window is currently mapped/visible.
    pub mapped: bool,
    /// Whether this window is override-redirect (popup/tooltip/menu).
    pub override_redirect: bool,
    /// Background ARGB pixel.
    pub background: u32,
    /// Event mask selected via `XSelectInput`.
    pub event_mask: i64,
    /// Arbitrary X11 window properties (`atom -> (type_atom, format, raw_bytes)`).
    pub properties: AHashMap<i64, (i64, i32, Vec<u8>)>,
    /// Associated DBE back buffer drawable ID, if allocated.
    pub back_buffer: Option<i64>,
    /// Title string.
    pub title: String,
    /// Platform widget kind/text (used for Windows heavyweight `W*Peer` software painting).
    pub widget_label: String,
    pub widget_checked: bool,
}

/// Target surface referenced by a `sun.java2d.SurfaceData.pData` handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SurfaceTarget {
    /// Top-level or child X11/Win32/Cocoa window (`window_handle` -> resolves to `WindowId` + offset).
    Window { handle: i64 },
    /// Offscreen pixmap / back buffer (`pixmap_id`).
    Pixmap { id: i64 },
}

/// Pending X11 synthetic event encoded in Rust before writing into an `XEvent` native struct.
#[derive(Clone, Debug)]
pub(crate) enum QueuedX11Event {
    Display(DisplayEvent),
    MapNotify {
        window: i64,
        override_redirect: bool,
    },
    UnmapNotify {
        window: i64,
    },
    ConfigureNotify {
        window: i64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        override_redirect: bool,
    },
    ReparentNotify {
        window: i64,
        parent: i64,
        x: i32,
        y: i32,
    },
    DestroyNotify {
        window: i64,
    },
    PropertyNotify {
        window: i64,
        atom: i64,
        state: i32,
    },
    ClientMessage {
        window: i64,
        message_type: i64,
        format: i32,
        data: [i64; 5],
    },
    Expose {
        window: i64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    SelectionNotify {
        requestor: i64,
        selection: i64,
        target: i64,
        property: i64,
    },
    FocusChange {
        window: i64,
        focused: bool,
    },
}

/// Per-VM AWT windowing, atom, pixmap, selection, and screen-surface state.
#[derive(Debug)]
pub(crate) struct AwtDisplayState {
    next_id: AtomicI64,
    next_atom: AtomicI64,
    next_serial: AtomicI64,
    /// Native window handle -> metadata record.
    pub windows: RwLock<AHashMap<i64, ManagedWindowRecord>>,
    /// `DisplayBackend` [`WindowId`] -> native window handle.
    pub backend_to_native: RwLock<AHashMap<WindowId, i64>>,
    /// Offscreen pixmaps (`pixmap_id -> OffscreenPixmap`).
    pub pixmaps: RwLock<AHashMap<i64, OffscreenPixmap>>,
    /// X11 Graphics Contexts (`gc_id -> X11GcState`).
    pub gcs: RwLock<AHashMap<i64, X11GcState>>,
    /// `SurfaceData.pData` -> [`SurfaceTarget`].
    pub surfaces: RwLock<AHashMap<i64, SurfaceTarget>>,
    /// X11 atom name -> atom ID.
    atoms_by_name: RwLock<AHashMap<String, i64>>,
    /// X11 atom ID -> atom name.
    atoms_by_id: RwLock<AHashMap<i64, String>>,
    /// X11 selection atom -> owner native window handle.
    pub selection_owners: RwLock<AHashMap<i64, i64>>,
    /// X11 queued synthetic events (`MapNotify`, `ConfigureNotify`, `ClientMessage`, etc.) + put-back queue.
    pub x11_events: RwLock<VecDeque<QueuedX11Event>>,
    /// Async wakeup notified whenever a synthetic X11 event is enqueued.
    pub x11_event_notify: Arc<tokio::sync::Notify>,
    /// Native peer / toolkit object handle table (used by macOS `CPlatformWindow`/Windows `W*Peer`).
    pub peer_windows: RwLock<AHashMap<i64, WindowId>>,
    /// Active input focus window (native handle).
    pub focused_native: RwLock<i64>,
    /// Current screen pointer coordinates and modifiers cache.
    pub last_pointer: RwLock<(i32, i32, Modifiers)>,
    /// Secondary event loop exit flag.
    pub secondary_loop_exit: RwLock<bool>,
}

impl Default for AwtDisplayState {
    fn default() -> Self {
        let state = Self {
            next_id: AtomicI64::new(0x100),
            next_atom: AtomicI64::new(100),
            next_serial: AtomicI64::new(1),
            windows: RwLock::new(AHashMap::new()),
            backend_to_native: RwLock::new(AHashMap::new()),
            pixmaps: RwLock::new(AHashMap::new()),
            gcs: RwLock::new(AHashMap::new()),
            surfaces: RwLock::new(AHashMap::new()),
            atoms_by_name: RwLock::new(AHashMap::new()),
            atoms_by_id: RwLock::new(AHashMap::new()),
            selection_owners: RwLock::new(AHashMap::new()),
            x11_events: RwLock::new(VecDeque::new()),
            x11_event_notify: Arc::new(tokio::sync::Notify::new()),
            peer_windows: RwLock::new(AHashMap::new()),
            focused_native: RwLock::new(0),
            last_pointer: RwLock::new((0, 0, Modifiers::empty())),
            secondary_loop_exit: RwLock::new(false),
        };
        state.init_standard_atoms();
        // Register root window.
        state.windows.write().insert(
            VIRTUAL_ROOT_WINDOW,
            ManagedWindowRecord {
                backend_window: None,
                parent: 0,
                children: Vec::new(),
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
                mapped: true,
                override_redirect: false,
                background: 0xFF_00_5C_5C,
                event_mask: 0,
                properties: AHashMap::new(),
                back_buffer: None,
                title: "root".to_string(),
                widget_label: String::new(),
                widget_checked: false,
            },
        );
        state.init_xsettings_window();
        state
    }
}

impl AwtDisplayState {
    /// Returns (or initializes) the per-VM [`AwtDisplayState`].
    ///
    /// # Errors
    /// Returns an error if the VM resource manager fails.
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        let screen = Self::primary_screen(vm);
        vm.resource_manager().get_or_init(|| {
            let state = Self::default();
            if let Some(root) = state.windows.write().get_mut(&VIRTUAL_ROOT_WINDOW) {
                root.width = screen.width;
                root.height = screen.height;
            }
            state
        })
    }

    /// Returns the per-VM [`AwtDisplayState`] if already initialized.
    #[must_use]
    pub(crate) fn try_for_vm<V: VM + ?Sized>(vm: &V) -> Option<Arc<Self>> {
        vm.resource_manager().get::<Self>()
    }

    /// Returns whether the VM is running in headful GUI mode.
    #[must_use]
    pub(crate) fn is_headful<V: VM + ?Sized>(vm: &V) -> bool {
        if let Some(prop) = vm.system_properties().get("java.awt.headless")
            && prop.eq_ignore_ascii_case("true")
        {
            return false;
        }
        vm.display_backend().is_some_and(|b| b.is_headful())
    }

    /// Returns the attached [`DisplayBackend`], if headful.
    #[must_use]
    pub(crate) fn backend<V: VM + ?Sized>(vm: &V) -> Option<Arc<dyn DisplayBackend>> {
        vm.display_backend().filter(|b| b.is_headful())
    }

    /// Returns primary screen info from the attached backend (or default 1280x800).
    #[must_use]
    pub(crate) fn primary_screen<V: VM + ?Sized>(vm: &V) -> ScreenInfo {
        Self::backend(vm)
            .and_then(|b| b.screens().into_iter().next())
            .unwrap_or_default()
    }

    /// Allocates a new unique non-zero 32-bit-safe handle (safe on both 64-bit and wasm32!).
    #[must_use]
    pub(crate) fn next_handle(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Allocates the next X11 event serial number.
    #[must_use]
    pub(crate) fn next_serial(&self) -> i64 {
        self.next_serial.fetch_add(1, Ordering::Relaxed)
    }

    fn init_standard_atoms(&self) {
        // Predefined X11 Xatom.h values (1..=68)
        let predefined: &[(i64, &str)] = &[
            (1, "PRIMARY"),
            (2, "SECONDARY"),
            (3, "ARC"),
            (4, "ATOM"),
            (5, "BITMAP"),
            (6, "CARDINAL"),
            (7, "COLORMAP"),
            (8, "CURSOR"),
            (9, "CUT_BUFFER0"),
            (19, "INTEGER"),
            (20, "PIXMAP"),
            (21, "POINT"),
            (22, "RECTANGLE"),
            (23, "RESOURCE_MANAGER"),
            (31, "STRING"),
            (32, "VISUALID"),
            (33, "WINDOW"),
            (34, "WM_COMMAND"),
            (35, "WM_HINTS"),
            (36, "WM_CLIENT_MACHINE"),
            (37, "WM_ICON_NAME"),
            (38, "WM_ICON_SIZE"),
            (39, "WM_NAME"),
            (40, "WM_NORMAL_HINTS"),
            (41, "WM_SIZE_HINTS"),
            (42, "WM_ZOOM_HINTS"),
            (67, "WM_CLASS"),
            (68, "WM_TRANSIENT_FOR"),
        ];
        let mut by_name = self.atoms_by_name.write();
        let mut by_id = self.atoms_by_id.write();
        for &(id, name) in predefined {
            by_name.insert(name.to_string(), id);
            by_id.insert(id, name.to_string());
        }
        drop(by_name);
        drop(by_id);
        for name in [
            "WM_PROTOCOLS",
            "WM_DELETE_WINDOW",
            "WM_TAKE_FOCUS",
            "WM_STATE",
            "WM_CHANGE_STATE",
            "UTF8_STRING",
            "COMPOUND_TEXT",
            "CLIPBOARD",
            "TARGETS",
            "TIMESTAMP",
            "MULTIPLE",
            "_MOTIF_WM_HINTS",
            "_NET_SUPPORTED",
            "_NET_WM_NAME",
            "_NET_WM_ICON_NAME",
            "_NET_WM_ICON",
            "_NET_WM_STATE",
            "_NET_WM_STATE_MAXIMIZED_HORZ",
            "_NET_WM_STATE_MAXIMIZED_VERT",
            "_NET_WM_STATE_FULLSCREEN",
            "_NET_WM_STATE_ABOVE",
            "_NET_WM_STATE_MODAL",
            "_NET_WM_STATE_HIDDEN",
            "_NET_WM_WINDOW_TYPE",
            "_NET_WM_WINDOW_TYPE_NORMAL",
            "_NET_WM_WINDOW_TYPE_DIALOG",
            "_NET_WM_WINDOW_TYPE_POPUP_MENU",
            "_NET_WM_WINDOW_TYPE_UTILITY",
            "_NET_FRAME_EXTENTS",
            "_NET_WORKAREA",
            "_NET_ACTIVE_WINDOW",
            "_NET_WM_WINDOW_OPACITY",
            "_NET_WM_PID",
            "XdndAware",
            "XdndEnter",
            "XdndPosition",
            "XdndStatus",
            "XdndLeave",
            "XdndDrop",
            "XdndFinished",
            "XdndSelection",
            "XdndTypeList",
            "XdndActionCopy",
            "XdndActionMove",
            "XdndActionLink",
            "_XSETTINGS_S0",
            "_XSETTINGS_SETTINGS",
        ] {
            let _ = self.intern_atom(name, false);
        }
    }

    /// Publishes an internal virtual `_XSETTINGS_S0` selection owner window containing the
    /// freedesktop.org `_XSETTINGS_SETTINGS` property derived from host `FontConfig` settings so
    /// `OpenJDK`'s `XAWTXSettings` and `UNIXToolkit.getDesktopAAHints()` resolve the exact same
    /// `awt.font.desktophints` (e.g. `LCD_HRGB`, `ON`, or `OFF`) as native `OpenJDK`.
    fn init_xsettings_window(&self) {
        let sel_atom = self.intern_atom("_XSETTINGS_S0", false);
        let prop_atom = self.intern_atom("_XSETTINGS_SETTINGS", false);
        let payload = encode_xsettings_property();
        let mut properties = AHashMap::new();
        properties.insert(prop_atom, (prop_atom, 8, payload));
        self.windows.write().insert(
            VIRTUAL_XSETTINGS_WINDOW,
            ManagedWindowRecord {
                backend_window: None,
                parent: VIRTUAL_ROOT_WINDOW,
                children: Vec::new(),
                x: 0,
                y: 0,
                width: 1,
                height: 1,
                mapped: false,
                override_redirect: true,
                background: 0,
                event_mask: 0,
                properties,
                back_buffer: None,
                title: "_XSETTINGS_S0".to_string(),
                widget_label: String::new(),
                widget_checked: false,
            },
        );
        self.selection_owners
            .write()
            .insert(sel_atom, VIRTUAL_XSETTINGS_WINDOW);
    }

    /// Interns an X11 atom name, returning its unique non-zero atom ID.
    pub(crate) fn intern_atom(&self, name: &str, only_if_exists: bool) -> i64 {
        if let Some(&id) = self.atoms_by_name.read().get(name) {
            return id;
        }
        if only_if_exists {
            return 0;
        }
        let mut by_name = self.atoms_by_name.write();
        if let Some(&id) = by_name.get(name) {
            return id;
        }
        let id = self.next_atom.fetch_add(1, Ordering::Relaxed);
        by_name.insert(name.to_string(), id);
        self.atoms_by_id.write().insert(id, name.to_string());
        id
    }

    /// Resolves an X11 atom ID back to its name.
    #[must_use]
    pub(crate) fn atom_name(&self, atom: i64) -> Option<String> {
        self.atoms_by_id.read().get(&atom).cloned()
    }

    /// Creates a managed X11 window (top-level if `parent == VIRTUAL_ROOT_WINDOW` or `0`,
    /// otherwise a child window relative to `parent`).
    pub(crate) fn create_x11_window<V: VM + ?Sized>(
        &self,
        vm: &V,
        parent: i64,
        bounds: Rect,
        override_redirect: bool,
        background: u32,
    ) -> Result<i64> {
        let handle = self.next_handle();
        let parent = if parent == 0 {
            VIRTUAL_ROOT_WINDOW
        } else {
            parent
        };
        let is_top_level = parent == VIRTUAL_ROOT_WINDOW;
        let width = bounds.width.max(1);
        let height = bounds.height.max(1);
        let backend_window = if is_top_level && let Some(backend) = Self::backend(vm) {
            let cfg = WindowConfig {
                title: String::new(),
                x: bounds.x,
                y: bounds.y,
                width,
                height,
                resizable: !override_redirect,
                decorated: !override_redirect,
                always_on_top: override_redirect,
                visible: false,
                modal: false,
                transparent: false,
                parent: None,
                kind: if override_redirect {
                    WindowKind::Popup
                } else {
                    WindowKind::Normal
                },
            };
            let wid = backend.create_window(cfg)?;
            self.backend_to_native.write().insert(wid, handle);
            Some(wid)
        } else {
            None
        };

        let record = ManagedWindowRecord {
            backend_window,
            parent,
            children: Vec::new(),
            x: bounds.x,
            y: bounds.y,
            width,
            height,
            mapped: false,
            override_redirect,
            background,
            event_mask: 0,
            properties: AHashMap::new(),
            back_buffer: None,
            title: String::new(),
            widget_label: String::new(),
            widget_checked: false,
        };
        let mut windows = self.windows.write();
        windows.insert(handle, record);
        if let Some(p) = windows.get_mut(&parent) {
            p.children.push(handle);
        }
        Ok(handle)
    }

    /// Returns `true` if `window` and all of its ancestors up to the root window are mapped.
    #[must_use]
    pub(crate) fn is_window_viewable(&self, window: i64) -> bool {
        let windows = self.windows.read();
        let mut cur = window;
        for _ in 0..32 {
            let Some(rec) = windows.get(&cur) else {
                return false;
            };
            if !rec.mapped {
                return false;
            }
            if cur == VIRTUAL_ROOT_WINDOW || rec.parent == 0 || rec.parent == cur {
                return true;
            }
            cur = rec.parent;
        }
        false
    }

    /// Resolves any window handle (including nested child windows) to its enclosing top-level
    /// backend [`WindowId`] plus the accumulated `(offset_x, offset_y)` relative to that top-level
    /// window's client origin.
    #[must_use]
    pub(crate) fn resolve_window_target(
        &self,
        handle: i64,
    ) -> Option<(WindowId, i32, i32, u32, u32)> {
        let windows = self.windows.read();
        let start = windows.get(&handle)?;
        let w = start.width;
        let h = start.height;
        let mut cur = handle;
        let mut ox = 0i32;
        let mut oy = 0i32;
        for _ in 0..32 {
            let rec = windows.get(&cur)?;
            if let Some(wid) = rec.backend_window {
                return Some((wid, ox, oy, w, h));
            }
            if rec.parent == 0 || rec.parent == VIRTUAL_ROOT_WINDOW || rec.parent == cur {
                return None;
            }
            ox = ox.saturating_add(rec.x);
            oy = oy.saturating_add(rec.y);
            cur = rec.parent;
        }
        None
    }

    /// Resolves a window handle's absolute screen origin `(screen_x, screen_y)` and size `(w, h)`.
    #[must_use]
    pub(crate) fn window_screen_bounds(&self, handle: i64) -> Option<(i32, i32, u32, u32)> {
        let windows = self.windows.read();
        let start = windows.get(&handle)?;
        let w = start.width;
        let h = start.height;
        let mut cur = handle;
        let mut sx = 0i32;
        let mut sy = 0i32;
        for _ in 0..32 {
            let rec = windows.get(&cur)?;
            if cur == VIRTUAL_ROOT_WINDOW {
                break;
            }
            sx = sx.saturating_add(rec.x);
            sy = sy.saturating_add(rec.y);
            if rec.parent == 0 || rec.parent == VIRTUAL_ROOT_WINDOW || rec.parent == cur {
                break;
            }
            cur = rec.parent;
        }
        Some((sx, sy, w, h))
    }

    /// Hit-tests `(x, y)` in client coordinates of `wid` down through mapped child windows,
    /// returning `(deepest_native_handle, local_x, local_y)`.
    #[must_use]
    pub(crate) fn hit_test_window(&self, wid: WindowId, x: i32, y: i32) -> (i64, i32, i32) {
        let Some(mut current) = self.native_handle_for_backend(wid) else {
            return (0, x, y);
        };
        let (mut lx, mut ly) = (x, y);
        let windows = self.windows.read();
        for _ in 0..32 {
            let Some(rec) = windows.get(&current) else {
                break;
            };
            let mut found = None;
            for &child in rec.children.iter().rev() {
                if let Some(crec) = windows.get(&child)
                    && crec.mapped
                    && lx >= crec.x
                    && ly >= crec.y
                    && lx < crec.x.saturating_add(crec.width.cast_signed())
                    && ly < crec.y.saturating_add(crec.height.cast_signed())
                {
                    found = Some((child, lx - crec.x, ly - crec.y));
                    break;
                }
            }
            if let Some((child, nx, ny)) = found {
                current = child;
                lx = nx;
                ly = ny;
            } else {
                break;
            }
        }
        (current, lx, ly)
    }

    /// Returns the `XFocusProxyWindow` child of `top` if present, otherwise `top`.
    ///
    /// `OpenJDK`'s `XWindowPeer` / `XDecoratedPeer` routes `FocusIn`/`FocusOut` and keyboard events
    /// exclusively through its 1x1 `(-1, -1)` child `XFocusProxyWindow`.
    #[must_use]
    pub(crate) fn focus_target_for_top(&self, top: i64) -> i64 {
        if top == 0 {
            return 0;
        }
        let windows = self.windows.read();
        let Some(rec) = windows.get(&top) else {
            return top;
        };
        for &child_id in &rec.children {
            if let Some(child) = windows.get(&child_id)
                && child.x == -1
                && child.y == -1
                && child.width == 1
                && child.height == 1
            {
                return child_id;
            }
        }
        top
    }

    /// Returns the target X11 window for keyboard events on `wid`: if the currently focused
    /// native window (`XSetInputFocus`, e.g. `XFocusProxyWindow`) is a descendant of `top`,
    /// returns that focused handle; otherwise returns `focus_target_for_top(top)`.
    #[must_use]
    pub(crate) fn keyboard_target_for_backend(&self, wid: WindowId) -> i64 {
        let Some(top) = self.native_handle_for_backend(wid) else {
            return 0;
        };
        let focused = *self.focused_native.read();
        if focused != 0 && focused != top {
            let windows = self.windows.read();
            let mut cur = focused;
            for _ in 0..32 {
                if cur == top {
                    return focused;
                }
                let Some(rec) = windows.get(&cur) else {
                    break;
                };
                if rec.parent == 0 || rec.parent == VIRTUAL_ROOT_WINDOW {
                    break;
                }
                cur = rec.parent;
            }
        }
        self.focus_target_for_top(top)
    }

    /// Creates an offscreen pixmap and returns its unique drawable ID.
    pub(crate) fn create_pixmap(&self, width: u32, height: u32, depth: i32) -> i64 {
        let id = self.next_handle();
        self.pixmaps
            .write()
            .insert(id, OffscreenPixmap::new(width, height, depth));
        id
    }

    /// Registers a `SurfaceData.pData` pointer for a drawable (either window or pixmap).
    pub(crate) fn register_surface_for_drawable(&self, drawable: i64) -> i64 {
        let p_data = self.next_handle();
        let target = if self.pixmaps.read().contains_key(&drawable) {
            SurfaceTarget::Pixmap { id: drawable }
        } else {
            SurfaceTarget::Window { handle: drawable }
        };
        self.surfaces.write().insert(p_data, target);
        p_data
    }

    /// Registers a `SurfaceData.pData` pointer directly for a backend [`WindowId`] (used by
    /// macOS `OSXOffScreenSurfaceData` / Windows `GDIWindowSurfaceData`).
    pub(crate) fn register_surface_for_backend_window(&self, wid: WindowId) -> i64 {
        let native_handle = self
            .backend_to_native
            .read()
            .get(&wid)
            .copied()
            .unwrap_or_else(|| {
                let h = self.next_handle();
                self.windows.write().insert(
                    h,
                    ManagedWindowRecord {
                        backend_window: Some(wid),
                        parent: VIRTUAL_ROOT_WINDOW,
                        children: Vec::new(),
                        x: 0,
                        y: 0,
                        width: 800,
                        height: 600,
                        mapped: true,
                        override_redirect: false,
                        background: 0xFF_EE_EE_EE,
                        event_mask: 0,
                        properties: AHashMap::new(),
                        back_buffer: None,
                        title: String::new(),
                        widget_label: String::new(),
                        widget_checked: false,
                    },
                );
                self.backend_to_native.write().insert(wid, h);
                h
            });
        self.register_surface_for_drawable(native_handle)
    }

    /// Resolves a `SurfaceData.pData` handle into its dimensions `(width, height)`.
    #[must_use]
    pub(crate) fn surface_dimensions<V: VM + ?Sized>(
        &self,
        vm: &V,
        p_data: i64,
    ) -> Option<(u32, u32)> {
        let target = *self.surfaces.read().get(&p_data)?;
        match target {
            SurfaceTarget::Pixmap { id } => {
                let pix = self.pixmaps.read();
                let p = pix.get(&id)?;
                Some((p.width, p.height))
            }
            SurfaceTarget::Window { handle } => {
                if let Some((wid, _ox, _oy, w, h)) = self.resolve_window_target(handle) {
                    if let Some(backend) = Self::backend(vm)
                        && let Some(geom) = backend.geometry(wid)
                        && self
                            .windows
                            .read()
                            .get(&handle)
                            .and_then(|r| r.backend_window)
                            == Some(wid)
                    {
                        return Some((geom.width, geom.height));
                    }
                    return Some((w, h));
                }
                self.windows
                    .read()
                    .get(&handle)
                    .map(|r| (r.width, r.height))
            }
        }
    }

    /// Copies pixels out of a registered `SurfaceTarget` into a straight-ARGB buffer.
    #[must_use]
    pub(crate) fn snapshot_surface<V: VM + ?Sized>(
        &self,
        vm: &V,
        p_data: i64,
    ) -> Option<(u32, u32, Vec<u32>)> {
        let target = *self.surfaces.read().get(&p_data)?;
        match target {
            SurfaceTarget::Pixmap { id } => {
                let pix = self.pixmaps.read();
                let p = pix.get(&id)?;
                Some((p.width, p.height, p.pixels.clone()))
            }
            SurfaceTarget::Window { handle } => {
                let (wid, ox, oy, w, h) = self.resolve_window_target(handle)?;
                let backend = Self::backend(vm)?;
                let mut out = vec![0xFF_EE_EE_EE; (w as usize).saturating_mul(h as usize)];
                let mut actual_w = w;
                let mut actual_h = h;
                backend.with_surface(wid, &mut |pixels, bw, bh| {
                    if ox == 0 && oy == 0 && bw == w && bh == h {
                        out = pixels.to_vec();
                        actual_w = bw;
                        actual_h = bh;
                        return;
                    }
                    let src_width = bw as usize;
                    let src_height = bh as usize;
                    let dst_width = w as usize;
                    for row in 0..(h as usize) {
                        let sy = oy.saturating_add(i32::try_from(row).unwrap_or(0));
                        let Ok(src_row) = usize::try_from(sy) else {
                            continue;
                        };
                        if src_row >= src_height {
                            continue;
                        }
                        for col in 0..dst_width {
                            let sx = ox.saturating_add(i32::try_from(col).unwrap_or(0));
                            let Ok(src_col) = usize::try_from(sx) else {
                                continue;
                            };
                            if src_col >= src_width {
                                continue;
                            }
                            if let (Some(&px), Some(slot)) = (
                                pixels.get(src_row * src_width + src_col),
                                out.get_mut(row * dst_width + col),
                            ) {
                                *slot = px;
                            }
                        }
                    }
                });
                Some((actual_w, actual_h, out))
            }
        }
    }

    /// Provides mutable access to the ARGB pixel slice for a registered `SurfaceTarget` and marks
    /// the backing window dirty + flushed afterward.
    pub(crate) fn with_surface_pixels_mut<V: VM + ?Sized, R>(
        &self,
        vm: &V,
        p_data: i64,
        f: impl FnOnce(&mut [u32], u32, u32, i32, i32) -> R,
    ) -> Option<R> {
        self.with_surface_pixels_mut_rect(vm, p_data, None, f)
    }

    /// Provides mutable access to the ARGB pixel slice for a registered `SurfaceTarget`, marking
    /// only `dirty` (in surface-local coordinates, or the entire surface when `None`) dirty.
    pub(crate) fn with_surface_pixels_mut_rect<V: VM + ?Sized, R>(
        &self,
        vm: &V,
        p_data: i64,
        dirty: Option<Rect>,
        f: impl FnOnce(&mut [u32], u32, u32, i32, i32) -> R,
    ) -> Option<R> {
        let target = *self.surfaces.read().get(&p_data)?;
        match target {
            SurfaceTarget::Pixmap { id } => {
                let mut pix = self.pixmaps.write();
                let p = pix.get_mut(&id)?;
                Some(f(&mut p.pixels, p.width, p.height, 0, 0))
            }
            SurfaceTarget::Window { handle } => {
                let (wid, ox, oy, _w, _h) = self.resolve_window_target(handle)?;
                let backend = Self::backend(vm)?;
                let mapped_dirty = dirty.map(|r| {
                    Rect::new(
                        r.x.saturating_add(ox),
                        r.y.saturating_add(oy),
                        r.width,
                        r.height,
                    )
                });
                let mut f_opt = Some(f);
                let mut res = None;
                backend.with_surface_mut_dirty(wid, mapped_dirty, &mut |pixels, bw, bh| {
                    if let Some(cb) = f_opt.take() {
                        res = Some(cb(pixels, bw, bh, ox, oy));
                    }
                });
                backend.flush(Some(wid));
                res
            }
        }
    }

    /// Provides mutable access to any X11 drawable (window OR pixmap) by drawable ID directly.
    pub(crate) fn with_drawable_pixels_mut<V: VM + ?Sized, R>(
        &self,
        vm: &V,
        drawable: i64,
        f: impl FnOnce(&mut [u32], u32, u32, i32, i32) -> R,
    ) -> Option<R> {
        self.with_drawable_pixels_mut_rect(vm, drawable, None, f)
    }

    /// Provides mutable access to any X11 drawable (window OR pixmap), marking only `dirty`
    /// (in drawable-local coordinates, or the entire window when `None`) dirty.
    pub(crate) fn with_drawable_pixels_mut_rect<V: VM + ?Sized, R>(
        &self,
        vm: &V,
        drawable: i64,
        dirty: Option<Rect>,
        f: impl FnOnce(&mut [u32], u32, u32, i32, i32) -> R,
    ) -> Option<R> {
        if self.pixmaps.read().contains_key(&drawable) {
            let mut pix = self.pixmaps.write();
            let p = pix.get_mut(&drawable)?;
            return Some(f(&mut p.pixels, p.width, p.height, 0, 0));
        }
        let (wid, ox, oy, _w, _h) = self.resolve_window_target(drawable)?;
        let backend = Self::backend(vm)?;
        let mapped_dirty = dirty.map(|r| {
            Rect::new(
                r.x.saturating_add(ox),
                r.y.saturating_add(oy),
                r.width,
                r.height,
            )
        });
        let mut f_opt = Some(f);
        let mut res = None;
        backend.with_surface_mut_dirty(wid, mapped_dirty, &mut |pixels, bw, bh| {
            if let Some(cb) = f_opt.take() {
                res = Some(cb(pixels, bw, bh, ox, oy));
            }
        });
        backend.flush(Some(wid));
        res
    }

    /// Copies a rectangle from one drawable (window or pixmap) into another, snapshotting only the
    /// requested source sub-rectangle and marking only the destination sub-rectangle dirty.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn copy_drawable_area<V: VM + ?Sized>(
        &self,
        vm: &V,
        src_drawable: i64,
        dst_drawable: i64,
        src_x: i32,
        src_y: i32,
        dst_x: i32,
        dst_y: i32,
        width: i32,
        height: i32,
    ) {
        if width <= 0 || height <= 0 {
            return;
        }
        // Snapshot only the clipped source sub-rectangle to avoid cloning full framebuffers and
        // to avoid deadlocking when src == dst.
        let snap_subrect = |pixels: &[u32], sw: u32, sh: u32, sox: i32, soy: i32| {
            let src_max_x = sw.cast_signed();
            let src_max_y = sh.cast_signed();
            let sx0 = sox.saturating_add(src_x);
            let sy0 = soy.saturating_add(src_y);
            let cx0 = sx0.max(0).min(src_max_x);
            let cy0 = sy0.max(0).min(src_max_y);
            let cx1 = sx0.saturating_add(width).max(0).min(src_max_x);
            let cy1 = sy0.saturating_add(height).max(0).min(src_max_y);
            if cx0 >= cx1 || cy0 >= cy1 {
                return None;
            }
            let cw = (cx1 - cx0).cast_unsigned() as usize;
            let ch = (cy1 - cy0).cast_unsigned() as usize;
            let sw_u = sw as usize;
            let mut buf = Vec::with_capacity(cw.saturating_mul(ch));
            for row in 0..ch {
                let s_start =
                    (cy0.cast_unsigned() as usize + row) * sw_u + cx0.cast_unsigned() as usize;
                if let Some(slice) = pixels.get(s_start..s_start + cw) {
                    buf.extend_from_slice(slice);
                }
            }
            Some((cx0 - sx0, cy0 - sy0, cw, ch, buf))
        };

        let src_patch = if let Some(p) = self.pixmaps.read().get(&src_drawable) {
            snap_subrect(&p.pixels, p.width, p.height, 0, 0)
        } else if let Some((wid, ox, oy, _, _)) = self.resolve_window_target(src_drawable)
            && let Some(backend) = Self::backend(vm)
        {
            let mut snap = None;
            backend.with_surface(wid, &mut |pixels, bw, bh| {
                snap = snap_subrect(pixels, bw, bh, ox, oy);
            });
            snap
        } else {
            None
        };
        let Some((off_x, off_y, cw, ch, patch)) = src_patch else {
            return;
        };
        let dirty = Rect::new(
            dst_x.saturating_add(off_x),
            dst_y.saturating_add(off_y),
            u32::try_from(cw).unwrap_or(0),
            u32::try_from(ch).unwrap_or(0),
        );
        let _ = self.with_drawable_pixels_mut_rect(
            vm,
            dst_drawable,
            Some(dirty),
            |dst_pixels, dw, dh, dox, doy| {
                let dst_max_x = dw.cast_signed();
                let dst_max_y = dh.cast_signed();
                let dx0 = dox.saturating_add(dst_x).saturating_add(off_x);
                let dy0 = doy.saturating_add(dst_y).saturating_add(off_y);
                let patch_w = i32::try_from(cw).unwrap_or(0);
                let patch_h = i32::try_from(ch).unwrap_or(0);
                let rx0 = dx0.max(0).min(dst_max_x);
                let ry0 = dy0.max(0).min(dst_max_y);
                let rx1 = dx0.saturating_add(patch_w).max(0).min(dst_max_x);
                let ry1 = dy0.saturating_add(patch_h).max(0).min(dst_max_y);
                if rx0 >= rx1 || ry0 >= ry1 {
                    return;
                }
                let copy_w = (rx1 - rx0).cast_unsigned() as usize;
                let copy_h = (ry1 - ry0).cast_unsigned() as usize;
                let src_col0 = (rx0 - dx0).cast_unsigned() as usize;
                let src_row0 = (ry0 - dy0).cast_unsigned() as usize;
                let dw_u = dw as usize;
                let dst_col0 = rx0.cast_unsigned() as usize;
                let dst_row0 = ry0.cast_unsigned() as usize;
                for row in 0..copy_h {
                    let s_start = (src_row0 + row) * cw + src_col0;
                    let d_start = (dst_row0 + row) * dw_u + dst_col0;
                    if let (Some(src_row), Some(dst_row)) = (
                        patch.get(s_start..s_start + copy_w),
                        dst_pixels.get_mut(d_start..d_start + copy_w),
                    ) {
                        dst_row.copy_from_slice(src_row);
                    }
                }
            },
        );
    }

    /// Maps a [`WindowId`] back to its native X11/Win32/Cocoa handle.
    #[must_use]
    pub(crate) fn native_handle_for_backend(&self, wid: WindowId) -> Option<i64> {
        self.backend_to_native.read().get(&wid).copied()
    }

    /// Returns the window geometry from the backend (or cached record).
    #[must_use]
    pub(crate) fn window_geometry<V: VM + ?Sized>(
        &self,
        vm: &V,
        handle: i64,
    ) -> Option<WindowGeometry> {
        let rec = self.windows.read().get(&handle).cloned()?;
        if let Some(wid) = rec.backend_window
            && let Some(backend) = Self::backend(vm)
            && let Some(geom) = backend.geometry(wid)
        {
            return Some(geom);
        }
        Some(WindowGeometry {
            x: rec.x,
            y: rec.y,
            width: rec.width,
            height: rec.height,
            inset_top: 0,
            inset_left: 0,
            inset_bottom: 0,
            inset_right: 0,
            scale_factor: 1.0,
        })
    }

    /// Converts AWT/DisplayBackend [`Modifiers`] to X11 event `state` mask.
    #[must_use]
    pub(crate) const fn modifiers_to_x11_state(mods: Modifiers) -> i32 {
        let mut s = 0i32;
        if mods.contains(Modifiers::SHIFT) {
            s |= 1 << 0; // ShiftMask
        }
        if mods.contains(Modifiers::CAPS_LOCK) {
            s |= 1 << 1; // LockMask
        }
        if mods.contains(Modifiers::CTRL) {
            s |= 1 << 2; // ControlMask
        }
        if mods.contains(Modifiers::ALT) {
            s |= 1 << 3; // Mod1Mask
        }
        if mods.contains(Modifiers::NUM_LOCK) {
            s |= 1 << 4; // Mod2Mask
        }
        if mods.contains(Modifiers::META) {
            s |= 1 << 6; // Mod4Mask
        }
        if mods.contains(Modifiers::BUTTON1) {
            s |= 1 << 8; // Button1Mask
        }
        if mods.contains(Modifiers::BUTTON2) {
            s |= 1 << 9; // Button2Mask
        }
        if mods.contains(Modifiers::BUTTON3) {
            s |= 1 << 10; // Button3Mask
        }
        s
    }

    /// Converts a [`MouseButton`] to X11 button index (`1..=5`).
    #[must_use]
    pub(crate) const fn button_to_x11(btn: MouseButton) -> i32 {
        btn.to_x11_button().cast_signed()
    }

    /// Enqueues a synthetic X11 event and wakes any waiting event-loop threads.
    pub(crate) fn push_x11_event(&self, event: QueuedX11Event) {
        self.x11_events.write().push_back(event);
        self.x11_event_notify.notify_waiters();
    }

    /// Polls either a queued X11 event or translates the next [`DisplayEvent`] from the backend.
    pub(crate) fn poll_x11_event<V: VM + ?Sized>(&self, vm: &V) -> Option<QueuedX11Event> {
        let queued = self.x11_events.write().pop_front();
        if let Some(ev) = queued {
            return Some(ev);
        }
        let backend = Self::backend(vm)?;
        while let Some(ev) = backend.poll_event() {
            if matches!(ev, DisplayEvent::Wakeup) {
                continue;
            }
            self.sync_record_from_display_event(&ev);
            return Some(QueuedX11Event::Display(ev));
        }
        None
    }

    /// Synchronizes cached window bounds/focus when an OS [`DisplayEvent`] arrives.
    pub(crate) fn sync_record_from_display_event(&self, event: &DisplayEvent) {
        match event {
            DisplayEvent::WindowResized {
                window,
                width,
                height,
                ..
            } => {
                if let Some(h) = self.native_handle_for_backend(*window)
                    && let Some(rec) = self.windows.write().get_mut(&h)
                {
                    rec.width = *width;
                    rec.height = *height;
                }
            }
            DisplayEvent::WindowMoved { window, x, y } => {
                if let Some(h) = self.native_handle_for_backend(*window)
                    && let Some(rec) = self.windows.write().get_mut(&h)
                {
                    rec.x = *x;
                    rec.y = *y;
                }
            }
            DisplayEvent::WindowFocused { window, focused } => {
                if let Some(h) = self.native_handle_for_backend(*window) {
                    if *focused {
                        *self.focused_native.write() = h;
                    } else if *self.focused_native.read() == h {
                        *self.focused_native.write() = 0;
                    }
                }
            }
            DisplayEvent::MouseMoved {
                screen_x,
                screen_y,
                modifiers,
                ..
            }
            | DisplayEvent::MousePressed {
                screen_x,
                screen_y,
                modifiers,
                ..
            }
            | DisplayEvent::MouseReleased {
                screen_x,
                screen_y,
                modifiers,
                ..
            } => {
                *self.last_pointer.write() = (*screen_x, *screen_y, *modifiers);
            }
            _ => {}
        }
    }

    /// Marks the backing window for `drawable` dirty on `rect`.
    pub(crate) fn mark_drawable_dirty<V: VM + ?Sized>(
        &self,
        vm: &V,
        drawable: i64,
        rect: Option<Rect>,
    ) {
        if let Some((wid, ox, oy, _, _)) = self.resolve_window_target(drawable)
            && let Some(backend) = Self::backend(vm)
        {
            let shifted = rect.map(|r| Rect::new(r.x + ox, r.y + oy, r.width, r.height));
            backend.mark_dirty(wid, shifted);
            backend.flush(Some(wid));
        }
    }
}

/// Returns whether the X11 data model uses 4-byte (`"32"`) or 8-byte (`"64"`) `long`s in
/// `sun.awt.X11.Native`.
#[must_use]
pub(crate) fn x11_long_size<V: VM + ?Sized>(vm: &V) -> usize {
    if let Some(model) = vm.system_properties().get("sun.arch.data.model") {
        if model == "32" {
            return 4;
        }
        if model == "64" {
            return 8;
        }
    }
    size_of::<usize>()
}

/// Writes a single native-sized X11 `long` (4 or 8 bytes depending on `sun.arch.data.model`) into
/// `vm.native_memory()` at `address`.
pub(crate) fn write_x11_long<V: VM + ?Sized>(vm: &V, address: i64, value: i64) {
    if address == 0 {
        return;
    }
    let bytes = if x11_long_size(vm) == 4 {
        #[expect(clippy::cast_possible_truncation)]
        (value as i32).to_ne_bytes().to_vec()
    } else {
        value.to_ne_bytes().to_vec()
    };
    vm.native_memory().write_bytes(address, &bytes);
}

/// Writes a 32-bit `int` into `vm.native_memory()` at `address`.
pub(crate) fn write_x11_int<V: VM + ?Sized>(vm: &V, address: i64, value: i32) {
    if address == 0 {
        return;
    }
    vm.native_memory()
        .write_bytes(address, &value.to_ne_bytes());
}

/// Writes a 64-bit `long` into `vm.native_memory()` at `address` (used for LP64 struct fields).
pub(crate) fn write_x11_i64<V: VM + ?Sized>(vm: &V, address: i64, value: i64) {
    if address == 0 {
        return;
    }
    vm.native_memory()
        .write_bytes(address, &value.to_ne_bytes());
}

/// Reads a 32-bit `int` from `vm.native_memory()` at `address`.
#[must_use]
pub(crate) fn read_x11_int<V: VM + ?Sized>(vm: &V, address: i64) -> i32 {
    if address == 0 {
        return 0;
    }
    let bytes = vm.native_memory().read_bytes(address, 4);
    <[u8; 4]>::try_from(bytes.as_slice()).map_or(0, i32::from_ne_bytes)
}

/// Reads a native-sized X11 `long` from `vm.native_memory()` at `address`.
#[must_use]
pub(crate) fn read_x11_long<V: VM + ?Sized>(vm: &V, address: i64) -> i64 {
    if address == 0 {
        return 0;
    }
    if x11_long_size(vm) == 4 {
        i64::from(read_x11_int(vm, address))
    } else {
        let bytes = vm.native_memory().read_bytes(address, 8);
        <[u8; 8]>::try_from(bytes.as_slice()).map_or(0, i64::from_ne_bytes)
    }
}

/// Allocates a zeroed buffer in `vm.native_memory()` and returns its pointer.
pub(crate) fn alloc_x11_zeroed<V: VM + ?Sized>(vm: &V, size: usize) -> i64 {
    let Some(addr) = vm.native_memory().allocate(size.max(1)) else {
        return 0;
    };
    let zeros = vec![0u8; size.max(1)];
    vm.native_memory().write_bytes(addr, &zeros);
    addr
}

/// Encodes a freedesktop.org `_XSETTINGS_SETTINGS` little-endian binary blob matching the host
/// `FontConfig` antialiasing, subpixel RGBA, and hinting configuration.
fn encode_xsettings_property() -> Vec<u8> {
    #[cfg(any(target_family = "unix", target_family = "wasm"))]
    let (aa_val, rgba_str, hint_val, hint_style) = {
        let fc = crate::sun::font::engine::detect_fontconfig_settings();
        let (aa, rgba) = match fc.aa_hint {
            crate::sun::font::engine::AA_OFF => (0, "none"),
            crate::sun::font::engine::AA_LCD_HRGB => (1, "rgb"),
            crate::sun::font::engine::AA_LCD_HBGR => (1, "bgr"),
            crate::sun::font::engine::AA_LCD_VRGB => (1, "vrgb"),
            crate::sun::font::engine::AA_LCD_VBGR => (1, "vbgr"),
            _ => (1, "none"),
        };
        (aa, rgba, i32::from(fc.hinting), fc.hint_style.as_str())
    };
    #[cfg(not(any(target_family = "unix", target_family = "wasm")))]
    let (aa_val, rgba_str, hint_val, hint_style) = (1, "rgb", 1, "hintslight");

    let push_padded_bytes = |out: &mut Vec<u8>, bytes: &[u8]| {
        out.extend_from_slice(bytes);
        let pad = (4 - (bytes.len() & 3)) & 3;
        out.resize(out.len() + pad, 0);
    };
    let push_int = |out: &mut Vec<u8>, name: &str, value: i32| {
        let nb = name.as_bytes();
        out.push(0); // XSETTINGS_TYPE_INTEGER
        out.push(0); // pad
        out.extend_from_slice(&u16::try_from(nb.len()).unwrap_or(0).to_le_bytes());
        push_padded_bytes(out, nb);
        out.extend_from_slice(&1u32.to_le_bytes()); // last-change-serial
        out.extend_from_slice(&value.to_le_bytes());
    };
    let push_str = |out: &mut Vec<u8>, name: &str, value: &str| {
        let nb = name.as_bytes();
        let vb = value.as_bytes();
        out.push(1); // XSETTINGS_TYPE_STRING
        out.push(0); // pad
        out.extend_from_slice(&u16::try_from(nb.len()).unwrap_or(0).to_le_bytes());
        push_padded_bytes(out, nb);
        out.extend_from_slice(&1u32.to_le_bytes()); // last-change-serial
        out.extend_from_slice(&u32::try_from(vb.len()).unwrap_or(0).to_le_bytes());
        push_padded_bytes(out, vb);
    };

    let mut out = Vec::with_capacity(192);
    out.push(0); // LSBFirst (little-endian)
    out.extend_from_slice(&[0u8; 3]); // pad
    out.extend_from_slice(&1u32.to_le_bytes()); // serial (> -1)
    out.extend_from_slice(&5i32.to_le_bytes()); // nsettings
    push_int(&mut out, "Xft/Antialias", aa_val);
    push_str(&mut out, "Xft/RGBA", rgba_str);
    push_int(&mut out, "Xft/Hinting", hint_val);
    push_str(&mut out, "Xft/HintStyle", hint_style);
    push_int(&mut out, "Xft/DPI", 98_304); // 96 * 1024
    out
}
