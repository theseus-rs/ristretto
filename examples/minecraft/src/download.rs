//! Concurrent SHA-1 verified downloader, asset cache manager, and native library extractor.

use crate::manifest::{
    ASSET_OBJECTS_BASE_URL, AssetIndex, Platform, ResolvedLibrary, VERSION_MANIFEST_URL,
    VersionDetails, VersionManifest, resolve_libraries, validate_https_url, validate_sha1_hex,
    validate_single_segment_id,
};
use reqwest::Client;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use zip::ZipArchive;

const USER_AGENT: &str = concat!("ristretto-minecraft/", env!("CARGO_PKG_VERSION"));
const MAX_CONCURRENT_DOWNLOADS: usize = 16;
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// Upper bound per extracted native shared library to guard against zip bombs.
const MAX_NATIVE_ENTRY_BYTES: u64 = 128 * 1024 * 1024;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Fully downloaded and verified files ready to launch a Minecraft version.
#[derive(Debug, Clone)]
pub(crate) struct PreparedGame {
    pub(crate) details: VersionDetails,
    pub(crate) platform: Platform,
    pub(crate) game_dir: PathBuf,
    pub(crate) assets_dir: PathBuf,
    pub(crate) natives_dir: PathBuf,
    pub(crate) client_jar: PathBuf,
    pub(crate) classpath_jars: Vec<PathBuf>,
}

/// Builds the shared HTTPS client (`rustls`).
pub(crate) fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .user_agent(USER_AGENT)
        .https_only(true)
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_REQUEST_TIMEOUT)
        .build()
        .map_err(|err| format!("failed to construct HTTP client: {err}"))
}

/// Ensures the requested Minecraft version manifest, client JAR, libraries, natives, and game
/// assets are downloaded, SHA-1 verified, and cached under `game_dir`.
pub(crate) async fn prepare_game_files(
    client: &Client,
    game_dir: &Path,
    version_id: &str,
    offline: bool,
) -> Result<PreparedGame, String> {
    validate_single_segment_id("version ID", version_id)?;
    let platform = Platform::current()?;
    fs::create_dir_all(game_dir)
        .map_err(|err| format!("failed to create {}: {err}", game_dir.display()))?;

    let details = load_version_details(client, game_dir, version_id, offline).await?;
    validate_single_segment_id("manifest version ID", &details.id)?;
    validate_single_segment_id("asset index ID", &details.asset_index.id)?;

    // 1. Client JAR.
    let client_jar = game_dir
        .join("versions")
        .join(&details.id)
        .join(format!("{}.jar", details.id));
    ensure_file(
        client,
        &details.downloads.client.url,
        &client_jar,
        &details.downloads.client.sha1,
        offline,
        "client JAR",
    )
    .await?;

    // 2. Libraries + native classifier JARs (concurrently).
    let libraries = resolve_libraries(&details, &platform)?;
    let libraries_dir = game_dir.join("libraries");
    download_libraries(client, &libraries_dir, &libraries, offline).await?;

    // 3. Extract native shared libraries into `<game_dir>/natives/<version>/`.
    let natives_dir = game_dir.join("natives").join(&details.id);
    extract_native_libraries(&libraries_dir, &natives_dir, &libraries)?;

    // 4. Asset index & game asset objects (concurrently).
    let assets_dir = game_dir.join("assets");
    let index_path = assets_dir
        .join("indexes")
        .join(format!("{}.json", details.asset_index.id));
    ensure_file(
        client,
        &details.asset_index.url,
        &index_path,
        &details.asset_index.sha1,
        offline,
        "asset index",
    )
    .await?;

    let index_bytes = fs::read(&index_path)
        .map_err(|err| format!("failed to read {}: {err}", index_path.display()))?;
    let asset_index: AssetIndex = serde_json::from_slice(&index_bytes)
        .map_err(|err| format!("invalid asset index JSON {}: {err}", index_path.display()))?;
    download_assets(client, &assets_dir, &asset_index, offline).await?;

    let mut classpath_jars: Vec<PathBuf> = libraries
        .iter()
        .filter(|lib| lib.add_to_classpath)
        .map(|lib| libraries_dir.join(&lib.relative_path))
        .collect();
    classpath_jars.push(client_jar.clone());

    Ok(PreparedGame {
        details,
        platform,
        game_dir: game_dir.to_path_buf(),
        assets_dir,
        natives_dir,
        client_jar,
        classpath_jars,
    })
}

