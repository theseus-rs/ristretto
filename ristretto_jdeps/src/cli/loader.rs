//! Filesystem, JAR, JMOD, multi-release, module-path, and JDK `JImage` archive loader for the
//! `jdeps` CLI.

use crate::analyzer::ArchiveInput;
use crate::error::{Error, Result};
use crate::extractor::{ExtractedClass, extract_bytes};
use crate::module_info::{ModuleDescriptor, ModuleIndex};
use ristretto_classfile::{ClassFile, JAVA_9};
use ristretto_jimage::Image;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

/// Target multi-release JAR selection configured via `--multi-release`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MultiReleaseOption {
    /// `--multi-release` was not explicitly supplied (errors if a multi-release JAR is loaded).
    #[default]
    Unset,
    /// `--multi-release base` (unversioned base entries only).
    Base,
    /// `--multi-release <version>` (`version >= 9`, overlays `META-INF/versions/9..=version`).
    Version(u16),
}

/// Loader configuration collected from CLI path/module flags.
#[derive(Clone, Debug, Default)]
pub(crate) struct LoaderConfig {
    pub(crate) class_path: Vec<PathBuf>,
    pub(crate) module_path: Vec<PathBuf>,
    pub(crate) upgrade_module_path: Vec<PathBuf>,
    pub(crate) system: Option<String>,
    pub(crate) root_module: Option<String>,
    pub(crate) add_modules: Vec<String>,
    pub(crate) check_modules: Vec<String>,
    pub(crate) multi_release: MultiReleaseOption,
    pub(crate) quiet: bool,
}

/// Loaded module index, archive inputs, and any non-fatal loader warnings.
#[derive(Debug)]
pub(crate) struct LoadedEnvironment {
    pub(crate) module_index: ModuleIndex,
    pub(crate) archives: Vec<ArchiveInput>,
    pub(crate) warnings: Vec<String>,
}

