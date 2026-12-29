//! Extensible `jlink` plugin pipeline and `OpenJDK`-compatible built-in plugins.

use crate::classfile_transform::{patch_version_props, strip_debug_attributes};
use crate::error::{Error, Result};
use crate::pattern::PatternList;
use indexmap::IndexMap;
use ristretto_jimage::Compression;
use ristretto_jmod::JmodSection;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Logical kind of entry inside a [`ResourcePool`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ResourceKind {
    /// Class or resource file packed into `$OUTPUT/lib/modules` (`JImage`).
    ClassOrResource,
    /// Executable command copied into `$OUTPUT/bin/`.
    NativeCommand,
    /// Native library or runtime support file. Windows DLLs and their debug files go under `bin/`.
    NativeLibrary,
    /// Editable configuration file copied into `$OUTPUT/conf/`.
    Config,
    /// C/C++ JNI/JVMTI header file copied into `$OUTPUT/include/`.
    HeaderFile,
    /// Man page copied into `$OUTPUT/man/`.
    ManPage,
    /// License / legal notice copied into `$OUTPUT/legal/<module>/`.
    LegalNotice,
    /// Top-level file written directly under `$OUTPUT/`.
    Top,
}

impl ResourceKind {
    /// Convert a [`JmodSection`] to its corresponding [`ResourceKind`].
    #[must_use]
    pub const fn from_jmod_section(section: JmodSection) -> Self {
        match section {
            JmodSection::Classes => Self::ClassOrResource,
            JmodSection::Bin => Self::NativeCommand,
            JmodSection::Lib => Self::NativeLibrary,
            JmodSection::Conf => Self::Config,
            JmodSection::Include => Self::HeaderFile,
            JmodSection::Man => Self::ManPage,
            JmodSection::Legal => Self::LegalNotice,
        }
    }

    /// Return the section directory prefix in the output runtime image, or `None` for `JImage`
    /// resources and top-level files.
    #[must_use]
    pub const fn image_dir(self) -> Option<&'static str> {
        match self {
            Self::NativeCommand => Some("bin"),
            Self::NativeLibrary => Some("lib"),
            Self::Config => Some("conf"),
            Self::HeaderFile => Some("include"),
            Self::ManPage => Some("man"),
            Self::LegalNotice => Some("legal"),
            Self::ClassOrResource | Self::Top => None,
        }
    }
}

/// Unique key identifying an entry in a [`ResourcePool`].
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ResourceKey {
    /// Resource kind.
    pub kind: ResourceKind,
    /// Owning module name (empty for [`ResourceKind::Top`]).
    pub module: String,
    /// Canonical path: `/<module>/<rel>` for `ClassOrResource`, or section-relative path for
    /// filesystem sections.
    pub path: String,
}

/// A single resource or image file staged inside a [`ResourcePool`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourcePoolEntry {
    /// Owning module name (empty for [`ResourceKind::Top`]).
    pub module: String,
    /// Canonical entry path (`/<module>/<rel>` for `ClassOrResource`, section-relative otherwise).
    pub path: String,
    /// Logical kind of this entry.
    pub kind: ResourceKind,
    /// Raw (uncompressed) payload bytes.
    pub data: Vec<u8>,
    /// Optional Unix permission bits (for example, `0o755` for executables).
    pub unix_mode: Option<u32>,
    /// Optional per-resource `JImage` compression override.
    pub compression: Option<Compression>,
}

impl ResourcePoolEntry {
    /// Construct a new [`ResourcePoolEntry`].
    #[must_use]
    pub fn new(
        module: impl Into<String>,
        path: impl Into<String>,
        kind: ResourceKind,
        data: Vec<u8>,
    ) -> Self {
        Self {
            module: module.into(),
            path: path.into(),
            kind,
            data,
            unix_mode: None,
            compression: None,
        }
    }

    /// Return the unique [`ResourceKey`] for this entry.
    #[must_use]
    pub fn key(&self) -> ResourceKey {
        ResourceKey {
            kind: self.kind,
            module: self.module.clone(),
            path: self.path.clone(),
        }
    }

    /// Return the path relative to the output image root (for example, `bin/java`,
    /// `lib/server/libjvm.so`, `legal/java.base/LICENSE`, or `/java.base/java/lang/Object.class`).
    #[must_use]
    pub fn image_relative_path(&self) -> String {
        match self.kind {
            ResourceKind::ClassOrResource | ResourceKind::Top => self.path.clone(),
            ResourceKind::LegalNotice => format!("legal/{}/{}", self.module, self.path),
            other => match other.image_dir() {
                Some(dir) => format!("{dir}/{}", self.path),
                None => self.path.clone(),
            },
        }
    }

    /// Return the `OpenJDK` `jlink` pool path (`/<module>/<rel>` for classes,
    /// `/<module>/<section>/<rel>` for non-class sections).
    #[must_use]
    pub fn pool_path(&self) -> String {
        match self.kind {
            ResourceKind::ClassOrResource => self.path.clone(),
            ResourceKind::Top => format!("/{}", self.path),
            other => match other.image_dir() {
                Some(dir) => format!("/{}/{dir}/{}", self.module, self.path),
                None => format!("/{}/{}", self.module, self.path),
            },
        }
    }
}

/// Mutable staging pool of all classes, resources, native files, and image metadata processed by
/// the [`Plugin`] pipeline before writing the runtime image to disk.
#[derive(Clone, Debug, Default)]
pub struct ResourcePool {
    entries: IndexMap<ResourceKey, ResourcePoolEntry>,
    default_compression: Compression,
    release_properties: IndexMap<String, String>,
    vm_options: Vec<String>,
    resolved_modules: Vec<String>,
}

