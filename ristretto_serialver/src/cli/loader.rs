//! Filesystem, JAR, wildcard classpath, and JDK runtime (`lib/modules` `JImage` / `rt.jar`) class
//! provider for the `serialver` CLI.

use crate::error::Result;
use crate::resolver::ClassProvider;
use ristretto_classfile::{CLASS_FILE_MAJOR_VERSION_OFFSET, JAVA_1_0_2, JAVA_9, JAVA_25};
use ristretto_jimage::Image;
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

const DEFAULT_RUNTIME_MAJOR: u16 = JAVA_25.java();

#[derive(Clone, Debug)]
enum ClasspathEntry {
    Directory(PathBuf),
    Jar { path: PathBuf, multi_release: bool },
}

/// [`ClassProvider`] resolving classes from the JDK runtime (`lib/modules` `JImage` or `rt.jar`)
/// and user classpath entries (directories, JAR/ZIP archives, and `*` JAR wildcards).
#[derive(Debug)]
pub struct ClasspathProvider {
    entries: Vec<ClasspathEntry>,
    jimage: Option<Image>,
    jimage_modules: Vec<String>,
    rt_jar: Option<PathBuf>,
    runtime_major: u16,
}

impl ClasspathProvider {
    /// Creates a provider using an optional explicit `-classpath` string (falling back to the
    /// `CLASSPATH` environment variable and finally `"."`) and auto-discovered JDK runtime home.
    #[must_use]
    pub fn from_classpath(classpath: Option<&str>) -> Self {
        let system_home = discover_jdk_home();
        Self::with_system_home(classpath, system_home.as_deref())
    }

    /// Creates a provider with an explicit classpath string and explicit optional JDK runtime home.
    #[must_use]
    pub fn with_system_home(classpath: Option<&str>, system_home: Option<&Path>) -> Self {
        let jimage = system_home
            .map(|home| home.join("lib").join("modules"))
            .filter(|path| path.is_file())
            .and_then(|path| Image::from_file(&path).ok());

        let jimage_modules = jimage.as_ref().map_or_else(Vec::new, ordered_module_names);

        let rt_jar = if jimage.is_some() {
            None
        } else {
            system_home.and_then(find_rt_jar)
        };

        let runtime_major = system_home
            .and_then(|home| detect_jdk_major_version(home, jimage.as_ref()))
            .unwrap_or(DEFAULT_RUNTIME_MAJOR);

        let effective_cp = effective_classpath_string(classpath);
        let entries = parse_classpath_entries(&effective_cp);

        Self {
            entries,
            jimage,
            jimage_modules,
            rt_jar,
            runtime_major,
        }
    }

    fn load_from_system(&self, rel_class_path: &str) -> Result<Option<Vec<u8>>> {
        if let Some(image) = &self.jimage {
            for module in &self.jimage_modules {
                let resource_path = format!("/{module}/{rel_class_path}");
                if let Ok(resource) = image.get_resource(&resource_path) {
                    return Ok(Some(resource.data().to_vec()));
                }
            }
        }

        if let Some(rt_jar) = &self.rt_jar
            && let Some(bytes) = read_zip_entry(rt_jar, rel_class_path)?
        {
            return Ok(Some(bytes));
        }

        Ok(None)
    }

    fn load_from_user_classpath(&self, rel_class_path: &str) -> Result<Option<Vec<u8>>> {
        for entry in &self.entries {
            match entry {
                ClasspathEntry::Directory(dir) => {
                    let candidate = dir.join(rel_class_path);
                    if candidate.is_file() {
                        return Ok(Some(fs::read(&candidate)?));
                    }
                }
                ClasspathEntry::Jar {
                    path,
                    multi_release,
                } => {
                    if let Some(bytes) =
                        read_jar_entry(path, rel_class_path, *multi_release, self.runtime_major)?
                    {
                        return Ok(Some(bytes));
                    }
                }
            }
        }
        Ok(None)
    }
}

