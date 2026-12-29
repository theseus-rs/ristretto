//! Parsing, describing, and patching `module-info.class` attributes.
//!
//! Supports both standard JVMS §4.7.25–4.7.27 attributes (`Module`, `ModulePackages`,
//! `ModuleMainClass`) and `OpenJDK` module attributes (`ModuleTarget`, `ModuleResolution`,
//! `ModuleHashes`).

use crate::error::{Error, Result};
use ristretto_classfile::attributes::{
    Attribute, ExportsFlags, ModuleAccessFlags, ModuleAttribute, OpensFlags, RequiresFlags,
};
use ristretto_classfile::{ClassFile, Constant, ConstantPool};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

/// `ModuleResolution` flag: exclude module from the default set of root modules.
pub const DO_NOT_RESOLVE_BY_DEFAULT: u16 = 0x0001;
/// `ModuleResolution` flag: warn that the module is deprecated.
pub const WARN_DEPRECATED: u16 = 0x0002;
/// `ModuleResolution` flag: warn that the module is deprecated for removal.
pub const WARN_DEPRECATED_FOR_REMOVAL: u16 = 0x0004;
/// `ModuleResolution` flag: warn that the module is incubating.
pub const WARN_INCUBATING: u16 = 0x0008;

/// Reason hint recorded in the `ModuleResolution` attribute (`--warn-if-resolved`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum WarnIfResolved {
    /// Module is deprecated (`WARN_DEPRECATED = 0x0002`).
    Deprecated,
    /// Module is deprecated for removal (`WARN_DEPRECATED_FOR_REMOVAL = 0x0004`).
    DeprecatedForRemoval,
    /// Module is incubating (`WARN_INCUBATING = 0x0008`).
    Incubating,
}

impl WarnIfResolved {
    /// Return the corresponding `ModuleResolution` bit flag.
    #[must_use]
    pub const fn flag_bit(self) -> u16 {
        match self {
            Self::Deprecated => WARN_DEPRECATED,
            Self::DeprecatedForRemoval => WARN_DEPRECATED_FOR_REMOVAL,
            Self::Incubating => WARN_INCUBATING,
        }
    }

    /// Return the canonical CLI name (`deprecated`, `deprecated-for-removal`, or `incubating`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deprecated => "deprecated",
            Self::DeprecatedForRemoval => "deprecated-for-removal",
            Self::Incubating => "incubating",
        }
    }
}

impl fmt::Display for WarnIfResolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WarnIfResolved {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "deprecated" => Ok(Self::Deprecated),
            "deprecated-for-removal" => Ok(Self::DeprecatedForRemoval),
            "incubating" => Ok(Self::Incubating),
            _ => Err(Error::InvalidOption(format!(
                "invalid value for --warn-if-resolved: {s}"
            ))),
        }
    }
}

/// Decoded `ModuleResolution` attribute bitfield.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ModuleResolution {
    bits: u16,
}

impl ModuleResolution {
    /// Construct a `ModuleResolution` from its raw 16-bit flag word.
    #[must_use]
    pub const fn from_bits(bits: u16) -> Self {
        Self { bits }
    }

    /// Construct a `ModuleResolution` from `--do-not-resolve-by-default` and `--warn-if-resolved`.
    #[must_use]
    pub const fn new(
        do_not_resolve_by_default: bool,
        warn_if_resolved: Option<WarnIfResolved>,
    ) -> Self {
        let mut bits = 0u16;
        if do_not_resolve_by_default {
            bits |= DO_NOT_RESOLVE_BY_DEFAULT;
        }
        if let Some(reason) = warn_if_resolved {
            bits |= reason.flag_bit();
        }
        Self { bits }
    }

    /// Return the raw 16-bit `ModuleResolution` flags.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.bits
    }

    /// Return `true` when no resolution flags are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Return `true` if `DO_NOT_RESOLVE_BY_DEFAULT` (`0x0001`) is set.
    #[must_use]
    pub const fn do_not_resolve_by_default(self) -> bool {
        (self.bits & DO_NOT_RESOLVE_BY_DEFAULT) != 0
    }

    /// Return `true` if `WARN_DEPRECATED` (`0x0002`) is set.
    #[must_use]
    pub const fn warn_deprecated(self) -> bool {
        (self.bits & WARN_DEPRECATED) != 0
    }

    /// Return `true` if `WARN_DEPRECATED_FOR_REMOVAL` (`0x0004`) is set.
    #[must_use]
    pub const fn warn_deprecated_for_removal(self) -> bool {
        (self.bits & WARN_DEPRECATED_FOR_REMOVAL) != 0
    }

    /// Return `true` if `WARN_INCUBATING` (`0x0008`) is set.
    #[must_use]
    pub const fn warn_incubating(self) -> bool {
        (self.bits & WARN_INCUBATING) != 0
    }

    /// Return the warning reason if any warning flag is set.
    #[must_use]
    pub const fn warn_if_resolved(self) -> Option<WarnIfResolved> {
        if self.warn_deprecated_for_removal() {
            Some(WarnIfResolved::DeprecatedForRemoval)
        } else if self.warn_deprecated() {
            Some(WarnIfResolved::Deprecated)
        } else if self.warn_incubating() {
            Some(WarnIfResolved::Incubating)
        } else {
            None
        }
    }
}

