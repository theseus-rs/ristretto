//! Host `OpenJDK` discovery helpers (JDK 8–25) for differential parity integration tests.

use std::cmp::Ordering;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Returns `true` when tests must fail hard instead of silently skipping when a host JDK is
/// unavailable (true under `CI=1`/`CI=true` or `RISTRETTO_REQUIRE_JDK=1`).
#[must_use]
pub fn strict_jdk_required() -> bool {
    let truthy = |key: &str| {
        env::var(key).is_ok_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("0")
                && !trimmed.eq_ignore_ascii_case("false")
        })
    };
    truthy("CI") || truthy("RISTRETTO_REQUIRE_JDK")
}

/// Returns the executable path for `tool` inside `jdk_home/bin`, appending the platform
/// executable suffix (e.g., `.exe` on Windows).
#[must_use]
pub fn tool_path(jdk_home: &Path, tool: &str) -> PathBuf {
    tool_in_bin(&jdk_home.join("bin"), tool)
}

/// Returns the executable path for `tool` inside a JDK `bin` directory, appending the platform
/// executable suffix (e.g., `.exe` on Windows).
#[must_use]
pub fn tool_in_bin(bin_dir: &Path, tool: &str) -> PathBuf {
    bin_dir.join(format!("{tool}{}", env::consts::EXE_SUFFIX))
}

/// Returns the `~/.ristretto/<os-arch>` platform directory name for the current host, if known.
#[must_use]
pub const fn host_ristretto_platform() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("macos-aarch64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("macos-x64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x64")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("linux-aarch64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x64")
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        Some("windows-aarch64")
    } else {
        None
    }
}

/// Returns the user's home directory from `HOME` or (on Windows) `USERPROFILE`.
#[must_use]
fn user_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Returns `true` if a directory name represents the requested JDK `major` version
/// (e.g., `"25"`, `"25.0.5.0.10"`, `"25+36"`, `"25-ea"`, or for Java 8 `"8"`, `"8.0.442"`, `"1.8.0_442"`),
/// rejecting `"250"` or `"21.0.25"`.
#[must_use]
pub fn is_major_dir(major: u32, name: &str) -> bool {
    let prefix = major.to_string();
    if let Some(rest) = name.strip_prefix(&prefix) {
        return rest.is_empty() || rest.starts_with(['.', '+', '-', '_']);
    }
    if major == 8
        && let Some(rest) = name.strip_prefix("1.8")
    {
        return rest.is_empty() || rest.starts_with(['.', '+', '-', '_']);
    }
    false
}

/// Returns `true` if a directory name represents a JDK 25 installation (e.g., `"25"`,
/// `"25.0.5.0.10"`, `"25+36"`, `"25-ea"`), rejecting `"250"` or `"21.0.25"`.
#[must_use]
pub fn is_major_25_dir(name: &str) -> bool {
    is_major_dir(25, name)
}

/// Parses numeric version segments from a JDK directory name for descending numerical sorting.
#[must_use]
fn numeric_version_key(name: &str) -> Vec<u64> {
    name.split(['.', '+', '-', '_'])
        .map_while(|part| part.parse::<u64>().ok())
        .collect()
}

/// Compares two JDK version directory names in descending version order (newest first).
fn cmp_version_dir_desc(a: &str, b: &str) -> Ordering {
    numeric_version_key(b)
        .cmp(&numeric_version_key(a))
        .then_with(|| b.cmp(a))
}

