//! Native desktop [`DisplayBackend`] backed by `winit` and `wgpu`.
//!
//! Provides GPU-accelerated texture presentation on X11/Wayland, macOS `AppKit`, and Windows
//! Win32, plus `arboard` clipboard, `rfd` native file dialogs, and `open` desktop actions.
//!
//! ## macOS Main-Thread Model
//!
//! `AppKit` requires `winit::EventLoop` to run on the process main thread. Callers such as
//! `ristretto_java` or `examples/swingset` use [`run_with_native_gui`], which parks the main
//! thread lazily until either:
//! - the JVM workload completes (zero GUI initialization for CLI programs), OR
//! - the first AWT/Swing window is created (starts the `winit` + `wgpu` event loop on the main
//!   thread until shutdown).
//!
//! On Linux and Windows, embedders that do not control `main()` can also construct
//! [`NativeDisplayBackend::new_background`], which runs `winit` on a dedicated GUI thread.

use crate::keycodes;
use crate::virtual_backend::{VirtualDisplayBackend, monotonic_millis};
use ahash::AHashMap;
use parking_lot::{Condvar, Mutex, RwLock};
use ristretto_types::{
    AudioBridge, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
    FileDialogMode, FileDialogRequest, JsBridge, Modifiers, MouseButton, Rect, Result, ScreenInfo,
    SelectedFile, TrayIconConfig, WindowConfig, WindowGeometry, WindowId, WindowState,
};
use std::any::Any;
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
#[cfg(not(target_os = "macos"))]
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::warn;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, MouseButton as WinitMouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, PhysicalKey};
use winit::window::{
    CursorIcon, Fullscreen, Icon, Window, WindowAttributes, WindowId as WinitWindowId,
};

/// Fullscreen triangle WGSL shader that samples the ARGB->RGBA framebuffer texture.
const BLIT_WGSL: &str = "
struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0),
    );
    var out: VertexOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@group(0) @binding(0) var fb_tex: texture_2d<f32>;
@group(0) @binding(1) var fb_sampler: sampler;

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let raw = textureSample(fb_tex, fb_sampler, in.uv);
    return vec4<f32>(raw.b, raw.g, raw.r, raw.a);
}
";

#[derive(Debug)]
enum NativeCommand {
    CreateWindow {
        id: WindowId,
        config: WindowConfig,
    },
    DestroyWindow {
        id: WindowId,
    },
    SetVisible {
        id: WindowId,
        visible: bool,
    },
    SetBounds {
        id: WindowId,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    SetTitle {
        id: WindowId,
        title: String,
    },
    SetResizable {
        id: WindowId,
        resizable: bool,
    },
    SetDecorated {
        id: WindowId,
        decorated: bool,
    },
    SetAlwaysOnTop {
        id: WindowId,
        always_on_top: bool,
    },
    SetState {
        id: WindowId,
        state: WindowState,
    },
    SetMinMax {
        id: WindowId,
        min: Option<(u32, u32)>,
        max: Option<(u32, u32)>,
    },
    SetIcon {
        id: WindowId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    SetCursor {
        id: WindowId,
        cursor: CursorKind,
    },
    Focus {
        id: WindowId,
    },
    Flush {
        id: Option<WindowId>,
    },
    Shutdown,
}

#[derive(Debug)]
struct CommandHub {
    queue: Mutex<VecDeque<NativeCommand>>,
    wake: Condvar,
    proxy: RwLock<Option<EventLoopProxy<NativeCommand>>>,
    gui_requested: AtomicBool,
    finished: AtomicBool,
    flush_pending: AtomicBool,
    #[cfg(not(target_os = "macos"))]
    lazy_background: Mutex<Option<(Weak<VirtualDisplayBackend>, Weak<Self>)>>,
}

impl CommandHub {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            proxy: RwLock::new(None),
            gui_requested: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            flush_pending: AtomicBool::new(false),
            #[cfg(not(target_os = "macos"))]
            lazy_background: Mutex::new(None),
        }
    }

    fn send(self: &Arc<Self>, cmd: NativeCommand) {
        if matches!(cmd, NativeCommand::Flush { .. }) {
            // Coalesce burst flush notifications into a single in-flight redraw request so
            // hundreds of primitive draw calls never flood the winit event loop.
            if !self.gui_requested.load(Ordering::Acquire)
                || self.flush_pending.swap(true, Ordering::AcqRel)
            {
                return;
            }
        }
        let activates_gui = match &cmd {
            NativeCommand::SetVisible { visible: true, .. } => true,
            NativeCommand::CreateWindow { config, .. } => config.visible,
            _ => false,
        };
        if activates_gui {
            self.gui_requested.store(true, Ordering::Release);
        }
        if matches!(cmd, NativeCommand::Shutdown) {
            self.finished.store(true, Ordering::Release);
            #[cfg(not(target_os = "macos"))]
            {
                *self.lazy_background.lock() = None;
            }
        }
        if let Some(proxy) = self.proxy.read().as_ref() {
            let _ = proxy.send_event(cmd);
            return;
        }
        self.queue.lock().push_back(cmd);
        #[cfg(not(target_os = "macos"))]
        if activates_gui
            && !self.finished.load(Ordering::Acquire)
            && let Some((weak_inner, weak_hub)) = self.lazy_background.lock().take()
            && let (Some(inner), Some(hub)) = (weak_inner.upgrade(), weak_hub.upgrade())
        {
            let handle = NativeGuiHandle { inner, hub };
            if let Err(error) = std::thread::Builder::new()
                .name("ristretto-gui".to_string())
                .spawn(move || {
                    handle.run_event_loop_any_thread();
                })
            {
                warn!("Failed to spawn lazy GUI event loop thread: {error}");
            }
        }
        if activates_gui || self.finished.load(Ordering::Acquire) {
            self.wake.notify_all();
        }
    }

    fn clear_flush_pending(&self) {
        self.flush_pending.store(false, Ordering::Release);
    }

    fn attach_proxy(&self, proxy: &EventLoopProxy<NativeCommand>) {
        *self.proxy.write() = Some(proxy.clone());
        let pending: Vec<NativeCommand> = self.queue.lock().drain(..).collect();
        for cmd in pending {
            let _ = proxy.send_event(cmd);
        }
    }

    /// Parks the main thread until either a GUI window is requested or the workload finishes.
    /// Returns `true` if the native event loop should start, `false` if the workload exited
    /// without opening any windows.
    fn wait_for_activation(&self) -> bool {
        let mut guard = self.queue.lock();
        while !self.gui_requested.load(Ordering::Acquire) && !self.finished.load(Ordering::Acquire)
        {
            self.wake.wait(&mut guard);
        }
        self.gui_requested.load(Ordering::Acquire) && !self.finished.load(Ordering::Acquire)
    }
}

/// Native desktop [`DisplayBackend`] backed by `winit` + `wgpu` and host OS integrations.
pub struct NativeDisplayBackend {
    inner: Arc<VirtualDisplayBackend>,
    hub: Arc<CommandHub>,
    headful: bool,
}