/// Decoded `requires` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleRequires {
    /// Required module name.
    pub name: String,
    /// Access flags (`TRANSITIVE`, `STATIC_PHASE`, `SYNTHETIC`, `MANDATED`).
    pub flags: RequiresFlags,
    /// Optional compiled version string of the required module.
    pub version: Option<String>,
}

/// Decoded `exports` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleExports {
    /// Exported package name in dotted Java form (for example, `java.util.logging`).
    pub package: String,
    /// Export access flags (`SYNTHETIC`, `MANDATED`).
    pub flags: ExportsFlags,
    /// Target modules for qualified exports; empty for unqualified exports.
    pub targets: Vec<String>,
}

impl ModuleExports {
    /// Return `true` if this is a qualified export (`exports pkg to ...`).
    #[must_use]
    pub fn is_qualified(&self) -> bool {
        !self.targets.is_empty()
    }
}

/// Decoded `opens` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleOpens {
    /// Opened package name in dotted Java form.
    pub package: String,
    /// Opens access flags (`SYNTHETIC`, `MANDATED`).
    pub flags: OpensFlags,
    /// Target modules for qualified opens; empty for unqualified opens.
    pub targets: Vec<String>,
}

impl ModuleOpens {
    /// Return `true` if this is a qualified opens directive (`opens pkg to ...`).
    #[must_use]
    pub fn is_qualified(&self) -> bool {
        !self.targets.is_empty()
    }
}

/// Decoded `provides` directive in a module descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleProvides {
    /// Service interface/class name in dotted Java form.
    pub service: String,
    /// Provider implementation class names in dotted Java form.
    pub providers: Vec<String>,
}

/// Decoded `ModuleHashes` attribute recording hashes of tied modules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleHashes {
    /// Digest algorithm name (typically `"SHA-256"`).
    pub algorithm: String,
    /// Map from tied module name to raw digest bytes (sorted by module name).
    pub hashes: BTreeMap<String, Vec<u8>>,
}

impl ModuleHashes {
    /// Create a new `ModuleHashes` instance.
    #[must_use]
    pub fn new(algorithm: impl Into<String>, hashes: BTreeMap<String, Vec<u8>>) -> Self {
        Self {
            algorithm: algorithm.into(),
            hashes,
        }
    }

    /// Return the digest algorithm name (for example, `"SHA-256"`).
    #[must_use]
    pub fn algorithm(&self) -> &str {
        &self.algorithm
    }

    /// Return the raw digest bytes for `module`, if present.
    #[must_use]
    pub fn hash_for(&self, module: &str) -> Option<&[u8]> {
        self.hashes.get(module).map(Vec::as_slice)
    }

    /// Return the lowercase hexadecimal digest for `module`, if present.
    #[must_use]
    pub fn hex_hash(&self, module: &str) -> Option<String> {
        self.hash_for(module).map(encode_hex)
    }

    /// Return `true` if no module hashes are recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }
}

/// Structured representation of a parsed `module-info.class` descriptor and its `OpenJDK`
/// module attributes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleDescription {
    /// Module name (for example, `java.base`).
    pub name: String,
    /// Optional module version (for example, `1.0.0`).
    pub version: Option<String>,
    /// Module access flags (`OPEN`, `SYNTHETIC`, `MANDATED`).
    pub flags: ModuleAccessFlags,
    /// `requires` directives.
    pub requires: Vec<ModuleRequires>,
    /// `exports` directives (both unqualified and qualified).
    pub exports: Vec<ModuleExports>,
    /// `opens` directives (both unqualified and qualified).
    pub opens: Vec<ModuleOpens>,
    /// `uses` service class names (dotted Java form).
    pub uses: Vec<String>,
    /// `provides` service declarations.
    pub provides: Vec<ModuleProvides>,
    /// All module packages recorded in `ModulePackages` (dotted Java form).
    pub packages: Vec<String>,
    /// Optional main class recorded in `ModuleMainClass` (dotted Java form).
    pub main_class: Option<String>,
    /// Optional target platform recorded in `ModuleTarget` (for example, `linux-amd64`).
    pub target_platform: Option<String>,
    /// Optional resolution hints recorded in `ModuleResolution`.
    pub resolution: Option<ModuleResolution>,
    /// Optional tied module hashes recorded in `ModuleHashes`.
    pub hashes: Option<ModuleHashes>,
}