/// Load the system runtime, upgrade/application module paths, classpath entries, and root input
/// targets into a [`LoadedEnvironment`] ready for [`crate::Analyzer`].
#[expect(
    clippy::too_many_lines,
    reason = "orchestrates system image, module paths, root targets, and classpath loading"
)]
pub(crate) fn load_environment(
    config: &LoaderConfig,
    target_paths: &[String],
) -> Result<LoadedEnvironment> {
    let mut warnings = Vec::new();
    let (mut module_index, jimage) = load_system_modules(config.system.as_deref())?;

    // 1. Load upgrade-module-path and application module-path archives.
    let mut module_archives: BTreeMap<String, ArchiveInput> = BTreeMap::new();
    for root in &config.upgrade_module_path {
        load_module_path_entry(
            root,
            config.multi_release,
            true,
            &mut module_index,
            &mut module_archives,
        )?;
    }
    for root in &config.module_path {
        load_module_path_entry(
            root,
            config.multi_release,
            false,
            &mut module_index,
            &mut module_archives,
        )?;
    }

    let mut archives: Vec<ArchiveInput> = Vec::new();
    let mut seen_root_modules: BTreeSet<String> = BTreeSet::new();

    // 2. Load explicit target paths (`.class`, directory, `.jar`, `.jmod`).
    for raw_path in target_paths {
        let path = Path::new(raw_path);
        if !path.exists() {
            if !config.quiet {
                warnings.push(format!("Warning: Path does not exist: {raw_path}"));
            }
            continue;
        }
        let mut archive = load_single_archive(path, config.multi_release, true)?;
        if let Some(desc) = &archive.module_descriptor {
            let mut registered = desc.clone();
            for cls in &archive.classes {
                if !cls.package_name.is_empty() {
                    registered.packages.insert(cls.package_name.clone());
                }
            }
            module_index.register_module(registered);
            seen_root_modules.insert(desc.name.clone());
        }
        archive.is_root = true;
        archives.push(archive);
    }

    // 3. Determine requested root modules (`-m`, `--add-modules`, `--check`).
    let mut requested_root_modules: Vec<String> = Vec::new();
    if let Some(root_mod) = &config.root_module {
        requested_root_modules.push(root_mod.clone());
    }
    for name in &config.check_modules {
        requested_root_modules.push(name.clone());
    }
    for spec in &config.add_modules {
        match spec.as_str() {
            "ALL-MODULE-PATH" => {
                for name in module_archives.keys() {
                    requested_root_modules.push(name.clone());
                }
            }
            "ALL-SYSTEM" | "ALL-DEFAULT" => {
                for desc in module_index.modules() {
                    if desc.is_system {
                        requested_root_modules.push(desc.name.clone());
                    }
                }
            }
            other => requested_root_modules.push(other.to_string()),
        }
    }

    // Collect which JImage system modules need their `.class` files loaded.
    let mut jimage_modules_to_load: BTreeSet<String> = BTreeSet::new();
    let mut root_jimage_modules: BTreeSet<String> = BTreeSet::new();
    let mut checked_qualified_targets: BTreeSet<String> = BTreeSet::new();

    for mod_name in &requested_root_modules {
        if seen_root_modules.contains(mod_name) {
            continue;
        }
        if let Some(mut mod_archive) = module_archives.remove(mod_name) {
            mod_archive.is_root = true;
            if config.check_modules.contains(mod_name)
                && let Some(desc) = &mod_archive.module_descriptor
            {
                for exp in &desc.exports {
                    for target in &exp.targets {
                        checked_qualified_targets.insert(target.clone());
                    }
                }
            }
            seen_root_modules.insert(mod_name.clone());
            archives.push(mod_archive);
        } else if let Some(desc) = module_index.get_module(mod_name) {
            if config.check_modules.contains(mod_name) {
                for exp in &desc.exports {
                    for target in &exp.targets {
                        checked_qualified_targets.insert(target.clone());
                    }
                }
            }
            root_jimage_modules.insert(mod_name.clone());
            jimage_modules_to_load.insert(mod_name.clone());
            seen_root_modules.insert(mod_name.clone());
        } else {
            return Err(Error::ModuleNotFound(mod_name.clone()));
        }
    }

    // For `--check`, also load qualified export target modules so unused qualified exports are
    // accurately verified.
    for target_mod in &checked_qualified_targets {
        if !seen_root_modules.contains(target_mod)
            && !module_archives.contains_key(target_mod)
            && module_index
                .get_module(target_mod)
                .is_some_and(|d| d.is_system)
        {
            jimage_modules_to_load.insert(target_mod.clone());
        }
    }

    // Load requested system modules from JImage in a single pass.
    if !jimage_modules_to_load.is_empty()
        && let Some(image) = &jimage
    {
        let mut loaded_sys =
            load_jimage_module_classes(image, &jimage_modules_to_load, &module_index);
        for mod_name in &jimage_modules_to_load {
            if let Some(mut archive) = loaded_sys.remove(mod_name) {
                archive.is_root = root_jimage_modules.contains(mod_name);
                archives.push(archive);
            }
        }
    } else if !jimage_modules_to_load.is_empty() {
        // Fallback when running without a mounted JImage: emit descriptor-only module archive.
        for mod_name in &jimage_modules_to_load {
            if let Some(desc) = module_index.get_module(mod_name) {
                archives.push(ArchiveInput {
                    name: desc.name.clone(),
                    path: desc.location.clone(),
                    is_root: root_jimage_modules.contains(mod_name),
                    is_module: true,
                    automatic_module_name: None,
                    classes: Vec::new(),
                    service_providers: BTreeMap::new(),
                    module_descriptor: Some(desc.clone()),
                });
            }
        }
    }

    // 4. Attach remaining non-root application module-path archives.
    for (_, mut mod_archive) in module_archives {
        mod_archive.is_root = false;
        archives.push(mod_archive);
    }

    // 5. Load classpath entries as non-root archives (preserving order).
    for cp_entry in &config.class_path {
        if !cp_entry.exists() {
            continue;
        }
        let mut archive = load_single_archive(cp_entry, config.multi_release, false)?;
        archive.is_root = false;
        archives.push(archive);
    }

    Ok(LoadedEnvironment {
        module_index,
        archives,
        warnings,
    })
}

