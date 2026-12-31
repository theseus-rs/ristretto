//! Pure-Rust software framebuffer compositor and virtual [`DisplayBackend`].
//!
//! Serves three roles:
//! 1. Deterministic headless-virtual display backend for automated pixel & input tests.
//! 2. Shared backing framebuffer, window table, event queue, and `Robot` compositor for
//!    [`crate::HostBridgeDisplayBackend`] (WASI browser canvas).
//! 3. Shared thread-safe framebuffer & event queue underlying [`crate::NativeDisplayBackend`]
//!    (`winit` + `wgpu`).

use crate::keycodes;
use ahash::AHashMap;
use parking_lot::{Condvar, Mutex, RwLock};
use portable_atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use ristretto_types::{
    AudioBridge, ClipboardData, CursorKind, DEFAULT_SYSTEM_COLORS, DesktopAction, DisplayBackend,
    DisplayEvent, FileDialogRequest, JsBridge, Modifiers, MouseButton, Rect, Result, ScreenInfo,
    SelectedFile, TrayIconConfig, WindowConfig, WindowGeometry, WindowId, WindowKind, WindowState,
};
use std::any::Any;
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// Default background color used for newly created opaque window surfaces (`#EEEEEE`).
const DEFAULT_OPAQUE_BG: u32 = 0xFF_EE_EE_EE;

/// Callback invoked when Java requests a file chooser dialog on a virtual/embedded backend.
pub type FileDialogHandler =
    Arc<dyn Fn(FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> + Send + Sync>;

/// Callback invoked when Java triggers a [`DesktopAction`].
pub type DesktopActionHandler = Arc<dyn Fn(DesktopAction) -> Result<bool> + Send + Sync>;

/// Callback invoked when Java saves bytes via a host download handler.
pub type SaveFileHandler = Arc<dyn Fn(&str, &[u8]) -> Result<bool> + Send + Sync>;

/// Callback invoked whenever [`DisplayBackend::flush`] is called.
pub type FlushCallback = Arc<dyn Fn(Option<WindowId>) + Send + Sync>;

/// Metadata snapshot of a managed window (used by native sync & WASI scene synchronization).
#[expect(
    clippy::struct_excessive_bools,
    reason = "snapshot mirrors independent AWT/OS boolean window attributes"
)]
#[derive(Clone, Debug, PartialEq)]
pub struct WindowMetaSnapshot {
    /// Window identifier.
    pub id: WindowId,
    /// Title text.
    pub title: String,
    /// X position.
    pub x: i32,
    /// Y position.
    pub y: i32,
    /// Client width in pixels.
    pub width: u32,
    /// Client height in pixels.
    pub height: u32,
    /// Visibility flag.
    pub visible: bool,
    /// Native decoration flag.
    pub decorated: bool,
    /// Resizable flag.
    pub resizable: bool,
    /// Always-on-top flag.
    pub always_on_top: bool,
    /// Modal flag.
    pub modal: bool,
    /// Transparent surface flag.
    pub transparent: bool,
    /// Current focus state.
    pub focused: bool,
    /// Extended window state.
    pub state: WindowState,
    /// Active cursor.
    pub cursor: CursorKind,
    /// Opacity (`0.0..=1.0`).
    pub opacity: f32,
    /// Window kind.
    pub kind: WindowKind,
    /// Parent window, if any.
    pub parent: Option<WindowId>,
    /// Stacking index (`0` = bottom).
    pub z_index: usize,
}

/// Dirty RGBA8 pixel patch extracted from a window for GPU upload or browser canvas transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowFrameUpdate {
    /// Target window.
    pub window: WindowId,
    /// Full current window width.
    pub window_width: u32,
    /// Full current window height.
    pub window_height: u32,
    /// Dirty rectangle in window client coordinates.
    pub dirty_rect: Rect,
    /// Tightly packed RGBA8 bytes (`dirty_rect.width * dirty_rect.height * 4`).
    pub rgba: Vec<u8>,
    /// Monotonic surface generation counter.
    pub generation: u64,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "window state tracks independent AWT/OS boolean window flags"
)]
#[derive(Debug)]
struct VirtualWindow {
    id: WindowId,
    title: String,
    geometry: WindowGeometry,
    visible: bool,
    decorated: bool,
    resizable: bool,
    always_on_top: bool,
    modal: bool,
    transparent: bool,
    state: WindowState,
    cursor: CursorKind,
    opacity: f32,
    kind: WindowKind,
    parent: Option<WindowId>,
    min_size: Option<(u32, u32)>,
    max_size: Option<(u32, u32)>,
    icon_rgba: Option<(u32, u32, Vec<u8>)>,
    /// Row-major `0xAARRGGBB` pixel buffer (`geometry.width * geometry.height`).
    pixels: Vec<u32>,
    dirty: Option<Rect>,
    generation: u64,
}

impl VirtualWindow {
    fn new(id: WindowId, config: WindowConfig, scale_factor: f64) -> Self {
        let width = config.width.max(1);
        let height = config.height.max(1);
        let fill = if config.transparent {
            0x00_00_00_00
        } else {
            DEFAULT_OPAQUE_BG
        };
        Self {
            id,
            title: config.title,
            geometry: WindowGeometry {
                x: config.x,
                y: config.y,
                width,
                height,
                inset_top: 0,
                inset_left: 0,
                inset_bottom: 0,
                inset_right: 0,
                scale_factor,
            },
            visible: config.visible,
            decorated: config.decorated,
            resizable: config.resizable,
            always_on_top: config.always_on_top,
            modal: config.modal,
            transparent: config.transparent,
            state: WindowState::Normal,
            cursor: CursorKind::Default,
            opacity: 1.0,
            kind: config.kind,
            parent: config.parent,
            min_size: None,
            max_size: None,
            icon_rgba: None,
            pixels: vec![fill; (width as usize).saturating_mul(height as usize)],
            dirty: Some(Rect::new(0, 0, width, height)),
            generation: 1,
        }
    }

    fn resize(&mut self, new_width: u32, new_height: u32) {
        let new_width = new_width.max(1);
        let new_height = new_height.max(1);
        if self.geometry.width == new_width && self.geometry.height == new_height {
            return;
        }
        let fill = if self.transparent {
            0x00_00_00_00
        } else {
            DEFAULT_OPAQUE_BG
        };
        let old_w = self.geometry.width as usize;
        let old_h = self.geometry.height as usize;
        let nw = new_width as usize;
        let nh = new_height as usize;
        let mut next = vec![fill; nw.saturating_mul(nh)];
        let copy_w = old_w.min(nw);
        let copy_h = old_h.min(nh);
        for row in 0..copy_h {
            let src_off = row * old_w;
            let dst_off = row * nw;
            if let (Some(src_row), Some(dst_row)) = (
                self.pixels.get(src_off..src_off + copy_w),
                next.get_mut(dst_off..dst_off + copy_w),
            ) {
                dst_row.copy_from_slice(src_row);
            }
        }
        self.pixels = next;
        self.geometry.width = new_width;
        self.geometry.height = new_height;
        self.mark_dirty(None);
    }