impl ModuleDescription {
    /// Parse raw `module-info.class` bytes into a [`ModuleDescription`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::ClassFile`] if `bytes` cannot be decoded as a class file,
    /// [`Error::MissingModuleInfo`] if no `Module` attribute is present, or
    /// [`Error::InvalidModuleInfo`] if a module attribute is malformed.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let class_file = ClassFile::from_slice(bytes)?;
        Self::from_class_file(&class_file)
    }

    /// Parse a decoded [`ClassFile`] representing `module-info.class` into a [`ModuleDescription`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::MissingModuleInfo`] if no `Module` attribute is present, or
    /// [`Error::InvalidModuleInfo`] if any module attribute cannot be resolved against the
    /// constant pool.
    pub fn from_class_file(class_file: &ClassFile<'_>) -> Result<Self> {
        let cp = &class_file.constant_pool;

        let mut module_attr = None;
        let mut packages = Vec::new();
        let mut main_class = None;
        let mut target_platform = None;
        let mut resolution = None;
        let mut hashes = None;

        for attr in &class_file.attributes {
            match attr {
                Attribute::Module { module, .. } => {
                    module_attr = Some(module.as_ref());
                }
                Attribute::ModulePackages {
                    package_indexes, ..
                } => {
                    packages.clear();
                    for &pkg_idx in package_indexes {
                        let internal = cp.try_get_package(pkg_idx)?.to_str_lossy();
                        packages.push(internal_to_dotted(&internal));
                    }
                }
                Attribute::ModuleMainClass {
                    main_class_index, ..
                } => {
                    let internal = cp.try_get_class(*main_class_index)?.to_str_lossy();
                    main_class = Some(internal_to_dotted(&internal));
                }
                Attribute::Unknown { name_index, info } => {
                    let attr_name = cp.try_get_utf8(*name_index)?.to_str_lossy();
                    match attr_name.as_ref() {
                        "ModuleTarget" => {
                            target_platform = Some(parse_module_target(cp, info)?);
                        }
                        "ModuleResolution" => {
                            resolution = Some(parse_module_resolution(info)?);
                        }
                        "ModuleHashes" => {
                            hashes = Some(parse_module_hashes(cp, info)?);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        let Some(module) = module_attr else {
            return Err(Error::MissingModuleInfo);
        };

        let (name, version, requires, exports, opens, uses, provides) =
            decode_module_attribute(cp, module)?;

        Ok(Self {
            name,
            version,
            flags: module.flags,
            requires,
            exports,
            opens,
            uses,
            provides,
            packages,
            main_class,
            target_platform,
            resolution,
            hashes,
        })
    }

    /// Return `true` if this module is declared `open`.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.flags.contains(ModuleAccessFlags::OPEN)
    }

    /// Return `<name>@<version>` when a version is present, or `<name>` otherwise.
    #[must_use]
    pub fn name_and_version(&self) -> String {
        match &self.version {
            Some(ver) => format!("{}@{ver}", self.name),
            None => self.name.clone(),
        }
    }

    /// Return all concealed packages (packages present in `ModulePackages` that are neither
    /// exported nor opened), sorted lexicographically.
    #[must_use]
    pub fn concealed_packages(&self) -> Vec<String> {
        let mut pkgs: BTreeSet<&str> = self.packages.iter().map(String::as_str).collect();
        for exp in &self.exports {
            pkgs.remove(exp.package.as_str());
        }
        for open in &self.opens {
            pkgs.remove(open.package.as_str());
        }
        pkgs.into_iter().map(str::to_string).collect()
    }

    /// Create an `OpenJDK` `jmod describe` formatter for this module description.
    #[must_use]
    pub fn describe(&self) -> DescribeOutput {
        DescribeOutput {
            description: self.clone(),
        }
    }
}

/// Formatter producing exact `OpenJDK` `jmod describe` output.
///
/// The [`Display`](fmt::Display) implementation emits the full module description lines
/// (each terminated by `\n`), matching `JmodTask.describeModule` in `OpenJDK`. Note that the
/// `jmod describe` CLI appends one additional trailing newline via `writeln!`, matching
/// `OpenJDK`'s `out.println(sb.toString())`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DescribeOutput {
    description: ModuleDescription,
}

impl DescribeOutput {
    /// Wrap a [`ModuleDescription`] for `jmod describe` formatting.
    #[must_use]
    pub const fn new(description: ModuleDescription) -> Self {
        Self { description }
    }

    /// Access the underlying [`ModuleDescription`].
    #[must_use]
    pub const fn description(&self) -> &ModuleDescription {
        &self.description
    }
}

impl fmt::Display for DescribeOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let desc = &self.description;

        // Header line: <name>[@<version>][ open]
        write!(f, "{}", desc.name_and_version())?;
        if desc.is_open() {
            f.write_str(" open")?;
        }
        writeln!(f)?;

        // 1. Unqualified exports (sorted by package name)
        let mut unqual_exports: Vec<&ModuleExports> =
            desc.exports.iter().filter(|e| !e.is_qualified()).collect();
        unqual_exports.sort_by(|a, b| a.package.cmp(&b.package));
        for exp in unqual_exports {
            write!(f, "exports {}", exp.package)?;
            write_export_modifiers(f, exp.flags)?;
            writeln!(f)?;
        }

        // 2. Requires (sorted by module name, matching ModuleDescriptor.Requires::compareTo)
        let mut requires: Vec<&ModuleRequires> = desc.requires.iter().collect();
        requires.sort_by(|a, b| a.name.cmp(&b.name));
        for req in requires {
            write!(f, "requires {}", req.name)?;
            write_requires_modifiers(f, req.flags)?;
            writeln!(f)?;
        }

        // 3. Uses (sorted)
        let mut uses: Vec<&str> = desc.uses.iter().map(String::as_str).collect();
        uses.sort_unstable();
        for service in uses {
            writeln!(f, "uses {service}")?;
        }

        // 4. Provides (sorted by service name; providers sorted lexicographically)
        let mut provides: Vec<&ModuleProvides> = desc.provides.iter().collect();
        provides.sort_by(|a, b| a.service.cmp(&b.service));
        for prov in provides {
            write!(f, "provides {} with", prov.service)?;
            let mut impls: Vec<&str> = prov.providers.iter().map(String::as_str).collect();
            impls.sort_unstable();
            for impl_name in impls {
                write!(f, " {impl_name}")?;
            }
            writeln!(f)?;
        }

        // 5. Qualified exports (sorted by package name; targets sorted lowercase matching OpenJDK)
        let mut qual_exports: Vec<&ModuleExports> =
            desc.exports.iter().filter(|e| e.is_qualified()).collect();
        qual_exports.sort_by(|a, b| a.package.cmp(&b.package));
        for exp in qual_exports {
            write!(f, "qualified exports {} to", exp.package)?;
            let mut targets: Vec<String> =
                exp.targets.iter().map(|t| t.to_ascii_lowercase()).collect();
            targets.sort();
            for target in targets {
                write!(f, " {target}")?;
            }
            writeln!(f)?;
        }

        // 6. Unqualified opens (sorted by package name)
        let mut unqual_opens: Vec<&ModuleOpens> =
            desc.opens.iter().filter(|o| !o.is_qualified()).collect();
        unqual_opens.sort_by(|a, b| a.package.cmp(&b.package));
        for open in unqual_opens {
            write!(f, "opens {}", open.package)?;
            write_opens_modifiers(f, open.flags)?;
            writeln!(f)?;
        }

        // 7. Qualified opens (sorted by package name; targets sorted lowercase matching OpenJDK)
        let mut qual_opens: Vec<&ModuleOpens> =
            desc.opens.iter().filter(|o| o.is_qualified()).collect();
        qual_opens.sort_by(|a, b| a.package.cmp(&b.package));
        for open in qual_opens {
            write!(f, "qualified opens {} to", open.package)?;
            let mut targets: Vec<String> = open
                .targets
                .iter()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            targets.sort();
            for target in targets {
                write!(f, " {target}")?;
            }
            writeln!(f)?;
        }

        // 8. Concealed packages (`contains`)
        for pkg in desc.concealed_packages() {
            writeln!(f, "contains {pkg}")?;
        }

        // 9. Main class
        if let Some(main_class) = &desc.main_class {
            writeln!(f, "main-class {main_class}")?;
        }

        // 10. Target platform
        if let Some(platform) = &desc.target_platform
            && !platform.is_empty()
        {
            writeln!(f, "platform {platform}")?;
        }

        // 11. Recorded hashes (sorted by module name)
        if let Some(hashes) = &desc.hashes {
            for (module, digest) in &hashes.hashes {
                writeln!(
                    f,
                    "hashes {module} {} {}",
                    hashes.algorithm,
                    encode_hex(digest)
                )?;
            }
        }

        Ok(())
    }
}

