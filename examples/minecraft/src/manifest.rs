//! Mojang Piston Meta manifest schema, OS/architecture rule evaluation, and library resolution.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use url::Url;

/// Official Mojang Piston Meta v2 version manifest URL.
pub(crate) const VERSION_MANIFEST_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

/// Official Mojang asset object base URL.
pub(crate) const ASSET_OBJECTS_BASE_URL: &str = "https://resources.download.minecraft.net";

/// Host platform identity expressed in Mojang manifest vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Platform {
    /// `"osx"`, `"linux"`, or `"windows"`.
    pub(crate) os_name: &'static str,
    /// `"arm64"`, `"x86_64"`, or `"x86"`.
    pub(crate) arch: &'static str,
}

impl Platform {
    /// Detects the current host OS and CPU architecture.
    pub(crate) fn current() -> Result<Self, String> {
        let os_name = match std::env::consts::OS {
            "macos" => "osx",
            "linux" => "linux",
            "windows" => "windows",
            other => return Err(format!("unsupported host OS for Minecraft: {other}")),
        };
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x86_64",
            "x86" => "x86",
            other => {
                return Err(format!(
                    "unsupported host architecture for Minecraft: {other}"
                ));
            }
        };
        Ok(Self { os_name, arch })
    }

    /// Returns `"64"` or `"32"` for legacy `${arch}` native classifier placeholders.
    pub(crate) fn arch_bits(&self) -> &'static str {
        if self.arch == "x86" { "32" } else { "64" }
    }
}

/// Top-level `version_manifest_v2.json` document.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct VersionManifest {
    pub(crate) latest: LatestVersions,
    pub(crate) versions: Vec<VersionSummary>,
}

/// Latest release and snapshot pointers.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct LatestVersions {
    pub(crate) release: String,
    pub(crate) snapshot: String,
}

/// Single version entry inside `version_manifest_v2.json`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct VersionSummary {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) version_type: String,
    pub(crate) url: String,
    pub(crate) sha1: String,
}

/// Detailed `<version>.json` document published by Mojang.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VersionDetails {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) version_type: String,
    pub(crate) main_class: String,
    pub(crate) assets: String,
    pub(crate) asset_index: AssetIndexRef,
    pub(crate) downloads: VersionDownloads,
    pub(crate) java_version: Option<JavaVersionSpec>,
    pub(crate) libraries: Vec<Library>,
    pub(crate) arguments: Option<Arguments>,
    pub(crate) minecraft_arguments: Option<String>,
}

/// Reference to an asset index JSON file.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AssetIndexRef {
    pub(crate) id: String,
    pub(crate) sha1: String,
    pub(crate) size: u64,
    pub(crate) total_size: u64,
    pub(crate) url: String,
}

/// Download entries inside `<version>.json`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct VersionDownloads {
    pub(crate) client: DownloadArtifact,
    pub(crate) client_mappings: Option<DownloadArtifact>,
}

/// Single downloadable file with SHA-1 hash and byte length.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct DownloadArtifact {
    pub(crate) sha1: String,
    pub(crate) size: u64,
    pub(crate) url: String,
    pub(crate) path: Option<String>,
}

/// Minimum/recommended Java runtime version declared in `<version>.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JavaVersionSpec {
    pub(crate) component: String,
    pub(crate) major_version: u32,
}

/// Library entry inside `<version>.json`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Library {
    pub(crate) name: String,
    pub(crate) downloads: Option<LibraryDownloads>,
    pub(crate) rules: Option<Vec<Rule>>,
    pub(crate) natives: Option<HashMap<String, String>>,
    pub(crate) extract: Option<ExtractSpec>,
}

/// Artifact and optional classifier downloads for a library.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct LibraryDownloads {
    pub(crate) artifact: Option<DownloadArtifact>,
    pub(crate) classifiers: Option<HashMap<String, DownloadArtifact>>,
}

/// Exclusion filter for legacy extracted native JARs.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ExtractSpec {
    #[serde(default)]
    pub(crate) exclude: Vec<String>,
}

/// Modern Mojang `arguments` section.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Arguments {
    #[serde(default)]
    pub(crate) game: Vec<ArgumentItem>,
    #[serde(default)]
    pub(crate) jvm: Vec<ArgumentItem>,
}

