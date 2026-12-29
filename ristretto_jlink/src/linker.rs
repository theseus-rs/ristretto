//! Core `ImageLinker` orchestrating module discovery, JPMS graph resolution, plugin
//! transformations, `JImage` creation, section copying, launcher generation, and `release`
//! metadata emission.

use crate::error::{Error, Result};
use crate::launcher::{ResolvedLauncher, write_launcher_script};
use crate::options::JlinkOptions;
use crate::plugin::{
    AddOptionsPlugin, CompressPlugin, DedupLegalNoticesPlugin, ExcludeFilesPlugin,
    ExcludeJmodSectionPlugin, ExcludeResourcesPlugin, IncludeLocalesPlugin, Plugin, PluginCategory,
    ResourceKind, ResourcePool, ResourcePoolEntry, StripDebugPlugin, StripNativeCommandsPlugin,
    VendorInfoPlugin, is_plugin_disabled,
};
use crate::release::{generate_release_file, is_windows_target};
use crate::resolver::{ModuleGraph, ServiceBinding};
use crate::source::{ModuleSource, discover_modules, validate_safe_relative_path};
use ristretto_jimage::{Endian, ImageWriter, ResourceEntry};
use ristretto_jmod::JmodSection;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Summary report returned after [`ImageLinker::link`] completes successfully.
#[derive(Clone, Debug)]
pub struct LinkReport {
    /// Root output directory of the created runtime image.
    pub output_dir: PathBuf,
    /// Resolved modules in topological order (`java.base` first).
    pub modules: Vec<String>,
    /// Resolved module sources (matching [`Self::modules`]).
    pub module_sources: Vec<ModuleSource>,
    /// Active service provider bindings among resolved modules.
    pub service_bindings: Vec<ServiceBinding>,
    /// Diagnostic warnings emitted during module resolution or option processing.
    pub warnings: Vec<String>,
    /// Names of plugins executed during image assembly.
    pub plugins_applied: Vec<String>,
    /// Number of class/resource entries written into `$OUTPUT/lib/modules`.
    pub jimage_resources: usize,
    /// Size in bytes of `$OUTPUT/lib/modules`.
    pub jimage_size: u64,
    /// Number of non-`JImage` files written (`bin/`, `lib/`, `conf/`, `include/`, `man/`, `legal/`).
    pub image_files: usize,
    /// Generated custom launcher paths under `$OUTPUT/bin/`.
    pub launchers_created: Vec<PathBuf>,
}

/// Pure-Rust `OpenJDK`-compatible custom runtime image linker.
pub struct ImageLinker {
    options: JlinkOptions,
}

impl fmt::Debug for ImageLinker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageLinker")
            .field("options", &self.options)
            .finish()
    }
}

impl ImageLinker {
    /// Create a new [`ImageLinker`] configured with `options`.
    #[must_use]
    pub const fn new(options: JlinkOptions) -> Self {
        Self { options }
    }

