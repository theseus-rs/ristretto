//! Core data models and configuration types for `ristretto_jdeprscan`.

use crate::error::{Error, Result};
use ristretto_classfile::ClassAccessFlags;
use std::fmt;

/// Earliest Java SE release supported by `--release`.
pub const MIN_RELEASE: u16 = 8;

/// Earliest Java SE release supporting `--for-removal` (`@Deprecated(forRemoval = true)` was
/// introduced in Java 9).
pub const MIN_FOR_REMOVAL_RELEASE: u16 = 9;

/// Latest Java SE release supported by `--release`.
pub const MAX_RELEASE: u16 = 25;

/// Default Java SE release when `--release` is omitted.
pub const DEFAULT_RELEASE: u16 = 25;

/// Java declaration kind of a scanned class file.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum TypeKind {
    /// Regular Java class (`class`).
    Class,
    /// Java interface (`interface`).
    Interface,
    /// Java enum type (`enum`).
    Enum,
    /// Java annotation interface (`@interface`).
    Annotation,
}

impl TypeKind {
    /// Derive the [`TypeKind`] from a class file's [`ClassAccessFlags`].
    #[must_use]
    pub const fn from_access_flags(flags: ClassAccessFlags) -> Self {
        if flags.contains(ClassAccessFlags::ANNOTATION) {
            Self::Annotation
        } else if flags.contains(ClassAccessFlags::INTERFACE) {
            Self::Interface
        } else if flags.contains(ClassAccessFlags::ENUM) {
            Self::Enum
        } else {
            Self::Class
        }
    }

    /// Return the Java keyword used in `jdeprscan` output (`class`, `interface`, `enum`, or
    /// `@interface`).
    #[must_use]
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Interface => "interface",
            Self::Enum => "enum",
            Self::Annotation => "@interface",
        }
    }
}

impl fmt::Display for TypeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.keyword())
    }
}

/// Kind of deprecated Java API element in a [`crate::DeprecatedCatalog`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DeprecatedKind {
    /// Deprecated class.
    Class,
    /// Deprecated interface.
    Interface,
    /// Deprecated enum type.
    Enum,
    /// Deprecated annotation type (`@interface`).
    Annotation,
    /// Deprecated constructor (`<init>`).
    Constructor,
    /// Deprecated method.
    Method,
    /// Deprecated field.
    Field,
}

impl DeprecatedKind {
    /// Return whether this entry represents a deprecated type (class, interface, enum, or
    /// annotation) rather than a member.
    #[must_use]
    pub const fn is_type(self) -> bool {
        matches!(
            self,
            Self::Class | Self::Interface | Self::Enum | Self::Annotation
        )
    }

    /// Return the Java type keyword for type entries, or `None` for members.
    #[must_use]
    pub const fn type_keyword(self) -> Option<&'static str> {
        match self {
            Self::Class => Some("class"),
            Self::Interface => Some("interface"),
            Self::Enum => Some("enum"),
            Self::Annotation => Some("@interface"),
            Self::Constructor | Self::Method | Self::Field => None,
        }
    }
}

/// A single deprecated API entry in a [`crate::DeprecatedCatalog`].
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DeprecatedEntry {
    /// Element kind (type, constructor, method, or field).
    pub kind: DeprecatedKind,
    /// JVM internal name of the type itself (for type entries) or the declaring owner type (for
    /// member entries), e.g., `java/util/Date` or `javax/swing/text/TableView$TableCell`.
    pub owner: String,
    /// Member name (`""` for type entries, `"<init>"` for constructors, or the method/field name).
    pub name: String,
    /// JVM descriptor (`""` for type entries, method/constructor descriptor such as `"()I"`, or
    /// field descriptor such as `"I"`).
    pub descriptor: String,
    /// Value of `@Deprecated(since = "...")`, or `""` when unspecified.
    pub since: String,
    /// Whether `@Deprecated(forRemoval = true)` is set.
    pub for_removal: bool,
    /// Optional exact `--list` body override for generic type-variable signatures matching
    /// `OpenJDK` 25 `jdeprscan --list`.
    pub list_display_override: Option<String>,
}