fn load_system_modules(explicit_system: Option<&str>) -> Result<(ModuleIndex, Option<Image>)> {
    if explicit_system == Some("none") {
        return Ok((ModuleIndex::empty(), None));
    }

    let system_home = resolve_system_home(explicit_system)?;
    let Some(home) = system_home else {
        // No local JDK installation available (e.g., WASM sandbox): use built-in JDK tables.
        return Ok((ModuleIndex::builtin_jdk(), None));
    };

    let modules_path = home.join("lib").join("modules");
    if modules_path.is_file() {
        let image = Image::from_file(&modules_path).map_err(|e| {
            Error::Archive(format!(
                "failed to open system modules image {}: {e}",
                modules_path.display()
            ))
        })?;
        let index = build_module_index_from_jimage(&image)?;
        return Ok((index, Some(image)));
    }

    // Fallback: built-in JDK index if JImage is absent (e.g., JDK 8 rt.jar layout).
    Ok((ModuleIndex::builtin_jdk(), None))
}

fn build_module_index_from_jimage(image: &Image) -> Result<ModuleIndex> {
    let mut index = ModuleIndex::empty();
    let module_names = image
        .module_names()
        .map_err(|e| Error::Archive(format!("failed to list JImage modules: {e}")))?;

    for mod_name in module_names {
        let resource_path = format!("/{mod_name}/module-info.class");
        let Ok(resource) = image.get_resource(&resource_path) else {
            continue;
        };
        let Ok(cf) = ClassFile::from_slice(resource.data()) else {
            continue;
        };
        if let Ok(Some(mut desc)) = ModuleDescriptor::from_class_file(&cf) {
            desc.is_system = true;
            desc.location = Some(format!("jrt:/{}", desc.name));
            index.register_module(desc);
        }
    }

    Ok(index)
}

fn load_jimage_module_classes(
    image: &Image,
    wanted_modules: &BTreeSet<String>,
    module_index: &ModuleIndex,
) -> BTreeMap<String, ArchiveInput> {
    let mut per_module: BTreeMap<String, Vec<ExtractedClass>> = BTreeMap::new();
    for mod_name in wanted_modules {
        per_module.insert(mod_name.clone(), Vec::new());
    }

    for resource_res in image {
        let Ok(resource) = resource_res else {
            continue;
        };
        let module = resource.module();
        if !wanted_modules.contains(module) {
            continue;
        }
        if resource.extension() != "class" || resource.base() == "module-info" {
            continue;
        }
        if let Ok(cls) = extract_bytes(resource.data())
            && !cls.is_module_info
            && let Some(bucket) = per_module.get_mut(module)
        {
            bucket.push(cls);
        }
    }

    let mut out = BTreeMap::new();
    for (mod_name, classes) in per_module {
        let desc = module_index.get_module(&mod_name).cloned();
        let location = desc
            .as_ref()
            .and_then(|d| d.location.clone())
            .or_else(|| Some(format!("jrt:/{mod_name}")));
        out.insert(
            mod_name.clone(),
            ArchiveInput {
                name: mod_name,
                path: location,
                is_root: false,
                is_module: true,
                automatic_module_name: None,
                classes,
                service_providers: BTreeMap::new(),
                module_descriptor: desc,
            },
        );
    }

    out
}

fn load_module_path_entry(
    entry: &Path,
    multi_release: MultiReleaseOption,
    is_upgrade: bool,
    module_index: &mut ModuleIndex,
    module_archives: &mut BTreeMap<String, ArchiveInput>,
) -> Result<()> {
    if !entry.exists() {
        return Ok(());
    }

    if entry.is_file() {
        let mut archive = load_single_archive(entry, multi_release, false)?;
        register_module_archive(&mut archive, is_upgrade, module_index, module_archives);
        return Ok(());
    }

    if entry.is_dir() {
        // Exploded module directory if it directly contains `module-info.class`.
        if entry.join("module-info.class").is_file() {
            let mut archive = load_single_archive(entry, multi_release, false)?;
            register_module_archive(&mut archive, is_upgrade, module_index, module_archives);
            return Ok(());
        }

        // Otherwise, scan child JARs, JMODs, and exploded module directories.
        let mut children: Vec<PathBuf> = fs::read_dir(entry)?
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children {
            if child.is_file() {
                let ext = child.extension().and_then(|s| s.to_str()).unwrap_or("");
                if ext.eq_ignore_ascii_case("jar") || ext.eq_ignore_ascii_case("jmod") {
                    let mut archive = load_single_archive(&child, multi_release, false)?;
                    register_module_archive(
                        &mut archive,
                        is_upgrade,
                        module_index,
                        module_archives,
                    );
                }
            } else if child.is_dir() && child.join("module-info.class").is_file() {
                let mut archive = load_single_archive(&child, multi_release, false)?;
                register_module_archive(&mut archive, is_upgrade, module_index, module_archives);
            }
        }
    }
    Ok(())
}

