//! Cross-platform display, windowing, input, and host-bridge traits.
//!
//! Shared between `ristretto_vm`, `ristretto_intrinsics`, `ristretto_gui`, and host
//! embedders (such as the WASI browser runner) for windowing, clipboard, dialogs,
//! audio, and `LiveConnect`.

use crate::Result;
use bitflags::bitflags;
use std::any::Any;
use std::fmt::Debug;
use std::sync::Arc;

/// Unique non-zero identifier for a managed top-level or embedded AWT/Swing window.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WindowId(pub u64);

impl WindowId {
    /// Sentinel value representing no window.
    pub const NONE: Self = Self(0);

    /// Creates a new `WindowId` from a raw non-zero handle.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw integer handle (used as X11 `Window`, Win32 `HWND`, or macOS window ptr).
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Returns `true` if this identifier is the `NONE` sentinel.
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }
}

/// Axis-aligned rectangle in device-independent pixel coordinates.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rect {
    /// Left coordinate.
    pub x: i32,
    /// Top coordinate.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Rect {
    /// Creates a new rectangle.
    #[must_use]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` if either dimension is zero.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Computes the bounding union of two rectangles, ignoring empty inputs.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x1 = self.x.min(other.x);
        let y1 = self.y.min(other.y);
        let self_r = i64::from(self.x) + i64::from(self.width);
        let other_r = i64::from(other.x) + i64::from(other.width);
        let self_b = i64::from(self.y) + i64::from(self.height);
        let other_b = i64::from(other.y) + i64::from(other.height);
        let x2 = self_r.max(other_r);
        let y2 = self_b.max(other_b);
        let width = u32::try_from((x2 - i64::from(x1)).max(0)).unwrap_or(u32::MAX);
        let height = u32::try_from((y2 - i64::from(y1)).max(0)).unwrap_or(u32::MAX);
        Self {
            x: x1,
            y: y1,
            width,
            height,
        }
    }
}

/// Screen edge insets (taskbar, dock, menu bar).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ScreenInsets {
    /// Top inset in logical pixels.
    pub top: i32,
    /// Left inset in logical pixels.
    pub left: i32,
    /// Bottom inset in logical pixels.
    pub bottom: i32,
    /// Right inset in logical pixels.
    pub right: i32,
}

/// Physical or virtual display monitor descriptor.
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenInfo {
    /// Zero-based screen index.
    pub id: u32,
    /// Virtual desktop X origin in logical pixels.
    pub x: i32,
    /// Virtual desktop Y origin in logical pixels.
    pub y: i32,
    /// Width in logical pixels.
    pub width: u32,
    /// Height in logical pixels.
    pub height: u32,
    /// Dots per inch (typically 96).
    pub dpi: u32,
    /// `HiDPI` scale factor (`1.0` for standard displays, `2.0` for Retina/`HiDPI`).
    pub scale_factor: f64,
    /// Refresh rate in Hz.
    pub refresh_rate: u32,
    /// Color depth in bits per pixel (typically 32).
    pub bit_depth: u32,
    /// Usable work-area insets.
    pub insets: ScreenInsets,
    /// Whether this monitor is the primary screen.
    pub is_primary: bool,
}

impl Default for ScreenInfo {
    fn default() -> Self {
        Self {
            id: 0,
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            dpi: 96,
            scale_factor: 1.0,
            refresh_rate: 60,
            bit_depth: 32,
            insets: ScreenInsets::default(),
            is_primary: true,
        }
    }
}

/// Semantic kind of an AWT/Swing window.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WindowKind {
    /// Standard top-level `Frame` / `JFrame`.
    #[default]
    Normal,
    /// `Dialog` / `JDialog`.
    Dialog,
    /// Undecorated popup menu, tooltip, or combobox dropdown (`Window` / `Popup`).
    Popup,
    /// Utility or tool palette window.
    Utility,
    /// Embedded applet or lightweight frame.
    Embedded,
}

/// Creation parameters for a managed window.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(clippy::struct_excessive_bools)]
pub struct WindowConfig {
    /// Initial window title.
    pub title: String,
    /// Initial X position in screen coordinates.
    pub x: i32,
    /// Initial Y position in screen coordinates.
    pub y: i32,
    /// Initial client width in pixels.
    pub width: u32,
    /// Initial client height in pixels.
    pub height: u32,
    /// Whether the user can resize the window.
    pub resizable: bool,
    /// Whether the window has native titlebar/frame decorations.
    pub decorated: bool,
    /// Whether the window stays above normal windows.
    pub always_on_top: bool,
    /// Whether the window starts visible.
    pub visible: bool,
    /// Whether the window is modal over its parent.
    pub modal: bool,
    /// Whether the window supports per-pixel alpha transparency.
    pub transparent: bool,
    /// Optional owner/parent window.
    pub parent: Option<WindowId>,
    /// Semantic window category.
    pub kind: WindowKind,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: String::new(),
            x: 100,
            y: 100,
            width: 800,
            height: 600,
            resizable: true,
            decorated: true,
            always_on_top: false,
            visible: false,
            modal: false,
            transparent: false,
            parent: None,
            kind: WindowKind::Normal,
        }
    }
}

/// Top-level window extended state (mirrors `java.awt.Frame` state bits).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WindowState {
    /// Restored normal window.
    #[default]
    Normal,
    /// Minimized / iconified.
    Iconified,
    /// Horizontally maximized.
    MaximizedHoriz,
    /// Vertically maximized.
    MaximizedVert,
    /// Fully maximized.
    MaximizedBoth,
    /// Full-screen exclusive mode.
    Fullscreen,
}

/// Standard and custom mouse cursor shapes (mirrors `java.awt.Cursor` constants).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CursorKind {
    /// Standard arrow cursor.
    #[default]
    Default,
    /// Crosshair cursor.
    Crosshair,
    /// I-beam text cursor.
    Text,
    /// Busy / hourglass cursor.
    Wait,
    /// South-west resize cursor.
    SwResize,
    /// South-east resize cursor.
    SeResize,
    /// North-west resize cursor.
    NwResize,
    /// North-east resize cursor.
    NeResize,
    /// North resize cursor.
    NResize,
    /// South resize cursor.
    SResize,
    /// West resize cursor.
    WResize,
    /// East resize cursor.
    EResize,
    /// Pointing hand cursor.
    Hand,
    /// Four-way move cursor.
    Move,
    /// Custom application cursor handle.
    Custom(u64),
}

