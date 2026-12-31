//! # Ristretto GUI
//!
//! Cross-platform display, windowing, software framebuffer compositor, and native `winit` + `wgpu`
//! presentation backend for Ristretto AWT/Swing, Applets, and JNLP applications.

#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        reason = "GUI unit tests use assertions in Result-returning tests"
    )
)]

pub mod host_bridge;
pub mod keycodes;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod native_backend;
pub mod virtual_backend;
pub mod widgets;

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

/// Auto-detects whether the host OS currently provides a headful graphical desktop session,
/// matching `HotSpot`'s `GraphicsEnvironment.isHeadless()` heuristic.
#[must_use]
pub fn detect_headful_environment() -> bool {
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

/// Returns `true` when [`default_display_backend`] can construct a headful native display backend
/// for the current platform and environment without actually allocating it yet.
#[must_use]
pub fn has_default_headful_backend() -> bool {
    #[cfg(all(
        feature = "native",
        not(target_family = "wasm"),
        not(target_os = "macos")
    ))]
    {
        detect_headful_environment()
    }
    #[cfg(not(all(
        feature = "native",
        not(target_family = "wasm"),
        not(target_os = "macos")
    )))]
    {
        false
    }
}

/// Creates a default [`DisplayBackend`] suitable for the current platform and environment
/// (returns [`HeadlessDisplayBackend`] when headless or when the `native` feature is disabled).
#[must_use]
pub fn default_display_backend() -> Arc<dyn DisplayBackend> {
    #[cfg(all(
        feature = "native",
        not(target_family = "wasm"),
        not(target_os = "macos")
    ))]
    {
        if detect_headful_environment()
            && let Ok(native) = NativeDisplayBackend::new_background()
        {
            return native;
        }
    }
    Arc::new(HeadlessDisplayBackend)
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
        #[cfg(not(all(
            feature = "native",
            not(target_family = "wasm"),
            not(target_os = "macos")
        )))]
        assert!(!has_default);

        let backend = default_display_backend();
        assert_eq!(backend.is_headful(), has_default);
    }
}