fn register_module_archive(
    archive: &mut ArchiveInput,
    is_upgrade: bool,
    module_index: &mut ModuleIndex,
    module_archives: &mut BTreeMap<String, ArchiveInput>,
) {
    let mod_name = if let Some(desc) = &mut archive.module_descriptor {
        for cls in &archive.classes {
            if !cls.package_name.is_empty() {
                desc.packages.insert(cls.package_name.clone());
            }
        }
        if is_upgrade {
            desc.is_system = true;
        }
        module_index.register_module(desc.clone());
        desc.name.clone()
    } else {
        // Automatic module on `--module-path`.
        let derived = crate::module_info::derive_automatic_module_name(
            &archive.name,
            archive.automatic_module_name.as_deref(),
        );
        let mut packages = BTreeSet::new();
        let mut exports = Vec::new();
        for cls in &archive.classes {
            if !cls.package_name.is_empty() && packages.insert(cls.package_name.clone()) {
                exports.push(crate::module_info::ModuleExport {
                    package: cls.package_name.clone(),
                    targets: Vec::new(),
                });
            }
        }
        let desc = ModuleDescriptor {
            name: derived.clone(),
            is_open: true,
            version: None,
            requires: Vec::new(),
            exports,
            opens: Vec::new(),
            uses: Vec::new(),
            provides: Vec::new(),
            packages,
            main_class: None,
            is_system: is_upgrade,
            location: archive.path.clone(),
        };
        module_index.register_module(desc.clone());
        archive.module_descriptor = Some(desc);
        derived
    };
    archive.is_module = true;
    archive.name.clone_from(&mod_name);
    if is_upgrade || !module_archives.contains_key(&mod_name) {
        module_archives.insert(mod_name, archive.clone());
    }
}

fn load_single_archive(
    path: &Path,
    multi_release: MultiReleaseOption,
    is_root: bool,
) -> Result<ArchiveInput> {
    if path.is_dir() {
        return load_directory_archive(path, is_root);
    }

    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("class") {
        return load_class_file_archive(path, is_root);
    }
    if ext.eq_ignore_ascii_case("jmod") {
        return load_jmod_archive(path, is_root);
    }
    load_jar_archive(path, multi_release, is_root)
}

fn load_class_file_archive(path: &Path, is_root: bool) -> Result<ArchiveInput> {
    let bytes = fs::read(path)?;
    let cls = extract_bytes(&bytes)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown.class")
        .to_string();
    let (classes, module_descriptor) = if cls.is_module_info {
        (Vec::new(), cls.module_descriptor)
    } else {
        (vec![cls], None)
    };
    Ok(ArchiveInput {
        name: file_name,
        path: Some(path.display().to_string()),
        is_root,
        is_module: module_descriptor.is_some(),
        automatic_module_name: None,
        classes,
        service_providers: BTreeMap::new(),
        module_descriptor,
    })
}

