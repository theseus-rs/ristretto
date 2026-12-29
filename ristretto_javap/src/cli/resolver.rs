//! Classfile locator supporting direct paths, `file:` / `jar:file:` / `jrt:` URLs,
//! classpaths, multi-release JARs, module paths, `.jmod` archives, and JDK `lib/modules` jimages.

use crate::error::{Error, Result};
use crate::options::ClassMetadata;
use ristretto_classfile::{CLASS_FILE_MAJOR_VERSION_OFFSET, JAVA_1_0_2, JAVA_9, JAVA_25};
use ristretto_jimage::Image;
use std::cmp::Reverse;
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use zip::ZipArchive;

/// Fallback Java release version when `--multi-release runtime` cannot determine a JDK version.
const DEFAULT_RUNTIME_RELEASE: u16 = JAVA_25.java();

/// Target multi-release JAR selection configured via `--multi-release`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MultiRelease {
    /// Only read unversioned base entries (default when `--multi-release` is not set or `base`).
    #[default]
    Base,
    /// Resolve against the discovered/configured `--system` JDK major version (falling back to 25).
    Runtime,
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
    pub(crate) fn new(mut config: ResolverConfig) -> Result<Self> {
        let system_home = resolve_system_home(config.system.as_deref())?;
        let jimage = system_home
            .as_ref()
            .map(|home| home.join("lib").join("modules"))
            .filter(|path| path.is_file())
            .and_then(|path| Image::from_file(&path).ok());
        if config.multi_release == MultiRelease::Runtime {
            let major = system_home
                .as_deref()
                .and_then(|home| detect_jdk_major_version(home, jimage.as_ref()))
                .unwrap_or(DEFAULT_RUNTIME_RELEASE);
            config.multi_release = if major >= JAVA_9.java() {
                MultiRelease::Version(major)
            } else {
                MultiRelease::Base
            };
        }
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
            for version in (JAVA_9.java()..=target_version).rev() {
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
        if let Some(prefix) = full
            .strip_prefix('/')
            .and_then(|rest| rest.strip_suffix(&suffix))
            && !prefix.is_empty()
            && !prefix.contains('/')
        {
            // Confirm only module segment precedes `/<rel_class_path>`.
            return Ok(full.clone());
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
    // javap displays URI.getPath(), including the leading slash on Windows drive paths.
    #[cfg(windows)]
    let source = url::Url::from_file_path(&abs_path).map_or_else(
        |()| abs_path.display().to_string(),
        |url| percent_decode(url.path()),
    );
    #[cfg(not(windows))]
    let source = abs_path.display().to_string();
    let mut metadata = ClassMetadata::from_bytes(&bytes).with_source(source);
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
        let meta = fs::metadata(archive_path).ok()?;
        meta.modified().ok()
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

fn read_manifest_main_attribute(jar_path: &Path, attr_name: &str) -> Option<String> {
    let file = File::open(jar_path).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;
    let mut manifest = archive.by_name("META-INF/MANIFEST.MF").ok()?;
    let mut text = String::new();
    manifest.read_to_string(&mut text).ok()?;
    parse_manifest_main_attribute(&text, attr_name)
}

fn parse_manifest_main_attribute(manifest: &str, attr_name: &str) -> Option<String> {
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
            && key.trim().eq_ignore_ascii_case(attr_name)
        {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn is_multi_release_jar(jar_path: &Path) -> bool {
    read_manifest_main_attribute(jar_path, "Multi-Release")
        .is_some_and(|val| val.eq_ignore_ascii_case("true"))
}

fn jar_matches_module(jar_path: &Path, expected_module: &str) -> bool {
    if let Ok(Some(info)) = read_zip_entry(jar_path, "module-info.class", None)
        && let Some(name) = extract_module_name(&info.bytes)
    {
        return name == expected_module;
    }
    if let Some(auto_name) = read_manifest_main_attribute(jar_path, "Automatic-Module-Name") {
        return auto_name == expected_module;
    }
    derive_automatic_module_name(jar_path).is_some_and(|name| name == expected_module)
}

fn derive_automatic_module_name(jar_path: &Path) -> Option<String> {
    let file_name = jar_path.file_name()?.to_str()?;
    derive_automatic_module_name_from_filename(file_name)
}

fn derive_automatic_module_name_from_filename(file_name: &str) -> Option<String> {
    let stem = if file_name.len() >= 4
        && file_name
            .get(file_name.len() - 4..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".jar"))
    {
        file_name.get(..file_name.len() - 4)?
    } else {
        file_name
    };

    let without_version = stem
        .as_bytes()
        .windows(2)
        .position(|window| matches!(window, [b'-', b'0'..=b'9']))
        .and_then(|pos| stem.get(..pos))
        .unwrap_or(stem);

    let mut name = String::with_capacity(without_version.len());
    let mut pending_dot = false;
    for ch in without_version.chars() {
        if ch.is_ascii_alphanumeric() {
            if pending_dot && !name.is_empty() {
                name.push('.');
            }
            pending_dot = false;
            name.push(ch);
        } else {
            pending_dot = true;
        }
    }

    if name.is_empty() { None } else { Some(name) }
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

fn detect_jdk_major_version(home: &Path, jimage: Option<&Image>) -> Option<u16> {
    if let Ok(release) = fs::read_to_string(home.join("release"))
        && let Some(major) = parse_release_file_major_version(&release)
    {
        return Some(major);
    }
    if let Ok(version_txt) = fs::read_to_string(home.join("version.txt"))
        && let Some(major) = parse_java_major_version(&version_txt)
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
    let mut runtime_fallback = None;
    for line in contents.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key == "JAVA_VERSION"
            && let Some(ver) = parse_java_major_version(value)
        {
            return Some(ver);
        }
        if key == "JAVA_RUNTIME_VERSION" && runtime_fallback.is_none() {
            runtime_fallback = parse_java_major_version(value);
        }
    }
    runtime_fallback
}

fn parse_java_major_version(raw: &str) -> Option<u16> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'').trim();
    let version_part = trimmed.strip_prefix("1.").unwrap_or(trimmed);
    let digits: String = version_part
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<u16>().ok().filter(|&v| v > 0)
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

fn parse_version_components(name: &str) -> Vec<u64> {
    if !name.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return Vec::new();
    }
    name.split('.')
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
            (&version_key, &dir_name) > (best_ver, best_name)
        });
        if replace {
            best = Some((version_key, dir_name, jdk_home));
        }
    }
    best
}