/// Returns `true` if `java -version` or `<tool> --version` output reports the requested `major` version.
#[must_use]
pub fn is_major_version_output(major: u32, output: &str) -> bool {
    for line in output.lines() {
        if let Some((_, after)) = line.split_once("version \"")
            && let Some((version, _)) = after.split_once('"')
        {
            return is_major_dir(major, version);
        }
        for token in line.split_whitespace() {
            let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ','));
            if is_major_dir(major, trimmed) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if `java -version` or `<tool> --version` output reports major version 25.
///
/// Accepts `"25"`, `"25.0.5"`, `"25+36"`, and `"25-ea"` while rejecting older releases whose
/// update or build numbers happen to contain `25` (such as `"21.0.25"`).
#[must_use]
pub fn is_major_25_version_output(output: &str) -> bool {
    is_major_version_output(25, output)
}

/// Expands a candidate JDK installation directory into its home path(s), checking
/// `Contents/Home` first on macOS.
fn expand_jdk_home_candidates(root: PathBuf, out: &mut Vec<PathBuf>) {
    if cfg!(target_os = "macos") {
        out.push(root.join("Contents").join("Home"));
    }
    out.push(root);
}

/// Verifies that `tool` executes on the current host and reports `OpenJDK` `major` version.
fn verify_tool_is_openjdk(major: u32, tool_bin: &Path, is_java: bool) -> bool {
    let flag = if is_java || major == 8 {
        "-version"
    } else {
        "--version"
    };
    let Ok(output) = Command::new(tool_bin).arg(flag).output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    is_major_version_output(major, &combined)
}

/// Locates a host-runnable `OpenJDK` home directory for `major` (e.g., `8`, `11`, `17`, `21`, `25`)
/// containing all `required_tools` under `bin/` and all `required_paths` relative to `JAVA_HOME`.
#[must_use]
pub fn find_openjdk_home(
    major: u32,
    required_tools: &[&str],
    required_paths: &[&str],
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let env_var = format!("RISTRETTO_JDK_{major}_HOME");
    if let Some(home) = env::var_os(&env_var) {
        expand_jdk_home_candidates(PathBuf::from(home), &mut candidates);
    }

    if let (Some(home), Some(platform)) = (user_home_dir(), host_ristretto_platform()) {
        let platform_dir = home.join(".ristretto").join(platform);
        if let Ok(entries) = fs::read_dir(&platform_dir) {
            let mut matched: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    is_major_dir(major, &name).then(|| (name, entry.path()))
                })
                .collect();
            matched.sort_by(|(a, _), (b, _)| cmp_version_dir_desc(a, b));
            for (_, path) in matched {
                expand_jdk_home_candidates(path, &mut candidates);
            }
        }
    }

    if let Some(java_home) = env::var_os("JAVA_HOME") {
        expand_jdk_home_candidates(PathBuf::from(java_home), &mut candidates);
    }

    for candidate in candidates {
        if !required_paths
            .iter()
            .all(|rel| candidate.join(rel).exists())
        {
            continue;
        }
        if !required_tools
            .iter()
            .all(|tool| tool_path(&candidate, tool).is_file())
        {
            continue;
        }
        let java_bin = tool_path(&candidate, "java");
        let verified = if java_bin.is_file() {
            verify_tool_is_openjdk(major, &java_bin, true)
        } else if let Some(first_tool) = required_tools.first() {
            verify_tool_is_openjdk(major, &tool_path(&candidate, first_tool), false)
        } else {
            false
        };
        if verified {
            return Some(candidate);
        }
    }

    None
}

/// Locates a host-runnable `OpenJDK` 25 home directory containing all `required_tools` under
/// `bin/` and all `required_paths` relative to `JAVA_HOME` (e.g., `lib/modules`, `jmods`).
#[must_use]
pub fn find_openjdk_25_home(required_tools: &[&str], required_paths: &[&str]) -> Option<PathBuf> {
    find_openjdk_home(25, required_tools, required_paths)
}

/// Locates `OpenJDK` 25 or panics under strict CI mode.
///
/// Behaves like [`find_openjdk_25_home`], except panics with an actionable diagnostic when
/// [`strict_jdk_required`] is `true` (`CI=1` or `RISTRETTO_REQUIRE_JDK=1`).
///
/// # Panics
///
/// Panics if `OpenJDK` 25 cannot be located while [`strict_jdk_required`] is `true`.
#[must_use]
pub fn require_openjdk_25_home(
    required_tools: &[&str],
    required_paths: &[&str],
) -> Option<PathBuf> {
    if let Some(home) = find_openjdk_25_home(required_tools, required_paths) {
        return Some(home);
    }
    assert!(
        !strict_jdk_required(),
        "OpenJDK 25 with tools {required_tools:?} and paths {required_paths:?} is required when \
         CI or RISTRETTO_REQUIRE_JDK is set, but none was found via RISTRETTO_JDK_25_HOME, \
         ~/.ristretto, or JAVA_HOME"
    );
    None
}