    /// Execute the full `jlink` pipeline and write the custom Java runtime image to disk.
    ///
    /// # Errors
    ///
    /// Returns an error if the output directory already exists, module discovery or JPMS graph
    /// resolution fails, a plugin returns an error, or writing image artifacts fails.
    pub fn link(mut self) -> Result<LinkReport> {
        // 1. Validate output does not already exist (OpenJDK jlink invariant).
        if self.options.output.exists() {
            return Err(Error::OutputExists(self.options.output));
        }

        // 2. Discover observable modules on module_paths.
        let discovery = discover_modules(&self.options.module_paths)?;

        // 3. Resolve JPMS module graph.
        let graph = ModuleGraph::resolve(
            &discovery,
            &self.options.add_modules,
            &self.options.limit_modules,
            self.options.bind_services,
        )?;

        // 4. Validate all launcher specs before staging resources.
        let mut resolved_launchers = Vec::with_capacity(self.options.launchers.len());
        for spec in &self.options.launchers {
            resolved_launchers.push(ResolvedLauncher::resolve(spec, &graph)?);
        }

        let mut warnings = graph.warnings.clone();
        if let Some(comp) = &self.options.plugins.compression
            && comp.legacy
        {
            warnings.push(format!(
                "WARNING: Compression level '{}' is deprecated and may be removed in a future release",
                comp.raw
            ));
        }

        // 5. Populate ResourcePool from all resolved modules.
        let mut pool = ResourcePool::new(graph.modules.clone());
        for (mod_name, source) in &graph.sources {
            let entries = source.read_entries(self.options.ignore_signing_information)?;
            for item in entries {
                let kind = ResourceKind::from_jmod_section(item.section);
                let path = if item.section == JmodSection::Classes {
                    format!("/{mod_name}/{}", item.relative_path)
                } else {
                    item.relative_path
                };
                let mut pool_entry = ResourcePoolEntry::new(mod_name, path, kind, item.data);
                pool_entry.unix_mode = item.unix_mode;
                pool.insert(pool_entry);
            }
        }

        // 6. Build and run active plugin pipeline ordered by PluginCategory.
        let custom_plugins = std::mem::take(&mut self.options.custom_plugins);
        let active_plugins = build_plugin_pipeline(&self.options, custom_plugins)?;
        let mut plugins_applied = Vec::with_capacity(active_plugins.len());
        for plugin in &active_plugins {
            plugin.transform(&mut pool)?;
            plugins_applied.push(plugin.name().to_string());
        }

        // 7. Create output directory and assemble image artifacts.
        let output_dir = &self.options.output;
        fs::create_dir_all(output_dir)?;

        let (jimage_resources, jimage_size) = write_jimage(output_dir, &pool, self.options.endian)?;
        let windows_target = is_windows_target(&graph);
        let image_files = write_section_files(output_dir, &pool, windows_target)?;

        // 8. Generate launcher scripts under `$OUTPUT/bin/` (after strip-native-commands).
        let mut launchers_created = Vec::with_capacity(resolved_launchers.len());
        for launcher in &resolved_launchers {
            let path =
                write_launcher_script(output_dir, launcher, pool.vm_options(), windows_target)?;
            launchers_created.push(path);
        }

        // 9. Write `$OUTPUT/release` metadata file.
        let release_content = generate_release_file(
            &graph,
            pool.release_properties(),
            &self.options.release_properties,
            pool.vm_options(),
        );
        fs::write(output_dir.join("release"), release_content)?;

        // 10. Write `--save-opts` file if configured.
        if let Some(save_path) = &self.options.save_opts {
            write_save_opts(save_path, &self.options)?;
        }

        let module_sources = graph.sources.into_values().collect();
        Ok(LinkReport {
            output_dir: self.options.output,
            modules: graph.modules,
            module_sources,
            service_bindings: graph.service_bindings,
            warnings,
            plugins_applied,
            jimage_resources,
            jimage_size,
            image_files,
            launchers_created,
        })
    }
}