/// Patch specifying attribute updates to apply to a `module-info.class` file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModuleInfoPatch {
    /// Override or set the module version in the `Module` attribute.
    pub module_version: Option<String>,
    /// Override or set the `ModuleMainClass` attribute (dotted or internal class name).
    pub main_class: Option<String>,
    /// Override or set the `ModulePackages` attribute (dotted or internal package names).
    pub packages: Option<Vec<String>>,
    /// Override or set the `ModuleTarget` attribute (`target_platform`).
    pub target_platform: Option<String>,
    /// Override or set the `ModuleResolution` attribute flags.
    pub resolution: Option<ModuleResolution>,
    /// Override or set the `ModuleHashes` attribute.
    pub hashes: Option<ModuleHashes>,
}

impl ModuleInfoPatch {
    /// Return `true` when no fields are set.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.module_version.is_none()
            && self.main_class.is_none()
            && self.packages.is_none()
            && self.target_platform.is_none()
            && self.resolution.is_none()
            && self.hashes.is_none()
    }
}

/// Rewrite `module-info.class` bytes by applying the attribute updates in `patch`.
///
/// Updates `Module` (version), `ModuleMainClass`, `ModulePackages`, `ModuleTarget`,
/// `ModuleResolution`, and `ModuleHashes` in place while preserving existing attributes and
/// constant pool entries.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] on classfile decode/encode failure, [`Error::MissingModuleInfo`]
/// if no `Module` attribute exists, or [`Error::InvalidOption`] if a patch value (such as module
/// version) is invalid.
pub fn patch_module_info(bytes: &[u8], patch: &ModuleInfoPatch) -> Result<Vec<u8>> {
    if patch.is_empty() {
        // Still validate that it is a valid module-info.class.
        let _ = ModuleDescription::from_bytes(bytes)?;
        return Ok(bytes.to_vec());
    }

    let mut class_file = ClassFile::from_slice(bytes)?.into_owned();

    // Ensure Module attribute exists and optionally update version_index.
    let mut has_module_attr = false;
    if let Some(version) = &patch.module_version {
        validate_module_version(version)?;
        let version_index = class_file.constant_pool.add_utf8(version)?;
        for attr in &mut class_file.attributes {
            if let Attribute::Module { module, .. } = attr {
                module.version_index = version_index;
                has_module_attr = true;
                break;
            }
        }
    } else {
        has_module_attr = class_file
            .attributes
            .iter()
            .any(|attr| matches!(attr, Attribute::Module { .. }));
    }

    if !has_module_attr {
        return Err(Error::MissingModuleInfo);
    }

    // ModuleMainClass
    if let Some(main_class) = &patch.main_class {
        let internal = dotted_to_internal(main_class);
        let name_index = class_file.constant_pool.add_utf8("ModuleMainClass")?;
        let main_class_index = class_file.constant_pool.add_class(&internal)?;
        replace_or_push_attribute(
            &mut class_file.attributes,
            |attr, _| matches!(attr, Attribute::ModuleMainClass { .. }),
            Attribute::ModuleMainClass {
                name_index,
                main_class_index,
            },
        );
    }

    // ModulePackages
    if let Some(packages) = &patch.packages {
        let sorted_internal: BTreeSet<String> = packages
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| dotted_to_internal(p))
            .collect();
        if !sorted_internal.is_empty() {
            let name_index = class_file.constant_pool.add_utf8("ModulePackages")?;
            let mut package_indexes = Vec::with_capacity(sorted_internal.len());
            for pkg in sorted_internal {
                package_indexes.push(class_file.constant_pool.add_package(&pkg)?);
            }
            replace_or_push_attribute(
                &mut class_file.attributes,
                |attr, _| matches!(attr, Attribute::ModulePackages { .. }),
                Attribute::ModulePackages {
                    name_index,
                    package_indexes,
                },
            );
        }
    }

    // ModuleTarget
    if let Some(platform) = &patch.target_platform {
        let name_index = class_file.constant_pool.add_utf8("ModuleTarget")?;
        let platform_index = class_file.constant_pool.add_utf8(platform)?;
        let info = platform_index.to_be_bytes().to_vec();
        replace_or_push_unknown_attribute(&mut class_file, "ModuleTarget", name_index, info);
    }

    // ModuleResolution
    if let Some(resolution) = patch.resolution
        && !resolution.is_empty()
    {
        let name_index = class_file.constant_pool.add_utf8("ModuleResolution")?;
        let info = resolution.bits().to_be_bytes().to_vec();
        replace_or_push_unknown_attribute(&mut class_file, "ModuleResolution", name_index, info);
    }

    // ModuleHashes
    if let Some(hashes) = &patch.hashes {
        let name_index = class_file.constant_pool.add_utf8("ModuleHashes")?;
        let info = encode_module_hashes(&mut class_file.constant_pool, hashes)?;
        replace_or_push_unknown_attribute(&mut class_file, "ModuleHashes", name_index, info);
    }

    let mut out = Vec::with_capacity(bytes.len() + 128);
    class_file.to_bytes(&mut out)?;
    Ok(out)
}

