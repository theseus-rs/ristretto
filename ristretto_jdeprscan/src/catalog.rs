//! Deprecated API catalog backed by built-in Java SE 8–25 tables and live bytecode scanning.

use crate::catalog_data::{CATALOG_DATA, LIST_DISPLAY_OVERRIDES};
use crate::error::Result;
use crate::model::{DeprecatedEntry, DeprecatedKind, TypeKind, validate_release_and_removal};
use ristretto_classfile::attributes::{Annotation, AnnotationElement, Attribute};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, FieldAccessFlags, MethodAccessFlags,
};
use std::collections::HashMap;
#[cfg(feature = "cli")]
use std::fs::{self, File};
#[cfg(feature = "cli")]
use std::io::Read;
#[cfg(feature = "cli")]
use std::path::Path;

const DEPRECATED_ANNOTATION_DESCRIPTOR: &str = "Ljava/lang/Deprecated;";

/// Indexed catalog of deprecated Java APIs (types, constructors, methods, and fields).
///
/// Can be constructed from the built-in authoritative Java SE release catalog
/// ([`DeprecatedCatalog::for_release`] for releases 8..=25) or populated dynamically by scanning
/// `.class` bytes, JAR files, directories, or runtime `JImage` (`lib/modules`) archives for
/// `@java.lang.Deprecated` annotations.
#[derive(Clone, Debug, Default)]
pub struct DeprecatedCatalog {
    entries: Vec<DeprecatedEntry>,
    types: HashMap<String, usize>,
    methods: HashMap<(String, String, String), usize>,
    fields: HashMap<(String, String), usize>,
}

impl DeprecatedCatalog {
    /// Create an empty catalog.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Load the built-in authoritative Java SE deprecated API catalog for the specified release
    /// (`8..=25`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidRelease`] if `release` is outside `8..=25`.
    pub fn for_release(release: u16) -> Result<Self> {
        Self::for_release_filtered(release, false)
    }

    /// Load the built-in authoritative Java SE deprecated API catalog for the specified release
    /// (`8..=25`), optionally filtering strictly to `forRemoval = true` APIs.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidOption`] if `for_removal` is `true` for release `< 9`, or
    /// [`crate::Error::InvalidRelease`] if `release` is outside `8..=25`.
    pub fn for_release_filtered(release: u16, for_removal: bool) -> Result<Self> {
        validate_release_and_removal(release, for_removal)?;

        let mut catalog = Self::empty();
        for line in CATALOG_DATA.lines() {
            if line.is_empty() {
                continue;
            }
            if let Some(mut entry) = parse_catalog_line(line, release) {
                if for_removal && !entry.for_removal {
                    continue;
                }
                if matches!(
                    entry.kind,
                    DeprecatedKind::Method | DeprecatedKind::Constructor
                ) && let Some(override_body) =
                    find_list_override(&entry.owner, &entry.name, &entry.descriptor)
                {
                    entry.list_display_override = Some(override_body.to_string());
                }
                catalog.add_entry(entry);
            }
        }
        Ok(catalog)
    }

    /// Build a catalog by scanning raw `.class` byte buffers for `@java.lang.Deprecated`
    /// annotations on classes, fields, constructors, and methods.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if any `.class` buffer cannot be parsed.
    pub fn from_classes(classes: &[&[u8]]) -> Result<Self> {
        let mut catalog = Self::empty();
        for bytes in classes {
            catalog.add_class_bytes(bytes)?;
        }
        Ok(catalog)
    }

    /// Build a catalog by scanning all `.class` resources in a JDK `JImage` (`lib/modules`)
    /// archive for public and protected `@java.lang.Deprecated` annotations.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::Archive`] if the `JImage` cannot be opened or read.
    #[cfg(feature = "cli")]
    pub fn from_jimage(path: &Path) -> Result<Self> {
        let image = ristretto_jimage::Image::from_file(path).map_err(|e| {
            crate::Error::Archive(format!("failed to open JImage {}: {e}", path.display()))
        })?;
        let mut catalog = Self::empty();
        for resource_res in &image {
            let Ok(resource) = resource_res else {
                continue;
            };
            if resource.extension() != "class" || resource.base() == "module-info" {
                continue;
            }
            if let Ok(class_file) = ClassFile::from_slice(resource.data()) {
                let _ = catalog.add_class_file_filtered(&class_file, true);
            }
        }
        Ok(catalog)
    }