impl ResourcePool {
    /// Create an empty [`ResourcePool`] for the given resolved module names.
    #[must_use]
    pub fn new(resolved_modules: Vec<String>) -> Self {
        Self {
            entries: IndexMap::new(),
            default_compression: Compression::None,
            release_properties: IndexMap::new(),
            vm_options: Vec::new(),
            resolved_modules,
        }
    }

    /// Return the resolved module names in topological order.
    #[must_use]
    pub fn resolved_modules(&self) -> &[String] {
        &self.resolved_modules
    }

    /// Return `true` if `module` is in the resolved module set.
    #[must_use]
    pub fn has_module(&self, module: &str) -> bool {
        self.resolved_modules.iter().any(|m| m == module)
    }

    /// Insert or replace an entry in the pool.
    pub fn insert(&mut self, entry: ResourcePoolEntry) -> Option<ResourcePoolEntry> {
        self.entries.insert(entry.key(), entry)
    }

    /// Look up an entry by [`ResourceKey`].
    #[must_use]
    pub fn get(&self, key: &ResourceKey) -> Option<&ResourcePoolEntry> {
        self.entries.get(key)
    }

    /// Mutably look up an entry by [`ResourceKey`].
    pub fn get_mut(&mut self, key: &ResourceKey) -> Option<&mut ResourcePoolEntry> {
        self.entries.get_mut(key)
    }

    /// Look up a `JImage` class or resource entry by canonical `/<module>/<rel>` path.
    #[must_use]
    pub fn get_class_or_resource(
        &self,
        module: &str,
        full_path: &str,
    ) -> Option<&ResourcePoolEntry> {
        let key = ResourceKey {
            kind: ResourceKind::ClassOrResource,
            module: module.to_string(),
            path: full_path.to_string(),
        };
        self.entries.get(&key)
    }

    /// Mutably look up a `JImage` class or resource entry by canonical `/<module>/<rel>` path.
    pub fn get_class_or_resource_mut(
        &mut self,
        module: &str,
        full_path: &str,
    ) -> Option<&mut ResourcePoolEntry> {
        let key = ResourceKey {
            kind: ResourceKind::ClassOrResource,
            module: module.to_string(),
            path: full_path.to_string(),
        };
        self.entries.get_mut(&key)
    }

    /// Remove an entry by key.
    pub fn remove(&mut self, key: &ResourceKey) -> Option<ResourcePoolEntry> {
        self.entries.shift_remove(key)
    }

    /// Retain only entries matching `predicate`.
    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&ResourcePoolEntry) -> bool,
    {
        self.entries.retain(|_, entry| predicate(entry));
    }

    /// Iterate over all entries in insertion order.
    pub fn entries(&self) -> impl Iterator<Item = &ResourcePoolEntry> {
        self.entries.values()
    }

    /// Mutably iterate over all entries in insertion order.
    pub fn entries_mut(&mut self) -> impl Iterator<Item = &mut ResourcePoolEntry> {
        self.entries.values_mut()
    }

    /// Return the total number of entries currently in the pool.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` if the pool contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Return the default `JImage` compression configured for the pool.
    #[must_use]
    pub const fn default_compression(&self) -> Compression {
        self.default_compression
    }

    /// Set the default `JImage` compression for the pool.
    pub const fn set_default_compression(&mut self, compression: Compression) {
        self.default_compression = compression;
    }

    /// Access `release` file key-value metadata accumulated by plugins.
    #[must_use]
    pub const fn release_properties(&self) -> &IndexMap<String, String> {
        &self.release_properties
    }

    /// Mutably access `release` file key-value metadata.
    pub const fn release_properties_mut(&mut self) -> &mut IndexMap<String, String> {
        &mut self.release_properties
    }

    /// Return extra VM options accumulated by `--add-options`.
    #[must_use]
    pub fn vm_options(&self) -> &[String] {
        &self.vm_options
    }

    /// Append an extra VM options string.
    pub fn add_vm_option(&mut self, option: impl Into<String>) {
        let opt = option.into();
        if !opt.trim().is_empty() {
            self.vm_options.push(opt);
        }
    }
}

/// Execution phase category of a `jlink` [`Plugin`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PluginCategory {
    /// Removes entries from the resource pool (e.g., `--exclude-files`, `--no-header-files`).
    Filter,
    /// Rewrites resource or bytecode contents (e.g., `--strip-debug`, `--vendor-version`).
    Transformer,
    /// Configures `JImage` compression (e.g., `--compress`).
    Compressor,
    /// Final packaging adjustments (e.g., `--dedup-legal-notices`, `--add-options`).
    Packager,
}

/// Static metadata describing an available `jlink` plugin (used by `--list-plugins`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginInfo {
    /// Canonical plugin name (accepted by `--disable-plugin <name>`).
    pub name: &'static str,
    /// CLI option syntax displayed in `--list-plugins`.
    pub option_usage: &'static str,
    /// Human-readable description displayed in `--list-plugins`.
    pub description: &'static str,
    /// Plugin category.
    pub category: PluginCategory,
}