impl ClassProvider for ClasspathProvider {
    fn load_class_bytes(&self, internal_name: &str) -> Result<Option<Vec<u8>>> {
        let rel_class_path = format!("{internal_name}.class");
        // Follow JVM parent-first delegation (`URLClassLoader` delegates to bootstrap/platform
        // runtime classes before searching user classpath URLs).
        if let Some(bytes) = self.load_from_system(&rel_class_path)? {
            return Ok(Some(bytes));
        }
        self.load_from_user_classpath(&rel_class_path)
    }
}

fn effective_classpath_string(explicit: Option<&str>) -> String {
    if let Some(cp) = explicit {
        return cp.to_string();
    }
    if let Ok(env_cp) = env::var("CLASSPATH") {
        return env_cp;
    }
    ".".to_string()
}

fn parse_classpath_entries(classpath: &str) -> Vec<ClasspathEntry> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let mut entries = Vec::new();
    for raw in classpath.split(sep) {
        if raw.is_empty() {
            entries.push(ClasspathEntry::Directory(PathBuf::from(".")));
            continue;
        }
        if let Some(wildcard_dir) = wildcard_jar_dir(raw) {
            for jar_path in list_jars_in_dir(&wildcard_dir) {
                let multi_release = is_multi_release_jar(&jar_path);
                entries.push(ClasspathEntry::Jar {
                    path: jar_path,
                    multi_release,
                });
            }
            continue;
        }
        let path = PathBuf::from(raw);
        if path.is_dir() {
            entries.push(ClasspathEntry::Directory(path));
        } else if path.is_file() {
            let multi_release = is_multi_release_jar(&path);
            entries.push(ClasspathEntry::Jar {
                path,
                multi_release,
            });
        }
    }
    entries
}

fn wildcard_jar_dir(entry: &str) -> Option<PathBuf> {
    if entry == "*" {
        return Some(PathBuf::from("."));
    }
    if let Some(prefix) = entry.strip_suffix("/*") {
        return Some(if prefix.is_empty() {
            PathBuf::from("/")
        } else {
            PathBuf::from(prefix)
        });
    }
    if cfg!(windows)
        && let Some(prefix) = entry.strip_suffix("\\*")
    {
        return Some(if prefix.is_empty() {
            PathBuf::from("\\")
        } else {
            PathBuf::from(prefix)
        });
    }
    None
}

fn list_jars_in_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut jars: Vec<PathBuf> = read_dir
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        })
        .collect();
    jars.sort();
    jars
}

fn read_jar_entry(
    jar_path: &Path,
    rel_class_path: &str,
    multi_release: bool,
    runtime_major: u16,
) -> Result<Option<Vec<u8>>> {
    let Ok(file) = File::open(jar_path) else {
        return Ok(None);
    };
    let Ok(mut archive) = ZipArchive::new(file) else {
        return Ok(None);
    };

    if multi_release && runtime_major >= JAVA_9.java() {
        for version in (JAVA_9.java()..=runtime_major).rev() {
            let versioned = format!("META-INF/versions/{version}/{rel_class_path}");
            if let Ok(mut entry) = archive.by_name(&versioned) {
                let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                entry.read_to_end(&mut bytes)?;
                return Ok(Some(bytes));
            }
        }
    }

    if let Ok(mut entry) = archive.by_name(rel_class_path) {
        let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
        entry.read_to_end(&mut bytes)?;
        return Ok(Some(bytes));
    }

    Ok(None)
}

