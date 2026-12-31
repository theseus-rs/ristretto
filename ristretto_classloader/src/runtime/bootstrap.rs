#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::Error;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::runtime::http::DownloadedArchive;
use crate::runtime::util;
use crate::{Class, ClassLoader, ClassLoaderType, ClassPath, Result};
use ahash::AHashMap;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use flate2::bufread::GzDecoder;
use parking_lot::RwLock;
use ristretto_classfile::Error::IoError;
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_1_0_2, JAVA_8};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::{env, io};
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use tar::Archive;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use tracing::{debug, warn};

/// The default Java version used by the class loader. This is the version that will be used if no
/// version is specified when creating a class loader.
pub const DEFAULT_JAVA_VERSION: &str = JAVA_25_VERSION;

/// Java 8 LTS version
pub const JAVA_8_VERSION: &str = "8.514.01.1";

/// Java 11 LTS version
pub const JAVA_11_VERSION: &str = "11.0.33.1.1";

/// Java 17 LTS version
pub const JAVA_17_VERSION: &str = "17.0.21.1.2";

/// Java 21 LTS version
pub const JAVA_21_VERSION: &str = "21.0.13.1.2";

/// Java 25 LTS version (also the default)
pub const JAVA_25_VERSION: &str = "25.0.5.1.2";

/// Array of all supported Java LTS versions for iteration in tests
pub const ALL_LTS_VERSIONS: &[&str] = &[
    JAVA_8_VERSION,
    JAVA_11_VERSION,
    JAVA_17_VERSION,
    JAVA_21_VERSION,
    JAVA_25_VERSION,
];

/// The access flags for primitive classes in the Java runtime. These classes are public, final, and
/// abstract, meaning they cannot be instantiated and do not have any methods or fields.
const PRIMITIVE_CLASS_ACCESS_FLAGS: ClassAccessFlags = ClassAccessFlags::from_bits_retain(
    ClassAccessFlags::PUBLIC.bits()
        | ClassAccessFlags::FINAL.bits()
        | ClassAccessFlags::ABSTRACT.bits(),
);

/// Get a class loader for the default Java runtime version. If the version is not installed, the
/// archive will be downloaded and extracted.
///
/// # Errors
///
/// An error will be returned if the class loader cannot be created.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub async fn default_class_loader() -> Result<(PathBuf, String, Arc<ClassLoader>)> {
    version_class_loader(DEFAULT_JAVA_VERSION).await
}

/// `wasm32-unknown-unknown` cannot perform I/O. The JDK home must be supplied via
/// `RISTRETTO_JDK_<MAJOR>_HOME`, `RISTRETTO_JDKS_DIR`, or `RISTRETTO_JDK_HOME`.
///
/// # Errors
///
/// Returns an error if no environment variable resolves to a valid JDK home.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub async fn default_class_loader() -> Result<(PathBuf, String, Arc<ClassLoader>)> {
    version_class_loader(DEFAULT_JAVA_VERSION).await
}

/// `wasm32-unknown-unknown` implementation of `version_class_loader`.
///
/// Networking and on-demand JDK downloads are not available, so the JDK must be supplied via one of
/// the following environment variables (checked in order):
///
/// 1. `RISTRETTO_JDK_<MAJOR>_HOME` — points directly at the JDK home for the requested major
///    version (e.g. `RISTRETTO_JDK_25_HOME=/jdks/25`).
/// 2. `RISTRETTO_JDKS_DIR` — points at a directory containing one entry per full version string
///    (e.g. `<dir>/25.0.5.1.2`).
/// 3. `RISTRETTO_JDK_HOME` — generic fallback pointing at any JDK.
///
/// # Errors
///
/// Returns an error if none of the environment variables resolve to a valid JDK home or the JDK
/// cannot be loaded.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub async fn version_class_loader(version: &str) -> Result<(PathBuf, String, Arc<ClassLoader>)> {
    let major = version.split('.').next().unwrap_or(version);
    let env_key = format!("RISTRETTO_JDK_{major}_HOME");
    if let Ok(path) = std::env::var(&env_key) {
        return home_class_loader(Path::new(&path)).await;
    }
    if let Ok(dir) = std::env::var("RISTRETTO_JDKS_DIR") {
        let path = Path::new(&dir).join(version);
        return home_class_loader(&path).await;
    }
    if let Ok(path) = std::env::var("RISTRETTO_JDK_HOME") {
        return home_class_loader(Path::new(&path)).await;
    }
    Err(IoError(format!(
        "JDK not found for version {version}; set {env_key}, RISTRETTO_JDKS_DIR, or RISTRETTO_JDK_HOME"
    ))
    .into())
}

/// Parses the `JAVA_VERSION` property value from a JDK `release` file.
fn parse_release_java_version(release: &str) -> Option<String> {
    let (_, value) = release.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "JAVA_VERSION").then_some((key, value))
    })?;
    Some(value.replace('"', "").trim().to_owned())
}

/// Process-wide cache of JDK home version strings (`version.txt` / `release`) so repeated
/// `default_class_loader()` / `version_class_loader()` calls avoid redundant disk reads.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
static JAVA_HOME_VERSION_CACHE: LazyLock<RwLock<AHashMap<PathBuf, String>>> =
    LazyLock::new(|| RwLock::new(AHashMap::new()));

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn cached_java_home_version(java_home: &Path) -> Option<String> {
    if let Some(cached) = JAVA_HOME_VERSION_CACHE.read().get(java_home) {
        return Some(cached.clone());
    }
    let version = read_java_home_version(java_home)?;
    JAVA_HOME_VERSION_CACHE
        .write()
        .insert(java_home.to_path_buf(), version.clone());
    Some(version)
}

/// Synchronously reads the JDK version string from `java_home` (`version.txt` or `release`),
/// matching [`home_class_loader`].
#[must_use]
pub fn read_java_home_version(java_home: &Path) -> Option<String> {
    let version_file = java_home.join("version.txt");
    if version_file.exists() {
        return std::fs::read_to_string(version_file)
            .ok()
            .map(|s| s.trim().to_owned());
    }
    let release_file = java_home.join("release");
    let release = std::fs::read_to_string(release_file).ok()?;
    parse_release_java_version(&release)
}