/// An entry in `arguments.game` or `arguments.jvm`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum ArgumentItem {
    Simple(String),
    Conditional {
        rules: Vec<Rule>,
        value: ArgumentValue,
    },
}

/// Value of a conditional argument entry.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum ArgumentValue {
    Single(String),
    Multiple(Vec<String>),
}

/// Mojang allow/disallow rule conditioned on OS and/or launcher feature flags.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Rule {
    pub(crate) action: RuleAction,
    pub(crate) os: Option<OsRule>,
    pub(crate) features: Option<HashMap<String, bool>>,
}

/// Rule disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RuleAction {
    Allow,
    Disallow,
}

/// OS selector inside a Mojang rule.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsRule {
    pub(crate) name: Option<String>,
    pub(crate) arch: Option<String>,
}

/// Asset index file listing every game resource object.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct AssetIndex {
    pub(crate) objects: HashMap<String, AssetObject>,
}

/// Single asset object entry.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct AssetObject {
    pub(crate) hash: String,
    pub(crate) size: u64,
}

/// A resolved library JAR to download and place on the classpath and/or extract natives from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedLibrary {
    pub(crate) name: String,
    pub(crate) relative_path: PathBuf,
    pub(crate) url: String,
    pub(crate) sha1: String,
    pub(crate) size: u64,
    pub(crate) add_to_classpath: bool,
    pub(crate) extract_natives: bool,
    pub(crate) extract_excludes: Vec<String>,
}

/// Evaluates a Mojang rule list against the given platform and active feature map.
pub(crate) fn rules_allow(
    rules: Option<&[Rule]>,
    platform: &Platform,
    features: &HashMap<&str, bool>,
) -> bool {
    let Some(rules) = rules else {
        return true;
    };
    if rules.is_empty() {
        return true;
    }

    let mut allowed = false;
    for rule in rules {
        if rule_matches(rule, platform, features) {
            allowed = rule.action == RuleAction::Allow;
        }
    }
    allowed
}

fn rule_matches(rule: &Rule, platform: &Platform, features: &HashMap<&str, bool>) -> bool {
    if let Some(os) = &rule.os {
        if let Some(name) = &os.name
            && name != platform.os_name
        {
            return false;
        }
        if let Some(arch) = &os.arch
            && !arch_matches(arch, platform.arch)
        {
            return false;
        }
    }
    if let Some(req_features) = &rule.features {
        for (key, &expected) in req_features {
            let actual = features.get(key.as_str()).copied().unwrap_or(false);
            if actual != expected {
                return false;
            }
        }
    }
    true
}

fn arch_matches(rule_arch: &str, host_arch: &str) -> bool {
    match rule_arch {
        "arm64" | "aarch64" => host_arch == "arm64",
        "x86_64" | "x64" | "amd64" => host_arch == "x86_64",
        "x86" | "i386" | "i686" => host_arch == "x86",
        other => other == host_arch,
    }
}

/// Validates that `value` is a safe single path segment (no separators, `..`, `:`, or NUL).
pub(crate) fn validate_single_segment_id(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value
            .chars()
            .any(|ch| matches!(ch, '/' | '\\' | '\0' | ':') || ch.is_control())
    {
        return Err(format!(
            "invalid {label} '{value}': must be a safe single path segment"
        ));
    }
    Ok(())
}

/// Validates that `value` is a 40-character ASCII hexadecimal SHA-1 digest.
pub(crate) fn validate_sha1_hex(label: &str, value: &str) -> Result<(), String> {
    if value.len() != 40 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid {label} '{value}': expected 40 ASCII hex characters"
        ));
    }
    Ok(())
}

/// Validates that `raw` is a clean relative path containing only normal path segments.
pub(crate) fn validate_relative_path(label: &str, raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty()
        || raw
            .chars()
            .any(|ch| matches!(ch, '\\' | '\0' | ':') || ch.is_control())
    {
        return Err(format!("invalid {label} '{raw}': unsafe relative path"));
    }
    let mut clean = PathBuf::new();
    let mut count = 0usize;
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(part) => {
                clean.push(part);
                count += 1;
            }
            _ => {
                return Err(format!(
                    "invalid {label} '{raw}': path must contain only normal relative segments"
                ));
            }
        }
    }
    if count == 0 {
        return Err(format!("invalid {label} '{raw}': empty relative path"));
    }
    Ok(clean)
}

