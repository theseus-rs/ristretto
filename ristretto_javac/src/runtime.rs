#[cfg(feature = "openjdk")]
use ristretto_classfile::JAVA_8;
use ristretto_classloader::runtime;
#[cfg(feature = "ristretto")]
use ristretto_classloader::runtime::DEFAULT_JAVA_VERSION;
#[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
use ristretto_classloader::runtime::{
    JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION,
};
#[cfg(feature = "ristretto")]
use ristretto_compiler::SourceVersion;
#[cfg(feature = "openjdk")]
use ristretto_vm::{Configuration, Error as VmError};
#[cfg(feature = "ristretto")]
use std::path::Path;
use std::path::PathBuf;
#[cfg(feature = "ristretto")]
use std::str::FromStr;

#[cfg(feature = "openjdk")]
pub(crate) async fn java8_tools_jar(
    configuration: &Configuration,
) -> ristretto_vm::Result<Option<PathBuf>> {
    let (java_home, java_version) = if let Some(java_home) = configuration.java_home() {
        let (_, java_version, _) = runtime::home_class_loader(java_home).await?;
        (java_home.clone(), java_version)
    } else if let Some(java_version) = configuration.java_version() {
        if java_major_version(java_version) != Some(JAVA_8.java()) {
            return Ok(None);
        }
        let (java_home, java_version, _) = runtime::version_class_loader(java_version).await?;
        (java_home, java_version)
    } else {
        return Ok(None);
    };

    if java_major_version(&java_version) != Some(JAVA_8.java()) {
        return Ok(None);
    }
    let tools_jar = java_home.join("lib").join("tools.jar");
    if tools_jar.is_file() {
        Ok(Some(tools_jar))
    } else {
        Err(VmError::InternalError(format!(
            "Java 8 compiler tools not found at {}",
            tools_jar.display()
        )))
    }
}

/// Fast JDK home + default [`SourceVersion`] discovery for the pure-Rust `ristretto_compiler`
/// backend without booting a JVM.
///
/// Checks explicit `java_home`, local `~/.ristretto/<os>-<arch>/<version>` cache, and environment
/// overrides in O(1) filesystem stats before falling back to `ristretto_classloader`'s runtime
/// downloader.
#[cfg(feature = "ristretto")]
pub(crate) async fn resolve_native_jdk(
    java_home: Option<&Path>,
    java_version: Option<&str>,
) -> crate::Result<(PathBuf, SourceVersion)> {
    if let Some(java_home) = java_home {
        let home = resolve_jdk_dir(java_home.to_path_buf()).ok_or_else(|| {
            ristretto_classloader::Error::IoError(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("Java runtime not found at {}", java_home.display()),
            ))
        })?;
        let version = detect_jdk_major_from_home(&home)
            .and_then(major_to_source_version)
            .or_else(|| {
                java_version
                    .and_then(java_major_version)
                    .and_then(major_to_source_version)
            })
            .unwrap_or(SourceVersion::Java25);
        return Ok((home, version));
    }

    let requested = java_version
        .filter(|v| !v.is_empty() && *v != "*")
        .unwrap_or(DEFAULT_JAVA_VERSION);
    let major = requested_major(requested)
        .ok_or_else(|| crate::Error::internal(format!("invalid Java version: {requested}")))?;
    let source_version = major_to_source_version(major).unwrap_or(SourceVersion::Java25);

    if let Some(cached) = find_cached_jdk_home(requested, major) {
        return Ok((cached, source_version));
    }

    // Fall back to `ristretto_classloader` (handles first-run download & extraction).
    let (java_home, resolved_version, _) = runtime::version_class_loader(requested).await?;
    let resolved_major = java_major_version(&resolved_version).unwrap_or(major);
    let resolved_source = major_to_source_version(resolved_major).unwrap_or(source_version);
    Ok((java_home, resolved_source))
}