    fn mark_dirty(&mut self, rect: Option<Rect>) {
        let full = Rect::new(0, 0, self.geometry.width, self.geometry.height);
        let clamped = match rect {
            None => full,
            Some(r) => clamp_rect(r, self.geometry.width, self.geometry.height),
        };
        if !clamped.is_empty() {
            self.dirty = Some(self.dirty.map_or(clamped, |prev| prev.union(clamped)));
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn take_dirty_rgba(&mut self) -> Option<WindowFrameUpdate> {
        const CHUNK_PIXELS: usize = 1024;
        let dirty_rect = self.dirty.take()?;
        let clamped = clamp_rect(dirty_rect, self.geometry.width, self.geometry.height);
        if clamped.is_empty() {
            return None;
        }
        let stride = self.geometry.width as usize;
        let origin_x = usize::try_from(clamped.x.max(0)).unwrap_or(0);
        let origin_y = usize::try_from(clamped.y.max(0)).unwrap_or(0);
        let patch_width = clamped.width as usize;
        let patch_height = clamped.height as usize;
        let byte_len = patch_width.saturating_mul(patch_height).saturating_mul(4);
        let mut rgba = Vec::with_capacity(byte_len);
        let transparent = self.transparent;
        // Pack pixels through an L1-resident staging chunk so we skip a full-frame zero-fill
        // of `rgba` (e.g. ~1 MiB per 640x400 frame) while keeping the inner swizzle 8-wide
        // SIMD-vectorizable (`wasm32+simd128` / `x86_64` SSE2/AVX2).
        let mut scratch = [[0u8; 4]; CHUNK_PIXELS];
        let pack_slice =
            |pixel_slice: &[u32], rgba: &mut Vec<u8>, scratch: &mut [[u8; 4]; CHUNK_PIXELS]| {
                for src_chunk in pixel_slice.chunks(CHUNK_PIXELS) {
                    let Some(dst_slice) = scratch.get_mut(..src_chunk.len()) else {
                        continue;
                    };
                    let (src_8, src_rem) = src_chunk.as_chunks::<8>();
                    let (dst_8, dst_rem) = dst_slice.as_chunks_mut::<8>();
                    if transparent {
                        for (sc, dc) in src_8.iter().zip(dst_8.iter_mut()) {
                            for (&argb, dst) in sc.iter().zip(dc.iter_mut()) {
                                let rgba_word = (argb & 0xFF00_FF00)
                                    | ((argb & 0x00FF_0000) >> 16)
                                    | ((argb & 0x0000_00FF) << 16);
                                *dst = rgba_word.to_le_bytes();
                            }
                        }
                        for (&argb, dst) in src_rem.iter().zip(dst_rem.iter_mut()) {
                            let rgba_word = (argb & 0xFF00_FF00)
                                | ((argb & 0x00FF_0000) >> 16)
                                | ((argb & 0x0000_00FF) << 16);
                            *dst = rgba_word.to_le_bytes();
                        }
                    } else {
                        for (sc, dc) in src_8.iter().zip(dst_8.iter_mut()) {
                            for (&argb, dst) in sc.iter().zip(dc.iter_mut()) {
                                let rgba_word = (argb & 0x0000_FF00)
                                    | ((argb & 0x00FF_0000) >> 16)
                                    | ((argb & 0x0000_00FF) << 16)
                                    | 0xFF00_0000;
                                *dst = rgba_word.to_le_bytes();
                            }
                        }
                        for (&argb, dst) in src_rem.iter().zip(dst_rem.iter_mut()) {
                            let rgba_word = (argb & 0x0000_FF00)
                                | ((argb & 0x00FF_0000) >> 16)
                                | ((argb & 0x0000_00FF) << 16)
                                | 0xFF00_0000;
                            *dst = rgba_word.to_le_bytes();
                        }
                    }
                    rgba.extend_from_slice(dst_slice.as_flattened());
                }
            };
        if origin_x == 0
            && patch_width == stride
            && let Some(full_slice) = self
                .pixels
                .get(origin_y * stride..origin_y * stride + patch_height * stride)
        {
            pack_slice(full_slice, &mut rgba, &mut scratch);
        } else {
            for row in origin_y..(origin_y + patch_height) {
                let row_start = row * stride + origin_x;
                let row_end = (row_start + patch_width).min(self.pixels.len());
                let Some(pixel_row) = self.pixels.get(row_start..row_end) else {
                    rgba.resize(rgba.len() + patch_width * 4, 0);
                    continue;
                };
                pack_slice(pixel_row, &mut rgba, &mut scratch);
                if pixel_row.len() < patch_width {
                    rgba.resize(rgba.len() + (patch_width - pixel_row.len()) * 4, 0);
                }
            }
        }
        Some(WindowFrameUpdate {
            window: self.id,
            window_width: self.geometry.width,
            window_height: self.geometry.height,
            dirty_rect: clamped,
            rgba,
            generation: self.generation,
        })
    }
}

#[derive(Debug)]
struct TrayEntry {
    config: TrayIconConfig,
    last_notification: Option<(String, String)>,
}

/// Pure-Rust virtual software-composited [`DisplayBackend`].
pub struct VirtualDisplayBackend {
    screens: RwLock<Vec<ScreenInfo>>,
    windows: RwLock<AHashMap<WindowId, VirtualWindow>>,
    z_order: RwLock<Vec<WindowId>>,
    focused: RwLock<Option<WindowId>>,
    next_window_id: AtomicU64,
    next_tray_id: AtomicU64,
    events: Mutex<VecDeque<DisplayEvent>>,
    events_cv: Condvar,
    events_notify: Arc<tokio::sync::Notify>,
    pointer_x: AtomicI32,
    pointer_y: AtomicI32,
    modifiers: AtomicU32,
    clipboard: RwLock<Option<ClipboardData>>,
    trays: RwLock<AHashMap<u64, TrayEntry>>,
    taskbar_badge: RwLock<Option<String>>,
    taskbar_progress: RwLock<Option<i32>>,
    system_colors: RwLock<[u32; 26]>,
    beep_count: AtomicU64,
    file_dialog_handler: RwLock<Option<FileDialogHandler>>,
    desktop_action_handler: RwLock<Option<DesktopActionHandler>>,
    save_file_handler: RwLock<Option<SaveFileHandler>>,
    js_bridge: RwLock<Option<Arc<dyn JsBridge>>>,
    audio_bridge: RwLock<Option<Arc<dyn AudioBridge>>>,
    flush_callback: RwLock<Option<FlushCallback>>,
}

impl fmt::Debug for VirtualDisplayBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualDisplayBackend")
            .field("screens", &self.screens.read().len())
            .field("windows", &self.windows.read().len())
            .field("focused", &*self.focused.read())
            .finish_non_exhaustive()
    }
}

impl Default for VirtualDisplayBackend {
    fn default() -> Self {
        Self::new(1280, 800)
    }
}