/// Downloads and SHA-1 verifies Mojang's published `ProGuard` `client_mappings` (`client.txt`) if
/// present in `details.downloads.client_mappings`.
pub(crate) async fn ensure_client_mappings(
    client: &Client,
    game_dir: &Path,
    details: &VersionDetails,
    offline: bool,
) -> Result<Option<PathBuf>, String> {
    let Some(artifact) = &details.downloads.client_mappings else {
        return Ok(None);
    };
    validate_single_segment_id("manifest version ID", &details.id)?;
    let dest = game_dir
        .join("versions")
        .join(&details.id)
        .join("client_mappings.txt");
    ensure_file(
        client,
        &artifact.url,
        &dest,
        &artifact.sha1,
        offline,
        "client_mappings",
    )
    .await?;
    Ok(Some(dest))
}

async fn load_version_details(
    client: &Client,
    game_dir: &Path,
    version_id: &str,
    offline: bool,
) -> Result<VersionDetails, String> {
    let version_json_path = game_dir
        .join("versions")
        .join(version_id)
        .join(format!("{version_id}.json"));

    if offline {
        if !version_json_path.exists() {
            return Err(format!(
                "version {version_id} is not cached at {} (run without --offline first)",
                version_json_path.display()
            ));
        }
    } else {
        println!("[download] Fetching Mojang version manifest for Minecraft {version_id}...");
        let manifest_bytes = http_get_bytes(client, VERSION_MANIFEST_URL).await?;
        let manifest_cache = game_dir.join("manifests").join("version_manifest_v2.json");
        write_atomic(&manifest_cache, &manifest_bytes)?;
        let manifest: VersionManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|err| format!("failed to parse version_manifest_v2.json: {err}"))?;
        let summary = manifest
            .versions
            .iter()
            .find(|entry| entry.id == version_id)
            .ok_or_else(|| {
                format!(
                    "Minecraft version '{version_id}' not found in Mojang manifest (latest release: {})",
                    manifest.latest.release
                )
            })?;
        ensure_file(
            client,
            &summary.url,
            &version_json_path,
            &summary.sha1,
            false,
            "version metadata",
        )
        .await?;
    }

    let raw = fs::read(&version_json_path)
        .map_err(|err| format!("failed to read {}: {err}", version_json_path.display()))?;
    serde_json::from_slice(&raw)
        .map_err(|err| format!("failed to parse {}: {err}", version_json_path.display()))
}

#[derive(Debug, Clone)]
struct DownloadTask {
    url: String,
    dest: PathBuf,
    sha1: String,
}

async fn download_libraries(
    client: &Client,
    libraries_dir: &Path,
    libraries: &[ResolvedLibrary],
    offline: bool,
) -> Result<(), String> {
    let mut pending = Vec::new();
    for lib in libraries {
        let dest = libraries_dir.join(&lib.relative_path);
        if verify_file_sha1(&dest, &lib.sha1)? {
            continue;
        }
        if offline {
            return Err(format!(
                "missing or corrupted cached library {} at {} (--offline)",
                lib.name,
                dest.display()
            ));
        }
        pending.push(DownloadTask {
            url: lib.url.clone(),
            dest,
            sha1: lib.sha1.clone(),
        });
    }

    if pending.is_empty() {
        println!(
            "[download] All {} libraries verified in cache.",
            libraries.len()
        );
        return Ok(());
    }

    println!(
        "[download] Downloading {} of {} libraries...",
        pending.len(),
        libraries.len()
    );
    run_concurrent_downloads(client, pending, "libraries", 25).await
}

async fn download_assets(
    client: &Client,
    assets_dir: &Path,
    asset_index: &AssetIndex,
    offline: bool,
) -> Result<(), String> {
    // Deduplicate identical hashes referenced by multiple logical asset paths.
    let mut unique_objects: BTreeMap<String, u64> = BTreeMap::new();
    for object in asset_index.objects.values() {
        unique_objects
            .entry(object.hash.clone())
            .or_insert(object.size);
    }

    let objects_dir = assets_dir.join("objects");
    let mut pending = Vec::new();
    for hash in unique_objects.keys() {
        validate_sha1_hex("asset SHA-1 hash", hash)?;
        let prefix = hash
            .get(..2)
            .ok_or_else(|| format!("invalid asset SHA-1 hash '{hash}'"))?;
        let dest = objects_dir.join(prefix).join(hash);
        if verify_file_sha1(&dest, hash)? {
            continue;
        }
        if offline {
            return Err(format!(
                "missing or corrupted cached asset object {hash} at {} (--offline)",
                dest.display()
            ));
        }
        pending.push(DownloadTask {
            url: format!("{ASSET_OBJECTS_BASE_URL}/{prefix}/{hash}"),
            dest,
            sha1: hash.clone(),
        });
    }

    if pending.is_empty() {
        println!(
            "[download] All {} asset objects verified in cache.",
            unique_objects.len()
        );
        return Ok(());
    }

    println!(
        "[download] Downloading {} of {} asset objects...",
        pending.len(),
        unique_objects.len()
    );
    run_concurrent_downloads(client, pending, "assets", 250).await
}