impl DeprecatedEntry {
    /// Create a deprecated type entry.
    #[must_use]
    pub fn new_type(
        kind: DeprecatedKind,
        owner: impl Into<String>,
        since: impl Into<String>,
        for_removal: bool,
    ) -> Self {
        Self {
            kind,
            owner: owner.into(),
            name: String::new(),
            descriptor: String::new(),
            since: since.into(),
            for_removal,
            list_display_override: None,
        }
    }

    /// Create a deprecated constructor entry (`<init>`).
    #[must_use]
    pub fn new_constructor(
        owner: impl Into<String>,
        descriptor: impl Into<String>,
        since: impl Into<String>,
        for_removal: bool,
    ) -> Self {
        Self {
            kind: DeprecatedKind::Constructor,
            owner: owner.into(),
            name: "<init>".to_string(),
            descriptor: descriptor.into(),
            since: since.into(),
            for_removal,
            list_display_override: None,
        }
    }

    /// Create a deprecated method entry.
    #[must_use]
    pub fn new_method(
        owner: impl Into<String>,
        name: impl Into<String>,
        descriptor: impl Into<String>,
        since: impl Into<String>,
        for_removal: bool,
    ) -> Self {
        Self {
            kind: DeprecatedKind::Method,
            owner: owner.into(),
            name: name.into(),
            descriptor: descriptor.into(),
            since: since.into(),
            for_removal,
            list_display_override: None,
        }
    }

    /// Create a deprecated field entry.
    #[must_use]
    pub fn new_field(
        owner: impl Into<String>,
        name: impl Into<String>,
        descriptor: impl Into<String>,
        since: impl Into<String>,
        for_removal: bool,
    ) -> Self {
        Self {
            kind: DeprecatedKind::Field,
            owner: owner.into(),
            name: name.into(),
            descriptor: descriptor.into(),
            since: since.into(),
            for_removal,
            list_display_override: None,
        }
    }
}

/// How a scanned class references a deprecated API.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum UsageKind {
    /// Class extends a deprecated superclass.
    ExtendsClass,
    /// Class or interface implements/extends a deprecated interface.
    ImplementsInterface,
    /// Class references a deprecated type in its constant pool (`CONSTANT_Class`).
    UsesClass,
    /// Class references a deprecated method or constructor (`Methodref` / `InterfaceMethodref`).
    UsesMethod,
    /// Class references a deprecated field (`Fieldref`).
    UsesField,
    /// Class declares a field whose (unwrapped) type is deprecated.
    FieldType {
        /// Name of the declared field.
        field_name: String,
    },
    /// Class declares a method or constructor with a deprecated parameter type.
    MethodParameter {
        /// Name of the declared method (or `"<init>"`).
        method_name: String,
    },
    /// Class declares a method with a deprecated return type.
    MethodReturn {
        /// Name of the declared method.
        method_name: String,
    },
    /// Class overrides a deprecated superclass or superinterface method.
    OverridesMethod,
    /// Class references a deprecated annotation type (extended mode).
    Annotation,
    /// Class references a deprecated type in a generic `Signature` attribute (extended mode).
    GenericSignature,
    /// Class references a deprecated type in a `MethodType` or `InvokeDynamic` descriptor
    /// (extended mode).
    MethodType,
    /// Class declares a `Record` component referencing a deprecated type (extended mode).
    RecordComponent {
        /// Name of the record component.
        component_name: String,
    },
    /// Sealed class lists a deprecated type in `PermittedSubclasses` (extended mode).
    PermittedSubclass,
}

/// A single detected usage of a deprecated API in a scanned class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeprecationUsage {
    /// Declaration kind of the class containing the usage.
    pub source_kind: TypeKind,
    /// JVM internal name of the class containing the usage (e.g., `com/example/App`).
    pub source_class: String,
    /// How the deprecated API is used.
    pub usage_kind: UsageKind,
    /// The deprecated API entry that was referenced.
    pub target: DeprecatedEntry,
}

/// Section header printed before usages from a directory or JAR target.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum TargetHeader {
    /// No section header (single `.class` file, class name, or in-memory scan).
    #[default]
    None,
    /// Directory scan header (`Directory <path>:`).
    Directory(String),
    /// JAR scan header (`Jar file <path>:`).
    JarFile(String),
}

