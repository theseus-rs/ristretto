use crate::runtime::bootstrap::DEFAULT_JAVA_VERSION;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::runtime::checksums;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::runtime::http::{self, DownloadedArchive};
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::runtime::models::Release;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::{Error, Result};
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use ristretto_classfile::{JAVA_8, JAVA_11};
use std::env;
#[cfg(not(target_family = "wasm"))]
use std::env::consts;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::path::Path;
use std::sync::LazyLock;
use tracing::debug;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use tracing::warn;

const DEFAULT_MAJOR_VERSION: u16 = {
    let major = parse_major_version(DEFAULT_JAVA_VERSION);
    assert!(
        major > 0,
        "DEFAULT_JAVA_VERSION must start with a valid major version"
    );
    major
};
const GITHUB_API_VERSION_HEADER: &str = "X-GitHub-Api-Version";
const GITHUB_API_VERSION: &str = "2022-11-28";

static GITHUB_TOKEN: LazyLock<Option<String>> = LazyLock::new(|| match env::var("GITHUB_TOKEN") {
    Ok(token) => {
        debug!("GITHUB_TOKEN environment variable found");
        Some(token)
    }
    Err(_) => None,
});

static USER_AGENT: LazyLock<String> =
    LazyLock::new(|| concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")).to_string());

/// A published Corretto release archive along with its expected SHA-256 checksum, if available.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseArchive {
    pub(crate) version: String,
    pub(crate) sha256: Option<String>,
}

/// Get a runtime archive for the given version requirement. If the version requirement is a partial
/// version, the latest release matching the partial version will be returned. If the version
/// requirement is a major version, the latest release for that major version will be returned. If
/// the version requirement is a `*`, the latest LTS release supported by the runtime will be
/// returned.
///
/// The archive is downloaded for the host OS / architecture and verified against its expected
/// SHA-256 digest before returning.
///
/// # Errors
///
/// An error will be returned if the request fails, if SHA-256 verification fails or no checksum is
/// published, or if the version requirement is not supported.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) async fn get_runtime_archive(
    version: &str,
) -> Result<(String, String, DownloadedArchive)> {
    let (os, arch) = host_os_arch();
    get_runtime_archive_for(version, os, arch).await
}

/// Resolve a version requirement string, mapping `*` to the default major version.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn resolve_version_requirement(version: &str) -> String {
    if version == "*" {
        DEFAULT_MAJOR_VERSION.to_string()
    } else {
        version.to_string()
    }
}

/// Get a runtime archive for the given version requirement and explicit OS / architecture. This is
/// the cross-OS variant of [`get_runtime_archive`].
///
/// # Errors
///
/// An error will be returned if the request fails, if SHA-256 verification fails or no checksum is
/// published, or if the version requirement is not supported.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) async fn get_runtime_archive_for(
    version: &str,
    os: &str,
    arch: &str,
) -> Result<(String, String, DownloadedArchive)> {
    get_runtime_archive_for_in(version, os, arch, None).await
}

/// Get a runtime archive for the given version requirement and explicit OS / architecture, placing
/// the temporary downloaded archive file inside `temp_dir` when provided.
///
/// # Errors
///
/// An error will be returned if the request fails, if SHA-256 verification fails or no checksum is
/// published, or if the version requirement is not supported.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) async fn get_runtime_archive_for_in(
    version: &str,
    os: &str,
    arch: &str,
    temp_dir: Option<&Path>,
) -> Result<(String, String, DownloadedArchive)> {
    let version = resolve_version_requirement(version);
    let version = version.as_str();

    let major_version = parse_major_version(version);
    if major_version == 0 || !is_valid_version_spec(version) {
        return Err(Error::UnsupportedVersion(version.to_string()));
    }

    let version_parts = version.chars().filter(|&c| c == '.').count() + 1;
    if major_version == JAVA_8.java() && version_parts == 4 || version_parts == 5 {
        let (file_name, archive) = download_archive_for(version, os, arch, temp_dir).await?;
        return Ok((version.to_string(), file_name, archive));
    }

    let major_version = major_version.to_string();
    let release_archives = get_release_archives(major_version.as_str(), os, arch).await?;
    let mut last_error = None;
    for release in release_archives {
        if matches_version(&release.version, version) {
            let (file_name, url) = archive_location(&release.version, os, arch);
            let Some(expected_sha256) = release.sha256 else {
                let error =
                    Error::ArchiveError(format!("No SHA-256 checksum found for {file_name}"));
                warn!("Skipping release without SHA-256 checksum: {error}");
                last_error = Some(error);
                continue;
            };
            match download_verified_archive(&url, &file_name, &expected_sha256, temp_dir).await {
                Ok(archive) => {
                    return Ok((release.version, file_name, archive));
                }
                Err(error @ Error::ChecksumMismatch { .. }) => {
                    return Err(error);
                }
                Err(error) => {
                    warn!("Unable to download archive: {error}");
                    last_error = Some(error);
                }
            }
        }
    }

    if let Some(error) = last_error {
        return Err(error);
    }

    Err(Error::UnsupportedVersion(version.to_string()))
}