    /// Build a catalog by scanning all `.class` entries in a JAR archive for
    /// `@java.lang.Deprecated` annotations.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::Io`], [`crate::Error::Archive`], or [`crate::Error::ClassFile`] if
    /// the JAR or any `.class` entry cannot be read.
    #[cfg(feature = "cli")]
    pub fn from_jar(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| {
            crate::Error::Archive(format!("failed to open JAR {}: {e}", path.display()))
        })?;
        let mut catalog = Self::empty();
        for idx in 0..zip.len() {
            let mut entry = zip.by_index(idx).map_err(|e| {
                crate::Error::Archive(format!("failed to read JAR entry {}: {e}", path.display()))
            })?;
            if entry.is_dir() {
                continue;
            }
            let Ok(name) = entry.name() else {
                continue;
            };
            let name = name.into_owned();
            if !Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
                || name.ends_with("module-info.class")
            {
                continue;
            }
            let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
            entry.read_to_end(&mut bytes)?;
            catalog.add_class_bytes(&bytes)?;
        }
        Ok(catalog)
    }

    /// Build a catalog by recursively scanning `.class` files in a directory for
    /// `@java.lang.Deprecated` annotations.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::Io`] or [`crate::Error::ClassFile`] if reading or parsing fails.
    #[cfg(feature = "cli")]
    pub fn from_directory(path: &Path) -> Result<Self> {
        let mut catalog = Self::empty();
        scan_dir_into_catalog(path, &mut catalog)?;
        Ok(catalog)
    }

    /// Add a single [`DeprecatedEntry`] to this catalog.
    pub fn add_entry(&mut self, entry: DeprecatedEntry) {
        let idx = self.entries.len();
        match entry.kind {
            DeprecatedKind::Class
            | DeprecatedKind::Interface
            | DeprecatedKind::Enum
            | DeprecatedKind::Annotation => {
                self.types.insert(entry.owner.clone(), idx);
            }
            DeprecatedKind::Constructor | DeprecatedKind::Method => {
                self.methods.insert(
                    (
                        entry.owner.clone(),
                        entry.name.clone(),
                        entry.descriptor.clone(),
                    ),
                    idx,
                );
            }
            DeprecatedKind::Field => {
                self.fields
                    .insert((entry.owner.clone(), entry.name.clone()), idx);
            }
        }
        self.entries.push(entry);
    }

    /// Merge all entries from `other` into this catalog.
    pub fn merge(&mut self, other: &Self) {
        for entry in &other.entries {
            self.add_entry(entry.clone());
        }
    }

    /// Parse raw `.class` bytes and add every `@java.lang.Deprecated` type, field, constructor,
    /// and method to this catalog.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `bytes` cannot be parsed as a class file.
    pub fn add_class_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let class_file = ClassFile::from_slice(bytes)?;
        self.add_class_file(&class_file)
    }

    /// Inspect a parsed [`ClassFile`] and add every `@java.lang.Deprecated` type, field,
    /// constructor, and method to this catalog.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `this_class` cannot be resolved from the constant
    /// pool.
    pub fn add_class_file(&mut self, class_file: &ClassFile<'_>) -> Result<()> {
        self.add_class_file_filtered(class_file, false)
    }

    /// Inspect a parsed [`ClassFile`] and add `@java.lang.Deprecated` entries, optionally
    /// restricting to `public`/`protected` API members.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `this_class` cannot be resolved from the constant
    /// pool.
    pub fn add_class_file_filtered(
        &mut self,
        class_file: &ClassFile<'_>,
        public_or_protected_only: bool,
    ) -> Result<()> {
        if class_file.access_flags.contains(ClassAccessFlags::MODULE) {
            return Ok(());
        }
        if public_or_protected_only && !class_file.access_flags.contains(ClassAccessFlags::PUBLIC) {
            return Ok(());
        }

        let cp = &class_file.constant_pool;
        let owner = class_file.class_name()?.to_str_lossy().into_owned();
        let type_kind = TypeKind::from_access_flags(class_file.access_flags);

        if let Some((since, for_removal)) =
            extract_deprecated_annotation(cp, &class_file.attributes)
        {
            let kind = match type_kind {
                TypeKind::Class => DeprecatedKind::Class,
                TypeKind::Interface => DeprecatedKind::Interface,
                TypeKind::Enum => DeprecatedKind::Enum,
                TypeKind::Annotation => DeprecatedKind::Annotation,
            };
            self.add_entry(DeprecatedEntry::new_type(
                kind,
                owner.clone(),
                since,
                for_removal,
            ));
        }

        for field in &class_file.fields {
            if public_or_protected_only
                && !field.access_flags.contains(FieldAccessFlags::PUBLIC)
                && !field.access_flags.contains(FieldAccessFlags::PROTECTED)
            {
                continue;
            }
            if let Some((since, for_removal)) = extract_deprecated_annotation(cp, &field.attributes)
                && let Ok(name) = cp.try_get_utf8(field.name_index)
                && let Ok(desc) = cp.try_get_utf8(field.descriptor_index)
            {
                self.add_entry(DeprecatedEntry::new_field(
                    owner.clone(),
                    name.to_str_lossy().into_owned(),
                    desc.to_str_lossy().into_owned(),
                    since,
                    for_removal,
                ));
            }
        }

        for method in &class_file.methods {
            if public_or_protected_only
                && !method.access_flags.contains(MethodAccessFlags::PUBLIC)
                && !method.access_flags.contains(MethodAccessFlags::PROTECTED)
            {
                continue;
            }
            if let Some((since, for_removal)) =
                extract_deprecated_annotation(cp, &method.attributes)
                && let Ok(name) = cp.try_get_utf8(method.name_index)
                && let Ok(desc) = cp.try_get_utf8(method.descriptor_index)
            {
                let name_str = name.to_str_lossy().into_owned();
                let desc_str = desc.to_str_lossy().into_owned();
                let entry = if name_str == "<init>" {
                    DeprecatedEntry::new_constructor(owner.clone(), desc_str, since, for_removal)
                } else {
                    DeprecatedEntry::new_method(
                        owner.clone(),
                        name_str,
                        desc_str,
                        since,
                        for_removal,
                    )
                };
                self.add_entry(entry);
            }
        }

        Ok(())
    }

    /// Look up a deprecated type by JVM internal name (e.g., `java/util/Observable`).
    #[must_use]
    pub fn find_type(
        &self,
        internal_name: &str,
        for_removal_only: bool,
    ) -> Option<&DeprecatedEntry> {
        let &idx = self.types.get(internal_name)?;
        let entry = self.entries.get(idx)?;
        if for_removal_only && !entry.for_removal {
            None
        } else {
            Some(entry)
        }
    }

    /// Look up a deprecated method or constructor by `(owner_internal, name, jvm_descriptor)`.
    #[must_use]
    pub fn find_method(
        &self,
        owner: &str,
        name: &str,
        descriptor: &str,
        for_removal_only: bool,
    ) -> Option<&DeprecatedEntry> {
        let key = (owner.to_string(), name.to_string(), descriptor.to_string());
        let &idx = self.methods.get(&key)?;
        let entry = self.entries.get(idx)?;
        if for_removal_only && !entry.for_removal {
            None
        } else {
            Some(entry)
        }
    }

    /// Look up a deprecated field by `(owner_internal, field_name)`.
    #[must_use]
    pub fn find_field(
        &self,
        owner: &str,
        name: &str,
        for_removal_only: bool,
    ) -> Option<&DeprecatedEntry> {
        let key = (owner.to_string(), name.to_string());
        let &idx = self.fields.get(&key)?;
        let entry = self.entries.get(idx)?;
        if for_removal_only && !entry.for_removal {
            None
        } else {
            Some(entry)
        }
    }

    /// Return all entries in this catalog, optionally filtered to `forRemoval = true`.
    #[must_use]
    pub fn entries(&self, for_removal_only: bool) -> Vec<&DeprecatedEntry> {
        self.entries
            .iter()
            .filter(|e| !for_removal_only || e.for_removal)
            .collect()
    }

    /// Return the total number of entries in this catalog.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` if this catalog contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Extract `since` and `forRemoval` from a `RuntimeVisibleAnnotations` `@java.lang.Deprecated`