/// Validate a JPMS module version string according to `java.lang.module.ModuleDescriptor.Version`.
///
/// # Errors
///
/// Returns [`Error::InvalidOption`] if `version` is not a valid JPMS module version string.
pub fn validate_module_version(version: &str) -> Result<()> {
    if version.is_empty() {
        return Err(Error::InvalidOption(
            "invalid module version: empty version string".to_string(),
        ));
    }
    let first = version.bytes().next().unwrap_or_default();
    if !first.is_ascii_digit() {
        return Err(Error::InvalidOption(format!(
            "invalid module version: {version}: Version string does not start with a number"
        )));
    }
    // Check that `-` (pre-release) and `+` (build) markers are not immediately followed by empty
    // tokens.
    if let Some((_, pre_and_build)) = version.split_once('-') {
        let pre = pre_and_build
            .split_once('+')
            .map_or(pre_and_build, |(p, _)| p);
        if pre.is_empty() {
            return Err(Error::InvalidOption(format!(
                "invalid module version: {version}: Empty pre-release identifier"
            )));
        }
    }
    if let Some((_, build)) = version.split_once('+')
        && build.is_empty()
    {
        return Err(Error::InvalidOption(format!(
            "invalid module version: {version}: Empty build identifier"
        )));
    }
    Ok(())
}

/// Encode raw bytes as a lowercase hexadecimal string.
#[must_use]
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        let _ = fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