impl VirtualDisplayBackend {
    /// Creates a new virtual display backend with a single primary screen of `width x height`.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_screens(vec![ScreenInfo {
            width: width.max(1),
            height: height.max(1),
            ..ScreenInfo::default()
        }])
    }

    /// Creates a new virtual display backend with explicit monitor geometry.
    #[must_use]
    pub fn with_screens(screens: Vec<ScreenInfo>) -> Self {
        let screens = if screens.is_empty() {
            vec![ScreenInfo::default()]
        } else {
            screens
        };
        Self {
            screens: RwLock::new(screens),
            windows: RwLock::new(AHashMap::new()),
            z_order: RwLock::new(Vec::new()),
            focused: RwLock::new(None),
            // Start at 100 so synthetic handles never collide with small sentinel constants.
            next_window_id: AtomicU64::new(100),
            next_tray_id: AtomicU64::new(1),
            events: Mutex::new(VecDeque::new()),
            events_cv: Condvar::new(),
            events_notify: Arc::new(tokio::sync::Notify::new()),
            pointer_x: AtomicI32::new(0),
            pointer_y: AtomicI32::new(0),
            modifiers: AtomicU32::new(0),
            clipboard: RwLock::new(None),
            trays: RwLock::new(AHashMap::new()),
            taskbar_badge: RwLock::new(None),
            taskbar_progress: RwLock::new(None),
            system_colors: RwLock::new(DEFAULT_SYSTEM_COLORS),
            beep_count: AtomicU64::new(0),
            file_dialog_handler: RwLock::new(None),
            desktop_action_handler: RwLock::new(None),
            save_file_handler: RwLock::new(None),
            js_bridge: RwLock::new(None),
            audio_bridge: RwLock::new(None),
            flush_callback: RwLock::new(None),
        }
    }

    /// Replaces the monitor layout (e.g., when a browser viewport or host monitor resizes).
    pub fn set_screens(&self, screens: Vec<ScreenInfo>) {
        if !screens.is_empty() {
            *self.screens.write() = screens;
        }
    }

    /// Registers a custom file dialog handler.
    pub fn set_file_dialog_handler(&self, handler: FileDialogHandler) {
        *self.file_dialog_handler.write() = Some(handler);
    }

    /// Registers a custom desktop action handler.
    pub fn set_desktop_action_handler(&self, handler: DesktopActionHandler) {
        *self.desktop_action_handler.write() = Some(handler);
    }

    /// Registers a custom file save handler.
    pub fn set_save_file_handler(&self, handler: SaveFileHandler) {
        *self.save_file_handler.write() = Some(handler);
    }

    /// Attaches a `LiveConnect` [`JsBridge`].
    pub fn set_js_bridge(&self, bridge: Arc<dyn JsBridge>) {
        *self.js_bridge.write() = Some(bridge);
    }

    /// Attaches a host [`AudioBridge`].
    pub fn set_audio_bridge(&self, bridge: Arc<dyn AudioBridge>) {
        *self.audio_bridge.write() = Some(bridge);
    }

    /// Registers a callback fired whenever [`DisplayBackend::flush`] is invoked.
    pub fn set_flush_callback(&self, cb: FlushCallback) {
        *self.flush_callback.write() = Some(cb);
    }

    /// Updates the 26-entry AWT `SystemColor` palette.
    pub fn set_system_colors(&self, colors: [u32; 26]) {
        *self.system_colors.write() = colors;
    }

    /// Returns how many times [`DisplayBackend::beep`] has been triggered.
    #[must_use]
    pub fn beep_count(&self) -> u64 {
        self.beep_count.load(Ordering::Relaxed)
    }

    /// Updates window client size/scale directly from the host (without re-emitting a host move
    /// command) and posts a [`DisplayEvent::WindowResized`] + [`DisplayEvent::WindowExposed`].
    pub fn notify_host_resize(&self, window: WindowId, width: u32, height: u32, scale_factor: f64) {
        let mut windows = self.windows.write();
        if let Some(win) = windows.get_mut(&window) {
            win.geometry.scale_factor = scale_factor;
            win.resize(width, height);
            let w = win.geometry.width;
            let h = win.geometry.height;
            drop(windows);
            self.push_event(DisplayEvent::WindowResized {
                window,
                width: w,
                height: h,
                scale_factor,
            });
            self.push_event(DisplayEvent::WindowExposed {
                window,
                rect: Rect::new(0, 0, w, h),
            });
        }
    }

    /// Updates window decoration insets reported by the native host OS.
    pub fn set_window_insets(
        &self,
        window: WindowId,
        top: i32,
        left: i32,
        bottom: i32,
        right: i32,
    ) {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.geometry.inset_top = top;
            win.geometry.inset_left = left;
            win.geometry.inset_bottom = bottom;
            win.geometry.inset_right = right;
        }
    }

    /// Updates window outer position reported by the native host OS and queues a move event.
    pub fn notify_host_move(&self, window: WindowId, x: i32, y: i32) {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.geometry.x = x;
            win.geometry.y = y;
        }
        self.push_event(DisplayEvent::WindowMoved { window, x, y });
    }

    /// Returns a cloned copy of `window`'s ARGB framebuffer `(width, height, pixels)`.
    #[must_use]
    pub fn snapshot_window(&self, window: WindowId) -> Option<(u32, u32, Vec<u32>)> {
        let windows = self.windows.read();
        let win = windows.get(&window)?;
        Some((win.geometry.width, win.geometry.height, win.pixels.clone()))
    }

    /// Counts how many pixels in `window` differ from its initial background fill (useful for
    /// verifying that AWT/Swing components actually painted content in tests).
    #[must_use]
    pub fn window_painted_pixel_count(&self, window: WindowId) -> usize {
        let windows = self.windows.read();
        let Some(win) = windows.get(&window) else {
            return 0;
        };
        let bg = if win.transparent {
            0x00_00_00_00
        } else {
            DEFAULT_OPAQUE_BG
        };
        win.pixels.iter().filter(|&&p| p != bg).count()
    }

    /// Returns metadata for all open windows in bottom-to-top z-order.
    #[must_use]
    pub fn all_window_snapshots(&self) -> Vec<WindowMetaSnapshot> {
        let z = self.z_order.read();
        let windows = self.windows.read();
        let focused = *self.focused.read();
        z.iter()
            .enumerate()
            .filter_map(|(z_index, id)| {
                let w = windows.get(id)?;
                Some(WindowMetaSnapshot {
                    id: w.id,
                    title: w.title.clone(),
                    x: w.geometry.x,
                    y: w.geometry.y,
                    width: w.geometry.width,
                    height: w.geometry.height,
                    visible: w.visible,
                    decorated: w.decorated,
                    resizable: w.resizable,
                    always_on_top: w.always_on_top,
                    modal: w.modal,
                    transparent: w.transparent,
                    focused: focused == Some(w.id),
                    state: w.state,
                    cursor: w.cursor,
                    opacity: w.opacity,
                    kind: w.kind,
                    parent: w.parent,
                    z_index,
                })
            })
            .collect()
    }

    /// Returns `true` if `window` exists and is currently visible.
    #[must_use]
    pub fn is_window_visible(&self, window: WindowId) -> bool {
        self.windows.read().get(&window).is_some_and(|w| w.visible)
    }

    /// Invokes `f` with `window`'s pixel surface only when `window` exists and is currently
    /// visible, holding the window table read lock across the visibility check and callback.
    pub fn with_visible_surface(
        &self,
        window: WindowId,
        f: &mut dyn FnMut(&[u32], u32, u32),
    ) -> bool {
        let windows = self.windows.read();
        let Some(win) = windows.get(&window) else {
            return false;
        };
        if !win.visible {
            return false;
        }
        f(&win.pixels, win.geometry.width, win.geometry.height);
        true
    }

    /// Clears keyboard focus when `window` currently holds it and posts
    /// [`DisplayEvent::WindowFocused`] with `focused: false`.
    pub fn unfocus_window(&self, window: WindowId) {
        let cleared = {
            let mut focused = self.focused.write();
            if *focused == Some(window) {
                *focused = None;
                true
            } else {
                false
            }
        };
        if cleared {
            self.push_event(DisplayEvent::WindowFocused {
                window,
                focused: false,
            });
        }
    }

    /// Extracts dirty pixels for `window` into `out` in little-endian `[B, G, R, A]` order
    /// (matching `0xAARRGGBB` `u32` byte layout for fast GPU texture upload with a `.bgra`
    /// shader swizzle). Returns `(window_width, window_height, dirty_rect)` if any pixels were
    /// copied, or `None` if nothing changed and `force_full` is `false`.
    pub fn take_dirty_bgra_patch(
        &self,
        window: WindowId,
        force_full: bool,
        out: &mut Vec<u8>,
    ) -> Option<(u32, u32, Rect)> {
        let mut windows = self.windows.write();
        let win = windows.get_mut(&window)?;
        let fb_w = win.geometry.width.max(1);
        let fb_h = win.geometry.height.max(1);
        let dirty = if force_full {
            win.dirty = None;
            Rect::new(0, 0, fb_w, fb_h)
        } else {
            let rect = win.dirty.take()?;
            clamp_rect(rect, fb_w, fb_h)
        };
        if dirty.is_empty() {
            return None;
        }
        let stride = fb_w as usize;
        let ox = usize::try_from(dirty.x.max(0)).unwrap_or(0);
        let oy = usize::try_from(dirty.y.max(0)).unwrap_or(0);
        let pw = dirty.width as usize;
        let ph = dirty.height as usize;
        let byte_len = pw.saturating_mul(ph).saturating_mul(4);
        out.clear();
        out.reserve(byte_len);
        let force_opaque = !win.transparent;
        for row in oy..(oy + ph) {
            let start = row * stride + ox;
            let end = (start + pw).min(win.pixels.len());
            if let Some(slice) = win.pixels.get(start..end) {
                if force_opaque {
                    for &argb in slice {
                        out.extend_from_slice(&(argb | 0xFF00_0000).to_le_bytes());
                    }
                } else {
                    for &argb in slice {
                        out.extend_from_slice(&argb.to_le_bytes());
                    }
                }
            }
        }
        Some((fb_w, fb_h, dirty))
    }

    /// Returns `true` if any window currently has a dirty region waiting to be drained.
    #[must_use]
    pub fn has_dirty_frames(&self) -> bool {
        self.windows.read().values().any(|w| w.dirty.is_some())
    }

    /// Extracts dirty RGBA8 pixel updates for all windows that changed since the last call.
    pub fn take_dirty_frames(&self) -> Vec<WindowFrameUpdate> {
        let z = self.z_order.read().clone();
        let mut windows = self.windows.write();
        let mut updates = Vec::new();
        for id in z {
            if let Some(win) = windows.get_mut(&id)
                && let Some(update) = win.take_dirty_rgba()
            {
                updates.push(update);
            }
        }
        updates
    }

    /// Forces every visible window to be marked fully dirty (e.g., after reconnecting a client).
    pub fn invalidate_all(&self) {
        for win in self.windows.write().values_mut() {
            win.mark_dirty(None);
        }
    }

    /// Convenience helper for automated tests: injects move + press + release at `(x, y)`.
    pub fn inject_click(&self, window: WindowId, x: i32, y: i32, button: MouseButton) {
        let (sx, sy) = self.to_screen_coords(window, x, y);
        let now = monotonic_millis();
        self.pointer_x.store(sx, Ordering::Relaxed);
        self.pointer_y.store(sy, Ordering::Relaxed);
        self.push_event(DisplayEvent::MouseMoved {
            window,
            x,
            y,
            screen_x: sx,
            screen_y: sy,
            modifiers: Modifiers::empty(),
            timestamp_ms: now,
        });
        self.push_event(DisplayEvent::MousePressed {
            window,
            x,
            y,
            screen_x: sx,
            screen_y: sy,
            button,
            click_count: 1,
            modifiers: button.to_modifier_bit(),
            timestamp_ms: now + 1,
        });
        self.push_event(DisplayEvent::MouseReleased {
            window,
            x,
            y,
            screen_x: sx,
            screen_y: sy,
            button,
            click_count: 1,
            modifiers: Modifiers::empty(),
            timestamp_ms: now + 2,
        });
    }

    /// Convenience helper for automated tests: types a UTF-8 string into `window`.
    pub fn inject_type_text(&self, window: WindowId, text: &str) {
        let mut now = monotonic_millis();
        for ch in text.chars() {
            let vk_code = keycodes::char_to_vk(ch);
            let shifted = ch.is_ascii_uppercase();
            let mods = if shifted {
                Modifiers::SHIFT
            } else {
                Modifiers::empty()
            };
            let raw = keycodes::vk_to_x11_keycode(vk_code);
            self.push_event(DisplayEvent::KeyPressed {
                window,
                key_code: vk_code,
                key_location: keycodes::vk::LOCATION_STANDARD,
                key_char: Some(ch),
                raw_code: raw,
                modifiers: mods,
                timestamp_ms: now,
            });
            self.push_event(DisplayEvent::KeyTyped {
                window,
                ch,
                modifiers: mods,
                timestamp_ms: now + 1,
            });
            self.push_event(DisplayEvent::KeyReleased {
                window,
                key_code: vk_code,
                key_location: keycodes::vk::LOCATION_STANDARD,
                key_char: Some(ch),
                raw_code: raw,
                modifiers: mods,
                timestamp_ms: now + 2,
            });
            now += 3;
        }
    }

    fn to_screen_coords(&self, window: WindowId, x: i32, y: i32) -> (i32, i32) {
        self.geometry(window)
            .map_or((x, y), |g| (g.x + g.inset_left + x, g.y + g.inset_top + y))
    }
}