/// Synchronous O(1) cached JDK lookup used by the CLI fast path to avoid Tokio startup overhead
/// when the target JDK is already installed locally.
#[cfg(feature = "ristretto")]
pub(crate) fn resolve_cached_native_jdk_sync(
    java_version: Option<&str>,
) -> Option<(PathBuf, SourceVersion)> {
    let requested = java_version
        .filter(|v| !v.is_empty() && *v != "*")
        .unwrap_or(DEFAULT_JAVA_VERSION);
    let major = requested_major(requested)?;
    let source_version = major_to_source_version(major).unwrap_or(SourceVersion::Java25);
    let cached = find_cached_jdk_home(requested, major)?;
    Some((cached, source_version))
}

#[cfg(feature = "ristretto")]
fn all_numeric_parts(s: &str) -> bool {
    !s.is_empty()
        && s.split(['.', '-', '_']).all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u32>().is_ok()
        })
}

#[cfg(feature = "ristretto")]
fn requested_major(requested: &str) -> Option<u16> {
    if let Some(rest) = requested.strip_prefix("1.") {
        if !all_numeric_parts(rest) {
            return None;
        }
        let major = rest.split(['.', '-', '_']).next()?.parse::<u16>().ok()?;
        return (major > 0).then_some(major);
    }
    if let Some((major_str, update)) = requested.split_once('u') {
        if major_str.is_empty()
            || !major_str.bytes().all(|b| b.is_ascii_digit())
            || !all_numeric_parts(update)
        {
            return None;
        }
        let major = major_str.parse::<u16>().ok()?;
        return (major > 1).then_some(major);
    }
    if !all_numeric_parts(requested) {
        return None;
    }
    let major = requested
        .split(['.', '-', '_'])
        .next()?
        .parse::<u16>()
        .ok()?;
    (major > 1).then_some(major)
}

#[cfg(feature = "ristretto")]
fn matches_request(version: &str, requested: &str) -> bool {
    version == requested
        || version
            .strip_prefix(requested)
            .is_some_and(|suffix| suffix.starts_with('.'))
}

#[cfg(feature = "ristretto")]
fn home_matches(dir: &Path, requested: &str) -> bool {
    if let Ok(version) = std::fs::read_to_string(dir.join("version.txt")) {
        return matches_request(version.trim(), requested);
    }
    if let Ok(release) = std::fs::read_to_string(dir.join("release"))
        && let Some(version) = release
            .lines()
            .find_map(|line| line.strip_prefix("JAVA_VERSION="))
    {
        let version = version.trim().trim_matches('"');
        return matches_request(version, requested)
            || (requested == "8" && version.starts_with("1.8."));
    }
    requested == "8" && detect_jdk_major_from_home(dir) == Some(8)
}

#[cfg(feature = "ristretto")]
fn find_cached_jdk_home(requested: &str, major: u16) -> Option<PathBuf> {
    // Keep the class loader's override order. If an override needs version
    // detection or reports an error, let version_class_loader handle it
    // instead of silently substituting an unrelated cached installation.
    let override_path = |key: &str| {
        std::env::var(key)
            .ok()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let configured = override_path(&format!("RISTRETTO_JDK_{major}_HOME"))
        .or_else(|| {
            override_path("RISTRETTO_JDKS_DIR")
                .map(|dir| dir.join(requested))
                .filter(|dir| dir.exists())
        })
        .or_else(|| override_path("RISTRETTO_JDK_HOME"));
    if let Some(path) = configured {
        return resolve_jdk_dir(path).filter(|dir| home_matches(dir, requested));
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let user_home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
            .map(PathBuf::from);
        if let Some(home) = user_home {
            let platform_dir = home.join(".ristretto").join(host_platform_dir());
            let canonical_version = match major {
                8 => Some(JAVA_8_VERSION),
                11 => Some(JAVA_11_VERSION),
                17 => Some(JAVA_17_VERSION),
                21 => Some(JAVA_21_VERSION),
                25 => Some(JAVA_25_VERSION),
                _ => None,
            };
            for candidate_ver in [Some(requested), canonical_version].into_iter().flatten() {
                if matches_request(candidate_ver, requested)
                    && let Some(resolved) = resolve_jdk_dir(platform_dir.join(candidate_ver))
                    && home_matches(&resolved, requested)
                {
                    return Some(resolved);
                }
            }
            // Scan matching major-version directory (e.g. `25.*`) if installed under another patch level.
            if let Ok(entries) = std::fs::read_dir(&platform_dir) {
                let mut matches: Vec<((Vec<u32>, String), PathBuf)> = entries
                    .flatten()
                    .filter_map(|e| {
                        let p = e.path();
                        let name = p.file_name()?.to_str()?.to_string();
                        if !matches_request(&name, requested) {
                            return None;
                        }
                        let resolved = resolve_jdk_dir(p)?;
                        home_matches(&resolved, requested).then(|| {
                            let key = (version_sort_key(&name), name);
                            (key, resolved)
                        })
                    })
                    .collect();
                matches.sort_by(|a, b| a.0.cmp(&b.0));
                if let Some((_, last)) = matches.pop() {
                    return Some(last);
                }
            }
        }
    }

    if let Ok(java_home) = std::env::var("JAVA_HOME")
        && let Some(resolved) = resolve_jdk_dir(PathBuf::from(java_home))
        && home_matches(&resolved, requested)
    {
        return Some(resolved);
    }

    None
}

#[cfg(feature = "ristretto")]
fn resolve_jdk_dir(dir: PathBuf) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let mac_home = dir.join("Contents").join("Home");
        if is_valid_jdk_dir(&mac_home) {
            return Some(mac_home);
        }
    }
    is_valid_jdk_dir(&dir).then_some(dir)
}