fn read_zip_entry(archive_path: &Path, entry_name: &str) -> Result<Option<Vec<u8>>> {
    let Ok(file) = File::open(archive_path) else {
        return Ok(None);
    };
    let Ok(mut archive) = ZipArchive::new(file) else {
        return Ok(None);
    };
    let Ok(mut entry) = archive.by_name(entry_name) else {
        return Ok(None);
    };
    let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
    entry.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn is_multi_release_jar(jar_path: &Path) -> bool {
    let Ok(file) = File::open(jar_path) else {
        return false;
    };
    let Ok(mut archive) = ZipArchive::new(file) else {
        return false;
    };
    let Ok(mut manifest) = archive.by_name("META-INF/MANIFEST.MF") else {
        return false;
    };
    let mut text = String::new();
    if manifest.read_to_string(&mut text).is_err() {
        return false;
    }
    parse_manifest_multi_release(&text)
}

fn parse_manifest_multi_release(manifest: &str) -> bool {
    let manifest = manifest.strip_prefix('\u{feff}').unwrap_or(manifest);
    let mut unfolded: Vec<String> = Vec::new();
    for raw_line in manifest.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            break;
        }
        if let Some(continuation) = line.strip_prefix(' ') {
            if let Some(prev) = unfolded.last_mut() {
                prev.push_str(continuation);
            }
        } else {
            unfolded.push(line.to_string());
        }
    }

    for line in unfolded {
        if let Some((key, value)) = line.split_once(':')
            && key.trim().eq_ignore_ascii_case("Multi-Release")
        {
            return value.trim().eq_ignore_ascii_case("true");
        }
    }
    false
}

fn ordered_module_names(image: &Image) -> Vec<String> {
    let mut names = Vec::new();
    names.push("java.base".to_string());
    if let Ok(modules) = image.module_names() {
        for module in modules {
            if module != "java.base" {
                names.push(module);
            }
        }
    }
    names
}

fn find_rt_jar(home: &Path) -> Option<PathBuf> {
    for rel in ["jre/lib/rt.jar", "lib/rt.jar"] {
        let candidate = home.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn discover_jdk_home() -> Option<PathBuf> {
    if let Some(java_home) = env::var_os("JAVA_HOME")
        && let Some(home) = resolve_jdk_home_candidate(&PathBuf::from(java_home))
    {
        return Some(home);
    }

    if let Some(jdk25_home) = env::var_os("RISTRETTO_JDK_25_HOME")
        && let Some(home) = resolve_jdk_home_candidate(&PathBuf::from(jdk25_home))
    {
        return Some(home);
    }

    find_ristretto_cached_jdk()
}

fn is_jdk_home(path: &Path) -> bool {
    path.join("lib").join("modules").is_file()
        || path.join("jre").join("lib").join("rt.jar").is_file()
        || path.join("lib").join("rt.jar").is_file()
}

fn resolve_jdk_home_candidate(dir: &Path) -> Option<PathBuf> {
    if is_jdk_home(dir) {
        return Some(dir.to_path_buf());
    }
    let macos_home = dir.join("Contents").join("Home");
    if is_jdk_home(&macos_home) {
        return Some(macos_home);
    }
    None
}

fn host_platform_dir() -> &'static str {
    match (env::consts::OS, env::consts::ARCH) {
        ("macos", "x86_64") => "macos-x64",
        ("macos", _) => "macos-aarch64",
        ("windows", "x86") => "windows-x86",
        ("windows", _) => "windows-x64",
        (_, "aarch64") if cfg!(target_env = "musl") => "alpine-linux-aarch64",
        (_, _) if cfg!(target_env = "musl") => "alpine-linux-x64",
        (_, "aarch64") => "linux-aarch64",
        _ => "linux-x64",
    }
}

fn find_ristretto_cached_jdk() -> Option<PathBuf> {
    let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
    let base = PathBuf::from(home).join(".ristretto");
    if !base.is_dir() {
        return None;
    }

    let host_dir = base.join(host_platform_dir());
    if host_dir.is_dir()
        && let Some((_, _, jdk_home)) = find_best_jdk_in_platform_dir(&host_dir)
    {
        return Some(jdk_home);
    }

    let mut best: Option<(Vec<u64>, String, PathBuf)> = None;
    let entries = fs::read_dir(&base).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(candidate) = find_best_jdk_in_platform_dir(&path) {
            let replace = best.as_ref().is_none_or(|(best_ver, best_name, _)| {
                (candidate.0.as_slice(), candidate.1.as_str())
                    > (best_ver.as_slice(), best_name.as_str())
            });
            if replace {
                best = Some(candidate);
            }
        }
    }

    best.map(|(_, _, path)| path)
}