async fn run_concurrent_downloads(
    client: &Client,
    tasks: Vec<DownloadTask>,
    label: &'static str,
    progress_step: usize,
) -> Result<(), String> {
    let total = tasks.len();
    let completed = Arc::new(AtomicUsize::new(0));
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
    let mut join_set = JoinSet::new();

    for task in tasks {
        let client = client.clone();
        let semaphore = Arc::clone(&semaphore);
        let completed = Arc::clone(&completed);
        join_set.spawn(async move {
            let _permit = semaphore
                .acquire_owned()
                .await
                .map_err(|err| format!("download semaphore closed: {err}"))?;
            download_verified_file(&client, &task.url, &task.dest, &task.sha1).await?;
            let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
            if done == total || (progress_step > 0 && done.is_multiple_of(progress_step)) {
                println!("[download] {label}: {done}/{total}");
            }
            Ok::<(), String>(())
        });
    }

    let mut first_error: Option<String> = None;
    while let Some(result) = join_set.join_next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
            Err(join_err) => {
                if first_error.is_none() {
                    first_error = Some(format!("download task panicked: {join_err}"));
                }
            }
        }
    }

    if let Some(err) = first_error {
        return Err(err);
    }
    Ok(())
}

async fn ensure_file(
    client: &Client,
    url: &str,
    dest: &Path,
    expected_sha1: &str,
    offline: bool,
    label: &str,
) -> Result<(), String> {
    validate_sha1_hex(label, expected_sha1)?;
    if verify_file_sha1(dest, expected_sha1)? {
        return Ok(());
    }
    if offline {
        return Err(format!(
            "missing or corrupted cached {label} at {} (--offline)",
            dest.display()
        ));
    }
    println!("[download] Fetching {label}...");
    download_verified_file(client, url, dest, expected_sha1).await
}

async fn download_verified_file(
    client: &Client,
    url: &str,
    dest: &Path,
    expected_sha1: &str,
) -> Result<(), String> {
    validate_sha1_hex("expected SHA-1", expected_sha1)?;
    let bytes = http_get_bytes(client, url).await?;
    let actual = sha1_hex(&bytes);
    if !actual.eq_ignore_ascii_case(expected_sha1) {
        return Err(format!(
            "SHA-1 mismatch for {url}: expected {expected_sha1}, got {actual}"
        ));
    }
    write_atomic(dest, &bytes)
}

async fn http_get_bytes(client: &Client, url: &str) -> Result<Vec<u8>, String> {
    validate_https_url("download URL", url)?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("GET {url} failed: {err}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("GET {url} returned HTTP {status}"));
    }
    response
        .bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|err| format!("failed to read body from {url}: {err}"))
}

