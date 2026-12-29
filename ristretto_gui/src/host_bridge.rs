//! Non-blocking host-bridge [`DisplayBackend`] designed for WASI P3 / browser canvas workers.
//!
//! Combines [`VirtualDisplayBackend`] with a bounded audio output ring buffer (`AudioBridge`),
//! outbound host action queue (browse URL, clipboard write, file download, beep, JS eval),
//! and `LiveConnect` [`JsBridge`] state so a WASI reactor can exchange frames, audio, and input
//! events cooperatively with a browser main thread.

use crate::virtual_backend::{VirtualDisplayBackend, WindowFrameUpdate, WindowMetaSnapshot};
use parking_lot::{Mutex, RwLock};
use portable_atomic::{AtomicU64, Ordering};
use ristretto_types::{
    AudioBridge, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
    FileDialogRequest, JsBridge, JsValue, Modifiers, Rect, Result, ScreenInfo, SelectedFile,
    TrayIconConfig, WindowConfig, WindowGeometry, WindowId, WindowState,
};
use std::any::Any;
use std::collections::VecDeque;
use std::sync::Arc;

/// Maximum buffered audio chunks before older chunks are dropped to bound memory.
const MAX_AUDIO_CHUNKS: usize = 256;

/// Audio payload emitted by the JVM for playback by the browser's `AudioContext`.
#[derive(Clone, Debug, PartialEq)]
pub enum AudioChunk {
    /// Interleaved 32-bit float PCM samples.
    Pcm {
        /// Audio stream identifier.
        stream_id: i64,
        /// Sample rate in Hz.
        sample_rate: u32,
        /// Number of channels (`1` mono, `2` stereo).
        channels: u16,
        /// Interleaved float samples in `[-1.0, 1.0]`.
        samples: Vec<f32>,
    },
    /// Stream closed notification.
    CloseStream {
        /// Audio stream identifier.
        stream_id: i64,
    },
    /// Raw MIDI short or `SysEx` message bytes.
    Midi {
        /// MIDI message payload.
        message: Vec<u8>,
    },
}

/// Outbound request emitted by the JVM to the browser host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostRequest {
    /// Open a URL or document in the browser.
    OpenUrl { url: String },
    /// Trigger a browser file download (`FileSaveService`).
    DownloadFile { filename: String, bytes: Vec<u8> },
    /// Update the host clipboard text.
    SetClipboardText { text: String },
    /// Trigger a browser beep / alert sound.
    Beep,
    /// Display a status/toast notification (e.g., from `TrayIcon.displayMessage`).
    Notify { caption: String, text: String },
    /// `LiveConnect` JavaScript evaluation / mutation request.
    JsEval { request_id: u64, script: String },
}

/// Bounded ring-buffer [`AudioBridge`] implementation for WASI browser playback.
#[derive(Debug, Default)]
pub struct HostAudioBridge {
    chunks: Mutex<VecDeque<AudioChunk>>,
}

impl HostAudioBridge {
    /// Creates an empty [`HostAudioBridge`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if there are audio chunks waiting to be drained.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.chunks.lock().is_empty()
    }

    /// Drains all queued audio chunks since the previous poll.
    pub fn drain(&self) -> Vec<AudioChunk> {
        self.chunks.lock().drain(..).collect()
    }

    fn push(&self, chunk: AudioChunk) {
        let mut q = self.chunks.lock();
        if q.len() >= MAX_AUDIO_CHUNKS {
            q.pop_front();
        }
        q.push_back(chunk);
    }
}

impl AudioBridge for HostAudioBridge {
    fn write_pcm(&self, stream_id: i64, sample_rate: u32, channels: u16, samples_f32: &[f32]) {
        if samples_f32.is_empty() {
            return;
        }
        self.push(AudioChunk::Pcm {
            stream_id,
            sample_rate,
            channels,
            samples: samples_f32.to_vec(),
        });
    }

    fn close_stream(&self, stream_id: i64) {
        self.push(AudioChunk::CloseStream { stream_id });
    }