fn find_best_jdk_in_platform_dir(platform_dir: &Path) -> Option<(Vec<u64>, String, PathBuf)> {
    let entries = fs::read_dir(platform_dir).ok()?;
    let mut best: Option<(Vec<u64>, String, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(jdk_home) = resolve_jdk_home_candidate(&path) else {
            continue;
        };
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let version_key = parse_version_components(&dir_name);
        let replace = best.as_ref().is_none_or(|(best_ver, best_name, _)| {
            (version_key.as_slice(), dir_name.as_str()) > (best_ver.as_slice(), best_name.as_str())
        });
        if replace {
            best = Some((version_key, dir_name, jdk_home));
        }
    }
    best
}

fn parse_version_components(name: &str) -> Vec<u64> {
    if !name.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return Vec::new();
    }
    name.split(['.', '+', '-', '_'])
        .map_while(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            if digits.is_empty() {
                None
            } else {
                digits.parse::<u64>().ok()
            }
        })
        .collect()
}

fn detect_jdk_major_version(home: &Path, jimage: Option<&Image>) -> Option<u16> {
    if let Ok(release) = fs::read_to_string(home.join("release"))
        && let Some(major) = parse_release_file_major_version(&release)
    {
        return Some(major);
    }
    if let Some(image) = jimage
        && let Ok(resource) = image.get_resource("/java.base/java/lang/Object.class")
    {
        let data = resource.data();
        if data.get(..4) == Some(&[0xCA, 0xFE, 0xBA, 0xBE])
            && let (Some(&hi), Some(&lo)) = (data.get(6), data.get(7))
        {
            let class_major = u16::from_be_bytes([hi, lo]);
            if class_major >= JAVA_1_0_2.major() {
                return Some(class_major - CLASS_FILE_MAJOR_VERSION_OFFSET);
            }
        }
    }
    None
}