fn build_plugin_pipeline(
    options: &JlinkOptions,
    custom_plugins: Vec<Box<dyn Plugin>>,
) -> Result<Vec<Box<dyn Plugin>>> {
    let p = &options.plugins;
    let disabled = &p.disabled_plugins;
    let mut plugins: Vec<Box<dyn Plugin>> = Vec::new();

    // Filter phase
    if (p.no_header_files || p.no_man_pages)
        && !is_plugin_disabled(disabled, "exclude-jmod-section")
    {
        plugins.push(Box::new(ExcludeJmodSectionPlugin {
            exclude_headers: p.no_header_files,
            exclude_man_pages: p.no_man_pages,
        }));
    }
    if p.strip_native_commands && !is_plugin_disabled(disabled, "strip-native-commands") {
        plugins.push(Box::new(StripNativeCommandsPlugin));
    }
    if !p.exclude_files.is_empty() && !is_plugin_disabled(disabled, "exclude-files") {
        plugins.push(Box::new(ExcludeFilesPlugin::new(p.exclude_files.clone())));
    }
    if !p.exclude_resources.is_empty() && !is_plugin_disabled(disabled, "exclude-resources") {
        plugins.push(Box::new(ExcludeResourcesPlugin::new(
            p.exclude_resources.clone(),
        )));
    }
    if !p.include_locales.is_empty() && !is_plugin_disabled(disabled, "include-locales") {
        plugins.push(Box::new(IncludeLocalesPlugin::new(
            p.include_locales.clone(),
        )?));
    }

    // Transformer phase
    if p.strip_debug
        && !is_plugin_disabled(disabled, "strip-debug")
        && !is_plugin_disabled(disabled, "strip-java-debug-attributes")
    {
        plugins.push(Box::new(StripDebugPlugin::new()));
    }

    let vendor = VendorInfoPlugin {
        vendor_version: if is_plugin_disabled(disabled, "vendor-version") {
            None
        } else {
            p.vendor_version.clone()
        },
        vendor_bug_url: if is_plugin_disabled(disabled, "vendor-bug-url") {
            None
        } else {
            p.vendor_bug_url.clone()
        },
        vendor_vm_bug_url: if is_plugin_disabled(disabled, "vendor-vm-bug-url") {
            None
        } else {
            p.vendor_vm_bug_url.clone()
        },
    };
    if !vendor.is_empty() {
        plugins.push(Box::new(vendor));
    }

    // Compressor phase
    if let Some(comp) = &p.compression
        && !is_plugin_disabled(disabled, "compress")
    {
        plugins.push(Box::new(CompressPlugin::new(
            comp.compression,
            comp.filter.clone(),
        )));
    }

    // Packager phase
    if !p.add_options.is_empty() && !is_plugin_disabled(disabled, "add-options") {
        plugins.push(Box::new(AddOptionsPlugin::new(p.add_options.clone())));
    }
    if p.dedup_legal_notices && !is_plugin_disabled(disabled, "dedup-legal-notices") {
        plugins.push(Box::new(DedupLegalNoticesPlugin {
            error_if_not_same_content: p.dedup_legal_notices_error_on_diff,
        }));
    }

    for plugin in custom_plugins {
        if !is_plugin_disabled(disabled, plugin.name()) {
            plugins.push(plugin);
        }
    }

    plugins.sort_by_key(|plugin| category_rank(plugin.category()));
    Ok(plugins)
}

const fn category_rank(category: PluginCategory) -> u8 {
    match category {
        PluginCategory::Filter => 0,
        PluginCategory::Transformer => 1,
        PluginCategory::Compressor => 2,
        PluginCategory::Packager => 3,
    }
}

fn write_jimage(output_dir: &Path, pool: &ResourcePool, endian: Endian) -> Result<(usize, u64)> {
    let lib_dir = output_dir.join("lib");
    fs::create_dir_all(&lib_dir)?;

    let mut writer = ImageWriter::new()
        .endian(endian)
        .compression(pool.default_compression());

    let mut count = 0usize;
    for entry in pool.entries() {
        if entry.kind != ResourceKind::ClassOrResource {
            continue;
        }
        let mut resource = ResourceEntry::new(entry.path.clone(), entry.data.clone());
        if let Some(compression) = entry.compression {
            resource = resource.with_compression(compression);
        }
        writer.add_entry(resource)?;
        count += 1;
    }

    let jimage_path = lib_dir.join("modules");
    writer.write_to_file(&jimage_path)?;
    let size = fs::metadata(&jimage_path)?.len();
    Ok((count, size))
}

fn write_section_files(
    output_dir: &Path,
    pool: &ResourcePool,
    windows_target: bool,
) -> Result<usize> {
    let mut written = 0usize;

    for entry in pool.entries() {
        if entry.kind == ResourceKind::ClassOrResource {
            continue;
        }
        validate_safe_relative_path(&entry.path)?;

        let target = resolve_output_path(output_dir, entry, windows_target)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, &entry.data)?;
        apply_file_permissions(&target, entry)?;
        written += 1;
    }

    Ok(written)
}

fn resolve_output_path(
    output_dir: &Path,
    entry: &ResourcePoolEntry,
    windows_target: bool,
) -> Result<PathBuf> {
    let mut target = output_dir.to_path_buf();
    match entry.kind {
        ResourceKind::LegalNotice => {
            target.push("legal");
            validate_safe_relative_path(&entry.module)?;
            target.push(&entry.module);
        }
        ResourceKind::NativeLibrary
            if windows_target
                && [".dll", ".diz", ".pdb", ".map"]
                    .iter()
                    .any(|suffix| entry.path.ends_with(suffix)) =>
        {
            target.push("bin");
        }
        ResourceKind::Top => {}
        other => {
            if let Some(dir) = other.image_dir() {
                target.push(dir);
            }
        }
    }
    for segment in entry.path.split('/') {
        if !segment.is_empty() {
            target.push(segment);
        }
    }
    Ok(target)
}

