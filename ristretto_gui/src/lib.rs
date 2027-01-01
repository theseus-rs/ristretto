//! # Ristretto GUI
//!
//! Cross-platform display, windowing, software framebuffer compositor, and native `winit` + `wgpu`,
//! lightweight software X11 (`x11-soft`), and direct Linux `/dev/fb0` (`fbdev` + `evdev`)
//! presentation backends for Ristretto AWT/Swing, Applets, and JNLP applications.

#![cfg_attr(
    all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        feature = "fbdev",
        not(miri)
    ),
    feature(asm_experimental_arch)
)]
#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        reason = "GUI unit tests use assertions in Result-returning tests"
    )
)]

#[cfg(all(target_os = "linux", any(feature = "fbdev", feature = "x11-soft")))]
pub mod evdev_input;
#[cfg(all(target_os = "linux", feature = "fbdev"))]
pub mod fbdev_backend;
pub mod host_bridge;
pub mod keycodes;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod native_backend;
pub mod virtual_backend;
pub mod widgets;
#[cfg(all(unix, not(target_os = "macos"), feature = "x11-soft"))]
pub mod x11_soft_backend;

#[cfg(all(target_os = "linux", feature = "fbdev"))]
pub use fbdev_backend::{FbdevDisplayBackend, FbdevGeometry, FbdevScaleMode};
pub use host_bridge::{
    AudioChunk, HostAudioBridge, HostBridgeDisplayBackend, HostJsBridge, HostRequest,
};
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub use native_backend::{NativeDisplayBackend, NativeGuiHandle, run_with_native_gui};
pub use ristretto_types::{
    AudioBridge, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
    FileDialogMode, FileDialogRequest, HeadlessDisplayBackend, JsBridge, JsValue, Modifiers,
    MouseButton, Rect, ScreenInfo, ScreenInsets, SelectedFile, TrayIconConfig, WindowConfig,
    WindowGeometry, WindowId, WindowKind, WindowState,
};
use std::sync::Arc;
pub use virtual_backend::{
    DesktopActionHandler, FileDialogHandler, SaveFileHandler, VirtualDisplayBackend,
    WindowFrameUpdate, WindowMetaSnapshot,
};
#[cfg(all(unix, not(target_os = "macos"), feature = "x11-soft"))]
pub use x11_soft_backend::X11SoftDisplayBackend;

/// Detects whether a native desktop windowing session (`AppKit`, Win32, X11, or Wayland) is
/// available for `winit` + `wgpu`, excluding direct Linux `/dev/fb0` consoles.
#[must_use]
pub(crate) fn detect_native_desktop_environment() -> bool {
    #[cfg(target_family = "wasm")]
    {
        false
    }
    #[cfg(target_os = "macos")]
    {
        // On macOS, SSH sessions without a WindowServer session set SSH_CONNECTION without
        // TERM_PROGRAM/Apple GUI context, though LaunchServices allows GUI when logged in.
        std::env::var_os("SSH_CONNECTION").is_none() || std::env::var_os("DISPLAY").is_some()
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(all(
        not(target_family = "wasm"),
        not(target_os = "macos"),
        not(target_os = "windows")
    ))]
    {
        std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }
}

/// Auto-detects whether the host OS currently provides a headful graphical display.
///
/// Matches `HotSpot`'s `GraphicsEnvironment.isHeadless()` heuristic, including directly accessible
/// Linux `/dev/fb0` console framebuffers when the `fbdev` feature is enabled.
#[must_use]
pub fn detect_headful_environment() -> bool {
    let has_desktop = detect_native_desktop_environment();
    #[cfg(all(target_os = "linux", feature = "fbdev"))]
    {
        has_desktop || FbdevDisplayBackend::is_available()
    }
    #[cfg(not(all(target_os = "linux", feature = "fbdev")))]
    {
        has_desktop
    }
}