/// Determine the corretto OS/arch tuple for the host platform.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn host_os_arch() -> (&'static str, &'static str) {
    match consts::OS {
        "macos" => {
            if consts::ARCH == "x86_64" {
                ("macos", "x64")
            } else {
                ("macos", "aarch64")
            }
        }
        "windows" => {
            if consts::ARCH == "x86" {
                ("windows", "x86")
            } else {
                ("windows", "x64")
            }
        }
        _ => {
            let target = env::var("TARGET").unwrap_or_default();
            let os = if target.contains("musl") {
                "alpine-linux"
            } else {
                "linux"
            };
            if consts::ARCH == "aarch64" {
                (os, "aarch64")
            } else {
                (os, "x64")
            }
        }
    }
}

/// Determine the corretto OS/arch tuple to use when running under wasi. wasi has no host OS, so
/// pick a sensible default that the JDK is published for. `x64` Linux is always available.
#[cfg(target_os = "wasi")]
pub(crate) fn host_os_arch() -> (&'static str, &'static str) {
    ("linux", "x64")
}

/// Download a runtime archive for the given version targeting the host OS / architecture.
///
/// # Errors
///
/// An error will be returned if the request fails or SHA-256 verification fails.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn download_archive(version: &str) -> Result<(String, DownloadedArchive)> {
    let (os, arch) = host_os_arch();
    download_archive_for(version, os, arch, None).await
}

/// Download a runtime archive for the given version targeting the specified OS / architecture,
/// verifying its SHA-256 digest against the pinned checksum table (for default LTS releases) or
/// the Corretto GitHub release body (for non-default releases).
///
/// `os` is one of `"macos"`, `"linux"`, `"alpine-linux"`, or `"windows"`. `arch` is one of
/// `"x64"`, `"x86"`, or `"aarch64"`. Note that internally `"macos"` is mapped to corretto's
/// `"macosx"` directory name.
///
/// # Errors
///
/// An error will be returned if the request fails, if no SHA-256 checksum can be found, or if the
/// downloaded archive does not match the expected SHA-256 digest.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) async fn download_archive_for(
    version: &str,
    os: &str,
    arch: &str,
    temp_dir: Option<&Path>,
) -> Result<(String, DownloadedArchive)> {
    let (file_name, url) = archive_location(version, os, arch);
    let expected_sha256 = resolve_expected_sha256(version, os, arch, &file_name, &url).await?;
    let archive = download_verified_archive(&url, &file_name, &expected_sha256, temp_dir).await?;
    Ok((file_name, archive))
}

/// Download an archive from `url` into a temporary file while computing its SHA-256 digest and
/// fail closed if the digest does not match `expected_sha256`.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) async fn download_verified_archive(
    url: &str,
    file_name: &str,
    expected_sha256: &str,
    temp_dir: Option<&Path>,
) -> Result<DownloadedArchive> {
    let headers = vec![("user-agent".to_string(), USER_AGENT.clone())];
    debug!("Downloading archive: {url}");
    let (archive, actual_sha256) =
        http::download_to_temp_file(url, &headers, &[], temp_dir).await?;
    checksums::verify_sha256(file_name, expected_sha256, &actual_sha256)?;
    Ok(archive)
}

/// Extract the expected SHA-256 digest for `url` from `release`, failing closed if missing.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn extract_release_sha256(release: &Release, file_name: &str, url: &str) -> Result<String> {
    release
        .body
        .as_deref()
        .and_then(|body| checksums::extract_sha256_from_body(body, url))
        .ok_or_else(|| Error::ArchiveError(format!("No SHA-256 checksum found for {file_name}")))
}

