//! JPMS `module-info.class` description, rewriting, automatic module derivation, and
//! `--hash-modules` computation.

use crate::error::{Error, Result};
use crate::manifest::{MANIFEST_ENTRY_NAME, Manifest};
use regex::Regex;
use ristretto_classfile::attributes::{
    Attribute, ModuleAccessFlags, ModuleAttribute, RequiresFlags,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_9};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf, absolute};
use zip::ZipArchive;

/// Standard `module-info.class` entry name at the root of a modular JAR.
pub const MODULE_INFO_ENTRY_NAME: &str = "module-info.class";

const ATTR_MODULE_RESOLUTION: &str = "ModuleResolution";
const ATTR_MODULE_HASHES: &str = "ModuleHashes";
const HASH_ALGORITHM_SHA256: &str = "SHA-256";

/// Resolution warning hint recorded in the `ModuleResolution` classfile attribute
/// (`--warn-if-resolved`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WarnIfResolved {
    /// `WARN_DEPRECATED` (`0x0002`).
    Deprecated,
    /// `WARN_DEPRECATED_FOR_REMOVAL` (`0x0004`).
    DeprecatedForRemoval,
    /// `WARN_INCUBATING` (`0x0008`).
    Incubating,
}

impl WarnIfResolved {
    /// Parse an `OpenJDK` `--warn-if-resolved` option value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if `value` is not one of `deprecated`,
    /// `deprecated-for-removal`, or `incubating`.
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "deprecated" => Ok(Self::Deprecated),
            "deprecated-for-removal" => Ok(Self::DeprecatedForRemoval),
            "incubating" => Ok(Self::Incubating),
            other => Err(Error::InvalidOption(format!(
                "invalid value for --warn-if-resolved: {other}"
            ))),
        }
    }

    const fn to_bits(self) -> u16 {
        match self {
            Self::Deprecated => 0x0002,
            Self::DeprecatedForRemoval => 0x0004,
            Self::Incubating => 0x0008,
        }
    }
}

/// Flags recorded in the JDK `ModuleResolution` attribute of `module-info.class`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModuleResolutionFlags {
    /// `DO_NOT_RESOLVE_BY_DEFAULT` (`0x0001`).
    pub do_not_resolve_by_default: bool,
    /// Optional warning hint if the module is resolved.
    pub warn_if_resolved: Option<WarnIfResolved>,
}

impl ModuleResolutionFlags {
    /// Return `true` if no resolution flags are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.do_not_resolve_by_default && self.warn_if_resolved.is_none()
    }

    /// Encode into the 16-bit big-endian mask stored in `ModuleResolution`.
    #[must_use]
    pub fn to_bits(&self) -> u16 {
        let mut bits = 0u16;
        if self.do_not_resolve_by_default {
            bits |= 0x0001;
        }
        if let Some(warn) = self.warn_if_resolved {
            bits |= warn.to_bits();
        }
        bits
    }

    /// Decode from the 16-bit mask stored in `ModuleResolution`.
    #[must_use]
    pub fn from_bits(bits: u16) -> Self {
        let do_not_resolve_by_default = (bits & 0x0001) != 0;
        let warn_if_resolved = if (bits & 0x0002) != 0 {
            Some(WarnIfResolved::Deprecated)
        } else if (bits & 0x0004) != 0 {
            Some(WarnIfResolved::DeprecatedForRemoval)
        } else if (bits & 0x0008) != 0 {
            Some(WarnIfResolved::Incubating)
        } else {
            None
        };
        Self {
            do_not_resolve_by_default,
            warn_if_resolved,
        }
    }
}

/// A `requires` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "directly models the four JVMS RequiresFlags bits"
)]
pub struct ModuleRequire {
    /// Required module name.
    pub module: String,
    /// Optional compiled version string.
    pub version: Option<String>,
    /// `requires transitive`.
    pub transitive: bool,
    /// `requires static`.
    pub is_static: bool,
    /// `ACC_MANDATED` (e.g. `java.base`).
    pub mandated: bool,
    /// `ACC_SYNTHETIC`.
    pub synthetic: bool,
}

/// An `exports` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleExport {
    /// Exported package name in dot notation (e.g. `com.example.api`).
    pub package: String,
    /// Target module names for qualified exports (empty for unqualified exports).
    pub targets: Vec<String>,
}

/// An `opens` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleOpen {
    /// Opened package name in dot notation.
    pub package: String,
    /// Target module names for qualified opens (empty for unqualified opens).
    pub targets: Vec<String>,
}

/// A `provides ... with ...` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleProvide {
    /// Service interface name in dot notation.
    pub service: String,
    /// Service provider class names in dot notation.
    pub providers: Vec<String>,
}

/// Module hashes stored in the JDK `ModuleHashes` attribute.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleHashes {
    /// Hash algorithm name (typically `"SHA-256"`).
    pub algorithm: String,
    /// Map of dependent module name to raw digest bytes.
    pub hashes: BTreeMap<String, Vec<u8>>,
}

impl ModuleHashes {
    /// Format a module's hash bytes as lowercase hexadecimal.
    #[must_use]
    pub fn hex_digest(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }
}

/// Structured description of a modular or automatic JAR (produced by `jar --describe-module`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleDescription {
    /// Module name.
    pub name: String,
    /// Optional module version.
    pub version: Option<String>,
    /// Whether this is an `open` module.
    pub open: bool,
    /// Whether this descriptor was derived as an automatic module (no `module-info.class`).
    pub automatic: bool,
    /// Optional archive location URI (e.g. `jar:file:///.../app.jar!/module-info.class`).
    pub location: Option<String>,
    /// `requires` directives.
    pub requires: Vec<ModuleRequire>,
    /// `exports` directives.
    pub exports: Vec<ModuleExport>,
    /// `opens` directives.
    pub opens: Vec<ModuleOpen>,
    /// `uses` service types.
    pub uses: Vec<String>,
    /// `provides` directives.
    pub provides: Vec<ModuleProvide>,
    /// Concealed packages (packages in the archive not exported or opened).
    pub contains: Vec<String>,
    /// Main class in dot notation (`ModuleMainClass` or `Main-Class` manifest header).
    pub main_class: Option<String>,
    /// Recorded hashes of dependent modules (`ModuleHashes` attribute).
    pub hashes: Option<ModuleHashes>,
    /// Resolution flags (`ModuleResolution` attribute).
    pub resolution: ModuleResolutionFlags,
}