/// Convert a JVM internal name (`java/util/logging`) into dotted Java form (`java.util.logging`).
#[must_use]
pub(crate) fn internal_to_dotted(name: &str) -> String {
    name.replace('/', ".")
}

/// Convert a dotted Java name (`java.util.logging`) into JVM internal form (`java/util/logging`).
#[must_use]
pub(crate) fn dotted_to_internal(name: &str) -> String {
    name.replace('.', "/")
}

type DecodedModuleParts = (
    String,
    Option<String>,
    Vec<ModuleRequires>,
    Vec<ModuleExports>,
    Vec<ModuleOpens>,
    Vec<String>,
    Vec<ModuleProvides>,
);

fn decode_module_attribute(
    cp: &ConstantPool<'_>,
    module: &ModuleAttribute,
) -> Result<DecodedModuleParts> {
    let name = cp
        .try_get_module(module.module_name_index)?
        .to_str_lossy()
        .into_owned();
    let version = if module.version_index == 0 {
        None
    } else {
        Some(
            cp.try_get_utf8(module.version_index)?
                .to_str_lossy()
                .into_owned(),
        )
    };

    let mut requires = Vec::with_capacity(module.requires.len());
    for req in &module.requires {
        let req_name = cp.try_get_module(req.index)?.to_str_lossy().into_owned();
        let req_ver = if req.version_index == 0 {
            None
        } else {
            Some(
                cp.try_get_utf8(req.version_index)?
                    .to_str_lossy()
                    .into_owned(),
            )
        };
        requires.push(ModuleRequires {
            name: req_name,
            flags: req.flags,
            version: req_ver,
        });
    }

    let mut exports = Vec::with_capacity(module.exports.len());
    for exp in &module.exports {
        let pkg = internal_to_dotted(&cp.try_get_package(exp.index)?.to_str_lossy());
        let mut targets = Vec::with_capacity(exp.to_index.len());
        for &target_idx in &exp.to_index {
            targets.push(cp.try_get_module(target_idx)?.to_str_lossy().into_owned());
        }
        exports.push(ModuleExports {
            package: pkg,
            flags: exp.flags,
            targets,
        });
    }

    let mut opens = Vec::with_capacity(module.opens.len());
    for open in &module.opens {
        let pkg = internal_to_dotted(&cp.try_get_package(open.index)?.to_str_lossy());
        let mut targets = Vec::with_capacity(open.to_index.len());
        for &target_idx in &open.to_index {
            targets.push(cp.try_get_module(target_idx)?.to_str_lossy().into_owned());
        }
        opens.push(ModuleOpens {
            package: pkg,
            flags: open.flags,
            targets,
        });
    }

    let mut uses = Vec::with_capacity(module.uses.len());
    for &use_idx in &module.uses {
        uses.push(internal_to_dotted(
            &cp.try_get_class(use_idx)?.to_str_lossy(),
        ));
    }

    let mut provides = Vec::with_capacity(module.provides.len());
    for prov in &module.provides {
        let service = internal_to_dotted(&cp.try_get_class(prov.index)?.to_str_lossy());
        let mut impls = Vec::with_capacity(prov.with_index.len());
        for &with_idx in &prov.with_index {
            impls.push(internal_to_dotted(
                &cp.try_get_class(with_idx)?.to_str_lossy(),
            ));
        }
        provides.push(ModuleProvides {
            service,
            providers: impls,
        });
    }

    Ok((name, version, requires, exports, opens, uses, provides))
}

fn replace_or_push_attribute<F>(
    attributes: &mut Vec<Attribute>,
    predicate: F,
    replacement: Attribute,
) where
    F: Fn(&Attribute, usize) -> bool,
{
    if let Some(pos) = attributes
        .iter()
        .enumerate()
        .find_map(|(idx, attr)| predicate(attr, idx).then_some(idx))
    {
        if let Some(slot) = attributes.get_mut(pos) {
            *slot = replacement;
        }
    } else {
        attributes.push(replacement);
    }
}

fn replace_or_push_unknown_attribute(
    class_file: &mut ClassFile<'static>,
    target_name: &str,
    name_index: u16,
    info: Vec<u8>,
) {
    let existing_pos = class_file.attributes.iter().position(|attr| {
        if let Attribute::Unknown {
            name_index: idx, ..
        } = attr
        {
            class_file
                .constant_pool
                .try_get_utf8(*idx)
                .is_ok_and(|name| name.to_str_lossy() == target_name)
        } else {
            false
        }
    });
    let replacement = Attribute::Unknown { name_index, info };
    if let Some(pos) = existing_pos {
        if let Some(slot) = class_file.attributes.get_mut(pos) {
            *slot = replacement;
        }
    } else {
        class_file.attributes.push(replacement);
    }
}