/// Get a class loader for the given Java home.
///
/// # Errors
///
/// An error will be returned if the class loader cannot be created.
pub async fn home_class_loader(java_home: &Path) -> Result<(PathBuf, String, Arc<ClassLoader>)> {
    let version_file = java_home.join("version.txt");
    // Corretto version 8 does not have a release file, but includes a version.txt file. Since most
    // versions of Corretto include a version.txt file, and it should be faster to process, we can
    // use this file to determine the version.  The version.txt file also includes the full version
    // number (e.g. 21.0.5.11.1) instead of a partial version in the release file JAVA_VERSION
    // property (e.g. 21.0.5). Read synchronously (tiny <1 KiB metadata file in OS page cache)
    // to avoid a Tokio blocking-pool thread hop on every bootstrap class loader creation.
    let java_version = if version_file.exists() {
        std::fs::read_to_string(&version_file)?.trim().to_string()
    } else {
        let release_file = java_home.join("release");
        let release = std::fs::read_to_string(&release_file)?;
        let Some(java_version) = parse_release_java_version(&release) else {
            return Err(IoError("JAVA_VERSION not found in release file".to_string()).into());
        };
        java_version
    };

    let class_path = get_class_path(&java_version, java_home)?;
    let class_loader = ClassLoader::new_builtin(ClassLoaderType::Bootstrap, class_path);
    register_primitives(&class_loader).await?;
    Ok((java_home.to_path_buf(), java_version, class_loader))
}

/// Prepend entries to a bootstrap class loader's class path.
///
/// The returned class loader retains the original runtime class path after the additional entries.
/// Primitive classes are registered on the replacement loader just as they are for a newly created
/// runtime class loader.
///
/// # Errors
///
/// if primitive classes cannot be registered on the replacement class loader.
pub async fn prepend_bootstrap_class_path(
    class_loader: &Arc<ClassLoader>,
    additional_class_path: &ClassPath,
) -> Result<Arc<ClassLoader>> {
    let mut entries = additional_class_path.iter().cloned().collect::<Vec<_>>();
    if entries.is_empty() {
        return Ok(Arc::clone(class_loader));
    }
    entries.extend(class_loader.class_path().iter().cloned());

    let class_loader =
        ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(entries));
    register_primitives(&class_loader).await?;
    Ok(class_loader)
}

/// Get a class loader for the given Java runtime version.
///
/// If the version is not installed, the archive will be downloaded and extracted. A version can be
/// a partial version, a major version, or a `*` to get the latest LTS release supported by the
/// runtime.
///
/// # Errors
///
/// An error will be returned if the class loader cannot be created.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub async fn version_class_loader(version: &str) -> Result<(PathBuf, String, Arc<ClassLoader>)> {
    if let Some(result) = try_env_class_loader(version).await? {
        return Ok(result);
    }

    let (os, arch) = util::host_os_arch();
    version_class_loader_for_os(version, os, arch).await
}

/// Synchronously locates a cached local JDK home and version string for `version` without network
/// I/O.
///
/// Checks environment overrides (`RISTRETTO_JDK_<MAJOR>_HOME`, `RISTRETTO_JDKS_DIR`,
/// `RISTRETTO_JDK_HOME`) and the `~/.ristretto/<os>-<arch>/<version>` cache. The returned version
/// string matches what [`version_class_loader`] produces for the same `version`, so Class Data
/// Sharing archives can validate the JDK fingerprint and pre-seed the `jimage` cache before
/// `lib/modules` is scanned.
#[must_use]
pub fn resolve_cached_java_home(version: &str) -> Option<(PathBuf, String)> {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    use std::env;

    let major = version.split('.').next().unwrap_or(version);
    let env_key = format!("RISTRETTO_JDK_{major}_HOME");
    if let Ok(path) = env::var(&env_key)
        && !path.is_empty()
    {
        let home = PathBuf::from(path);
        return read_java_home_version(&home).map(|resolved| (home, resolved));
    }
    if let Ok(dir) = env::var("RISTRETTO_JDKS_DIR")
        && !dir.is_empty()
    {
        let home = Path::new(&dir).join(version);
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        return read_java_home_version(&home).map(|resolved| (home, resolved));
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        if home.exists() {
            return read_java_home_version(&home).map(|resolved| (home, resolved));
        }
    }
    if let Ok(path) = env::var("RISTRETTO_JDK_HOME")
        && !path.is_empty()
    {
        let home = PathBuf::from(path);
        return read_java_home_version(&home).map(|resolved| (home, resolved));
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        let (os, arch) = util::host_os_arch();
        let installation_dir = cache_home_dir()
            .join(".ristretto")
            .join([os, "-", arch].concat())
            .join(version);
        if is_complete_installation(version, os, &installation_dir).unwrap_or(false) {
            let java_home = java_home_for_os(os, installation_dir);
            let resolved_version =
                read_java_home_version(&java_home).unwrap_or_else(|| version.to_owned());
            return Some((java_home, resolved_version));
        }
    }

    None
}

/// Resolve the home directory used to cache JDK downloads. On native targets this is the user's
/// home directory (`$HOME` on Unix, `%USERPROFILE%` on Windows). On wasi we fall back to the
/// current directory because wasi does not expose a real home directory.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn cache_home_dir() -> PathBuf {
    if let Ok(value) = env::var("HOME")
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    #[cfg(target_os = "windows")]
    if let Ok(value) = env::var("USERPROFILE")
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    if let Some(home) = dirs::home_dir() {
        return home;
    }
    env::current_dir().unwrap_or_default()
}