impl fmt::Debug for NativeDisplayBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeDisplayBackend")
            .field("headful", &self.headful)
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl NativeDisplayBackend {
    /// Creates a new [`NativeDisplayBackend`] paired with a [`NativeGuiHandle`] driven by
    /// [`run_with_native_gui`].
    #[must_use]
    pub fn new() -> (Arc<Self>, NativeGuiHandle) {
        let headful = crate::detect_native_desktop_environment();
        let inner = Arc::new(VirtualDisplayBackend::default());
        let hub = Arc::new(CommandHub::new());
        let hub_for_flush = hub.clone();
        inner.set_flush_callback(Arc::new(move |win| {
            hub_for_flush.send(NativeCommand::Flush { id: win });
        }));
        let backend = Arc::new(Self {
            inner: inner.clone(),
            hub: hub.clone(),
            headful,
        });
        let handle = NativeGuiHandle { inner, hub };
        (backend, handle)
    }

    /// Creates a native backend running its `winit` + `wgpu` event loop on a dedicated background
    /// thread (supported on Linux and Windows; on macOS prefer [`run_with_native_gui`]).
    ///
    /// # Errors
    /// Returns an error if the platform requires main-thread event-loop ownership (macOS).
    pub fn new_background() -> Result<Arc<Self>> {
        #[cfg(target_os = "macos")]
        {
            Err(ristretto_types::Error::InternalError(
                "macOS requires running the GUI event loop on the main thread via run_with_native_gui"
                    .to_string(),
            ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let (backend, handle) = Self::new();
            if backend.headful {
                // Defer spawning the native GUI thread until a visible window is actually
                // requested so headless/CLI workloads incur zero background-thread overhead.
                *backend.hub.lazy_background.lock() =
                    Some((Arc::downgrade(&handle.inner), Arc::downgrade(&handle.hub)));
            }
            Ok(backend)
        }
    }

    /// Signals the native event loop to shut down cleanly.
    pub fn shutdown(&self) {
        self.hub.send(NativeCommand::Shutdown);
        self.inner.wakeup();
    }

    /// Returns the underlying [`VirtualDisplayBackend`] framebuffer & compositor.
    #[must_use]
    pub fn virtual_backend(&self) -> &Arc<VirtualDisplayBackend> {
        &self.inner
    }
}

impl Drop for NativeDisplayBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Main-thread handle paired with a [`NativeDisplayBackend`].
#[derive(Debug)]
pub struct NativeGuiHandle {
    inner: Arc<VirtualDisplayBackend>,
    hub: Arc<CommandHub>,
}

impl NativeGuiHandle {
    /// Runs the `winit` + `wgpu` event loop on the calling (main) thread if a window is opened.
    pub fn run_until_shutdown(self) {
        if !self.hub.wait_for_activation() {
            return;
        }
        let Ok(event_loop) = EventLoop::<NativeCommand>::with_user_event().build() else {
            warn!("Failed to initialize native winit event loop");
            return;
        };
        event_loop.set_control_flow(ControlFlow::Wait);
        self.hub.attach_proxy(&event_loop.create_proxy());
        let mut app = WgpuApp::new(self.inner, self.hub);
        if let Err(error) = event_loop.run_app(&mut app) {
            warn!("Native GUI event loop exited with error: {error}");
        }
    }

    #[cfg(all(not(target_os = "macos"), not(target_family = "wasm")))]
    fn run_event_loop_any_thread(self) {
        let mut builder = EventLoop::<NativeCommand>::with_user_event();
        #[cfg(any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        {
            use winit::platform::wayland::EventLoopBuilderExtWayland;
            use winit::platform::x11::EventLoopBuilderExtX11;
            EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
            EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
        }
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::EventLoopBuilderExtWindows;
            EventLoopBuilderExtWindows::with_any_thread(&mut builder, true);
        }
        let Ok(event_loop) = builder.build() else {
            warn!("Failed to initialize background winit event loop");
            return;
        };
        event_loop.set_control_flow(ControlFlow::Wait);
        self.hub.attach_proxy(&event_loop.create_proxy());
        let mut app = WgpuApp::new(self.inner, self.hub);
        if let Err(error) = event_loop.run_app(&mut app) {
            warn!("Background GUI event loop exited with error: {error}");
        }
    }
}

/// Runs a JVM closure on a worker thread while keeping the OS main thread ready to lazily host
/// the `winit` + `wgpu` event loop (required on macOS `AppKit`, and optimal on Linux/Windows).
///
/// If the closure never creates an AWT/Swing window, no GUI toolkit is ever initialized and the
/// result of `work` is returned directly.
///
/// # Panics
///
/// Panics if the `ristretto-main` worker thread cannot be spawned, or resumes any panic raised by
/// `work`.
pub fn run_with_native_gui<R, F>(work: F) -> R
where
    R: Send + 'static,
    F: FnOnce(Arc<NativeDisplayBackend>) -> R + Send + 'static,
{
    let (backend, handle) = NativeDisplayBackend::new();
    let worker = std::thread::Builder::new()
        .name("ristretto-main".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let result = work(backend.clone());
            backend.shutdown();
            result
        });
    #[expect(
        clippy::expect_used,
        reason = "spawning the VM worker thread is required to drive the GUI"
    )]
    let join_handle = worker.expect("failed to spawn ristretto-main thread");
    handle.run_until_shutdown();
    match join_handle.join() {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

impl DisplayBackend for NativeDisplayBackend {
    fn is_headful(&self) -> bool {
        self.headful
    }

    fn needs_shutdown(&self) -> bool {
        self.hub.gui_requested.load(Ordering::Acquire)
    }

    fn screens(&self) -> Vec<ScreenInfo> {
        self.inner.screens()
    }

    fn create_window(&self, config: WindowConfig) -> Result<WindowId> {
        if !self.headful {
            return Err(ristretto_types::JavaError::HeadlessException(
                "No display available".to_string(),
            )
            .into());
        }
        let id = self.inner.create_window(config.clone())?;
        self.hub.send(NativeCommand::CreateWindow { id, config });
        Ok(id)
    }

    fn destroy_window(&self, window: WindowId) -> Result<()> {
        self.inner.destroy_window(window)?;
        self.hub.send(NativeCommand::DestroyWindow { id: window });
        Ok(())
    }

    fn set_visible(&self, window: WindowId, visible: bool) -> Result<()> {
        self.inner.set_visible(window, visible)?;
        self.hub.send(NativeCommand::SetVisible {
            id: window,
            visible,
        });
        Ok(())
    }

    fn set_bounds(&self, window: WindowId, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        self.inner.set_bounds(window, x, y, width, height)?;
        self.hub.send(NativeCommand::SetBounds {
            id: window,
            x,
            y,
            width,
            height,
        });
        Ok(())
    }

    fn geometry(&self, window: WindowId) -> Option<WindowGeometry> {
        self.inner.geometry(window)
    }

    fn set_title(&self, window: WindowId, title: &str) -> Result<()> {
        self.inner.set_title(window, title)?;
        self.hub.send(NativeCommand::SetTitle {
            id: window,
            title: title.to_string(),
        });
        Ok(())
    }

    fn set_resizable(&self, window: WindowId, resizable: bool) -> Result<()> {
        self.inner.set_resizable(window, resizable)?;
        self.hub.send(NativeCommand::SetResizable {
            id: window,
            resizable,
        });
        Ok(())
    }

    fn set_decorated(&self, window: WindowId, decorated: bool) -> Result<()> {
        self.inner.set_decorated(window, decorated)?;
        self.hub.send(NativeCommand::SetDecorated {
            id: window,
            decorated,
        });
        Ok(())
    }

    fn set_always_on_top(&self, window: WindowId, always_on_top: bool) -> Result<()> {
        self.inner.set_always_on_top(window, always_on_top)?;
        self.hub.send(NativeCommand::SetAlwaysOnTop {
            id: window,
            always_on_top,
        });
        Ok(())
    }

    fn set_state(&self, window: WindowId, state: WindowState) -> Result<()> {
        self.inner.set_state(window, state)?;
        self.hub.send(NativeCommand::SetState { id: window, state });
        Ok(())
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
        self.inner.set_min_max_size(window, min, max)?;
        self.hub.send(NativeCommand::SetMinMax {
            id: window,
            min,
            max,
        });
        Ok(())
    }

    fn set_icon(&self, window: WindowId, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
        self.inner.set_icon(window, width, height, rgba)?;
        self.hub.send(NativeCommand::SetIcon {
            id: window,
            width,
            height,
            rgba: rgba.to_vec(),
        });
        Ok(())
    }

    fn set_cursor(&self, window: WindowId, cursor: CursorKind) -> Result<()> {
        self.inner.set_cursor(window, cursor)?;
        self.hub
            .send(NativeCommand::SetCursor { id: window, cursor });
        Ok(())
    }

    fn set_opacity(&self, window: WindowId, opacity: f32) -> Result<()> {
        self.inner.set_opacity(window, opacity)
    }

    fn focus_window(&self, window: WindowId) -> Result<()> {
        self.inner.focus_window(window)?;
        self.hub.send(NativeCommand::Focus { id: window });
        Ok(())
    }

    fn to_front(&self, window: WindowId) -> Result<()> {
        self.inner.to_front(window)?;
        self.hub.send(NativeCommand::Focus { id: window });
        Ok(())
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
        self.hub.send(NativeCommand::Flush { id: window });
    }

    fn poll_event(&self) -> Option<DisplayEvent> {
        self.inner.poll_event()
    }

    fn wait_event(&self, timeout_ms: u64) -> Option<DisplayEvent> {
        self.inner.wait_event(timeout_ms)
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
    }

    fn clipboard_get(&self) -> Option<ClipboardData> {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Ok(text) = cb.get_text() {
                return Some(ClipboardData::Text(text));
            }
            if let Ok(img) = cb.get_image() {
                let width = u32::try_from(img.width).unwrap_or(0);
                let height = u32::try_from(img.height).unwrap_or(0);
                if width > 0 && height > 0 {
                    return Some(ClipboardData::ImageRgba {
                        width,
                        height,
                        pixels: img.bytes.into_owned(),
                    });
                }
            }
        }
        self.inner.clipboard_get()
    }

    fn clipboard_set(&self, data: ClipboardData) -> Result<()> {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            match &data {
                ClipboardData::Text(text) => {
                    let _ = cb.set_text(text.clone());
                }
                ClipboardData::ImageRgba {
                    width,
                    height,
                    pixels,
                } => {
                    let _ = cb.set_image(arboard::ImageData {
                        width: *width as usize,
                        height: *height as usize,
                        bytes: std::borrow::Cow::Borrowed(pixels),
                    });
                }
                _ => {}
            }
        }
        self.inner.clipboard_set(data)
    }

    fn show_file_dialog(&self, request: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> {
        let mut dialog = rfd::FileDialog::new();
        if !request.title.is_empty() {
            dialog = dialog.set_title(&request.title);
        }
        if let Some(dir) = &request.directory {
            dialog = dialog.set_directory(dir);
        }
        if let Some(file) = &request.default_file {
            dialog = dialog.set_file_name(file);
        }
        for (label, exts) in &request.filters {
            let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
            dialog = dialog.add_filter(label, &ext_refs);
        }
        let paths: Option<Vec<std::path::PathBuf>> = match request.mode {
            FileDialogMode::Open => dialog.pick_file().map(|p| vec![p]),
            FileDialogMode::OpenMultiple => dialog.pick_files(),
            FileDialogMode::Save => dialog.save_file().map(|p| vec![p]),
            FileDialogMode::Directory => dialog.pick_folder().map(|p| vec![p]),
        };
        Ok(paths.map(|list| {
            list.into_iter()
                .map(|p| SelectedFile {
                    name: p
                        .file_name()
                        .map_or_default(|n| n.to_string_lossy().into_owned()),
                    path: Some(p.to_string_lossy().into_owned()),
                    bytes: None,
                })
                .collect()
        }))
    }

    fn desktop_action(&self, action: DesktopAction) -> Result<bool> {
        let target = match action {
            DesktopAction::Browse(u)
            | DesktopAction::Open(u)
            | DesktopAction::Edit(u)
            | DesktopAction::Print(u)
            | DesktopAction::Mail(u) => u,
        };
        Ok(open::that_detached(target).is_ok())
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
        self.inner.tray_notify(id, caption, text)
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
        self.inner.js_bridge()
    }

    fn audio_bridge(&self) -> Option<Arc<dyn AudioBridge>> {
        self.inner.audio_bridge()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct PendingWindowState {
    config: WindowConfig,
    state: WindowState,
    min_size: Option<(u32, u32)>,
    max_size: Option<(u32, u32)>,
    icon: Option<(u32, u32, Vec<u8>)>,
    cursor: CursorKind,
}

impl PendingWindowState {
    const fn new(config: WindowConfig) -> Self {
        Self {
            config,
            state: WindowState::Normal,
            min_size: None,
            max_size: None,
            icon: None,
            cursor: CursorKind::Default,
        }
    }
}

struct GpuWindowState {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    tex_width: u32,
    tex_height: u32,
    tex_initialized: bool,
    win_origin: (i32, i32),
    scale_factor: f64,
    rgba_scratch: Vec<u8>,
}

struct GpuContext {
    instance: wgpu::Instance,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter: wgpu::Adapter,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
}

impl GpuContext {
    fn new_for_surface(instance: wgpu::Instance, surface: &wgpu::Surface<'static>) -> Option<Self> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .or_else(|_| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(surface),
                force_fallback_adapter: true,
                apply_limit_buckets: false,
            }))
        })
        .ok()?;

        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;

        let caps = surface.get_capabilities(&adapter);
        let format = select_surface_format(&caps.formats)?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ristretto-gui-blit"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ristretto-gui-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ristretto-gui-pl"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ristretto-gui-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ristretto-gui-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Some(Self {
            instance,
            device,
            queue,
            adapter,
            pipeline,
            bind_group_layout,
            sampler,
            format,
        })
    }

    fn create_fb_texture(&self, width: u32, height: u32) -> (wgpu::Texture, wgpu::BindGroup) {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ristretto-gui-fb"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ristretto-gui-bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        (texture, bind_group)
    }
}