impl ModuleDescription {
    /// Format this module description identically to `OpenJDK` `jar --describe-module`.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "formats every JPMS directive section in exact OpenJDK 25 output order"
    )]
    pub fn format_openjdk(&self) -> String {
        let mut out = String::new();
        if self.automatic {
            out.push_str("No module descriptor found. Derived automatic module.\n\n");
            out.push_str(&self.name);
            if let Some(version) = &self.version {
                let _ = write!(out, "@{version}");
            }
            out.push_str(" automatic\n");
            out.push_str("requires java.base mandated\n");
            let mut contains = self.contains.clone();
            contains.sort();
            for pkg in contains {
                let _ = writeln!(out, "contains {pkg}");
            }
            if let Some(main_class) = &self.main_class {
                let _ = writeln!(out, "main-class {main_class}");
            }
            out.push('\n');
            return out;
        }

        out.push_str(&self.name);
        if let Some(version) = &self.version {
            let _ = write!(out, "@{version}");
        }
        if let Some(location) = &self.location {
            let _ = write!(out, " {location}");
        }
        if self.open {
            out.push_str(" open");
        }
        out.push('\n');

        // Unqualified exports (sorted by package)
        let mut unqual_exports: Vec<&str> = self
            .exports
            .iter()
            .filter(|e| e.targets.is_empty())
            .map(|e| e.package.as_str())
            .collect();
        unqual_exports.sort_unstable();
        for pkg in unqual_exports {
            let _ = writeln!(out, "exports {pkg}");
        }

        // Requires (sorted by module name)
        let mut requires = self.requires.clone();
        requires.sort_by(|a, b| a.module.cmp(&b.module));
        for req in requires {
            let _ = write!(out, "requires {}", req.module);
            if req.transitive {
                out.push_str(" transitive");
            }
            if req.is_static {
                out.push_str(" static");
            }
            if req.mandated {
                out.push_str(" mandated");
            }
            if req.synthetic {
                out.push_str(" synthetic");
            }
            out.push('\n');
        }

        // Uses (sorted)
        let mut uses = self.uses.clone();
        uses.sort();
        for service in uses {
            let _ = writeln!(out, "uses {service}");
        }

        // Provides (sorted by service)
        let mut provides = self.provides.clone();
        provides.sort_by(|a, b| a.service.cmp(&b.service));
        for prov in provides {
            let mut impls = prov.providers;
            impls.sort();
            let _ = writeln!(out, "provides {} with {}", prov.service, impls.join(" "));
        }

        // Qualified exports (sorted by package)
        let mut qual_exports: Vec<&ModuleExport> = self
            .exports
            .iter()
            .filter(|e| !e.targets.is_empty())
            .collect();
        qual_exports.sort_by(|a, b| a.package.cmp(&b.package));
        for exp in qual_exports {
            let mut targets = exp.targets.clone();
            targets.sort();
            let _ = writeln!(
                out,
                "qualified exports {} to {}",
                exp.package,
                targets.join(" ")
            );
        }

        // Unqualified opens (sorted)
        let mut unqual_opens: Vec<&str> = self
            .opens
            .iter()
            .filter(|o| o.targets.is_empty())
            .map(|o| o.package.as_str())
            .collect();
        unqual_opens.sort_unstable();
        for pkg in unqual_opens {
            let _ = writeln!(out, "opens {pkg}");
        }

        // Qualified opens (sorted by package)
        let mut qual_opens: Vec<&ModuleOpen> = self
            .opens
            .iter()
            .filter(|o| !o.targets.is_empty())
            .collect();
        qual_opens.sort_by(|a, b| a.package.cmp(&b.package));
        for open in qual_opens {
            let mut targets = open.targets.clone();
            targets.sort();
            let _ = writeln!(
                out,
                "qualified opens {} to {}",
                open.package,
                targets.join(" ")
            );
        }

        // Concealed packages (sorted)
        let mut contains = self.contains.clone();
        contains.sort();
        for pkg in contains {
            let _ = writeln!(out, "contains {pkg}");
        }

        // Main class
        if let Some(main_class) = &self.main_class {
            let _ = writeln!(out, "main-class {main_class}");
        }

        // Module hashes
        if let Some(hashes) = &self.hashes {
            for (module_name, digest) in &hashes.hashes {
                let _ = writeln!(
                    out,
                    "hashes {} {} {}",
                    module_name,
                    hashes.algorithm,
                    ModuleHashes::hex_digest(digest)
                );
            }
        }

        out.push('\n');
        out
    }
}

/// Updates applied to `module-info.class` during JAR creation or update.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModuleInfoUpdates {
    /// Optional module version (`--module-version`).
    pub version: Option<String>,
    /// Optional main class in dot or internal notation (`--main-class` / `-e`).
    pub main_class: Option<String>,
    /// Packages present in the archive (dot or internal slash form) for `ModulePackages`.
    pub packages: BTreeSet<String>,
    /// Resolution flags (`--do-not-resolve-by-default`, `--warn-if-resolved`).
    pub resolution: ModuleResolutionFlags,
    /// Optional computed hashes of dependent modules (`--hash-modules`).
    pub hashes: Option<ModuleHashes>,
}

/// Describe the module in a JAR file on disk (supports `--release <N>` for multi-release JARs).
///
/// # Errors
///
/// Returns an error if the file cannot be read, is not a valid ZIP/JAR archive, or has a corrupt
/// `module-info.class` or invalid automatic module name.
pub fn describe_module(path: &Path, release: Option<u16>) -> Result<ModuleDescription> {
    let bytes = fs::read(path)?;
    let file_url = path_to_file_url(path);
    let filename = path.file_name().and_then(|n| n.to_str());
    describe_module_bytes(&bytes, Some(&file_url), filename, release)
}

/// Describe the module in raw JAR bytes.
///
/// `archive_file_url` is an optional `file:///...` URL used to format the `jar:file:///...!`
/// location header when present (omitted when reading from stdin).
///
/// # Errors
///
/// Returns an error if `bytes` is not a valid ZIP/JAR archive or contains an invalid
/// `module-info.class` or automatic module name.
pub fn describe_module_bytes(
    bytes: &[u8],
    archive_file_url: Option<&str>,
    archive_filename: Option<&str>,
    release: Option<u16>,
) -> Result<ModuleDescription> {
    ModuleArchive::open(bytes)?.describe(archive_file_url, archive_filename, release)
}

pub(crate) struct ModuleArchive<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    // Index by Java release. Zero identifies the root descriptor.
    descriptors: BTreeMap<u16, usize>,
}

impl<'a> ModuleArchive<'a> {
    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self> {
        let archive = ZipArchive::new(Cursor::new(bytes))?;
        let mut descriptors = BTreeMap::new();
        for index in 0..archive.len() {
            let Some(Ok(name)) = archive.name_for_index(index) else {
                continue;
            };
            if name == MODULE_INFO_ENTRY_NAME {
                descriptors.insert(0, index);
            } else if let Some((version, MODULE_INFO_ENTRY_NAME)) = name
                .strip_prefix("META-INF/versions/")
                .and_then(|path| path.split_once('/'))
                && let Ok(release) = version.parse::<u16>()
                && release >= JAVA_9.java()
            {
                descriptors.insert(release, index);
            }
        }
        Ok(Self {
            archive,
            descriptors,
        })
    }

    #[cfg(feature = "cli")]
    pub(crate) fn releases(&self) -> impl Iterator<Item = u16> + '_ {
        self.descriptors.range(1..).map(|(&release, _)| release)
    }

    pub(crate) fn descriptor_index(&self, release: Option<u16>) -> Option<usize> {
        self.descriptors
            .range(..=release.unwrap_or(0))
            .next_back()
            .map(|(_, &index)| index)
    }

    pub(crate) fn describe(
        &mut self,
        archive_file_url: Option<&str>,
        archive_filename: Option<&str>,
        release: Option<u16>,
    ) -> Result<ModuleDescription> {
        let manifest = read_manifest_from_archive(&mut self.archive)?;
        let is_mr = manifest.as_ref().is_some_and(Manifest::is_multi_release);
        let packages = collect_archive_packages(&self.archive, is_mr, release);
        if let Some(index) = self.descriptor_index(release) {
            let mut entry = self.archive.by_index(index)?;
            let name = entry.name()?;
            let location = archive_file_url.map(|url| format!("jar:{url}!/{name}"));
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            return parse_module_info_description(&bytes, location, &packages);
        }

        // No module-info.class: derive automatic module descriptor.
        let (name, version) =
            derive_automatic_module_identity(manifest.as_ref(), archive_filename)?;
        let main_class = manifest
            .as_ref()
            .and_then(Manifest::main_class)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(ModuleDescription {
            name,
            version,
            open: false,
            automatic: true,
            location: None,
            requires: vec![ModuleRequire {
                module: "java.base".to_string(),
                version: None,
                transitive: false,
                is_static: false,
                mandated: true,
                synthetic: false,
            }],
            exports: Vec::new(),
            opens: Vec::new(),
            uses: Vec::new(),
            provides: Vec::new(),
            contains: packages.into_iter().collect(),
            main_class,
            hashes: None,
            resolution: ModuleResolutionFlags::default(),
        })
    }
}

