//! `OpenJDK`-compatible `$OUTPUT/release` metadata file generation.

use crate::resolver::ModuleGraph;
use indexmap::IndexMap;
use std::collections::BTreeMap;

/// Default Java version used when `java.base` does not carry a module version string.
const DEFAULT_JAVA_VERSION: &str = "25.0.0";

/// Generate the `OpenJDK`-compatible `release` file contents for a linked runtime image.
///
/// Emits sorted `KEY="VALUE"` lines including `JAVA_VERSION`, `JAVA_RUNTIME_VERSION`, `OS_NAME`,
/// `OS_ARCH`, `MODULES`, and any additional properties supplied by plugins or user configuration.
#[must_use]
pub fn generate_release_file(
    graph: &ModuleGraph,
    plugin_properties: &IndexMap<String, String>,
    extra_properties: &IndexMap<String, String>,
    vm_options: &[String],
) -> String {
    let mut props: BTreeMap<String, String> = BTreeMap::new();

    // Derive JAVA_VERSION and JAVA_RUNTIME_VERSION from java.base (or fallback).
    let raw_version = graph
        .get("java.base")
        .and_then(|src| src.description.version.as_deref())
        .unwrap_or(DEFAULT_JAVA_VERSION);
    let java_version = strip_version_prerelease_and_build(raw_version);
    props.insert("JAVA_VERSION".to_string(), java_version.to_string());
    props.insert("JAVA_RUNTIME_VERSION".to_string(), raw_version.to_string());

    // Derive OS_NAME and OS_ARCH from java.base's ModuleTarget (or host platform fallback).
    let (os_name, os_arch) = graph
        .get("java.base")
        .and_then(|src| src.description.target_platform.as_deref())
        .map_or_else(host_os_and_arch, map_target_platform);
    props.insert("OS_NAME".to_string(), os_name);
    props.insert("OS_ARCH".to_string(), os_arch);

    // Space-separated topologically sorted list of resolved modules.
    props.insert("MODULES".to_string(), graph.modules.join(" "));

    if !vm_options.is_empty() {
        let joined = vm_options
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            props.insert("JLINK_VM_OPTIONS".to_string(), joined);
        }
    }

    for (key, value) in plugin_properties {
        props.insert(key.clone(), value.clone());
    }
    for (key, value) in extra_properties {
        props.insert(key.clone(), value.clone());
    }

    let mut out = String::new();
    for (key, value) in props {
        out.push_str(&key);
        out.push_str("=\"");
        out.push_str(&escape_release_value(&value));
        out.push_str("\"\n");
    }
    out
}

/// Detect whether the resolved `java.base` target platform is Windows.
#[must_use]
pub(crate) fn is_windows_target(graph: &ModuleGraph) -> bool {
    if let Some(platform) = graph
        .get("java.base")
        .and_then(|src| src.description.target_platform.as_deref())
    {
        return platform.to_ascii_lowercase().starts_with("windows");
    }
    cfg!(windows)
}

fn strip_version_prerelease_and_build(version: &str) -> &str {
    let without_build = version.split_once('+').map_or(version, |(v, _)| v);
    without_build
        .split_once('-')
        .map_or(without_build, |(v, _)| v)
}

fn map_target_platform(platform: &str) -> (String, String) {
    let lower = platform.to_ascii_lowercase();
    let Some((os_part, arch_part)) = lower.split_once('-') else {
        return (platform.to_string(), std::env::consts::ARCH.to_string());
    };

    let os_name = match os_part {
        "linux" => "Linux".to_string(),
        "macos" | "osx" | "darwin" => "Darwin".to_string(),
        "windows" => "Windows".to_string(),
        "aix" => "AIX".to_string(),
        "bsd" | "freebsd" => "FreeBSD".to_string(),
        other => capitalize_first(other),
    };

    let os_arch = match arch_part {
        "amd64" | "x86_64" | "x64" => {
            if os_part == "windows" {
                "amd64".to_string()
            } else {
                "x86_64".to_string()
            }
        }
        "aarch64" | "arm64" => "aarch64".to_string(),
        other => other.to_string(),
    };

    (os_name, os_arch)
}

fn host_os_and_arch() -> (String, String) {
    let os = match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        "windows" => "Windows",
        other => other,
    };
    (os.to_string(), std::env::consts::ARCH.to_string())
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().to_string();
    out.push_str(chars.as_str());
    out
}

fn escape_release_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_map_target_platform() {
        assert_eq!(
            map_target_platform("linux-amd64"),
            ("Linux".to_string(), "x86_64".to_string())
        );
        assert_eq!(
            map_target_platform("macos-aarch64"),
            ("Darwin".to_string(), "aarch64".to_string())
        );
        assert_eq!(
            map_target_platform("windows-amd64"),
            ("Windows".to_string(), "amd64".to_string())
        );
        assert_eq!(
            map_target_platform("aix-ppc64"),
            ("AIX".to_string(), "ppc64".to_string())
        );
        assert_eq!(
            map_target_platform("freebsd-amd64"),
            ("FreeBSD".to_string(), "x86_64".to_string())
        );
        assert_eq!(
            map_target_platform("bsd-arm64"),
            ("FreeBSD".to_string(), "aarch64".to_string())
        );
        assert_eq!(
            map_target_platform("solaris-sparcv9"),
            ("Solaris".to_string(), "sparcv9".to_string())
        );
        assert_eq!(
            map_target_platform("customos"),
            ("customos".to_string(), std::env::consts::ARCH.to_string())
        );
        assert_eq!(
            map_target_platform("-riscv64"),
            (String::new(), "riscv64".to_string())
        );
    }

    #[test]
    fn test_escape_release_value() {
        assert_eq!(
            escape_release_value(r#"foo "bar"\baz"#),
            r#"foo \"bar\"\\baz"#
        );
        assert_eq!(escape_release_value("line1\nline2\r"), r"line1\nline2\r");
    }

    #[test]
    fn test_capitalize_first_and_release_blank_vm_options() {
        assert_eq!(capitalize_first(""), "");
        assert_eq!(capitalize_first("solaris"), "Solaris");

        let graph = ModuleGraph {
            modules: vec!["demo.mod".to_string()],
            sources: IndexMap::new(),
            requires_edges: BTreeMap::new(),
            service_bindings: Vec::new(),
            warnings: Vec::new(),
        };
        let mut plugin_props = IndexMap::new();
        plugin_props.insert("PLUGIN_KEY".to_string(), "val".to_string());
        let extra_props = IndexMap::new();
        let release = generate_release_file(
            &graph,
            &plugin_props,
            &extra_props,
            &["   ".to_string(), "\t".to_string()],
        );
        assert!(!release.contains("JLINK_VM_OPTIONS"));
        assert!(release.contains("PLUGIN_KEY=\"val\"\n"));
        assert!(release.contains("JAVA_VERSION=\"25.0.0\"\n"));
        assert_eq!(is_windows_target(&graph), cfg!(windows));
    }
}