#[cfg(unix)]
fn apply_file_permissions(target: &Path, entry: &ResourcePoolEntry) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = match entry.kind {
        ResourceKind::NativeCommand => {
            let base = entry.unix_mode.map_or(0o755, |m| m & 0o777);
            if base == 0 { 0o755 } else { base | 0o111 }
        }
        ResourceKind::NativeLibrary => {
            let raw = entry.unix_mode.map_or(0, |m| m & 0o777);
            if raw != 0 {
                raw
            } else if entry.path == "jexec" || entry.path == "jspawnhelper" {
                0o755
            } else {
                return Ok(());
            }
        }
        _ => {
            let raw = entry.unix_mode.map_or(0, |m| m & 0o777);
            if raw != 0 {
                raw
            } else {
                return Ok(());
            }
        }
    };

    fs::set_permissions(target, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "unix implementation returns io errors when setting permissions"
)]
fn apply_file_permissions(_target: &Path, _entry: &ResourcePoolEntry) -> Result<()> {
    Ok(())
}

fn write_save_opts(path: &Path, options: &JlinkOptions) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let tokens = options
        .saved_args
        .clone()
        .unwrap_or_else(|| synthesize_saved_args(options));
    let mut line = String::from("#Saved jlink options\n");
    for (idx, token) in tokens.iter().enumerate() {
        if idx > 0 {
            line.push(' ');
        }
        line.push_str(&quote_argfile_token(token));
    }
    line.push('\n');
    fs::write(path, line)?;
    Ok(())
}

fn synthesize_saved_args(options: &JlinkOptions) -> Vec<String> {
    let mut args = Vec::new();
    if !options.module_paths.is_empty() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let joined = options
            .module_paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(sep);
        args.push("--module-path".to_string());
        args.push(joined);
    }
    if !options.add_modules.is_empty() {
        args.push("--add-modules".to_string());
        args.push(options.add_modules.join(","));
    }
    if !options.limit_modules.is_empty() {
        args.push("--limit-modules".to_string());
        args.push(options.limit_modules.join(","));
    }
    if options.bind_services {
        args.push("--bind-services".to_string());
    }
    args.push(format!(
        "--endian={}",
        match options.endian {
            Endian::Little => "little",
            Endian::Big => "big",
        }
    ));
    if options.ignore_signing_information {
        args.push("--ignore-signing-information".to_string());
    }
    for (flag, patterns) in [
        ("--exclude-files", &options.plugins.exclude_files),
        ("--exclude-resources", &options.plugins.exclude_resources),
    ] {
        if !patterns.is_empty() {
            args.push(format!("{flag}={}", patterns.option_value()));
        }
    }
    if !options.plugins.include_locales.is_empty() {
        args.push(format!(
            "--include-locales={}",
            options.plugins.include_locales.join(",")
        ));
    }
    if options.plugins.dedup_legal_notices {
        args.push(
            if options.plugins.dedup_legal_notices_error_on_diff {
                "--dedup-legal-notices=error-if-not-same-content"
            } else {
                "--dedup-legal-notices"
            }
            .to_string(),
        );
    }
    for plugin in &options.plugins.disabled_plugins {
        args.push(format!("--disable-plugin={plugin}"));
    }
    if options.plugins.strip_debug {
        args.push("--strip-debug".to_string());
    }
    if let Some(comp) = &options.plugins.compression {
        args.push(format!("--compress={}", comp.raw));
    }
    if options.plugins.no_header_files {
        args.push("--no-header-files".to_string());
    }
    if options.plugins.no_man_pages {
        args.push("--no-man-pages".to_string());
    }
    if options.plugins.strip_native_commands {
        args.push("--strip-native-commands".to_string());
    }
    for launcher in &options.launchers {
        let spec = match &launcher.main_class {
            Some(mc) => format!("{}={}/{mc}", launcher.name, launcher.module),
            None => format!("{}={}", launcher.name, launcher.module),
        };
        args.push("--launcher".to_string());
        args.push(spec);
    }
    for opt in &options.plugins.add_options {
        args.push(format!("--add-options={opt}"));
    }
    if let Some(ver) = &options.plugins.vendor_version {
        args.push(format!("--vendor-version={ver}"));
    }
    if let Some(url) = &options.plugins.vendor_bug_url {
        args.push(format!("--vendor-bug-url={url}"));
    }
    if let Some(url) = &options.plugins.vendor_vm_bug_url {
        args.push(format!("--vendor-vm-bug-url={url}"));
    }
    args.push("--output".to_string());
    args.push(options.output.display().to_string());
    args
}