/// Resolve the expected SHA-256 digest for an explicit Corretto version and platform.
///
/// Checks the compiled-in pinned checksum table first (avoiding GitHub API calls for the 5
/// default LTS versions) and falls back to querying the Corretto GitHub release tag metadata.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn resolve_expected_sha256(
    version: &str,
    os: &str,
    arch: &str,
    file_name: &str,
    url: &str,
) -> Result<String> {
    if let Some(sha256) = checksums::pinned_sha256(version, os, arch) {
        return Ok(sha256.to_string());
    }
    let major_version = parse_major_version(version);
    let release = get_release_by_tag(&major_version.to_string(), version).await?;
    extract_release_sha256(&release, file_name, url)
}

/// Normalize `(os, arch)` to the canonical platform target that [`archive_location`] downloads for
/// a given Corretto `version`.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn normalize_os_arch<'a>(
    version: &str,
    os: &'a str,
    arch: &str,
) -> (&'a str, &'static str) {
    match os {
        "macos" | "macosx" => {
            let arch = if arch == "x64" { "x64" } else { "aarch64" };
            ("macos", arch)
        }
        "windows" => {
            let major_version = parse_major_version(version);
            let arch = if arch == "x86" && major_version <= JAVA_11.java() {
                "x86"
            } else {
                "x64"
            };
            ("windows", arch)
        }
        _ => {
            let arch = if arch == "aarch64" { "aarch64" } else { "x64" };
            (os, arch)
        }
    }
}

/// Construct the archive name and URL for a Corretto version and platform.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn archive_location(version: &str, os: &str, arch: &str) -> (String, String) {
    let (normalized_os, corretto_arch) = normalize_os_arch(version, os, arch);
    let (corretto_os, extension) = match normalized_os {
        "macos" => ("macosx", ".tar.gz"),
        "windows" => ("windows", "-jdk.zip"),
        other => (other, ".tar.gz"),
    };

    let file_name = [
        "amazon-corretto-",
        version,
        "-",
        corretto_os,
        "-",
        corretto_arch,
        extension,
    ]
    .concat();
    let url = [
        "https://corretto.aws/downloads/resources/",
        version,
        "/",
        &file_name,
    ]
    .concat();
    (file_name, url)
}

/// Validate that a version spec consists solely of numeric dot/hyphen-separated components.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn is_valid_version_spec(version: &str) -> bool {
    !version.is_empty()
        && version
            .split(['.', '-'])
            .all(|part| !part.is_empty() && part.parse::<u32>().is_ok())
}

/// Match a complete version or a prefix ending at a version-component boundary.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn matches_version(release_version: &str, version: &str) -> bool {
    release_version == version
        || release_version
            .strip_prefix(version)
            .is_some_and(|suffix| suffix.starts_with('.'))
}

/// Build the HTTP headers used for GitHub Releases API requests.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn github_api_headers() -> http::Headers {
    let mut headers = vec![
        ("user-agent".to_string(), USER_AGENT.clone()),
        (
            GITHUB_API_VERSION_HEADER.to_string(),
            GITHUB_API_VERSION.to_string(),
        ),
    ];
    if let Some(token) = &*GITHUB_TOKEN {
        headers.push(("authorization".to_string(), ["Bearer ", token].concat()));
    }
    headers
}

/// Fetch a single Corretto GitHub release by its exact tag name.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn get_release_by_tag(major_version: &str, tag: &str) -> Result<Release> {
    let url = format!(
        "https://api.github.com/repos/corretto/corretto-{major_version}/releases/tags/{tag}"
    );
    let headers = github_api_headers();
    debug!("Getting release metadata: {url}");
    http::get_json(&url, &headers, &[]).await
}

/// Get the published release versions and SHA-256 digests for a given major version and platform.
/// Returns releases in descending numeric order.
///
/// # Errors
///
/// An error will be returned if the request fails.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn get_release_archives(
    major_version: &str,
    os: &str,
    arch: &str,
) -> Result<Vec<ReleaseArchive>> {
    let url = format!("https://api.github.com/repos/corretto/corretto-{major_version}/releases");
    let headers = github_api_headers();

    debug!("Getting release versions: {url}");
    let mut page = 1u32;
    let mut releases = Vec::new();

    loop {
        let page_str = page.to_string();
        let query = [("page", page_str.as_str()), ("per_page", "100")];
        let response_releases: Vec<Release> = http::get_json(&url, &headers, &query).await?;
        if response_releases.is_empty() {
            break;
        }
        releases.extend(response_releases);
        page += 1;
    }

    let archives = available_release_archives(&releases, os, arch);
    debug!("Release archives for {os}-{arch}: {archives:?}");

    Ok(archives)
}