    fn send_midi(&self, message: &[u8]) {
        if message.is_empty() {
            return;
        }
        self.push(AudioChunk::Midi {
            message: message.to_vec(),
        });
    }
}

/// In-memory `LiveConnect` [`JsBridge`] with a host-synced property store and script queue.
///
/// Supports synchronous property/slot manipulation on the virtual `window` and child objects
/// (so applets calling `JSObject.getWindow(applet)` work deterministically even inside a
/// single-threaded WASI reactor without blocking), while forwarding `eval` and DOM mutations
/// to the browser host via [`HostRequest::JsEval`].
#[derive(Debug)]
pub struct HostJsBridge {
    next_handle: AtomicU64,
    next_request: AtomicU64,
    objects: RwLock<ahash::AHashMap<u64, ahash::AHashMap<String, JsValue>>>,
    requests: Arc<Mutex<VecDeque<HostRequest>>>,
}

impl HostJsBridge {
    /// Handle of the root `window` `JSObject`.
    pub const WINDOW_HANDLE: u64 = 1;

    /// Creates a new `LiveConnect` bridge sharing the host request queue.
    #[must_use]
    pub fn new(requests: Arc<Mutex<VecDeque<HostRequest>>>) -> Self {
        let mut root_props = ahash::AHashMap::new();
        root_props.insert(
            "name".to_string(),
            JsValue::String("ristretto-desktop".to_string()),
        );
        root_props.insert("document".to_string(), JsValue::Object(2));
        root_props.insert("location".to_string(), JsValue::Object(3));

        let mut doc_props = ahash::AHashMap::new();
        doc_props.insert(
            "title".to_string(),
            JsValue::String("Ristretto Desktop".to_string()),
        );

        let mut loc_props = ahash::AHashMap::new();
        loc_props.insert(
            "href".to_string(),
            JsValue::String("https://theseus-rs.github.io/ristretto/desktop/".to_string()),
        );

        let mut objects = ahash::AHashMap::new();
        objects.insert(Self::WINDOW_HANDLE, root_props);
        objects.insert(2, doc_props);
        objects.insert(3, loc_props);

        Self {
            next_handle: AtomicU64::new(10),
            next_request: AtomicU64::new(1),
            objects: RwLock::new(objects),
            requests,
        }
    }

    /// Updates a property on the mirrored host object store (called by the browser host).
    pub fn host_set_property(&self, handle: u64, name: String, value: JsValue) {
        self.objects
            .write()
            .entry(handle)
            .or_default()
            .insert(name, value);
    }

    /// Allocates a new object handle in the bridge store.
    pub fn alloc_object(&self) -> u64 {
        let id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.objects.write().entry(id).or_default();
        id
    }
}

impl JsBridge for HostJsBridge {
    fn root_window(&self) -> Result<u64> {
        Ok(Self::WINDOW_HANDLE)
    }

    fn eval(&self, script: &str) -> Result<JsValue> {
        let request_id = self.next_request.fetch_add(1, Ordering::Relaxed);
        self.requests.lock().push_back(HostRequest::JsEval {
            request_id,
            script: script.to_string(),
        });
        let trimmed = script.trim();
        if trimmed == "document.title" {
            return self.get_member(2, "title");
        }
        if trimmed == "window.location.href" || trimmed == "location.href" {
            return self.get_member(3, "href");
        }
        if let Some(rest) = trimmed.strip_prefix("document.title")
            && let Some(rhs) = rest.trim().strip_prefix('=')
        {
            let title = rhs
                .trim()
                .trim_end_matches(';')
                .trim()
                .trim_matches(['"', '\'']);
            self.set_member(2, "title", JsValue::String(title.to_string()))?;
            return Ok(JsValue::String(title.to_string()));
        }
        Ok(JsValue::Undefined)
    }

    fn get_member(&self, handle: u64, name: &str) -> Result<JsValue> {
        Ok(self
            .objects
            .read()
            .get(&handle)
            .and_then(|m| m.get(name))
            .cloned()
            .unwrap_or(JsValue::Undefined))
    }