struct WgpuApp {
    virtual_backend: Arc<VirtualDisplayBackend>,
    hub: Arc<CommandHub>,
    gpu: Option<GpuContext>,
    pending: AHashMap<WindowId, PendingWindowState>,
    windows: AHashMap<WindowId, GpuWindowState>,
    winit_to_id: AHashMap<WinitWindowId, WindowId>,
    current_modifiers: Modifiers,
    pointer_pos: (i32, i32),
}

impl WgpuApp {
    fn new(virtual_backend: Arc<VirtualDisplayBackend>, hub: Arc<CommandHub>) -> Self {
        Self {
            virtual_backend,
            hub,
            gpu: None,
            pending: AHashMap::new(),
            windows: AHashMap::new(),
            winit_to_id: AHashMap::new(),
            current_modifiers: Modifiers::empty(),
            pointer_pos: (0, 0),
        }
    }

    fn build_window_attributes(pending: &PendingWindowState) -> WindowAttributes {
        let cfg = &pending.config;
        let mut attrs = WindowAttributes::default()
            .with_title(cfg.title.clone())
            .with_inner_size(LogicalSize::new(
                f64::from(cfg.width.max(1)),
                f64::from(cfg.height.max(1)),
            ))
            .with_position(LogicalPosition::new(f64::from(cfg.x), f64::from(cfg.y)))
            .with_resizable(cfg.resizable)
            .with_decorations(cfg.decorated)
            .with_visible(true)
            .with_transparent(cfg.transparent);
        if cfg.always_on_top {
            attrs = attrs.with_window_level(winit::window::WindowLevel::AlwaysOnTop);
        }
        if let Some((mw, mh)) = pending.min_size {
            attrs = attrs.with_min_inner_size(LogicalSize::new(f64::from(mw), f64::from(mh)));
        }
        if let Some((mw, mh)) = pending.max_size {
            attrs = attrs.with_max_inner_size(LogicalSize::new(f64::from(mw), f64::from(mh)));
        }
        if let Some((iw, ih, rgba)) = &pending.icon
            && let Ok(win_icon) = Icon::from_rgba(rgba.clone(), *iw, *ih)
        {
            attrs = attrs.with_window_icon(Some(win_icon));
        }
        attrs
    }