/// Get a class loader for the given Java runtime version, targeting the specified OS and
/// architecture.
///
/// The archive is downloaded (if not already cached) and extracted under
/// `~/.ristretto/<os>-<arch>/<version>` so distributions for different platforms do not collide
/// with each other or with the host install. Host JDK overrides apply to
/// [`version_class_loader`] when selecting a runtime for local execution.
///
/// `os` accepts `"macos"`, `"linux"`, `"alpine-linux"`, or `"windows"`. `arch` accepts `"x64"`,
/// `"x86"`, or `"aarch64"`. This is intended for tests / tooling that need to inspect the JDK
/// class library shipped for a non-host OS (for example, to verify intrinsic method coverage on
/// every supported platform).
///
/// # Errors
///
/// An error will be returned if the class loader cannot be created.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub async fn version_class_loader_for_os(
    version: &str,
    os: &str,
    arch: &str,
) -> Result<(PathBuf, String, Arc<ClassLoader>)> {
    let mut version = version.to_string();
    let home_dir = cache_home_dir();

    let base_path = home_dir.join(".ristretto").join([os, "-", arch].concat());
    let mut installation_dir = base_path.join(&version);
    if !is_complete_installation(&version, os, &installation_dir)? {
        remove_incomplete_installation(&installation_dir).await?;
        #[cfg(target_family = "wasm")]
        std::fs::create_dir_all(&base_path)?;
        #[cfg(not(target_family = "wasm"))]
        tokio::fs::create_dir_all(&base_path).await?;
        let (extracted_version, file_name, archive) =
            util::get_runtime_archive_for_in(&version, os, arch, Some(&base_path)).await?;
        installation_dir = extract_archive(&version, &file_name, archive, &base_path).await?;
        version = extracted_version;
    }

    let installation_dir = java_home_for_os(os, installation_dir);
    let version = cached_java_home_version(&installation_dir).unwrap_or(version);
    let class_path = get_class_path(&version, &installation_dir)?;
    let class_loader = ClassLoader::new_builtin(ClassLoaderType::Bootstrap, class_path);
    register_primitives(&class_loader).await?;
    Ok((installation_dir, version, class_loader))
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn java_home_for_os(os: &str, installation_dir: PathBuf) -> PathBuf {
    if os == "macos" {
        installation_dir.join("Contents").join("Home")
    } else {
        installation_dir
    }
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn is_complete_installation(version: &str, os: &str, installation_dir: &Path) -> Result<bool> {
    if !installation_dir.exists() {
        return Ok(false);
    }

    let java_home = java_home_for_os(os, installation_dir.to_path_buf());
    if util::parse_major_version(version) <= JAVA_8.java() {
        return Ok(java_home.join("jre").join("lib").join("rt.jar").is_file());
    }

    if java_home.join("lib").join("modules").is_file() {
        return Ok(true);
    }

    let jmods_path = java_home.join("jmods");
    if !jmods_path.is_dir() {
        return Ok(false);
    }

    for entry in std::fs::read_dir(jmods_path)? {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "jmod")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[cfg_attr(target_family = "wasm", expect(clippy::unused_async))]
async fn remove_incomplete_installation(installation_dir: &Path) -> Result<()> {
    if !installation_dir.exists() {
        return Ok(());
    }

    #[cfg(target_family = "wasm")]
    std::fs::remove_dir_all(installation_dir)?;
    #[cfg(not(target_family = "wasm"))]
    tokio::fs::remove_dir_all(installation_dir).await?;
    Ok(())
}

/// If `RISTRETTO_JDK_<MAJOR>_HOME`, `RISTRETTO_JDKS_DIR`, or `RISTRETTO_JDK_HOME` is set, use it
/// instead of downloading a JDK. This lets users (and CI) point at a pre-installed runtime to
/// avoid network access.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
async fn try_env_class_loader(
    version: &str,
) -> Result<Option<(PathBuf, String, Arc<ClassLoader>)>> {
    let major = version.split('.').next().unwrap_or(version);
    let env_key = format!("RISTRETTO_JDK_{major}_HOME");
    if let Ok(path) = env::var(&env_key)
        && !path.is_empty()
    {
        return home_class_loader(Path::new(&path)).await.map(Some);
    }
    if let Ok(dir) = env::var("RISTRETTO_JDKS_DIR")
        && !dir.is_empty()
    {
        let path = Path::new(&dir).join(version);
        if path.exists() {
            return home_class_loader(&path).await.map(Some);
        }
    }
    if let Ok(path) = env::var("RISTRETTO_JDK_HOME")
        && !path.is_empty()
    {
        return home_class_loader(Path::new(&path)).await.map(Some);
    }
    Ok(None)
}

/// Register all primitive classes in the class loader.
async fn register_primitives(class_loader: &Arc<ClassLoader>) -> Result<()> {
    let class_loader_weak_ref = Arc::downgrade(class_loader);
    let classes = [
        create_primitive_class(&class_loader_weak_ref, "boolean")?,
        create_primitive_class(&class_loader_weak_ref, "byte")?,
        create_primitive_class(&class_loader_weak_ref, "char")?,
        create_primitive_class(&class_loader_weak_ref, "double")?,
        create_primitive_class(&class_loader_weak_ref, "float")?,
        create_primitive_class(&class_loader_weak_ref, "int")?,
        create_primitive_class(&class_loader_weak_ref, "long")?,
        create_primitive_class(&class_loader_weak_ref, "short")?,
        create_primitive_class(&class_loader_weak_ref, "void")?,
    ];
    class_loader.register_all(classes).await?;
    Ok(())
}

/// Creates a primitive class in the class loader.
fn create_primitive_class(class_loader: &Weak<ClassLoader>, primitive: &str) -> Result<Arc<Class>> {
    let mut constant_pool = ConstantPool::new();
    let this_class_index = constant_pool.add_class(primitive)?;
    let class_file = ClassFile {
        version: JAVA_1_0_2,
        constant_pool,
        access_flags: PRIMITIVE_CLASS_ACCESS_FLAGS,
        this_class: this_class_index,
        ..Default::default()
    };
    let class = Class::from(Some(class_loader.clone()), class_file)?;
    Ok(class)
}

/// Process-wide cache of immutable Java 8 bootstrap `ClassPath`s (rt.jar, resources.jar, etc.).
/// Sharing these `Jar` entries across VM instances avoids re-reading and re-parsing the ~65 MiB
/// `rt.jar` ZIP archive and its bootstrap classes on every `VM::new()`.
static RUNTIME_JAR_CLASS_PATH_CACHE: LazyLock<RwLock<AHashMap<PathBuf, ClassPath>>> =
    LazyLock::new(|| RwLock::new(AHashMap::new()));

/// Get the class path for the given version.
///
/// # Errors
///
/// An error will be returned if the class path cannot be determined.
fn get_class_path(version: &str, installation_dir: &Path) -> Result<ClassPath> {
    if util::parse_major_version(version) <= JAVA_8.java() {
        let cached = RUNTIME_JAR_CLASS_PATH_CACHE
            .read()
            .get(installation_dir)
            .cloned();
        if let Some(cached) = cached {
            return Ok(cached);
        }
        let jre_path = installation_dir.join("jre");
        let library_path = jre_path.join("lib");
        let mut class_path = Vec::with_capacity(8);
        for jar in [
            "resources.jar",
            "rt.jar",
            "sunrsasign.jar",
            "jsse.jar",
            "jce.jar",
            "charsets.jar",
            "jfr.jar",
        ] {
            let jar_path = library_path.join(jar);
            if jar == "rt.jar" || jar_path.is_file() {
                class_path.push(jar_path);
            }
        }
        let classes_path = jre_path.join("classes");
        if classes_path.is_dir() {
            class_path.push(classes_path);
        }
        let built = ClassPath::from(&class_path);
        let mut cache = RUNTIME_JAR_CLASS_PATH_CACHE.write();
        return Ok(cache
            .entry(installation_dir.to_path_buf())
            .or_insert(built)
            .clone());
    }

    let modules_path = installation_dir.join("lib").join("modules");
    let class_path = if modules_path.exists() {
        vec![modules_path]
    } else {
        let jmods_path = installation_dir.join("jmods");
        let mut class_paths = std::fs::read_dir(jmods_path)?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let path = entry.path();
                (path.extension()?.to_string_lossy() == "jmod").then_some(path)
            })
            .collect::<Vec<_>>();
        class_paths.sort_by(Ord::cmp);
        class_paths
    };
    Ok(ClassPath::from(&class_path))
}

/// Buffer size used when streaming archive decompression and extraction from disk.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
const ARCHIVE_IO_BUFFER_BYTES: usize = 64 * 1024;

/// Extract the downloaded runtime archive to the installation directory.
///
/// On native targets extraction runs on a blocking worker thread via `tokio::task::spawn_blocking`
/// while streaming directly from the temporary archive file on disk.
///
/// # Errors
///
/// An error will be returned if the archive cannot be extracted.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[cfg_attr(target_family = "wasm", expect(clippy::unused_async))]
async fn extract_archive(
    version: &str,
    file_name: &str,
    archive: DownloadedArchive,
    out_dir: &Path,
) -> Result<PathBuf> {
    #[cfg(target_family = "wasm")]
    {
        extract_archive_sync(version, file_name, archive, out_dir)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let version = version.to_string();
        let file_name = file_name.to_string();
        let out_dir = out_dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            extract_archive_sync(&version, &file_name, archive, &out_dir)
        })
        .await
        .map_err(|error| Error::ArchiveError(error.to_string()))?
    }
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn temp_parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Repacks a JDK `lib/modules` (`JImage`) file in place to `target_endian` if its current byte
/// order differs.
///
/// `OpenJDK`'s own Java-level `jdk.internal.jimage.BasicImageReader` reads `lib/modules` in host
/// native byte order, so big-endian hosts (such as `PowerPC64` / PS3 Linux and s390x) require a
/// big-endian `lib/modules` even though `ristretto_jimage` itself accepts either endianness.
///
/// Returns `Ok(true)` if the image was repacked, or `Ok(false)` if it already matched
/// `target_endian`.
///
/// # Errors
///
/// Returns an error if reading, repacking, or atomically replacing the `JImage` file fails.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub fn repack_jimage_endian(
    modules_path: &Path,
    target_endian: ristretto_jimage::Endian,
) -> Result<bool> {
    let image = ristretto_jimage::Image::from_file(modules_path)
        .map_err(|error| Error::ArchiveError(error.to_string()))?;
    if image.endian() == target_endian {
        return Ok(false);
    }

    let mut writer = ristretto_jimage::ImageWriter::new()
        .endian(target_endian)
        .compression(ristretto_jimage::Compression::None);
    for resource_result in &image {
        let resource = resource_result.map_err(|error| Error::ArchiveError(error.to_string()))?;
        let full_name = resource.full_name();
        if ristretto_jimage::is_tree_info_resource(&full_name) {
            continue;
        }
        writer
            .add_resource(&full_name, resource.data().to_vec())
            .map_err(|error| Error::ArchiveError(error.to_string()))?;
    }
    drop(image);

    let parent = temp_parent_dir(modules_path);
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    {
        use io::Write as _;
        let mut buf_writer = io::BufWriter::new(&mut tmp);
        writer
            .write_to(&mut buf_writer)
            .map_err(|error| Error::ArchiveError(error.to_string()))?;
        buf_writer.flush()?;
    }
    tmp.persist(modules_path).map_err(|error| error.error)?;
    Ok(true)
}