/// Get the published release versions for a given major version and platform.
/// Returns versions in descending numeric order.
///
/// # Errors
///
/// An error will be returned if the request fails
#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
async fn get_release_versions(major_version: &str, os: &str, arch: &str) -> Result<Vec<String>> {
    Ok(get_release_archives(major_version, os, arch)
        .await?
        .into_iter()
        .map(|release| release.version)
        .collect())
}

/// Only consider archives published for this platform. Corretto normally links downloads in the
/// release body rather than attaching GitHub assets. A release may list older builds for other
/// platforms, so require the exact version's URL, not merely the platform name or archive filename.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn available_release_archives(releases: &[Release], os: &str, arch: &str) -> Vec<ReleaseArchive> {
    let mut archives = releases
        .iter()
        .filter_map(|release| {
            let version = &release.tag_name;
            // Corretto uses four or five numeric components and sometimes a numeric packaging
            // revision (e.g. 11.0.6.10.1-2), which is not a semantic-version prerelease suffix.
            let components = version
                .split(['.', '-'])
                .map(str::parse::<u32>)
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok()?;
            let (_, url) = archive_location(version, os, arch);
            let published_in_assets = release
                .assets
                .iter()
                .any(|asset| asset.browser_download_url == url);
            let published_in_body = release
                .body
                .as_deref()
                .is_some_and(|body| checksums::contains_exact_url(body, &url));
            if !(published_in_assets || published_in_body) {
                return None;
            }
            let sha256 = checksums::pinned_sha256(version, os, arch)
                .map(str::to_string)
                .or_else(|| {
                    let body = release.body.as_deref()?;
                    checksums::extract_sha256_from_body(body, &url)
                });
            Some((
                components,
                ReleaseArchive {
                    version: version.clone(),
                    sha256,
                },
            ))
        })
        .collect::<Vec<_>>();
    archives.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    archives.into_iter().map(|(_, archive)| archive).collect()
}

#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
fn available_release_versions(releases: &[Release], os: &str, arch: &str) -> Vec<String> {
    available_release_archives(releases, os, arch)
        .into_iter()
        .map(|release| release.version)
        .collect()
}

/// Parse the major version from a version string. Returns 0 if the major version cannot be parsed
/// as a `u16`.
pub(crate) const fn parse_major_version(version: &str) -> u16 {
    let mut bytes = version.as_bytes();
    let mut value: u16 = 0;
    let mut has_digit = false;

    while let [byte, rest @ ..] = bytes {
        bytes = rest;
        if *byte == b'.' {
            break;
        }
        if !byte.is_ascii_digit() {
            return 0;
        }
        has_digit = true;
        let digit = (*byte - b'0') as u16;
        let Some(scaled) = value.checked_mul(10) else {
            return 0;
        };
        let Some(next) = scaled.checked_add(digit) else {
            return 0;
        };
        value = next;
    }

    if has_digit { value } else { 0 }
}

#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
mod tests {
    use super::*;
    use crate::runtime::bootstrap::{
        DEFAULT_JAVA_VERSION, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_21_VERSION, JAVA_25_VERSION,
    };
    use crate::runtime::models::Asset;
    use ristretto_classfile::JAVA_25;

    fn release(version: &str, body: Option<&str>) -> Release {
        Release {
            url: String::new(),
            assets_url: String::new(),
            upload_url: String::new(),
            html_url: String::new(),
            id: 0,
            tag_name: version.to_string(),
            name: format!("Amazon Corretto {version}"),
            draft: false,
            prerelease: false,
            assets: Vec::new(),
            body: body.map(str::to_string),
        }
    }

