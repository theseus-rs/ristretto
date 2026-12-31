//! Pure-Rust lightweight X11 software presentation backend (`x11rb`) for Linux/PS3 targets
//! without OpenGL/Vulkan acceleration (`xf86-video-fbdev`, `Xvfb`, etc.).
//!
//! Uses `XPutImage` (with automatic byte-order matching so big-endian Xorg on PS3 receives
//! native `0xAARRGGBB` pixels with zero swizzle), pumps X11 keyboard/mouse/window events into
//! [`VirtualDisplayBackend`], and optionally attaches [`EvdevReader`] for `DualShock` 3 gamepad
//! input under X11.

#![forbid(unsafe_code)]

use crate::evdev_input::EvdevReader;
use crate::keycodes::{vk, vk_to_x11_keycode};
use crate::virtual_backend::VirtualDisplayBackend;
use ahash::AHashMap;
use parking_lot::Mutex;
use ristretto_types::{
    AudioBridge, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
    FileDialogRequest, JsBridge, Modifiers, MouseButton, Rect, Result as RistrettoResult,
    ScreenInfo, SelectedFile, TrayIconConfig, WindowConfig, WindowGeometry, WindowId, WindowState,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask,
    ImageFormat, ImageOrder, PropMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

struct X11WindowRecord {
    xid: u32,
    gc: u32,
    width: u16,
    height: u16,
}

struct X11ClientState {
    conn: RustConnection,
    screen_num: usize,
    root: u32,
    root_depth: u8,
    wm_protocols: u32,
    wm_delete_window: u32,
    swap_endian: bool,
    windows: AHashMap<WindowId, X11WindowRecord>,
    xid_to_wid: AHashMap<u32, WindowId>,
    pixel_scratch: Vec<u8>,
}

impl X11ClientState {
    fn connect() -> Result<(Self, u32, u32), String> {
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
        let setup = conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .ok_or_else(|| "missing X11 default screen".to_owned())?;
        let root = screen.root;
        let root_depth = screen.root_depth;
        let screen_w = u32::from(screen.width_in_pixels);
        let screen_h = u32::from(screen.height_in_pixels);
        let server_is_be = setup.image_byte_order == ImageOrder::MSB_FIRST;
        let swap_endian = server_is_be != cfg!(target_endian = "big");

        let wm_protocols = conn
            .intern_atom(false, b"WM_PROTOCOLS")
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| r.atom);
        let wm_delete_window = conn
            .intern_atom(false, b"WM_DELETE_WINDOW")
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| r.atom);

        Ok((
            Self {
                conn,
                screen_num,
                root,
                root_depth,
                wm_protocols,
                wm_delete_window,
                swap_endian,
                windows: AHashMap::new(),
                xid_to_wid: AHashMap::new(),
                pixel_scratch: Vec::new(),
            },
            screen_w,
            screen_h,
        ))
    }

    fn ensure_window(&mut self, wid: WindowId, w: u32, h: u32, title: &str) -> Option<u32> {
        let width = u16::try_from(w.clamp(1, u32::from(u16::MAX))).unwrap_or(640);
        let height = u16::try_from(h.clamp(1, u32::from(u16::MAX))).unwrap_or(400);
        if let Some(rec) = self.windows.get_mut(&wid) {
            if rec.width != width || rec.height != height {
                let _ = self.conn.configure_window(
                    rec.xid,
                    &ConfigureWindowAux::new()
                        .width(u32::from(width))
                        .height(u32::from(height)),
                );
                rec.width = width;
                rec.height = height;
            }
            return Some(rec.xid);
        }

        let xid = self.conn.generate_id().ok()?;
        let gc = self.conn.generate_id().ok()?;
        let mask = EventMask::EXPOSURE
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::FOCUS_CHANGE;
        let root_visual = self.conn.setup().roots.get(self.screen_num)?.root_visual;
        let _ = self.conn.create_window(
            self.root_depth,
            xid,
            self.root,
            0,
            0,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            root_visual,
            &CreateWindowAux::new().event_mask(mask),
        );
        let _ = self.conn.create_gc(gc, xid, &CreateGCAux::new());
        if !title.is_empty() {
            let _ = self.conn.change_property8(
                PropMode::REPLACE,
                xid,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            );
        }
        if self.wm_protocols != 0 && self.wm_delete_window != 0 {
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                xid,
                self.wm_protocols,
                AtomEnum::ATOM,
                &[self.wm_delete_window],
            );
        }
        let _ = self.conn.map_window(xid);
        let _ = self.conn.flush();
        self.windows.insert(
            wid,
            X11WindowRecord {
                xid,
                gc,
                width,
                height,
            },
        );
        self.xid_to_wid.insert(xid, wid);
        Some(xid)
    }

    fn present_window(&mut self, wid: WindowId, w: u32, h: u32, pixels: &[u32], title: &str) {
        if w == 0 || h == 0 || pixels.len() < (w as usize).saturating_mul(h as usize) {
            return;
        }
        if self.ensure_window(wid, w, h, title).is_none() {
            return;
        }
        let Some(rec) = self.windows.get(&wid) else {
            return;
        };
        let xid = rec.xid;
        let gc = rec.gc;
        let width_u16 = u16::try_from(w.min(u32::from(u16::MAX))).unwrap_or(1);
        let total_rows = h as usize;
        let row_pixels = w as usize;
        let row_bytes = row_pixels * 4;
        // Split tall images into chunks <= 192 KiB to stay well below X11's max-request-length.
        let max_rows_per_chunk = (192 * 1024 / row_bytes.max(4)).clamp(1, total_rows);

        let mut y = 0usize;
        while y < total_rows {
            let rows = (total_rows - y).min(max_rows_per_chunk);
            let byte_len = rows * row_bytes;
            self.pixel_scratch.resize(byte_len, 0);
            let Some(px_slice) = pixels.get(y * row_pixels..(y + rows) * row_pixels) else {
                break;
            };
            let (dst_chunks, _) = self.pixel_scratch.as_chunks_mut::<4>();
            if self.swap_endian {
                for (&px, dst) in px_slice.iter().zip(dst_chunks.iter_mut()) {
                    *dst = px.swap_bytes().to_ne_bytes();
                }
            } else {
                for (&px, dst) in px_slice.iter().zip(dst_chunks.iter_mut()) {
                    *dst = px.to_ne_bytes();
                }
            }
            let Some(chunk_bytes) = self.pixel_scratch.get(..byte_len) else {
                break;
            };
            let _ = self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                xid,
                gc,
                width_u16,
                u16::try_from(rows).unwrap_or(1),
                0,
                i16::try_from(y).unwrap_or(0),
                0,
                self.root_depth,
                chunk_bytes,
            );
            y += rows;
        }
        let _ = self.conn.flush();
    }
}