/// Return metadata for all built-in `OpenJDK`-compatible plugins supported by `ristretto_jlink`.
#[must_use]
pub fn builtin_plugins() -> Vec<PluginInfo> {
    vec![
        PluginInfo {
            name: "add-options",
            option_usage: "--add-options <options>",
            description: "Prepend the specified <options> string before any other options when invoking the virtual machine in the resulting image.",
            category: PluginCategory::Packager,
        },
        PluginInfo {
            name: "compress",
            option_usage: "--compress <compress>",
            description: "Compression to use in compressing resources: zip-[0-9] (zip-0 = none, zip-9 = best, default zip-6), or legacy 0/1/2.",
            category: PluginCategory::Compressor,
        },
        PluginInfo {
            name: "dedup-legal-notices",
            option_usage: "--dedup-legal-notices [error-if-not-same-content]",
            description: "De-duplicate legal notices across modules.",
            category: PluginCategory::Packager,
        },
        PluginInfo {
            name: "exclude-files",
            option_usage: "--exclude-files <pattern-list>",
            description: "Specify image files to exclude (e.g. **.java,glob:/java.base/lib/client/**).",
            category: PluginCategory::Filter,
        },
        PluginInfo {
            name: "exclude-jmod-section",
            option_usage: "--exclude-jmod-section <section-name>",
            description: "Specify a JMOD section to exclude (\"man\" or \"headers\").",
            category: PluginCategory::Filter,
        },
        PluginInfo {
            name: "exclude-resources",
            option_usage: "--exclude-resources <pattern-list>",
            description: "Specify JImage module resources to exclude (e.g. **.jcov,glob:**/META-INF/**).",
            category: PluginCategory::Filter,
        },
        PluginInfo {
            name: "include-locales",
            option_usage: "--include-locales <langtag>[,<langtag>]*",
            description: "BCP 47 language tags identifying locales to keep in jdk.localedata.",
            category: PluginCategory::Filter,
        },
        PluginInfo {
            name: "strip-debug",
            option_usage: "--strip-debug",
            description: "Strip debug information from class files in the output image.",
            category: PluginCategory::Transformer,
        },
        PluginInfo {
            name: "strip-java-debug-attributes",
            option_usage: "--strip-java-debug-attributes",
            description: "Strip Java debug attributes (LineNumberTable, LocalVariableTable, LocalVariableTypeTable, SourceFile, SourceDebugExtension, MethodParameters) from classes.",
            category: PluginCategory::Transformer,
        },
        PluginInfo {
            name: "strip-native-commands",
            option_usage: "--strip-native-commands",
            description: "Exclude native commands (such as java/java.exe) from JMOD archives while still allowing custom --launcher scripts.",
            category: PluginCategory::Filter,
        },
        PluginInfo {
            name: "vendor-bug-url",
            option_usage: "--vendor-bug-url <vendor-bug-url>",
            description: "Override the java.vendor.url.bug system property baked into VersionProps and release metadata.",
            category: PluginCategory::Transformer,
        },
        PluginInfo {
            name: "vendor-version",
            option_usage: "--vendor-version <vendor-version>",
            description: "Override the java.vendor.version system property baked into VersionProps and release metadata.",
            category: PluginCategory::Transformer,
        },
        PluginInfo {
            name: "vendor-vm-bug-url",
            option_usage: "--vendor-vm-bug-url <vendor-vm-bug-url>",
            description: "Override the VM crash bug URL baked into VersionProps and release metadata.",
            category: PluginCategory::Transformer,
        },
    ]
}

/// Format the `--list-plugins` output matching `OpenJDK` `jlink`.
#[must_use]
pub fn format_plugin_list() -> String {
    let mut out = String::from("\nList of available plugins:\n");
    for info in builtin_plugins() {
        out.push_str("  ");
        out.push_str(info.option_usage);
        out.push('\n');
        out.push_str("                            ");
        out.push_str(info.description);
        out.push('\n');
    }
    out.push_str(
        "\nFor options requiring a <pattern-list>, the value will be a comma separated\n\
         list of elements each using one of the following forms:\n\
         \x20 <glob-pattern>\n\
         \x20 glob:<glob-pattern>\n\
         \x20 regex:<regex-pattern>\n\
         \x20 @<filename> where filename is the name of a file containing patterns to be\n\
         \x20             used, one pattern per line\n",
    );
    out
}

/// Extensible `jlink` transformation plugin applied to a [`ResourcePool`].
///
/// Library users can implement this trait and register custom plugins via
/// [`crate::JlinkBuilder::plugin`].
pub trait Plugin: fmt::Debug + Send + Sync {
    /// Canonical plugin name (used with `--disable-plugin <name>` and in [`crate::LinkReport`]).
    fn name(&self) -> &str;

    /// Short human-readable description of what the plugin does.
    fn description(&self) -> &str;

    /// Execution phase category governing ordering in the pipeline.
    fn category(&self) -> PluginCategory {
        PluginCategory::Transformer
    }

    /// Transform `pool` in place.
    ///
    /// # Errors
    ///
    /// Returns an error if the plugin fails to transform an entry or detects a fatal violation.
    fn transform(&self, pool: &mut ResourcePool) -> Result<()>;
}

/// Built-in plugin implementing `--strip-debug` and `--strip-java-debug-attributes`.
#[derive(Clone, Debug, Default)]
pub struct StripDebugPlugin {
    name: &'static str,
}