fn load_directory_archive(dir: &Path, is_root: bool) -> Result<ArchiveInput> {
    let mut class_files = Vec::new();
    collect_dir_classes(dir, &mut class_files)?;
    class_files.sort();

    let mut classes = Vec::new();
    let mut module_descriptor = None;
    let mut service_providers: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for class_path in class_files {
        let bytes = fs::read(&class_path)?;
        let cls = extract_bytes(&bytes)?;
        if cls.is_module_info {
            let mut desc = cls.module_descriptor;
            if let Some(d) = &mut desc {
                let abs = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
                d.location = Some(path_to_file_uri(&abs, true));
            }
            module_descriptor = desc;
        } else {
            classes.push(cls);
        }
    }

    let services_dir = dir.join("META-INF").join("services");
    if services_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&services_dir)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Some(service_name) = p.file_name().and_then(|n| n.to_str())
                && let Ok(content) = fs::read_to_string(&p)
            {
                let providers = parse_service_provider_file(&content);
                if !providers.is_empty() {
                    service_providers.insert(service_name.to_string(), providers);
                }
            }
        }
    }

    let dir_name = module_descriptor.as_ref().map_or_else(
        || {
            dir.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(".")
                .to_string()
        },
        |d| d.name.clone(),
    );

    Ok(ArchiveInput {
        name: dir_name,
        path: Some(dir.display().to_string()),
        is_root,
        is_module: module_descriptor.is_some(),
        automatic_module_name: None,
        classes,
        service_providers,
        module_descriptor,
    })
}