/// Scan results for a single input target (directory, JAR, `.class` file, class name, or in-memory
/// batch).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TargetScanResult {
    /// Optional section header for directory or JAR targets.
    pub header: TargetHeader,
    /// Internal names of all scanned classes (used for `-v` / `--verbose` output).
    pub classes_scanned: Vec<String>,
    /// Number of entries in `usages` emitted by each corresponding class in `classes_scanned`.
    pub class_usage_counts: Vec<usize>,
    /// Detected deprecated API usages in scan order.
    pub usages: Vec<DeprecationUsage>,
    /// Internal names of classes that could not be resolved during hierarchy traversal.
    pub missing_classes: Vec<String>,
}

/// Aggregate report returned by scanning one or more targets.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScanReport {
    /// Per-target scan results in input order.
    pub targets: Vec<TargetScanResult>,
}

impl ScanReport {
    /// Iterate over all detected deprecation usages across every scanned target.
    pub fn usages(&self) -> impl Iterator<Item = &DeprecationUsage> {
        self.targets.iter().flat_map(|t| t.usages.iter())
    }

    /// Return the total number of detected deprecation usages across all targets.
    #[must_use]
    pub fn total_usages(&self) -> usize {
        self.targets.iter().map(|t| t.usages.len()).sum()
    }

    /// Return `true` if no deprecated API usages were detected.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_usages() == 0
    }

    /// Iterate over all unresolved class names encountered across every target.
    pub fn missing_classes(&self) -> impl Iterator<Item = &str> {
        self.targets
            .iter()
            .flat_map(|t| t.missing_classes.iter().map(String::as_str))
    }
}

/// Strategy for handling `META-INF/versions/<N>/` entries in multi-release JARs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MultiReleaseMode {
    /// Scan every `.class` entry in the JAR (base and all `META-INF/versions/*/` entries) in
    /// archive order, matching `OpenJDK` 25 `jdeprscan` behavior.
    #[default]
    AllEntries,
    /// Overlay `META-INF/versions/9..=release` onto base entries and scan only the effective
    /// classes for the configured target release.
    ReleaseOverlay(u16),
}

/// Configuration options controlling deprecation scanning and listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanOptions {
    /// Java SE release whose deprecated API catalog is used (`8..=25`, default `25`).
    pub release: u16,
    /// Limit scanning or listing strictly to APIs marked `forRemoval = true`.
    /// Cannot be used with `--release` 6, 7, or 8.
    pub for_removal: bool,
    /// Enable verbose output (`Processing class ...`).
    pub verbose: bool,
    /// Also detect deprecated types in annotations, generic `Signature` attributes, `MethodType` /
    /// `InvokeDynamic` descriptors, `Record` component attributes, and `PermittedSubclasses`
    /// beyond standard `OpenJDK` 25 `jdeprscan` output.
    pub include_extended_references: bool,
    /// How multi-release JAR files are traversed when scanning archives.
    pub multi_release: MultiReleaseMode,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            release: DEFAULT_RELEASE,
            for_removal: false,
            verbose: false,
            include_extended_references: false,
            multi_release: MultiReleaseMode::AllEntries,
        }
    }
}

impl ScanOptions {
    /// Set the target Java SE release (`8..=25`).
    #[must_use]
    pub const fn with_release(mut self, release: u16) -> Self {
        self.release = release;
        self
    }

    /// Enable or disable `--for-removal` filtering.
    #[must_use]
    pub const fn with_for_removal(mut self, for_removal: bool) -> Self {
        self.for_removal = for_removal;
        self
    }