    fn set_member(&self, handle: u64, name: &str, value: JsValue) -> Result<()> {
        self.objects
            .write()
            .entry(handle)
            .or_default()
            .insert(name.to_string(), value.clone());
        let request_id = self.next_request.fetch_add(1, Ordering::Relaxed);
        let rendered = match value {
            JsValue::String(s) => format!("{s:?}"),
            JsValue::Number(n) => n.to_string(),
            JsValue::Bool(b) => b.to_string(),
            JsValue::Null => "null".to_string(),
            JsValue::Undefined => "undefined".to_string(),
            JsValue::Object(id) => format!("/*object:{id}*/ null"),
        };
        let target = match handle {
            Self::WINDOW_HANDLE => "window",
            2 => "document",
            3 => "window.location",
            _ => "window",
        };
        self.requests.lock().push_back(HostRequest::JsEval {
            request_id,
            script: format!("{target}[{name:?}] = {rendered};"),
        });
        Ok(())
    }

    fn remove_member(&self, handle: u64, name: &str) -> Result<()> {
        if let Some(map) = self.objects.write().get_mut(&handle) {
            map.remove(name);
        }
        Ok(())
    }

    fn get_slot(&self, handle: u64, index: i32) -> Result<JsValue> {
        self.get_member(handle, &index.to_string())
    }

    fn set_slot(&self, handle: u64, index: i32, value: JsValue) -> Result<()> {
        self.set_member(handle, &index.to_string(), value)
    }

    fn call(&self, handle: u64, method: &str, args: &[JsValue]) -> Result<JsValue> {
        let request_id = self.next_request.fetch_add(1, Ordering::Relaxed);
        let args_js: Vec<String> = args
            .iter()
            .map(|a| match a {
                JsValue::String(s) => format!("{s:?}"),
                JsValue::Number(n) => n.to_string(),
                JsValue::Bool(b) => b.to_string(),
                JsValue::Null => "null".to_string(),
                JsValue::Undefined => "undefined".to_string(),
                JsValue::Object(id) => format!("/*object:{id}*/ null"),
            })
            .collect();
        let target = match handle {
            Self::WINDOW_HANDLE => "window",
            2 => "document",
            3 => "window.location",
            _ => "window",
        };
        self.requests.lock().push_back(HostRequest::JsEval {
            request_id,
            script: format!("{target}[{method:?}]({})", args_js.join(", ")),
        });
        Ok(JsValue::Undefined)
    }
}

/// Host-driven [`DisplayBackend`] for the browser WASI worker (`web/runner`).
#[derive(Debug)]
pub struct HostBridgeDisplayBackend {
    inner: Arc<VirtualDisplayBackend>,
    audio: Arc<HostAudioBridge>,
    js: Arc<HostJsBridge>,
    requests: Arc<Mutex<VecDeque<HostRequest>>>,
    staged_files: RwLock<VecDeque<SelectedFile>>,
}