/// Validates that `raw` is a well-formed `https://` URL with a host.
pub(crate) fn validate_https_url(label: &str, raw: &str) -> Result<(), String> {
    let parsed = Url::parse(raw).map_err(|err| format!("invalid {label} '{raw}': {err}"))?;
    if parsed.scheme() != "https" || parsed.host().is_none() {
        return Err(format!(
            "invalid {label} '{raw}': must use https:// with a host"
        ));
    }
    Ok(())
}

/// Parses a Maven coordinate (`group:artifact:version[:classifier]`) into a relative path under
/// `libraries/` and an optional classifier string.
pub(crate) fn maven_coordinate_to_path(name: &str) -> Result<(PathBuf, Option<&str>), String> {
    let mut parts = name.split(':');
    let group = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("invalid Maven coordinate '{name}': missing group"))?;
    let artifact = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("invalid Maven coordinate '{name}': missing artifact"))?;
    let version = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("invalid Maven coordinate '{name}': missing version"))?;
    let classifier = match parts.next() {
        Some("") => {
            return Err(format!(
                "invalid Maven coordinate '{name}': empty classifier"
            ));
        }
        other => other,
    };
    if parts.next().is_some() {
        return Err(format!(
            "invalid Maven coordinate '{name}': too many segments"
        ));
    }

    let mut path = PathBuf::new();
    for segment in group.split('.') {
        validate_single_segment_id("Maven group segment", segment)?;
        path.push(segment);
    }
    validate_single_segment_id("Maven artifact", artifact)?;
    validate_single_segment_id("Maven version", version)?;
    if let Some(cls) = classifier {
        validate_single_segment_id("Maven classifier", cls)?;
    }
    path.push(artifact);
    path.push(version);
    let filename = match classifier {
        Some(cls) => format!("{artifact}-{version}-{cls}.jar"),
        None => format!("{artifact}-{version}.jar"),
    };
    path.push(filename);
    Ok((path, classifier))
}

/// Checks whether a modern `:natives-*` Maven classifier belongs to `platform`.
///
/// Mojang's `1.21.x` manifests often apply `os.name == "osx"` to both `natives-macos` (x64) and
/// `natives-macos-arm64`, so architecture filtering prevents downloading or extracting binaries
/// built for another CPU architecture.
pub(crate) fn native_classifier_matches(classifier: &str, platform: &Platform) -> bool {
    let Some(spec) = classifier.strip_prefix("natives-") else {
        return true;
    };
    match (platform.os_name, platform.arch) {
        ("osx", "arm64") => spec == "macos-arm64" || spec == "osx-arm64",
        ("osx", "x86_64") => {
            spec == "macos" || spec == "macos-patch" || spec == "osx" || spec == "macos-x64"
        }
        ("linux", "x86_64") => spec == "linux" || spec == "linux-x64",
        ("linux", "arm64") => spec == "linux-arm64",
        ("windows", "x86_64") => spec == "windows" || spec == "windows-x64",
        ("windows", "arm64") => spec == "windows-arm64",
        ("windows", "x86") => spec == "windows-x86",
        _ => false,
    }
}