/// Pure-Rust X11 software [`DisplayBackend`] (`x11rb` + `XPutImage`).
pub struct X11SoftDisplayBackend {
    virtual_backend: Arc<VirtualDisplayBackend>,
    state: Arc<Mutex<X11ClientState>>,
    stop: Arc<AtomicBool>,
    event_thread: Option<JoinHandle<()>>,
    _evdev: Option<EvdevReader>,
}

impl std::fmt::Debug for X11SoftDisplayBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11SoftDisplayBackend")
            .finish_non_exhaustive()
    }
}

impl Drop for X11SoftDisplayBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.event_thread.take() {
            let _ = handle.join();
        }
    }
}

impl X11SoftDisplayBackend {
    /// Connects to the X11 server named by `DISPLAY` and starts the event pump (+ optional
    /// `evdev` gamepad reader).
    ///
    /// # Errors
    /// Returns an error if connecting to the X11 display fails.
    pub fn connect() -> Result<Arc<Self>, String> {
        let (client, sw, sh) = X11ClientState::connect()?;
        let virtual_backend = Arc::new(VirtualDisplayBackend::new(sw, sh));
        let state = Arc::new(Mutex::new(client));
        let stop = Arc::new(AtomicBool::new(false));

        let vb_cb = Arc::clone(&virtual_backend);
        let st_cb = Arc::clone(&state);
        virtual_backend.set_flush_callback(Arc::new(move |win_opt| {
            let snapshots = vb_cb.all_window_snapshots();
            let wid = win_opt.or_else(|| snapshots.iter().rev().find(|w| w.visible).map(|w| w.id));
            if let Some(wid) = wid {
                let title = snapshots
                    .iter()
                    .find(|m| m.id == wid)
                    .map_or_default(|m| m.title.clone());
                vb_cb.with_surface(wid, &mut |pixels, w, h| {
                    st_cb.lock().present_window(wid, w, h, pixels, &title);
                });
            }
        }));

        let vb_ev = Arc::clone(&virtual_backend);
        let st_ev = Arc::clone(&state);
        let stop_ev = Arc::clone(&stop);
        let event_thread = thread::Builder::new()
            .name("ristretto-x11-soft".to_owned())
            .spawn(move || pump_x11_events(&vb_ev, &st_ev, &stop_ev))
            .ok();

        // Also enable evdev gamepad support under X11 (e.g. DualShock 3 in Xorg session).
        let evdev = Some(EvdevReader::spawn(Arc::clone(&virtual_backend)));

        Ok(Arc::new(Self {
            virtual_backend,
            state,
            stop,
            event_thread,
            _evdev: evdev,
        }))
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

fn x11_state_to_modifiers(state: u16) -> Modifiers {
    let mut m = Modifiers::empty();
    if (state & 1) != 0 {
        m |= Modifiers::SHIFT;
    }
    if (state & 4) != 0 {
        m |= Modifiers::CTRL;
    }
    if (state & 8) != 0 {
        m |= Modifiers::ALT;
    }
    if (state & 64) != 0 {
        m |= Modifiers::META;
    }
    m
}

fn x11_keycode_to_vk(keycode: u8) -> (i32, Option<char>) {
    // Standard Xorg evdev keycodes are `linux_evdev_code + 8`.
    let Some(evdev_code) = u16::from(keycode).checked_sub(8) else {
        return (vk::UNDEFINED, None);
    };
    if let Some((vk_code, _, ch_lo, _)) = crate::evdev_input::linux_key_to_vk(evdev_code) {
        (vk_code, ch_lo)
    } else {
        (vk::UNDEFINED, None)
    }
}

fn dispatch_x11_event(
    vb: &VirtualDisplayBackend,
    state: &Mutex<X11ClientState>,
    wid: WindowId,
    ev: &Event,
    wm_delete: u32,
    ts: i64,
) {
    match ev {
        Event::KeyPress(e) => {
            let modifiers = x11_state_to_modifiers(u16::from(e.state));
            let (vk_code, key_char) = x11_keycode_to_vk(e.detail);
            let raw_code = vk_to_x11_keycode(vk_code);
            vb.push_event(DisplayEvent::KeyPressed {
                window: wid,
                key_code: vk_code,
                key_location: vk::LOCATION_STANDARD,
                key_char,
                raw_code,
                modifiers,
                timestamp_ms: ts,
            });
            if let Some(ch) = key_char {
                vb.push_event(DisplayEvent::KeyTyped {
                    window: wid,
                    ch,
                    modifiers,
                    timestamp_ms: ts,
                });
            }
        }
        Event::KeyRelease(e) => {
            let modifiers = x11_state_to_modifiers(u16::from(e.state));
            let (vk_code, key_char) = x11_keycode_to_vk(e.detail);
            vb.push_event(DisplayEvent::KeyReleased {
                window: wid,
                key_code: vk_code,
                key_location: vk::LOCATION_STANDARD,
                key_char,
                raw_code: vk_to_x11_keycode(vk_code),
                modifiers,
                timestamp_ms: ts,
            });
        }
        Event::ButtonPress(e) | Event::ButtonRelease(e) => {
            let button = match e.detail {
                1 => MouseButton::Left,
                2 => MouseButton::Middle,
                3 => MouseButton::Right,
                _ => return,
            };
            let modifiers = x11_state_to_modifiers(u16::from(e.state));
            let x = i32::from(e.event_x);
            let y = i32::from(e.event_y);
            let screen_x = i32::from(e.root_x);
            let screen_y = i32::from(e.root_y);
            let event = if matches!(ev, Event::ButtonPress(_)) {
                DisplayEvent::MousePressed {
                    window: wid,
                    x,
                    y,
                    screen_x,
                    screen_y,
                    button,
                    click_count: 1,
                    modifiers,
                    timestamp_ms: ts,
                }
            } else {
                DisplayEvent::MouseReleased {
                    window: wid,
                    x,
                    y,
                    screen_x,
                    screen_y,
                    button,
                    click_count: 1,
                    modifiers,
                    timestamp_ms: ts,
                }
            };
            vb.push_event(event);
        }
        Event::MotionNotify(e) => {
            vb.push_event(DisplayEvent::MouseMoved {
                window: wid,
                x: i32::from(e.event_x),
                y: i32::from(e.event_y),
                screen_x: i32::from(e.root_x),
                screen_y: i32::from(e.root_y),
                modifiers: x11_state_to_modifiers(u16::from(e.state)),
                timestamp_ms: ts,
            });
        }
        Event::ClientMessage(e) if wm_delete != 0 && e.data.as_data32()[0] == wm_delete => {
            vb.push_event(DisplayEvent::WindowCloseRequested { window: wid });
        }
        Event::Expose(_) => {
            vb.with_surface(wid, &mut |pixels, w, h| {
                state.lock().present_window(wid, w, h, pixels, "");
            });
        }
        _ => {}
    }
}

fn pump_x11_events(vb: &VirtualDisplayBackend, state: &Mutex<X11ClientState>, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        let mut drained = Vec::new();
        {
            let guard = state.lock();
            while let Ok(Some(ev)) = guard.conn.poll_for_event() {
                let wid = match &ev {
                    Event::KeyPress(e) | Event::KeyRelease(e) => {
                        guard.xid_to_wid.get(&e.event).copied()
                    }
                    Event::ButtonPress(e) | Event::ButtonRelease(e) => {
                        guard.xid_to_wid.get(&e.event).copied()
                    }
                    Event::MotionNotify(e) => guard.xid_to_wid.get(&e.event).copied(),
                    Event::ClientMessage(e) => guard.xid_to_wid.get(&e.window).copied(),
                    Event::Expose(e) => guard.xid_to_wid.get(&e.window).copied(),
                    _ => None,
                };
                drained.push((wid, ev, guard.wm_delete_window));
            }
        }
        if drained.is_empty() {
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        let ts = now_ms();
        for (wid_opt, ev, wm_delete) in drained {
            if let Some(wid) = wid_opt {
                dispatch_x11_event(vb, state, wid, &ev, wm_delete, ts);
            }
        }
    }
}

impl DisplayBackend for X11SoftDisplayBackend {
    fn is_headful(&self) -> bool {
        true
    }
    fn screens(&self) -> Vec<ScreenInfo> {
        self.virtual_backend.screens()
    }
    fn create_window(&self, config: WindowConfig) -> RistrettoResult<WindowId> {
        self.virtual_backend.create_window(config)
    }
    fn destroy_window(&self, window: WindowId) -> RistrettoResult<()> {
        let removed = self.state.lock().windows.remove(&window);
        if let Some(rec) = removed {
            let mut st = self.state.lock();
            st.xid_to_wid.remove(&rec.xid);
            let _ = st.conn.destroy_window(rec.xid);
            let _ = st.conn.free_gc(rec.gc);
            let _ = st.conn.flush();
        }
        self.virtual_backend.destroy_window(window)
    }
    fn set_visible(&self, window: WindowId, visible: bool) -> RistrettoResult<()> {
        self.virtual_backend.set_visible(window, visible)?;
        if visible {
            self.flush(Some(window));
        }
        Ok(())
    }
    fn set_bounds(
        &self,
        window: WindowId,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> RistrettoResult<()> {
        self.virtual_backend.set_bounds(window, x, y, width, height)
    }
    fn geometry(&self, window: WindowId) -> Option<WindowGeometry> {
        self.virtual_backend.geometry(window)
    }
    fn set_title(&self, window: WindowId, title: &str) -> RistrettoResult<()> {
        self.virtual_backend.set_title(window, title)?;
        let st = self.state.lock();
        if let Some(rec) = st.windows.get(&window) {
            let _ = st.conn.change_property8(
                PropMode::REPLACE,
                rec.xid,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            );
            let _ = st.conn.flush();
        }
        Ok(())
    }
    fn set_resizable(&self, window: WindowId, resizable: bool) -> RistrettoResult<()> {
        self.virtual_backend.set_resizable(window, resizable)
    }
    fn set_decorated(&self, window: WindowId, decorated: bool) -> RistrettoResult<()> {
        self.virtual_backend.set_decorated(window, decorated)
    }
    fn set_always_on_top(&self, window: WindowId, always_on_top: bool) -> RistrettoResult<()> {
        self.virtual_backend
            .set_always_on_top(window, always_on_top)
    }
    fn set_state(&self, window: WindowId, state: WindowState) -> RistrettoResult<()> {
        self.virtual_backend.set_state(window, state)
    }
    fn state(&self, window: WindowId) -> WindowState {
        self.virtual_backend.state(window)
    }
    fn set_min_max_size(
        &self,
        window: WindowId,
        min: Option<(u32, u32)>,
        max: Option<(u32, u32)>,
    ) -> RistrettoResult<()> {
        self.virtual_backend.set_min_max_size(window, min, max)
    }
    fn set_icon(
        &self,
        window: WindowId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> RistrettoResult<()> {
        self.virtual_backend.set_icon(window, width, height, rgba)
    }
    fn set_cursor(&self, window: WindowId, cursor: CursorKind) -> RistrettoResult<()> {
        self.virtual_backend.set_cursor(window, cursor)
    }
    fn set_opacity(&self, window: WindowId, opacity: f32) -> RistrettoResult<()> {
        self.virtual_backend.set_opacity(window, opacity)
    }
    fn focus_window(&self, window: WindowId) -> RistrettoResult<()> {
        self.virtual_backend.focus_window(window)
    }
    fn to_front(&self, window: WindowId) -> RistrettoResult<()> {
        self.virtual_backend.to_front(window)
    }
    fn to_back(&self, window: WindowId) -> RistrettoResult<()> {
        self.virtual_backend.to_back(window)
    }
    fn focused_window(&self) -> Option<WindowId> {
        self.virtual_backend.focused_window()
    }
    fn window_list(&self) -> Vec<WindowId> {
        self.virtual_backend.window_list()
    }
    fn with_surface_mut(&self, window: WindowId, f: &mut dyn FnMut(&mut [u32], u32, u32)) -> bool {
        self.virtual_backend.with_surface_mut(window, f)
    }
    fn with_surface_mut_dirty(
        &self,
        window: WindowId,
        dirty: Option<Rect>,
        f: &mut dyn FnMut(&mut [u32], u32, u32),
    ) -> bool {
        self.virtual_backend
            .with_surface_mut_dirty(window, dirty, f)
    }
    fn with_surface(&self, window: WindowId, f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
        self.virtual_backend.with_surface(window, f)
    }
    fn mark_dirty(&self, window: WindowId, rect: Option<Rect>) {
        self.virtual_backend.mark_dirty(window, rect);
    }
    fn flush(&self, window: Option<WindowId>) {
        self.virtual_backend.flush(window);
    }
    fn poll_event(&self) -> Option<DisplayEvent> {
        self.virtual_backend.poll_event()
    }
    fn wait_event(&self, timeout_ms: u64) -> Option<DisplayEvent> {
        self.virtual_backend.wait_event(timeout_ms)
    }
    fn push_event(&self, event: DisplayEvent) {
        self.virtual_backend.push_event(event);
    }
    fn wakeup(&self) {
        self.virtual_backend.wakeup();
    }
    fn event_notify(&self) -> Option<Arc<Notify>> {
        self.virtual_backend.event_notify()
    }
    fn pointer_position(&self) -> (i32, i32) {
        self.virtual_backend.pointer_position()
    }
    fn modifier_state(&self) -> Modifiers {
        self.virtual_backend.modifier_state()
    }
    fn set_pointer_position(&self, x: i32, y: i32) -> RistrettoResult<()> {
        self.virtual_backend.set_pointer_position(x, y)
    }
    fn capture_screen(&self, rect: Rect) -> RistrettoResult<Vec<u32>> {
        self.virtual_backend.capture_screen(rect)
    }
    fn beep(&self) {
        self.virtual_backend.beep();
    }
    fn clipboard_get(&self) -> Option<ClipboardData> {
        self.virtual_backend.clipboard_get()
    }
    fn clipboard_set(&self, data: ClipboardData) -> RistrettoResult<()> {
        self.virtual_backend.clipboard_set(data)
    }
    fn show_file_dialog(
        &self,
        request: FileDialogRequest,
    ) -> RistrettoResult<Option<Vec<SelectedFile>>> {
        self.virtual_backend.show_file_dialog(request)
    }
    fn desktop_action(&self, action: DesktopAction) -> RistrettoResult<bool> {
        self.virtual_backend.desktop_action(action)
    }
    fn tray_add(&self, config: TrayIconConfig) -> RistrettoResult<u64> {
        self.virtual_backend.tray_add(config)
    }
    fn tray_update(&self, config: TrayIconConfig) -> RistrettoResult<()> {
        self.virtual_backend.tray_update(config)
    }
    fn tray_remove(&self, id: u64) -> RistrettoResult<()> {
        self.virtual_backend.tray_remove(id)
    }
    fn tray_notify(&self, id: u64, caption: &str, text: &str) -> RistrettoResult<()> {
        self.virtual_backend.tray_notify(id, caption, text)
    }
    fn taskbar_set_badge(&self, badge: Option<&str>) -> RistrettoResult<()> {
        self.virtual_backend.taskbar_set_badge(badge)
    }
    fn taskbar_set_progress(&self, value: Option<i32>) -> RistrettoResult<()> {
        self.virtual_backend.taskbar_set_progress(value)
    }
    fn system_colors(&self) -> [u32; 26] {
        self.virtual_backend.system_colors()
    }
    fn js_bridge(&self) -> Option<Arc<dyn JsBridge>> {
        self.virtual_backend.js_bridge()
    }
    fn audio_bridge(&self) -> Option<Arc<dyn AudioBridge>> {
        self.virtual_backend.audio_bridge()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