impl StripDebugPlugin {
    /// Create a `--strip-debug` plugin instance.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            name: "strip-debug",
        }
    }

    /// Create a `--strip-java-debug-attributes` plugin instance.
    #[must_use]
    pub const fn java_debug_attributes() -> Self {
        Self {
            name: "strip-java-debug-attributes",
        }
    }
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for StripDebugPlugin {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "Strip Java debug attributes from class files"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Transformer
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        for entry in pool.entries_mut() {
            let is_class = std::path::Path::new(&entry.path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("class"));
            if entry.kind != ResourceKind::ClassOrResource || !is_class {
                continue;
            }
            let (stripped, changed) = strip_debug_attributes(&entry.data)?;
            if changed {
                entry.data = stripped;
            }
        }
        Ok(())
    }
}

/// Built-in plugin implementing `--compress`.
#[derive(Clone, Debug)]
pub struct CompressPlugin {
    compression: Compression,
    filter: Option<PatternList>,
}

impl CompressPlugin {
    /// Create a compression plugin targeting all resources (or optionally only those matching
    /// `filter`).
    #[must_use]
    pub const fn new(compression: Compression, filter: Option<PatternList>) -> Self {
        Self {
            compression,
            filter,
        }
    }
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for CompressPlugin {
    fn name(&self) -> &str {
        "compress"
    }

    fn description(&self) -> &str {
        "Compress JImage module resources"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Compressor
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        match &self.filter {
            None => {
                pool.set_default_compression(self.compression);
            }
            Some(filter) => {
                for entry in pool.entries_mut() {
                    if entry.kind != ResourceKind::ClassOrResource {
                        continue;
                    }
                    let stripped = entry.path.trim_start_matches('/');
                    if filter.matches_any(&[&entry.path, stripped]) {
                        entry.compression = Some(self.compression);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Built-in plugin implementing `--no-header-files`, `--no-man-pages`, and `--exclude-jmod-section`.
#[derive(Clone, Copy, Debug)]
pub struct ExcludeJmodSectionPlugin {
    /// Exclude C/C++ `include/` header files (`--no-header-files`).
    pub exclude_headers: bool,
    /// Exclude `man/` pages (`--no-man-pages`).
    pub exclude_man_pages: bool,
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for ExcludeJmodSectionPlugin {
    fn name(&self) -> &str {
        "exclude-jmod-section"
    }

    fn description(&self) -> &str {
        "Exclude specified JMOD sections (headers and/or man)"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Filter
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        pool.retain(|entry| {
            !(self.exclude_headers && entry.kind == ResourceKind::HeaderFile
                || self.exclude_man_pages && entry.kind == ResourceKind::ManPage)
        });
        Ok(())
    }
}

/// Built-in plugin implementing `--strip-native-commands`.
#[derive(Clone, Copy, Debug, Default)]
pub struct StripNativeCommandsPlugin;

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for StripNativeCommandsPlugin {
    fn name(&self) -> &str {
        "strip-native-commands"
    }

    fn description(&self) -> &str {
        "Exclude native commands from JMOD archives"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Filter
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        pool.retain(|entry| entry.kind != ResourceKind::NativeCommand);
        Ok(())
    }
}

/// Built-in plugin implementing `--exclude-files`.
#[derive(Clone, Debug)]
pub struct ExcludeFilesPlugin {
    patterns: PatternList,
}

impl ExcludeFilesPlugin {
    /// Create a new [`ExcludeFilesPlugin`] with the given compiled pattern list.
    #[must_use]
    pub const fn new(patterns: PatternList) -> Self {
        Self { patterns }
    }
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for ExcludeFilesPlugin {
    fn name(&self) -> &str {
        "exclude-files"
    }

    fn description(&self) -> &str {
        "Exclude image files matching patterns"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Filter
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        pool.retain(|entry| {
            if entry.kind == ResourceKind::ClassOrResource {
                return true;
            }
            let pool_path = entry.pool_path();
            let image_path = entry.image_relative_path();
            !self
                .patterns
                .matches_any(&[&pool_path, &image_path, &entry.path])
        });
        Ok(())
    }
}

/// Built-in plugin implementing `--exclude-resources`.
#[derive(Clone, Debug)]
pub struct ExcludeResourcesPlugin {
    patterns: PatternList,
}

impl ExcludeResourcesPlugin {
    /// Create a new [`ExcludeResourcesPlugin`] with the given compiled pattern list.
    #[must_use]
    pub const fn new(patterns: PatternList) -> Self {
        Self { patterns }
    }
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for ExcludeResourcesPlugin {
    fn name(&self) -> &str {
        "exclude-resources"
    }

    fn description(&self) -> &str {
        "Exclude JImage module resources matching patterns"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Filter
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        pool.retain(|entry| {
            if entry.kind != ResourceKind::ClassOrResource {
                return true;
            }
            let without_slash = entry.path.trim_start_matches('/');
            !self.patterns.matches_any(&[&entry.path, without_slash])
        });
        Ok(())
    }
}

/// Built-in plugin implementing `--include-locales=<langtag-list>`.
///
/// Filters `jdk.localedata` classes and resources so only locales matching the specified BCP-47
/// language ranges (and their parent fallback locales, plus provider/root infrastructure classes)
/// are included in the resulting runtime image.
#[derive(Clone, Debug)]
pub struct IncludeLocalesPlugin {
    tags: Vec<String>,
}

impl IncludeLocalesPlugin {
    /// Create a new [`IncludeLocalesPlugin`] after validating BCP-47 language range syntax.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if `tags` is empty or contains a malformed BCP-47 tag.
    pub fn new(tags: Vec<String>) -> Result<Self> {
        if tags.is_empty() {
            return Err(Error::InvalidOption(
                "--include-locales requires at least one BCP-47 language tag".to_string(),
            ));
        }
        let mut normalized = Vec::with_capacity(tags.len());
        for tag in tags {
            let trimmed = tag.trim();
            if !is_valid_bcp47_range(trimmed) {
                return Err(Error::InvalidOption(format!(
                    "invalid BCP-47 language tag for --include-locales: {trimmed}"
                )));
            }
            normalized.push(trimmed.to_ascii_lowercase());
        }
        Ok(Self { tags: normalized })
    }

    /// Return `true` if a `jdk.localedata` resource path should be kept for this locale filter.
    #[must_use]
    pub fn should_keep_localedata_path(&self, path: &str) -> bool {
        // Always retain module-info.class and provider/metadata infrastructure classes.
        if path.ends_with("/module-info.class") || path.contains("/provider/") {
            return true;
        }
        let Some(locale_tag) = extract_locale_tag_from_path(path) else {
            // Non-locale-suffixed base/root resources are always kept.
            return true;
        };
        let locale_subtags: Vec<String> =
            locale_tag.split('-').map(str::to_ascii_lowercase).collect();

        for requested in &self.tags {
            let req_subtags: Vec<&str> = requested.split('-').collect();
            if bcp47_matches_or_is_parent(&locale_subtags, &req_subtags) {
                return true;
            }
        }
        false
    }
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for IncludeLocalesPlugin {
    fn name(&self) -> &str {
        "include-locales"
    }

    fn description(&self) -> &str {
        "Filter jdk.localedata resources to requested BCP-47 locales"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Filter
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        if !pool.has_module("jdk.localedata") {
            return Ok(());
        }
        pool.retain(|entry| {
            if entry.kind != ResourceKind::ClassOrResource || entry.module != "jdk.localedata" {
                return true;
            }
            self.should_keep_localedata_path(&entry.path)
        });
        Ok(())
    }
}

/// Built-in plugin implementing `--add-options=<options>`.
///
/// Embeds configured VM options into:
/// - `/java.base/jdk/internal/vm/options` inside `lib/modules` (read natively by `OpenJDK` `HotSpot`)
/// - `lib/options` inside the output runtime image
/// - `pool.vm_options()` (used when generating `--launcher` scripts)
#[derive(Clone, Debug)]
pub struct AddOptionsPlugin {
    options: Vec<String>,
}

impl AddOptionsPlugin {
    /// Create a new [`AddOptionsPlugin`] with one or more option strings.
    #[must_use]
    pub const fn new(options: Vec<String>) -> Self {
        Self { options }
    }
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for AddOptionsPlugin {
    fn name(&self) -> &str {
        "add-options"
    }

    fn description(&self) -> &str {
        "Embed default VM options into the runtime image and generated launchers"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Packager
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        let joined: Vec<&str> = self
            .options
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if joined.is_empty() {
            return Ok(());
        }

        for opt in &joined {
            pool.add_vm_option(*opt);
        }

        let combined = pool.vm_options().join(" ");

        // Write `/java.base/jdk/internal/vm/options` so OpenJDK 25 HotSpot loads the options automatically.
        if pool.has_module("java.base") {
            let mut entry = ResourcePoolEntry::new(
                "java.base",
                "/java.base/jdk/internal/vm/options",
                ResourceKind::ClassOrResource,
                combined.as_bytes().to_vec(),
            );
            // OpenJDK keeps jdk/internal/vm/options uncompressed for early bootstrap reading.
            entry.compression = Some(Compression::None);
            pool.insert(entry);
        }

        // Also stage `lib/options` for tooling / external inspection.
        let lib_options = ResourcePoolEntry::new(
            "java.base",
            "options",
            ResourceKind::NativeLibrary,
            format!("{combined}\n").into_bytes(),
        );
        pool.insert(lib_options);

        Ok(())
    }
}

/// Built-in plugin implementing `--vendor-version`, `--vendor-bug-url`, and `--vendor-vm-bug-url`.
#[derive(Clone, Debug, Default)]
pub struct VendorInfoPlugin {
    /// Override for `java.vendor.version`.
    pub vendor_version: Option<String>,
    /// Override for `java.vendor.url.bug`.
    pub vendor_bug_url: Option<String>,
    /// Override for VM crash bug URL (`VENDOR_URL_VM_BUG`).
    pub vendor_vm_bug_url: Option<String>,
}

impl VendorInfoPlugin {
    /// Return `true` if no vendor overrides are configured.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.vendor_version.is_none()
            && self.vendor_bug_url.is_none()
            && self.vendor_vm_bug_url.is_none()
    }
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for VendorInfoPlugin {
    fn name(&self) -> &str {
        "vendor-version"
    }

    fn description(&self) -> &str {
        "Override vendor version and bug URL metadata in VersionProps and release file"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Transformer
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }

        if let Some(version) = &self.vendor_version {
            pool.release_properties_mut()
                .insert("IMPLEMENTOR_VERSION".to_string(), version.clone());
            pool.release_properties_mut()
                .insert("VENDOR_VERSION".to_string(), version.clone());
        }
        if let Some(url) = &self.vendor_bug_url {
            pool.release_properties_mut()
                .insert("VENDOR_URL_BUG".to_string(), url.clone());
        }
        if let Some(url) = &self.vendor_vm_bug_url {
            pool.release_properties_mut()
                .insert("VENDOR_URL_VM_BUG".to_string(), url.clone());
        }

        if let Some(vp_entry) =
            pool.get_class_or_resource_mut("java.base", "/java.base/java/lang/VersionProps.class")
        {
            let (patched, changed) = patch_version_props(
                &vp_entry.data,
                self.vendor_version.as_deref(),
                self.vendor_bug_url.as_deref(),
                self.vendor_vm_bug_url.as_deref(),
            )?;
            if changed {
                vp_entry.data = patched;
            }
        }

        Ok(())
    }
}

/// Built-in plugin implementing `--dedup-legal-notices [error-if-not-same-content]`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DedupLegalNoticesPlugin {
    /// When `true`, fail if two modules ship different bytes for the same legal notice filename.
    pub error_if_not_same_content: bool,
}

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str so custom plugins may borrow owned String fields"
)]
impl Plugin for DedupLegalNoticesPlugin {
    fn name(&self) -> &str {
        "dedup-legal-notices"
    }

    fn description(&self) -> &str {
        "De-duplicate identical legal notice files across modules"
    }

    fn category(&self) -> PluginCategory {
        PluginCategory::Packager
    }

    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        let mut canonical: BTreeMap<String, (String, Vec<u8>)> = BTreeMap::new();
        let mut to_remove: Vec<ResourceKey> = Vec::new();

        for entry in pool.entries() {
            if entry.kind != ResourceKind::LegalNotice {
                continue;
            }
            if let Some((first_mod, first_bytes)) = canonical.get(&entry.path) {
                if *first_bytes == entry.data {
                    // Keep java.base's copy (or earliest module's copy); remove duplicate copies.
                    if entry.module != *first_mod {
                        to_remove.push(entry.key());
                    }
                } else if self.error_if_not_same_content {
                    return Err(Error::Plugin {
                        plugin: "dedup-legal-notices".to_string(),
                        message: format!(
                            "legal notice {} differs between {} and {}",
                            entry.path, first_mod, entry.module
                        ),
                    });
                }
            } else {
                canonical.insert(
                    entry.path.clone(),
                    (entry.module.clone(), entry.data.clone()),
                );
            }
        }

        for key in to_remove {
            pool.remove(&key);
        }
        Ok(())
    }
}

fn is_valid_bcp47_range(tag: &str) -> bool {
    if tag.is_empty() {
        return false;
    }
    if tag == "*" {
        return true;
    }
    tag.split('-').all(|sub| {
        !sub.is_empty()
            && (sub == "*" || sub.chars().all(|c| c.is_ascii_alphanumeric()))
            && sub.len() <= 8
    })
}

/// Extract a BCP-47-like locale string (`en-US`, `zh-Hans-CN`, `fr`) from a `jdk.localedata`
/// class or resource path, or `None` if the entry does not carry a locale suffix.
fn extract_locale_tag_from_path(path: &str) -> Option<String> {
    let file_name = path.rsplit('/').next()?;
    let stem = file_name.strip_suffix(".class").unwrap_or(file_name);
    // Strip inner class suffix (e.g., `FormatData_en$1` -> `FormatData_en`).
    let base = stem.split('$').next().unwrap_or(stem);
    let (_, locale_part) = base.split_once('_')?;
    if locale_part.is_empty() {
        return None;
    }
    // Validate that the first subtag looks like a BCP-47 language subtag (2..=3 ASCII letters).
    let subtags: Vec<&str> = locale_part.split('_').collect();
    let first = *subtags.first()?;
    if !(2..=3).contains(&first.len()) || !first.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    // Reject non-locale suffixes like `*_ext` or `*_123` unless standard subtags.
    if subtags.iter().any(|s| s.is_empty() || s.len() > 8) {
        return None;
    }
    Some(subtags.join("-"))
}

/// Match a candidate locale subtag sequence against a requested BCP-47 language range.
///
/// Matches if:
/// - `requested` is a prefix/wildcard match of `candidate` (e.g., `en` matches `en`, `en-us`,
///   `en-001`; `*-in` matches `en-in`, `hi-in`), OR
/// - `candidate` is a parent fallback prefix of `requested` (e.g., requesting `fr-ca` retains `fr`
///   and requesting `zh-hans-cn` retains `zh` and `zh-hans`).
fn bcp47_matches_or_is_parent(candidate: &[String], requested: &[&str]) -> bool {
    if requested.len() == 1 && requested.first().copied() == Some("*") {
        return true;
    }

    // 1. Extended range / prefix match: every subtag in `requested` matches `candidate`.
    if candidate.len() >= requested.len() {
        let mut all_match = true;
        for (idx, &req_sub) in requested.iter().enumerate() {
            let Some(cand_sub) = candidate.get(idx) else {
                all_match = false;
                break;
            };
            if req_sub != "*" && req_sub != cand_sub.as_str() {
                all_match = false;
                break;
            }
        }
        if all_match {
            return true;
        }
    }

    // 2. Parent fallback: `candidate` is a non-empty strict prefix of `requested` (when `requested`
    // does not start with `*`).
    if candidate.len() < requested.len() && requested.first().copied() != Some("*") {
        let mut is_parent = true;
        for (idx, cand_sub) in candidate.iter().enumerate() {
            let Some(&req_sub) = requested.get(idx) else {
                is_parent = false;
                break;
            };
            if req_sub != "*" && req_sub != cand_sub.as_str() {
                is_parent = false;
                break;
            }
        }
        if is_parent {
            return true;
        }
    }

    false
}

/// Normalize a plugin name for `--disable-plugin` matching (handles aliases like `strip-debug`
/// and `strip-java-debug-attributes`).
#[must_use]
pub(crate) fn is_plugin_disabled(disabled: &BTreeSet<String>, plugin_name: &str) -> bool {
    let normalized = plugin_name.trim_start_matches('-');
    disabled
        .iter()
        .any(|d| d.trim_start_matches('-') == normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_include_locales_matching() -> Result<()> {
        let plugin = IncludeLocalesPlugin::new(vec![
            "en".to_string(),
            "fr-CA".to_string(),
            "*-IN".to_string(),
        ])?;

        assert!(plugin.should_keep_localedata_path("/jdk.localedata/module-info.class"));
        assert!(plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/util/resources/cldr/provider/CLDRLocaleDataMetaInfo.class"
        ));
        assert!(plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_en.class"
        ));
        assert!(plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_en_GB.class"
        ));
        assert!(plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_fr_CA.class"
        ));
        // Parent fallback of fr-CA -> fr
        assert!(plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_fr.class"
        ));
        // Wildcard region match *-IN -> hi_IN
        assert!(plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_hi_IN.class"
        ));
        // Unrelated locales excluded
        assert!(!plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_de.class"
        ));
        assert!(!plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_fr_FR.class"
        ));
        assert!(!plugin.should_keep_localedata_path(
            "/jdk.localedata/sun/text/resources/cldr/ext/FormatData_ja.class"
        ));
        Ok(())
    }