/// Resolves all applicable libraries (classpath artifacts and native libraries) for `platform`.
pub(crate) fn resolve_libraries(
    details: &VersionDetails,
    platform: &Platform,
) -> Result<Vec<ResolvedLibrary>, String> {
    let empty_features = HashMap::new();
    let mut resolved = Vec::new();

    for library in &details.libraries {
        if !rules_allow(library.rules.as_deref(), platform, &empty_features) {
            continue;
        }
        let (fallback_rel_path, classifier) = maven_coordinate_to_path(&library.name)?;
        let is_modern_native = classifier.is_some_and(|cls| cls.starts_with("natives-"));
        if let Some(cls) = classifier
            && is_modern_native
            && !native_classifier_matches(cls, platform)
        {
            continue;
        }

        let Some(downloads) = &library.downloads else {
            continue;
        };

        if let Some(artifact) = &downloads.artifact {
            let relative_path = match artifact.path.as_deref() {
                Some(raw) => validate_relative_path("library artifact path", raw)?,
                None => fallback_rel_path,
            };
            validate_sha1_hex("library artifact SHA-1", &artifact.sha1)?;
            validate_https_url("library artifact URL", &artifact.url)?;
            resolved.push(ResolvedLibrary {
                name: library.name.clone(),
                relative_path,
                url: artifact.url.clone(),
                sha1: artifact.sha1.clone(),
                size: artifact.size,
                add_to_classpath: true,
                extract_natives: is_modern_native,
                extract_excludes: library
                    .extract
                    .as_ref()
                    .map_or_else(Vec::new, |spec| spec.exclude.clone()),
            });
        }

        // Legacy `natives` + `downloads.classifiers` map (pre-1.19 versions if requested via `--version`).
        if let Some(natives_map) = &library.natives
            && let Some(raw_classifier) = natives_map.get(platform.os_name)
            && let Some(classifiers) = &downloads.classifiers
        {
            let key = raw_classifier.replace("${arch}", platform.arch_bits());
            if let Some(native_artifact) = classifiers.get(&key) {
                let relative_path = if let Some(path) = &native_artifact.path {
                    validate_relative_path("native library artifact path", path)?
                } else {
                    let native_coord = format!("{}:{key}", library.name);
                    maven_coordinate_to_path(&native_coord)?.0
                };
                validate_sha1_hex("native library artifact SHA-1", &native_artifact.sha1)?;
                validate_https_url("native library artifact URL", &native_artifact.url)?;
                resolved.push(ResolvedLibrary {
                    name: format!("{}:{key}", library.name),
                    relative_path,
                    url: native_artifact.url.clone(),
                    sha1: native_artifact.sha1.clone(),
                    size: native_artifact.size,
                    add_to_classpath: false,
                    extract_natives: true,
                    extract_excludes: library
                        .extract
                        .as_ref()
                        .map_or_else(Vec::new, |spec| spec.exclude.clone()),
                });
            }
        }
    }

    Ok(resolved)
}

/// Expands Mojang game arguments using the given platform, feature flags, and placeholder variables.
pub(crate) fn build_game_arguments(
    details: &VersionDetails,
    platform: &Platform,
    features: &HashMap<&str, bool>,
    vars: &HashMap<&str, String>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arguments) = &details.arguments {
        for item in &arguments.game {
            match item {
                ArgumentItem::Simple(raw) => out.push(substitute_vars(raw, vars)),
                ArgumentItem::Conditional { rules, value } => {
                    if rules_allow(Some(rules), platform, features) {
                        match value {
                            ArgumentValue::Single(raw) => out.push(substitute_vars(raw, vars)),
                            ArgumentValue::Multiple(values) => {
                                for raw in values {
                                    out.push(substitute_vars(raw, vars));
                                }
                            }
                        }
                    }
                }
            }
        }
    } else if let Some(legacy) = &details.minecraft_arguments {
        for token in legacy.split_whitespace() {
            out.push(substitute_vars(token, vars));
        }
        if features.get("is_demo_user").copied().unwrap_or(false) {
            out.push("--demo".to_string());
        }
        if features
            .get("has_custom_resolution")
            .copied()
            .unwrap_or(false)
            && let (Some(width), Some(height)) =
                (vars.get("resolution_width"), vars.get("resolution_height"))
        {
            out.push("--width".to_string());
            out.push(width.clone());
            out.push("--height".to_string());
            out.push(height.clone());
        }
    }
    out
}