impl HostBridgeDisplayBackend {
    /// Creates a new browser host bridge display backend with initial viewport `width x height`.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let inner = Arc::new(VirtualDisplayBackend::new(width, height));
        let audio = Arc::new(HostAudioBridge::new());
        let requests = Arc::new(Mutex::new(VecDeque::new()));
        let js = Arc::new(HostJsBridge::new(requests.clone()));
        inner.set_audio_bridge(audio.clone());
        inner.set_js_bridge(js.clone());
        Self {
            inner,
            audio,
            js,
            requests,
            staged_files: RwLock::new(VecDeque::new()),
        }
    }

    /// Returns a reference to the underlying [`VirtualDisplayBackend`].
    #[must_use]
    pub fn virtual_backend(&self) -> &Arc<VirtualDisplayBackend> {
        &self.inner
    }

    /// Returns a reference to the `LiveConnect` [`HostJsBridge`].
    #[must_use]
    pub fn host_js_bridge(&self) -> &Arc<HostJsBridge> {
        &self.js
    }

    /// Updates the browser viewport size (primary screen dimensions).
    pub fn set_viewport(&self, width: u32, height: u32, scale_factor: f64) {
        self.inner.set_screens(vec![ScreenInfo {
            width: width.max(1),
            height: height.max(1),
            scale_factor: if scale_factor > 0.0 {
                scale_factor
            } else {
                1.0
            },
            ..ScreenInfo::default()
        }]);
    }

    /// Stages files uploaded by the browser user so the next `FileDialog` / `FileOpenService`
    /// returns them immediately without blocking the WASI worker.
    pub fn stage_selected_files(&self, files: Vec<SelectedFile>) {
        self.staged_files.write().extend(files);
    }

    /// Returns `true` if any window has a dirty framebuffer region waiting to be drained.
    #[must_use]
    pub fn has_dirty_frames(&self) -> bool {
        self.inner.has_dirty_frames()
    }

    /// Drains dirty RGBA8 window framebuffer patches for `<canvas>` blitting.
    pub fn take_dirty_frames(&self) -> Vec<WindowFrameUpdate> {
        self.inner.take_dirty_frames()
    }

    /// Returns metadata for all open windows in z-order.
    #[must_use]
    pub fn window_snapshots(&self) -> Vec<WindowMetaSnapshot> {
        self.inner.all_window_snapshots()
    }

    /// Returns `true` if any PCM/MIDI audio chunks are queued for host playback.
    #[must_use]
    pub fn has_pending_audio(&self) -> bool {
        self.audio.has_pending()
    }

    /// Drains queued PCM/MIDI audio chunks for browser `AudioContext` playback.
    pub fn take_audio_chunks(&self) -> Vec<AudioChunk> {
        self.audio.drain()
    }

    /// Drains outbound host requests (URL open, download, clipboard, beep, JS eval).
    pub fn take_host_requests(&self) -> Vec<HostRequest> {
        self.requests.lock().drain(..).collect()
    }
}

impl DisplayBackend for HostBridgeDisplayBackend {
    fn is_headful(&self) -> bool {
        true
    }

    fn screens(&self) -> Vec<ScreenInfo> {
        self.inner.screens()
    }

    fn create_window(&self, config: WindowConfig) -> Result<WindowId> {
        self.inner.create_window(config)
    }

    fn destroy_window(&self, window: WindowId) -> Result<()> {
        self.inner.destroy_window(window)
    }

    fn set_visible(&self, window: WindowId, visible: bool) -> Result<()> {
        self.inner.set_visible(window, visible)
    }

    fn set_bounds(&self, window: WindowId, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        self.inner.set_bounds(window, x, y, width, height)
    }

    fn geometry(&self, window: WindowId) -> Option<WindowGeometry> {
        self.inner.geometry(window)
    }

    fn set_title(&self, window: WindowId, title: &str) -> Result<()> {
        self.inner.set_title(window, title)
    }

    fn set_resizable(&self, window: WindowId, resizable: bool) -> Result<()> {
        self.inner.set_resizable(window, resizable)
    }

    fn set_decorated(&self, window: WindowId, decorated: bool) -> Result<()> {
        self.inner.set_decorated(window, decorated)
    }

    fn set_always_on_top(&self, window: WindowId, always_on_top: bool) -> Result<()> {
        self.inner.set_always_on_top(window, always_on_top)
    }

    fn set_state(&self, window: WindowId, state: WindowState) -> Result<()> {
        self.inner.set_state(window, state)
    }

    fn state(&self, window: WindowId) -> WindowState {
        self.inner.state(window)
    }

    fn set_min_max_size(
        &self,
        window: WindowId,
        min: Option<(u32, u32)>,
        max: Option<(u32, u32)>,
    ) -> Result<()> {
        self.inner.set_min_max_size(window, min, max)
    }

    fn set_icon(&self, window: WindowId, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
        self.inner.set_icon(window, width, height, rgba)
    }