impl CursorKind {
    /// Converts a `java.awt.Cursor` type constant (`0..=13`) to a [`CursorKind`].
    #[must_use]
    pub const fn from_awt_type(cursor_type: i32) -> Self {
        match cursor_type {
            1 => Self::Crosshair,
            2 => Self::Text,
            3 => Self::Wait,
            4 => Self::SwResize,
            5 => Self::SeResize,
            6 => Self::NwResize,
            7 => Self::NeResize,
            8 => Self::NResize,
            9 => Self::SResize,
            10 => Self::WResize,
            11 => Self::EResize,
            12 => Self::Hand,
            13 => Self::Move,
            _ => Self::Default,
        }
    }
}

/// Live window geometry and frame insets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowGeometry {
    /// Outer X position on the virtual desktop.
    pub x: i32,
    /// Outer Y position on the virtual desktop.
    pub y: i32,
    /// Client/drawable width in pixels.
    pub width: u32,
    /// Client/drawable height in pixels.
    pub height: u32,
    /// Top decoration inset (titlebar).
    pub inset_top: i32,
    /// Left decoration inset.
    pub inset_left: i32,
    /// Bottom decoration inset.
    pub inset_bottom: i32,
    /// Right decoration inset.
    pub inset_right: i32,
    /// Current `HiDPI` scale factor.
    pub scale_factor: f64,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            inset_top: 0,
            inset_left: 0,
            inset_bottom: 0,
            inset_right: 0,
            scale_factor: 1.0,
        }
    }
}

bitflags! {
    /// Input modifier mask aligned with `java.awt.event.InputEvent` extended modifiers.
    #[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
    pub struct Modifiers: u32 {
        /// Shift key down (`InputEvent.SHIFT_DOWN_MASK`).
        const SHIFT = 1 << 6;
        /// Control key down (`InputEvent.CTRL_DOWN_MASK`).
        const CTRL = 1 << 7;
        /// Meta / Command key down (`InputEvent.META_DOWN_MASK`).
        const META = 1 << 8;
        /// Alt / Option key down (`InputEvent.ALT_DOWN_MASK`).
        const ALT = 1 << 9;
        /// Left mouse button down (`InputEvent.BUTTON1_DOWN_MASK`).
        const BUTTON1 = 1 << 10;
        /// Middle mouse button down (`InputEvent.BUTTON2_DOWN_MASK`).
        const BUTTON2 = 1 << 11;
        /// Right mouse button down (`InputEvent.BUTTON3_DOWN_MASK`).
        const BUTTON3 = 1 << 12;
        /// `AltGraph` key down (`InputEvent.ALT_GRAPH_DOWN_MASK`).
        const ALT_GRAPH = 1 << 13;
        /// Caps Lock active.
        const CAPS_LOCK = 1 << 20;
        /// Num Lock active.
        const NUM_LOCK = 1 << 21;
        /// Scroll Lock active.
        const SCROLL_LOCK = 1 << 22;
    }
}

/// Mouse button identifier.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum MouseButton {
    /// Primary (left) button (`MouseEvent.BUTTON1`).
    #[default]
    Left,
    /// Middle / wheel button (`MouseEvent.BUTTON2`).
    Middle,
    /// Secondary (right) button (`MouseEvent.BUTTON3`).
    Right,
    /// Browser/mouse back button.
    Back,
    /// Browser/mouse forward button.
    Forward,
    /// Additional numbered mouse button.
    Other(u16),
}

impl MouseButton {
    /// Returns the `java.awt.event.MouseEvent` button number (`1`, `2`, `3`, ...).
    #[must_use]
    pub const fn to_awt_button(self) -> i32 {
        match self {
            Self::Left => 1,
            Self::Middle => 2,
            Self::Right => 3,
            Self::Back => 4,
            Self::Forward => 5,
            Self::Other(n) => n as i32,
        }
    }

    /// Returns the corresponding X11 button number (`1` = left, `2` = middle, `3` = right).
    #[must_use]
    pub const fn to_x11_button(self) -> u32 {
        match self {
            Self::Left => 1,
            Self::Middle => 2,
            Self::Right => 3,
            Self::Back => 8,
            Self::Forward => 9,
            Self::Other(n) => n as u32,
        }
    }

    /// Returns the corresponding [`Modifiers`] button-down bit, if any.
    #[must_use]
    pub const fn to_modifier_bit(self) -> Modifiers {
        match self {
            Self::Left => Modifiers::BUTTON1,
            Self::Middle => Modifiers::BUTTON2,
            Self::Right => Modifiers::BUTTON3,
            Self::Back | Self::Forward | Self::Other(_) => Modifiers::empty(),
        }
    }
}