impl DisplayBackend for VirtualDisplayBackend {
    fn is_headful(&self) -> bool {
        true
    }

    fn screens(&self) -> Vec<ScreenInfo> {
        self.screens.read().clone()
    }

    fn create_window(&self, config: WindowConfig) -> Result<WindowId> {
        let id = WindowId(self.next_window_id.fetch_add(1, Ordering::Relaxed));
        let scale = self.screens.read().first().map_or(1.0, |s| s.scale_factor);
        let visible = config.visible;
        let is_popup = config.kind == WindowKind::Popup;
        let width = config.width.max(1);
        let height = config.height.max(1);
        let win = VirtualWindow::new(id, config, scale);
        self.windows.write().insert(id, win);
        self.z_order.write().push(id);
        if visible {
            if !is_popup {
                *self.focused.write() = Some(id);
                self.push_event(DisplayEvent::WindowFocused {
                    window: id,
                    focused: true,
                });
            }
            self.push_event(DisplayEvent::WindowExposed {
                window: id,
                rect: Rect::new(0, 0, width, height),
            });
        }
        Ok(id)
    }

    fn destroy_window(&self, window: WindowId) -> Result<()> {
        self.windows.write().remove(&window);
        self.z_order.write().retain(|&id| id != window);
        let mut focused = self.focused.write();
        if *focused == Some(window) {
            *focused = self.z_order.read().last().copied();
        }
        Ok(())
    }

    fn set_visible(&self, window: WindowId, visible: bool) -> Result<()> {
        let (changed_to_visible, is_popup, width, height) = {
            let mut windows = self.windows.write();
            let Some(win) = windows.get_mut(&window) else {
                return Ok(());
            };
            let was = win.visible;
            win.visible = visible;
            if visible {
                win.mark_dirty(None);
            }
            (
                !was && visible,
                win.kind == WindowKind::Popup,
                win.geometry.width,
                win.geometry.height,
            )
        };
        if changed_to_visible {
            {
                let mut z = self.z_order.write();
                z.retain(|&id| id != window);
                z.push(window);
            }
            if !is_popup {
                *self.focused.write() = Some(window);
                self.push_event(DisplayEvent::WindowFocused {
                    window,
                    focused: true,
                });
            }
            self.push_event(DisplayEvent::WindowExposed {
                window,
                rect: Rect::new(0, 0, width, height),
            });
        }
        Ok(())
    }

    fn set_bounds(&self, window: WindowId, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        let (moved, resized, scale, final_w, final_h) = {
            let mut windows = self.windows.write();
            let Some(win) = windows.get_mut(&window) else {
                return Ok(());
            };
            let moved = win.geometry.x != x || win.geometry.y != y;
            win.geometry.x = x;
            win.geometry.y = y;
            let resized =
                win.geometry.width != width.max(1) || win.geometry.height != height.max(1);
            if resized {
                win.resize(width, height);
            }
            (
                moved,
                resized,
                win.geometry.scale_factor,
                win.geometry.width,
                win.geometry.height,
            )
        };
        if moved {
            self.push_event(DisplayEvent::WindowMoved { window, x, y });
        }
        if resized {
            self.push_event(DisplayEvent::WindowResized {
                window,
                width: final_w,
                height: final_h,
                scale_factor: scale,
            });
            self.push_event(DisplayEvent::WindowExposed {
                window,
                rect: Rect::new(0, 0, final_w, final_h),
            });
        }
        Ok(())
    }

    fn geometry(&self, window: WindowId) -> Option<WindowGeometry> {
        self.windows.read().get(&window).map(|w| w.geometry)
    }