/// Parse a `module-info.class` byte slice into a [`ModuleDescription`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] or [`Error::InvalidModule`] if the bytes are not a valid
/// `module-info.class`.
#[expect(
    clippy::too_many_lines,
    reason = "extracts all JVMS Module, ModulePackages, ModuleMainClass, ModuleResolution, and ModuleHashes attributes"
)]
pub fn parse_module_info_description(
    bytes: &[u8],
    location: Option<String>,
    archive_packages: &BTreeSet<String>,
) -> Result<ModuleDescription> {
    let class_file = ClassFile::from_slice(bytes)?;
    if !class_file.access_flags.contains(ClassAccessFlags::MODULE) {
        return Err(Error::InvalidModule(
            "module-info.class does not have ACC_MODULE flag".to_string(),
        ));
    }

    let cp = &class_file.constant_pool;
    let module_attr = class_file
        .attributes
        .iter()
        .find_map(|attr| match attr {
            Attribute::Module { module, .. } => Some(module.as_ref()),
            _ => None,
        })
        .ok_or_else(|| {
            Error::InvalidModule("module-info.class missing Module attribute".to_string())
        })?;

    let name = cp
        .try_get_module(module_attr.module_name_index)?
        .to_string();
    let version = if module_attr.version_index == 0 {
        None
    } else {
        Some(cp.try_get_utf8(module_attr.version_index)?.to_string())
    };
    let open = module_attr.flags.contains(ModuleAccessFlags::OPEN);

    let mut requires = Vec::with_capacity(module_attr.requires.len());
    for req in &module_attr.requires {
        let req_name = cp.try_get_module(req.index)?.to_string();
        let req_ver = if req.version_index == 0 {
            None
        } else {
            Some(cp.try_get_utf8(req.version_index)?.to_string())
        };
        requires.push(ModuleRequire {
            module: req_name,
            version: req_ver,
            transitive: req.flags.contains(RequiresFlags::TRANSITIVE),
            is_static: req.flags.contains(RequiresFlags::STATIC_PHASE),
            mandated: req.flags.contains(RequiresFlags::MANDATED),
            synthetic: req.flags.contains(RequiresFlags::SYNTHETIC),
        });
    }

    let mut exports = Vec::with_capacity(module_attr.exports.len());
    let mut exposed_packages = BTreeSet::new();
    for exp in &module_attr.exports {
        let pkg = internal_to_dot(&cp.try_get_package(exp.index)?.to_string());
        exposed_packages.insert(pkg.clone());
        let mut targets = Vec::with_capacity(exp.to_index.len());
        for &target_idx in &exp.to_index {
            targets.push(cp.try_get_module(target_idx)?.to_string());
        }
        exports.push(ModuleExport {
            package: pkg,
            targets,
        });
    }

    let mut opens = Vec::with_capacity(module_attr.opens.len());
    for op in &module_attr.opens {
        let pkg = internal_to_dot(&cp.try_get_package(op.index)?.to_string());
        exposed_packages.insert(pkg.clone());
        let mut targets = Vec::with_capacity(op.to_index.len());
        for &target_idx in &op.to_index {
            targets.push(cp.try_get_module(target_idx)?.to_string());
        }
        opens.push(ModuleOpen {
            package: pkg,
            targets,
        });
    }

    let mut uses = Vec::with_capacity(module_attr.uses.len());
    for &use_idx in &module_attr.uses {
        uses.push(internal_to_dot(&cp.try_get_class(use_idx)?.to_string()));
    }

    let mut provides = Vec::with_capacity(module_attr.provides.len());
    for prov in &module_attr.provides {
        let service = internal_to_dot(&cp.try_get_class(prov.index)?.to_string());
        let mut impls = Vec::with_capacity(prov.with_index.len());
        for &with_idx in &prov.with_index {
            impls.push(internal_to_dot(&cp.try_get_class(with_idx)?.to_string()));
        }
        provides.push(ModuleProvide {
            service,
            providers: impls,
        });
    }

    let mut all_packages = BTreeSet::new();
    let mut main_class = None;
    let mut hashes = None;
    let mut resolution = ModuleResolutionFlags::default();

    for attr in &class_file.attributes {
        match attr {
            Attribute::ModulePackages {
                package_indexes, ..
            } => {
                for &pkg_idx in package_indexes {
                    all_packages.insert(internal_to_dot(&cp.try_get_package(pkg_idx)?.to_string()));
                }
            }
            Attribute::ModuleMainClass {
                main_class_index, ..
            } => {
                main_class = Some(internal_to_dot(
                    &cp.try_get_class(*main_class_index)?.to_string(),
                ));
            }
            Attribute::Unknown { name_index, info } => {
                if let Ok(attr_name) = cp.try_get_utf8(*name_index) {
                    let attr_name_str = attr_name.to_str_lossy();
                    if attr_name_str == ATTR_MODULE_RESOLUTION {
                        resolution = parse_module_resolution_attr(info)?;
                    } else if attr_name_str == ATTR_MODULE_HASHES {
                        hashes = Some(parse_module_hashes_attr(cp, info)?);
                    }
                }
            }
            _ => {}
        }
    }

    if all_packages.is_empty() {
        all_packages.extend(archive_packages.iter().cloned());
    }
    let contains: Vec<String> = all_packages
        .into_iter()
        .filter(|pkg| !exposed_packages.contains(pkg))
        .collect();

    Ok(ModuleDescription {
        name,
        version,
        open,
        automatic: false,
        location,
        requires,
        exports,
        opens,
        uses,
        provides,
        contains,
        main_class,
        hashes,
        resolution,
    })
}

/// Update `module-info.class` attributes (`Module` version, `ModuleMainClass`, `ModulePackages`,
/// `ModuleResolution`, `ModuleHashes`) and return the re-encoded `.class` bytes.
///
/// # Errors
///
/// Returns an error if `module_info_bytes` is not a valid `module-info.class` or constant pool
/// modification fails.
pub fn update_module_info_bytes(
    module_info_bytes: &[u8],
    updates: &ModuleInfoUpdates,
) -> Result<Vec<u8>> {
    let mut class_file = ClassFile::from_bytes(module_info_bytes)?;
    if !class_file.access_flags.contains(ClassAccessFlags::MODULE) {
        return Err(Error::InvalidModule(
            "module-info.class does not have ACC_MODULE flag".to_string(),
        ));
    }

    // 1. Update Module.version_index if requested.
    if let Some(version) = &updates.version {
        let version_idx = class_file.constant_pool.add_utf8(version)?;
        let module_attr = class_file
            .attributes
            .iter_mut()
            .find_map(|attr| match attr {
                Attribute::Module { module, .. } => Some(module.as_mut()),
                _ => None,
            })
            .ok_or_else(|| {
                Error::InvalidModule("module-info.class missing Module attribute".to_string())
            })?;
        module_attr.version_index = version_idx;
    }

    // 2. Update or add ModuleMainClass if requested.
    if let Some(main_class) = &updates.main_class {
        let internal = dot_to_internal(main_class);
        let main_class_idx = class_file.constant_pool.add_class(&internal)?;
        let name_idx = class_file.constant_pool.add_utf8("ModuleMainClass")?;
        class_file
            .attributes
            .retain(|attr| !matches!(attr, Attribute::ModuleMainClass { .. }));
        class_file.attributes.push(Attribute::ModuleMainClass {
            name_index: name_idx,
            main_class_index: main_class_idx,
        });
    }

    // 3. Compute & update ModulePackages when packages are supplied (merge with exported/opened
    //    packages so ModulePackages is always complete and sorted).
    if !updates.packages.is_empty() {
        let mut all_pkgs: BTreeSet<String> = updates
            .packages
            .iter()
            .map(|p| dot_to_internal(p))
            .collect();

        // Also include packages already declared in exports/opens in Module attribute.
        if let Some(module_attr) = class_file.attributes.iter().find_map(|attr| match attr {
            Attribute::Module { module, .. } => Some(module.as_ref()),
            _ => None,
        }) {
            for exp in &module_attr.exports {
                if let Ok(pkg) = class_file.constant_pool.try_get_package(exp.index) {
                    all_pkgs.insert(pkg.to_string());
                }
            }
            for op in &module_attr.opens {
                if let Ok(pkg) = class_file.constant_pool.try_get_package(op.index) {
                    all_pkgs.insert(pkg.to_string());
                }
            }
        }

        let mut package_indexes = Vec::with_capacity(all_pkgs.len());
        for pkg in all_pkgs {
            package_indexes.push(class_file.constant_pool.add_package(&pkg)?);
        }
        let name_idx = class_file.constant_pool.add_utf8("ModulePackages")?;
        class_file
            .attributes
            .retain(|attr| !matches!(attr, Attribute::ModulePackages { .. }));
        class_file.attributes.push(Attribute::ModulePackages {
            name_index: name_idx,
            package_indexes,
        });
    }

    // 4. Update or add ModuleResolution if any flags are set.
    if !updates.resolution.is_empty() {
        let name_idx = class_file.constant_pool.add_utf8(ATTR_MODULE_RESOLUTION)?;
        retain_non_matching_unknown(&mut class_file, ATTR_MODULE_RESOLUTION);
        let bits = updates.resolution.to_bits();
        class_file.attributes.push(Attribute::Unknown {
            name_index: name_idx,
            info: bits.to_be_bytes().to_vec(),
        });
    }

    // 5. Update or add ModuleHashes if supplied.
    if let Some(hashes) = &updates.hashes {
        let name_idx = class_file.constant_pool.add_utf8(ATTR_MODULE_HASHES)?;
        retain_non_matching_unknown(&mut class_file, ATTR_MODULE_HASHES);
        let info = encode_module_hashes_attr(&mut class_file.constant_pool, hashes)?;
        class_file.attributes.push(Attribute::Unknown {
            name_index: name_idx,
            info,
        });
    }

    let mut encoded = Vec::new();
    class_file.to_bytes(&mut encoded)?;
    Ok(encoded)
}