fn extract_native_libraries(
    libraries_dir: &Path,
    natives_dir: &Path,
    libraries: &[ResolvedLibrary],
) -> Result<(), String> {
    fs::create_dir_all(natives_dir)
        .map_err(|err| format!("failed to create {}: {err}", natives_dir.display()))?;

    let native_libs: Vec<&ResolvedLibrary> =
        libraries.iter().filter(|lib| lib.extract_natives).collect();

    let mut stamp_input = String::new();
    for lib in &native_libs {
        let _ = writeln!(&mut stamp_input, "{}={}", lib.name, lib.sha1);
    }
    let expected_stamp = sha1_hex(stamp_input.as_bytes());
    let stamp_path = natives_dir.join(".extracted.sha1");
    if let Ok(existing) = fs::read_to_string(&stamp_path)
        && existing.trim() == expected_stamp
    {
        return Ok(());
    }

    let mut extracted_count = 0usize;
    for lib in native_libs {
        let jar_path = libraries_dir.join(&lib.relative_path);
        let file = File::open(&jar_path)
            .map_err(|err| format!("failed to open native JAR {}: {err}", jar_path.display()))?;
        let mut archive = ZipArchive::new(file)
            .map_err(|err| format!("failed to read native JAR {}: {err}", jar_path.display()))?;

        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(|err| {
                format!("read zip entry {index} in {}: {err}", jar_path.display())
            })?;
            if entry.is_dir() || entry.is_symlink() {
                continue;
            }
            let entry_name = entry
                .name()
                .map_err(|err| format!("read zip entry name in {}: {err}", jar_path.display()))?
                .into_owned();
            let Some(enclosed) = entry.enclosed_name() else {
                return Err(format!(
                    "unsafe zip entry path '{entry_name}' in {}",
                    jar_path.display()
                ));
            };
            if entry_name.starts_with("META-INF/")
                || lib
                    .extract_excludes
                    .iter()
                    .any(|prefix| entry_name.starts_with(prefix))
            {
                continue;
            }
            if !is_native_shared_library(&entry_name) {
                continue;
            }
            let Some(file_name) = enclosed.file_name() else {
                continue;
            };
            if entry.size() > MAX_NATIVE_ENTRY_BYTES {
                return Err(format!(
                    "native zip entry '{entry_name}' in {} exceeds {MAX_NATIVE_ENTRY_BYTES} byte limit",
                    jar_path.display()
                ));
            }
            let dest = natives_dir.join(file_name);
            let mut content = Vec::new();
            let mut limited = (&mut entry).take(MAX_NATIVE_ENTRY_BYTES.saturating_add(1));
            limited
                .read_to_end(&mut content)
                .map_err(|err| format!("extract {entry_name}: {err}"))?;
            if (content.len() as u64) > MAX_NATIVE_ENTRY_BYTES {
                return Err(format!(
                    "native zip entry '{entry_name}' in {} exceeded {MAX_NATIVE_ENTRY_BYTES} byte decompression limit",
                    jar_path.display()
                ));
            }
            write_atomic(&dest, &content)?;
            extracted_count += 1;
        }
    }

    write_atomic(&stamp_path, expected_stamp.as_bytes())?;
    println!(
        "[download] Extracted {extracted_count} native library file(s) to {}",
        natives_dir.display()
    );
    Ok(())
}

fn is_native_shared_library(entry_name: &str) -> bool {
    let Some(file_name) = Path::new(entry_name).file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = file_name.to_ascii_lowercase();
    let lower_path = Path::new(&lower);
    if lower_path.file_stem().is_some_and(|stem| !stem.is_empty())
        && lower_path
            .extension()
            .is_some_and(|ext| ext == "dylib" || ext == "jnilib" || ext == "so" || ext == "dll")
    {
        return true;
    }
    if let Some((prefix, version_suffix)) = lower.split_once(".so.") {
        return !prefix.is_empty()
            && !version_suffix.is_empty()
            && version_suffix
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    }
    false
}