    fn surface_config_for(
        gpu: &GpuContext,
        surface: &wgpu::Surface<'static>,
        surf_w: u32,
        surf_h: u32,
        transparent: bool,
    ) -> wgpu::SurfaceConfiguration {
        let caps = surface.get_capabilities(&gpu.adapter);
        let alpha_mode = select_alpha_mode(&caps.alpha_modes, transparent);
        let present_mode = select_present_mode(&caps.present_modes);
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: gpu.format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: surf_w,
            height: surf_h,
            present_mode,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        }
    }

    fn realize_native_window(&mut self, event_loop: &ActiveEventLoop, id: WindowId) {
        if self.windows.contains_key(&id) {
            return;
        }
        let Some(pending) = self.pending.get(&id) else {
            return;
        };
        let attrs = Self::build_window_attributes(pending);
        let cfg = pending.config.clone();
        let cursor = pending.cursor;
        let win_state = pending.state;

        let Ok(window) = event_loop.create_window(attrs) else {
            warn!("Failed to create native window {id:?}");
            return;
        };
        window.set_cursor(map_cursor(cursor));
        let window = Arc::new(window);
        let winit_id = window.id();
        let scale_factor = window.scale_factor();
        let win_origin = window.inner_position().ok().map_or((cfg.x, cfg.y), |p| {
            #[expect(clippy::cast_possible_truncation)]
            let ox = (f64::from(p.x) / scale_factor).round() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let oy = (f64::from(p.y) / scale_factor).round() as i32;
            (ox, oy)
        });
        let phys = window.inner_size();
        let surf_w = phys.width.max(1);
        let surf_h = phys.height.max(1);

        let surface = if let Some(gpu) = &self.gpu {
            gpu.instance.create_surface(window.clone()).ok()
        } else {
            let instance = wgpu::Instance::default();
            let surface = instance.create_surface(window.clone()).ok();
            if let Some(s) = &surface {
                self.gpu = GpuContext::new_for_surface(instance, s);
            }
            surface
        };

        let Some(surface) = surface else {
            warn!("Failed to create wgpu surface for window {id:?}");
            return;
        };
        let Some(gpu) = &self.gpu else {
            warn!("Failed to initialize wgpu device for window {id:?}");
            return;
        };

        let config = Self::surface_config_for(gpu, &surface, surf_w, surf_h, cfg.transparent);
        surface.configure(&gpu.device, &config);

        let fb_w = cfg.width.max(1);
        let fb_h = cfg.height.max(1);
        let (texture, bind_group) = gpu.create_fb_texture(fb_w, fb_h);
        self.winit_to_id.insert(winit_id, id);
        self.windows.insert(
            id,
            GpuWindowState {
                window: window.clone(),
                surface,
                config,
                texture,
                bind_group,
                tex_width: fb_w,
                tex_height: fb_h,
                tex_initialized: false,
                win_origin,
                scale_factor,
                rgba_scratch: Vec::with_capacity((fb_w as usize) * (fb_h as usize) * 4),
            },
        );
        if win_state != WindowState::Normal {
            self.apply_window_state(id, win_state);
        }
        window.request_redraw();
    }

    fn upload_dirty_texture(
        virtual_backend: &VirtualDisplayBackend,
        gpu: &GpuContext,
        state: &mut GpuWindowState,
        id: WindowId,
    ) -> bool {
        let geom_matches = virtual_backend.geometry(id).is_some_and(|g| {
            g.width.max(1) == state.tex_width && g.height.max(1) == state.tex_height
        });
        let force_full = !state.tex_initialized || !geom_matches;

        let Some((fb_w, fb_h, dirty)) =
            virtual_backend.take_dirty_bgra_patch(id, force_full, &mut state.rgba_scratch)
        else {
            return state.tex_initialized;
        };

        let (origin_x, origin_y, patch_w, patch_h) = if state.tex_width != fb_w
            || state.tex_height != fb_h
        {
            let (texture, bind_group) = gpu.create_fb_texture(fb_w, fb_h);
            state.texture = texture;
            state.bind_group = bind_group;
            state.tex_width = fb_w;
            state.tex_height = fb_h;
            if dirty.x != 0 || dirty.y != 0 || dirty.width != fb_w || dirty.height != fb_h {
                let _ = virtual_backend.take_dirty_bgra_patch(id, true, &mut state.rgba_scratch);
            }
            (0u32, 0u32, fb_w, fb_h)
        } else {
            (
                u32::try_from(dirty.x.max(0)).unwrap_or(0),
                u32::try_from(dirty.y.max(0)).unwrap_or(0),
                dirty.width,
                dirty.height,
            )
        };

        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &state.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: origin_x,
                    y: origin_y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &state.rgba_scratch,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(patch_w * 4),
                rows_per_image: Some(patch_h),
            },
            wgpu::Extent3d {
                width: patch_w,
                height: patch_h,
                depth_or_array_layers: 1,
            },
        );
        state.tex_initialized = true;
        true
    }

    fn present_window(&mut self, id: WindowId) {
        if !self.virtual_backend.is_window_visible(id) {
            return;
        }
        let Some(gpu) = &self.gpu else {
            return;
        };
        let Some(state) = self.windows.get_mut(&id) else {
            return;
        };
        if !Self::upload_dirty_texture(&self.virtual_backend, gpu, state, id) {
            return;
        }

        let frame = match state.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                state.surface.configure(&gpu.device, &state.config);
                return;
            }
            _ => return,
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ristretto-gui-enc"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ristretto-gui-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&gpu.pipeline);
            pass.set_bind_group(0, &state.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(std::iter::once(encoder.finish()));
        gpu.queue.present(frame);
    }

    fn apply_window_bounds(&self, id: WindowId, x: i32, y: i32, width: u32, height: u32) {
        if let Some(state) = self.windows.get(&id) {
            state
                .window
                .set_outer_position(LogicalPosition::new(f64::from(x), f64::from(y)));
            let _ = state.window.request_inner_size(LogicalSize::new(
                f64::from(width.max(1)),
                f64::from(height.max(1)),
            ));
        }
    }

    fn apply_window_state(&self, id: WindowId, state: WindowState) {
        if let Some(win) = self.windows.get(&id) {
            match state {
                WindowState::Normal => {
                    win.window.set_fullscreen(None);
                    win.window.set_minimized(false);
                    win.window.set_maximized(false);
                }
                WindowState::Iconified => {
                    win.window.set_minimized(true);
                }
                WindowState::MaximizedHoriz
                | WindowState::MaximizedVert
                | WindowState::MaximizedBoth => {
                    win.window.set_maximized(true);
                }
                WindowState::Fullscreen => {
                    win.window
                        .set_fullscreen(Some(Fullscreen::Borderless(None)));
                }
            }
        }
    }

    fn request_redraw(&self, id: Option<WindowId>) {
        if let Some(target) = id {
            if let Some(state) = self.windows.get(&target) {
                state.window.request_redraw();
            }
        } else {
            for state in self.windows.values() {
                state.window.request_redraw();
            }
        }
    }

    fn apply_pending_command(&mut self, event: &NativeCommand) {
        match event {
            NativeCommand::CreateWindow { id, config } => {
                self.pending
                    .insert(*id, PendingWindowState::new(config.clone()));
            }
            NativeCommand::DestroyWindow { id } => {
                self.pending.remove(id);
                if let Some(state) = self.windows.remove(id) {
                    self.winit_to_id.remove(&state.window.id());
                }
            }
            NativeCommand::SetVisible { id, visible } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.config.visible = *visible;
                }
            }
            NativeCommand::SetBounds {
                id,
                x,
                y,
                width,
                height,
            } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.config.x = *x;
                    pending.config.y = *y;
                    pending.config.width = (*width).max(1);
                    pending.config.height = (*height).max(1);
                }
            }
            NativeCommand::SetTitle { id, title } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.config.title.clone_from(title);
                }
            }
            NativeCommand::SetResizable { id, resizable } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.config.resizable = *resizable;
                }
            }
            NativeCommand::SetDecorated { id, decorated } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.config.decorated = *decorated;
                }
            }
            NativeCommand::SetAlwaysOnTop { id, always_on_top } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.config.always_on_top = *always_on_top;
                }
            }
            NativeCommand::SetState { id, state } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.state = *state;
                }
            }
            NativeCommand::SetMinMax { id, min, max } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.min_size = *min;
                    pending.max_size = *max;
                }
            }
            NativeCommand::SetIcon {
                id,
                width,
                height,
                rgba,
            } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.icon = Some((*width, *height, rgba.clone()));
                }
            }
            NativeCommand::SetCursor { id, cursor } => {
                if let Some(pending) = self.pending.get_mut(id) {
                    pending.cursor = *cursor;
                }
            }
            NativeCommand::Flush { .. } => {
                self.hub.clear_flush_pending();
            }
            NativeCommand::Shutdown => {
                self.pending.clear();
                self.windows.clear();
                self.winit_to_id.clear();
            }
            NativeCommand::Focus { .. } => {}
        }
    }

    fn handle_moved(&mut self, id: WindowId, phys_x: i32, phys_y: i32, scale: f64) {
        #[expect(clippy::cast_possible_truncation)]
        let x = (f64::from(phys_x) / scale).round() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let y = (f64::from(phys_y) / scale).round() as i32;
        if let Some(state) = self.windows.get_mut(&id) {
            state.win_origin = (x, y);
        }
        self.virtual_backend.notify_host_move(id, x, y);
    }

    fn handle_modifiers_changed(&mut self, st: winit::keyboard::ModifiersState) {
        let mut m =
            self.current_modifiers & (Modifiers::BUTTON1 | Modifiers::BUTTON2 | Modifiers::BUTTON3);
        if st.shift_key() {
            m |= Modifiers::SHIFT;
        }
        if st.control_key() {
            m |= Modifiers::CTRL;
        }
        if st.alt_key() {
            m |= Modifiers::ALT;
        }
        if st.super_key() {
            m |= Modifiers::META;
        }
        self.current_modifiers = m;
    }

    fn handle_cursor_moved(
        &mut self,
        id: WindowId,
        pos_x: f64,
        pos_y: f64,
        scale: f64,
        win_origin: (i32, i32),
    ) {
        #[expect(clippy::cast_possible_truncation)]
        let x = (pos_x / scale).round() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let y = (pos_y / scale).round() as i32;
        self.pointer_pos = (x, y);
        self.virtual_backend.push_event(DisplayEvent::MouseMoved {
            window: id,
            x,
            y,
            screen_x: win_origin.0 + x,
            screen_y: win_origin.1 + y,
            modifiers: self.current_modifiers,
            timestamp_ms: monotonic_millis(),
        });
    }

    fn handle_cursor_entered(&self, id: WindowId, win_origin: (i32, i32)) {
        let (x, y) = self.pointer_pos;
        self.virtual_backend.push_event(DisplayEvent::MouseEntered {
            window: id,
            x,
            y,
            screen_x: win_origin.0 + x,
            screen_y: win_origin.1 + y,
            modifiers: self.current_modifiers,
            timestamp_ms: monotonic_millis(),
        });
    }

    fn handle_cursor_left(&self, id: WindowId, win_origin: (i32, i32)) {
        let (x, y) = self.pointer_pos;
        self.virtual_backend.push_event(DisplayEvent::MouseExited {
            window: id,
            x,
            y,
            screen_x: win_origin.0 + x,
            screen_y: win_origin.1 + y,
            modifiers: self.current_modifiers,
            timestamp_ms: monotonic_millis(),
        });
    }

    fn handle_mouse_input(
        &mut self,
        id: WindowId,
        state: ElementState,
        button: WinitMouseButton,
        win_origin: (i32, i32),
    ) {
        let btn = map_mouse_button(button);
        let (x, y) = self.pointer_pos;
        match state {
            ElementState::Pressed => {
                self.current_modifiers |= btn.to_modifier_bit();
                self.virtual_backend.push_event(DisplayEvent::MousePressed {
                    window: id,
                    x,
                    y,
                    screen_x: win_origin.0 + x,
                    screen_y: win_origin.1 + y,
                    button: btn,
                    click_count: 1,
                    modifiers: self.current_modifiers,
                    timestamp_ms: monotonic_millis(),
                });
            }
            ElementState::Released => {
                self.current_modifiers.remove(btn.to_modifier_bit());
                self.virtual_backend
                    .push_event(DisplayEvent::MouseReleased {
                        window: id,
                        x,
                        y,
                        screen_x: win_origin.0 + x,
                        screen_y: win_origin.1 + y,
                        button: btn,
                        click_count: 1,
                        modifiers: self.current_modifiers,
                        timestamp_ms: monotonic_millis(),
                    });
            }
        }
    }

    fn handle_mouse_wheel(&self, id: WindowId, delta: MouseScrollDelta, win_origin: (i32, i32)) {
        let (dx, dy) = map_scroll_delta(delta);
        let (x, y) = self.pointer_pos;
        self.virtual_backend.push_event(DisplayEvent::MouseWheel {
            window: id,
            x,
            y,
            screen_x: win_origin.0 + x,
            screen_y: win_origin.1 + y,
            delta_x: dx,
            delta_y: dy,
            modifiers: self.current_modifiers,
            timestamp_ms: monotonic_millis(),
        });
    }

    fn handle_keyboard_input(
        &self,
        id: WindowId,
        physical_key: PhysicalKey,
        logical_key: &Key,
        state: ElementState,
        text: Option<&str>,
    ) {
        let (vk_code, key_location) = match physical_key {
            PhysicalKey::Code(code) => keycodes::winit_keycode_to_vk(code),
            PhysicalKey::Unidentified(_) => {
                (keycodes::vk::UNDEFINED, keycodes::vk::LOCATION_UNKNOWN)
            }
        };
        let key_char = map_logical_key_char(logical_key);
        let raw_code = keycodes::vk_to_x11_keycode(vk_code);
        let now = monotonic_millis();
        match state {
            ElementState::Pressed => {
                self.virtual_backend.push_event(DisplayEvent::KeyPressed {
                    window: id,
                    key_code: vk_code,
                    key_location,
                    key_char,
                    raw_code,
                    modifiers: self.current_modifiers,
                    timestamp_ms: now,
                });
                if let Some(text) = text {
                    for ch in text.chars() {
                        self.virtual_backend.push_event(DisplayEvent::KeyTyped {
                            window: id,
                            ch,
                            modifiers: self.current_modifiers,
                            timestamp_ms: now,
                        });
                    }
                } else if let Some(ch) = key_char {
                    self.virtual_backend.push_event(DisplayEvent::KeyTyped {
                        window: id,
                        ch,
                        modifiers: self.current_modifiers,
                        timestamp_ms: now,
                    });
                }
            }
            ElementState::Released => {
                self.virtual_backend.push_event(DisplayEvent::KeyReleased {
                    window: id,
                    key_code: vk_code,
                    key_location,
                    key_char,
                    raw_code,
                    modifiers: self.current_modifiers,
                    timestamp_ms: now,
                });
            }
        }
    }

    fn handle_dropped_file(&self, id: WindowId, path: &std::path::Path) {
        let (x, y) = self.pointer_pos;
        self.virtual_backend
            .push_event(DisplayEvent::DragDropFiles {
                window: id,
                x,
                y,
                paths: vec![path.to_string_lossy().into_owned()],
            });
    }
}