/// Extract the module name from raw `module-info.class` bytes.
///
/// # Errors
///
/// Returns an error if `bytes` is not a valid `module-info.class`.
pub fn module_name_from_bytes(bytes: &[u8]) -> Result<String> {
    let cf = ClassFile::from_slice(bytes)?;
    let module_attr = cf
        .attributes
        .iter()
        .find_map(|attr| match attr {
            Attribute::Module { module, .. } => Some(module.as_ref()),
            _ => None,
        })
        .ok_or_else(|| {
            Error::InvalidModule("module-info.class missing Module attribute".to_string())
        })?;
    Ok(cf
        .constant_pool
        .try_get_module(module_attr.module_name_index)?
        .to_string())
}

/// Compute SHA-256 `ModuleHashes` for all modules on `module_path` matching `pattern` that
/// directly or indirectly depend on `target_module`.
///
/// Uses the exact `OpenJDK` `ModuleHashes` hash construction: SHA-256 over all archive entry names
/// (sorted lexicographically in UTF-8) concatenated with each entry's uncompressed bytes.
///
/// # Errors
///
/// Returns [`Error::InvalidPattern`] if `pattern` is not a valid regular expression, or an I/O /
/// ZIP / module parsing error if a module on `module_path` cannot be inspected.
pub fn compute_module_hashes(
    target_module: &str,
    pattern: &str,
    module_path: &[PathBuf],
) -> Result<ModuleHashes> {
    let regex = Regex::new(pattern).map_err(|error| Error::InvalidPattern(error.to_string()))?;

    // Discover modular artifacts (JAR/JMOD) across module_path.
    let mut discovered: BTreeMap<String, DiscoveredModule> = BTreeMap::new();
    for entry in module_path {
        if entry.is_dir() {
            for child in fs::read_dir(entry)? {
                let path = child?.path();
                if is_modular_artifact(&path)
                    && let Ok(Some(module)) = inspect_modular_artifact(&path)
                {
                    discovered.entry(module.name.clone()).or_insert(module);
                }
            }
        } else if entry.is_file()
            && is_modular_artifact(entry)
            && let Ok(Some(module)) = inspect_modular_artifact(entry)
        {
            discovered.entry(module.name.clone()).or_insert(module);
        }
    }

    // Build reverse dependency graph: required_module -> [dependent_modules]
    let mut reverse_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (mod_name, info) in &discovered {
        for req in &info.requires {
            reverse_deps
                .entry(req.clone())
                .or_default()
                .push(mod_name.clone());
        }
    }

    // BFS from target_module to find all direct and transitive dependents.
    let mut dependents = BTreeSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(target_module.to_string());
    let mut visited = BTreeSet::new();
    visited.insert(target_module.to_string());

    while let Some(current) = queue.pop_front() {
        if let Some(next_mods) = reverse_deps.get(&current) {
            for dep in next_mods {
                if visited.insert(dep.clone()) {
                    dependents.insert(dep.clone());
                    queue.push_back(dep.clone());
                }
            }
        }
    }

    let mut hashes = BTreeMap::new();
    for dep_name in dependents {
        if !regex.is_match(&dep_name) {
            continue;
        }
        if let Some(module) = discovered.get(&dep_name) {
            let digest = compute_archive_module_hash(&module.path)?;
            hashes.insert(dep_name, digest);
        }
    }

    Ok(ModuleHashes {
        algorithm: HASH_ALGORITHM_SHA256.to_string(),
        hashes,
    })
}

/// Compute the OpenJDK-compatible SHA-256 hash of a modular JAR or JMOD archive on disk.
///
/// # Errors
///
/// Returns an error if the archive cannot be opened or read.
pub fn compute_archive_module_hash(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    compute_archive_module_hash_bytes(&bytes)
}

/// Compute the OpenJDK-compatible SHA-256 hash of raw modular JAR/JMOD archive bytes.
///
/// # Errors
///
/// Returns an error if `bytes` is not a valid ZIP archive.
pub fn compute_archive_module_hash_bytes(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            archive
                .name_for_index(i)
                .and_then(std::result::Result::ok)
                .map(std::borrow::Cow::into_owned)
        })
        .collect();
    names.sort();

    let mut hasher = Sha256::new();
    let mut buf = Vec::new();
    for name in names {
        hasher.update(name.as_bytes());
        buf.clear();
        archive.by_name(&name)?.read_to_end(&mut buf)?;
        hasher.update(&buf);
    }
    Ok(hasher.finalize().to_vec())
}

struct DiscoveredModule {
    name: String,
    requires: Vec<String>,
    path: PathBuf,
}

fn is_modular_artifact(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jar") || ext.eq_ignore_ascii_case("jmod"))
}

fn inspect_modular_artifact(path: &Path) -> Result<Option<DiscoveredModule>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let entry_name = if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jmod"))
    {
        "classes/module-info.class"
    } else {
        MODULE_INFO_ENTRY_NAME
    };

    let Ok(mut entry) = archive.by_name(entry_name) else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    let cf = ClassFile::from_slice(&bytes)?;
    let Some(module_attr) = cf.attributes.iter().find_map(|attr| match attr {
        Attribute::Module { module, .. } => Some(module.as_ref()),
        _ => None,
    }) else {
        return Ok(None);
    };

    let name = cf
        .constant_pool
        .try_get_module(module_attr.module_name_index)?
        .to_string();
    let mut requires = Vec::with_capacity(module_attr.requires.len());
    for req in &module_attr.requires {
        requires.push(cf.constant_pool.try_get_module(req.index)?.to_string());
    }

    Ok(Some(DiscoveredModule {
        name,
        requires,
        path: path.to_path_buf(),
    }))
}