    /// Enable or disable verbose progress output.
    #[must_use]
    pub const fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Enable or disable extended metadata scanning (annotations, generic `Signature` attributes,
    /// `MethodType` / `InvokeDynamic`, `Record` components, and `PermittedSubclasses`).
    #[must_use]
    pub const fn with_extended_references(mut self, include_extended_references: bool) -> Self {
        self.include_extended_references = include_extended_references;
        self
    }

    /// Set the multi-release JAR scanning mode.
    #[must_use]
    pub const fn with_multi_release(mut self, mode: MultiReleaseMode) -> Self {
        self.multi_release = mode;
        self
    }

    /// Validate that `release` and `for_removal` form a valid `OpenJDK` 25 configuration.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidRelease`] if `release` is outside `8..=25`, or
    /// [`Error::InvalidOption`] if `for_removal` is enabled for release `<= 8`.
    pub fn validate(&self) -> Result<()> {
        validate_release_and_removal(self.release, self.for_removal)
    }
}

/// Validate a `(release, for_removal)` pair against `OpenJDK` 25 rules.
///
/// # Errors
///
/// Returns [`Error::InvalidOption`] if `for_removal` is `true` and `release < 9`, or
/// [`Error::InvalidRelease`] if `release` is not in `8..=25`.
pub fn validate_release_and_removal(release: u16, for_removal: bool) -> Result<()> {
    if for_removal && release < MIN_FOR_REMOVAL_RELEASE {
        return Err(Error::InvalidOption(format!(
            "--for-removal cannot be used with --release {release}"
        )));
    }
    if !(MIN_RELEASE..=MAX_RELEASE).contains(&release) {
        return Err(Error::InvalidRelease(release.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_type_kind_and_deprecated_kind_methods() {
        let cases = [
            (ClassAccessFlags::PUBLIC, TypeKind::Class, "class"),
            (
                ClassAccessFlags::INTERFACE,
                TypeKind::Interface,
                "interface",
            ),
            (ClassAccessFlags::ENUM, TypeKind::Enum, "enum"),
            (
                ClassAccessFlags::INTERFACE | ClassAccessFlags::ANNOTATION,
                TypeKind::Annotation,
                "@interface",
            ),
        ];
        for (flags, expected_kind, keyword) in cases {
            let kind = TypeKind::from_access_flags(flags);
            assert_eq!(kind, expected_kind);
            assert_eq!(kind.keyword(), keyword);
            assert_eq!(kind.to_string(), keyword);
            assert_ne!(format!("{kind:?}"), "");
        }

        assert!(DeprecatedKind::Class.is_type());
        assert!(DeprecatedKind::Interface.is_type());
        assert!(DeprecatedKind::Enum.is_type());
        assert!(DeprecatedKind::Annotation.is_type());
        assert!(!DeprecatedKind::Constructor.is_type());
        assert!(!DeprecatedKind::Method.is_type());
        assert!(!DeprecatedKind::Field.is_type());

        assert_eq!(DeprecatedKind::Class.type_keyword(), Some("class"));
        assert_eq!(DeprecatedKind::Interface.type_keyword(), Some("interface"));
        assert_eq!(DeprecatedKind::Enum.type_keyword(), Some("enum"));
        assert_eq!(
            DeprecatedKind::Annotation.type_keyword(),
            Some("@interface")
        );
        assert_eq!(DeprecatedKind::Constructor.type_keyword(), None);
        assert_eq!(DeprecatedKind::Method.type_keyword(), None);
        assert_eq!(DeprecatedKind::Field.type_keyword(), None);
    }

    #[test]
    fn test_scan_options_builders_and_report_helpers() {
        let opts = ScanOptions::default()
            .with_release(21)
            .with_for_removal(true)
            .with_verbose(true)
            .with_extended_references(true)
            .with_multi_release(MultiReleaseMode::ReleaseOverlay(21));
        assert_eq!(opts.release, 21);
        assert!(opts.for_removal);
        assert!(opts.verbose);
        assert!(opts.include_extended_references);
        assert_eq!(opts.multi_release, MultiReleaseMode::ReleaseOverlay(21));
        assert!(opts.validate().is_ok());
        assert_eq!(opts.clone(), opts);
        assert_ne!(format!("{opts:?}"), "");

        let report = ScanReport {
            targets: vec![
                TargetScanResult {
                    header: TargetHeader::Directory("dir".to_string()),
                    classes_scanned: vec!["p/A".to_string()],
                    class_usage_counts: vec![0],
                    usages: Vec::new(),
                    missing_classes: vec!["p/Miss1".to_string()],
                },
                TargetScanResult {
                    header: TargetHeader::JarFile("a.jar".to_string()),
                    classes_scanned: Vec::new(),
                    class_usage_counts: Vec::new(),
                    usages: Vec::new(),
                    missing_classes: vec!["p/Miss2".to_string()],
                },
            ],
        };
        assert!(report.is_empty());
        assert_eq!(report.total_usages(), 0);
        assert_eq!(
            report.missing_classes().collect::<Vec<_>>(),
            vec!["p/Miss1", "p/Miss2"]
        );
        assert_eq!(report.clone(), report);
        assert_ne!(format!("{report:?}"), "");
    }
}