/// Computes the lowercase hex SHA-1 digest of `bytes`.
pub(crate) fn sha1_hex(bytes: &[u8]) -> String {
    let digest = Sha1::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Checks whether `path` exists and its SHA-1 digest matches `expected_sha1`.
pub(crate) fn verify_file_sha1(path: &Path, expected_sha1: &str) -> Result<bool, String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("failed to open {}: {err}", path.display())),
    };
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        if read == 0 {
            break;
        }
        if let Some(chunk) = buffer.get(..read) {
            hasher.update(chunk);
        }
    }
    let digest = hasher.finalize();
    let mut actual = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut actual, "{byte:02x}");
    }
    Ok(actual.eq_ignore_ascii_case(expected_sha1))
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
    }
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = dest
        .file_name()
        .map_or_else(|| "file".to_string(), |n| n.to_string_lossy().into_owned());
    let tmp_name = format!(".{file_name}.tmp-{}-{seq}", std::process::id());
    let tmp_path = dest.with_file_name(tmp_name);
    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {err}", tmp_path.display()));
    }
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to rename into {}: {err}", dest.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_hex_matches_known_vector() {
        assert_eq!(
            sha1_hex(b"hello world"),
            "2aae6c35c94fcfb415dbe95f408b9ce91ee846ed"
        );
    }

    #[test]
    fn verify_file_sha1_checks_contents_and_missing_files() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let path = dir.path().join("sample.bin");
        assert!(!verify_file_sha1(
            &path,
            "2aae6c35c94fcfb415dbe95f408b9ce91ee846ed"
        )?);
        write_atomic(&path, b"hello world")?;
        assert!(verify_file_sha1(
            &path,
            "2aae6c35c94fcfb415dbe95f408b9ce91ee846ed"
        )?);
        assert!(!verify_file_sha1(
            &path,
            "0000000000000000000000000000000000000000"
        )?);
        Ok(())
    }

    #[test]
    fn recognizes_native_shared_library_extensions() {
        assert!(is_native_shared_library(
            "macos/arm64/org/lwjgl/liblwjgl.dylib"
        ));
        assert!(is_native_shared_library("linux/x64/org/lwjgl/libglfw.so"));
        assert!(is_native_shared_library("libopenal.so.1"));
        assert!(is_native_shared_library("linux/x64/libopenal.so.1.23.1"));
        assert!(is_native_shared_library("windows/x64/org/lwjgl/lwjgl.dll"));
        assert!(!is_native_shared_library(
            "macos/arm64/org/lwjgl/liblwjgl.dylib.sha1"
        ));
        assert!(!is_native_shared_library("linux/x64/libglfw.so.sha1"));
        assert!(!is_native_shared_library("linux/x64/libglfw.so.git"));
        assert!(!is_native_shared_library("linux/x64/libglfw.so."));
        assert!(!is_native_shared_library("dir.so.1/readme.txt"));
        assert!(!is_native_shared_library("META-INF/MANIFEST.MF"));
    }

    #[test]
    fn extract_native_libraries_filters_non_numeric_so_and_rejects_traversal() -> Result<(), String>
    {
        use std::io::Write;
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;

        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let libs_dir = dir.path().join("libs");
        let natives_dir = dir.path().join("natives");
        fs::create_dir_all(&libs_dir).map_err(|err| err.to_string())?;

        // 1. Valid native JAR with good .so / .so.1 and non-library .so.sha1 / .so.git files.
        let good_jar = libs_dir.join("good.jar");
        {
            let file = File::create(&good_jar).map_err(|err| err.to_string())?;
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            for (name, data) in [
                ("linux/x64/libfoo.so", b"elf1".as_slice()),
                ("linux/x64/libfoo.so.1", b"elf2".as_slice()),
                ("linux/x64/libfoo.so.sha1", b"deadbeef".as_slice()),
                ("linux/x64/libfoo.so.git", b"git".as_slice()),
            ] {
                writer
                    .start_file(name, opts)
                    .map_err(|err| err.to_string())?;
                writer.write_all(data).map_err(|err| err.to_string())?;
            }
            writer.finish().map_err(|err| err.to_string())?;
        }
        let good_lib = ResolvedLibrary {
            name: "org.example:good:1.0:natives-linux".to_string(),
            relative_path: PathBuf::from("good.jar"),
            url: "https://example.invalid/good.jar".to_string(),
            sha1: "1111111111111111111111111111111111111111".to_string(),
            size: 1,
            add_to_classpath: false,
            extract_natives: true,
            extract_excludes: Vec::new(),
        };
        extract_native_libraries(&libs_dir, &natives_dir, &[good_lib])?;
        assert!(natives_dir.join("libfoo.so").exists());
        assert!(natives_dir.join("libfoo.so.1").exists());
        assert!(!natives_dir.join("libfoo.so.sha1").exists());
        assert!(!natives_dir.join("libfoo.so.git").exists());

        // 2. Malicious ZIP entry with `../` traversal must be rejected.
        let bad_jar = libs_dir.join("bad.jar");
        {
            let file = File::create(&bad_jar).map_err(|err| err.to_string())?;
            let mut writer = ZipWriter::new(file);
            writer
                .start_file("../escape.so", SimpleFileOptions::default())
                .map_err(|err| err.to_string())?;
            writer.write_all(b"evil").map_err(|err| err.to_string())?;
            writer.finish().map_err(|err| err.to_string())?;
        }
        let bad_lib = ResolvedLibrary {
            name: "org.example:bad:1.0:natives-linux".to_string(),
            relative_path: PathBuf::from("bad.jar"),
            url: "https://example.invalid/bad.jar".to_string(),
            sha1: "2222222222222222222222222222222222222222".to_string(),
            size: 1,
            add_to_classpath: false,
            extract_natives: true,
            extract_excludes: Vec::new(),
        };
        let bad_natives_dir = dir.path().join("natives-bad");
        assert!(extract_native_libraries(&libs_dir, &bad_natives_dir, &[bad_lib]).is_err());
        Ok(())
    }
}