fn retain_non_matching_unknown(class_file: &mut ClassFile<'_>, target_name: &str) {
    let cp = &class_file.constant_pool;
    let keep: Vec<bool> = class_file
        .attributes
        .iter()
        .map(|attr| match attr {
            Attribute::Unknown { name_index, .. } => cp
                .try_get_utf8(*name_index)
                .map_or(true, |n| n.to_str_lossy() != target_name),
            _ => true,
        })
        .collect();
    let mut idx = 0usize;
    class_file.attributes.retain(|_| {
        let should_keep = keep.get(idx).copied().unwrap_or(true);
        idx += 1;
        should_keep
    });
}

fn parse_module_resolution_attr(info: &[u8]) -> Result<ModuleResolutionFlags> {
    let (Some(&hi), Some(&lo)) = (info.first(), info.get(1)) else {
        return Err(Error::InvalidModule(
            "truncated ModuleResolution attribute".to_string(),
        ));
    };
    Ok(ModuleResolutionFlags::from_bits(u16::from_be_bytes([
        hi, lo,
    ])))
}

fn parse_module_hashes_attr(cp: &ConstantPool<'_>, info: &[u8]) -> Result<ModuleHashes> {
    if info.len() < 4 {
        return Err(Error::InvalidModule(
            "truncated ModuleHashes attribute".to_string(),
        ));
    }
    let algo_idx = read_be_u16(info, 0)?;
    let algorithm = cp.try_get_utf8(algo_idx)?.to_string();
    let count = usize::from(read_be_u16(info, 2)?);

    let mut offset = 4usize;
    let mut hashes = BTreeMap::new();
    for _ in 0..count {
        let mod_idx = read_be_u16(info, offset)?;
        offset += 2;
        // OpenJDK encodes module_name_index as CONSTANT_Module_info (tag 19) in JDK 9+;
        // fall back to UTF-8 if an older/custom producer encoded Utf8 directly.
        let mod_name = cp
            .try_get_module(mod_idx)
            .or_else(|_| cp.try_get_utf8(mod_idx))?
            .to_string();
        let hash_len = usize::from(read_be_u16(info, offset)?);
        offset += 2;
        let end = offset.checked_add(hash_len).ok_or_else(|| {
            Error::InvalidModule("overflow in ModuleHashes attribute".to_string())
        })?;
        let digest = info
            .get(offset..end)
            .ok_or_else(|| Error::InvalidModule("truncated hash in ModuleHashes".to_string()))?;
        hashes.insert(mod_name, digest.to_vec());
        offset = end;
    }

    Ok(ModuleHashes { algorithm, hashes })
}

fn encode_module_hashes_attr(cp: &mut ConstantPool<'_>, hashes: &ModuleHashes) -> Result<Vec<u8>> {
    let algo_idx = cp.add_utf8(&hashes.algorithm)?;
    let count = u16::try_from(hashes.hashes.len()).map_err(|_| {
        Error::InvalidModule("too many entries in ModuleHashes attribute".to_string())
    })?;
    let mut info = Vec::new();
    info.extend_from_slice(&algo_idx.to_be_bytes());
    info.extend_from_slice(&count.to_be_bytes());

    for (mod_name, digest) in &hashes.hashes {
        let mod_idx = cp.add_module(mod_name)?;
        let digest_len = u16::try_from(digest.len())
            .map_err(|_| Error::InvalidModule("hash digest too large".to_string()))?;
        info.extend_from_slice(&mod_idx.to_be_bytes());
        info.extend_from_slice(&digest_len.to_be_bytes());
        info.extend_from_slice(digest);
    }

    Ok(info)
}

fn read_be_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let (Some(&hi), Some(&lo)) = (bytes.get(offset), bytes.get(offset + 1)) else {
        return Err(Error::InvalidModule(
            "unexpected end of module attribute".to_string(),
        ));
    };
    Ok(u16::from_be_bytes([hi, lo]))
}

fn read_manifest_from_archive<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<Option<Manifest>> {
    let Ok(mut entry) = archive.by_name(MANIFEST_ENTRY_NAME) else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    Ok(Some(Manifest::from_bytes(&bytes)?))
}

/// Collect all non-root package names (in dot notation) containing `.class` files in the archive.
pub(crate) fn collect_archive_packages<R: Read + std::io::Seek>(
    archive: &ZipArchive<R>,
    is_multi_release: bool,
    release: Option<u16>,
) -> BTreeSet<String> {
    let mut packages = BTreeSet::new();
    for idx in 0..archive.len() {
        let Some(Ok(name)) = archive.name_for_index(idx) else {
            continue;
        };
        if let Some(pkg) = package_from_entry_name(name.as_ref(), is_multi_release, release) {
            packages.insert(pkg);
        }
    }
    packages
}

/// Extract the dot-separated package name of a `.class` entry, honoring `META-INF/versions/<N>/`
/// when multi-release is enabled.
pub(crate) fn package_from_entry_name(
    name: &str,
    is_multi_release: bool,
    release: Option<u16>,
) -> Option<String> {
    let effective = if let Some(rest) = name.strip_prefix("META-INF/versions/") {
        if !is_multi_release {
            return None;
        }
        let (ver_str, inner) = rest.split_once('/')?;
        let ver: u16 = ver_str.parse().ok()?;
        if ver < JAVA_9.java() || release.is_some_and(|max| ver > max) {
            return None;
        }
        inner
    } else if name.starts_with("META-INF/") {
        return None;
    } else {
        name
    };

    #[expect(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "JVM class files in JAR archives always use lowercase .class"
    )]
    let is_class_file = effective.ends_with(".class");
    if !is_class_file || effective == MODULE_INFO_ENTRY_NAME {
        return None;
    }
    let (dir, _) = effective.rsplit_once('/')?;
    if dir.is_empty() {
        return None;
    }
    Some(internal_to_dot(dir))
}

/// Derive an automatic module name and optional version from `MANIFEST.MF` and the JAR filename,
/// following `java.lang.module.ModuleFinder` / JEP 261 rules.
///
/// # Errors
///
/// Returns [`Error::InvalidModule`] if neither `Automatic-Module-Name` nor a valid filename is
/// available, or if the derived name is not a legal Java module name.
pub fn derive_automatic_module_identity(
    manifest: Option<&Manifest>,
    filename: Option<&str>,
) -> Result<(String, Option<String>)> {
    let explicit_name = manifest
        .and_then(Manifest::automatic_module_name)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let version_from_file = filename.and_then(|name| split_jar_stem_and_version(name).1);

    if let Some(auto_name) = explicit_name {
        if !is_valid_module_name(auto_name) {
            return Err(Error::InvalidModule(format!(
                "Invalid Automatic-Module-Name: {auto_name}"
            )));
        }
        return Ok((auto_name.to_string(), version_from_file));
    }

    let Some(archive_name) = filename else {
        return Err(Error::InvalidModule(
            "Unable to derive module descriptor: no module-info.class or filename".to_string(),
        ));
    };

    let (stem, version) = split_jar_stem_and_version(archive_name);
    let cleaned = clean_module_name(&stem);
    if !is_valid_module_name(&cleaned) {
        return Err(Error::InvalidModule(format!(
            "Unable to derive module descriptor for {archive_name}: invalid module name {cleaned}"
        )));
    }
    Ok((cleaned, version))
}

fn split_jar_stem_and_version(filename: &str) -> (String, Option<String>) {
    let base = filename
        .strip_suffix(".jar")
        .or_else(|| filename.strip_suffix(".JAR"))
        .unwrap_or(filename);

    // Match `-(\d+(\.|$))` per JDK ModulePath.deriveModuleDescriptor.
    let bytes = base.as_bytes();
    for idx in 0..bytes.len() {
        if bytes.get(idx) == Some(&b'-') {
            let after = base.get(idx + 1..).unwrap_or("");
            if starts_with_version_digits(after) {
                let stem = base.get(..idx).unwrap_or("").to_string();
                return (stem, Some(after.to_string()));
            }
        }
    }

    (base.to_string(), None)
}

fn starts_with_version_digits(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    matches!(bytes.get(i), None | Some(b'.' | b'-' | b'+'))
}