/// annotation on a class, field, or method, if present.
#[must_use]
pub fn extract_deprecated_annotation(
    cp: &ConstantPool<'_>,
    attributes: &[Attribute],
) -> Option<(String, bool)> {
    for attr in attributes {
        if let Attribute::RuntimeVisibleAnnotations { annotations, .. } = attr {
            for annotation in annotations {
                if let Some(info) = parse_deprecated_annotation(cp, annotation) {
                    return Some(info);
                }
            }
        }
    }
    None
}

fn parse_deprecated_annotation(
    cp: &ConstantPool<'_>,
    annotation: &Annotation,
) -> Option<(String, bool)> {
    let type_desc = cp.try_get_utf8(annotation.type_index).ok()?.to_str_lossy();
    if type_desc != DEPRECATED_ANNOTATION_DESCRIPTOR {
        return None;
    }
    let mut since = String::new();
    let mut for_removal = false;
    for pair in &annotation.elements {
        let Ok(elem_name) = cp.try_get_utf8(pair.name_index) else {
            continue;
        };
        let elem_name = elem_name.to_str_lossy();
        match (elem_name.as_ref(), &pair.value) {
            ("since", AnnotationElement::String { const_value_index }) => {
                if let Ok(val) = cp.try_get_utf8(*const_value_index) {
                    since = val.to_str_lossy().into_owned();
                }
            }
            ("forRemoval", AnnotationElement::Boolean { const_value_index }) => {
                if let Ok(val) = cp.try_get_integer(*const_value_index) {
                    for_removal = *val != 0;
                }
            }
            _ => {}
        }
    }
    Some((since, for_removal))
}