/// Synchronously extract a downloaded runtime archive from disk into a temporary sibling directory
/// and atomically rename the extracted root into `out_dir/<version>`.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn extract_archive_sync(
    version: &str,
    file_name: &str,
    mut archive: DownloadedArchive,
    out_dir: &Path,
) -> Result<PathBuf> {
    std::fs::create_dir_all(out_dir)?;

    let Some(extension) = Path::new(file_name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
    else {
        return Err(Error::ArchiveError(
            "No extension found in file name".to_string(),
        ));
    };

    let extract_dir = tempfile::tempdir_in(out_dir)?;
    debug!(
        "Extracting {file_name} to {}",
        extract_dir.path().to_string_lossy()
    );

    let reader = io::BufReader::with_capacity(ARCHIVE_IO_BUFFER_BYTES, archive.file_mut());
    if extension == "zip" {
        let mut zip = zip::ZipArchive::new(reader)?;
        zip.extract(extract_dir.path())?;
    } else {
        let decoder = GzDecoder::new(reader);
        let mut tar = Archive::new(decoder);
        unpack_tar(&mut tar, extract_dir.path())?;
    }

    // Release and unlink the temporary archive file before moving the extracted tree into place.
    drop(archive);

    let mut runtime_dir = None;
    for entry in std::fs::read_dir(extract_dir.path())? {
        let path = entry?.path();
        if path.is_dir() {
            runtime_dir = Some(path);
            break;
        }
    }
    let Some(runtime_dir) = runtime_dir else {
        return Err(Error::ArchiveError(
            "No directory found in archive".to_string(),
        ));
    };

    // On big-endian hosts (e.g. PowerPC64 / PS3 Linux, s390x), downloaded Corretto x64 archives
    // ship a little-endian `lib/modules` JImage. Repack it once during extraction to big-endian so
    // OpenJDK's Java-side `BasicImageReader` can read boot module resources natively.
    #[cfg(target_endian = "big")]
    {
        let modules_path = runtime_dir.join("lib").join("modules");
        if modules_path.is_file() {
            let _ = repack_jimage_endian(&modules_path, ristretto_jimage::Endian::Big)?;
        }
    }

    let installation_dir = out_dir.join(version);

    // Rename the runtime directory to the installation directory. Another process may have
    // already installed the runtime, so we need to check if the installation directory exists.
    // If it does, we can ignore the error.
    if let Err(error) = std::fs::rename(&runtime_dir, &installation_dir) {
        warn!(
            "Failed to rename {} to {}",
            runtime_dir.to_string_lossy(),
            installation_dir.to_string_lossy(),
        );
        if !installation_dir.exists() {
            return Err(Error::ArchiveError(error.to_string()));
        }
    }

    extract_dir.close()?;

    debug!(
        "Installed {version} to: {}",
        installation_dir.to_string_lossy()
    );

    Ok(installation_dir)
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn unpack_tar<R: io::Read>(tar: &mut Archive<R>, extract_dir: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        // Iterate entries manually so symlinks (which require admin / Developer
        // Mode privilege on Windows) can be skipped without aborting extraction.
        for entry in tar.entries()? {
            let mut entry = entry?;
            let header_kind = entry.header().entry_type();
            if header_kind.is_symlink() || header_kind.is_hard_link() {
                continue;
            }
            if let Err(error) = entry.unpack_in(extract_dir)
                && error.raw_os_error() != Some(1314)
            {
                return Err(error.into());
            }
        }
    }
    #[cfg(all(not(windows), not(target_family = "wasm")))]
    {
        tar.unpack(extract_dir)?;
    }
    #[cfg(target_family = "wasm")]
    {
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = extract_dir.join(entry.path()?);
            let kind = entry.header().entry_type();
            if kind.is_dir() {
                std::fs::create_dir_all(&path)?;
            } else if kind.is_file() {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut output = std::fs::File::create(&path)?;
                io::copy(&mut entry, &mut output)?;
            }
        }
    }
    Ok(())
}