    fn set_cursor(&self, window: WindowId, cursor: CursorKind) -> Result<()> {
        self.inner.set_cursor(window, cursor)
    }

    fn set_opacity(&self, window: WindowId, opacity: f32) -> Result<()> {
        self.inner.set_opacity(window, opacity)
    }

    fn focus_window(&self, window: WindowId) -> Result<()> {
        self.inner.focus_window(window)
    }

    fn to_front(&self, window: WindowId) -> Result<()> {
        self.inner.to_front(window)
    }

    fn to_back(&self, window: WindowId) -> Result<()> {
        self.inner.to_back(window)
    }

    fn focused_window(&self) -> Option<WindowId> {
        self.inner.focused_window()
    }

    fn window_list(&self) -> Vec<WindowId> {
        self.inner.window_list()
    }

    fn with_surface_mut(&self, window: WindowId, f: &mut dyn FnMut(&mut [u32], u32, u32)) -> bool {
        self.inner.with_surface_mut(window, f)
    }

    fn with_surface_mut_dirty(
        &self,
        window: WindowId,
        dirty: Option<Rect>,
        f: &mut dyn FnMut(&mut [u32], u32, u32),
    ) -> bool {
        self.inner.with_surface_mut_dirty(window, dirty, f)
    }

    fn with_surface(&self, window: WindowId, f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
        self.inner.with_surface(window, f)
    }

    fn mark_dirty(&self, window: WindowId, rect: Option<Rect>) {
        self.inner.mark_dirty(window, rect);
    }

    fn flush(&self, window: Option<WindowId>) {
        self.inner.flush(window);
    }

    fn poll_event(&self) -> Option<DisplayEvent> {
        self.inner.poll_event()
    }

    fn wait_event(&self, _timeout_ms: u64) -> Option<DisplayEvent> {
        // Never block the single-threaded WASI reactor thread; return immediately so Tokio yields.
        self.inner.poll_event()
    }

    fn push_event(&self, event: DisplayEvent) {
        self.inner.push_event(event);
    }

    fn wakeup(&self) {
        self.inner.wakeup();
    }

    fn event_notify(&self) -> Option<Arc<tokio::sync::Notify>> {
        self.inner.event_notify()
    }

    fn pointer_position(&self) -> (i32, i32) {
        self.inner.pointer_position()
    }

    fn modifier_state(&self) -> Modifiers {
        self.inner.modifier_state()
    }

    fn set_pointer_position(&self, x: i32, y: i32) -> Result<()> {
        self.inner.set_pointer_position(x, y)
    }

    fn capture_screen(&self, rect: Rect) -> Result<Vec<u32>> {
        self.inner.capture_screen(rect)
    }

    fn beep(&self) {
        self.inner.beep();
        self.requests.lock().push_back(HostRequest::Beep);
    }

    fn clipboard_get(&self) -> Option<ClipboardData> {
        self.inner.clipboard_get()
    }

    fn clipboard_set(&self, data: ClipboardData) -> Result<()> {
        if let ClipboardData::Text(text) = &data {
            self.requests
                .lock()
                .push_back(HostRequest::SetClipboardText { text: text.clone() });
        }
        self.inner.clipboard_set(data)
    }