impl ApplicationHandler<NativeCommand> for WgpuApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        // Populate monitor info from winit.
        let screens: Vec<ScreenInfo> = event_loop
            .available_monitors()
            .enumerate()
            .map(|(idx, monitor)| {
                let pos = monitor.position();
                let size = monitor.size();
                let scale = monitor.scale_factor();
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let width = ((f64::from(size.width)) / scale).round().max(1.0) as u32;
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let height = ((f64::from(size.height)) / scale).round().max(1.0) as u32;
                ScreenInfo {
                    id: u32::try_from(idx).unwrap_or(0),
                    x: pos.x,
                    y: pos.y,
                    width,
                    height,
                    dpi: 96,
                    scale_factor: scale,
                    refresh_rate: monitor
                        .refresh_rate_millihertz()
                        .map_or(60, |m| (m / 1000).max(1)),
                    bit_depth: 32,
                    insets: ristretto_types::ScreenInsets::default(),
                    is_primary: idx == 0,
                }
            })
            .collect();
        if !screens.is_empty() {
            self.virtual_backend.set_screens(screens);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: NativeCommand) {
        self.apply_pending_command(&event);
        match event {
            NativeCommand::CreateWindow { id, config } => {
                if config.visible {
                    self.realize_native_window(event_loop, id);
                }
            }
            NativeCommand::DestroyWindow { .. } => {}
            NativeCommand::SetVisible { id, visible } => {
                if visible {
                    if let Some(state) = self.windows.get(&id) {
                        state.window.set_visible(true);
                        state.window.request_redraw();
                    } else {
                        self.realize_native_window(event_loop, id);
                    }
                } else if let Some(state) = self.windows.remove(&id) {
                    // Drop the realized OS surface when hidden so Wayland/X11 compositors never
                    // leave blank ghost windows behind; PendingWindowState preserves all settings
                    // so re-showing recreates the surface instantaneously.
                    self.winit_to_id.remove(&state.window.id());
                }
            }
            NativeCommand::SetBounds {
                id,
                x,
                y,
                width,
                height,
            } => {
                self.apply_window_bounds(id, x, y, width, height);
            }
            NativeCommand::SetTitle { id, title } => {
                if let Some(state) = self.windows.get(&id) {
                    state.window.set_title(&title);
                }
            }
            NativeCommand::SetResizable { id, resizable } => {
                if let Some(state) = self.windows.get(&id) {
                    state.window.set_resizable(resizable);
                }
            }
            NativeCommand::SetDecorated { id, decorated } => {
                if let Some(state) = self.windows.get(&id) {
                    state.window.set_decorations(decorated);
                }
            }
            NativeCommand::SetAlwaysOnTop { id, always_on_top } => {
                if let Some(state) = self.windows.get(&id) {
                    let level = if always_on_top {
                        winit::window::WindowLevel::AlwaysOnTop
                    } else {
                        winit::window::WindowLevel::Normal
                    };
                    state.window.set_window_level(level);
                }
            }
            NativeCommand::SetState { id, state } => {
                self.apply_window_state(id, state);
            }
            NativeCommand::SetMinMax { id, min, max } => {
                if let Some(state) = self.windows.get(&id) {
                    state.window.set_min_inner_size(
                        min.map(|(w, h)| LogicalSize::new(f64::from(w), f64::from(h))),
                    );
                    state.window.set_max_inner_size(
                        max.map(|(w, h)| LogicalSize::new(f64::from(w), f64::from(h))),
                    );
                }
            }
            NativeCommand::SetIcon {
                id,
                width,
                height,
                rgba,
            } => {
                if let Some(state) = self.windows.get(&id)
                    && let Ok(icon) = Icon::from_rgba(rgba, width, height)
                {
                    state.window.set_window_icon(Some(icon));
                }
            }
            NativeCommand::SetCursor { id, cursor } => {
                if let Some(state) = self.windows.get(&id) {
                    state.window.set_cursor(map_cursor(cursor));
                }
            }
            NativeCommand::Focus { id } => {
                if let Some(state) = self.windows.get(&id) {
                    state.window.focus_window();
                }
            }
            NativeCommand::Flush { id } => {
                self.request_redraw(id);
            }
            NativeCommand::Shutdown => {
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        window_id: WinitWindowId,
        event: WindowEvent,
    ) {
        let Some(&id) = self.winit_to_id.get(&window_id) else {
            return;
        };
        let (scale, win_origin) = self
            .windows
            .get(&id)
            .map_or((1.0, (0, 0)), |w| (w.scale_factor, w.win_origin));

        match event {
            WindowEvent::RedrawRequested => {
                self.present_window(id);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(state) = self.windows.get_mut(&id) {
                    state.scale_factor = scale_factor;
                }
            }
            WindowEvent::Resized(phys) => {
                let sw = phys.width.max(1);
                let sh = phys.height.max(1);
                if let (Some(gpu), Some(state)) = (&self.gpu, self.windows.get_mut(&id)) {
                    state.scale_factor = state.window.scale_factor();
                    state.config.width = sw;
                    state.config.height = sh;
                    state.surface.configure(&gpu.device, &state.config);
                }
                let updated_scale = self.windows.get(&id).map_or(scale, |w| w.scale_factor);
                let (lw, lh) = logical_size_from_physical(sw, sh, updated_scale);
                self.virtual_backend
                    .notify_host_resize(id, lw, lh, updated_scale);
            }
            WindowEvent::Moved(pos) => {
                self.handle_moved(id, pos.x, pos.y, scale);
            }
            WindowEvent::CloseRequested => {
                self.virtual_backend
                    .push_event(DisplayEvent::WindowCloseRequested { window: id });
            }
            WindowEvent::Focused(focused) => {
                self.virtual_backend
                    .push_event(DisplayEvent::WindowFocused {
                        window: id,
                        focused,
                    });
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.handle_modifiers_changed(mods.state());
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.handle_cursor_moved(id, position.x, position.y, scale, win_origin);
            }
            WindowEvent::CursorEntered { .. } => {
                self.handle_cursor_entered(id, win_origin);
            }
            WindowEvent::CursorLeft { .. } => {
                self.handle_cursor_left(id, win_origin);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.handle_mouse_input(id, state, button, win_origin);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.handle_mouse_wheel(id, delta, win_origin);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.handle_keyboard_input(
                    id,
                    event.physical_key,
                    &event.logical_key,
                    event.state,
                    event.text.as_deref(),
                );
            }
            WindowEvent::DroppedFile(path) => {
                self.handle_dropped_file(id, &path);
            }
            _ => {}
        }
    }
}

fn select_surface_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    formats
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm
            )
        })
        .or_else(|| formats.first().copied())
}

