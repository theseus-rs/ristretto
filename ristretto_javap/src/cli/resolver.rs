//! Classfile locator supporting direct paths, `file:` / `jar:file:` / `jrt:` URLs,
//! classpaths, multi-release JARs, module paths, `.jmod` archives, and JDK `lib/modules` jimages.

use crate::error::{Error, Result};
use crate::options::ClassMetadata;
use ristretto_jimage::Image;
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use zip::ZipArchive;

/// Target multi-release JAR selection configured via `--multi-release`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MultiRelease {
    /// Only read unversioned base entries (default when `--multi-release` is not set or `base`).
    #[default]
    Base,
    /// Check `META-INF/versions/<N>/` from `version` down to 9, then fall back to base.
    Version(u16),
}

/// Configuration for resolving class names and paths in the `javap` CLI.
#[derive(Clone, Debug, Default)]
pub(crate) struct ResolverConfig {
    pub(crate) class_path: Option<Vec<PathBuf>>,
    pub(crate) boot_class_path: Option<Vec<PathBuf>>,
    pub(crate) module_path: Vec<PathBuf>,
    pub(crate) module: Option<String>,
    pub(crate) system: Option<String>,
    pub(crate) multi_release: MultiRelease,
}

/// Resolved class bytes paired with container/filesystem metadata.
#[derive(Clone, Debug)]
pub(crate) struct ResolvedClass {
    pub(crate) bytes: Vec<u8>,
    pub(crate) metadata: ClassMetadata,
}

/// Class resolver caching the opened system jimage across multiple targets.
#[derive(Debug)]
pub(crate) struct ClassResolver {
    config: ResolverConfig,
    system_home: Option<PathBuf>,
    jimage: Option<Image>,
}

impl ClassResolver {
    pub(crate) fn new(config: ResolverConfig) -> Result<Self> {
        let system_home = resolve_system_home(config.system.as_deref())?;
        let jimage = system_home
            .as_ref()
            .map(|home| home.join("lib").join("modules"))
            .filter(|path| path.is_file())
            .and_then(|path| Image::from_file(&path).ok());
        Ok(Self {
            config,
            system_home,
            jimage,
        })
    }