    #[test]
    fn test_dedup_legal_notices() -> Result<()> {
        let mut pool = ResourcePool::new(vec!["java.base".to_string(), "java.logging".to_string()]);
        pool.insert(ResourcePoolEntry::new(
            "java.base",
            "LICENSE",
            ResourceKind::LegalNotice,
            b"GPLv2".to_vec(),
        ));
        pool.insert(ResourcePoolEntry::new(
            "java.logging",
            "LICENSE",
            ResourceKind::LegalNotice,
            b"GPLv2".to_vec(),
        ));
        DedupLegalNoticesPlugin {
            error_if_not_same_content: true,
        }
        .transform(&mut pool)?;
        assert_eq!(pool.len(), 1);
        Ok(())
    }

    #[test]
    fn test_dedup_legal_notices_error_on_diff() {
        let mut pool = ResourcePool::new(vec!["java.base".to_string(), "java.logging".to_string()]);
        pool.insert(ResourcePoolEntry::new(
            "java.base",
            "LICENSE",
            ResourceKind::LegalNotice,
            b"GPLv2".to_vec(),
        ));
        pool.insert(ResourcePoolEntry::new(
            "java.logging",
            "LICENSE",
            ResourceKind::LegalNotice,
            b"MIT".to_vec(),
        ));
        let err = DedupLegalNoticesPlugin {
            error_if_not_same_content: true,
        }
        .transform(&mut pool)
        .expect_err("different legal content should fail when error_if_not_same_content is set");
        assert!(matches!(err, Error::Plugin { .. }));
    }