fn select_alpha_mode(
    modes: &[wgpu::CompositeAlphaMode],
    transparent: bool,
) -> wgpu::CompositeAlphaMode {
    if transparent && modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Opaque)
    }
}

fn select_present_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    if modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else if modes.contains(&wgpu::PresentMode::Immediate) {
        wgpu::PresentMode::Immediate
    } else {
        wgpu::PresentMode::AutoVsync
    }
}

fn logical_size_from_physical(width: u32, height: u32, scale: f64) -> (u32, u32) {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lw = (f64::from(width) / scale).round().max(1.0) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lh = (f64::from(height) / scale).round().max(1.0) as u32;
    (lw, lh)
}

const fn map_mouse_button(button: WinitMouseButton) -> MouseButton {
    match button {
        WinitMouseButton::Left => MouseButton::Left,
        WinitMouseButton::Middle => MouseButton::Middle,
        WinitMouseButton::Right => MouseButton::Right,
        WinitMouseButton::Back => MouseButton::Back,
        WinitMouseButton::Forward => MouseButton::Forward,
        WinitMouseButton::Other(n) => MouseButton::Other(n),
    }
}

fn map_scroll_delta(delta: MouseScrollDelta) -> (f64, f64) {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => (f64::from(x), -f64::from(y)),
        MouseScrollDelta::PixelDelta(p) => (p.x / 20.0, -p.y / 20.0),
    }
}

fn map_logical_key_char(logical_key: &Key) -> Option<char> {
    match logical_key {
        Key::Character(s) => s.chars().next(),
        Key::Named(winit::keyboard::NamedKey::Enter) => Some('\n'),
        Key::Named(winit::keyboard::NamedKey::Tab) => Some('\t'),
        Key::Named(winit::keyboard::NamedKey::Space) => Some(' '),
        Key::Named(winit::keyboard::NamedKey::Backspace) => Some('\x08'),
        Key::Named(winit::keyboard::NamedKey::Escape) => Some('\x1B'),
        Key::Named(winit::keyboard::NamedKey::Delete) => Some('\x7F'),
        _ => None,
    }
}