#[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
fn version_sort_key(name: &str) -> Vec<u32> {
    name.split(['.', '-', '_', '+', 'u'])
        .filter_map(|part| part.parse::<u32>().ok())
        .collect()
}

#[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
fn host_platform_dir() -> &'static str {
    let target = std::env::var("TARGET").unwrap_or_default();
    platform_dir(std::env::consts::OS, std::env::consts::ARCH, &target)
}

#[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
fn platform_dir(os: &str, arch: &str, target: &str) -> &'static str {
    match os {
        "macos" => {
            if arch == "x86_64" {
                "macos-x64"
            } else {
                "macos-aarch64"
            }
        }
        "windows" => {
            if arch == "x86" {
                "windows-x86"
            } else {
                "windows-x64"
            }
        }
        _ => {
            let musl = target.contains("musl");
            match (musl, arch == "aarch64") {
                (true, true) => "alpine-linux-aarch64",
                (true, false) => "alpine-linux-x64",
                (false, true) => "linux-aarch64",
                (false, false) => "linux-x64",
            }
        }
    }
}

#[cfg(feature = "ristretto")]
fn is_valid_jdk_dir(dir: &Path) -> bool {
    dir.join("lib").join("modules").is_file()
        || dir.join("jre").join("lib").join("rt.jar").is_file()
        || dir.join("lib").join("rt.jar").is_file()
}

#[cfg(feature = "ristretto")]
fn detect_jdk_major_from_home(dir: &Path) -> Option<u16> {
    if let Ok(release) = std::fs::read_to_string(dir.join("release")) {
        for line in release.lines() {
            if let Some(val) = line.strip_prefix("JAVA_VERSION=") {
                let cleaned = val.trim().trim_matches('"');
                if let Some(m) = java_major_version(cleaned) {
                    return Some(m);
                }
            }
        }
    }
    if let Ok(vtxt) = std::fs::read_to_string(dir.join("version.txt"))
        && let Some(m) = java_major_version(vtxt.trim())
    {
        return Some(m);
    }
    if dir.join("jre").join("lib").join("rt.jar").is_file() {
        return Some(8);
    }
    None
}

#[cfg(feature = "ristretto")]
fn major_to_source_version(major: u16) -> Option<SourceVersion> {
    SourceVersion::from_str(&major.to_string()).ok()
}

