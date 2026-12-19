//! Java `AppletViewer` library and CLI for the Ristretto JVM.
//!
//! `ristretto_appletviewer` parses standard HTML `<applet>`, `<object>`, and `<embed>` tags,
//! compiles its clean-room `java.applet.AppletStub` / `AppletContext` / `netscape.javascript.JSObject`
//! harness via `ristretto_compiler`, enforces VM-level sandboxing via `SandboxPolicy`, and hosts
//! both classic AWT `java.applet.Applet` and Swing `javax.swing.JApplet` applets across Java 8–25.

#![forbid(unsafe_code)]

pub mod error;
pub mod html;
pub mod runtime;

pub use error::{AppletViewerError, Result};
pub use html::{AppletDescriptor, parse_html, parse_html_file};
pub use runtime::{AppletLaunchOptions, AppletViewer, compile_applet_runtime_classes};