fn parse_release_file_major_version(contents: &str) -> Option<u16> {
    for line in contents.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() == "JAVA_VERSION" {
            let trimmed = value.trim().trim_matches('"').trim_matches('\'').trim();
            let version_part = trimmed.strip_prefix("1.").unwrap_or(trimmed);
            let digits: String = version_part
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Ok(ver) = digits.parse::<u16>()
                && ver > 0
            {
                return Some(ver);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) -> std::io::Result<()> {
        let file = File::create(path)?;
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for &(name, data) in entries {
            zip.start_file(name, opts)?;
            zip.write_all(data)?;
        }
        zip.finish()?;
        Ok(())
    }

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            let base = env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string());
            tempfile::tempdir_in(base)
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[test]
    fn wildcard_jar_dir_and_classpath_parsing() {
        assert_eq!(wildcard_jar_dir("*"), Some(PathBuf::from(".")));
        assert_eq!(wildcard_jar_dir("/*"), Some(PathBuf::from("/")));
        assert_eq!(
            wildcard_jar_dir("/opt/jars/*"),
            Some(PathBuf::from("/opt/jars"))
        );
        assert_eq!(wildcard_jar_dir("/opt/jars"), None);

        let dir = create_tempdir().unwrap();
        let nonexistent = dir.path().join("does_not_exist");
        assert_eq!(list_jars_in_dir(&nonexistent), Vec::<PathBuf>::new());

        let jar_a = dir.path().join("a.jar");
        let jar_b = dir.path().join("b.JAR");
        let txt = dir.path().join("readme.txt");
        let dir_jar = dir.path().join("sub.jar");
        fs::write(&jar_a, b"not a zip").unwrap();
        fs::write(&jar_b, b"not a zip").unwrap();
        fs::write(&txt, b"hello").unwrap();
        fs::create_dir_all(&dir_jar).unwrap();

        let listed = list_jars_in_dir(dir.path());
        assert_eq!(listed, vec![jar_a.clone(), jar_b]);

        let sep = if cfg!(windows) { ";" } else { ":" };
        let cp = format!(
            "{sep}{}{sep}{}{sep}{}",
            nonexistent.display(),
            dir.path().display(),
            jar_a.display()
        );
        let entries = parse_classpath_entries(&cp);
        assert_eq!(entries.len(), 3);
        assert!(
            matches!(entries.first(), Some(ClasspathEntry::Directory(p)) if p == Path::new("."))
        );
        assert!(matches!(entries.get(1), Some(ClasspathEntry::Directory(p)) if p == dir.path()));
        assert!(
            matches!(entries.get(2), Some(ClasspathEntry::Jar { path, multi_release: false }) if path == &jar_a)
        );
    }

    #[test]
    fn jar_and_zip_reading_error_and_fallback_paths() {
        let dir = create_tempdir().unwrap();
        let missing = dir.path().join("missing.jar");
        let bad_zip = dir.path().join("bad.jar");
        fs::write(&bad_zip, b"not a zip archive").unwrap();

        assert!(
            read_jar_entry(&missing, "A.class", false, 25)
                .unwrap()
                .is_none()
        );
        assert!(
            read_jar_entry(&bad_zip, "A.class", false, 25)
                .unwrap()
                .is_none()
        );
        assert!(read_zip_entry(&missing, "A.class").unwrap().is_none());
        assert!(read_zip_entry(&bad_zip, "A.class").unwrap().is_none());
        assert!(!is_multi_release_jar(&missing));
        assert!(!is_multi_release_jar(&bad_zip));

        // Zip with invalid UTF-8 manifest
        let bad_manifest_jar = dir.path().join("bad_manifest.jar");
        write_zip(
            &bad_manifest_jar,
            &[("META-INF/MANIFEST.MF", &[0xFF, 0xFE])],
        )
        .unwrap();
        assert!(!is_multi_release_jar(&bad_manifest_jar));
        assert!(
            read_zip_entry(&bad_manifest_jar, "Missing.class")
                .unwrap()
                .is_none()
        );

        // Multi-release JAR where entry is only in base, and where entry is missing entirely
        let mr_jar = dir.path().join("mr_fallback.jar");
        write_zip(
            &mr_jar,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nMulti-Re\r\n lease: true\r\n",
                ),
                ("demo/BaseOnly.class", b"base-bytes"),
            ],
        )
        .unwrap();
        assert!(is_multi_release_jar(&mr_jar));
        assert_eq!(
            read_jar_entry(&mr_jar, "demo/BaseOnly.class", true, 25).unwrap(),
            Some(b"base-bytes".to_vec())
        );
        assert!(
            read_jar_entry(&mr_jar, "demo/Absent.class", true, 25)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn manifest_multi_release_parsing_handles_bom_continuations_and_sections() {
        assert!(parse_manifest_multi_release(
            "\u{feff}Manifest-Version: 1.0\r\nMulti-Re\r\n lease: TRUE\r\n\r\nName: x\r\n"
        ));
        assert!(!parse_manifest_multi_release(
            " leading continuation\nManifest-Version: 1.0\n\nMulti-Release: true\n"
        ));
        assert!(!parse_manifest_multi_release(
            "Manifest-Version: 1.0\nMulti-Release: false\n"
        ));
        assert!(!parse_manifest_multi_release("Manifest-Version: 1.0\n"));
    }

    #[test]
    fn jdk_home_resolution_version_parsing_and_release_detection() {
        let dir = create_tempdir().unwrap();

        // Empty dir -> not a JDK home
        assert!(find_rt_jar(dir.path()).is_none());
        assert!(resolve_jdk_home_candidate(dir.path()).is_none());

        // lib/rt.jar layout
        let jdk_lib = dir.path().join("jdk_lib");
        fs::create_dir_all(jdk_lib.join("lib")).unwrap();
        fs::write(jdk_lib.join("lib/rt.jar"), b"").unwrap();
        assert_eq!(find_rt_jar(&jdk_lib), Some(jdk_lib.join("lib/rt.jar")));
        assert_eq!(resolve_jdk_home_candidate(&jdk_lib), Some(jdk_lib.clone()));

        // jre/lib/rt.jar layout
        let jdk_jre = dir.path().join("jdk_jre");
        fs::create_dir_all(jdk_jre.join("jre/lib")).unwrap();
        fs::write(jdk_jre.join("jre/lib/rt.jar"), b"").unwrap();
        assert_eq!(find_rt_jar(&jdk_jre), Some(jdk_jre.join("jre/lib/rt.jar")));
        assert!(is_jdk_home(&jdk_jre));

        // macOS Contents/Home layout
        let mac_bundle = dir.path().join("jdk.jdk");
        let mac_home = mac_bundle.join("Contents/Home");
        fs::create_dir_all(mac_home.join("lib")).unwrap();
        fs::write(mac_home.join("lib/rt.jar"), b"").unwrap();
        assert_eq!(resolve_jdk_home_candidate(&mac_bundle), Some(mac_home));

        // Platform dir scanning with non-dirs, non-JDK dirs, and versioned/unversioned JDK dirs
        let plat = dir.path().join("platform");
        fs::create_dir_all(&plat).unwrap();
        fs::write(plat.join("stray.txt"), b"").unwrap();
        fs::create_dir_all(plat.join("not_a_jdk")).unwrap();
        for name in ["alpha", "17", "25.0.2+10", "25.0.1"] {
            let home = plat.join(name);
            fs::create_dir_all(home.join("lib")).unwrap();
            fs::write(home.join("lib/rt.jar"), b"").unwrap();
        }
        let best = find_best_jdk_in_platform_dir(&plat).unwrap();
        assert_eq!(best.0, vec![25, 0, 2, 10]);
        assert_eq!(best.1, "25.0.2+10");
        assert_eq!(best.2, plat.join("25.0.2+10"));
        assert!(find_best_jdk_in_platform_dir(&dir.path().join("missing_plat")).is_none());

        // Version component parsing
        assert_eq!(parse_version_components("25.0.2+10"), vec![25, 0, 2, 10]);
        assert_eq!(parse_version_components("21_0-ea"), vec![21, 0]);
        assert_eq!(parse_version_components("17.0.abc"), vec![17, 0]);
        assert_eq!(parse_version_components("jdk-25"), Vec::<u64>::new());
        assert_eq!(parse_version_components(""), Vec::<u64>::new());

        // Release file major version parsing
        assert_eq!(
            parse_release_file_major_version(
                "# comment\nIMPLEMENTOR=\"OpenJDK\"\nJAVA_VERSION=\"1.8.0_402\"\n"
            ),
            Some(8)
        );
        assert_eq!(
            parse_release_file_major_version("JAVA_VERSION='25.0.1'\n"),
            Some(25)
        );
        assert_eq!(
            parse_release_file_major_version("JAVA_VERSION=\"0\"\n"),
            None
        );
        assert_eq!(
            parse_release_file_major_version("JAVA_VERSION=\"abc\"\n"),
            None
        );
        assert_eq!(parse_release_file_major_version("NO_EQUALS_LINE\n"), None);

        // host_platform_dir returns a non-empty identifier
        assert_ne!(host_platform_dir(), "");

        // detect_jdk_major_version falls back to jimage Object.class major version when release is absent
        assert_eq!(detect_jdk_major_version(dir.path(), None), None);
        if let Some(jdk_home) = discover_jdk_home() {
            let modules = jdk_home.join("lib").join("modules");
            if modules.is_file()
                && let Ok(image) = Image::from_file(&modules)
            {
                let major = detect_jdk_major_version(dir.path(), Some(&image));
                assert!(major.is_some_and(|v| v >= JAVA_9.java()));
            }
        }
    }
}