fn parse_catalog_line(line: &str, release: u16) -> Option<DeprecatedEntry> {
    let mut parts = line.split('|');
    let kind_str = parts.next()?;
    let owner = parts.next()?;

    let (kind, name, descriptor, spans_str) = match kind_str {
        "C" => (DeprecatedKind::Class, "", "", parts.next()?),
        "I" => (DeprecatedKind::Interface, "", "", parts.next()?),
        "E" => (DeprecatedKind::Enum, "", "", parts.next()?),
        "A" => (DeprecatedKind::Annotation, "", "", parts.next()?),
        "K" => {
            let desc = parts.next()?;
            let spans = parts.next()?;
            (DeprecatedKind::Constructor, "<init>", desc, spans)
        }
        "F" => {
            let name = parts.next()?;
            let desc = parts.next()?;
            let spans = parts.next()?;
            (DeprecatedKind::Field, name, desc, spans)
        }
        "M" => {
            let name = parts.next()?;
            let desc = parts.next()?;
            let spans = parts.next()?;
            (DeprecatedKind::Method, name, desc, spans)
        }
        _ => return None,
    };

    let (since, for_removal) = match_release_span(spans_str, release)?;
    Some(DeprecatedEntry {
        kind,
        owner: owner.to_string(),
        name: name.to_string(),
        descriptor: descriptor.to_string(),
        since: since.to_string(),
        for_removal,
        list_display_override: None,
    })
}

fn match_release_span(spans_str: &str, release: u16) -> Option<(&str, bool)> {
    for span in spans_str.split(',') {
        let mut fields = span.split(':');
        let range = fields.next()?;
        let since = fields.next()?;
        let rem = fields.next()?;
        let (start_s, end_s) = range.split_once('-')?;
        let start: u16 = start_s.parse().ok()?;
        let end: u16 = end_s.parse().ok()?;
        if (start..=end).contains(&release) {
            return Some((since, rem == "1"));
        }
    }
    None
}

fn find_list_override(owner: &str, name: &str, descriptor: &str) -> Option<&'static str> {
    LIST_DISPLAY_OVERRIDES
        .iter()
        .find(|&&(o, n, d, _)| o == owner && n == name && d == descriptor)
        .map(|&(_, _, _, display)| display)
}