    #[test]
    fn test_plugin_metadata_and_resource_kind_helpers() -> Result<()> {
        assert_eq!(ResourceKind::ClassOrResource.image_dir(), None);
        assert_eq!(ResourceKind::Top.image_dir(), None);

        let mut pool = ResourcePool::new(vec!["demo.mod".to_string()]);
        pool.add_vm_option("   ");
        assert_eq!(pool.vm_options(), Vec::<String>::new());

        let strip_java = StripDebugPlugin::java_debug_attributes();
        assert_eq!(strip_java.name(), "strip-java-debug-attributes");
        assert_ne!(strip_java.description(), "");
        assert_eq!(strip_java.category(), PluginCategory::Transformer);

        let plugins: Vec<Box<dyn Plugin>> = vec![
            Box::new(StripDebugPlugin::new()),
            Box::new(CompressPlugin::new(Compression::Zip(6), None)),
            Box::new(ExcludeJmodSectionPlugin {
                exclude_headers: true,
                exclude_man_pages: false,
            }),
            Box::new(StripNativeCommandsPlugin),
            Box::new(ExcludeFilesPlugin::new(PatternList::new())),
            Box::new(ExcludeResourcesPlugin::new(PatternList::new())),
            Box::new(IncludeLocalesPlugin::new(vec!["en".to_string()])?),
            Box::new(AddOptionsPlugin::new(vec!["-Xmx32m".to_string()])),
            Box::new(VendorInfoPlugin::default()),
            Box::new(DedupLegalNoticesPlugin::default()),
        ];
        for plugin in plugins {
            assert_ne!(plugin.name(), "");
            assert_ne!(plugin.description(), "");
            let _ = plugin.category();
        }
        Ok(())
    }

