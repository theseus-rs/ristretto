//! Runtime graphical display detection for headful desktop conformance tests.

use crate::common::{java, process};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

static GRAPHICAL_DISPLAY_AVAILABLE: OnceLock<bool> = OnceLock::new();

/// Returns `true` when the host runner has an active graphical display capable of creating
/// AWT top-level windows in reference `OpenJDK`.
#[must_use]
pub fn has_graphical_display(java_home: &Path) -> bool {
    *GRAPHICAL_DISPLAY_AVAILABLE.get_or_init(|| probe_graphical_display(java_home))
}

fn probe_graphical_display(java_home: &Path) -> bool {
    if std::env::var("CONFORMANCE_SKIP_HEADFUL")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    {
        return false;
    }

    #[cfg(target_os = "linux")]
    {
        let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if !has_x11 && !has_wayland {
            return false;
        }
    }

    let Ok(dir) = tempfile::tempdir() else {
        return false;
    };
    let source = dir.path().join("DisplayProbe.java");
    let code = r#"
import java.awt.Frame;
import java.awt.GraphicsEnvironment;

public class DisplayProbe {
    public static void main(String[] args) {
        if (GraphicsEnvironment.isHeadless()) {
            System.exit(1);
        }
        Frame frame = new Frame("display-probe");
        frame.setSize(64, 64);
        frame.pack();
        frame.dispose();
    }
}
"#;
    if std::fs::write(&source, code).is_err() {
        return false;
    }
    if java::compile_sources(
        java_home,
        dir.path(),
        dir.path(),
        std::slice::from_ref(&source),
        &[],
        None,
        false,
        Duration::from_secs(30),
    )
    .is_err()
    {
        return false;
    }
    let mut cmd = java::command(java_home, "java");
    cmd.args(["-cp", &dir.path().to_string_lossy(), "DisplayProbe"])
        .current_dir(dir.path());
    process::run(&mut cmd, Duration::from_secs(15)).is_ok_and(|output| output.success())
}