#[cfg(feature = "cli")]
fn scan_dir_into_catalog(dir: &Path, catalog: &mut DeprecatedCatalog) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            scan_dir_into_catalog(&path, catalog)?;
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("class"))
            && path.file_name().and_then(|n| n.to_str()) != Some("module-info.class")
        {
            let bytes = fs::read(&path)?;
            catalog.add_class_bytes(&bytes)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MAX_RELEASE, MIN_RELEASE};

    #[test]
    fn test_catalog_loads_all_supported_releases() {
        let expected_counts = [
            (8u16, 470usize),
            (9, 626),
            (10, 622),
            (11, 583),
            (12, 612),
            (13, 614),
            (14, 610),
            (15, 622),
            (16, 638),
            (17, 656),
            (18, 662),
            (19, 669),
            (20, 680),
            (21, 679),
            (22, 678),
            (23, 693),
            (24, 696),
            (25, 720),
        ];
        for (release, count) in expected_counts {
            let catalog = DeprecatedCatalog::for_release(release).unwrap();
            assert_eq!(catalog.len(), count, "entry count for release {release}");
        }
        assert!(DeprecatedCatalog::for_release(MIN_RELEASE - 1).is_err());
        assert!(DeprecatedCatalog::for_release(MAX_RELEASE + 1).is_err());
        assert!(DeprecatedCatalog::for_release_filtered(8, true).is_err());
    }

    #[test]
    fn test_catalog_tracks_for_removal_transitions() {
        let c11 = DeprecatedCatalog::for_release(11).unwrap();
        let int_ctor_11 = c11
            .find_method("java/lang/Integer", "<init>", "(I)V", false)
            .unwrap();
        assert_eq!(int_ctor_11.since, "9");
        assert!(!int_ctor_11.for_removal);

        let c21 = DeprecatedCatalog::for_release(21).unwrap();
        let int_ctor_21 = c21
            .find_method("java/lang/Integer", "<init>", "(I)V", true)
            .unwrap();
        assert_eq!(int_ctor_21.since, "9");
        assert!(int_ctor_21.for_removal);

        let c25 = DeprecatedCatalog::for_release(25).unwrap();
        let finalize = c25
            .find_method("java/lang/Object", "finalize", "()V", true)
            .unwrap();
        assert_eq!(finalize.since, "9");
        assert!(finalize.for_removal);

        let sm = c25.find_type("java/lang/SecurityManager", true).unwrap();
        assert_eq!(sm.since, "17");
        assert!(sm.for_removal);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "tests catalog merge, visibility filtering, malformed annotations, and line parsing"
    )]
    fn test_catalog_merge_filtered_annotations_and_line_parsing() {
        use ristretto_classfile::attributes::AnnotationValuePair;
        use ristretto_classfile::{BaseType, Field, FieldType, JAVA_21, Method};

        // Merge + Clone + Debug + find_type for_removal filter returning None
        let mut c1 = DeprecatedCatalog::empty();
        c1.add_entry(DeprecatedEntry::new_type(
            DeprecatedKind::Class,
            "p/OldClass",
            "11",
            false,
        ));
        let mut c2 = DeprecatedCatalog::empty();
        c2.add_entry(DeprecatedEntry::new_field(
            "p/OldClass",
            "OLD_F",
            "I",
            "11",
            false,
        ));
        c1.merge(&c2);
        let cloned = c1.clone();
        assert_eq!(cloned.len(), 2);
        assert_ne!(format!("{cloned:?}"), "");
        assert!(cloned.find_type("p/OldClass", true).is_none());
        assert!(cloned.find_field("p/OldClass", "OLD_F", true).is_none());

        // MODULE class is ignored by add_class_file_filtered
        let mut module_pool = ConstantPool::default();
        let mod_cls = module_pool.add_class("module-info").unwrap();
        let module_file = ClassFile {
            version: JAVA_21,
            constant_pool: module_pool,
            access_flags: ClassAccessFlags::MODULE,
            this_class: mod_cls,
            super_class: 0,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut filtered = DeprecatedCatalog::empty();
        filtered
            .add_class_file_filtered(&module_file, true)
            .unwrap();
        assert!(filtered.is_empty());

        // Public deprecated @interface with protected/private/constructor members and malformed annotation elements
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("p/OldAnno").unwrap();
        let rva_name = cp.add_utf8("RuntimeVisibleAnnotations").unwrap();
        let dep_desc = cp.add_utf8("Ljava/lang/Deprecated;").unwrap();
        let since_name = cp.add_utf8("since").unwrap();
        let rem_name = cp.add_utf8("forRemoval").unwrap();
        let other_name = cp.add_utf8("extra").unwrap();
        let extra_val = cp.add_utf8("ignored").unwrap();
        let bad_int_idx = cp.add_utf8("not_an_int").unwrap();
        let bad_str_idx = cp.add_integer(7).unwrap();

        let priv_f = cp.add_utf8("privF").unwrap();
        let prot_f = cp.add_utf8("protF").unwrap();
        let int_desc = cp.add_utf8("I").unwrap();
        let init_name = cp.add_utf8("<init>").unwrap();
        let void_desc = cp.add_utf8("()V").unwrap();
        let priv_m = cp.add_utf8("privM").unwrap();

        let dep_anno = Annotation {
            type_index: dep_desc,
            elements: vec![
                AnnotationValuePair {
                    name_index: 999, // invalid elem name_index
                    value: AnnotationElement::String {
                        const_value_index: extra_val,
                    },
                },
                AnnotationValuePair {
                    name_index: since_name,
                    value: AnnotationElement::String {
                        const_value_index: bad_str_idx, // not utf8
                    },
                },
                AnnotationValuePair {
                    name_index: rem_name,
                    value: AnnotationElement::Boolean {
                        const_value_index: bad_int_idx, // not integer
                    },
                },
                AnnotationValuePair {
                    name_index: other_name,
                    value: AnnotationElement::String {
                        const_value_index: extra_val,
                    },
                },
            ],
        };

        let anno_cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::INTERFACE
                | ClassAccessFlags::ANNOTATION,
            this_class: this_cls,
            super_class: 0,
            interfaces: Vec::new(),
            fields: vec![
                Field {
                    access_flags: FieldAccessFlags::PRIVATE,
                    name_index: priv_f,
                    descriptor_index: int_desc,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: vec![Attribute::RuntimeVisibleAnnotations {
                        name_index: rva_name,
                        annotations: vec![dep_anno.clone()],
                    }],
                },
                Field {
                    access_flags: FieldAccessFlags::PROTECTED,
                    name_index: prot_f,
                    descriptor_index: int_desc,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: vec![Attribute::RuntimeVisibleAnnotations {
                        name_index: rva_name,
                        annotations: vec![dep_anno.clone()],
                    }],
                },
            ],
            methods: vec![
                Method {
                    access_flags: MethodAccessFlags::PRIVATE,
                    name_index: priv_m,
                    descriptor_index: void_desc,
                    attributes: vec![Attribute::RuntimeVisibleAnnotations {
                        name_index: rva_name,
                        annotations: vec![dep_anno.clone()],
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PROTECTED,
                    name_index: init_name,
                    descriptor_index: void_desc,
                    attributes: vec![Attribute::RuntimeVisibleAnnotations {
                        name_index: rva_name,
                        annotations: vec![dep_anno.clone()],
                    }],
                },
            ],
            attributes: vec![Attribute::RuntimeVisibleAnnotations {
                name_index: rva_name,
                annotations: vec![dep_anno],
            }],
            code_source_url: None,
        };
        filtered.add_class_file_filtered(&anno_cf, true).unwrap();
        let entry = filtered.find_type("p/OldAnno", false).unwrap();
        assert_eq!(entry.kind, DeprecatedKind::Annotation);
        assert!(filtered.find_field("p/OldAnno", "privF", false).is_none());
        assert!(filtered.find_field("p/OldAnno", "protF", false).is_some());
        assert!(
            filtered
                .find_method("p/OldAnno", "privM", "()V", false)
                .is_none()
        );
        assert!(
            filtered
                .find_method("p/OldAnno", "<init>", "()V", false)
                .is_some()
        );

        // parse_catalog_line enum ("E") and unknown tag ("Z")
        let enum_entry = parse_catalog_line("E|p/OldEnum|9-25:9:0", 25).unwrap();
        assert_eq!(enum_entry.kind, DeprecatedKind::Enum);
        assert!(parse_catalog_line("Z|p/Unknown|9-25:9:0", 25).is_none());
    }

    #[cfg(feature = "cli")]
    #[test]
    fn test_catalog_from_jimage_jar_and_directory_edge_cases() {
        use ristretto_classfile::JAVA_21;
        use std::io::Write;
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;

        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().unwrap();

        // Build a minimal deprecated public class
        let dep_bytes = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("p/DepPublic").unwrap();
            let super_cls = cp.add_class("java/lang/Object").unwrap();
            let rva = cp.add_utf8("RuntimeVisibleAnnotations").unwrap();
            let dep = cp.add_utf8("Ljava/lang/Deprecated;").unwrap();
            let cf = ClassFile {
                version: JAVA_21,
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: this_cls,
                super_class: super_cls,
                interfaces: Vec::new(),
                fields: Vec::new(),
                methods: Vec::new(),
                attributes: vec![Attribute::RuntimeVisibleAnnotations {
                    name_index: rva,
                    annotations: vec![Annotation {
                        type_index: dep,
                        elements: Vec::new(),
                    }],
                }],
                code_source_url: None,
            };
            let mut bytes = Vec::new();
            cf.to_bytes(&mut bytes).unwrap();
            bytes
        };

        // 1. from_jimage: nonexistent file -> Error::Archive
        assert!(DeprecatedCatalog::from_jimage(&dir.path().join("missing.modules")).is_err());

        // 2. from_jimage: synthetic JImage with valid class, corrupt class, module-info, txt
        let jimage_path = dir.path().join("synthetic.modules");
        let mut writer = ristretto_jimage::ImageWriter::new();
        writer
            .add_resource("/demo.mod/p/DepPublic.class", dep_bytes.clone())
            .unwrap();
        writer
            .add_resource("/demo.mod/p/Corrupt.class", b"not bytecode".to_vec())
            .unwrap();
        writer
            .add_resource("/demo.mod/module-info.class", b"ignored".to_vec())
            .unwrap();
        writer
            .add_resource("/demo.mod/readme.txt", b"hello".to_vec())
            .unwrap();
        writer.write_to_file(&jimage_path).unwrap();

        let jimg_cat = DeprecatedCatalog::from_jimage(&jimage_path).unwrap();
        assert!(jimg_cat.find_type("p/DepPublic", false).is_some());

        // Truncate payload so image.iter() yields Err on a resource (exercises Err continue)
        let trunc_path = dir.path().join("truncated.modules");
        let mut raw = fs::read(&jimage_path).unwrap();
        raw.truncate(raw.len().saturating_sub(20));
        fs::write(&trunc_path, &raw).unwrap();
        let _ = DeprecatedCatalog::from_jimage(&trunc_path).unwrap();

        // 3. from_jar: corrupt JAR -> Err(Archive)
        let bad_jar = dir.path().join("bad.jar");
        fs::write(&bad_jar, b"not a zip").unwrap();
        assert!(DeprecatedCatalog::from_jar(&bad_jar).is_err());

        // 4. from_jar: directory entry, readme, module-info, valid class
        let good_jar = dir.path().join("good.jar");
        {
            let file = File::create(&good_jar).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.add_directory("p/", opts).unwrap();
            zip.start_file("README.txt", opts).unwrap();
            zip.write_all(b"hi").unwrap();
            zip.start_file("module-info.class", opts).unwrap();
            zip.write_all(b"skip").unwrap();
            zip.start_file("p/DepPublic.class", opts).unwrap();
            zip.write_all(&dep_bytes).unwrap();
            zip.finish().unwrap();
        }
        let jar_cat = DeprecatedCatalog::from_jar(&good_jar).unwrap();
        assert!(jar_cat.find_type("p/DepPublic", false).is_some());

        // 5. from_jar: corrupted local file header with intact central directory -> by_index Err
        let corrupt_entry_jar = dir.path().join("corrupt_entry.jar");
        let mut jar_bytes = fs::read(&good_jar).unwrap();
        if let Some(first_four) = jar_bytes.get_mut(0..4) {
            first_four.copy_from_slice(b"XXXX");
        }
        fs::write(&corrupt_entry_jar, &jar_bytes).unwrap();
        assert!(DeprecatedCatalog::from_jar(&corrupt_entry_jar).is_err());

        // 6. from_directory: nested subdir + module-info.class + non-class file
        let nested_dir = dir.path().join("scan_dir");
        fs::create_dir_all(nested_dir.join("sub")).unwrap();
        fs::write(nested_dir.join("sub/DepPublic.class"), &dep_bytes).unwrap();
        fs::write(nested_dir.join("module-info.class"), b"skip").unwrap();
        fs::write(nested_dir.join("notes.txt"), b"skip").unwrap();
        let dir_cat = DeprecatedCatalog::from_directory(&nested_dir).unwrap();
        assert!(dir_cat.find_type("p/DepPublic", false).is_some());
    }
}