fn parse_module_target(cp: &ConstantPool<'_>, info: &[u8]) -> Result<String> {
    let index = read_u16_be(info, 0)
        .filter(|_| info.len() == 2)
        .ok_or_else(|| Error::InvalidModuleInfo("invalid ModuleTarget attribute length".into()))?;
    if index == 0 {
        return Ok(String::new());
    }
    Ok(cp.try_get_utf8(index)?.to_str_lossy().into_owned())
}

fn parse_module_resolution(info: &[u8]) -> Result<ModuleResolution> {
    let bits = read_u16_be(info, 0)
        .filter(|_| info.len() == 2)
        .ok_or_else(|| {
            Error::InvalidModuleInfo("invalid ModuleResolution attribute length".into())
        })?;
    Ok(ModuleResolution::from_bits(bits))
}

fn parse_module_hashes(cp: &ConstantPool<'_>, info: &[u8]) -> Result<ModuleHashes> {
    let algo_idx = read_u16_be(info, 0)
        .ok_or_else(|| Error::InvalidModuleInfo("truncated ModuleHashes attribute".into()))?;
    let count = read_u16_be(info, 2)
        .ok_or_else(|| Error::InvalidModuleInfo("truncated ModuleHashes attribute".into()))?;
    let algorithm = cp.try_get_utf8(algo_idx)?.to_str_lossy().into_owned();

    let mut pos = 4usize;
    let mut hashes = BTreeMap::new();
    for _ in 0..count {
        let mod_idx = read_u16_be(info, pos)
            .ok_or_else(|| Error::InvalidModuleInfo("truncated ModuleHashes entry".into()))?;
        let hash_len = read_u16_be(info, pos + 2)
            .ok_or_else(|| Error::InvalidModuleInfo("truncated ModuleHashes length".into()))?;
        pos += 4;
        let end = pos.saturating_add(usize::from(hash_len));
        let digest = info
            .get(pos..end)
            .ok_or_else(|| Error::InvalidModuleInfo("truncated ModuleHashes digest".into()))?;
        pos = end;

        // OpenJDK encodes module_name_index as CONSTANT_Module_info (tag 19); fall back to
        // CONSTANT_Utf8_info for compatibility with synthetic fixtures.
        let module_name = match cp.get(mod_idx) {
            Some(Constant::Module(utf8_idx)) => {
                cp.try_get_utf8(*utf8_idx)?.to_str_lossy().into_owned()
            }
            Some(Constant::Utf8(s)) => s.to_str_lossy().into_owned(),
            _ => {
                return Err(Error::InvalidModuleInfo(format!(
                    "invalid ModuleHashes module constant pool index #{mod_idx}"
                )));
            }
        };
        hashes.insert(module_name, digest.to_vec());
    }

    if pos != info.len() {
        return Err(Error::InvalidModuleInfo(
            "trailing bytes in ModuleHashes attribute".into(),
        ));
    }

    Ok(ModuleHashes { algorithm, hashes })
}

fn encode_module_hashes(cp: &mut ConstantPool<'static>, hashes: &ModuleHashes) -> Result<Vec<u8>> {
    let algo_idx = cp.add_utf8(&hashes.algorithm)?;
    let count = u16::try_from(hashes.hashes.len())
        .map_err(|_| Error::InvalidModuleInfo("too many ModuleHashes entries".into()))?;

    let mut info = Vec::with_capacity(4 + hashes.hashes.len() * 36);
    info.extend_from_slice(&algo_idx.to_be_bytes());
    info.extend_from_slice(&count.to_be_bytes());

    for (module_name, digest) in &hashes.hashes {
        let mod_idx = cp.add_module(module_name)?;
        let hash_len = u16::try_from(digest.len())
            .map_err(|_| Error::InvalidModuleInfo("module hash digest too large".into()))?;
        info.extend_from_slice(&mod_idx.to_be_bytes());
        info.extend_from_slice(&hash_len.to_be_bytes());
        info.extend_from_slice(digest);
    }

    Ok(info)
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let hi = *bytes.get(offset)?;
    let lo = *bytes.get(offset + 1)?;
    Some(u16::from_be_bytes([hi, lo]))
}

fn write_requires_modifiers(f: &mut fmt::Formatter<'_>, flags: RequiresFlags) -> fmt::Result {
    let mut mods = Vec::new();
    if flags.contains(RequiresFlags::MANDATED) {
        mods.push("mandated");
    }
    if flags.contains(RequiresFlags::STATIC_PHASE) {
        mods.push("static");
    }
    if flags.contains(RequiresFlags::SYNTHETIC) {
        mods.push("synthetic");
    }
    if flags.contains(RequiresFlags::TRANSITIVE) {
        mods.push("transitive");
    }
    mods.sort_unstable();
    for modifier in mods {
        write!(f, " {modifier}")?;
    }
    Ok(())
}

fn write_export_modifiers(f: &mut fmt::Formatter<'_>, flags: ExportsFlags) -> fmt::Result {
    let mut mods = Vec::new();
    if flags.contains(ExportsFlags::MANDATED) {
        mods.push("mandated");
    }
    if flags.contains(ExportsFlags::SYNTHETIC) {
        mods.push("synthetic");
    }
    mods.sort_unstable();
    for modifier in mods {
        write!(f, " {modifier}")?;
    }
    Ok(())
}