/// Returns `true` when [`default_display_backend`] can construct a headful display backend
/// for the current platform and environment without actually allocating it yet.
#[must_use]
pub fn has_default_headful_backend() -> bool {
    #[cfg(all(
        feature = "native",
        not(target_family = "wasm"),
        not(target_os = "macos")
    ))]
    {
        if detect_native_desktop_environment() {
            return true;
        }
    }
    #[cfg(all(unix, not(target_os = "macos"), feature = "x11-soft"))]
    {
        if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
            return true;
        }
    }
    #[cfg(all(target_os = "linux", feature = "fbdev"))]
    {
        if FbdevDisplayBackend::is_available() {
            return true;
        }
    }
    false
}

/// Creates a default [`DisplayBackend`] suitable for the current platform and environment.
///
/// Selection order on Linux:
/// 1. `winit`+`wgpu` `NativeDisplayBackend` when `feature = "native"` and `DISPLAY`/`WAYLAND_DISPLAY` is set
/// 2. Pure-Rust `X11SoftDisplayBackend` when `feature = "x11-soft"` and `DISPLAY` is set
/// 3. Direct `/dev/fb0` `FbdevDisplayBackend` when `feature = "fbdev"` and `/dev/fb0` is available
/// 4. [`HeadlessDisplayBackend`] fallback
#[must_use]
pub fn default_display_backend() -> Arc<dyn DisplayBackend> {
    let has_desktop = detect_native_desktop_environment();

    #[cfg(all(
        feature = "native",
        not(target_family = "wasm"),
        not(target_os = "macos")
    ))]
    {
        if has_desktop && let Ok(native) = NativeDisplayBackend::new_background() {
            return native;
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), feature = "x11-soft"))]
    {
        if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            && let Ok(x11) = X11SoftDisplayBackend::connect()
        {
            return x11;
        }
    }

    #[cfg(all(target_os = "linux", feature = "fbdev"))]
    {
        if let Ok(fbdev) = FbdevDisplayBackend::open_default() {
            return fbdev;
        }
    }

    let _ = has_desktop;
    Arc::new(HeadlessDisplayBackend)
}

/// Runs `work` with the best available headful [`DisplayBackend`] for this platform/build.
///
/// When `feature = "native"` is enabled and a desktop session is active (or on macOS/Windows),
/// delegates to `run_with_native_gui` so AppKit/Win32/Wayland/X11 own the main thread.
/// Otherwise (for example, Linux console `/dev/fb0` or lightweight `x11-soft` PS3 builds),
/// constructs [`default_display_backend`] directly and runs `work` on the current thread.
#[cfg(not(target_family = "wasm"))]
pub fn run_with_gui<R, F>(work: F) -> R
where
    R: Send + 'static,
    F: FnOnce(Arc<dyn DisplayBackend>) -> R + Send + 'static,
{
    #[cfg(feature = "native")]
    {
        let use_native = cfg!(any(target_os = "macos", target_os = "windows"))
            || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if use_native {
            return run_with_native_gui(move |backend| work(backend));
        }
    }
    let backend = default_display_backend();
    work(backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_headful_detection_and_default_backend() {
        let has_default = has_default_headful_backend();
        #[cfg(all(
            feature = "native",
            not(target_family = "wasm"),
            not(target_os = "macos")
        ))]
        assert_eq!(has_default, detect_headful_environment());
        #[cfg(target_family = "wasm")]
        assert!(!detect_headful_environment());
        #[cfg(not(any(
            all(
                feature = "native",
                not(target_family = "wasm"),
                not(target_os = "macos")
            ),
            all(unix, not(target_os = "macos"), feature = "x11-soft"),
            all(target_os = "linux", feature = "fbdev")
        )))]
        assert!(!has_default);

        let backend = default_display_backend();
        if !has_default {
            assert!(!backend.is_headful());
        } else if cfg!(all(
            feature = "native",
            not(target_family = "wasm"),
            not(target_os = "macos")
        )) {
            assert!(backend.is_headful());
        }
    }
}
