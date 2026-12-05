//! Locate the native `OpenJDK` 25 installation used by command-line tool parity tests.

use std::env;
use std::path::{Path, PathBuf};

/// Return the Ristretto JDK cache location for this operating system and architecture.
#[must_use]
pub fn cached_jdk_home(major: u16) -> Option<PathBuf> {
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "x86",
        arch => arch,
    };
    env::home_dir().map(|home| {
        let root = home
            .join(".ristretto")
            .join(format!("{}-{arch}", env::consts::OS))
            .join(major.to_string());
        if cfg!(target_os = "macos") {
            root.join("Contents/Home")
        } else {
            root
        }
    })
}

/// Build the native executable path for a tool in a JDK installation.
#[must_use]
pub fn tool_path(home: &Path, name: &str) -> PathBuf {
    home.join("bin")
        .join(format!("{name}{}", env::consts::EXE_SUFFIX))
}

/// Return a JDK 25 home with a Java compiler. Prefer an explicitly selected installation,
/// followed by the Ristretto cache for the host platform.
#[must_use]
pub fn jdk25_home() -> Option<PathBuf> {
    [
        env::var_os("RISTRETTO_JDK_25_HOME").map(PathBuf::from),
        env::var_os("JAVA_HOME").map(PathBuf::from),
        cached_jdk_home(25),
    ]
    .into_iter()
    .flatten()
    .find(|home| {
        tool_path(home, "javac").is_file()
            && std::fs::read_to_string(home.join("release")).is_ok_and(|release| {
                release.lines().any(|line| {
                    line.strip_prefix("JAVA_VERSION=\"")
                        .and_then(|value| value.strip_suffix('"'))
                        .is_some_and(|version| version.split(['.', '+', '-']).next() == Some("25"))
                })
            })
    })
}

/// Return the host executable for an installed JDK 25 tool.
#[must_use]
pub fn jdk25_tool(name: &str) -> Option<PathBuf> {
    let tool = tool_path(&jdk25_home()?, name);
    tool.is_file().then_some(tool)
}