/// Unified windowing and input event delivered from a [`DisplayBackend`] to the AWT event pump.
#[derive(Clone, Debug, PartialEq)]
pub enum DisplayEvent {
    /// Region of a window needs repainting.
    WindowExposed { window: WindowId, rect: Rect },
    /// Window client area was resized or DPI scale changed.
    WindowResized {
        window: WindowId,
        width: u32,
        height: u32,
        scale_factor: f64,
    },
    /// Window moved to a new screen position.
    WindowMoved { window: WindowId, x: i32, y: i32 },
    /// User clicked the window close button or pressed OS close shortcut.
    WindowCloseRequested { window: WindowId },
    /// Window gained or lost keyboard focus.
    WindowFocused { window: WindowId, focused: bool },
    /// Window state changed (iconified, maximized, normal, fullscreen).
    WindowStateChanged {
        window: WindowId,
        state: WindowState,
    },
    /// Pointer moved within a window.
    MouseMoved {
        window: WindowId,
        x: i32,
        y: i32,
        screen_x: i32,
        screen_y: i32,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Pointer entered a window.
    MouseEntered {
        window: WindowId,
        x: i32,
        y: i32,
        screen_x: i32,
        screen_y: i32,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Pointer exited a window.
    MouseExited {
        window: WindowId,
        x: i32,
        y: i32,
        screen_x: i32,
        screen_y: i32,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Mouse button pressed.
    MousePressed {
        window: WindowId,
        x: i32,
        y: i32,
        screen_x: i32,
        screen_y: i32,
        button: MouseButton,
        click_count: u32,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Mouse button released.
    MouseReleased {
        window: WindowId,
        x: i32,
        y: i32,
        screen_x: i32,
        screen_y: i32,
        button: MouseButton,
        click_count: u32,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Mouse wheel scrolled (`delta_y > 0` scrolls down in AWT wheel rotation convention).
    MouseWheel {
        window: WindowId,
        x: i32,
        y: i32,
        screen_x: i32,
        screen_y: i32,
        delta_x: f64,
        delta_y: f64,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Keyboard key pressed (`key_code` uses `java.awt.event.KeyEvent.VK_*` constants).
    KeyPressed {
        window: WindowId,
        key_code: i32,
        key_location: i32,
        key_char: Option<char>,
        raw_code: u32,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Keyboard key released.
    KeyReleased {
        window: WindowId,
        key_code: i32,
        key_location: i32,
        key_char: Option<char>,
        raw_code: u32,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Unicode character typed (from keyboard or IME commit).
    KeyTyped {
        window: WindowId,
        ch: char,
        modifiers: Modifiers,
        timestamp_ms: i64,
    },
    /// Files dropped onto a window from the host OS or browser.
    DragDropFiles {
        window: WindowId,
        x: i32,
        y: i32,
        paths: Vec<String>,
    },
    /// System clipboard contents changed externally.
    ClipboardChanged,
    /// System tray icon clicked.
    TrayIconActivated {
        tray_id: u64,
        x: i32,
        y: i32,
        button: MouseButton,
    },
    /// Native menu item activated.
    MenuAction { menu_item_id: u64 },
    /// Synthetic wakeup signal to unblock `wait_event`.
    Wakeup,
}

/// Mode for native/browser file chooser dialogs.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum FileDialogMode {
    /// Select a single existing file.
    #[default]
    Open,
    /// Select one or more existing files.
    OpenMultiple,
    /// Choose a destination file to save.
    Save,
    /// Select a directory.
    Directory,
}

/// Request parameters for showing a native or host file dialog.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FileDialogRequest {
    /// Open, save, or directory picker mode.
    pub mode: FileDialogMode,
    /// Dialog title.
    pub title: String,
    /// Optional starting directory.
    pub directory: Option<String>,
    /// Optional default filename.
    pub default_file: Option<String>,
    /// Optional extension filters `(label, extensions)`.
    pub filters: Vec<(String, Vec<String>)>,
    /// Optional parent window.
    pub parent: Option<WindowId>,
}

/// File selected via a native or browser file dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectedFile {
    /// Base filename.
    pub name: String,
    /// Local filesystem path if available on the host.
    pub path: Option<String>,
    /// Optional in-memory file payload (used in browser WASM file pickers).
    pub bytes: Option<Vec<u8>>,
}

/// Clipboard payload types supported by AWT `Clipboard` and JNLP `ClipboardService`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClipboardData {
    /// Plain UTF-8 text.
    Text(String),
    /// HTML markup.
    Html(String),
    /// Uncompressed RGBA8 image buffer.
    ImageRgba {
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
        height: u32,
        /// Tightly packed RGBA bytes (`width * height * 4`).
        pixels: Vec<u8>,
    },
    /// List of filesystem paths.
    Files(Vec<String>),
    /// Arbitrary MIME-typed payload.
    Custom {
        /// MIME content type.
        mime: String,
        /// Raw bytes.
        bytes: Vec<u8>,
    },
}

/// Host desktop integration action (`java.awt.Desktop` / `javax.jnlp.BasicService`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopAction {
    /// Open a URL in the user's web browser.
    Browse(String),
    /// Open a file with its associated application.
    Open(String),
    /// Open a file for editing.
    Edit(String),
    /// Print a file via the host print spooler.
    Print(String),
    /// Open the default mail client (`mailto:` URI).
    Mail(String),
}

/// Configuration for a system tray icon (`java.awt.TrayIcon`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayIconConfig {
    /// Existing tray icon ID (`0` when creating a new icon).
    pub id: u64,
    /// Hover tooltip text.
    pub tooltip: String,
    /// Icon width in pixels.
    pub width: u32,
    /// Icon height in pixels.
    pub height: u32,
    /// RGBA8 icon pixels.
    pub rgba: Vec<u8>,
}

/// Value exchanged across the `LiveConnect` `netscape.javascript.JSObject` bridge.
#[derive(Clone, Debug, PartialEq)]
pub enum JsValue {
    /// JavaScript `undefined`.
    Undefined,
    /// JavaScript `null`.
    Null,
    /// JavaScript `boolean`.
    Bool(bool),
    /// JavaScript `number` (IEEE 754 `f64`).
    Number(f64),
    /// JavaScript `string`.
    String(String),
    /// Opaque handle to a host JavaScript object.
    Object(u64),
}

/// Host JavaScript bridge for `netscape.javascript.JSObject` `LiveConnect`.
pub trait JsBridge: Send + Sync + Debug {
    /// Returns the opaque handle for the browser `window` object.
    ///
    /// # Errors
    /// Returns an error if no JavaScript environment is attached.
    fn root_window(&self) -> Result<u64>;

    /// Evaluates a JavaScript expression in the host window scope.
    ///
    /// # Errors
    /// Returns an error if evaluation fails.
    fn eval(&self, script: &str) -> Result<JsValue>;

    /// Reads a named property from a JavaScript object handle.
    ///
    /// # Errors
    /// Returns an error if property access fails.
    fn get_member(&self, handle: u64, name: &str) -> Result<JsValue>;

    /// Sets a named property on a JavaScript object handle.
    ///
    /// # Errors
    /// Returns an error if property mutation fails.
    fn set_member(&self, handle: u64, name: &str, value: JsValue) -> Result<()>;

    /// Deletes a named property from a JavaScript object handle.
    ///
    /// # Errors
    /// Returns an error if property deletion fails.
    fn remove_member(&self, handle: u64, name: &str) -> Result<()>;

    /// Reads an indexed slot from a JavaScript object/array handle.
    ///
    /// # Errors
    /// Returns an error if indexed access fails.
    fn get_slot(&self, handle: u64, index: i32) -> Result<JsValue>;

    /// Writes an indexed slot on a JavaScript object/array handle.
    ///
    /// # Errors
    /// Returns an error if indexed mutation fails.
    fn set_slot(&self, handle: u64, index: i32, value: JsValue) -> Result<()>;

    /// Invokes a named method on a JavaScript object handle.
    ///
    /// # Errors
    /// Returns an error if invocation fails.
    fn call(&self, handle: u64, method: &str, args: &[JsValue]) -> Result<JsValue>;
}

/// Host audio bridge for streaming PCM and MIDI out of sandboxed/WASI runtimes.
pub trait AudioBridge: Send + Sync + Debug {
    /// Enqueues interleaved 32-bit float PCM samples (`[-1.0, 1.0]`) for playback.
    fn write_pcm(&self, stream_id: i64, sample_rate: u32, channels: u16, samples_f32: &[f32]);

    /// Marks an audio stream as closed/drained.
    fn close_stream(&self, stream_id: i64);

    /// Sends a raw short/SysEx MIDI message to the host synthesizer.
    fn send_midi(&self, message: &[u8]);
}

/// Default 26-entry AWT `SystemColor` ARGB palette (light neutral theme).
pub const DEFAULT_SYSTEM_COLORS: [u32; 26] = [
    0xFF_00_5C_5C, // 0: DESKTOP
    0xFF_00_00_80, // 1: ACTIVE_CAPTION
    0xFF_FF_FF_FF, // 2: ACTIVE_CAPTION_TEXT
    0xFF_C0_C0_C0, // 3: ACTIVE_CAPTION_BORDER
    0xFF_80_80_80, // 4: INACTIVE_CAPTION
    0xFF_C0_C0_C0, // 5: INACTIVE_CAPTION_TEXT
    0xFF_C0_C0_C0, // 6: INACTIVE_CAPTION_BORDER
    0xFF_FF_FF_FF, // 7: WINDOW
    0xFF_00_00_00, // 8: WINDOW_BORDER
    0xFF_00_00_00, // 9: WINDOW_TEXT
    0xFF_EE_EE_EE, // 10: MENU
    0xFF_00_00_00, // 11: MENU_TEXT
    0xFF_FF_FF_FF, // 12: TEXT
    0xFF_00_00_00, // 13: TEXT_TEXT
    0xFF_26_75_BF, // 14: TEXT_HIGHLIGHT
    0xFF_FF_FF_FF, // 15: TEXT_HIGHLIGHT_TEXT
    0xFF_80_80_80, // 16: TEXT_INACTIVE_TEXT
    0xFF_EE_EE_EE, // 17: CONTROL
    0xFF_00_00_00, // 18: CONTROL_TEXT
    0xFF_FF_FF_FF, // 19: CONTROL_HIGHLIGHT
    0xFF_FF_FF_FF, // 20: CONTROL_LT_HIGHLIGHT
    0xFF_80_80_80, // 21: CONTROL_SHADOW
    0xFF_40_40_40, // 22: CONTROL_DK_SHADOW
    0xFF_E0_E0_E0, // 23: SCROLLBAR
    0xFF_FF_FF_E1, // 24: INFO
    0xFF_00_00_00, // 25: INFO_TEXT
];

/// Cross-platform windowing, framebuffer, input, and desktop-integration backend for AWT/Swing.
///
/// Implementations include:
/// - `ristretto_gui::VirtualDisplayBackend`: pure-Rust offscreen compositor for tests and embedding
/// - `ristretto_gui::NativeDisplayBackend`: `winit` + `wgpu` native desktop host
/// - `ristretto_gui::HostBridgeDisplayBackend`: non-blocking WASI/browser canvas bridge
/// - [`HeadlessDisplayBackend`]: fallback when no display server is available
pub trait DisplayBackend: Send + Sync + Debug {
    /// Returns `true` when this backend can present headful GUI windows.
    fn is_headful(&self) -> bool;

    /// Returns `true` when this backend has activated a native event loop or host windowing
    /// resources that require graceful teardown before process exit.
    fn needs_shutdown(&self) -> bool {
        false
    }

    /// Returns all available screens/monitors (at least one primary screen when headful).
    fn screens(&self) -> Vec<ScreenInfo>;

    /// Creates a new top-level or embedded window.
    ///
    /// # Errors
    /// Returns an error if the backend is headless or window creation fails.
    fn create_window(&self, config: WindowConfig) -> Result<WindowId>;

    /// Destroys an existing window and frees its framebuffer.
    ///
    /// # Errors
    /// Returns an error if destruction fails.
    fn destroy_window(&self, window: WindowId) -> Result<()>;

    /// Shows or hides a window.
    ///
    /// # Errors
    /// Returns an error if the window handle is invalid or the operation fails.
    fn set_visible(&self, window: WindowId, visible: bool) -> Result<()>;

    /// Updates a window's screen position and client dimensions.
    ///
    /// # Errors
    /// Returns an error if resizing fails.
    fn set_bounds(&self, window: WindowId, x: i32, y: i32, width: u32, height: u32) -> Result<()>;

    /// Returns the current geometry and insets for `window`, if it exists.
    fn geometry(&self, window: WindowId) -> Option<WindowGeometry>;

    /// Sets the window title bar text.
    ///
    /// # Errors
    /// Returns an error if updating the title fails.
    fn set_title(&self, window: WindowId, title: &str) -> Result<()>;

    /// Enables or disables user window resizing.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_resizable(&self, window: WindowId, resizable: bool) -> Result<()>;

    /// Enables or disables native window decorations.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_decorated(&self, window: WindowId, decorated: bool) -> Result<()>;

    /// Pins or unpins a window above normal windows.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_always_on_top(&self, window: WindowId, always_on_top: bool) -> Result<()>;

    /// Sets the extended window state (normal, iconified, maximized, fullscreen).
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_state(&self, window: WindowId, state: WindowState) -> Result<()>;

    /// Returns the current extended window state.
    fn state(&self, window: WindowId) -> WindowState;

    /// Sets optional minimum and maximum client sizes.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_min_max_size(
        &self,
        window: WindowId,
        min: Option<(u32, u32)>,
        max: Option<(u32, u32)>,
    ) -> Result<()>;

    /// Sets the window icon from RGBA8 pixel data.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_icon(&self, window: WindowId, width: u32, height: u32, rgba: &[u8]) -> Result<()>;

    /// Sets the active mouse cursor for `window`.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_cursor(&self, window: WindowId, cursor: CursorKind) -> Result<()>;

    /// Sets the overall opacity (`0.0..=1.0`) for `window`.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn set_opacity(&self, window: WindowId, opacity: f32) -> Result<()>;

    /// Requests keyboard focus for `window`.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn focus_window(&self, window: WindowId) -> Result<()>;

    /// Raises `window` to the top of the z-order.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn to_front(&self, window: WindowId) -> Result<()>;

    /// Lowers `window` to the bottom of the z-order.
    ///
    /// # Errors
    /// Returns an error if the operation fails.
    fn to_back(&self, window: WindowId) -> Result<()>;

    /// Returns the currently focused window, if any.
    fn focused_window(&self) -> Option<WindowId>;

    /// Returns all currently open window IDs in bottom-to-top z-order.
    fn window_list(&self) -> Vec<WindowId>;

    /// Provides mutable access to `window`'s ARGB (`0xAARRGGBB`) framebuffer along with its
    /// `(width, height)`. Returns `false` if the window does not exist.
    fn with_surface_mut(&self, window: WindowId, f: &mut dyn FnMut(&mut [u32], u32, u32)) -> bool;

    /// Provides mutable access to `window`'s ARGB (`0xAARRGGBB`) framebuffer without marking the
    /// entire surface dirty; callers may mark a specific sub-rectangle via [`Self::mark_dirty`].
    fn with_surface_mut_dirty(
        &self,
        window: WindowId,
        dirty: Option<Rect>,
        f: &mut dyn FnMut(&mut [u32], u32, u32),
    ) -> bool {
        let ok = self.with_surface_mut(window, f);
        if ok && dirty.is_some() {
            self.mark_dirty(window, dirty);
        }
        ok
    }

    /// Provides read-only access to `window`'s ARGB (`0xAARRGGBB`) framebuffer.
    fn with_surface(&self, window: WindowId, f: &mut dyn FnMut(&[u32], u32, u32)) -> bool;

    /// Marks a region (or the entire window if `rect` is `None`) as dirty for presentation.
    fn mark_dirty(&self, window: WindowId, rect: Option<Rect>);

    /// Flushes dirty window surfaces to the host presentation layer (`wgpu`, `<canvas>`, etc.).
    fn flush(&self, window: Option<WindowId>);

    /// Non-blocking pop of the next pending [`DisplayEvent`].
    fn poll_event(&self) -> Option<DisplayEvent>;

    /// Waits up to `timeout_ms` milliseconds for the next [`DisplayEvent`].
    fn wait_event(&self, timeout_ms: u64) -> Option<DisplayEvent>;

    /// Enqueues a synthetic [`DisplayEvent`] (used by `Robot`, tests, and host bridges).
    fn push_event(&self, event: DisplayEvent);

    /// Wakes any thread blocked inside [`Self::wait_event`].
    fn wakeup(&self);

    /// Returns an optional async [`tokio::sync::Notify`] signalled whenever a new [`DisplayEvent`]
    /// or [`Self::wakeup`] arrives, enabling zero-latency async waiting without polling.
    fn event_notify(&self) -> Option<Arc<tokio::sync::Notify>> {
        None
    }

    /// Returns the current global pointer position `(x, y)`.
    fn pointer_position(&self) -> (i32, i32);

    /// Returns the current keyboard/mouse modifier bitmask.
    fn modifier_state(&self) -> Modifiers;

    /// Warps the pointer position (used by `java.awt.Robot.mouseMove`).
    ///
    /// # Errors
    /// Returns an error if warping fails.
    fn set_pointer_position(&self, x: i32, y: i32) -> Result<()>;

    /// Captures a composited ARGB (`0xAARRGGBB`) snapshot of `rect` across visible windows.
    ///
    /// # Errors
    /// Returns an error if screen capture fails.
    fn capture_screen(&self, rect: Rect) -> Result<Vec<u32>>;

    /// Triggers an audible or visual system alert beep.
    fn beep(&self);

    /// Reads the current system/virtual clipboard payload.
    fn clipboard_get(&self) -> Option<ClipboardData>;

    /// Writes a payload to the system/virtual clipboard.
    ///
    /// # Errors
    /// Returns an error if writing to the clipboard fails.
    fn clipboard_set(&self, data: ClipboardData) -> Result<()>;

    /// Shows a native or browser file chooser dialog.
    ///
    /// # Errors
    /// Returns an error if the dialog cannot be shown.
    fn show_file_dialog(&self, request: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>>;

    /// Saves bytes to a host download or file destination (used by browser JNLP `FileSaveService`).
    ///
    /// # Errors
    /// Returns an error if saving fails.
    fn save_file_bytes(&self, filename: &str, bytes: &[u8]) -> Result<bool> {
        let _ = (filename, bytes);
        Ok(false)
    }

    /// Performs a host desktop integration action (`browse`, `open`, `edit`, `print`, `mail`).
    ///
    /// # Errors
    /// Returns an error if the action fails.
    fn desktop_action(&self, action: DesktopAction) -> Result<bool>;

    /// Adds a system tray icon and returns its unique identifier.
    ///
    /// # Errors
    /// Returns an error if system tray is unsupported or adding fails.
    fn tray_add(&self, config: TrayIconConfig) -> Result<u64> {
        let _ = config;
        Ok(0)
    }

    /// Updates an existing system tray icon.
    ///
    /// # Errors
    /// Returns an error if updating fails.
    fn tray_update(&self, config: TrayIconConfig) -> Result<()> {
        let _ = config;
        Ok(())
    }

    /// Removes a system tray icon.
    ///
    /// # Errors
    /// Returns an error if removal fails.
    fn tray_remove(&self, id: u64) -> Result<()> {
        let _ = id;
        Ok(())
    }

    /// Displays a system tray balloon/notification message.
    ///
    /// # Errors
    /// Returns an error if displaying the message fails.
    fn tray_notify(&self, id: u64, caption: &str, text: &str) -> Result<()> {
        let _ = (id, caption, text);
        Ok(())
    }

    /// Sets an application taskbar/dock icon badge label.
    ///
    /// # Errors
    /// Returns an error if setting the badge fails.
    fn taskbar_set_badge(&self, badge: Option<&str>) -> Result<()> {
        let _ = badge;
        Ok(())
    }

    /// Sets an application taskbar/dock progress value (`0..=100`, or `None` to clear).
    ///
    /// # Errors
    /// Returns an error if setting the progress fails.
    fn taskbar_set_progress(&self, value: Option<i32>) -> Result<()> {
        let _ = value;
        Ok(())
    }

    /// Returns the 26-entry AWT `SystemColor` ARGB palette for the current theme.
    fn system_colors(&self) -> [u32; 26] {
        DEFAULT_SYSTEM_COLORS
    }

    /// Returns the optional `LiveConnect` `netscape.javascript.JSObject` bridge.
    fn js_bridge(&self) -> Option<Arc<dyn JsBridge>> {
        None
    }

    /// Returns the optional host audio bridge (used by WASI browser runtimes).
    fn audio_bridge(&self) -> Option<Arc<dyn AudioBridge>> {
        None
    }

    /// Returns `self` as `&dyn Any` for downcasting to concrete backend implementations.
    fn as_any(&self) -> &dyn Any;
}

/// No-op headless display backend used when no display server or virtual screen is attached.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeadlessDisplayBackend;

impl DisplayBackend for HeadlessDisplayBackend {
    fn is_headful(&self) -> bool {
        false
    }

    fn screens(&self) -> Vec<ScreenInfo> {
        Vec::new()
    }

    fn create_window(&self, _config: WindowConfig) -> Result<WindowId> {
        Err(crate::JavaError::HeadlessException("No headful display available".to_string()).into())
    }

    fn destroy_window(&self, _window: WindowId) -> Result<()> {
        Ok(())
    }

    fn set_visible(&self, _window: WindowId, _visible: bool) -> Result<()> {
        Ok(())
    }

    fn set_bounds(
        &self,
        _window: WindowId,
        _x: i32,
        _y: i32,
        _width: u32,
        _height: u32,
    ) -> Result<()> {
        Ok(())
    }

    fn geometry(&self, _window: WindowId) -> Option<WindowGeometry> {
        None
    }

    fn set_title(&self, _window: WindowId, _title: &str) -> Result<()> {
        Ok(())
    }

    fn set_resizable(&self, _window: WindowId, _resizable: bool) -> Result<()> {
        Ok(())
    }

    fn set_decorated(&self, _window: WindowId, _decorated: bool) -> Result<()> {
        Ok(())
    }

    fn set_always_on_top(&self, _window: WindowId, _always_on_top: bool) -> Result<()> {
        Ok(())
    }

    fn set_state(&self, _window: WindowId, _state: WindowState) -> Result<()> {
        Ok(())
    }

    fn state(&self, _window: WindowId) -> WindowState {
        WindowState::Normal
    }

    fn set_min_max_size(
        &self,
        _window: WindowId,
        _min: Option<(u32, u32)>,
        _max: Option<(u32, u32)>,
    ) -> Result<()> {
        Ok(())
    }

    fn set_icon(&self, _window: WindowId, _width: u32, _height: u32, _rgba: &[u8]) -> Result<()> {
        Ok(())
    }

    fn set_cursor(&self, _window: WindowId, _cursor: CursorKind) -> Result<()> {
        Ok(())
    }

    fn set_opacity(&self, _window: WindowId, _opacity: f32) -> Result<()> {
        Ok(())
    }

    fn focus_window(&self, _window: WindowId) -> Result<()> {
        Ok(())
    }

    fn to_front(&self, _window: WindowId) -> Result<()> {
        Ok(())
    }

    fn to_back(&self, _window: WindowId) -> Result<()> {
        Ok(())
    }

    fn focused_window(&self) -> Option<WindowId> {
        None
    }

    fn window_list(&self) -> Vec<WindowId> {
        Vec::new()
    }

    fn with_surface_mut(
        &self,
        _window: WindowId,
        _f: &mut dyn FnMut(&mut [u32], u32, u32),
    ) -> bool {
        false
    }

    fn with_surface(&self, _window: WindowId, _f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
        false
    }

    fn mark_dirty(&self, _window: WindowId, _rect: Option<Rect>) {}

    fn flush(&self, _window: Option<WindowId>) {}

    fn poll_event(&self) -> Option<DisplayEvent> {
        None
    }

    fn wait_event(&self, _timeout_ms: u64) -> Option<DisplayEvent> {
        None
    }

    fn push_event(&self, _event: DisplayEvent) {}

    fn wakeup(&self) {}

    fn pointer_position(&self) -> (i32, i32) {
        (0, 0)
    }

    fn modifier_state(&self) -> Modifiers {
        Modifiers::empty()
    }

    fn set_pointer_position(&self, _x: i32, _y: i32) -> Result<()> {
        Err(crate::JavaError::HeadlessException("No headful display available".to_string()).into())
    }

    fn capture_screen(&self, _rect: Rect) -> Result<Vec<u32>> {
        Err(crate::JavaError::HeadlessException("No headful display available".to_string()).into())
    }

    fn beep(&self) {}

    fn clipboard_get(&self) -> Option<ClipboardData> {
        None
    }

    fn clipboard_set(&self, _data: ClipboardData) -> Result<()> {
        Err(crate::JavaError::HeadlessException("No headful display available".to_string()).into())
    }

    fn show_file_dialog(&self, _request: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> {
        Err(crate::JavaError::HeadlessException("No headful display available".to_string()).into())
    }

    fn desktop_action(&self, _action: DesktopAction) -> Result<bool> {
        Ok(false)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct MinimalBackend {
        surface_exists: bool,
        dirty_marked: std::sync::atomic::AtomicBool,
    }

    impl DisplayBackend for MinimalBackend {
        fn is_headful(&self) -> bool {
            true
        }

        fn screens(&self) -> Vec<ScreenInfo> {
            vec![ScreenInfo::default()]
        }

        fn create_window(&self, _config: WindowConfig) -> Result<WindowId> {
            Ok(WindowId::new(1))
        }

        fn destroy_window(&self, _window: WindowId) -> Result<()> {
            Ok(())
        }

        fn set_visible(&self, _window: WindowId, _visible: bool) -> Result<()> {
            Ok(())
        }

        fn set_bounds(
            &self,
            _window: WindowId,
            _x: i32,
            _y: i32,
            _width: u32,
            _height: u32,
        ) -> Result<()> {
            Ok(())
        }

        fn geometry(&self, _window: WindowId) -> Option<WindowGeometry> {
            Some(WindowGeometry::default())
        }

        fn set_title(&self, _window: WindowId, _title: &str) -> Result<()> {
            Ok(())
        }

        fn set_resizable(&self, _window: WindowId, _resizable: bool) -> Result<()> {
            Ok(())
        }

        fn set_decorated(&self, _window: WindowId, _decorated: bool) -> Result<()> {
            Ok(())
        }

        fn set_always_on_top(&self, _window: WindowId, _always_on_top: bool) -> Result<()> {
            Ok(())
        }

        fn set_state(&self, _window: WindowId, _state: WindowState) -> Result<()> {
            Ok(())
        }

        fn state(&self, _window: WindowId) -> WindowState {
            WindowState::Normal
        }

        fn set_min_max_size(
            &self,
            _window: WindowId,
            _min: Option<(u32, u32)>,
            _max: Option<(u32, u32)>,
        ) -> Result<()> {
            Ok(())
        }

        fn set_icon(&self, _window: WindowId, _w: u32, _h: u32, _rgba: &[u8]) -> Result<()> {
            Ok(())
        }

        fn set_cursor(&self, _window: WindowId, _cursor: CursorKind) -> Result<()> {
            Ok(())
        }

        fn set_opacity(&self, _window: WindowId, _opacity: f32) -> Result<()> {
            Ok(())
        }

        fn focus_window(&self, _window: WindowId) -> Result<()> {
            Ok(())
        }

        fn to_front(&self, _window: WindowId) -> Result<()> {
            Ok(())
        }

        fn to_back(&self, _window: WindowId) -> Result<()> {
            Ok(())
        }

        fn focused_window(&self) -> Option<WindowId> {
            None
        }

        fn window_list(&self) -> Vec<WindowId> {
            Vec::new()
        }

        fn with_surface_mut(
            &self,
            _window: WindowId,
            f: &mut dyn FnMut(&mut [u32], u32, u32),
        ) -> bool {
            if !self.surface_exists {
                return false;
            }
            let mut px = [0u32; 4];
            f(&mut px, 2, 2);
            true
        }

        fn with_surface(&self, _window: WindowId, f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
            if !self.surface_exists {
                return false;
            }
            let px = [0u32; 4];
            f(&px, 2, 2);
            true
        }

        fn mark_dirty(&self, _window: WindowId, _rect: Option<Rect>) {
            self.dirty_marked
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }

        fn flush(&self, _window: Option<WindowId>) {}

        fn poll_event(&self) -> Option<DisplayEvent> {
            None
        }

        fn wait_event(&self, _timeout_ms: u64) -> Option<DisplayEvent> {
            None
        }

        fn push_event(&self, _event: DisplayEvent) {}

        fn wakeup(&self) {}

        fn pointer_position(&self) -> (i32, i32) {
            (0, 0)
        }

        fn modifier_state(&self) -> Modifiers {
            Modifiers::empty()
        }

        fn set_pointer_position(&self, _x: i32, _y: i32) -> Result<()> {
            Ok(())
        }

        fn capture_screen(&self, _rect: Rect) -> Result<Vec<u32>> {
            Ok(Vec::new())
        }

        fn beep(&self) {}

        fn clipboard_get(&self) -> Option<ClipboardData> {
            None
        }

        fn clipboard_set(&self, _data: ClipboardData) -> Result<()> {
            Ok(())
        }

        fn show_file_dialog(
            &self,
            _request: FileDialogRequest,
        ) -> Result<Option<Vec<SelectedFile>>> {
            Ok(None)
        }

        fn desktop_action(&self, _action: DesktopAction) -> Result<bool> {
            Ok(false)
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn test_window_id_rect_geometry_cursor_and_mouse_button() {
        assert!(WindowId::NONE.is_none());
        assert_eq!(WindowId::NONE.raw(), 0);
        let id = WindowId::new(42);
        assert!(!id.is_none());
        assert_eq!(id.raw(), 42);

        let a = Rect::new(10, 20, 30, 40);
        let b = Rect::new(25, 10, 50, 20);
        assert_eq!(a.union(b), Rect::new(10, 10, 65, 50));
        assert_eq!(Rect::default().union(a), a);
        assert_eq!(a.union(Rect::default()), a);

        let geom = WindowGeometry::default();
        assert_eq!((geom.width, geom.height), (800, 600));
        assert!((geom.scale_factor - 1.0).abs() < f64::EPSILON);

        let cursors = [
            (0, CursorKind::Default),
            (1, CursorKind::Crosshair),
            (2, CursorKind::Text),
            (3, CursorKind::Wait),
            (4, CursorKind::SwResize),
            (5, CursorKind::SeResize),
            (6, CursorKind::NwResize),
            (7, CursorKind::NeResize),
            (8, CursorKind::NResize),
            (9, CursorKind::SResize),
            (10, CursorKind::WResize),
            (11, CursorKind::EResize),
            (12, CursorKind::Hand),
            (13, CursorKind::Move),
            (99, CursorKind::Default),
        ];
        for (awt_type, expected) in cursors {
            assert_eq!(CursorKind::from_awt_type(awt_type), expected);
        }

        let buttons = [
            (MouseButton::Left, 1, 1, Modifiers::BUTTON1),
            (MouseButton::Middle, 2, 2, Modifiers::BUTTON2),
            (MouseButton::Right, 3, 3, Modifiers::BUTTON3),
            (MouseButton::Back, 4, 8, Modifiers::empty()),
            (MouseButton::Forward, 5, 9, Modifiers::empty()),
            (MouseButton::Other(7), 7, 7, Modifiers::empty()),
        ];
        for (btn, awt, x11, mods) in buttons {
            assert_eq!(btn.to_awt_button(), awt);
            assert_eq!(btn.to_x11_button(), x11);
            assert_eq!(btn.to_modifier_bit(), mods);
        }
    }

    #[expect(clippy::too_many_lines)]
    #[test]
    fn test_display_backend_default_methods_and_headless_backend() -> Result<()> {
        let backend = HeadlessDisplayBackend;
        let id = WindowId::new(1);
        assert!(!backend.is_headful());
        assert!(!backend.needs_shutdown());
        assert_eq!(backend.screens(), Vec::new());
        assert!(backend.create_window(WindowConfig::default()).is_err());
        backend.destroy_window(id)?;
        backend.set_visible(id, true)?;
        backend.set_bounds(id, 0, 0, 100, 100)?;
        assert_eq!(backend.geometry(id), None);
        backend.set_title(id, "Title")?;
        backend.set_resizable(id, true)?;
        backend.set_decorated(id, false)?;
        backend.set_always_on_top(id, true)?;
        backend.set_state(id, WindowState::Iconified)?;
        assert_eq!(backend.state(id), WindowState::Normal);
        backend.set_min_max_size(id, Some((10, 10)), Some((200, 200)))?;
        backend.set_icon(id, 1, 1, &[0, 0, 0, 255])?;
        backend.set_cursor(id, CursorKind::Hand)?;
        backend.set_opacity(id, 0.5)?;
        backend.focus_window(id)?;
        backend.to_front(id)?;
        backend.to_back(id)?;
        assert_eq!(backend.focused_window(), None);
        assert_eq!(backend.window_list(), Vec::new());
        let mut mut_noop = |_: &mut [u32], _: u32, _: u32| {};
        let mut ref_noop = |_: &[u32], _: u32, _: u32| {};
        assert!(!backend.with_surface_mut(id, &mut mut_noop));
        assert!(!backend.with_surface_mut_dirty(id, Some(Rect::new(0, 0, 1, 1)), &mut mut_noop));
        assert!(!backend.with_surface(id, &mut ref_noop));
        backend.mark_dirty(id, None);
        backend.flush(None);
        assert_eq!(backend.poll_event(), None);
        assert_eq!(backend.wait_event(0), None);
        backend.push_event(DisplayEvent::Wakeup);
        backend.wakeup();
        assert!(backend.event_notify().is_none());
        assert_eq!(backend.pointer_position(), (0, 0));
        assert_eq!(backend.modifier_state(), Modifiers::empty());
        assert!(backend.set_pointer_position(1, 2).is_err());
        assert!(backend.capture_screen(Rect::new(0, 0, 10, 10)).is_err());
        backend.beep();
        assert_eq!(backend.clipboard_get(), None);
        assert!(
            backend
                .clipboard_set(ClipboardData::Text("x".to_string()))
                .is_err()
        );
        assert!(
            backend
                .show_file_dialog(FileDialogRequest::default())
                .is_err()
        );
        assert!(!backend.save_file_bytes("a.txt", b"data")?);
        assert!(!backend.desktop_action(DesktopAction::Browse("https://x".to_string()))?);
        assert_eq!(
            backend.tray_add(TrayIconConfig {
                id: 0,
                tooltip: String::new(),
                width: 1,
                height: 1,
                rgba: vec![0; 4],
            })?,
            0
        );
        backend.tray_update(TrayIconConfig {
            id: 0,
            tooltip: "t".to_string(),
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        })?;
        backend.tray_remove(0)?;
        backend.tray_notify(0, "c", "m")?;
        backend.taskbar_set_badge(Some("1"))?;
        backend.taskbar_set_progress(Some(50))?;
        assert_eq!(backend.system_colors().len(), 26);
        assert!(backend.js_bridge().is_none());
        assert!(backend.audio_bridge().is_none());
        assert!(backend.as_any().is::<HeadlessDisplayBackend>());

        // Exercise default `with_surface_mut_dirty` and all `MinimalBackend` trait methods.
        let minimal = MinimalBackend {
            surface_exists: true,
            dirty_marked: std::sync::atomic::AtomicBool::new(false),
        };
        assert!(minimal.is_headful());
        assert_eq!(minimal.screens().len(), 1);
        assert_eq!(minimal.create_window(WindowConfig::default())?, id);
        minimal.destroy_window(id)?;
        minimal.set_visible(id, true)?;
        minimal.set_bounds(id, 0, 0, 100, 100)?;
        assert!(minimal.geometry(id).is_some());
        minimal.set_title(id, "T")?;
        minimal.set_resizable(id, true)?;
        minimal.set_decorated(id, true)?;
        minimal.set_always_on_top(id, false)?;
        minimal.set_state(id, WindowState::Normal)?;
        assert_eq!(minimal.state(id), WindowState::Normal);
        minimal.set_min_max_size(id, None, None)?;
        minimal.set_icon(id, 1, 1, &[0; 4])?;
        minimal.set_cursor(id, CursorKind::Default)?;
        minimal.set_opacity(id, 1.0)?;
        minimal.focus_window(id)?;
        minimal.to_front(id)?;
        minimal.to_back(id)?;
        assert_eq!(minimal.focused_window(), None);
        assert_eq!(minimal.window_list().len(), 0);
        assert!(minimal.with_surface(id, &mut ref_noop));
        assert!(minimal.with_surface_mut_dirty(id, None, &mut mut_noop));
        assert!(
            !minimal
                .dirty_marked
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert!(minimal.with_surface_mut_dirty(id, Some(Rect::new(0, 0, 2, 2)), &mut mut_noop));
        assert!(
            minimal
                .dirty_marked
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        minimal.flush(Some(id));
        assert_eq!(minimal.poll_event(), None);
        assert_eq!(minimal.wait_event(0), None);
        minimal.push_event(DisplayEvent::Wakeup);
        minimal.wakeup();
        assert_eq!(minimal.pointer_position(), (0, 0));
        assert_eq!(minimal.modifier_state(), Modifiers::empty());
        minimal.set_pointer_position(0, 0)?;
        assert_eq!(minimal.capture_screen(Rect::default())?.len(), 0);
        minimal.beep();
        assert_eq!(minimal.clipboard_get(), None);
        minimal.clipboard_set(ClipboardData::Text("ok".to_string()))?;
        assert!(
            minimal
                .show_file_dialog(FileDialogRequest::default())?
                .is_none()
        );
        assert!(!minimal.desktop_action(DesktopAction::Browse("https://x".to_string()))?);
        assert!(minimal.as_any().is::<MinimalBackend>());

        let missing = MinimalBackend {
            surface_exists: false,
            dirty_marked: std::sync::atomic::AtomicBool::new(false),
        };
        assert!(!missing.with_surface_mut(id, &mut mut_noop));
        assert!(!missing.with_surface(id, &mut ref_noop));
        Ok(())
    }
}