fn find_ristretto_cached_jdk() -> Option<PathBuf> {
    let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
    let base = PathBuf::from(home).join(".ristretto");
    find_cached_jdk_in(&base, host_platform_dir())
}

fn find_cached_jdk_in(base: &Path, host_platform: &str) -> Option<PathBuf> {
    if !base.is_dir() {
        return None;
    }
    let host_dir = base.join(host_platform);
    if host_dir.is_dir()
        && let Some((_, _, jdk_home)) = find_best_jdk_in_platform_dir(&host_dir)
    {
        return Some(jdk_home);
    }

    let platform_dirs = fs::read_dir(base).ok()?;
    let mut best: Option<(Vec<u64>, Reverse<String>, String, PathBuf)> = None;
    for entry in platform_dirs.flatten() {
        let platform_path = entry.path();
        if !platform_path.is_dir() {
            continue;
        }
        let platform_name = entry.file_name().to_string_lossy().into_owned();
        if platform_name == host_platform {
            continue;
        }
        let Some((version_key, dir_name, jdk_home)) = find_best_jdk_in_platform_dir(&platform_path)
        else {
            continue;
        };
        let candidate_key = (version_key, Reverse(platform_name), dir_name);
        let replace = best.as_ref().is_none_or(|(bv, bp, bd, _)| {
            (&candidate_key.0, &candidate_key.1, &candidate_key.2) > (bv, bp, bd)
        });
        if replace {
            best = Some((candidate_key.0, candidate_key.1, candidate_key.2, jdk_home));
        }
    }
    best.map(|(_, _, _, path)| path)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            tempfile::tempdir_in("/tmp")
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    fn write_jar(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, data) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    fn create_fake_jdk_modules(dir: &Path) {
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::write(dir.join("lib").join("modules"), b"fake").unwrap();
    }

    #[test]
    fn parse_java_major_version_variants() {
        assert_eq!(parse_java_major_version("25"), Some(25));
        assert_eq!(parse_java_major_version("\"25.0.3\""), Some(25));
        assert_eq!(parse_java_major_version("21-ea"), Some(21));
        assert_eq!(parse_java_major_version("17+35"), Some(17));
        assert_eq!(parse_java_major_version("11.0.9.1"), Some(11));
        assert_eq!(parse_java_major_version("\"1.8.0_492\""), Some(8));
        assert_eq!(parse_java_major_version("8.492.09.2"), Some(8));
        assert_eq!(parse_java_major_version(""), None);
        assert_eq!(parse_java_major_version("0"), None);
        assert_eq!(parse_java_major_version("invalid"), None);
    }

    #[test]
    fn parse_release_file_major_version_variants() {
        let jdk21 = "IMPLEMENTOR=\"Amazon.com Inc.\"\nJAVA_VERSION=\"21.0.9\"\n";
        assert_eq!(parse_release_file_major_version(jdk21), Some(21));

        let runtime_only = "JAVA_RUNTIME_VERSION=\"17.0.9+8-LTS\"\n";
        assert_eq!(parse_release_file_major_version(runtime_only), Some(17));

        let jdk8 = "JAVA_VERSION=\"1.8.0_402\"\n";
        assert_eq!(parse_release_file_major_version(jdk8), Some(8));

        assert_eq!(
            parse_release_file_major_version("IMPLEMENTOR=\"Test\"\n"),
            None
        );
    }

    #[test]
    fn detect_jdk_major_version_reads_release_and_version_txt() {
        let dir = create_tempdir().unwrap();

        let jdk17 = dir.path().join("jdk17");
        fs::create_dir_all(&jdk17).unwrap();
        fs::write(jdk17.join("release"), "JAVA_VERSION=\"17.0.9\"\n").unwrap();
        assert_eq!(detect_jdk_major_version(&jdk17, None), Some(17));

        let jdk8 = dir.path().join("jdk8");
        fs::create_dir_all(&jdk8).unwrap();
        fs::write(jdk8.join("version.txt"), "8.492.09.2\n").unwrap();
        assert_eq!(detect_jdk_major_version(&jdk8, None), Some(8));

        let empty = dir.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(detect_jdk_major_version(&empty, None), None);
    }

    #[test]
    fn parse_manifest_main_attribute_handles_continuations_and_sections() {
        let manifest = concat!(
            "Manifest-Version: 1.0\r\n",
            "Automatic-Module-Name: com.example.very.long.\r\n",
            " module.name.\r\n",
            " continued\r\n",
            "Multi-Release: true\r\n",
            "\r\n",
            "Name: some/Entry.class\r\n",
            "Entry-Only: ignored\r\n",
        );
        assert_eq!(
            parse_manifest_main_attribute(manifest, "Automatic-Module-Name").as_deref(),
            Some("com.example.very.long.module.name.continued")
        );
        assert_eq!(
            parse_manifest_main_attribute(manifest, "automatic-module-name").as_deref(),
            Some("com.example.very.long.module.name.continued")
        );
        assert_eq!(
            parse_manifest_main_attribute(manifest, "Multi-Release").as_deref(),
            Some("true")
        );
        assert_eq!(parse_manifest_main_attribute(manifest, "Entry-Only"), None);

        // Continuation immediately after the colon
        let after_colon = "Manifest-Version: 1.0\nAutomatic-Module-Name:\n org.example.split\n";
        assert_eq!(
            parse_manifest_main_attribute(after_colon, "Automatic-Module-Name").as_deref(),
            Some("org.example.split")
        );

        // Empty value returns None
        let empty_val = "Manifest-Version: 1.0\nAutomatic-Module-Name:   \n";
        assert_eq!(
            parse_manifest_main_attribute(empty_val, "Automatic-Module-Name"),
            None
        );
    }

    #[test]
    fn derive_automatic_module_name_from_filename_jpms_rules() {
        assert_eq!(
            derive_automatic_module_name_from_filename("foo-1.0.jar").as_deref(),
            Some("foo")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename("foo-bar-1.2.3-SNAPSHOT.jar").as_deref(),
            Some("foo.bar")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename("commons-lang3-3.14.0.jar").as_deref(),
            Some("commons.lang3")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename("guava-33.0.0-jre.JAR").as_deref(),
            Some("guava")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename("--my__lib..name---2.0.jar").as_deref(),
            Some("my.lib.name")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename(".leading.trailing..jar").as_deref(),
            Some("leading.trailing")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename("automod.jar").as_deref(),
            Some("automod")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename("javax.inject-1.jar").as_deref(),
            Some("javax.inject")
        );
        assert_eq!(derive_automatic_module_name_from_filename("-1.0.jar"), None);
        assert_eq!(derive_automatic_module_name_from_filename("---.jar"), None);
        assert_eq!(derive_automatic_module_name_from_filename(".jar"), None);
    }

    #[test]
    fn jar_matches_module_supports_manifest_and_derived_names() {
        let dir = create_tempdir().unwrap();

        // JAR with multi-line `Automatic-Module-Name` overrides filename derivation
        let manifest_jar = dir.path().join("legacy-artifact-2.1.0.jar");
        write_jar(
            &manifest_jar,
            &[(
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nAutomatic-Module-Name: com.example.\r\n custom.mod\r\n",
            )],
        );
        assert!(jar_matches_module(&manifest_jar, "com.example.custom.mod"));
        assert!(!jar_matches_module(&manifest_jar, "legacy.artifact"));

        // Plain versioned JAR derives JPMS automatic module name from filename
        let derived_jar = dir.path().join("my-cool_lib-1.2.3-SNAPSHOT.jar");
        write_jar(&derived_jar, &[("Dummy.class", b"")]);
        assert!(jar_matches_module(&derived_jar, "my.cool.lib"));
        assert!(!jar_matches_module(
            &derived_jar,
            "my-cool_lib-1.2.3-SNAPSHOT"
        ));
    }

    #[test]
    fn find_cached_jdk_prefers_host_platform_and_highest_version() {
        let dir = create_tempdir().unwrap();
        let base = dir.path();

        // Non-JDK directory should be ignored
        fs::create_dir_all(base.join("languages")).unwrap();

        // Populate multiple platform directories with different versions
        create_fake_jdk_modules(&base.join("windows-x64").join("25"));
        create_fake_jdk_modules(&base.join("linux-x64").join("8.512.09.1"));
        create_fake_jdk_modules(&base.join("linux-x64").join("17"));
        create_fake_jdk_modules(&base.join("linux-x64").join("21"));
        create_fake_jdk_modules(&base.join("linux-x64").join("25.0.4.7.1"));
        create_fake_jdk_modules(&base.join("linux-x64").join("25.0.4.10.1"));
        create_fake_jdk_modules(
            &base
                .join("macos-aarch64")
                .join("21.0.5")
                .join("Contents")
                .join("Home"),
        );

        // Prefers host platform (`linux-x64`) and picks highest numeric version (`25.0.4.10.1` > `25.0.4.7.1` > `8.512.09.1`)
        assert_eq!(
            find_cached_jdk_in(base, "linux-x64"),
            Some(base.join("linux-x64").join("25.0.4.10.1"))
        );

        // Prefers host platform (`macos-aarch64`) even though `linux-x64` has JDK 25, and resolves `Contents/Home`
        assert_eq!(
            find_cached_jdk_in(base, "macos-aarch64"),
            Some(
                base.join("macos-aarch64")
                    .join("21.0.5")
                    .join("Contents")
                    .join("Home")
            )
        );

        // When host platform is absent, falls back deterministically to highest version across platforms
        assert_eq!(
            find_cached_jdk_in(base, "linux-aarch64"),
            Some(base.join("linux-x64").join("25.0.4.10.1"))
        );

        // Deterministic tie-breaking by platform directory name when versions match
        let tie_dir = create_tempdir().unwrap();
        create_fake_jdk_modules(&tie_dir.path().join("zeta-x64").join("21"));
        create_fake_jdk_modules(&tie_dir.path().join("alpha-x64").join("21"));
        assert_eq!(
            find_cached_jdk_in(tie_dir.path(), "other-x64"),
            Some(tie_dir.path().join("alpha-x64").join("21"))
        );
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_resolver_module_jar_jmod_rtjar_and_helper_edges() {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Version};

        let dir = create_tempdir().unwrap();
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("pkg/Demo").unwrap();
        let super_cls = cp.add_class("java/lang/Object").unwrap();
        let cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut class_bytes = Vec::new();
        cf.to_bytes(&mut class_bytes).unwrap();

        // 1. jar:file:/... (single slash) URL
        let jar_path = dir.path().join("demo.jar");
        write_jar(&jar_path, &[("pkg/Demo.class", &class_bytes)]);
        let cfg = ResolverConfig {
            system: Some("none".to_string()),
            class_path: Some(vec![dir.path().join("empty_cp")]),
            ..ResolverConfig::default()
        };
        let resolver = ClassResolver::new(cfg).unwrap();
        let jar_url = format!("jar:file:{}!/pkg/Demo.class", jar_path.display());
        assert!(resolver.resolve(&jar_url).is_ok());
        assert!(
            resolver
                .resolve(&format!(
                    "file:{}",
                    dir.path().join("missing.class").display()
                ))
                .is_err()
        );

        // 2. --module not found, jmod mismatch, exploded direct_dir, subdir with expected_module=None
        let mod_root = dir.path().join("mods");
        let exploded_mod = mod_root.join("my.mod").join("pkg");
        fs::create_dir_all(&exploded_mod).unwrap();
        fs::write(exploded_mod.join("Demo.class"), &class_bytes).unwrap();
        let other_jmod = mod_root.join("other.jmod");
        write_jar(&other_jmod, &[("classes/pkg/Demo.class", &class_bytes)]);

        let cfg_mod = ResolverConfig {
            system: Some("none".to_string()),
            module: Some("my.mod".to_string()),
            module_path: vec![other_jmod, mod_root.clone()],
            ..ResolverConfig::default()
        };
        let r_mod = ClassResolver::new(cfg_mod).unwrap();
        assert!(r_mod.resolve("pkg.Demo").is_ok());
        assert!(r_mod.resolve("pkg.Missing").is_err());

        let cfg_mp = ResolverConfig {
            system: Some("none".to_string()),
            class_path: Some(Vec::new()),
            module_path: vec![mod_root],
            ..ResolverConfig::default()
        };
        let r_mp = ClassResolver::new(cfg_mp).unwrap();
        assert!(r_mp.resolve("pkg.Demo").is_ok());
        assert!(r_mp.resolve("pkg.Missing").is_err());

        // 3. Java 8 rt.jar fallback in search_system
        let fake_jdk8 = dir.path().join("jdk8");
        fs::create_dir_all(fake_jdk8.join("jre/lib")).unwrap();
        write_jar(
            &fake_jdk8.join("jre/lib/rt.jar"),
            &[("pkg/Demo.class", &class_bytes)],
        );
        let cfg_jdk8 = ResolverConfig {
            system: Some(fake_jdk8.to_str().unwrap().to_string()),
            class_path: Some(Vec::new()),
            ..ResolverConfig::default()
        };
        let r_jdk8 = ClassResolver::new(cfg_jdk8).unwrap();
        assert!(r_jdk8.resolve("pkg.Demo").is_ok());

        // 4. Non-zip file in read_zip_entry
        let bad_zip = dir.path().join("corrupt.jar");
        fs::write(&bad_zip, b"not a zip").unwrap();
        assert!(
            read_zip_entry(&bad_zip, "pkg/Demo.class", None)
                .unwrap()
                .is_none()
        );

        // 5. Helper edge cases: manifest leading space, no-.jar stem, extract_module_name without Module attr,
        //    parse_release_file without '=', host_platform_dir, resolve_jdk_home_candidate None,
        //    parse_version_components, find_best_jdk_in_platform_dir, find_cached_jdk_in, percent_decode, hex_digit
        assert_eq!(
            parse_manifest_main_attribute(" leading\nKey: val\n", "Key").as_deref(),
            Some("val")
        );
        assert_eq!(
            derive_automatic_module_name_from_filename("plain-lib-1.0").as_deref(),
            Some("plain.lib")
        );
        assert_eq!(extract_module_name(&class_bytes), None);
        assert_eq!(
            parse_release_file_major_version("no_equals_line\nJAVA_VERSION=\"21\"\n"),
            Some(21)
        );
        assert_ne!(host_platform_dir(), "");
        assert_eq!(resolve_jdk_home_candidate(dir.path()), None);
        assert_eq!(parse_version_components("ea-25"), Vec::<u64>::new());
        assert_eq!(parse_version_components("25..1"), vec![25]);

        let plat_dir = dir.path().join("plat_test");
        fs::create_dir_all(plat_dir.join("not_a_jdk")).unwrap();
        fs::write(plat_dir.join("a_file"), b"x").unwrap();
        assert!(find_best_jdk_in_platform_dir(&plat_dir).is_none());

        assert!(find_cached_jdk_in(&dir.path().join("does_not_exist"), "linux-x64").is_none());
        let cache_base = dir.path().join("cache_base");
        fs::create_dir_all(cache_base.join("empty-plat")).unwrap();
        fs::write(cache_base.join("stray_file"), b"x").unwrap();
        assert!(find_cached_jdk_in(&cache_base, "linux-x64").is_none());

        let _ = find_ristretto_cached_jdk();
        assert_eq!(percent_decode("a%20b%2f%2F%ZZ%2"), "a b//%ZZ%2");
        assert_eq!(hex_digit(b'a'), Some(10));
        assert_eq!(hex_digit(b'F'), Some(15));
        assert_eq!(hex_digit(b'z'), None);
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "subprocess fixture for resolver env tests"]
    fn resolver_env_child() {
        match env::var("RISTRETTO_JAVAP_ENV_CASE").as_deref() {
            Ok("classpath") => {
                let resolver = ClassResolver::new(ResolverConfig {
                    system: Some("none".to_string()),
                    ..ResolverConfig::default()
                })
                .unwrap();
                let cp = resolver.effective_class_path();
                assert_eq!(cp, vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
            }
            Ok("java_home" | "cached_jdk") => {
                let home = resolve_system_home(None).unwrap();
                assert!(home.is_some());
            }
            Ok("no_home") => {
                let home = resolve_system_home(None).unwrap();
                assert!(home.is_none());
            }
            other => panic!("unexpected case: {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn covers_env_classpath_and_system_home_via_subprocess() {
        use std::process::Command;

        let dir = create_tempdir().unwrap();
        let fake_jdk = dir.path().join("jdk");
        create_fake_jdk_modules(&fake_jdk);

        let fake_home = dir.path().join("home");
        create_fake_jdk_modules(
            &fake_home
                .join(".ristretto")
                .join(host_platform_dir())
                .join("25"),
        );

        let run_case = |case: &str, envs: &[(&str, &str)], remove: &[&str]| {
            let exe = env::current_exe().unwrap();
            let module = module_path!().split_once("::").map_or("", |(_, m)| m);
            let mut cmd = Command::new(exe);
            cmd.args([
                "--exact",
                &format!("{module}::resolver_env_child"),
                "--ignored",
                "--nocapture",
            ])
            .env("RISTRETTO_JAVAP_ENV_CASE", case);
            for k in remove {
                cmd.env_remove(k);
            }
            for (k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "case={case} out={out:?}");
        };

        run_case("classpath", &[("CLASSPATH", "/tmp/a::/tmp/b")], &[]);
        run_case(
            "java_home",
            &[("JAVA_HOME", fake_jdk.to_str().unwrap())],
            &[],
        );
        run_case(
            "no_home",
            &[("HOME", dir.path().to_str().unwrap())],
            &["JAVA_HOME", "USERPROFILE"],
        );
        run_case(
            "cached_jdk",
            &[("HOME", fake_home.to_str().unwrap())],
            &["JAVA_HOME"],
        );
    }
}