    fn set_title(&self, window: WindowId, title: &str) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.title = title.to_string();
        }
        Ok(())
    }

    fn set_resizable(&self, window: WindowId, resizable: bool) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.resizable = resizable;
        }
        Ok(())
    }

    fn set_decorated(&self, window: WindowId, decorated: bool) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.decorated = decorated;
        }
        Ok(())
    }

    fn set_always_on_top(&self, window: WindowId, always_on_top: bool) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.always_on_top = always_on_top;
        }
        Ok(())
    }

    fn set_state(&self, window: WindowId, state: WindowState) -> Result<()> {
        let changed = {
            let mut windows = self.windows.write();
            if let Some(win) = windows.get_mut(&window) {
                let changed = win.state != state;
                win.state = state;
                if matches!(state, WindowState::MaximizedBoth | WindowState::Fullscreen)
                    && let Some(screen) = self.screens.read().first().cloned()
                {
                    win.geometry.x = screen.x;
                    win.geometry.y = screen.y;
                    win.resize(screen.width, screen.height);
                }
                changed
            } else {
                false
            }
        };
        if changed {
            self.push_event(DisplayEvent::WindowStateChanged { window, state });
        }
        Ok(())
    }

    fn state(&self, window: WindowId) -> WindowState {
        self.windows
            .read()
            .get(&window)
            .map_or(WindowState::Normal, |w| w.state)
    }

    fn set_min_max_size(
        &self,
        window: WindowId,
        min: Option<(u32, u32)>,
        max: Option<(u32, u32)>,
    ) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.min_size = min;
            win.max_size = max;
        }
        Ok(())
    }

    fn set_icon(&self, window: WindowId, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.icon_rgba = Some((width, height, rgba.to_vec()));
        }
        Ok(())
    }

    fn set_cursor(&self, window: WindowId, cursor: CursorKind) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.cursor = cursor;
        }
        Ok(())
    }

    fn set_opacity(&self, window: WindowId, opacity: f32) -> Result<()> {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.opacity = opacity.clamp(0.0, 1.0);
            win.mark_dirty(None);
        }
        Ok(())
    }

    fn focus_window(&self, window: WindowId) -> Result<()> {
        let prev = {
            let mut focused = self.focused.write();
            let prev = *focused;
            *focused = Some(window);
            prev
        };
        if prev != Some(window) {
            if let Some(old) = prev {
                self.push_event(DisplayEvent::WindowFocused {
                    window: old,
                    focused: false,
                });
            }
            self.push_event(DisplayEvent::WindowFocused {
                window,
                focused: true,
            });
        }
        Ok(())
    }

    fn to_front(&self, window: WindowId) -> Result<()> {
        let mut z = self.z_order.write();
        if let Some(pos) = z.iter().position(|&id| id == window) {
            z.remove(pos);
            z.push(window);
        }
        Ok(())
    }

    fn to_back(&self, window: WindowId) -> Result<()> {
        let mut z = self.z_order.write();
        if let Some(pos) = z.iter().position(|&id| id == window) {
            z.remove(pos);
            z.insert(0, window);
        }
        Ok(())
    }

    fn focused_window(&self) -> Option<WindowId> {
        *self.focused.read()
    }

    fn window_list(&self) -> Vec<WindowId> {
        self.z_order.read().clone()
    }

    fn with_surface_mut(&self, window: WindowId, f: &mut dyn FnMut(&mut [u32], u32, u32)) -> bool {
        self.with_surface_mut_dirty(window, None, f)
    }

    fn with_surface_mut_dirty(
        &self,
        window: WindowId,
        dirty: Option<Rect>,
        f: &mut dyn FnMut(&mut [u32], u32, u32),
    ) -> bool {
        let mut windows = self.windows.write();
        let Some(win) = windows.get_mut(&window) else {
            return false;
        };
        let w = win.geometry.width;
        let h = win.geometry.height;
        f(&mut win.pixels, w, h);
        win.mark_dirty(dirty);
        true
    }

    fn with_surface(&self, window: WindowId, f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
        let windows = self.windows.read();
        let Some(win) = windows.get(&window) else {
            return false;
        };
        f(&win.pixels, win.geometry.width, win.geometry.height);
        true
    }

    fn mark_dirty(&self, window: WindowId, rect: Option<Rect>) {
        if let Some(win) = self.windows.write().get_mut(&window) {
            win.mark_dirty(rect);
        }
    }

    fn flush(&self, window: Option<WindowId>) {
        let callback = self.flush_callback.read().clone();
        if let Some(cb) = callback {
            cb(window);
        }
    }

    fn poll_event(&self) -> Option<DisplayEvent> {
        self.events.lock().pop_front()
    }

    fn wait_event(&self, timeout_ms: u64) -> Option<DisplayEvent> {
        let mut queue = self.events.lock();
        if let Some(ev) = queue.pop_front() {
            return Some(ev);
        }
        // A single-threaded WebAssembly host can deliver events only after we return.
        if timeout_ms == 0 || cfg!(all(target_family = "wasm", not(target_feature = "atomics"))) {
            return None;
        }
        let _ = self
            .events_cv
            .wait_for(&mut queue, Duration::from_millis(timeout_ms));
        queue.pop_front()
    }

    fn push_event(&self, event: DisplayEvent) {
        match &event {
            DisplayEvent::MouseMoved {
                screen_x,
                screen_y,
                modifiers,
                ..
            }
            | DisplayEvent::MouseEntered {
                screen_x,
                screen_y,
                modifiers,
                ..
            }
            | DisplayEvent::MouseExited {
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
            }
            | DisplayEvent::MouseWheel {
                screen_x,
                screen_y,
                modifiers,
                ..
            } => {
                self.pointer_x.store(*screen_x, Ordering::Relaxed);
                self.pointer_y.store(*screen_y, Ordering::Relaxed);
                self.modifiers.store(modifiers.bits(), Ordering::Relaxed);
            }
            DisplayEvent::KeyPressed { modifiers, .. }
            | DisplayEvent::KeyReleased { modifiers, .. }
            | DisplayEvent::KeyTyped { modifiers, .. } => {
                self.modifiers.store(modifiers.bits(), Ordering::Relaxed);
            }
            _ => {}
        }
        {
            let mut queue = self.events.lock();
            // Coalesce consecutive MouseMoved events for the same window & modifier state so
            // high-polling-rate pointers never build up an input backlog.
            if let DisplayEvent::MouseMoved {
                window: new_win,
                modifiers: new_mods,
                ..
            } = event
                && let Some(DisplayEvent::MouseMoved {
                    window: prev_win,
                    modifiers: prev_mods,
                    ..
                }) = queue.back()
                && *prev_win == new_win
                && *prev_mods == new_mods
                && let Some(last) = queue.back_mut()
            {
                *last = event;
            } else {
                queue.push_back(event);
            }
        }
        self.events_cv.notify_all();
        self.events_notify.notify_waiters();
    }

    fn wakeup(&self) {
        self.events.lock().push_back(DisplayEvent::Wakeup);
        self.events_cv.notify_all();
        self.events_notify.notify_waiters();
    }

    fn event_notify(&self) -> Option<Arc<tokio::sync::Notify>> {
        Some(self.events_notify.clone())
    }

    fn pointer_position(&self) -> (i32, i32) {
        (
            self.pointer_x.load(Ordering::Relaxed),
            self.pointer_y.load(Ordering::Relaxed),
        )
    }

    fn modifier_state(&self) -> Modifiers {
        Modifiers::from_bits_truncate(self.modifiers.load(Ordering::Relaxed))
    }

    fn set_pointer_position(&self, x: i32, y: i32) -> Result<()> {
        self.pointer_x.store(x, Ordering::Relaxed);
        self.pointer_y.store(y, Ordering::Relaxed);
        // Find topmost visible window under (x, y) and emit MouseMoved.
        let z = self.z_order.read().clone();
        let windows = self.windows.read();
        for id in z.into_iter().rev() {
            if let Some(win) = windows.get(&id)
                && win.visible
            {
                let rx = x - win.geometry.x - win.geometry.inset_left;
                let ry = y - win.geometry.y - win.geometry.inset_top;
                if rx >= 0
                    && ry >= 0
                    && rx < win.geometry.width.cast_signed()
                    && ry < win.geometry.height.cast_signed()
                {
                    let mods = self.modifier_state();
                    drop(windows);
                    self.push_event(DisplayEvent::MouseMoved {
                        window: id,
                        x: rx,
                        y: ry,
                        screen_x: x,
                        screen_y: y,
                        modifiers: mods,
                        timestamp_ms: monotonic_millis(),
                    });
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn capture_screen(&self, rect: Rect) -> Result<Vec<u32>> {
        let rw = rect.width as usize;
        let rh = rect.height as usize;
        let bg = self
            .system_colors
            .read()
            .first()
            .copied()
            .unwrap_or(DEFAULT_OPAQUE_BG);
        let mut out = vec![bg; rw.saturating_mul(rh)];
        if rect.is_empty() {
            return Ok(out);
        }
        let z = self.z_order.read().clone();
        let windows = self.windows.read();
        for id in z {
            let Some(win) = windows.get(&id) else {
                continue;
            };
            if !win.visible || win.state == WindowState::Iconified {
                continue;
            }
            let wx = win.geometry.x + win.geometry.inset_left;
            let wy = win.geometry.y + win.geometry.inset_top;
            let ww = win.geometry.width as usize;
            let wh = win.geometry.height as usize;
            let x0 = rect.x.max(wx);
            let y0 = rect.y.max(wy);
            let x1 = (rect.x + rect.width.cast_signed()).min(wx + win.geometry.width.cast_signed());
            let y1 =
                (rect.y + rect.height.cast_signed()).min(wy + win.geometry.height.cast_signed());
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            for sy in y0..y1 {
                let dst_y = usize::try_from(sy - rect.y).unwrap_or(0);
                let src_y = usize::try_from(sy - wy).unwrap_or(0);
                if src_y >= wh || dst_y >= rh {
                    continue;
                }
                for sx in x0..x1 {
                    let dst_x = usize::try_from(sx - rect.x).unwrap_or(0);
                    let src_x = usize::try_from(sx - wx).unwrap_or(0);
                    if src_x >= ww || dst_x >= rw {
                        continue;
                    }
                    let Some(&source_pixel) = win.pixels.get(src_y * ww + src_x) else {
                        continue;
                    };
                    let Some(dst_pixel) = out.get_mut(dst_y * rw + dst_x) else {
                        continue;
                    };
                    *dst_pixel = if win.transparent || win.opacity < 0.999 {
                        blend_argb(*dst_pixel, source_pixel, win.opacity)
                    } else {
                        source_pixel | 0xFF00_0000
                    };
                }
            }
        }
        Ok(out)
    }

    fn beep(&self) {
        self.beep_count.fetch_add(1, Ordering::Relaxed);
    }

    fn clipboard_get(&self) -> Option<ClipboardData> {
        self.clipboard.read().clone()
    }

    fn clipboard_set(&self, data: ClipboardData) -> Result<()> {
        *self.clipboard.write() = Some(data);
        Ok(())
    }

    fn show_file_dialog(&self, request: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> {
        let handler = self.file_dialog_handler.read().clone();
        if let Some(handler) = handler {
            return handler(request);
        }
        Ok(None)
    }

    fn save_file_bytes(&self, filename: &str, bytes: &[u8]) -> Result<bool> {
        let handler = self.save_file_handler.read().clone();
        if let Some(handler) = handler {
            return handler(filename, bytes);
        }
        Ok(false)
    }

    fn desktop_action(&self, action: DesktopAction) -> Result<bool> {
        let handler = self.desktop_action_handler.read().clone();
        if let Some(handler) = handler {
            return handler(action);
        }
        Ok(false)
    }

    fn tray_add(&self, mut config: TrayIconConfig) -> Result<u64> {
        let id = self.next_tray_id.fetch_add(1, Ordering::Relaxed);
        config.id = id;
        self.trays.write().insert(
            id,
            TrayEntry {
                config,
                last_notification: None,
            },
        );
        Ok(id)
    }

    fn tray_update(&self, config: TrayIconConfig) -> Result<()> {
        if let Some(entry) = self.trays.write().get_mut(&config.id) {
            entry.config = config;
        }
        Ok(())
    }

    fn tray_remove(&self, id: u64) -> Result<()> {
        self.trays.write().remove(&id);
        Ok(())
    }

    fn tray_notify(&self, id: u64, caption: &str, text: &str) -> Result<()> {
        if let Some(entry) = self.trays.write().get_mut(&id) {
            entry.last_notification = Some((caption.to_string(), text.to_string()));
        }
        Ok(())
    }

    fn taskbar_set_badge(&self, badge: Option<&str>) -> Result<()> {
        *self.taskbar_badge.write() = badge.map(str::to_string);
        Ok(())
    }

    fn taskbar_set_progress(&self, value: Option<i32>) -> Result<()> {
        *self.taskbar_progress.write() = value;
        Ok(())
    }

    fn system_colors(&self) -> [u32; 26] {
        *self.system_colors.read()
    }

    fn js_bridge(&self) -> Option<Arc<dyn JsBridge>> {
        self.js_bridge.read().clone()
    }

    fn audio_bridge(&self) -> Option<Arc<dyn AudioBridge>> {
        self.audio_bridge.read().clone()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn clamp_rect(rect: Rect, max_w: u32, max_h: u32) -> Rect {
    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = (i64::from(rect.x) + i64::from(rect.width)).min(i64::from(max_w));
    let y1 = (i64::from(rect.y) + i64::from(rect.height)).min(i64::from(max_h));
    if x1 <= i64::from(x0) || y1 <= i64::from(y0) {
        return Rect::default();
    }
    Rect::new(
        x0,
        y0,
        u32::try_from(x1 - i64::from(x0)).unwrap_or(0),
        u32::try_from(y1 - i64::from(y0)).unwrap_or(0),
    )
}

fn blend_argb(dst: u32, src: u32, opacity: f32) -> u32 {
    let sa = (f32::from(((src >> 24) & 0xFF) as u8) * opacity.clamp(0.0, 1.0)) / 255.0;
    let inv = 1.0 - sa;
    let sr = f32::from(((src >> 16) & 0xFF) as u8);
    let sg = f32::from(((src >> 8) & 0xFF) as u8);
    let sb = f32::from((src & 0xFF) as u8);
    let dr = f32::from(((dst >> 16) & 0xFF) as u8);
    let dg = f32::from(((dst >> 8) & 0xFF) as u8);
    let db = f32::from((dst & 0xFF) as u8);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let r = dr.mul_add(inv, sr * sa).round().clamp(0.0, 255.0) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let g = dg.mul_add(inv, sg * sa).round().clamp(0.0, 255.0) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let b = db.mul_add(inv, sb * sa).round().clamp(0.0, 255.0) as u32;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

pub(crate) fn monotonic_millis() -> i64 {
    #[cfg(not(target_family = "wasm"))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis()),
        )
        .unwrap_or(0)
    }
    #[cfg(target_family = "wasm")]
    {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        COUNTER.fetch_add(1, Ordering::Relaxed).cast_signed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_virtual_window_lifecycle_and_compositor() -> Result<()> {
        let backend = VirtualDisplayBackend::new(800, 600);
        let id = backend.create_window(WindowConfig {
            title: "Test Frame".to_string(),
            x: 10,
            y: 20,
            width: 100,
            height: 80,
            visible: true,
            ..WindowConfig::default()
        })?;
        assert!(backend.is_headful());
        assert_eq!(backend.window_list(), vec![id]);
        assert_eq!(backend.focused_window(), Some(id));

        // Paint a solid red rectangle into the window surface.
        assert!(backend.with_surface_mut(id, &mut |pixels, w, _h| {
            for y in 0..10usize {
                for x in 0..10usize {
                    if let Some(pixel) = pixels.get_mut(y * (w as usize) + x) {
                        *pixel = 0xFF_FF_00_00;
                    }
                }
            }
        }));
        assert_eq!(backend.window_painted_pixel_count(id), 100);

        let screen = backend.capture_screen(Rect::new(10, 20, 20, 20))?;
        assert_eq!(screen.first().copied(), Some(0xFF_FF_00_00));
        assert_eq!(screen.get(15).copied(), Some(DEFAULT_OPAQUE_BG));

        let frames = backend.take_dirty_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames.first().and_then(|frame| frame.rgba.get(0..4)),
            Some([0xFF, 0x00, 0x00, 0xFF].as_slice())
        );

        backend.inject_click(id, 5, 5, MouseButton::Left);
        let mut saw_press = false;
        while let Some(ev) = backend.poll_event() {
            if matches!(ev, DisplayEvent::MousePressed { x: 5, y: 5, .. }) {
                saw_press = true;
            }
        }
        assert!(saw_press);

        backend.destroy_window(id)?;
        assert_eq!(backend.window_list(), Vec::new());
        Ok(())
    }

    #[test]
    fn test_take_dirty_rgba_contiguous_subrect_and_transparency() -> Result<()> {
        let backend = VirtualDisplayBackend::new(800, 600);
        // 1. Opaque window > 1024 pixels (40x30 = 1200 px) exercises multi-chunk + tail swizzle.
        let opaque_id = backend.create_window(WindowConfig {
            title: "Opaque".to_string(),
            x: 0,
            y: 0,
            width: 40,
            height: 30,
            visible: true,
            transparent: false,
            ..WindowConfig::default()
        })?;
        assert!(backend.with_surface_mut(opaque_id, &mut |pixels, _w, _h| {
            for (idx, px) in pixels.iter_mut().enumerate() {
                let r = u32::try_from(idx % 251).unwrap_or(0);
                let g = u32::try_from((idx * 3) % 251).unwrap_or(0);
                let b = u32::try_from((idx * 7) % 251).unwrap_or(0);
                // Deliberately leave high alpha byte = 0x12; opaque path must force 0xFF.
                *px = 0x1200_0000 | (r << 16) | (g << 8) | b;
            }
        }));
        let frames = backend.take_dirty_frames();
        assert_eq!(frames.len(), 1);
        if let Some(full) = frames.first() {
            assert_eq!(full.dirty_rect, Rect::new(0, 0, 40, 30));
            assert_eq!(full.rgba.len(), 40 * 30 * 4);
            for idx in [0usize, 7, 8, 1023, 1024, 1199] {
                let r = u8::try_from(idx % 251).unwrap_or(0);
                let g = u8::try_from((idx * 3) % 251).unwrap_or(0);
                let b = u8::try_from((idx * 7) % 251).unwrap_or(0);
                assert_eq!(
                    full.rgba.get(idx * 4..idx * 4 + 4),
                    Some([r, g, b, 0xFF].as_slice())
                );
            }
        }

        // 2. Clipped sub-rect update exercises row-by-row stride path.
        assert!(backend.with_surface_mut_dirty(
            opaque_id,
            Some(Rect::new(5, 4, 11, 6)),
            &mut |pixels, w, _h| {
                for y in 4..10usize {
                    for x in 5..16usize {
                        if let Some(px) = pixels.get_mut(y * (w as usize) + x) {
                            *px = 0x00_11_22_33;
                        }
                    }
                }
            }
        ));
        let sub_frames = backend.take_dirty_frames();
        assert_eq!(sub_frames.len(), 1);
        if let Some(sub) = sub_frames.first() {
            assert_eq!(sub.dirty_rect, Rect::new(5, 4, 11, 6));
            assert_eq!(sub.rgba.len(), 11 * 6 * 4);
            assert_eq!(
                sub.rgba.get(0..4),
                Some([0x11, 0x22, 0x33, 0xFF].as_slice())
            );
            assert_eq!(
                sub.rgba.get((11 * 6 - 1) * 4..),
                Some([0x11, 0x22, 0x33, 0xFF].as_slice())
            );
        }

        // 3. Transparent window preserves alpha byte verbatim across contiguous chunks.
        let alpha_id = backend.create_window(WindowConfig {
            title: "Transparent".to_string(),
            x: 0,
            y: 0,
            width: 35,
            height: 31,
            visible: true,
            transparent: true,
            ..WindowConfig::default()
        })?;
        assert!(backend.with_surface_mut(alpha_id, &mut |pixels, _w, _h| {
            pixels.fill(0x80_AA_BB_CC);
        }));
        let alpha_frames = backend.take_dirty_frames();
        assert_eq!(alpha_frames.len(), 1);
        if let Some(alpha) = alpha_frames.first() {
            assert_eq!(alpha.rgba.len(), 35 * 31 * 4);
            assert_eq!(
                alpha.rgba.get(0..4),
                Some([0xAA, 0xBB, 0xCC, 0x80].as_slice())
            );
            assert_eq!(
                alpha.rgba.get((35 * 31 - 1) * 4..),
                Some([0xAA, 0xBB, 0xCC, 0x80].as_slice())
            );
        }

        Ok(())
    }

    #[test]
    fn test_take_dirty_rgba_zero_fills_truncated_buffer() {
        // Truncated backing buffer zero-fills missing rows instead of returning a short buffer.
        let mut win = VirtualWindow::new(
            WindowId(99),
            WindowConfig {
                title: "Truncated".to_string(),
                x: 0,
                y: 0,
                width: 4,
                height: 4,
                visible: true,
                ..WindowConfig::default()
            },
            1.0,
        );
        win.pixels.truncate(4);
        win.dirty = Some(Rect::new(0, 0, 4, 4));
        let update = win.take_dirty_rgba().expect("dirty frame");
        assert_eq!(update.rgba.len(), 4 * 4 * 4);
    }

    #[test]
    fn test_virtual_backend_screens_and_window_attributes() -> Result<()> {
        // Empty screens falls back to default screen; Debug and Default impls work.
        let empty = VirtualDisplayBackend::with_screens(Vec::new());
        assert_eq!(empty.screens().len(), 1);
        assert!(format!("{empty:?}").contains("VirtualDisplayBackend"));
        let default_backend = VirtualDisplayBackend::default();
        assert_eq!(default_backend.screens().len(), 1);

        let backend = VirtualDisplayBackend::new(640, 480);
        // set_screens ignores empty and applies non-empty.
        backend.set_screens(Vec::new());
        assert_eq!(backend.screens().first().map(|s| s.width), Some(640));
        backend.set_screens(vec![ScreenInfo {
            width: 1024,
            height: 768,
            scale_factor: 2.0,
            ..ScreenInfo::default()
        }]);
        assert_eq!(backend.screens().first().map(|s| s.width), Some(1024));

        // Create invisible window, transparent window, and popup window.
        let hidden = backend.create_window(WindowConfig {
            title: "Hidden".to_string(),
            x: 10,
            y: 10,
            width: 20,
            height: 20,
            visible: false,
            transparent: true,
            ..WindowConfig::default()
        })?;
        assert!(!backend.is_window_visible(hidden));
        assert!(!backend.is_window_visible(WindowId(9999)));
        assert_eq!(backend.window_painted_pixel_count(WindowId(9999)), 0);
        assert_eq!(backend.window_painted_pixel_count(hidden), 0);

        let popup = backend.create_window(WindowConfig {
            title: "Popup".to_string(),
            x: 5,
            y: 5,
            width: 12,
            height: 12,
            visible: true,
            kind: WindowKind::Popup,
            ..WindowConfig::default()
        })?;
        // Popups do not steal focus.
        assert_eq!(backend.focused_window(), None);

        // Make hidden window visible -> raises and focuses it.
        backend.set_visible(hidden, true)?;
        assert!(backend.is_window_visible(hidden));
        assert_eq!(backend.focused_window(), Some(hidden));
        backend.set_visible(hidden, true)?;
        backend.set_visible(WindowId(9999), true)?;
        backend.set_visible(popup, false)?;
        backend.set_visible(popup, true)?;

        // Bounds: no-op same bounds, move only, resize only (transparent), nonexistent window.
        backend.set_bounds(hidden, 10, 10, 20, 20)?;
        backend.set_bounds(hidden, 15, 25, 20, 20)?;
        backend.set_bounds(hidden, 15, 25, 30, 15)?;
        backend.set_bounds(WindowId(9999), 0, 0, 10, 10)?;

        // Host notifications & insets.
        backend.set_window_insets(hidden, 20, 4, 4, 4);
        backend.set_window_insets(WindowId(9999), 1, 1, 1, 1);
        backend.notify_host_move(hidden, 30, 40);
        backend.notify_host_move(WindowId(9999), 1, 2);
        backend.notify_host_resize(hidden, 30, 15, 1.5);
        backend.notify_host_resize(hidden, 24, 18, 1.5);
        backend.notify_host_resize(WindowId(9999), 10, 10, 1.0);

        let snap = backend.snapshot_window(hidden).expect("snapshot");
        assert_eq!((snap.0, snap.1), (24, 18));
        assert!(backend.snapshot_window(WindowId(9999)).is_none());

        for id in [hidden, WindowId(9999)] {
            backend.set_title(id, "Title")?;
            backend.set_resizable(id, false)?;
            backend.set_decorated(id, false)?;
            backend.set_always_on_top(id, true)?;
            backend.set_min_max_size(id, Some((5, 5)), Some((500, 500)))?;
            backend.set_icon(id, 1, 1, &[255, 255, 255, 255])?;
            backend.set_cursor(id, CursorKind::Crosshair)?;
            backend.set_opacity(id, 0.5)?;
        }
        Ok(())
    }

    #[test]
    fn test_virtual_backend_states_focus_z_order_and_patches() -> Result<()> {
        let backend = VirtualDisplayBackend::new(640, 480);
        let hidden = backend.create_window(WindowConfig {
            width: 24,
            height: 18,
            visible: true,
            transparent: true,
            ..WindowConfig::default()
        })?;
        let popup = backend.create_window(WindowConfig {
            width: 12,
            height: 12,
            visible: true,
            kind: WindowKind::Popup,
            ..WindowConfig::default()
        })?;

        // States: Fullscreen, Iconified, Normal, same-state no-op, missing window.
        assert_eq!(backend.state(WindowId(9999)), WindowState::Normal);
        backend.set_state(WindowId(9999), WindowState::Iconified)?;
        backend.set_state(hidden, WindowState::Iconified)?;
        assert_eq!(backend.state(hidden), WindowState::Iconified);
        backend.set_state(hidden, WindowState::Iconified)?;
        backend.set_state(hidden, WindowState::Fullscreen)?;
        assert_eq!(backend.state(hidden), WindowState::Fullscreen);
        backend.set_state(hidden, WindowState::Normal)?;

        // Focus switching, z-order to_front/to_back.
        backend.focus_window(popup)?;
        assert_eq!(backend.focused_window(), Some(popup));
        backend.focus_window(popup)?;
        backend.to_back(popup)?;
        backend.to_back(WindowId(9999))?;
        backend.to_front(popup)?;
        backend.to_front(WindowId(9999))?;

        // Surface access, dirty marking, flush callback, invalidate_all.
        assert!(!backend.with_surface_mut_dirty(WindowId(9999), None, &mut |_, _, _| {}));
        assert!(!backend.with_surface(WindowId(9999), &mut |_, _, _| {}));
        let mut saw_pixels = 0usize;
        assert!(backend.with_surface(hidden, &mut |px, _, _| {
            saw_pixels = px.len();
        }));
        assert!(saw_pixels > 0);
        backend.mark_dirty(hidden, Some(Rect::new(0, 0, 4, 4)));
        backend.mark_dirty(hidden, Some(Rect::new(2, 2, 4, 4)));
        backend.mark_dirty(hidden, Some(Rect::new(5000, 5000, 4, 4)));
        backend.mark_dirty(WindowId(9999), None);

        backend.flush(Some(hidden));
        let flushed = Arc::new(AtomicU64::new(0));
        let flushed_clone = flushed.clone();
        backend.set_flush_callback(Arc::new(move |_| {
            flushed_clone.fetch_add(1, Ordering::Relaxed);
        }));
        backend.flush(None);
        assert_eq!(flushed.load(Ordering::Relaxed), 1);

        // Dirty frames and take_dirty_bgra_patch (transparent + opaque, force_full + incremental).
        assert!(backend.has_dirty_frames());
        let mut bgra = Vec::new();
        assert!(
            backend
                .take_dirty_bgra_patch(WindowId(9999), true, &mut bgra)
                .is_none()
        );
        let patch = backend
            .take_dirty_bgra_patch(hidden, false, &mut bgra)
            .expect("transparent dirty patch");
        assert!(!patch.2.is_empty());
        assert!(
            backend
                .take_dirty_bgra_patch(hidden, false, &mut bgra)
                .is_none()
        );
        assert!(
            backend
                .take_dirty_bgra_patch(hidden, true, &mut bgra)
                .is_some()
        );
        assert!(
            backend
                .take_dirty_bgra_patch(popup, true, &mut bgra)
                .is_some()
        );

        backend.invalidate_all();
        assert!(backend.has_dirty_frames());
        let _ = backend.take_dirty_frames();
        assert!(!backend.has_dirty_frames());

        backend.destroy_window(popup)?;
        assert_eq!(backend.focused_window(), Some(hidden));
        backend.destroy_window(hidden)?;
        assert_eq!(backend.focused_window(), None);
        Ok(())
    }

    #[test]
    fn test_virtual_backend_capture_and_input_events() -> Result<()> {
        let backend = VirtualDisplayBackend::new(320, 240);
        assert!(backend.as_any().is::<VirtualDisplayBackend>());
        assert!(backend.event_notify().is_some());
        assert!(backend.js_bridge().is_none());
        assert!(backend.audio_bridge().is_none());

        let win = backend.create_window(WindowConfig {
            title: "Main".to_string(),
            x: 10,
            y: 10,
            width: 50,
            height: 40,
            visible: true,
            ..WindowConfig::default()
        })?;
        let overlay = backend.create_window(WindowConfig {
            title: "Overlay".to_string(),
            x: 20,
            y: 20,
            width: 30,
            height: 20,
            visible: true,
            transparent: true,
            ..WindowConfig::default()
        })?;
        let iconified = backend.create_window(WindowConfig {
            title: "Iconified".to_string(),
            x: 0,
            y: 0,
            width: 20,
            height: 20,
            visible: true,
            ..WindowConfig::default()
        })?;
        backend.set_state(iconified, WindowState::Iconified)?;
        let _offscreen = backend.create_window(WindowConfig {
            title: "Offscreen".to_string(),
            x: 200,
            y: 200,
            width: 10,
            height: 10,
            visible: true,
            ..WindowConfig::default()
        })?;

        assert!(backend.with_surface_mut(win, &mut |px, _, _| {
            px.fill(0xFF_00_00_FF);
        }));
        assert!(backend.with_surface_mut(overlay, &mut |px, _, _| {
            px.fill(0x80_FF_00_00);
        }));
        backend.set_opacity(overlay, 0.5)?;

        assert_eq!(
            backend.capture_screen(Rect::new(0, 0, 0, 10))?,
            Vec::<u32>::new()
        );
        let captured = backend.capture_screen(Rect::new(10, 10, 40, 30))?;
        assert_eq!(captured.len(), 40 * 30);
        assert_eq!(captured.first().copied(), Some(0xFF_00_00_FF));
        assert_ne!(captured.get(15 * 40 + 15).copied(), Some(0xFF_00_00_FF));
        Ok(())
    }

    #[test]
    fn test_virtual_backend_input_and_coalescing_events() -> Result<()> {
        let backend = VirtualDisplayBackend::new(320, 240);
        let win = backend.create_window(WindowConfig {
            title: "Main".to_string(),
            x: 10,
            y: 10,
            width: 50,
            height: 40,
            visible: true,
            ..WindowConfig::default()
        })?;
        let overlay = backend.create_window(WindowConfig {
            title: "Overlay".to_string(),
            x: 20,
            y: 20,
            width: 30,
            height: 20,
            visible: true,
            transparent: true,
            ..WindowConfig::default()
        })?;

        while backend.poll_event().is_some() {}
        assert!(backend.wait_event(0).is_none());
        assert!(backend.wait_event(2).is_none());
        backend.wakeup();
        assert!(matches!(backend.wait_event(0), Some(DisplayEvent::Wakeup)));

        // Coalescing consecutive MouseMoved events with same window & modifiers.
        backend.push_event(DisplayEvent::MouseMoved {
            window: win,
            x: 1,
            y: 1,
            screen_x: 11,
            screen_y: 11,
            modifiers: Modifiers::empty(),
            timestamp_ms: 1,
        });
        backend.push_event(DisplayEvent::MouseMoved {
            window: win,
            x: 2,
            y: 3,
            screen_x: 12,
            screen_y: 13,
            modifiers: Modifiers::empty(),
            timestamp_ms: 2,
        });
        assert!(matches!(
            backend.poll_event(),
            Some(DisplayEvent::MouseMoved { x: 2, y: 3, .. })
        ));
        assert!(backend.poll_event().is_none());

        backend.push_event(DisplayEvent::MouseEntered {
            window: win,
            x: 0,
            y: 0,
            screen_x: 10,
            screen_y: 10,
            modifiers: Modifiers::ALT,
            timestamp_ms: 3,
        });
        assert_eq!(backend.modifier_state(), Modifiers::ALT);
        backend.push_event(DisplayEvent::MouseExited {
            window: win,
            x: 0,
            y: 0,
            screen_x: 9,
            screen_y: 9,
            modifiers: Modifiers::empty(),
            timestamp_ms: 4,
        });
        while backend.poll_event().is_some() {}

        backend.set_pointer_position(25, 25)?;
        assert_eq!(backend.pointer_position(), (25, 25));
        assert!(matches!(
            backend.poll_event(),
            Some(DisplayEvent::MouseMoved { window, .. }) if window == overlay
        ));
        backend.set_pointer_position(300, 230)?;
        assert_eq!(backend.pointer_position(), (300, 230));
        assert!(backend.poll_event().is_none());

        backend.inject_type_text(win, "Ab");
        let mut typed = Vec::new();
        while let Some(ev) = backend.poll_event() {
            if let DisplayEvent::KeyTyped { ch, .. } = ev {
                typed.push(ch);
            }
        }
        assert_eq!(typed, vec!['A', 'b']);
        Ok(())
    }

    #[test]
    fn test_virtual_backend_handlers_tray_taskbar_and_edge_patches() -> Result<()> {
        let backend = VirtualDisplayBackend::new(320, 240);
        assert_eq!(backend.beep_count(), 0);
        backend.beep();
        assert_eq!(backend.beep_count(), 1);

        let custom_colors = [0xFF_12_34_56; 26];
        backend.set_system_colors(custom_colors);
        assert_eq!(backend.system_colors(), custom_colors);

        assert_eq!(
            backend.show_file_dialog(FileDialogRequest::default())?,
            None
        );
        assert!(!backend.save_file_bytes("a.bin", b"1")?);
        assert!(!backend.desktop_action(DesktopAction::Browse("https://x".to_string()))?);

        backend.set_file_dialog_handler(Arc::new(|_| {
            Ok(Some(vec![SelectedFile {
                name: "picked.txt".to_string(),
                path: None,
                bytes: None,
            }]))
        }));
        backend.set_save_file_handler(Arc::new(|_, _| Ok(true)));
        backend.set_desktop_action_handler(Arc::new(|_| Ok(true)));

        assert_eq!(
            backend
                .show_file_dialog(FileDialogRequest::default())?
                .map(|v| v.len()),
            Some(1)
        );
        assert!(backend.save_file_bytes("a.bin", b"1")?);
        assert!(backend.desktop_action(DesktopAction::Browse("https://x".to_string()))?);

        let tray_id = backend.tray_add(TrayIconConfig {
            id: 0,
            tooltip: String::new(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
        })?;
        backend.tray_update(TrayIconConfig {
            id: tray_id,
            tooltip: "Tip".to_string(),
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
        })?;
        backend.tray_update(TrayIconConfig {
            id: 9999,
            tooltip: String::new(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
        })?;
        backend.tray_notify(tray_id, "Title", "Body")?;
        backend.tray_notify(9999, "Title", "Body")?;
        backend.tray_remove(tray_id)?;
        backend.taskbar_set_badge(Some("1"))?;
        backend.taskbar_set_badge(None)?;
        backend.taskbar_set_progress(Some(75))?;
        backend.taskbar_set_progress(None)?;
        assert_eq!(backend.clipboard_get(), None);

        let mut trans_win = VirtualWindow::new(
            WindowId(500),
            WindowConfig {
                width: 20,
                height: 10,
                transparent: true,
                visible: true,
                ..WindowConfig::default()
            },
            1.0,
        );
        trans_win.dirty = Some(Rect::new(100, 100, 5, 5));
        assert!(trans_win.take_dirty_rgba().is_none());
        trans_win.dirty = Some(Rect::new(1, 1, 10, 2));
        let sub = trans_win.take_dirty_rgba().expect("transparent subrect");
        assert_eq!(sub.rgba.len(), 10 * 2 * 4);
        trans_win.pixels.truncate(20 + 4);
        trans_win.dirty = Some(Rect::new(1, 1, 10, 2));
        let partial = trans_win.take_dirty_rgba().expect("partial truncated row");
        assert_eq!(partial.rgba.len(), 10 * 2 * 4);
        Ok(())
    }
}