fn write_opens_modifiers(f: &mut fmt::Formatter<'_>, flags: OpensFlags) -> fmt::Result {
    let mut mods = Vec::new();
    if flags.contains(OpensFlags::MANDATED) {
        mods.push("mandated");
    }
    if flags.contains(OpensFlags::SYNTHETIC) {
        mods.push("synthetic");
    }
    mods.sort_unstable();
    for modifier in mods {
        write!(f, " {modifier}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_module_target_and_resolution_edge_cases() {
        let cp = ConstantPool::default();
        assert!(matches!(
            parse_module_target(&cp, &[]),
            Err(Error::InvalidModuleInfo(_))
        ));
        assert!(matches!(
            parse_module_target(&cp, &[0, 1, 2]),
            Err(Error::InvalidModuleInfo(_))
        ));
        assert_eq!(parse_module_target(&cp, &[0, 0]).unwrap(), "");

        assert!(matches!(
            parse_module_resolution(&[0]),
            Err(Error::InvalidModuleInfo(_))
        ));
        assert!(matches!(
            parse_module_resolution(&[0, 1, 2]),
            Err(Error::InvalidModuleInfo(_))
        ));
    }

    #[test]
    fn parse_and_encode_module_hashes_edge_cases() {
        let mut cp = ConstantPool::default();
        let algo_idx = cp.add_utf8("SHA-256").unwrap();
        let utf8_mod_idx = cp.add_utf8("legacy.utf8.mod").unwrap();
        let int_idx = cp.add_integer(42).unwrap();

        // Truncated algorithm index and entry count
        assert!(matches!(
            parse_module_hashes(&cp, &[0]),
            Err(Error::InvalidModuleInfo(_))
        ));
        assert!(matches!(
            parse_module_hashes(&cp, &algo_idx.to_be_bytes()),
            Err(Error::InvalidModuleInfo(_))
        ));

        // Truncated module index
        let mut info = Vec::new();
        info.extend_from_slice(&algo_idx.to_be_bytes());
        info.extend_from_slice(&1u16.to_be_bytes());
        assert!(matches!(
            parse_module_hashes(&cp, &info),
            Err(Error::InvalidModuleInfo(_))
        ));

        // Truncated hash length
        info.extend_from_slice(&utf8_mod_idx.to_be_bytes());
        assert!(matches!(
            parse_module_hashes(&cp, &info),
            Err(Error::InvalidModuleInfo(_))
        ));

        // Truncated digest bytes
        info.extend_from_slice(&4u16.to_be_bytes());
        info.extend_from_slice(&[1, 2]);
        assert!(matches!(
            parse_module_hashes(&cp, &info),
            Err(Error::InvalidModuleInfo(_))
        ));

        // Valid entry using Constant::Utf8 fallback
        info.extend_from_slice(&[3, 4]);
        let parsed = parse_module_hashes(&cp, &info).unwrap();
        assert_eq!(parsed.algorithm(), "SHA-256");
        assert_eq!(
            parsed.hash_for("legacy.utf8.mod"),
            Some([1u8, 2, 3, 4].as_slice())
        );

        // Trailing bytes rejected
        info.push(0xFF);
        assert!(matches!(
            parse_module_hashes(&cp, &info),
            Err(Error::InvalidModuleInfo(_))
        ));

        // Invalid module CP entry type (Integer instead of Module/Utf8)
        let mut bad_cp_info = Vec::new();
        bad_cp_info.extend_from_slice(&algo_idx.to_be_bytes());
        bad_cp_info.extend_from_slice(&1u16.to_be_bytes());
        bad_cp_info.extend_from_slice(&int_idx.to_be_bytes());
        bad_cp_info.extend_from_slice(&1u16.to_be_bytes());
        bad_cp_info.push(0xAA);
        assert!(matches!(
            parse_module_hashes(&cp, &bad_cp_info),
            Err(Error::InvalidModuleInfo(_))
        ));

        // encode_module_hashes rejects > u16::MAX entries
        let mut too_many = BTreeMap::new();
        for i in 0..=usize::from(u16::MAX) {
            too_many.insert(format!("m{i}"), vec![0]);
        }
        let mut cp_enc = ConstantPool::default();
        assert!(matches!(
            encode_module_hashes(&mut cp_enc, &ModuleHashes::new("SHA-256", too_many)),
            Err(Error::InvalidModuleInfo(_))
        ));

        // encode_module_hashes rejects digest > u16::MAX bytes
        let mut huge_digest = BTreeMap::new();
        huge_digest.insert("big.mod".to_string(), vec![0u8; usize::from(u16::MAX) + 1]);
        let mut cp_enc2 = ConstantPool::default();
        assert!(matches!(
            encode_module_hashes(&mut cp_enc2, &ModuleHashes::new("SHA-256", huge_digest)),
            Err(Error::InvalidModuleInfo(_))
        ));
    }
}