    #[test]
    fn test_compress_plugin_with_filter_and_add_options_edges() -> Result<()> {
        let mut pool = ResourcePool::new(vec!["demo.mod".to_string()]);
        pool.insert(ResourcePoolEntry::new(
            "demo.mod",
            "/demo.mod/pkg/App.class",
            ResourceKind::ClassOrResource,
            b"class".to_vec(),
        ));
        pool.insert(ResourcePoolEntry::new(
            "demo.mod",
            "/demo.mod/pkg/data.txt",
            ResourceKind::ClassOrResource,
            b"text".to_vec(),
        ));
        pool.insert(ResourcePoolEntry::new(
            "demo.mod",
            "app.properties",
            ResourceKind::Config,
            b"k=v".to_vec(),
        ));

        let compress =
            CompressPlugin::new(Compression::Zip(9), Some(PatternList::parse("**.class")?));
        compress.transform(&mut pool)?;

        assert_eq!(
            pool.get_class_or_resource("demo.mod", "/demo.mod/pkg/App.class")
                .and_then(|e| e.compression),
            Some(Compression::Zip(9))
        );
        assert_eq!(
            pool.get_class_or_resource("demo.mod", "/demo.mod/pkg/data.txt")
                .and_then(|e| e.compression),
            None
        );

        // Blank options are a no-op.
        AddOptionsPlugin::new(vec!["   ".to_string()]).transform(&mut pool)?;
        assert_eq!(pool.vm_options(), Vec::<String>::new());

        // Pool without java.base stages lib/options but skips /java.base/jdk/internal/vm/options.
        AddOptionsPlugin::new(vec!["-Xmx32m".to_string()]).transform(&mut pool)?;
        assert!(
            pool.get_class_or_resource("java.base", "/java.base/jdk/internal/vm/options")
                .is_none()
        );
        assert!(
            pool.get(&ResourceKey {
                kind: ResourceKind::NativeLibrary,
                module: "java.base".to_string(),
                path: "options".to_string(),
            })
            .is_some()
        );
        Ok(())
    }