fn clean_module_name(stem: &str) -> String {
    let mut out = String::with_capacity(stem.len());
    let mut prev_dot = true;
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dot = false;
        } else if !prev_dot {
            out.push('.');
            prev_dot = true;
        }
    }
    while out.ends_with('.') {
        out.pop();
    }
    out
}

/// Validate a dotted Java module name (`ident (. ident)*`, no Java keywords).
#[must_use]
pub fn is_valid_module_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    name.split('.').all(is_valid_java_identifier)
}

fn is_valid_java_identifier(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    if !chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
        return false;
    }
    !matches!(
        ident,
        "abstract"
            | "assert"
            | "boolean"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extends"
            | "final"
            | "finally"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "implements"
            | "import"
            | "instanceof"
            | "int"
            | "interface"
            | "long"
            | "native"
            | "new"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "short"
            | "static"
            | "strictfp"
            | "super"
            | "switch"
            | "synchronized"
            | "this"
            | "throw"
            | "throws"
            | "transient"
            | "try"
            | "void"
            | "volatile"
            | "while"
            | "true"
            | "false"
            | "null"
            | "_"
    )
}

pub(crate) fn internal_to_dot(name: &str) -> String {
    name.replace('/', ".")
}

pub(crate) fn dot_to_internal(name: &str) -> String {
    name.replace('.', "/")
}

pub(crate) fn path_to_file_url(path: &Path) -> String {
    let absolute = absolute(path).ok();
    let path = absolute.as_deref().unwrap_or(path);
    #[cfg(any(unix, windows, target_os = "wasi"))]
    if let Ok(uri) = url::Url::from_file_path(path) {
        return uri.into();
    }
    let segments = path
        .iter()
        .filter(|part| *part != "/")
        .map(|part| {
            url::form_urlencoded::byte_serialize(part.as_encoded_bytes())
                .collect::<String>()
                .replace('+', "%20")
        })
        .collect::<Vec<_>>();
    format!("file:///{}", segments.join("/"))
}

/// Extract the `ModuleAttribute` from raw `module-info.class` bytes (for validation).
pub(crate) fn parse_module_class_file(bytes: &[u8]) -> Result<ClassFile<'static>> {
    let cf = ClassFile::from_bytes(bytes)?;
    if !cf.access_flags.contains(ClassAccessFlags::MODULE) {
        return Err(Error::InvalidModule(
            "module-info.class does not have ACC_MODULE flag".to_string(),
        ));
    }
    if !cf
        .attributes
        .iter()
        .any(|attr| matches!(attr, Attribute::Module { .. }))
    {
        return Err(Error::InvalidModule(
            "module-info.class missing Module attribute".to_string(),
        ));
    }
    Ok(cf)
}

/// Helper to read `ModuleAttribute` reference from a parsed `ClassFile`.
pub(crate) fn find_module_attr<'a>(cf: &'a ClassFile<'_>) -> Option<&'a ModuleAttribute> {
    cf.attributes.iter().find_map(|attr| match attr {
        Attribute::Module { module, .. } => Some(module.as_ref()),
        _ => None,
    })
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit tests assert expected module descriptor behavior"
)]
mod tests {
    use super::*;
    use ristretto_classfile::JAVA_25;

    fn sample_module_info(name: &str) -> Result<Vec<u8>> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("module-info")?;
        let mod_idx = cp.add_module(name)?;
        let base_idx = cp.add_module("java.base")?;
        let attr_name = cp.add_utf8("Module")?;
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class,
            attributes: vec![Attribute::Module {
                name_index: attr_name,
                module: Box::new(ModuleAttribute {
                    module_name_index: mod_idx,
                    flags: ModuleAccessFlags::empty(),
                    version_index: 0,
                    requires: vec![ristretto_classfile::attributes::Requires {
                        index: base_idx,
                        flags: RequiresFlags::MANDATED,
                        version_index: 0,
                    }],
                    exports: vec![],
                    opens: vec![],
                    uses: vec![],
                    provides: vec![],
                }),
            }],
            ..ClassFile::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    #[test]
    fn test_automatic_module_derivation() -> Result<()> {
        let (name, ver) =
            derive_automatic_module_identity(None, Some("foo-bar-1.2.3-SNAPSHOT.jar"))?;
        assert_eq!(name, "foo.bar");
        assert_eq!(ver.as_deref(), Some("1.2.3-SNAPSHOT"));

        let mut mf = Manifest::default_jar();
        mf.set_attribute(crate::manifest::AUTOMATIC_MODULE_NAME, "org.example.custom");
        let (name, ver) = derive_automatic_module_identity(Some(&mf), Some("weird-1.0.jar"))?;
        assert_eq!(name, "org.example.custom");
        assert_eq!(ver.as_deref(), Some("1.0"));
        Ok(())
    }

    #[test]
    fn test_update_module_info_roundtrip() -> Result<()> {
        let base = sample_module_info("com.example.demo")?;
        let mut hashes = BTreeMap::new();
        hashes.insert("com.example.client".to_string(), vec![0xAB; 32]);
        let updates = ModuleInfoUpdates {
            version: Some("2.1.0".to_string()),
            main_class: Some("com.example.demo.Main".to_string()),
            packages: BTreeSet::from([
                "com.example.demo".to_string(),
                "com.example.util".to_string(),
            ]),
            resolution: ModuleResolutionFlags {
                do_not_resolve_by_default: true,
                warn_if_resolved: Some(WarnIfResolved::Incubating),
            },
            hashes: Some(ModuleHashes {
                algorithm: HASH_ALGORITHM_SHA256.to_string(),
                hashes,
            }),
        };

        let encoded_bytes = update_module_info_bytes(&base, &updates)?;
        let desc = parse_module_info_description(&encoded_bytes, None, &BTreeSet::new())?;
        assert_eq!(desc.name, "com.example.demo");
        assert_eq!(desc.version.as_deref(), Some("2.1.0"));
        assert_eq!(desc.main_class.as_deref(), Some("com.example.demo.Main"));
        assert_eq!(
            desc.contains,
            vec![
                "com.example.demo".to_string(),
                "com.example.util".to_string()
            ]
        );
        assert!(desc.resolution.do_not_resolve_by_default);
        assert_eq!(
            desc.resolution.warn_if_resolved,
            Some(WarnIfResolved::Incubating)
        );
        let parsed_hashes = desc
            .hashes
            .as_ref()
            .ok_or_else(|| Error::InvalidModule("missing parsed hashes".to_string()))?;
        assert_eq!(parsed_hashes.algorithm, "SHA-256");
        assert_eq!(
            parsed_hashes.hashes.get("com.example.client"),
            Some(&vec![0xAB; 32])
        );

        let text = desc.format_openjdk();
        assert!(text.contains("com.example.demo@2.1.0\n"));
        assert!(text.contains("requires java.base mandated\n"));
        assert!(text.contains("main-class com.example.demo.Main\n"));
        assert!(text.contains("hashes com.example.client SHA-256 "));
        Ok(())
    }