fn collect_dir_classes(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_dir_classes(&path, out)?;
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("class"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn load_jmod_archive(path: &Path, is_root: bool) -> Result<ArchiveInput> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(file)
        .map_err(|e| Error::Archive(format!("failed to read {}: {e}", path.display())))?;

    let mut classes = Vec::new();
    let mut module_descriptor = None;

    for idx in 0..zip.len() {
        let mut entry = zip.by_index(idx).map_err(|e| {
            Error::Archive(format!("failed to read entry in {}: {e}", path.display()))
        })?;
        let Ok(name) = entry.name() else {
            continue;
        };
        let name = name.into_owned();
        if let Some(rel) = name.strip_prefix("classes/")
            && Path::new(rel)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
        {
            let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
            entry.read_to_end(&mut bytes)?;
            let cls = extract_bytes(&bytes)?;
            if cls.is_module_info {
                let mut desc = cls.module_descriptor;
                if let Some(d) = &mut desc {
                    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                    d.location = Some(path_to_file_uri(&abs, false));
                }
                module_descriptor = desc;
            } else {
                classes.push(cls);
            }
        }
    }

    let archive_name = module_descriptor.as_ref().map_or_else(
        || {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("module.jmod")
                .to_string()
        },
        |d| d.name.clone(),
    );

    Ok(ArchiveInput {
        name: archive_name,
        path: Some(path.display().to_string()),
        is_root,
        is_module: module_descriptor.is_some(),
        automatic_module_name: None,
        classes,
        service_providers: BTreeMap::new(),
        module_descriptor,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "loads JAR entries with multi-release version overlay, manifest, and service providers"
)]
fn load_jar_archive(
    path: &Path,
    multi_release: MultiReleaseOption,
    is_root: bool,
) -> Result<ArchiveInput> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(file)
        .map_err(|e| Error::Archive(format!("failed to read {}: {e}", path.display())))?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive.jar")
        .to_string();

    // Inspect MANIFEST.MF for `Multi-Release` and `Automatic-Module-Name`.
    let (is_multi_release, automatic_module_name) = read_jar_manifest(&mut zip);

    if is_multi_release && multi_release == MultiReleaseOption::Unset {
        return Err(Error::MultiReleaseRequired(file_name));
    }

    // Collect base class entries, versioned overlays (when multi-release), and service files.
    let mut selected_classes: BTreeMap<String, (u16, Vec<u8>)> = BTreeMap::new();
    let mut service_providers: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for idx in 0..zip.len() {
        let mut entry = zip.by_index(idx).map_err(|e| {
            Error::Archive(format!("failed to read entry in {}: {e}", path.display()))
        })?;
        if entry.is_dir() {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        let name = name.into_owned();

        if let Some(service_name) = name.strip_prefix("META-INF/services/") {
            if !service_name.is_empty() && !service_name.contains('/') {
                let mut text = String::new();
                if entry.read_to_string(&mut text).is_ok() {
                    let providers = parse_service_provider_file(&text);
                    if !providers.is_empty() {
                        service_providers.insert(service_name.to_string(), providers);
                    }
                }
            }
            continue;
        }

        if !Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
        {
            continue;
        }

        if let Some(version_rest) = name.strip_prefix("META-INF/versions/") {
            if !is_multi_release {
                continue;
            }
            let MultiReleaseOption::Version(target_version) = multi_release else {
                continue;
            };
            let Some((ver_str, rel_class)) = version_rest.split_once('/') else {
                continue;
            };
            let Ok(entry_version) = ver_str.parse::<u16>() else {
                continue;
            };
            if entry_version < JAVA_9.java()
                || entry_version > target_version
                || rel_class.is_empty()
            {
                continue;
            }
            let replace = selected_classes
                .get(rel_class)
                .is_none_or(|(prev_ver, _)| entry_version >= *prev_ver);
            if replace {
                let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                entry.read_to_end(&mut bytes)?;
                selected_classes.insert(rel_class.to_string(), (entry_version, bytes));
            }
        } else if !name.starts_with("META-INF/") {
            let replace = !selected_classes.contains_key(&name);
            if replace {
                let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                entry.read_to_end(&mut bytes)?;
                selected_classes.insert(name, (0, bytes));
            }
        }
    }

    let mut classes = Vec::with_capacity(selected_classes.len());
    let mut module_descriptor = None;

    for (_rel, (_ver, bytes)) in selected_classes {
        let cls = extract_bytes(&bytes)?;
        if cls.is_module_info {
            let mut desc = cls.module_descriptor;
            if let Some(d) = &mut desc {
                let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                d.location = Some(path_to_file_uri(&abs, false));
            }
            module_descriptor = desc;
        } else {
            classes.push(cls);
        }
    }

    let archive_name = module_descriptor
        .as_ref()
        .map_or(file_name, |d| d.name.clone());

    Ok(ArchiveInput {
        name: archive_name,
        path: Some(path.display().to_string()),
        is_root,
        is_module: module_descriptor.is_some(),
        automatic_module_name,
        classes,
        service_providers,
        module_descriptor,
    })
}

fn read_jar_manifest(zip: &mut ZipArchive<File>) -> (bool, Option<String>) {
    let Ok(mut manifest) = zip.by_name("META-INF/MANIFEST.MF") else {
        return (false, None);
    };
    let mut text = String::new();
    if manifest.read_to_string(&mut text).is_err() {
        return (false, None);
    }

    // Unfold RFC 822 / JAR manifest continuation lines (lines starting with a single space).
    let mut unfolded: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(cont) = line.strip_prefix(' ') {
            if let Some(last) = unfolded.last_mut() {
                last.push_str(cont);
            }
        } else {
            unfolded.push(line.to_string());
        }
    }

    let mut is_multi_release = false;
    let mut automatic_module_name = None;
    for line in unfolded {
        if let Some((key, value)) = line.split_once(':') {
            let k = key.trim();
            let v = value.trim();
            if k.eq_ignore_ascii_case("Multi-Release") && v.eq_ignore_ascii_case("true") {
                is_multi_release = true;
            } else if k.eq_ignore_ascii_case("Automatic-Module-Name") && !v.is_empty() {
                automatic_module_name = Some(v.to_string());
            }
        }
    }
    (is_multi_release, automatic_module_name)
}

fn parse_service_provider_file(content: &str) -> Vec<String> {
    let mut providers = Vec::new();
    for line in content.lines() {
        let stripped = line.split('#').next().unwrap_or("").trim();
        if !stripped.is_empty() {
            providers.push(stripped.to_string());
        }
    }
    providers
}

fn path_to_file_uri(path: &Path, trailing_slash: bool) -> String {
    let raw = path.display().to_string().replace('\\', "/");
    let prefix = if raw.starts_with('/') {
        "file://"
    } else {
        "file:///"
    };
    if trailing_slash && !raw.ends_with('/') {
        format!("{prefix}{raw}/")
    } else {
        format!("{prefix}{raw}")
    }
}

fn resolve_system_home(explicit: Option<&str>) -> Result<Option<PathBuf>> {
    if let Some(spec) = explicit {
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