/// Locates the `bin/` directory of a host-runnable `OpenJDK` 25 installation containing all
/// `required_tools`.
#[must_use]
pub fn find_openjdk_25_bin(required_tools: &[&str]) -> Option<PathBuf> {
    find_openjdk_25_home(required_tools, &[]).map(|home| home.join("bin"))
}

/// Locates a host-runnable `OpenJDK` 25 executable for `tool`, checking `~/.ristretto`,
/// `JAVA_HOME`, and finally `PATH`.
#[must_use]
pub fn find_openjdk_25_tool(tool: &str) -> Option<PathBuf> {
    if let Some(home) = find_openjdk_25_home(&[tool], &[]) {
        return Some(tool_path(&home, tool));
    }
    let bare = PathBuf::from(format!("{tool}{}", env::consts::EXE_SUFFIX));
    verify_tool_is_openjdk(25, &bare, tool == "java").then_some(bare)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_major_25_dir() {
        assert!(is_major_25_dir("25"));
        assert!(is_major_25_dir("25.0.5"));
        assert!(is_major_25_dir("25.0.5.0.10"));
        assert!(is_major_25_dir("25+36"));
        assert!(is_major_25_dir("25-ea"));

        assert!(!is_major_25_dir("250"));
        assert!(!is_major_25_dir("21.0.25"));
        assert!(!is_major_25_dir("17.0.25.1"));
        assert!(!is_major_25_dir("11.0.25"));
        assert!(!is_major_25_dir(""));
    }

    #[test]
    fn test_cmp_version_dir_desc_is_numeric() {
        let mut versions = vec!["25", "25.0.4.10.1", "25.0.10.0.1", "25.0.5.0.10"];
        versions.sort_by(|a, b| cmp_version_dir_desc(a, b));
        assert_eq!(
            versions,
            vec!["25.0.10.0.1", "25.0.5.0.10", "25.0.4.10.1", "25"]
        );
    }

    #[test]
    fn test_is_major_25_version_output() {
        assert!(is_major_25_version_output(
            "openjdk version \"25\" 2025-09-16"
        ));
        assert!(is_major_25_version_output(
            "openjdk version \"25.0.5\" 2026-10-20 LTS"
        ));
        assert!(is_major_25_version_output("openjdk version \"25+36\""));
        assert!(is_major_25_version_output("openjdk version \"25-ea\""));
        assert!(is_major_25_version_output("javac 25"));
        assert!(is_major_25_version_output("jar 25.0.5"));
        assert!(is_major_25_version_output("javadoc 25.0.4"));
        assert!(is_major_25_version_output("jshell 25-ea"));

        assert!(!is_major_25_version_output(
            "openjdk version \"11.0.25\" 2024-10-15"
        ));
        assert!(!is_major_25_version_output(
            "openjdk version \"17.0.25.1\" 2025-10-21"
        ));
        assert!(!is_major_25_version_output(
            "openjdk version \"21.0.25\" 2026-04-21"
        ));
        assert!(!is_major_25_version_output("javac 21.0.25"));
        assert!(!is_major_25_version_output("openjdk version \"250.0.1\""));
    }

    #[test]
    fn test_is_major_dir_and_version_output_across_lts() {
        assert!(is_major_dir(8, "8"));
        assert!(is_major_dir(8, "8.0.442.06.1"));
        assert!(is_major_dir(8, "1.8.0_442"));
        assert!(!is_major_dir(8, "18.0.1"));
        assert!(is_major_version_output(
            8,
            "openjdk version \"1.8.0_442\"\nOpenJDK Runtime Environment"
        ));
        assert!(is_major_version_output(8, "javac 1.8.0_442"));
        assert!(is_major_version_output(
            11,
            "openjdk version \"11.0.25\" 2024-10-15"
        ));
        assert!(is_major_version_output(
            17,
            "openjdk version \"17.0.14\" 2025-01-21"
        ));
        assert!(is_major_version_output(
            21,
            "openjdk version \"21.0.6\" 2025-01-21"
        ));
        assert!(!is_major_version_output(
            17,
            "openjdk version \"21.0.17\" 2026-01-21"
        ));
    }
}
