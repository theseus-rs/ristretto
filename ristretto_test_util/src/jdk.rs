//! Locate the native OpenJDK 25 installation used by command-line tool parity tests.

use std::env;
use std::path::PathBuf;

/// Return a JDK 25 home with a Java compiler. Prefer an explicitly selected installation,
/// followed by the Ristretto cache for the host platform.
#[must_use]
pub fn jdk25_home() -> Option<PathBuf> {
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "x86",
        arch => arch,
    };
    let cache = env::home_dir().map(|home| {
        let root = home
            .join(".ristretto")
            .join(format!("{}-{arch}", env::consts::OS))
            .join("25");
        if cfg!(target_os = "macos") {
            root.join("Contents/Home")
        } else {
            root
        }
    });
    [
        env::var_os("RISTRETTO_JDK_25_HOME").map(PathBuf::from),
        env::var_os("JAVA_HOME").map(PathBuf::from),
        cache,
    ]
    .into_iter()
    .flatten()
    .find(|home| {
        home.join("bin")
            .join(format!("javac{}", env::consts::EXE_SUFFIX))
            .is_file()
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
    let tool = jdk25_home()?
        .join("bin")
        .join(format!("{name}{}", env::consts::EXE_SUFFIX));
    tool.is_file().then_some(tool)
}