    fn show_file_dialog(&self, request: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> {
        let mut staged = self.staged_files.write();
        if staged.is_empty() {
            return self.inner.show_file_dialog(request);
        }
        let files: Vec<SelectedFile> = staged.drain(..).collect();
        Ok(Some(files))
    }

    fn save_file_bytes(&self, filename: &str, bytes: &[u8]) -> Result<bool> {
        self.requests.lock().push_back(HostRequest::DownloadFile {
            filename: filename.to_string(),
            bytes: bytes.to_vec(),
        });
        Ok(true)
    }

    fn desktop_action(&self, action: DesktopAction) -> Result<bool> {
        match &action {
            DesktopAction::Browse(url) | DesktopAction::Mail(url) => {
                self.requests
                    .lock()
                    .push_back(HostRequest::OpenUrl { url: url.clone() });
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn tray_add(&self, config: TrayIconConfig) -> Result<u64> {
        self.inner.tray_add(config)
    }

    fn tray_update(&self, config: TrayIconConfig) -> Result<()> {
        self.inner.tray_update(config)
    }

    fn tray_remove(&self, id: u64) -> Result<()> {
        self.inner.tray_remove(id)
    }

    fn tray_notify(&self, id: u64, caption: &str, text: &str) -> Result<()> {
        self.inner.tray_notify(id, caption, text)?;
        self.requests.lock().push_back(HostRequest::Notify {
            caption: caption.to_string(),
            text: text.to_string(),
        });
        Ok(())
    }

    fn taskbar_set_badge(&self, badge: Option<&str>) -> Result<()> {
        self.inner.taskbar_set_badge(badge)
    }

    fn taskbar_set_progress(&self, value: Option<i32>) -> Result<()> {
        self.inner.taskbar_set_progress(value)
    }

    fn system_colors(&self) -> [u32; 26] {
        self.inner.system_colors()
    }

    fn js_bridge(&self) -> Option<Arc<dyn JsBridge>> {
        Some(self.js.clone())
    }

    fn audio_bridge(&self) -> Option<Arc<dyn AudioBridge>> {
        Some(self.audio.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_bridge_audio_and_js() -> Result<()> {
        let host = HostBridgeDisplayBackend::new(1024, 768);
        assert!(!host.has_pending_audio());

        let audio = host.audio_bridge().expect("audio bridge");
        // Empty slices are ignored.
        audio.write_pcm(1, 44_100, 2, &[]);
        audio.send_midi(&[]);
        assert!(!host.has_pending_audio());

        audio.write_pcm(1, 44_100, 2, &[0.25, -0.25]);
        audio.close_stream(1);
        audio.send_midi(&[0x90, 60, 100]);
        assert!(host.has_pending_audio());
        let chunks = host.take_audio_chunks();
        assert_eq!(chunks.len(), 3);
        assert!(!host.has_pending_audio());

        // Overflow ring buffer beyond MAX_AUDIO_CHUNKS drops oldest entries.
        for i in 0..i64::try_from(MAX_AUDIO_CHUNKS + 4).unwrap_or(260) {
            audio.close_stream(i);
        }
        let drained = host.take_audio_chunks();
        assert_eq!(drained.len(), MAX_AUDIO_CHUNKS);
        assert_eq!(
            drained.first(),
            Some(&AudioChunk::CloseStream { stream_id: 4 })
        );

        let js = host.js_bridge().expect("js bridge");
        let win = js.root_window()?;
        assert_eq!(
            js.get_member(win, "name")?,
            JsValue::String("ristretto-desktop".to_string())
        );
        assert_eq!(
            js.eval("window.location.href")?,
            JsValue::String("https://theseus-rs.github.io/ristretto/desktop/".to_string())
        );
        assert_eq!(
            js.eval("location.href")?,
            JsValue::String("https://theseus-rs.github.io/ristretto/desktop/".to_string())
        );
        assert_eq!(js.eval("1 + 1")?, JsValue::Undefined);
        js.eval("document.title = 'Applet Ready';")?;
        assert_eq!(
            js.eval("document.title")?,
            JsValue::String("Applet Ready".to_string())
        );

        let host_js = host.host_js_bridge();
        let obj = host_js.alloc_object();
        host_js.host_set_property(obj, "k".to_string(), JsValue::Number(42.0));
        assert_eq!(js.get_member(obj, "k")?, JsValue::Number(42.0));

        // Exercise all JsValue variants and handle targets in set_member and call.
        let values = [
            JsValue::String("s".to_string()),
            JsValue::Number(3.5),
            JsValue::Bool(true),
            JsValue::Null,
            JsValue::Undefined,
            JsValue::Object(obj),
        ];
        for (idx, handle) in [HostJsBridge::WINDOW_HANDLE, 2, 3, obj]
            .into_iter()
            .enumerate()
        {
            let val = values.get(idx % values.len()).cloned().expect("value");
            js.set_member(handle, "prop", val)?;
            assert_eq!(js.call(handle, "fn", &values)?, JsValue::Undefined);
        }
        for (idx, val) in values.iter().enumerate() {
            js.set_slot(obj, i32::try_from(idx).unwrap_or(0), val.clone())?;
            assert_eq!(js.get_slot(obj, i32::try_from(idx).unwrap_or(0))?, *val);
        }
        js.remove_member(obj, "k")?;
        assert_eq!(js.get_member(obj, "k")?, JsValue::Undefined);
        js.remove_member(9999, "missing")?;

        assert_ne!(host.take_host_requests(), Vec::new());
        Ok(())
    }

    #[test]
    fn test_host_bridge_window_and_surface_delegation() -> Result<()> {
        let host = HostBridgeDisplayBackend::new(800, 600);
        assert!(host.is_headful());
        assert_eq!(host.virtual_backend().screens().len(), 1);
        assert!(host.as_any().is::<HostBridgeDisplayBackend>());

        // Viewport updates with positive and non-positive scale factors.
        host.set_viewport(1280, 720, 2.0);
        let screens = host.screens();
        let primary = screens.first().expect("primary screen");
        assert_eq!(primary.width, 1280);
        assert!((primary.scale_factor - 2.0).abs() < f64::EPSILON);
        host.set_viewport(0, 0, -1.0);
        let fallback_screens = host.screens();
        let fallback = fallback_screens.first().expect("primary screen");
        assert_eq!((fallback.width, fallback.height), (1, 1));
        assert!((fallback.scale_factor - 1.0).abs() < f64::EPSILON);

        let win = host.create_window(WindowConfig {
            title: "Host Window".to_string(),
            x: 10,
            y: 20,
            width: 64,
            height: 48,
            visible: true,
            ..WindowConfig::default()
        })?;
        let win2 = host.create_window(WindowConfig {
            title: "Second".to_string(),
            x: 0,
            y: 0,
            width: 32,
            height: 32,
            visible: true,
            ..WindowConfig::default()
        })?;
        assert!(host.has_dirty_frames());
        assert_eq!(host.window_snapshots().len(), 2);
        assert_eq!(host.window_list().len(), 2);

        host.set_visible(win, false)?;
        host.set_visible(win, true)?;
        host.set_bounds(win, 5, 6, 80, 60)?;
        let geom = host.geometry(win).expect("geometry");
        assert_eq!((geom.x, geom.y, geom.width, geom.height), (5, 6, 80, 60));
        host.set_title(win, "Renamed")?;
        host.set_resizable(win, false)?;
        host.set_decorated(win, false)?;
        host.set_always_on_top(win, true)?;
        host.set_state(win, WindowState::Iconified)?;
        assert_eq!(host.state(win), WindowState::Iconified);
        host.set_state(win, WindowState::Normal)?;
        host.set_min_max_size(win, Some((10, 10)), Some((500, 500)))?;
        host.set_icon(win, 1, 1, &[255, 0, 0, 255])?;
        host.set_cursor(win, CursorKind::Hand)?;
        host.set_opacity(win, 0.8)?;
        host.focus_window(win)?;
        assert_eq!(host.focused_window(), Some(win));
        host.to_front(win2)?;
        host.to_back(win2)?;

        assert!(host.with_surface_mut(win, &mut |pixels, _, _| {
            pixels.fill(0xFF_11_22_33);
        }));
        assert!(host.with_surface_mut_dirty(
            win,
            Some(Rect::new(0, 0, 10, 10)),
            &mut |pixels, _, _| {
                if let Some(first) = pixels.first_mut() {
                    *first = 0xFF_AA_BB_CC;
                }
            }
        ));
        let mut read_first = 0;
        assert!(host.with_surface(win, &mut |pixels, _, _| {
            read_first = pixels.first().copied().unwrap_or(0);
        }));
        assert_eq!(read_first, 0xFF_AA_BB_CC);
        host.mark_dirty(win, Some(Rect::new(0, 0, 4, 4)));
        host.flush(Some(win));
        assert_ne!(host.take_dirty_frames(), Vec::new());

        host.destroy_window(win2)?;
        host.destroy_window(win)?;
        Ok(())
    }

    #[test]
    fn test_host_bridge_events_dialogs_and_requests() -> Result<()> {
        let host = HostBridgeDisplayBackend::new(800, 600);
        let win = host.create_window(WindowConfig {
            x: 5,
            y: 6,
            width: 80,
            height: 60,
            visible: true,
            ..WindowConfig::default()
        })?;

        // Event & pointer delegation.
        while host.poll_event().is_some() {}
        assert!(host.wait_event(10).is_none());
        host.push_event(DisplayEvent::Wakeup);
        assert!(matches!(host.wait_event(10), Some(DisplayEvent::Wakeup)));
        host.wakeup();
        assert!(matches!(host.poll_event(), Some(DisplayEvent::Wakeup)));
        assert!(host.event_notify().is_some());
        host.set_pointer_position(12, 14)?;
        assert_eq!(host.pointer_position(), (12, 14));
        assert_eq!(host.modifier_state(), Modifiers::empty());
        assert_eq!(host.capture_screen(Rect::new(5, 6, 4, 4))?.len(), 16);

        // Outbound host requests: beep, clipboard, save_file_bytes, desktop_action, tray, taskbar.
        host.beep();
        host.clipboard_set(ClipboardData::Text("hello".to_string()))?;
        assert_eq!(
            host.clipboard_get(),
            Some(ClipboardData::Text("hello".to_string()))
        );
        host.clipboard_set(ClipboardData::ImageRgba {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 255],
        })?;
        assert!(host.save_file_bytes("out.txt", b"abc")?);
        assert!(host.desktop_action(DesktopAction::Browse("https://example.com".to_string()))?);
        assert!(host.desktop_action(DesktopAction::Mail("mailto:a@b.c".to_string()))?);
        assert!(!host.desktop_action(DesktopAction::Open("/tmp/x".to_string()))?);

        // File dialog: unstaged delegates to inner (None), staged drains and returns files.
        assert_eq!(host.show_file_dialog(FileDialogRequest::default())?, None);
        host.stage_selected_files(vec![SelectedFile {
            name: "demo.txt".to_string(),
            path: None,
            bytes: Some(b"hi".to_vec()),
        }]);
        let picked = host
            .show_file_dialog(FileDialogRequest::default())?
            .expect("staged files");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked.first().map(|f| f.name.as_str()), Some("demo.txt"));

        let tray_id = host.tray_add(TrayIconConfig {
            id: 0,
            tooltip: String::new(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
        })?;
        host.tray_update(TrayIconConfig {
            id: tray_id,
            tooltip: "Updated".to_string(),
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
        })?;
        host.tray_notify(tray_id, "Cap", "Msg")?;
        host.tray_remove(tray_id)?;
        host.taskbar_set_badge(Some("3"))?;
        host.taskbar_set_progress(Some(50))?;
        assert_eq!(host.system_colors().len(), 26);

        let requests = host.take_host_requests();
        assert!(requests.contains(&HostRequest::Beep));
        assert!(requests.contains(&HostRequest::SetClipboardText {
            text: "hello".to_string()
        }));
        assert!(requests.contains(&HostRequest::DownloadFile {
            filename: "out.txt".to_string(),
            bytes: b"abc".to_vec(),
        }));
        assert!(requests.contains(&HostRequest::OpenUrl {
            url: "https://example.com".to_string()
        }));
        assert!(requests.contains(&HostRequest::OpenUrl {
            url: "mailto:a@b.c".to_string()
        }));
        assert!(requests.contains(&HostRequest::Notify {
            caption: "Cap".to_string(),
            text: "Msg".to_string(),
        }));

        host.destroy_window(win)?;
        Ok(())
    }
}