    #[test]
    fn test_release_versions_numeric_order() {
        let releases = [
            "11.0.9.12.1",
            "11.0.32.12.1",
            "11.0.10.9.1",
            "11.0.10.10.1",
            "11.0.6.10.1-2",
            "11.0.6.10.1-10",
            "11.0.6.10.1",
            "21.0.9.11.1",
            "21.0.13.0.11",
            "8.99.01.1",
            "8.100.08.1",
            "8.100.10.1",
        ]
        .map(|version| {
            let body = format!(
                "[Download](https://corretto.aws/downloads/resources/{version}/amazon-corretto-{version}-linux-x64.tar.gz)"
            );
            release(version, Some(&body))
        });
        assert_eq!(
            available_release_versions(&releases, "linux", "x64"),
            [
                "21.0.13.0.11",
                "21.0.9.11.1",
                "11.0.32.12.1",
                "11.0.10.10.1",
                "11.0.10.9.1",
                "11.0.9.12.1",
                "11.0.6.10.1-10",
                "11.0.6.10.1-2",
                "11.0.6.10.1",
                "8.100.10.1",
                "8.100.08.1",
                "8.99.01.1",
            ]
        );
    }

    #[test]
    fn test_release_versions_skip_unpublished_macos_archives() {
        let releases = [
            release(
                "11.0.9.12.1",
                Some(indoc::indoc! {"
                    | macOS x64 | [Download](https://corretto.aws/downloads/resources/11.0.9.12.1/amazon-corretto-11.0.9.12.1-macosx-x64.tar.gz) |
                    | Linux aarch64 | [Download](https://corretto.aws/downloads/resources/11.0.9.12.1/amazon-corretto-11.0.9.12.1-linux-aarch64.tar.gz) |
                "}),
            ),
            release(
                "11.0.32.12.1",
                Some(
                    "[Download](https://corretto.aws/downloads/resources/11.0.32.12.1/amazon-corretto-11.0.32.12.1-macosx-aarch64.tar.gz)",
                ),
            ),
        ];
        assert_eq!(
            available_release_versions(&releases, "macos", "aarch64"),
            ["11.0.32.12.1"]
        );
        assert_eq!(
            available_release_versions(&releases, "macos", "x64"),
            ["11.0.9.12.1"]
        );
    }

    #[test]
    fn test_release_versions_skip_linux_only_update_on_macos() {
        let releases = [
            release(
                "21.0.9.11.1",
                Some(indoc::indoc! {"
                    Linux only release; for other platforms, please use 21.0.9.10.1.
                    | Linux x64 | [Download](https://corretto.aws/downloads/resources/21.0.9.11.1/amazon-corretto-21.0.9.11.1-linux-x64.tar.gz) |
                    | macOS aarch64 | [Download](https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-macosx-aarch64.tar.gz) |
                "}),
            ),
            release(
                "21.0.9.10.1",
                Some(indoc::indoc! {"
                    | Linux x64 | [Download](https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-linux-x64.tar.gz) |
                    | macOS aarch64 | [Download](https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-macosx-aarch64.tar.gz) |
                "}),
            ),
        ];
        assert_eq!(
            available_release_versions(&releases, "macos", "aarch64"),
            ["21.0.9.10.1"]
        );
        assert_eq!(
            available_release_versions(&releases, "linux", "x64"),
            ["21.0.9.11.1", "21.0.9.10.1"]
        );
    }

    #[test]
    fn test_release_versions_require_archive_download_link() {
        let releases = [
            release("11.0.9.12.1", None),
            release(
                "11.0.9.12.1",
                Some("amazon-corretto-11.0.9.12.1-macosx-aarch64.tar.gz"),
            ),
            release(
                "11.0.9.12.1",
                Some(
                    "[Signature](https://corretto.aws/downloads/resources/11.0.9.12.1/amazon-corretto-11.0.9.12.1-macosx-aarch64.tar.gz.sig)",
                ),
            ),
            release("not-a-version", None),
        ];
        assert_eq!(
            available_release_versions(&releases, "macos", "aarch64"),
            [] as [String; 0]
        );
    }

    #[test]
    fn test_release_versions_from_assets() {
        let mut release = release("21.0.9.10.1", None);
        release.assets.push(Asset {
            url: String::new(),
            id: 0,
            node_id: String::new(),
            name: "amazon-corretto-21.0.9.10.1-windows-x64-jdk.zip".to_string(),
            label: String::new(),
            content_type: "application/zip".to_string(),
            state: "uploaded".to_string(),
            size: 0,
            browser_download_url: "https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-windows-x64-jdk.zip".to_string(),
        });
        assert_eq!(
            available_release_versions(&[release], "windows", "x64"),
            ["21.0.9.10.1"]
        );
    }

    #[test]
    fn test_matches_version_component_boundaries() {
        assert!(matches_version("11.0.32.12.1", "11"));
        assert!(matches_version("11.0.32.12.1", "11.0.32"));
        assert!(matches_version("11.0.32.12.1", "11.0.32.12.1"));
        assert!(!matches_version("11.0.32.12.1", "11.0.3"));
        assert!(!matches_version("11.0.32.12.1", "1"));
        assert!(!matches_version("11.0.32.12.1", "11.0.32.12.10"));
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_get_runtime_archive_latest_exact() -> Result<()> {
        let expected_version = JAVA_11_VERSION;
        let (version, file_name, archive) = get_runtime_archive(expected_version).await?;
        assert_eq!(expected_version, version);
        assert!(file_name.contains(expected_version));
        assert!(archive.len()? > 0);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_get_runtime_archive_partial_version() -> Result<()> {
        let partial_version = JAVA_8_VERSION
            .split('.')
            .take(2)
            .collect::<Vec<_>>()
            .join(".");
        let (version, file_name, archive) = get_runtime_archive(&partial_version).await?;
        assert!(version.starts_with(&partial_version));
        assert!(file_name.contains(&partial_version));
        assert!(archive.len()? > 0);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_get_runtime_archive_latest_major_version() -> Result<()> {
        let major_version = "17";
        let (version, file_name, archive) = get_runtime_archive(major_version).await?;
        assert!(version.starts_with(major_version));
        assert!(file_name.contains(major_version));
        assert!(archive.len()? > 0);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_get_runtime_archive_latest_lts() -> Result<()> {
        let (version, _file_name, archive) = get_runtime_archive("*").await?;
        let expected_major_version = DEFAULT_MAJOR_VERSION.to_string();
        assert!(version.starts_with(expected_major_version.as_str()));
        assert!(archive.len()? > 0);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_get_runtime_archive_unsupported_version() {
        let result = get_runtime_archive("21.0.0.0.0").await;
        assert!(matches!(result, Err(Error::RequestError(_))));
    }

    #[tokio::test]
    async fn test_get_runtime_archive_invalid() {
        let result = get_runtime_archive("0").await;
        assert!(matches!(result, Err(Error::UnsupportedVersion(_))));

        let traversal = get_runtime_archive("21.0.1.2.3/../../evil").await;
        assert!(matches!(traversal, Err(Error::UnsupportedVersion(_))));
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_download_archive() -> Result<()> {
        let version = JAVA_21_VERSION;
        let (_file_name, archive) = download_archive(version).await?;
        assert!(archive.len()? > 0);
        Ok(())
    }

    #[test]
    fn test_available_release_archives_captures_sha256() {
        let sha_new = "2aaa2a9a43143b20ff0b28c8d0da27407b97dc40b160d9a2f60a26965815e948";
        let releases = [
            release(
                "21.0.9.11.1",
                Some(&format!(
                    "|[Linux x64](https://docs.aws.amazon.com)|JDK|[amazon-corretto-21.0.9.11.1-linux-x64.tar.gz](https://corretto.aws/downloads/resources/21.0.9.11.1/amazon-corretto-21.0.9.11.1-linux-x64.tar.gz)|`d57a8686739a5e1c1a5fc0a1530cb089` /<br /> `{sha_new}`|[Download](https://corretto.aws/downloads/resources/21.0.9.11.1/amazon-corretto-21.0.9.11.1-linux-x64.tar.gz.sig)|"
                )),
            ),
            release(
                "21.0.0.1.1",
                Some(
                    "|[Linux x64]|JDK|[amazon-corretto-21.0.0.1.1-linux-x64.tar.gz](https://corretto.aws/downloads/resources/21.0.0.1.1/amazon-corretto-21.0.0.1.1-linux-x64.tar.gz)|`d57a8686739a5e1c1a5fc0a1530cb089`||",
                ),
            ),
        ];
        assert_eq!(
            available_release_archives(&releases, "linux", "x64"),
            [
                ReleaseArchive {
                    version: "21.0.9.11.1".to_string(),
                    sha256: Some(sha_new.to_string()),
                },
                ReleaseArchive {
                    version: "21.0.0.1.1".to_string(),
                    sha256: None,
                },
            ]
        );
    }

    #[test]
    fn test_extract_release_sha256_fails_closed_when_missing() -> Result<()> {
        let (file_name, url) = archive_location("21.0.9.11.1", "linux", "x64");
        let sha = "2aaa2a9a43143b20ff0b28c8d0da27407b97dc40b160d9a2f60a26965815e948";
        let with_sha = release(
            "21.0.9.11.1",
            Some(&format!(
                "|[Linux x64]|JDK|[{file_name}]({url})|`d57a8686739a5e1c1a5fc0a1530cb089` /<br /> `{sha}`||"
            )),
        );
        assert_eq!(extract_release_sha256(&with_sha, &file_name, &url)?, sha);

        let without_sha = release(
            "21.0.9.11.1",
            Some(&format!(
                "|[Linux x64]|JDK|[{file_name}]({url})|`d57a8686739a5e1c1a5fc0a1530cb089`||"
            )),
        );
        assert!(matches!(
            extract_release_sha256(&without_sha, &file_name, &url),
            Err(Error::ArchiveError(message)) if message.contains(&file_name)
        ));

        let empty_body = release("21.0.9.11.1", None);
        assert!(matches!(
            extract_release_sha256(&empty_body, &file_name, &url),
            Err(Error::ArchiveError(_))
        ));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_get_release_versions() -> Result<()> {
        let (os, arch) = host_os_arch();
        for (major_version, expected_version) in [
            ("11", JAVA_11_VERSION),
            ("21", JAVA_21_VERSION),
            ("25", JAVA_25_VERSION),
        ] {
            let release_versions = get_release_versions(major_version, os, arch).await?;
            assert!(
                release_versions
                    .iter()
                    .any(|version| version == expected_version)
            );
        }
        Ok(())
    }

    #[test]
    fn test_default_major_version_matches_default_java_version() {
        assert_eq!(
            DEFAULT_MAJOR_VERSION,
            parse_major_version(DEFAULT_JAVA_VERSION)
        );
        assert_eq!(DEFAULT_MAJOR_VERSION, JAVA_25.java());
    }

    #[test]
    fn test_resolve_version_requirement() {
        assert_eq!(
            resolve_version_requirement("*"),
            DEFAULT_MAJOR_VERSION.to_string()
        );
        assert_eq!(resolve_version_requirement("*"), JAVA_25.java().to_string());
        assert_eq!(resolve_version_requirement("21"), "21");
        assert_eq!(
            resolve_version_requirement(JAVA_25_VERSION),
            JAVA_25_VERSION
        );
    }

    #[test]
    fn test_parse_major_version() {
        assert_eq!(11, parse_major_version("11"));
        assert_eq!(8, parse_major_version("8.472.08.1"));
        assert_eq!(25, parse_major_version(JAVA_25_VERSION));
        assert_eq!(u16::MAX, parse_major_version("65535.0.1"));
        assert_eq!(0, parse_major_version("65536.0.1"));
        assert_eq!(0, parse_major_version("8u402"));
        assert_eq!(0, parse_major_version(".1"));
        assert_eq!(0, parse_major_version("0"));
        assert_eq!(0, parse_major_version(""));
        assert_eq!(0, parse_major_version("a"));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_host_os_arch_returns_supported_tuple() {
        let (os, arch) = host_os_arch();
        assert!(
            matches!(os, "macos" | "windows" | "linux" | "alpine-linux"),
            "unexpected os {os}"
        );
        assert!(
            matches!(arch, "x64" | "x86" | "aarch64"),
            "unexpected arch {arch}"
        );
        if os == "macos" && consts::ARCH == "x86_64" {
            assert_eq!(arch, "x64", "Intel Mac must map to x64");
        }
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    #[test]
    fn test_github_api_headers_and_version_number_overflow() {
        let headers = github_api_headers();
        assert!(headers.iter().any(|(k, _)| k == "user-agent"));
        assert!(headers.iter().any(|(k, _)| k == GITHUB_API_VERSION_HEADER));
        // Overflowing numeric component in checked_mul(10) falls back to 0 without panicking.
        assert_eq!(parse_major_version("99999"), 0);
    }
}