#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
mod tests {
    use super::*;
    use ristretto_classfile::JavaStr;
    use tempfile::TempDir;

    /// Load a class using the default class loader.
    async fn load_class(class_name: &str) -> Result<Arc<Class>> {
        let (_path, _version, class_loader) = default_class_loader().await?;
        let class_name = JavaStr::try_from_str(class_name)?;
        let (class, _loaded_previously) = class_loader.load_with_status(class_name).await?;
        Ok(class)
    }

    #[tokio::test]
    async fn test_class_loader_v8() -> Result<()> {
        let version = JAVA_8_VERSION;
        let (_java_home, java_version, class_loader) = version_class_loader(version).await?;
        assert_eq!(version, java_version);
        assert_eq!("bootstrap", class_loader.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_class_loader_v21() -> Result<()> {
        let version = JAVA_21_VERSION;
        let (java_home, java_version, class_loader) = version_class_loader(version).await?;
        assert_eq!(version, java_version);
        assert_eq!("bootstrap", class_loader.name());
        assert_eq!(
            resolve_cached_java_home(version),
            Some((java_home, java_version))
        );
        Ok(())
    }

    #[test]
    fn test_read_java_home_version_prefers_version_txt_and_exact_release_key() -> Result<()> {
        let dir = TempDir::new()?;
        assert_eq!(read_java_home_version(dir.path()), None);

        // `JAVA_VERSION_DATE` alone must not be mistaken for `JAVA_VERSION`.
        std::fs::write(
            dir.path().join("release"),
            "JAVA_VERSION_DATE=\"2026-10-20\"\n",
        )?;
        assert_eq!(read_java_home_version(dir.path()), None);

        // `JAVA_VERSION_DATE` before `JAVA_VERSION` must still pick `JAVA_VERSION`.
        std::fs::write(
            dir.path().join("release"),
            "JAVA_VERSION_DATE=\"2026-10-20\"\nJAVA_VERSION=\"25.0.5\"\n",
        )?;
        assert_eq!(
            read_java_home_version(dir.path()).as_deref(),
            Some("25.0.5")
        );

        std::fs::write(dir.path().join("version.txt"), "25.0.5.1.2\n")?;
        assert_eq!(
            read_java_home_version(dir.path()).as_deref(),
            Some("25.0.5.1.2")
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_prepend_bootstrap_class_path() -> Result<()> {
        let class_path = ClassPath::from(&["runtime"]);
        let class_loader = ClassLoader::new_builtin(ClassLoaderType::Bootstrap, class_path);
        let additional_class_path = ClassPath::from(&["tools.jar"]);

        let class_loader =
            prepend_bootstrap_class_path(&class_loader, &additional_class_path).await?;

        assert_eq!(Some(ClassLoaderType::Bootstrap), class_loader.loader_type());
        let entries = class_loader
            .class_path()
            .iter()
            .map(|entry| entry.name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(["tools.jar", "runtime"], entries.as_slice());
        Ok(())
    }

    #[tokio::test]
    async fn test_load_primitive_classes() -> Result<()> {
        let class_names = [
            "boolean", "byte", "char", "double", "float", "int", "long", "short", "void",
        ];
        for class_name in class_names {
            let class = load_class(class_name).await?;
            assert_eq!(class.name(), class_name);
            assert!(class.is_primitive());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_load_primitive_array_classes() -> Result<()> {
        let class_names = ["[Z", "[B", "[C", "[D", "[F", "[I", "[J", "[S"];
        for class_name in class_names {
            let class = load_class(class_name).await?;
            assert_eq!(class.name(), class_name);
            assert!(class.is_array());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_load_object_class() -> Result<()> {
        let class_name = "java.lang.Object";
        let class = load_class(class_name).await?;
        assert_eq!(class.name(), "java/lang/Object");
        Ok(())
    }

    #[tokio::test]
    async fn test_load_object_array_class() -> Result<()> {
        let class_name = "[Ljava.lang.Object;";
        let class = load_class(class_name).await?;
        assert_eq!(class.name(), "[Ljava/lang/Object;");
        Ok(())
    }

    #[tokio::test]
    async fn test_load_object_multi_array_class() -> Result<()> {
        let class_name = "[[Ljava.lang.Object;";
        let class = load_class(class_name).await?;
        assert_eq!(class.name(), "[[Ljava/lang/Object;");
        Ok(())
    }

    #[tokio::test]
    async fn test_load_big_integer_class() -> Result<()> {
        let class_name = "java.math.BigInteger";
        let class = load_class(class_name).await?;
        assert_eq!(class.name(), "java/math/BigInteger");
        Ok(())
    }

    #[tokio::test]
    async fn test_load_big_integer_array_class() -> Result<()> {
        let class_name = "[Ljava.math.BigInteger;";
        let class = load_class(class_name).await?;
        assert_eq!(class.name(), "[Ljava/math/BigInteger;");
        Ok(())
    }

    #[tokio::test]
    async fn test_load_big_integer_multi_array_class() -> Result<()> {
        let class_name = "[[Ljava.math.BigInteger;";
        let class = load_class(class_name).await?;
        assert_eq!(class.name(), "[[Ljava/math/BigInteger;");
        Ok(())
    }

    #[test]
    fn test_java_home_for_os() {
        let installation_dir = PathBuf::from("runtime");
        assert_eq!(
            installation_dir.join("Contents").join("Home"),
            java_home_for_os("macos", installation_dir.clone())
        );
        assert_eq!(
            installation_dir,
            java_home_for_os("linux", PathBuf::from("runtime"))
        );
    }

    #[test]
    fn test_java_8_class_path_includes_resources() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let library_path = temp_dir.path().join("jre").join("lib");
        std::fs::create_dir_all(&library_path)?;
        let rt_jar_path = library_path.join("rt.jar");
        let resources_jar_path = library_path.join("resources.jar");
        std::fs::write(&rt_jar_path, [])?;
        std::fs::write(&resources_jar_path, [])?;

        let class_path = get_class_path("8u402", temp_dir.path())?;
        let entries = class_path
            .iter()
            .map(|entry| PathBuf::from(entry.name()))
            .collect::<Vec<_>>();
        assert_eq!(vec![resources_jar_path, rt_jar_path], entries);
        Ok(())
    }

    #[test]
    fn test_java_8_class_path_includes_all_boot_jars() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let jre_path = temp_dir.path().join("jre");
        let library_path = jre_path.join("lib");
        let classes_path = jre_path.join("classes");
        std::fs::create_dir_all(&library_path)?;
        std::fs::create_dir_all(&classes_path)?;
        let mut expected = Vec::new();
        for jar in [
            "resources.jar",
            "rt.jar",
            "sunrsasign.jar",
            "jsse.jar",
            "jce.jar",
            "charsets.jar",
            "jfr.jar",
        ] {
            let path = library_path.join(jar);
            std::fs::write(&path, [])?;
            expected.push(path);
        }
        expected.push(classes_path);

        let class_path = get_class_path("8u402", temp_dir.path())?;
        let entries = class_path
            .iter()
            .map(|entry| PathBuf::from(entry.name()))
            .collect::<Vec<_>>();
        assert_eq!(expected, entries);
        Ok(())
    }

    #[test]
    fn test_is_complete_installation() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let missing = temp_dir.path().join("missing");
        assert!(!is_complete_installation("17.0.1", "linux", &missing)?);

        let java8 = temp_dir.path().join("java8");
        std::fs::create_dir_all(java8.join("jre").join("lib"))?;
        std::fs::write(java8.join("jre").join("lib").join("rt.jar"), [])?;
        assert!(is_complete_installation("8u402", "linux", &java8)?);

        let modules = temp_dir.path().join("modules");
        std::fs::create_dir_all(modules.join("lib"))?;
        std::fs::write(modules.join("lib").join("modules"), [])?;
        assert!(is_complete_installation("17.0.1", "linux", &modules)?);

        let jmods = temp_dir.path().join("jmods");
        assert!(!is_complete_installation("17.0.1", "linux", &jmods)?);
        std::fs::create_dir_all(jmods.join("jmods"))?;
        std::fs::write(jmods.join("jmods").join("README.txt"), [])?;
        assert!(!is_complete_installation("17.0.1", "linux", &jmods)?);
        std::fs::write(jmods.join("jmods").join("java.base.jmod"), [])?;
        assert!(is_complete_installation("17.0.1", "linux", &jmods)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_remove_incomplete_installation() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let installation_dir = temp_dir.path().join("runtime");
        remove_incomplete_installation(&installation_dir).await?;

        std::fs::create_dir_all(&installation_dir)?;
        std::fs::write(installation_dir.join("partial"), [])?;
        remove_incomplete_installation(&installation_dir).await?;
        assert!(!installation_dir.exists());
        Ok(())
    }

    fn build_tar_gz_fixture() -> Result<Vec<u8>> {
        use flate2::Compression;
        use flate2::write::GzEncoder;

        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut tar = tar::Builder::new(encoder);

        let version_bytes = b"25.0.5.1.2\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(version_bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(
            &mut header,
            "amazon-corretto-25.0.5.1.2/version.txt",
            version_bytes.as_slice(),
        )?;

        let modules_bytes = b"jimage-placeholder";
        let mut header = tar::Header::new_gnu();
        header.set_size(modules_bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(
            &mut header,
            "amazon-corretto-25.0.5.1.2/lib/modules",
            modules_bytes.as_slice(),
        )?;

        let encoder = tar.into_inner()?;
        Ok(encoder.finish()?)
    }

    fn build_zip_fixture() -> Result<Vec<u8>> {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let cursor = io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(cursor);
        let options = SimpleFileOptions::default();

        zip.start_file("jdk25.0.5_1/version.txt", options)?;
        zip.write_all(b"25.0.5.1.2\n")?;
        zip.start_file("jdk25.0.5_1/lib/modules", options)?;
        zip.write_all(b"jimage-placeholder")?;

        let cursor = zip.finish()?;
        Ok(cursor.into_inner())
    }

    #[cfg(not(target_family = "wasm"))]
    async fn serve_single_payload(
        listener: &tokio::net::TcpListener,
        payload: &[u8],
    ) -> io::Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (stream, _) = listener.accept().await?;
        let mut stream = BufReader::new(stream);
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
                break;
            }
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        stream.get_mut().write_all(header.as_bytes()).await?;
        stream.get_mut().write_all(payload).await?;
        stream.get_mut().shutdown().await?;
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_stream_verify_and_extract_tar_gz() -> Result<()> {
        use crate::runtime::checksums;
        use sha2::{Digest, Sha256};

        let payload = build_tar_gz_fixture()?;
        let expected_sha256 = checksums::format_sha256(&Sha256::digest(&payload));

        let out_dir = TempDir::new()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!(
            "http://{}/amazon-corretto-25.0.5.1.2-linux-x64.tar.gz",
            listener.local_addr()?
        );

        let (archive_result, server_result) = tokio::join!(
            util::download_verified_archive(
                &url,
                "amazon-corretto-25.0.5.1.2-linux-x64.tar.gz",
                &expected_sha256,
                Some(out_dir.path()),
            ),
            serve_single_payload(&listener, &payload)
        );
        server_result?;
        let archive = archive_result?;

        let installation_dir = extract_archive(
            "25.0.5.1.2",
            "amazon-corretto-25.0.5.1.2-linux-x64.tar.gz",
            archive,
            out_dir.path(),
        )
        .await?;

        assert_eq!(installation_dir, out_dir.path().join("25.0.5.1.2"));
        assert_eq!(
            std::fs::read_to_string(installation_dir.join("version.txt"))?,
            "25.0.5.1.2\n"
        );
        assert!(is_complete_installation(
            "25.0.5.1.2",
            "linux",
            &installation_dir
        )?);
        // Only the final installation directory should remain; no leaked temp files or dirs.
        assert_eq!(std::fs::read_dir(out_dir.path())?.count(), 1);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_stream_verify_and_extract_zip() -> Result<()> {
        use crate::runtime::checksums;
        use sha2::{Digest, Sha256};

        let payload = build_zip_fixture()?;
        let expected_sha256 = checksums::format_sha256(&Sha256::digest(&payload));

        let out_dir = TempDir::new()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!(
            "http://{}/amazon-corretto-25.0.5.1.2-windows-x64-jdk.zip",
            listener.local_addr()?
        );

        let (archive_result, server_result) = tokio::join!(
            util::download_verified_archive(
                &url,
                "amazon-corretto-25.0.5.1.2-windows-x64-jdk.zip",
                &expected_sha256,
                Some(out_dir.path()),
            ),
            serve_single_payload(&listener, &payload)
        );
        server_result?;
        let archive = archive_result?;

        let installation_dir = extract_archive(
            "25.0.5.1.2",
            "amazon-corretto-25.0.5.1.2-windows-x64-jdk.zip",
            archive,
            out_dir.path(),
        )
        .await?;

        assert_eq!(installation_dir, out_dir.path().join("25.0.5.1.2"));
        assert_eq!(
            std::fs::read_to_string(installation_dir.join("version.txt"))?,
            "25.0.5.1.2\n"
        );
        assert!(is_complete_installation(
            "25.0.5.1.2",
            "windows",
            &installation_dir
        )?);
        assert_eq!(std::fs::read_dir(out_dir.path())?.count(), 1);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_corrupted_archive_fails_closed_before_installation() -> Result<()> {
        use crate::runtime::checksums;
        use sha2::{Digest, Sha256};

        let original_payload = build_tar_gz_fixture()?;
        let expected_sha256 = checksums::format_sha256(&Sha256::digest(&original_payload));

        let mut corrupted_payload = original_payload;
        corrupted_payload[0] ^= 0xff;
        let actual_sha256 = checksums::format_sha256(&Sha256::digest(&corrupted_payload));

        let out_dir = TempDir::new()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let file_name = "amazon-corretto-25.0.5.1.2-linux-x64.tar.gz";
        let url = format!("http://{}/{file_name}", listener.local_addr()?);

        let (archive_result, server_result) = tokio::join!(
            util::download_verified_archive(
                &url,
                file_name,
                &expected_sha256,
                Some(out_dir.path()),
            ),
            serve_single_payload(&listener, &corrupted_payload)
        );
        server_result?;

        assert!(matches!(
            &archive_result,
            Err(Error::ChecksumMismatch {
                file_name: name,
                expected,
                actual,
            }) if name == file_name && expected == &expected_sha256 && actual == &actual_sha256
        ));
        assert!(!out_dir.path().join("25.0.5.1.2").exists());
        assert_eq!(std::fs::read_dir(out_dir.path())?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_extract_archive_from_temp_file_tar_gz_and_zip() -> Result<()> {
        use std::io::Write;

        for (file_name, payload) in [
            ("jdk.tar.gz", build_tar_gz_fixture()?),
            ("jdk.zip", build_zip_fixture()?),
        ] {
            let out_dir = TempDir::new()?;
            let mut temp_file = tempfile::NamedTempFile::new_in(out_dir.path())?;
            temp_file.write_all(&payload)?;
            temp_file.flush()?;
            let (file, temp_path) = temp_file.into_parts();
            let archive = DownloadedArchive::from_parts(file, temp_path)?;

            let installation_dir =
                extract_archive("25.0.5.1.2", file_name, archive, out_dir.path()).await?;
            assert_eq!(
                std::fs::read_to_string(installation_dir.join("version.txt"))?,
                "25.0.5.1.2\n"
            );
            assert_eq!(std::fs::read_dir(out_dir.path())?.count(), 1);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_extract_archive_cleans_up_temp_dir_on_invalid_archive() -> Result<()> {
        use std::io::Write;

        let out_dir = TempDir::new()?;
        let mut temp_file = tempfile::NamedTempFile::new_in(out_dir.path())?;
        temp_file.write_all(b"not a valid archive")?;
        temp_file.flush()?;
        let (file, temp_path) = temp_file.into_parts();
        let archive = DownloadedArchive::from_parts(file, temp_path)?;

        let result = extract_archive("25.0.5.1.2", "corrupt.tar.gz", archive, out_dir.path()).await;
        assert!(result.is_err());
        assert!(!out_dir.path().join("25.0.5.1.2").exists());
        assert_eq!(std::fs::read_dir(out_dir.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn test_get_class_path_java8_cache_and_jmods_fallback() -> Result<()> {
        // Java 8 path: covers both initial build + cache insert and cached fast-path hit.
        let jdk8_dir = TempDir::new()?;
        let lib_dir = jdk8_dir.path().join("jre").join("lib");
        let classes_dir = jdk8_dir.path().join("jre").join("classes");
        std::fs::create_dir_all(&lib_dir)?;
        std::fs::create_dir_all(&classes_dir)?;
        std::fs::write(lib_dir.join("rt.jar"), b"")?;

        let first = get_class_path("8.0.412.08.1", jdk8_dir.path())?;
        let second = get_class_path("8.0.412.08.1", jdk8_dir.path())?;
        assert_eq!(first, second);

        // Java 9+ fallback when `lib/modules` is absent: sorted `jmods/*.jmod` entries.
        let jdk21_dir = TempDir::new()?;
        let jmods_dir = jdk21_dir.path().join("jmods");
        std::fs::create_dir_all(&jmods_dir)?;
        std::fs::write(jmods_dir.join("java.xml.jmod"), b"")?;
        std::fs::write(jmods_dir.join("java.base.jmod"), b"")?;
        std::fs::write(jmods_dir.join("README.txt"), b"ignored")?;

        let jmods_cp = get_class_path("21.0.5.11.1", jdk21_dir.path())?;
        let rendered = jmods_cp.to_string();
        let base_pos = rendered.find("java.base.jmod");
        let xml_pos = rendered.find("java.xml.jmod");
        assert!(base_pos.is_some() && xml_pos.is_some());
        assert!(base_pos < xml_pos);
        assert!(!rendered.contains("README.txt"));
        Ok(())
    }

    #[test]
    fn test_repack_jimage_endian_converts_le_to_be_and_is_idempotent() -> Result<()> {
        let dir = TempDir::new()?;
        let path = dir.path().join("modules");
        let mut writer = ristretto_jimage::ImageWriter::new()
            .endian(ristretto_jimage::Endian::Little)
            .compression(ristretto_jimage::Compression::ZIP_DEFAULT);
        writer
            .add_resource("/java.base/demo/Hello.txt", b"hello-ppc64".to_vec())
            .map_err(|error| Error::ArchiveError(error.to_string()))?;
        let mut file = std::fs::File::create(&path)?;
        writer
            .write_to(&mut file)
            .map_err(|error| Error::ArchiveError(error.to_string()))?;
        drop(file);

        assert!(repack_jimage_endian(&path, ristretto_jimage::Endian::Big)?);
        let repacked = ristretto_jimage::Image::from_file(&path)
            .map_err(|error| Error::ArchiveError(error.to_string()))?;
        assert_eq!(repacked.endian(), ristretto_jimage::Endian::Big);
        let res = repacked
            .get_resource("/java.base/demo/Hello.txt")
            .map_err(|error| Error::ArchiveError(error.to_string()))?;
        assert_eq!(res.data(), b"hello-ppc64");
        drop(repacked);

        // Already big-endian: idempotent no-op.
        assert!(!repack_jimage_endian(&path, ristretto_jimage::Endian::Big)?);
        assert_eq!(temp_parent_dir(Path::new("modules")), Path::new("."));
        assert_eq!(temp_parent_dir(Path::new("lib/modules")), Path::new("lib"));
        Ok(())
    }

    #[tokio::test]
    async fn test_bootstrap_offline_error_and_extraction_edges() -> Result<()> {
        use std::io::Write;

        // home_class_loader errors when release file lacks JAVA_VERSION.
        let bad_home = TempDir::new()?;
        std::fs::write(bad_home.path().join("release"), "IMPLEMENTOR=\"Test\"\n")?;
        assert!(home_class_loader(bad_home.path()).await.is_err());

        // is_complete_installation when jmods exists as a file (not directory).
        let file_jmods = TempDir::new()?;
        std::fs::write(file_jmods.path().join("jmods"), b"not-a-dir")?;
        assert!(!is_complete_installation(
            "21.0.1",
            "linux",
            file_jmods.path()
        )?);

        // extract_archive error when file name has no extension.
        let out_dir = TempDir::new()?;
        let mut tmp_no_ext = tempfile::NamedTempFile::new_in(out_dir.path())?;
        tmp_no_ext.write_all(b"dummy")?;
        let (f, p) = tmp_no_ext.into_parts();
        let archive = DownloadedArchive::from_parts(f, p)?;
        assert!(matches!(
            extract_archive("25.0.5", "jdk_no_ext", archive, out_dir.path()).await,
            Err(Error::ArchiveError(msg)) if msg.contains("No extension")
        ));

        // extract_archive error when archive contains no top-level directory.
        let cursor = io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(cursor);
        zip.start_file("lonely.txt", zip::write::SimpleFileOptions::default())?;
        zip.write_all(b"hi")?;
        let flat_zip = zip.finish()?.into_inner();
        let mut tmp_flat = tempfile::NamedTempFile::new_in(out_dir.path())?;
        tmp_flat.write_all(&flat_zip)?;
        let (f, p) = tmp_flat.into_parts();
        let flat_archive = DownloadedArchive::from_parts(f, p)?;
        assert!(matches!(
            extract_archive("25.0.5", "flat.zip", flat_archive, out_dir.path()).await,
            Err(Error::ArchiveError(msg)) if msg.contains("No directory")
        ));

        // extract_archive tolerates rename failure when target installation_dir already exists.
        let existing_install = out_dir.path().join("25.0.5.1.2");
        std::fs::create_dir_all(&existing_install)?;
        std::fs::write(existing_install.join("existing.txt"), b"keep")?;
        let mut tmp_dup = tempfile::NamedTempFile::new_in(out_dir.path())?;
        tmp_dup.write_all(&build_zip_fixture()?)?;
        let (f, p) = tmp_dup.into_parts();
        let dup_archive = DownloadedArchive::from_parts(f, p)?;
        let installed =
            extract_archive("25.0.5.1.2", "jdk.zip", dup_archive, out_dir.path()).await?;
        assert_eq!(installed, existing_install);
        assert!(installed.join("existing.txt").exists());

        // resolve_cached_java_home miss (unknown version).
        assert!(resolve_cached_java_home("999.0.0").is_none());
        Ok(())
    }
}