    fn module_info_with_requires(name: &str, reqs: &[&str]) -> Result<Vec<u8>> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("module-info")?;
        let mod_idx = cp.add_module(name)?;
        let attr_name = cp.add_utf8("Module")?;
        let mut requires = Vec::new();
        for req in reqs {
            let req_idx = cp.add_module(req)?;
            requires.push(ristretto_classfile::attributes::Requires {
                index: req_idx,
                flags: RequiresFlags::empty(),
                version_index: 0,
            });
        }
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class,
            attributes: vec![Attribute::Module {
                name_index: attr_name,
                module: Box::new(ModuleAttribute {
                    module_name_index: mod_idx,
                    flags: ModuleAccessFlags::empty(),
                    version_index: 0,
                    requires,
                    exports: vec![],
                    opens: vec![],
                    uses: vec![],
                    provides: vec![],
                }),
            }],
            ..ClassFile::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    fn class_without_module_attr(with_module_flag: bool) -> Result<Vec<u8>> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("module-info")?;
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: if with_module_flag {
                ClassAccessFlags::MODULE
            } else {
                ClassAccessFlags::PUBLIC
            },
            this_class,
            ..ClassFile::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    #[test]
    fn test_warn_if_resolved_and_resolution_flags() -> Result<()> {
        assert_eq!(
            WarnIfResolved::parse("deprecated")?,
            WarnIfResolved::Deprecated
        );
        assert_eq!(
            WarnIfResolved::parse("deprecated-for-removal")?,
            WarnIfResolved::DeprecatedForRemoval
        );
        assert_eq!(
            WarnIfResolved::parse("incubating")?,
            WarnIfResolved::Incubating
        );
        assert!(matches!(
            WarnIfResolved::parse("unknown"),
            Err(Error::InvalidOption(_))
        ));

        let empty = ModuleResolutionFlags::default();
        assert_eq!(empty.to_bits(), 0);
        assert_eq!(ModuleResolutionFlags::from_bits(0), empty);

        let only_do_not = ModuleResolutionFlags {
            do_not_resolve_by_default: true,
            warn_if_resolved: None,
        };
        assert_eq!(only_do_not.to_bits(), 0x0001);
        assert_eq!(ModuleResolutionFlags::from_bits(0x0001), only_do_not);

        let only_removal = ModuleResolutionFlags {
            do_not_resolve_by_default: false,
            warn_if_resolved: Some(WarnIfResolved::DeprecatedForRemoval),
        };
        assert_eq!(only_removal.to_bits(), 0x0004);
        assert_eq!(ModuleResolutionFlags::from_bits(0x0004), only_removal);
        Ok(())
    }

    #[test]
    fn test_format_openjdk_variants_and_describe_apis() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;

        let auto_desc = ModuleDescription {
            name: "demo.auto".to_string(),
            version: None,
            open: false,
            automatic: true,
            location: None,
            requires: vec![],
            exports: vec![],
            opens: vec![],
            uses: vec![],
            provides: vec![],
            contains: vec!["demo.pkg".to_string()],
            main_class: None,
            hashes: None,
            resolution: ModuleResolutionFlags::default(),
        };
        let auto_text = auto_desc.format_openjdk();
        assert!(auto_text.contains("demo.auto automatic\n"));

        let explicit_desc = ModuleDescription {
            name: "demo.explicit".to_string(),
            version: None,
            open: false,
            automatic: false,
            location: None,
            requires: vec![ModuleRequire {
                module: "java.base".to_string(),
                version: None,
                transitive: false,
                is_static: false,
                mandated: false,
                synthetic: true,
            }],
            exports: vec![],
            opens: vec![],
            uses: vec![],
            provides: vec![],
            contains: vec![],
            main_class: None,
            hashes: None,
            resolution: ModuleResolutionFlags::default(),
        };
        let exp_text = explicit_desc.format_openjdk();
        assert!(exp_text.starts_with("demo.explicit\n"));
        assert!(exp_text.contains("requires java.base synthetic\n"));

        // describe_module & describe_module_bytes on JAR without manifest.
        let jar_path = dir.path().join("plain-lib.jar");
        crate::archive::JarBuilder::new()
            .no_manifest(true)
            .add_bytes("com/plain/App.class", b"x")
            .write_to_file(&jar_path)?;
        let desc_disk = describe_module(&jar_path, None)?;
        assert!(desc_disk.automatic);
        assert_eq!(desc_disk.name, "plain.lib");
        assert_eq!(desc_disk.contains, vec!["com.plain".to_string()]);