fn map_cursor(cursor: CursorKind) -> CursorIcon {
    match cursor {
        CursorKind::Default | CursorKind::Custom(_) => CursorIcon::Default,
        CursorKind::Crosshair => CursorIcon::Crosshair,
        CursorKind::Text => CursorIcon::Text,
        CursorKind::Wait => CursorIcon::Wait,
        CursorKind::SwResize => CursorIcon::SwResize,
        CursorKind::SeResize => CursorIcon::SeResize,
        CursorKind::NwResize => CursorIcon::NwResize,
        CursorKind::NeResize => CursorIcon::NeResize,
        CursorKind::NResize => CursorIcon::NResize,
        CursorKind::SResize => CursorIcon::SResize,
        CursorKind::WResize => CursorIcon::WResize,
        CursorKind::EResize => CursorIcon::EResize,
        CursorKind::Hand => CursorIcon::Pointer,
        CursorKind::Move => CursorIcon::Move,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;
    use winit::keyboard::{KeyCode, ModifiersState, NamedKey, NativeKeyCode};

    fn new_test_backend(headful: bool) -> (Arc<NativeDisplayBackend>, NativeGuiHandle) {
        let inner = Arc::new(VirtualDisplayBackend::default());
        let hub = Arc::new(CommandHub::new());
        let hub_for_flush = hub.clone();
        inner.set_flush_callback(Arc::new(move |win| {
            hub_for_flush.send(NativeCommand::Flush { id: win });
        }));
        let backend = Arc::new(NativeDisplayBackend {
            inner: inner.clone(),
            hub: hub.clone(),
            headful,
        });
        let handle = NativeGuiHandle { inner, hub };
        (backend, handle)
    }

    #[test]
    fn test_native_display_backend_needs_shutdown_tracks_gui_activation() {
        let (backend, _handle) = NativeDisplayBackend::new();
        assert!(!backend.needs_shutdown());
        assert!(format!("{backend:?}").contains("NativeDisplayBackend"));
        assert!(backend.as_any().is::<NativeDisplayBackend>());
        assert_eq!(backend.virtual_backend().screens().len(), 1);

        // Flush before GUI activation is ignored.
        backend.hub.send(NativeCommand::Flush { id: None });
        assert!(backend.hub.queue.lock().is_empty());

        // Creating an invisible window does not activate the native event loop.
        backend.hub.send(NativeCommand::CreateWindow {
            id: WindowId(1),
            config: WindowConfig {
                visible: false,
                ..WindowConfig::default()
            },
        });
        assert!(!backend.needs_shutdown());

        // Showing a window activates the native event loop and requires graceful shutdown.
        backend.hub.send(NativeCommand::SetVisible {
            id: WindowId(1),
            visible: true,
        });
        assert!(backend.needs_shutdown());

        // Coalescing burst flush notifications.
        let before_flush = backend.hub.queue.lock().len();
        backend.hub.send(NativeCommand::Flush {
            id: Some(WindowId(1)),
        });
        backend.hub.send(NativeCommand::Flush {
            id: Some(WindowId(1)),
        });
        assert_eq!(backend.hub.queue.lock().len(), before_flush + 1);
        backend.hub.clear_flush_pending();
        backend.hub.send(NativeCommand::Flush { id: None });
        assert_eq!(backend.hub.queue.lock().len(), before_flush + 2);

        backend.shutdown();
    }

    #[test]
    fn test_command_hub_wait_for_activation_and_run_with_native_gui() {
        // Shutdown before activation makes wait_for_activation return false.
        let hub = Arc::new(CommandHub::new());
        let hub_clone = hub.clone();
        let t = std::thread::spawn(move || {
            hub_clone.send(NativeCommand::Shutdown);
        });
        assert!(!hub.wait_for_activation());
        let _ = t.join();

        // Visible window wakes wait_for_activation and returns true.
        let active_hub = Arc::new(CommandHub::new());
        let active_sender = active_hub.clone();
        let t2 = std::thread::spawn(move || {
            active_sender.send(NativeCommand::CreateWindow {
                id: WindowId(7),
                config: WindowConfig {
                    visible: true,
                    ..WindowConfig::default()
                },
            });
        });
        assert!(active_hub.wait_for_activation());
        let _ = t2.join();

        // NativeGuiHandle::run_until_shutdown returns immediately when shut down before activation.
        let (backend, handle) = NativeDisplayBackend::new();
        backend.shutdown();
        handle.run_until_shutdown();

        // new_background succeeds on non-macOS and stays lazy when no visible window is opened.
        #[cfg(not(target_os = "macos"))]
        {
            let bg = NativeDisplayBackend::new_background().expect("new_background");
            assert!(!bg.needs_shutdown());
            bg.shutdown();
        }

        // run_with_native_gui returns closure result when no window is opened.
        let value = run_with_native_gui(|_backend| 123u32);
        assert_eq!(value, 123);

        // run_with_native_gui propagates panics cleanly.
        let panicked = std::panic::catch_unwind(|| {
            run_with_native_gui(|_backend| -> () {
                panic!("expected worker panic");
            });
        });
        assert!(panicked.is_err());
    }

    #[test]
    fn test_native_display_backend_headless_and_headful_trait_methods() -> Result<()> {
        // Headless backend rejects create_window with HeadlessException.
        let (headless, _h1) = new_test_backend(false);
        assert!(!headless.is_headful());
        assert!(headless.create_window(WindowConfig::default()).is_err());

        // Headful backend without lazy background thread queues all commands headlessly.
        let (backend, _h2) = new_test_backend(true);
        assert!(backend.is_headful());
        assert_eq!(backend.screens().len(), 1);

        let win = backend.create_window(WindowConfig {
            title: "Native Test".to_string(),
            x: 10,
            y: 20,
            width: 80,
            height: 60,
            visible: true,
            ..WindowConfig::default()
        })?;
        let win2 = backend.create_window(WindowConfig {
            title: "Second".to_string(),
            width: 40,
            height: 40,
            visible: false,
            ..WindowConfig::default()
        })?;
        assert_eq!(backend.window_list().len(), 2);

        backend.set_visible(win2, true)?;
        backend.set_bounds(win, 5, 15, 100, 90)?;
        let geom = backend.geometry(win).expect("geometry");
        assert_eq!((geom.x, geom.y, geom.width, geom.height), (5, 15, 100, 90));
        backend.set_title(win, "Updated")?;
        backend.set_resizable(win, false)?;
        backend.set_decorated(win, false)?;
        backend.set_always_on_top(win, true)?;
        backend.set_state(win, WindowState::Iconified)?;
        assert_eq!(backend.state(win), WindowState::Iconified);
        backend.set_state(win, WindowState::Normal)?;
        backend.set_min_max_size(win, Some((10, 10)), Some((400, 400)))?;
        backend.set_icon(win, 1, 1, &[255, 0, 0, 255])?;
        backend.set_cursor(win, CursorKind::Hand)?;
        backend.set_opacity(win, 0.75)?;
        backend.focus_window(win)?;
        assert_eq!(backend.focused_window(), Some(win));
        backend.to_front(win2)?;
        backend.to_back(win2)?;

        assert!(backend.with_surface_mut(win, &mut |px, _, _| {
            px.fill(0xFF_33_44_55);
        }));
        assert!(backend.with_surface_mut_dirty(
            win,
            Some(Rect::new(0, 0, 4, 4)),
            &mut |px, _, _| {
                if let Some(first) = px.first_mut() {
                    *first = 0xFF_AA_BB_CC;
                }
            }
        ));
        let mut first_px = 0;
        assert!(backend.with_surface(win, &mut |px, _, _| {
            first_px = px.first().copied().unwrap_or(0);
        }));
        assert_eq!(first_px, 0xFF_AA_BB_CC);
        backend.mark_dirty(win, Some(Rect::new(0, 0, 8, 8)));
        backend.flush(Some(win));
        backend.virtual_backend().flush(None);

        while backend.poll_event().is_some() {}
        backend.push_event(DisplayEvent::Wakeup);
        assert!(matches!(backend.wait_event(0), Some(DisplayEvent::Wakeup)));
        backend.wakeup();
        assert!(matches!(backend.poll_event(), Some(DisplayEvent::Wakeup)));
        assert!(backend.event_notify().is_some());
        backend.set_pointer_position(10, 20)?;
        assert_eq!(backend.pointer_position(), (10, 20));
        assert_eq!(backend.modifier_state(), Modifiers::empty());
        assert_eq!(backend.capture_screen(Rect::new(5, 15, 4, 4))?.len(), 16);
        backend.beep();
        assert_eq!(backend.virtual_backend().beep_count(), 1);

        let tray_id = backend.tray_add(TrayIconConfig {
            id: 0,
            tooltip: String::new(),
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
        })?;
        backend.tray_update(TrayIconConfig {
            id: tray_id,
            tooltip: "Native".to_string(),
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
        })?;
        backend.tray_notify(tray_id, "C", "T")?;
        backend.tray_remove(tray_id)?;
        backend.taskbar_set_badge(Some("2"))?;
        backend.taskbar_set_progress(Some(25))?;
        assert_eq!(backend.system_colors().len(), 26);
        assert!(backend.js_bridge().is_none());
        assert!(backend.audio_bridge().is_none());

        backend.destroy_window(win2)?;
        backend.destroy_window(win)?;
        Ok(())
    }

    #[test]
    fn test_wgpu_app_pending_commands_and_attributes() {
        let virtual_backend = Arc::new(VirtualDisplayBackend::default());
        let hub = Arc::new(CommandHub::new());
        let mut app = WgpuApp::new(virtual_backend, hub);
        let id = WindowId(42);

        // Apply all pending commands and inspect PendingWindowState transitions.
        app.apply_pending_command(&NativeCommand::CreateWindow {
            id,
            config: WindowConfig {
                title: "Init".to_string(),
                x: 1,
                y: 2,
                width: 100,
                height: 80,
                visible: false,
                ..WindowConfig::default()
            },
        });
        app.apply_pending_command(&NativeCommand::SetVisible { id, visible: true });
        app.apply_pending_command(&NativeCommand::SetBounds {
            id,
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        });
        app.apply_pending_command(&NativeCommand::SetTitle {
            id,
            title: "Renamed".to_string(),
        });
        app.apply_pending_command(&NativeCommand::SetResizable {
            id,
            resizable: false,
        });
        app.apply_pending_command(&NativeCommand::SetDecorated {
            id,
            decorated: false,
        });
        app.apply_pending_command(&NativeCommand::SetAlwaysOnTop {
            id,
            always_on_top: true,
        });
        app.apply_pending_command(&NativeCommand::SetState {
            id,
            state: WindowState::MaximizedBoth,
        });
        app.apply_pending_command(&NativeCommand::SetMinMax {
            id,
            min: Some((50, 50)),
            max: Some((800, 600)),
        });
        app.apply_pending_command(&NativeCommand::SetIcon {
            id,
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        });
        app.apply_pending_command(&NativeCommand::SetCursor {
            id,
            cursor: CursorKind::Hand,
        });
        app.apply_pending_command(&NativeCommand::Focus { id });
        app.apply_pending_command(&NativeCommand::Flush { id: Some(id) });

        let pending = app.pending.get(&id).expect("pending window");
        assert_eq!(pending.config.title, "Renamed");
        assert_eq!(
            (
                pending.config.x,
                pending.config.y,
                pending.config.width,
                pending.config.height
            ),
            (10, 20, 300, 200)
        );
        assert!(pending.config.visible);
        assert!(!pending.config.resizable);
        assert!(!pending.config.decorated);
        assert!(pending.config.always_on_top);
        assert_eq!(pending.state, WindowState::MaximizedBoth);
        assert_eq!(pending.cursor, CursorKind::Hand);

        // build_window_attributes with all optional fields populated (valid + invalid icon).
        let _attrs = WgpuApp::build_window_attributes(pending);
        let mut bad_icon_pending = PendingWindowState::new(WindowConfig::default());
        bad_icon_pending.icon = Some((2, 2, vec![0; 3]));
        let _attrs_default = WgpuApp::build_window_attributes(&bad_icon_pending);

        app.apply_pending_command(&NativeCommand::DestroyWindow { id });
        assert!(!app.pending.contains_key(&id));
        app.apply_pending_command(&NativeCommand::CreateWindow {
            id,
            config: WindowConfig::default(),
        });
        app.apply_pending_command(&NativeCommand::Shutdown);
        assert!(app.pending.is_empty());
    }

    #[test]
    fn test_wgpu_app_unrealized_window_noops() {
        let virtual_backend = Arc::new(VirtualDisplayBackend::default());
        let hub = Arc::new(CommandHub::new());
        let mut app = WgpuApp::new(virtual_backend.clone(), hub);
        let id = WindowId(42);
        app.present_window(id);
        let vis_id = virtual_backend
            .create_window(WindowConfig {
                visible: true,
                ..WindowConfig::default()
            })
            .expect("visible window");
        app.present_window(vis_id);
        app.apply_window_bounds(id, 0, 0, 10, 10);
        app.apply_window_state(id, WindowState::Normal);
        app.request_redraw(Some(id));
        app.request_redraw(None);
    }

    #[test]
    fn test_surface_selection_and_logical_size_helpers() {
        assert_eq!(
            select_surface_format(&[
                wgpu::TextureFormat::Rgba8UnormSrgb,
                wgpu::TextureFormat::Bgra8Unorm,
            ]),
            Some(wgpu::TextureFormat::Bgra8Unorm)
        );
        assert_eq!(
            select_surface_format(&[wgpu::TextureFormat::Rgba8UnormSrgb]),
            Some(wgpu::TextureFormat::Rgba8UnormSrgb)
        );
        assert_eq!(select_surface_format(&[]), None);

        assert_eq!(
            select_alpha_mode(
                &[
                    wgpu::CompositeAlphaMode::Opaque,
                    wgpu::CompositeAlphaMode::PreMultiplied,
                ],
                true
            ),
            wgpu::CompositeAlphaMode::PreMultiplied
        );
        assert_eq!(
            select_alpha_mode(&[wgpu::CompositeAlphaMode::PostMultiplied], false),
            wgpu::CompositeAlphaMode::PostMultiplied
        );
        assert_eq!(
            select_alpha_mode(&[], true),
            wgpu::CompositeAlphaMode::Opaque
        );

        assert_eq!(
            select_present_mode(&[wgpu::PresentMode::Fifo, wgpu::PresentMode::Mailbox]),
            wgpu::PresentMode::Mailbox
        );
        assert_eq!(
            select_present_mode(&[wgpu::PresentMode::Fifo, wgpu::PresentMode::Immediate]),
            wgpu::PresentMode::Immediate
        );
        assert_eq!(
            select_present_mode(&[wgpu::PresentMode::Fifo]),
            wgpu::PresentMode::AutoVsync
        );

        assert_eq!(logical_size_from_physical(800, 600, 2.0), (400, 300));
        assert_eq!(logical_size_from_physical(0, 0, 2.0), (1, 1));
    }

    #[test]
    fn test_wgpu_app_pointer_and_wheel_handlers() {
        let virtual_backend = Arc::new(VirtualDisplayBackend::default());
        let hub = Arc::new(CommandHub::new());
        let mut app = WgpuApp::new(virtual_backend.clone(), hub);
        let id = virtual_backend
            .create_window(WindowConfig {
                width: 200,
                height: 150,
                visible: true,
                ..WindowConfig::default()
            })
            .expect("window");
        while virtual_backend.poll_event().is_some() {}

        // Move and cursor movement with scale factor 2.0.
        app.handle_moved(id, 200, 100, 2.0);
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::WindowMoved { x: 100, y: 50, .. })
        ));

        app.handle_modifiers_changed(
            ModifiersState::SHIFT
                | ModifiersState::CONTROL
                | ModifiersState::ALT
                | ModifiersState::SUPER,
        );
        assert_eq!(
            app.current_modifiers,
            Modifiers::SHIFT | Modifiers::CTRL | Modifiers::ALT | Modifiers::META
        );

        app.handle_cursor_moved(id, 40.0, 60.0, 2.0, (100, 50));
        assert_eq!(app.pointer_pos, (20, 30));
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::MouseMoved {
                x: 20,
                y: 30,
                screen_x: 120,
                screen_y: 80,
                ..
            })
        ));
        app.handle_cursor_entered(id, (100, 50));
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::MouseEntered { x: 20, y: 30, .. })
        ));
        app.handle_cursor_left(id, (100, 50));
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::MouseExited { x: 20, y: 30, .. })
        ));

        // Mouse input for all button variants + button modifier preservation.
        for btn in [
            WinitMouseButton::Left,
            WinitMouseButton::Middle,
            WinitMouseButton::Right,
            WinitMouseButton::Back,
            WinitMouseButton::Forward,
            WinitMouseButton::Other(9),
        ] {
            app.handle_mouse_input(id, ElementState::Pressed, btn, (100, 50));
            assert!(matches!(
                virtual_backend.poll_event(),
                Some(DisplayEvent::MousePressed { .. })
            ));
            app.handle_mouse_input(id, ElementState::Released, btn, (100, 50));
            assert!(matches!(
                virtual_backend.poll_event(),
                Some(DisplayEvent::MouseReleased { .. })
            ));
        }

        // Scroll delta (line and pixel).
        app.handle_mouse_wheel(id, MouseScrollDelta::LineDelta(1.0, 2.0), (100, 50));
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::MouseWheel { delta_x, delta_y, .. })
                if (delta_x - 1.0).abs() < f64::EPSILON && (delta_y + 2.0).abs() < f64::EPSILON
        ));
        app.handle_mouse_wheel(
            id,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(40.0, -20.0)),
            (100, 50),
        );
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::MouseWheel { delta_x, delta_y, .. })
                if (delta_x - 2.0).abs() < f64::EPSILON && (delta_y - 1.0).abs() < f64::EPSILON
        ));
    }

    #[test]
    fn test_wgpu_app_keyboard_dnd_and_cursor_mappings() {
        let virtual_backend = Arc::new(VirtualDisplayBackend::default());
        let hub = Arc::new(CommandHub::new());
        let app = WgpuApp::new(virtual_backend.clone(), hub);
        let id = virtual_backend
            .create_window(WindowConfig {
                width: 200,
                height: 150,
                visible: true,
                ..WindowConfig::default()
            })
            .expect("window");
        while virtual_backend.poll_event().is_some() {}

        let named_keys = [
            (NamedKey::Enter, Some('\n')),
            (NamedKey::Tab, Some('\t')),
            (NamedKey::Space, Some(' ')),
            (NamedKey::Backspace, Some('\x08')),
            (NamedKey::Escape, Some('\x1B')),
            (NamedKey::Delete, Some('\x7F')),
            (NamedKey::Shift, None),
        ];
        for (named, expected_char) in named_keys {
            assert_eq!(map_logical_key_char(&Key::Named(named)), expected_char);
        }
        assert_eq!(map_logical_key_char(&Key::Character("x".into())), Some('x'));

        // Press with explicit text emits KeyPressed + KeyTyped per char.
        app.handle_keyboard_input(
            id,
            PhysicalKey::Code(KeyCode::KeyA),
            &Key::Character("a".into()),
            ElementState::Pressed,
            Some("ab"),
        );
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::KeyPressed {
                key_code: keycodes::vk::A,
                ..
            })
        ));
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::KeyTyped { ch: 'a', .. })
        ));
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::KeyTyped { ch: 'b', .. })
        ));

        // Press without text falls back to logical key_char.
        app.handle_keyboard_input(
            id,
            PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
            &Key::Named(NamedKey::Enter),
            ElementState::Pressed,
            None,
        );
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::KeyPressed {
                key_code: keycodes::vk::UNDEFINED,
                ..
            })
        ));
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::KeyTyped { ch: '\n', .. })
        ));

        // Key release.
        app.handle_keyboard_input(
            id,
            PhysicalKey::Code(KeyCode::KeyA),
            &Key::Character("a".into()),
            ElementState::Released,
            None,
        );
        assert!(matches!(
            virtual_backend.poll_event(),
            Some(DisplayEvent::KeyReleased {
                key_code: keycodes::vk::A,
                ..
            })
        ));

        // Dropped file.
        app.handle_dropped_file(id, std::path::Path::new("/tmp/sample.txt"));
        match virtual_backend.poll_event() {
            Some(DisplayEvent::DragDropFiles { paths, .. }) => {
                assert_eq!(paths, vec!["/tmp/sample.txt".to_string()]);
            }
            other => panic!("expected DragDropFiles, got {other:?}"),
        }
    }

    #[test]
    fn test_map_cursor_exhaustive() {
        let cursors = [
            (CursorKind::Default, CursorIcon::Default),
            (CursorKind::Custom(1), CursorIcon::Default),
            (CursorKind::Crosshair, CursorIcon::Crosshair),
            (CursorKind::Text, CursorIcon::Text),
            (CursorKind::Wait, CursorIcon::Wait),
            (CursorKind::SwResize, CursorIcon::SwResize),
            (CursorKind::SeResize, CursorIcon::SeResize),
            (CursorKind::NwResize, CursorIcon::NwResize),
            (CursorKind::NeResize, CursorIcon::NeResize),
            (CursorKind::NResize, CursorIcon::NResize),
            (CursorKind::SResize, CursorIcon::SResize),
            (CursorKind::WResize, CursorIcon::WResize),
            (CursorKind::EResize, CursorIcon::EResize),
            (CursorKind::Hand, CursorIcon::Pointer),
            (CursorKind::Move, CursorIcon::Move),
        ];
        for (kind, expected) in cursors {
            assert_eq!(map_cursor(kind), expected);
        }
    }
}