fn substitute_vars(template: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        if let Some(prefix) = rest.get(..start) {
            out.push_str(prefix);
        }
        let after_open = rest.get(start + 2..).unwrap_or("");
        if let Some(end) = after_open.find('}') {
            let key = after_open.get(..end).unwrap_or("");
            if key.contains("${") {
                out.push_str("${");
                rest = after_open;
            } else {
                if let Some(value) = vars.get(key) {
                    out.push_str(value);
                } else if let Some(raw) = rest.get(start..start + 2 + end + 1) {
                    out.push_str(raw);
                }
                rest = after_open.get(end + 1..).unwrap_or("");
            }
        } else {
            if let Some(tail) = rest.get(start..) {
                out.push_str(tail);
            }
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MANIFEST_JSON: &str = r#"{
        "id": "1.21.11",
        "type": "release",
        "mainClass": "net.minecraft.client.main.Main",
        "assets": "29",
        "assetIndex": {
            "id": "29",
            "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "size": 100,
            "totalSize": 200,
            "url": "https://example.invalid/29.json"
        },
        "downloads": {
            "client": {
                "sha1": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "size": 1000,
                "url": "https://example.invalid/client.jar"
            }
        },
        "javaVersion": { "component": "java-runtime-delta", "majorVersion": 21 },
        "libraries": [
            {
                "name": "org.lwjgl:lwjgl:3.3.3",
                "downloads": { "artifact": { "path": "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar", "sha1": "1111111111111111111111111111111111111111", "size": 10, "url": "https://example.invalid/lwjgl.jar" } }
            },
            {
                "name": "org.lwjgl:lwjgl:3.3.3:natives-macos",
                "rules": [{"action": "allow", "os": {"name": "osx"}}],
                "downloads": { "artifact": { "path": "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos.jar", "sha1": "2222222222222222222222222222222222222222", "size": 10, "url": "https://example.invalid/lwjgl-macos.jar" } }
            },
            {
                "name": "org.lwjgl:lwjgl:3.3.3:natives-macos-arm64",
                "rules": [{"action": "allow", "os": {"name": "osx"}}],
                "downloads": { "artifact": { "path": "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos-arm64.jar", "sha1": "3333333333333333333333333333333333333333", "size": 10, "url": "https://example.invalid/lwjgl-macos-arm64.jar" } }
            },
            {
                "name": "org.lwjgl:lwjgl-freetype:3.3.3:natives-macos-patch",
                "rules": [{"action": "allow", "os": {"name": "osx"}}],
                "downloads": { "artifact": { "path": "org/lwjgl/lwjgl-freetype/3.3.3/lwjgl-freetype-3.3.3-natives-macos-patch.jar", "sha1": "4444444444444444444444444444444444444444", "size": 10, "url": "https://example.invalid/freetype-patch.jar" } }
            },
            {
                "name": "org.lwjgl:lwjgl:3.3.3:natives-linux",
                "rules": [{"action": "allow", "os": {"name": "linux"}}],
                "downloads": { "artifact": { "path": "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-linux.jar", "sha1": "5555555555555555555555555555555555555555", "size": 10, "url": "https://example.invalid/lwjgl-linux.jar" } }
            }
        ],
        "arguments": {
            "game": [
                "--username", "${auth_player_name}",
                "--version", "${version_name}",
                { "rules": [{"action": "allow", "features": {"is_demo_user": true}}], "value": "--demo" },
                { "rules": [{"action": "allow", "features": {"has_custom_resolution": true}}], "value": ["--width", "${resolution_width}", "--height", "${resolution_height}"] },
                { "rules": [{"action": "allow", "features": {"is_quick_play_singleplayer": true}}], "value": ["--quickPlaySingleplayer", "${quickPlaySingleplayer}"] }
            ],
            "jvm": []
        }
    }"#;

    fn sample_details() -> VersionDetails {
        serde_json::from_str(SAMPLE_MANIFEST_JSON).expect("valid sample manifest")
    }

    #[test]
    fn resolves_platform_and_arch_specific_libraries() -> Result<(), String> {
        let details = sample_details();

        let mac_arm64 = Platform {
            os_name: "osx",
            arch: "arm64",
        };
        let libs = resolve_libraries(&details, &mac_arm64)?;
        let names: Vec<&str> = libs.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "org.lwjgl:lwjgl:3.3.3",
                "org.lwjgl:lwjgl:3.3.3:natives-macos-arm64",
            ]
        );
        assert!(!libs.first().expect("first lib").extract_natives);
        assert!(libs.get(1).expect("second lib").extract_natives);

        let mac_x64 = Platform {
            os_name: "osx",
            arch: "x86_64",
        };
        let x64_libs = resolve_libraries(&details, &mac_x64)?;
        let x64_names: Vec<&str> = x64_libs.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            x64_names,
            vec![
                "org.lwjgl:lwjgl:3.3.3",
                "org.lwjgl:lwjgl:3.3.3:natives-macos",
                "org.lwjgl:lwjgl-freetype:3.3.3:natives-macos-patch",
            ]
        );
        Ok(())
    }

    #[test]
    fn expands_game_arguments_with_features() {
        let details = sample_details();
        let platform = Platform {
            os_name: "osx",
            arch: "arm64",
        };
        let features = HashMap::from([
            ("is_demo_user", true),
            ("has_custom_resolution", true),
            ("is_quick_play_singleplayer", true),
        ]);
        let vars = HashMap::from([
            ("auth_player_name", "Player".to_string()),
            ("version_name", "1.21.11".to_string()),
            ("resolution_width", "1280".to_string()),
            ("resolution_height", "720".to_string()),
            ("quickPlaySingleplayer", "DemoWorld".to_string()),
        ]);

        let args = build_game_arguments(&details, &platform, &features, &vars);
        assert_eq!(
            args,
            vec![
                "--username",
                "Player",
                "--version",
                "1.21.11",
                "--demo",
                "--width",
                "1280",
                "--height",
                "720",
                "--quickPlaySingleplayer",
                "DemoWorld",
            ]
        );
    }

    #[test]
    fn converts_maven_coordinates_to_paths() -> Result<(), String> {
        let (path, cls) =
            maven_coordinate_to_path("org.lwjgl:lwjgl-glfw:3.3.3:natives-macos-arm64")?;
        assert_eq!(
            path,
            PathBuf::from("org/lwjgl/lwjgl-glfw/3.3.3/lwjgl-glfw-3.3.3-natives-macos-arm64.jar")
        );
        assert_eq!(cls, Some("natives-macos-arm64"));
        Ok(())
    }

    #[test]
    fn substitute_vars_is_single_pass_and_does_not_reexpand_values() {
        let vars = HashMap::from([
            ("quickPlaySingleplayer", "${auth_access_token}".to_string()),
            ("auth_access_token", "SUPER_SECRET_TOKEN".to_string()),
            ("auth_player_name", "Steve".to_string()),
        ]);
        assert_eq!(
            substitute_vars("${quickPlaySingleplayer}", &vars),
            "${auth_access_token}"
        );
        assert_eq!(
            substitute_vars("prefix-${unknown}-${auth_player_name}", &vars),
            "prefix-${unknown}-Steve"
        );
        assert_eq!(
            substitute_vars("${unclosed${auth_player_name}}", &vars),
            "${unclosedSteve}"
        );
    }

    #[test]
    fn rejects_traversal_and_invalid_manifest_identifiers() {
        assert!(validate_single_segment_id("version", "1.21.11").is_ok());
        assert!(validate_single_segment_id("version", "../evil").is_err());
        assert!(validate_single_segment_id("version", "a/b").is_err());
        assert!(validate_single_segment_id("version", "a\\b").is_err());
        assert!(validate_single_segment_id("version", "..").is_err());
        assert!(validate_single_segment_id("version", "C:foo").is_err());

        assert!(validate_sha1_hex("sha1", "2aae6c35c94fcfb415dbe95f408b9ce91ee846ed").is_ok());
        assert!(validate_sha1_hex("sha1", "../../etc/passwd").is_err());
        assert!(validate_sha1_hex("sha1", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_err());

        assert!(validate_relative_path("lib", "org/lwjgl/lwjgl-3.3.3.jar").is_ok());
        assert!(validate_relative_path("lib", "../escape.jar").is_err());
        assert!(validate_relative_path("lib", "/abs/path.jar").is_err());
        assert!(validate_relative_path("lib", "org\\lwjgl\\a.jar").is_err());

        assert!(validate_https_url("url", "https://piston-meta.mojang.com/a.json").is_ok());
        assert!(validate_https_url("url", "http://piston-meta.mojang.com/a.json").is_err());
        assert!(validate_https_url("url", "file:///etc/passwd").is_err());

        assert!(maven_coordinate_to_path("org..evil:art:1.0").is_err());
        assert!(maven_coordinate_to_path("org.example:../art:1.0").is_err());
        assert!(maven_coordinate_to_path("org.example:art:1.0:cls:extra").is_err());
    }
}