    #[test]
    fn test_include_locales_validation_wildcards_and_edge_cases() -> Result<()> {
        assert!(IncludeLocalesPlugin::new(Vec::new()).is_err());
        assert!(IncludeLocalesPlugin::new(vec![String::new()]).is_err());
        assert!(IncludeLocalesPlugin::new(vec!["en-123456789".to_string()]).is_err());
        assert!(IncludeLocalesPlugin::new(vec!["en--US".to_string()]).is_err());

        let wildcard = IncludeLocalesPlugin::new(vec!["*".to_string()])?;
        assert!(wildcard.should_keep_localedata_path("/jdk.localedata/FormatData_de.class"));
        assert!(wildcard.should_keep_localedata_path("/jdk.localedata/FormatData_.class"));
        assert!(wildcard.should_keep_localedata_path("/jdk.localedata/FormatData_en__US.class"));
        assert!(
            wildcard.should_keep_localedata_path("/jdk.localedata/FormatData_en_123456789.class")
        );

        assert_eq!(
            extract_locale_tag_from_path("/jdk.localedata/FormatData_.class"),
            None
        );
        assert_eq!(
            extract_locale_tag_from_path("/jdk.localedata/FormatData_en__US.class"),
            None
        );
        assert_eq!(
            extract_locale_tag_from_path("/jdk.localedata/FormatData_en_123456789.class"),
            None
        );

        // Pool without jdk.localedata returns immediately without altering entries.
        let mut pool = ResourcePool::new(vec!["java.base".to_string()]);
        pool.insert(ResourcePoolEntry::new(
            "java.base",
            "/java.base/java/lang/Object.class",
            ResourceKind::ClassOrResource,
            vec![1],
        ));
        IncludeLocalesPlugin::new(vec!["en".to_string()])?.transform(&mut pool)?;
        assert_eq!(pool.len(), 1);
        Ok(())
    }

    #[test]
    fn test_vendor_info_and_dedup_legal_notices_edge_cases() -> Result<()> {
        let mut pool = ResourcePool::new(vec!["java.base".to_string(), "java.logging".to_string()]);
        // Empty vendor plugin is a no-op.
        VendorInfoPlugin::default().transform(&mut pool)?;
        assert!(pool.release_properties().is_empty());

        // Build a minimal valid VersionProps class with no <clinit> so patch_version_props returns changed = false.
        let mut cp = ristretto_classfile::ConstantPool::default();
        let this_class = cp.add_class("java/lang/VersionProps")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let cf = ristretto_classfile::ClassFile {
            version: ristretto_classfile::JAVA_25,
            constant_pool: cp,
            access_flags: ristretto_classfile::ClassAccessFlags::SUPER,
            this_class,
            super_class,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut class_bytes = Vec::new();
        cf.to_bytes(&mut class_bytes)?;
        pool.insert(ResourcePoolEntry::new(
            "java.base",
            "/java.base/java/lang/VersionProps.class",
            ResourceKind::ClassOrResource,
            class_bytes.clone(),
        ));

        VendorInfoPlugin {
            vendor_version: None,
            vendor_bug_url: Some("https://bugs.example.org".to_string()),
            vendor_vm_bug_url: None,
        }
        .transform(&mut pool)?;
        assert_eq!(
            pool.release_properties()
                .get("VENDOR_URL_BUG")
                .map(String::as_str),
            Some("https://bugs.example.org")
        );
        assert!(pool.release_properties().get("VENDOR_VERSION").is_none());
        assert_eq!(
            pool.get_class_or_resource("java.base", "/java.base/java/lang/VersionProps.class")
                .map(|e| e.data.as_slice()),
            Some(class_bytes.as_slice())
        );

        // DedupLegalNoticesPlugin skips non-legal entries and keeps differing notices when error_if_not_same_content = false.
        pool.insert(ResourcePoolEntry::new(
            "java.base",
            "LICENSE",
            ResourceKind::LegalNotice,
            b"GPLv2".to_vec(),
        ));
        pool.insert(ResourcePoolEntry::new(
            "java.logging",
            "LICENSE",
            ResourceKind::LegalNotice,
            b"MIT".to_vec(),
        ));
        DedupLegalNoticesPlugin {
            error_if_not_same_content: false,
        }
        .transform(&mut pool)?;
        assert_eq!(pool.len(), 3);
        Ok(())
    }
}