fn quote_argfile_token(token: &str) -> String {
    if !token.is_empty()
        && !token
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '#'))
    {
        return token.to_string();
    }
    let mut out = String::with_capacity(token.len() + 2);
    out.push('"');
    for ch in token.chars() {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_libraries_follow_the_target_image_layout() -> Result<()> {
        let image = Path::new("image");
        for (file, directory) in [
            ("jli.dll", "bin"),
            ("server/jvm.dll", "bin"),
            ("server/jvm.diz", "bin"),
            ("server/jvm.pdb", "bin"),
            ("server/jvm.map", "bin"),
            ("jvm.cfg", "lib"),
            ("server/classes.jsa", "lib"),
        ] {
            let entry =
                ResourcePoolEntry::new("java.base", file, ResourceKind::NativeLibrary, vec![]);
            assert_eq!(
                resolve_output_path(image, &entry, true)?,
                image.join(directory).join(file)
            );
            assert_eq!(
                resolve_output_path(image, &entry, false)?,
                image.join("lib").join(file)
            );
        }

        let top = ResourcePoolEntry::new("", "NOTICE", ResourceKind::Top, vec![]);
        assert_eq!(
            resolve_output_path(image, &top, false)?,
            image.join("NOTICE")
        );

        let class_entry =
            ResourcePoolEntry::new("java.base", "a//b", ResourceKind::ClassOrResource, vec![]);
        assert_eq!(
            resolve_output_path(image, &class_entry, false)?,
            image.join("a/b")
        );
        Ok(())
    }

    #[test]
    fn synthesize_saved_args_and_quote_argfile_token_cover_all_options() -> Result<()> {
        use crate::options::{JlinkBuilder, LauncherSpec};
        use crate::pattern::PatternList;

        let minimal = JlinkBuilder::new()
            .endian(Endian::Little)
            .output("out-min")
            .build()?;
        let min_args = synthesize_saved_args(&minimal);
        assert_eq!(min_args, vec!["--endian=little", "--output", "out-min"]);

        let full = JlinkBuilder::new()
            .module_path("m1")
            .add_module("java.base")
            .limit_module("java.base")
            .bind_services(true)
            .endian(Endian::Big)
            .ignore_signing_information(true)
            .exclude_files(PatternList::parse("**.bak")?)
            .exclude_resources(PatternList::parse("**.jcov")?)
            .include_locales(["en", "fr-CA"])
            .dedup_legal_notices(true, true)
            .disable_plugin("compress")
            .strip_debug(true)
            .no_header_files(true)
            .no_man_pages(true)
            .strip_native_commands(true)
            .launcher(LauncherSpec::parse("app=demo.mod/demo.Main")?)
            .add_options("-Dfoo=\"bar\"")
            .vendor_version("V1")
            .vendor_bug_url("https://bugs.example")
            .vendor_vm_bug_url("https://vm-bugs.example")
            .output("out-full")
            .build()?;
        let full_args = synthesize_saved_args(&full);
        assert!(full_args.contains(&"--limit-modules".to_string()));
        assert!(full_args.contains(&"--bind-services".to_string()));
        assert!(full_args.contains(&"--include-locales=en,fr-CA".to_string()));
        assert!(full_args.contains(&"--dedup-legal-notices=error-if-not-same-content".to_string()));
        assert!(full_args.contains(&"--disable-plugin=compress".to_string()));
        assert!(full_args.contains(&"app=demo.mod/demo.Main".to_string()));

        let dedup_plain = JlinkBuilder::new()
            .dedup_legal_notices(true, false)
            .output("out-dedup")
            .build()?;
        assert!(synthesize_saved_args(&dedup_plain).contains(&"--dedup-legal-notices".to_string()));

        assert_eq!(quote_argfile_token("plain"), "plain");
        assert_eq!(quote_argfile_token(""), "\"\"");
        assert_eq!(quote_argfile_token(r#"a "b"\c"#), r#""a \"b\"\\c""#);
        Ok(())
    }
}