    /// Resolve a CLI class target (path, URL, or class name) into bytes + metadata.
    pub(crate) fn resolve(&self, target: &str) -> Result<ResolvedClass> {
        // 1. Explicit URL forms: jar:file:..., file:..., jrt:/...
        if let Some(rest) = target.strip_prefix("jar:") {
            return self.resolve_jar_url(target, rest);
        }
        if let Some(rest) = target.strip_prefix("file:") {
            return resolve_file_url(rest);
        }
        if let Some(rest) = target.strip_prefix("jrt:/") {
            return self.resolve_jrt_url(target, rest);
        }

        // 2. Direct filesystem path (when target points to an existing file, or ends with .class).
        let direct_path = Path::new(target);
        if direct_path.is_file() {
            return load_file(direct_path);
        }
        #[expect(
            clippy::case_sensitive_file_extension_comparisons,
            reason = "Java class files always use lowercase .class; uppercase .Class is a valid class name such as java.lang.Class"
        )]
        if target.ends_with(".class") {
            // Try as relative path or class name stripped of .class on search paths.
            if let Some(stripped) = target.strip_suffix(".class")
                && let Ok(found) = self.resolve_by_name(stripped)
            {
                return Ok(found);
            }
            return Err(Error::ClassNotFound(target.to_string()));
        }

        // 3. Class name lookup (supports `pkg.Class`, `pkg/Class`, `pkg.Outer.Inner`, `module-info`).
        self.resolve_by_name(target)
    }

    fn resolve_jar_url(&self, full_url: &str, after_jar: &str) -> Result<ResolvedClass> {
        let Some((jar_part, entry_part)) = after_jar.split_once("!/") else {
            return Err(Error::ClassNotFound(full_url.to_string()));
        };
        let jar_path_str = jar_part
            .strip_prefix("file://")
            .or_else(|| jar_part.strip_prefix("file:"))
            .unwrap_or(jar_part);
        let jar_path = url_path_to_pathbuf(&percent_decode(jar_path_str));
        let entry_name = entry_part.trim_start_matches('/');
        if let Some(found) = read_zip_entry(&jar_path, entry_name, Some(full_url.to_string()))? {
            return Ok(found);
        }
        let _ = self;
        Err(Error::ClassNotFound(full_url.to_string()))
    }

    fn resolve_jrt_url(&self, full_url: &str, after_jrt: &str) -> Result<ResolvedClass> {
        let Some(image) = &self.jimage else {
            return Err(Error::ClassNotFound(full_url.to_string()));
        };
        let resource_path = format!("/{after_jrt}");
        if let Ok(resource) = image.get_resource(&resource_path) {
            return Ok(build_jimage_resolved(
                full_url.to_string(),
                resource.data().to_vec(),
                self.system_home.as_deref(),
            ));
        }
        Err(Error::ClassNotFound(full_url.to_string()))
    }

    fn resolve_by_name(&self, name: &str) -> Result<ResolvedClass> {
        // Generate candidate internal names (e.g. `a.b.Outer.Inner` -> `a/b/Outer/Inner`,
        // `a/b/Outer$Inner`, `a/b$Outer$Inner`, ...).
        let candidates = candidate_internal_names(name);

        // If `--module` / `-m` is specified, search exclusively in that module.
        if let Some(module_name) = &self.config.module {
            for candidate in &candidates {
                if let Some(found) = self.resolve_in_module(module_name, candidate)? {
                    return Ok(found);
                }
            }
            return Err(Error::ClassNotFound(name.to_string()));
        }

        // Order: bootclasspath -> classpath (or CLASSPATH / `.`) -> module-path -> system runtime.
        if let Some(boot_cp) = &self.config.boot_class_path {
            for candidate in &candidates {
                if let Some(found) = self.search_entries(boot_cp, candidate)? {
                    return Ok(found);
                }
            }
        }

        let user_cp = self.effective_class_path();
        for candidate in &candidates {
            if let Some(found) = self.search_entries(&user_cp, candidate)? {
                return Ok(found);
            }
        }

        for candidate in &candidates {
            if let Some(found) = self.search_module_path(&self.config.module_path, candidate)? {
                return Ok(found);
            }
        }

        for candidate in &candidates {
            if let Some(found) = self.search_system(candidate)? {
                return Ok(found);
            }
        }

        Err(Error::ClassNotFound(name.to_string()))
    }

    fn effective_class_path(&self) -> Vec<PathBuf> {
        if let Some(cp) = &self.config.class_path {
            return cp.clone();
        }
        if let Ok(env_cp) = env::var("CLASSPATH") {
            let sep = if cfg!(windows) { ';' } else { ':' };
            let paths: Vec<PathBuf> = env_cp
                .split(sep)
                .filter(|entry| !entry.is_empty())
                .map(PathBuf::from)
                .collect();
            if !paths.is_empty() {
                return paths;
            }
        }
        vec![PathBuf::from(".")]
    }

    fn resolve_in_module(
        &self,
        module_name: &str,
        internal_name: &str,
    ) -> Result<Option<ResolvedClass>> {
        let rel = format!("{internal_name}.class");
        // 1. Search --module-path
        for root in &self.config.module_path {
            if let Some(found) = self.find_in_module_path_entry(root, Some(module_name), &rel)? {
                return Ok(Some(found));
            }
        }
        // 2. Search system jimage (`lib/modules`)
        if let Some(image) = &self.jimage {
            let jrt_resource = format!("/{module_name}/{rel}");
            if let Ok(resource) = image.get_resource(&jrt_resource) {
                return Ok(Some(build_jimage_resolved(
                    format!("jrt:{jrt_resource}"),
                    resource.data().to_vec(),
                    self.system_home.as_deref(),
                )));
            }
        }
        // 3. Search system jmods (`jmods/<module>.jmod`)
        if let Some(home) = &self.system_home {
            let jmod = home.join("jmods").join(format!("{module_name}.jmod"));
            if jmod.is_file()
                && let Some(found) = read_jmod_entry(&jmod, &rel)?
            {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn search_entries(
        &self,
        entries: &[PathBuf],
        internal_name: &str,
    ) -> Result<Option<ResolvedClass>> {
        let rel = format!("{internal_name}.class");
        for entry in entries {
            if entry.is_dir() {
                let candidate = entry.join(&rel);
                if candidate.is_file() {
                    return Ok(Some(load_file(&candidate)?));
                }
            } else if entry.is_file()
                && let Some(found) = self.read_jar_with_mr(entry, &rel)?
            {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn search_module_path(
        &self,
        entries: &[PathBuf],
        internal_name: &str,
    ) -> Result<Option<ResolvedClass>> {
        let rel = format!("{internal_name}.class");
        for entry in entries {
            if let Some(found) = self.find_in_module_path_entry(entry, None, &rel)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn find_in_module_path_entry(
        &self,
        entry: &Path,
        expected_module: Option<&str>,
        rel_class_path: &str,
    ) -> Result<Option<ResolvedClass>> {
        if entry.is_file() {
            let ext = entry.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext.eq_ignore_ascii_case("jmod") {
                if let Some(mod_name) = expected_module {
                    let stem = entry.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                    if stem != mod_name {
                        return Ok(None);
                    }
                }
                return read_jmod_entry(entry, rel_class_path);
            }
            if let Some(mod_name) = expected_module
                && !jar_matches_module(entry, mod_name)
            {
                return Ok(None);
            }
            return self.read_jar_with_mr(entry, rel_class_path);
        }

        if entry.is_dir() {
            // Exploded module directory or directory containing jars/jmods/exploded subdirs.
            if let Some(mod_name) = expected_module {
                let direct_dir = entry.join(mod_name);
                if direct_dir.is_dir() {
                    let candidate = direct_dir.join(rel_class_path);
                    if candidate.is_file() {
                        return Ok(Some(load_file(&candidate)?));
                    }
                }
                let direct_jmod = entry.join(format!("{mod_name}.jmod"));
                if direct_jmod.is_file()
                    && let Some(found) = read_jmod_entry(&direct_jmod, rel_class_path)?
                {
                    return Ok(Some(found));
                }
                // Check if `entry` itself is an exploded module matching `mod_name`.
                if dir_matches_module(entry, mod_name) {
                    let candidate = entry.join(rel_class_path);
                    if candidate.is_file() {
                        return Ok(Some(load_file(&candidate)?));
                    }
                }
            } else {
                let candidate = entry.join(rel_class_path);
                if candidate.is_file() {
                    return Ok(Some(load_file(&candidate)?));
                }
            }

            if let Ok(read_dir) = fs::read_dir(entry) {
                let mut children: Vec<PathBuf> = read_dir
                    .filter_map(std::result::Result::ok)
                    .map(|e| e.path())
                    .collect();
                children.sort();
                for child in children {
                    if child.is_file() {
                        let ext = child.extension().and_then(|s| s.to_str()).unwrap_or("");
                        if (ext.eq_ignore_ascii_case("jar") || ext.eq_ignore_ascii_case("jmod"))
                            && let Some(found) = self.find_in_module_path_entry(
                                &child,
                                expected_module,
                                rel_class_path,
                            )?
                        {
                            return Ok(Some(found));
                        }
                    } else if child.is_dir() && expected_module.is_none() {
                        let candidate = child.join(rel_class_path);
                        if candidate.is_file() {
                            return Ok(Some(load_file(&candidate)?));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    fn search_system(&self, internal_name: &str) -> Result<Option<ResolvedClass>> {
        let rel = format!("{internal_name}.class");
        if let Some(image) = &self.jimage {
            // Search standard jimage modules (fast path: try java.base first, then scan modules).
            let base_path = format!("/java.base/{rel}");
            if let Ok(resource) = image.get_resource(&base_path) {
                return Ok(Some(build_jimage_resolved(
                    format!("jrt:{base_path}"),
                    resource.data().to_vec(),
                    self.system_home.as_deref(),
                )));
            }
            if let Ok(packages_suffix) = find_jimage_resource(image, &rel) {
                return Ok(Some(build_jimage_resolved(
                    format!("jrt:{packages_suffix}"),
                    image
                        .get_resource(&packages_suffix)
                        .map_err(|e| Error::Container(e.to_string()))?
                        .data()
                        .to_vec(),
                    self.system_home.as_deref(),
                )));
            }
        }

        // Java 8 fallback: `jre/lib/rt.jar` or `lib/rt.jar`.
        if let Some(home) = &self.system_home {
            for rt_rel in ["jre/lib/rt.jar", "lib/rt.jar"] {
                let rt_jar = home.join(rt_rel);
                if rt_jar.is_file()
                    && let Some(found) = read_zip_entry(&rt_jar, &rel, None)?
                {
                    return Ok(Some(found));
                }
            }
        }

        Ok(None)
    }

    fn read_jar_with_mr(
        &self,
        jar_path: &Path,
        rel_class_path: &str,
    ) -> Result<Option<ResolvedClass>> {
        if let MultiRelease::Version(target_version) = self.config.multi_release
            && is_multi_release_jar(jar_path)
        {
            for version in (9..=target_version).rev() {
                let versioned = format!("META-INF/versions/{version}/{rel_class_path}");
                if let Some(found) = read_zip_entry(jar_path, &versioned, None)? {
                    return Ok(Some(found));
                }
            }
        }
        read_zip_entry(jar_path, rel_class_path, None)
    }
}

fn find_jimage_resource(image: &Image, rel_class_path: &str) -> Result<String> {
    let suffix = format!("/{rel_class_path}");
    for resource in image {
        let Ok(res) = resource else {
            continue;
        };
        let full = res.full_name();
        if full.ends_with(&suffix) && full.starts_with('/') {
            // Confirm only module segment precedes `/<rel_class_path>`.
            let prefix = &full[1..full.len() - suffix.len()];
            if !prefix.is_empty() && !prefix.contains('/') {
                return Ok(full.clone());
            }
        }
    }
    Err(Error::ClassNotFound(rel_class_path.to_string()))
}

fn build_jimage_resolved(
    source_uri: String,
    bytes: Vec<u8>,
    system_home: Option<&Path>,
) -> ResolvedClass {
    let mut metadata = ClassMetadata::from_bytes(&bytes).with_source(source_uri);
    if let Some(modified) = system_home
        .and_then(|home| fs::metadata(home.join("lib").join("modules")).ok())
        .and_then(|meta| meta.modified().ok())
    {
        metadata = metadata.with_last_modified(modified);
    }
    ResolvedClass { bytes, metadata }
}

fn load_file(path: &Path) -> Result<ResolvedClass> {
    let bytes = fs::read(path)?;
    let abs_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut metadata =
        ClassMetadata::from_bytes(&bytes).with_source(abs_path.display().to_string());
    if let Ok(meta) = fs::metadata(path)
        && let Ok(modified) = meta.modified()
    {
        metadata = metadata.with_last_modified(modified);
    }
    Ok(ResolvedClass { bytes, metadata })
}

fn resolve_file_url(after_file: &str) -> Result<ResolvedClass> {
    let stripped = after_file.strip_prefix("//").unwrap_or(after_file);
    let path = url_path_to_pathbuf(&percent_decode(stripped));
    if path.is_file() {
        load_file(&path)
    } else {
        Err(Error::ClassNotFound(format!("file:{after_file}")))
    }
}

fn url_path_to_pathbuf(decoded: &str) -> PathBuf {
    // Handle `file:///C:/...` URLs on Windows by stripping the leading slash before a drive letter.
    if cfg!(windows) {
        let bytes = decoded.as_bytes();
        if bytes.first() == Some(&b'/')
            && bytes.get(1).is_some_and(u8::is_ascii_alphabetic)
            && bytes.get(2) == Some(&b':')
            && let Some(trimmed) = decoded.get(1..)
        {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from(decoded)
}

fn read_zip_entry(
    archive_path: &Path,
    entry_name: &str,
    explicit_source: Option<String>,
) -> Result<Option<ResolvedClass>> {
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
    let abs = fs::canonicalize(archive_path).unwrap_or_else(|_| archive_path.to_path_buf());
    let source =
        explicit_source.unwrap_or_else(|| format!("jar:file://{}!/{entry_name}", abs.display()));
    let mut metadata = ClassMetadata::from_bytes(&bytes).with_source(source);
    if let Some(modified) = zip_entry_modified(&entry).or_else(|| {
        fs::metadata(archive_path)
            .ok()
            .and_then(|meta| meta.modified().ok())
    }) {
        metadata = metadata.with_last_modified(modified);
    }
    Ok(Some(ResolvedClass { bytes, metadata }))
}

fn read_jmod_entry(jmod_path: &Path, rel_class_path: &str) -> Result<Option<ResolvedClass>> {
    let entry_name = format!("classes/{rel_class_path}");
    let abs = fs::canonicalize(jmod_path).unwrap_or_else(|_| jmod_path.to_path_buf());
    let source = format!("jar:file://{}!/{entry_name}", abs.display());
    read_zip_entry(jmod_path, &entry_name, Some(source))
}

fn zip_entry_modified(entry: &zip::read::ZipFile<'_, File>) -> Option<SystemTime> {
    let dt = entry.last_modified()?;
    let civil = jiff::civil::DateTime::new(
        i16::try_from(dt.year()).ok()?,
        i8::try_from(dt.month()).ok()?,
        i8::try_from(dt.day()).ok()?,
        i8::try_from(dt.hour()).ok()?,
        i8::try_from(dt.minute()).ok()?,
        i8::try_from(dt.second()).ok()?,
        0,
    )
    .ok()?;
    let zoned = civil.to_zoned_datetime(jiff::tz::TimeZone::system()).ok()?;
    let secs = zoned.timestamp().as_second();
    if secs >= 0 {
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs.unsigned_abs()))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(std::time::Duration::from_secs(secs.unsigned_abs()))
    }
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
    text.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("Multi-Release") && v.trim().eq_ignore_ascii_case("true")
        })
    })
}

fn jar_matches_module(jar_path: &Path, expected_module: &str) -> bool {
    if let Ok(Some(info)) = read_zip_entry(jar_path, "module-info.class", None)
        && let Some(name) = extract_module_name(&info.bytes)
    {
        return name == expected_module;
    }
    // Automatic module name fallback from JAR file stem.
    jar_path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem == expected_module)
}

fn dir_matches_module(dir: &Path, expected_module: &str) -> bool {
    let info_path = dir.join("module-info.class");
    if let Ok(bytes) = fs::read(&info_path)
        && let Some(name) = extract_module_name(&bytes)
    {
        return name == expected_module;
    }
    false
}

fn extract_module_name(bytes: &[u8]) -> Option<String> {
    let cf = ristretto_classfile::ClassFile::from_slice(bytes).ok()?;
    for attr in &cf.attributes {
        if let ristretto_classfile::attributes::Attribute::Module { module, .. } = attr {
            return cf
                .constant_pool
                .try_get_module(module.module_name_index)
                .ok()
                .map(|s| s.to_str_lossy().into_owned());
        }
    }
    None
}

fn candidate_internal_names(name: &str) -> Vec<String> {
    let normalized = name.strip_suffix(".class").unwrap_or(name);
    if normalized.contains('/') {
        return vec![normalized.to_string()];
    }
    let parts: Vec<&str> = normalized.split('.').collect();
    let mut out = Vec::with_capacity(parts.len());
    // Try all-slashes first (`a/b/C`), then replace trailing separators with `$` (`a/b$C`, ...).
    for split_at in (1..=parts.len()).rev() {
        let mut candidate = String::with_capacity(normalized.len());
        for (idx, part) in parts.iter().enumerate() {
            if idx > 0 {
                candidate.push(if idx < split_at { '/' } else { '$' });
            }
            candidate.push_str(part);
        }
        out.push(candidate);
    }
    out
}

fn resolve_system_home(explicit: Option<&str>) -> Result<Option<PathBuf>> {
    if let Some(spec) = explicit {
        if spec == "none" {
            return Ok(None);
        }
        let path = PathBuf::from(spec);
        if !path.is_dir() {
            return Err(Error::InvalidOption(format!(
                "invalid value for --system: {spec}"
            )));
        }
        return Ok(Some(path));
    }

    if let Some(java_home) = env::var_os("JAVA_HOME") {
        let path = PathBuf::from(java_home);
        if is_jdk_home(&path) {
            return Ok(Some(path));
        }
    }

    if let Some(ristretto_jdk) = find_ristretto_cached_jdk() {
        return Ok(Some(ristretto_jdk));
    }

    Ok(None)
}

fn is_jdk_home(path: &Path) -> bool {
    path.join("lib").join("modules").is_file()
        || path.join("jre").join("lib").join("rt.jar").is_file()
        || path.join("lib").join("rt.jar").is_file()
}

fn find_ristretto_cached_jdk() -> Option<PathBuf> {
    let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
    let base = PathBuf::from(home).join(".ristretto");
    if !base.is_dir() {
        return None;
    }
    let platform_dirs = fs::read_dir(&base).ok()?;
    let mut candidates = Vec::new();
    for entry in platform_dirs.flatten() {
        let platform_path = entry.path();
        if !platform_path.is_dir() {
            continue;
        }
        for preferred in ["25", "21", "17", "11", "8"] {
            let jdk = platform_path.join(preferred);
            if is_jdk_home(&jdk) {
                return Some(jdk);
            }
        }
        if let Ok(sub) = fs::read_dir(&platform_path) {
            for child in sub.flatten() {
                let p = child.path();
                if is_jdk_home(&p) {
                    candidates.push(p);
                }
            }
        }
    }
    candidates.sort();
    candidates.pop()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes.get(idx) == Some(&b'%')
            && idx + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                bytes.get(idx + 1).and_then(|b| hex_digit(*b)),
                bytes.get(idx + 2).and_then(|b| hex_digit(*b)),
            )
        {
            out.push((h << 4) | l);
            idx += 3;
            continue;
        }
        if let Some(&b) = bytes.get(idx) {
            out.push(b);
        }
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