        // Non-UTF-8 ZIP entry name ignored by ModuleArchive::open and collect_archive_packages.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("x.txt", opts)?;
            std::io::Write::write_all(&mut zip, b"x")?;
            zip.finish()?;
        }
        let mut raw = cursor.into_inner();
        let cd_sig = [0x50u8, 0x4B, 0x01, 0x02];
        let mut pos = 0usize;
        while pos + 46 <= raw.len() {
            if raw.get(pos..pos + 4) == Some(cd_sig.as_slice()) {
                if let Some(flags) = raw.get_mut(pos + 8..pos + 10) {
                    let f = u16::from_le_bytes([
                        flags.first().copied().unwrap_or(0),
                        flags.get(1).copied().unwrap_or(0),
                    ]) | 0x0800;
                    flags.copy_from_slice(&f.to_le_bytes());
                }
                if let Some(byte) = raw.get_mut(pos + 46) {
                    *byte = 0xFF;
                }
                break;
            }
            pos += 1;
        }
        let desc_non_utf8 = describe_module_bytes(&raw, None, Some("safe.jar"), None)?;
        assert_eq!(desc_non_utf8.name, "safe");

        assert_eq!(package_from_entry_name("/Root.class", false, None), None);
        Ok(())
    }

    #[test]
    fn test_parse_and_update_module_info_errors_and_edge_cases() -> Result<()> {
        let no_flag = class_without_module_attr(false)?;
        let no_attr = class_without_module_attr(true)?;

        assert!(parse_module_info_description(&no_flag, None, &BTreeSet::new()).is_err());
        assert!(parse_module_info_description(&no_attr, None, &BTreeSet::new()).is_err());
        assert!(update_module_info_bytes(&no_flag, &ModuleInfoUpdates::default()).is_err());
        assert!(
            update_module_info_bytes(
                &no_attr,
                &ModuleInfoUpdates {
                    version: Some("1.0".to_string()),
                    ..ModuleInfoUpdates::default()
                },
            )
            .is_err()
        );
        // Updating packages on a class with ACC_MODULE but no Module attribute succeeds cleanly
        // (exercises the None branch of finding Module attribute during package collection).
        let updated_no_attr = update_module_info_bytes(
            &no_attr,
            &ModuleInfoUpdates {
                packages: BTreeSet::from(["com.only".to_string()]),
                ..ModuleInfoUpdates::default()
            },
        )?;
        assert_ne!(updated_no_attr.len(), 0);

        assert!(module_name_from_bytes(&no_attr).is_err());
        assert!(parse_module_class_file(&no_attr).is_err());

        // Parse module-info.class with version_index == 0 and an unrecognized Unknown attribute.
        let base = sample_module_info("com.example.noversion")?;
        let mut cf = ClassFile::from_bytes(&base)?;
        let custom_name = cf.constant_pool.add_utf8("CustomUnknownAttr")?;
        cf.attributes.push(Attribute::Unknown {
            name_index: custom_name,
            info: vec![1, 2],
        });
        let mut with_unknown = Vec::new();
        cf.to_bytes(&mut with_unknown)?;
        let desc = parse_module_info_description(&with_unknown, None, &BTreeSet::new())?;
        assert_eq!(desc.version, None);

        // Update with empty packages skips ModulePackages update.
        let untouched = update_module_info_bytes(&base, &ModuleInfoUpdates::default())?;
        assert_eq!(module_name_from_bytes(&untouched)?, "com.example.noversion");

        // Update a module-info.class whose exports/opens carry invalid CP indexes.
        let mut bad_idx_cf = ClassFile::from_bytes(&base)?;
        if let Some(Attribute::Module { module, .. }) = bad_idx_cf
            .attributes
            .iter_mut()
            .find(|a| matches!(a, Attribute::Module { .. }))
        {
            module
                .exports
                .push(ristretto_classfile::attributes::Exports {
                    index: 0,
                    flags: ristretto_classfile::attributes::ExportsFlags::empty(),
                    to_index: vec![],
                });
            module.opens.push(ristretto_classfile::attributes::Opens {
                index: 0,
                flags: ristretto_classfile::attributes::OpensFlags::empty(),
                to_index: vec![],
            });
        }
        let mut bad_idx_bytes = Vec::new();
        bad_idx_cf.to_bytes(&mut bad_idx_bytes)?;
        let updated_bad_idx = update_module_info_bytes(
            &bad_idx_bytes,
            &ModuleInfoUpdates {
                packages: BTreeSet::from(["com.valid".to_string()]),
                ..ModuleInfoUpdates::default()
            },
        )?;
        assert_ne!(updated_bad_idx.len(), 0);
        Ok(())
    }

    #[test]
    fn test_module_attributes_parsing_and_encoding_edge_cases() -> Result<()> {
        assert!(parse_module_resolution_attr(&[0x00]).is_err());

        let mut cp = ConstantPool::default();
        let algo_idx = cp.add_utf8("SHA-256")?;
        let utf8_mod_idx = cp.add_utf8("legacy.mod")?;

        // Too short (< 4 bytes).
        assert!(parse_module_hashes_attr(&cp, &[0, 1, 2]).is_err());

        // Count = 1 but truncated immediately after header (triggers read_be_u16 error).
        let mut trunc_u16 = Vec::new();
        trunc_u16.extend_from_slice(&algo_idx.to_be_bytes());
        trunc_u16.extend_from_slice(&1u16.to_be_bytes());
        assert!(parse_module_hashes_attr(&cp, &trunc_u16).is_err());

        // Valid UTF-8 fallback for module_name_index.
        let mut utf8_fallback = Vec::new();
        utf8_fallback.extend_from_slice(&algo_idx.to_be_bytes());
        utf8_fallback.extend_from_slice(&1u16.to_be_bytes());
        utf8_fallback.extend_from_slice(&utf8_mod_idx.to_be_bytes());
        utf8_fallback.extend_from_slice(&2u16.to_be_bytes());
        utf8_fallback.extend_from_slice(&[0xDE, 0xAD]);
        let parsed = parse_module_hashes_attr(&cp, &utf8_fallback)?;
        assert_eq!(parsed.hashes.get("legacy.mod"), Some(&vec![0xDE, 0xAD]));

        // Truncated digest payload.
        let mut trunc_digest = Vec::new();
        trunc_digest.extend_from_slice(&algo_idx.to_be_bytes());
        trunc_digest.extend_from_slice(&1u16.to_be_bytes());
        trunc_digest.extend_from_slice(&utf8_mod_idx.to_be_bytes());
        trunc_digest.extend_from_slice(&16u16.to_be_bytes());
        trunc_digest.extend_from_slice(&[0x01, 0x02]);
        assert!(parse_module_hashes_attr(&cp, &trunc_digest).is_err());

        // Digest too large for u16.
        let mut huge_digest_map = BTreeMap::new();
        huge_digest_map.insert("m".to_string(), vec![0u8; usize::from(u16::MAX) + 1]);
        assert!(
            encode_module_hashes_attr(
                &mut cp,
                &ModuleHashes {
                    algorithm: "SHA-256".to_string(),
                    hashes: huge_digest_map,
                },
            )
            .is_err()
        );

        // Too many entries for u16 count.
        let mut too_many = BTreeMap::new();
        for i in 0..=usize::from(u16::MAX) {
            too_many.insert(format!("m{i}"), Vec::new());
        }
        assert!(
            encode_module_hashes_attr(
                &mut cp,
                &ModuleHashes {
                    algorithm: "SHA-256".to_string(),
                    hashes: too_many,
                },
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn test_compute_module_hashes_files_jmods_diamonds_and_errors() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;

        // Invalid regex pattern.
        assert!(matches!(
            compute_module_hashes("mod.a", "[unclosed", &[]),
            Err(Error::InvalidPattern(_))
        ));

        let mods_dir = dir.path().join("mods");
        fs::create_dir_all(&mods_dir)?;

        // Non-modular text file, plain JAR without module-info, and raw JAR with bad module-info.
        fs::write(mods_dir.join("notes.txt"), b"ignore")?;
        crate::archive::JarBuilder::new()
            .add_bytes("plain.txt", b"no module-info")
            .write_to_file(&mods_dir.join("plain.jar"))?;
        {
            let f = File::create(mods_dir.join("broken.jar"))?;
            let mut z = zip::ZipWriter::new(f);
            z.start_file(
                "module-info.class",
                zip::write::SimpleFileOptions::default(),
            )?;
            std::io::Write::write_all(&mut z, &class_without_module_attr(false)?)?;
            z.finish()?;
        }

        // Diamond: mod.base <- mod.left, mod.right <- mod.top; plus mod.skip (unmatched by regex).
        crate::archive::JarBuilder::new()
            .add_bytes(
                "module-info.class",
                module_info_with_requires("mod.left", &["mod.base"])?,
            )
            .write_to_file(&mods_dir.join("left.jar"))?;
        crate::archive::JarBuilder::new()
            .add_bytes(
                "module-info.class",
                module_info_with_requires("mod.right", &["mod.base"])?,
            )
            .write_to_file(&mods_dir.join("right.jar"))?;
        crate::archive::JarBuilder::new()
            .add_bytes(
                "module-info.class",
                module_info_with_requires("mod.top", &["mod.left", "mod.right"])?,
            )
            .write_to_file(&mods_dir.join("top.jar"))?;
        crate::archive::JarBuilder::new()
            .add_bytes(
                "module-info.class",
                module_info_with_requires("other.skip", &["mod.base"])?,
            )
            .write_to_file(&mods_dir.join("skip.jar"))?;

        // Direct JMOD file on module_path (uses classes/module-info.class).
        let direct_jmod = dir.path().join("extra.jmod");
        crate::archive::JarBuilder::new()
            .no_manifest(true)
            .add_bytes(
                "classes/module-info.class",
                module_info_with_requires("mod.jmoddep", &["mod.base"])?,
            )
            .write_to_file(&direct_jmod)?;

        // Direct non-modular JAR file on module_path (ignored cleanly).
        let direct_plain = dir.path().join("direct_plain.jar");
        crate::archive::JarBuilder::new()
            .add_bytes("a.txt", b"a")
            .write_to_file(&direct_plain)?;

        let result = compute_module_hashes(
            "mod.base",
            r"^mod\.",
            &[
                mods_dir,
                direct_jmod,
                direct_plain,
                dir.path().join("missing.jar"),
            ],
        )?;
        assert!(result.hashes.contains_key("mod.left"));
        assert!(result.hashes.contains_key("mod.right"));
        assert!(result.hashes.contains_key("mod.top"));
        assert!(result.hashes.contains_key("mod.jmoddep"));
        assert!(!result.hashes.contains_key("other.skip"));
        Ok(())
    }

    #[test]
    fn test_automatic_module_identity_name_validation_and_file_url() -> Result<()> {
        let mut bad_mf = Manifest::default_jar();
        bad_mf.set_attribute(crate::manifest::AUTOMATIC_MODULE_NAME, "123.bad");
        assert!(derive_automatic_module_identity(Some(&bad_mf), Some("ok.jar")).is_err());

        assert!(derive_automatic_module_identity(None, None).is_err());
        assert!(derive_automatic_module_identity(None, Some("123-1.0.jar")).is_err());
        assert!(derive_automatic_module_identity(None, Some("class.jar")).is_err());

        // Uppercase .JAR suffix, consecutive non-alnum chars, and trailing non-alnum chars.
        let (name, ver) = derive_automatic_module_identity(None, Some("foo--bar_-.JAR"))?;
        assert_eq!(name, "foo.bar");
        assert_eq!(ver, None);

        assert!(!is_valid_module_name(""));
        assert!(!is_valid_module_name("com..example"));
        assert!(!is_valid_module_name("1abc"));
        assert!(!is_valid_module_name("a-b"));
        assert!(!is_valid_module_name("com.class.foo"));
        assert!(is_valid_module_name("com.example_1.$ok"));

        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;

            let non_utf8 = Path::new(OsStr::from_bytes(b"/tmp/foo bar\xff.jar"));
            let url = path_to_file_url(non_utf8);
            assert!(url.starts_with("file:///"));
            assert!(url.contains("foo%20bar%FF.jar"));
        }
        Ok(())
    }
}