pub(crate) fn java_major_version(version: &str) -> Option<u16> {
    let mut components = version.split(['.', 'u', '-', '_']);
    let first = components.next()?.parse().ok()?;
    if first == 1 {
        components.next()?.parse().ok()
    } else {
        Some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "ristretto")]
    #[test]
    fn cached_version_must_match() {
        assert!(matches_request("25.0.5.1.2", "25.0.5"));
        assert!(!matches_request("25.0.50.1.2", "25.0.5"));
        assert!(matches_request("25.0.5.1.2", "25.0.5.1.2"));
        assert!(!matches_request("25.0.5.1.2", "25.0.5.1.1"));
        for version in ["25.0.99.99.99", "25.invalid", "not-a-version"] {
            assert!(
                resolve_cached_native_jdk_sync(Some(version)).is_none(),
                "{version}"
            );
        }
    }

    #[test]
    fn parse_java_major_versions() {
        assert_eq!(Some(8), java_major_version("8"));
        assert_eq!(Some(8), java_major_version("1.8.0_402"));
        assert_eq!(Some(8), java_major_version("8u402"));
        assert_eq!(Some(25), java_major_version("25.0.1"));
        assert_eq!(None, java_major_version("*"));
        #[cfg(feature = "ristretto")]
        {
            assert_eq!(Some(SourceVersion::Java17), major_to_source_version(17));
            assert_eq!(None, major_to_source_version(99));
        }
    }

    #[test]
    #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
    fn detect_jdk_major_from_synthetic_homes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let h_rel = dir.path().join("jdk21");
        std::fs::create_dir_all(h_rel.join("lib")).expect("mkdir");
        std::fs::write(h_rel.join("lib/modules"), b"jimg").expect("modules");
        std::fs::write(h_rel.join("release"), "JAVA_VERSION=\"21.0.2\"\n").expect("release");
        assert!(is_valid_jdk_dir(&h_rel));
        assert_eq!(Some(21), detect_jdk_major_from_home(&h_rel));
        assert!(home_matches(&h_rel, "21.0.2"));
        assert!(!home_matches(&h_rel, "21.0.20"));
        assert_eq!(Some(h_rel.clone()), resolve_jdk_dir(h_rel));

        let h_vtxt = dir.path().join("jdk17");
        std::fs::create_dir_all(h_vtxt.join("lib")).expect("mkdir");
        std::fs::write(h_vtxt.join("lib/rt.jar"), b"zip").expect("rt");
        std::fs::write(h_vtxt.join("version.txt"), "17.0.9\n").expect("vtxt");
        assert!(is_valid_jdk_dir(&h_vtxt));
        assert_eq!(Some(17), detect_jdk_major_from_home(&h_vtxt));

        let h_j8 = dir.path().join("jdk8");
        std::fs::create_dir_all(h_j8.join("jre/lib")).expect("mkdir");
        std::fs::write(h_j8.join("jre/lib/rt.jar"), b"zip").expect("rt8");
        assert!(is_valid_jdk_dir(&h_j8));
        assert_eq!(Some(8), detect_jdk_major_from_home(&h_j8));
        assert!(home_matches(&h_j8, "8"));
        assert!(!home_matches(&h_j8, "11"));

        let h_j8_rel = dir.path().join("jdk8_rel");
        std::fs::create_dir_all(h_j8_rel.join("jre/lib")).expect("mkdir");
        std::fs::write(h_j8_rel.join("jre/lib/rt.jar"), b"zip").expect("rt8");
        std::fs::write(h_j8_rel.join("release"), "JAVA_VERSION=\"1.8.0_402\"\n").expect("release");
        assert!(home_matches(&h_j8_rel, "8"));

        let h_bad_rel = dir.path().join("jdk_bad_rel");
        std::fs::create_dir_all(h_bad_rel.join("lib")).expect("mkdir");
        std::fs::write(h_bad_rel.join("lib/modules"), b"jimg").expect("modules");
        std::fs::write(h_bad_rel.join("release"), "JAVA_VERSION=\"not-a-number\"\n")
            .expect("release");
        std::fs::write(h_bad_rel.join("version.txt"), "17.0.1\n").expect("vtxt");
        assert_eq!(Some(17), detect_jdk_major_from_home(&h_bad_rel));

        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).expect("mkdir");
        assert!(!is_valid_jdk_dir(&empty));
        assert_eq!(None, detect_jdk_major_from_home(&empty));
        assert_ne!(host_platform_dir(), "");
    }

    #[cfg(feature = "ristretto")]
    #[test]
    fn requested_major_handles_legacy_and_invalid_formats() {
        assert_eq!(Some(8), requested_major("8"));
        assert_eq!(Some(8), requested_major("1.8"));
        assert_eq!(Some(8), requested_major("1.8.0_402"));
        assert_eq!(Some(8), requested_major("8u402"));
        assert_eq!(Some(11), requested_major("11.0.6.10.1-2"));
        assert_eq!(Some(25), requested_major("25.0.5.1.2"));
        for invalid in [
            "",
            "0",
            "1",
            "1.0",
            "1.abc",
            "1u8",
            "8u",
            "999999",
            "25.invalid",
            "not-a-version",
        ] {
            assert_eq!(None, requested_major(invalid), "{invalid}");
        }
    }

    #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
    #[tokio::test(flavor = "current_thread")]
    async fn resolve_native_jdk_falls_back_to_requested_version_when_home_unlabeled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let unlabeled = dir.path().join("unlabeled_jdk");
        std::fs::create_dir_all(unlabeled.join("lib")).expect("mkdir");
        std::fs::write(unlabeled.join("lib/modules"), b"jimg").expect("modules");

        let (home, version) = resolve_native_jdk(Some(&unlabeled), Some("17"))
            .await
            .expect("resolve unlabeled jdk");
        assert_eq!(home, unlabeled);
        assert_eq!(version, SourceVersion::Java17);

        let (_, default_ver) = resolve_native_jdk(Some(&unlabeled), None)
            .await
            .expect("resolve unlabeled default");
        assert_eq!(default_ver, SourceVersion::Java25);
    }

    #[cfg(all(feature = "openjdk", not(target_family = "wasm")))]
    #[tokio::test(flavor = "current_thread")]
    async fn java8_tools_jar_checks_java_home_and_missing_tools_jar() {
        use ristretto_vm::ConfigurationBuilder;

        // Real Java 25 java_home -> returns Ok(None) (not Java 8)
        let (jdk25, _, _) = runtime::version_class_loader("25").await.expect("jdk25");
        let cfg25 = ConfigurationBuilder::new()
            .java_home(jdk25)
            .build()
            .expect("cfg25");
        assert_eq!(java8_tools_jar(&cfg25).await.expect("ok"), None);

        // Synthetic Java 8 java_home without lib/tools.jar -> returns InternalError
        let dir = tempfile::tempdir().expect("tempdir");
        let fake_j8 = dir.path().join("jdk8");
        std::fs::create_dir_all(fake_j8.join("jre/lib")).expect("mkdir");
        std::fs::write(fake_j8.join("version.txt"), "8.0.402\n").expect("version.txt");
        let (jdk8_real, _, _) = runtime::version_class_loader("8").await.expect("jdk8");
        std::fs::copy(
            jdk8_real.join("jre/lib/rt.jar"),
            fake_j8.join("jre/lib/rt.jar"),
        )
        .expect("copy rt.jar");
        let cfg_missing = ConfigurationBuilder::new()
            .java_home(fake_j8)
            .build()
            .expect("cfg_missing");
        let err = java8_tools_jar(&cfg_missing).await.unwrap_err();
        assert!(
            err.to_string().contains("Java 8 compiler tools not found"),
            "{err}"
        );
    }

    #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
    #[test]
    fn platform_dir_and_numeric_version_ordering() {
        assert_eq!("windows-x64", platform_dir("windows", "x86_64", ""));
        assert_eq!("windows-x64", platform_dir("windows", "aarch64", ""));
        assert_eq!("windows-x86", platform_dir("windows", "x86", ""));
        assert_eq!("macos-x64", platform_dir("macos", "x86_64", ""));
        assert_eq!("macos-aarch64", platform_dir("macos", "aarch64", ""));
        assert_eq!(
            "linux-x64",
            platform_dir("linux", "x86_64", "x86_64-unknown-linux-gnu")
        );
        assert_eq!(
            "linux-aarch64",
            platform_dir("linux", "aarch64", "aarch64-unknown-linux-gnu")
        );
        assert_eq!(
            "alpine-linux-x64",
            platform_dir("linux", "x86_64", "x86_64-unknown-linux-musl")
        );
        assert_eq!(
            "alpine-linux-aarch64",
            platform_dir("linux", "aarch64", "aarch64-unknown-linux-musl")
        );
        assert!(version_sort_key("25.0.10.1.1") > version_sort_key("25.0.9.1.1"));
        assert!(version_sort_key("11.0.6.10.1-10") > version_sort_key("11.0.6.10.1-2"));
    }
}
