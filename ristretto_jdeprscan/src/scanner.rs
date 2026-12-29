//! Bytecode deprecation scanner operating on [`ClassFile`] structures.

use crate::catalog::DeprecatedCatalog;
use crate::descriptor::{
    class_from_constant_name, class_from_field_descriptor, extract_signature_internal_classes,
    parse_method_descriptor_classes,
};
use crate::error::Result;
use crate::hierarchy::HierarchyResolver;
use crate::model::{
    DeprecationUsage, ScanOptions, ScanReport, TargetHeader, TargetScanResult, TypeKind, UsageKind,
};
use ristretto_classfile::attributes::{Annotation, AnnotationElement, Attribute, TypeAnnotation};
use ristretto_classfile::{ClassAccessFlags, ClassFile, Constant, ConstantPool};
use std::collections::BTreeSet;

/// Stateful deprecation scanner combining a [`DeprecatedCatalog`], [`ScanOptions`], and
/// [`HierarchyResolver`].
#[derive(Debug)]
pub struct Scanner<'a> {
    catalog: &'a DeprecatedCatalog,
    options: &'a ScanOptions,
    resolver: HierarchyResolver,
}

impl<'a> Scanner<'a> {
    /// Create a scanner with the default offline [`HierarchyResolver`].
    #[must_use]
    pub fn new(catalog: &'a DeprecatedCatalog, options: &'a ScanOptions) -> Self {
        Self {
            catalog,
            options,
            resolver: HierarchyResolver::new(),
        }
    }

    /// Create a scanner using an explicit [`HierarchyResolver`].
    #[must_use]
    pub fn with_resolver(
        catalog: &'a DeprecatedCatalog,
        options: &'a ScanOptions,
        resolver: HierarchyResolver,
    ) -> Self {
        Self {
            catalog,
            options,
            resolver,
        }
    }

    /// Borrow the underlying [`HierarchyResolver`] mutably (e.g., to pre-register classes).
    pub fn resolver_mut(&mut self) -> &mut HierarchyResolver {
        &mut self.resolver
    }

    /// Borrow the underlying [`HierarchyResolver`].
    #[must_use]
    pub fn resolver(&self) -> &HierarchyResolver {
        &self.resolver
    }

    /// Scan a single parsed [`ClassFile`] and return all detected deprecation usages in `OpenJDK` 25
    /// `jdeprscan` order.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `this_class` cannot be resolved from the constant
    /// pool.
    #[expect(
        clippy::too_many_lines,
        reason = "implements the sequential OpenJDK 25 jdeprscan class-file analysis passes"
    )]
    pub fn scan_class_file(&mut self, class_file: &ClassFile<'_>) -> Result<Vec<DeprecationUsage>> {
        if class_file.access_flags.contains(ClassAccessFlags::MODULE) {
            return Ok(Vec::new());
        }

        let cp = &class_file.constant_pool;
        let source_kind = TypeKind::from_access_flags(class_file.access_flags);
        let source_class = class_file.class_name()?.to_str_lossy().into_owned();
        let for_removal = self.options.for_removal;
        let mut usages = Vec::new();

        // 1. Superclass (`extends deprecated class ...`)
        let super_name = if class_file.super_class != 0 {
            cp.try_get_class(class_file.super_class)
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
        } else {
            None
        };
        if let Some(sup) = &super_name
            && let Some(entry) = self.catalog.find_type(sup, for_removal)
        {
            usages.push(DeprecationUsage {
                source_kind,
                source_class: source_class.clone(),
                usage_kind: UsageKind::ExtendsClass,
                target: entry.clone(),
            });
        }

        // 2. Implemented/extended interfaces (`implements deprecated interface ...`)
        let mut interfaces = Vec::with_capacity(class_file.interfaces.len());
        for &iface_idx in &class_file.interfaces {
            if let Ok(iface) = cp.try_get_class(iface_idx) {
                let iface_str = iface.to_str_lossy().into_owned();
                if let Some(entry) = self.catalog.find_type(&iface_str, for_removal) {
                    usages.push(DeprecationUsage {
                        source_kind,
                        source_class: source_class.clone(),
                        usage_kind: UsageKind::ImplementsInterface,
                        target: entry.clone(),
                    });
                }
                interfaces.push(iface_str);
            }
        }

        // 3. Constant pool pass A: `CONSTANT_Class` entries in CP index order.
        for constant in cp {
            if let Constant::Class(name_index) = constant
                && let Ok(raw) = cp.try_get_utf8(*name_index)
            {
                let raw_str = raw.to_str_lossy();
                if let Some(internal) = class_from_constant_name(&raw_str)
                    && let Some(entry) = self.catalog.find_type(internal, for_removal)
                {
                    usages.push(DeprecationUsage {
                        source_kind,
                        source_class: source_class.clone(),
                        usage_kind: UsageKind::UsesClass,
                        target: entry.clone(),
                    });
                }
            }
        }

        // 4. Constant pool pass B: `CONSTANT_Methodref` entries in CP index order.
        for constant in cp {
            if let Constant::MethodRef {
                class_index,
                name_and_type_index,
            } = constant
            {
                self.check_method_ref(
                    cp,
                    *class_index,
                    *name_and_type_index,
                    source_kind,
                    &source_class,
                    &mut usages,
                );
            }
        }

        // 5. Constant pool pass C: `CONSTANT_InterfaceMethodref` entries in CP index order.
        for constant in cp {
            if let Constant::InterfaceMethodRef {
                class_index,
                name_and_type_index,
            } = constant
            {
                self.check_method_ref(
                    cp,
                    *class_index,
                    *name_and_type_index,
                    source_kind,
                    &source_class,
                    &mut usages,
                );
            }
        }

        // 6. Constant pool pass D: `CONSTANT_Fieldref` entries in CP index order.
        for constant in cp {
            if let Constant::FieldRef {
                class_index,
                name_and_type_index,
            } = constant
            {
                self.check_field_ref(
                    cp,
                    *class_index,
                    *name_and_type_index,
                    source_kind,
                    &source_class,
                    &mut usages,
                );
            }
        }

        // 7. Declared fields (`has field named <name> of deprecated type <type>`).
        for field in &class_file.fields {
            if let Ok(field_name) = cp.try_get_utf8(field.name_index)
                && let Ok(field_desc) = cp.try_get_utf8(field.descriptor_index)
            {
                let desc_str = field_desc.to_str_lossy();
                if let Some(type_internal) = class_from_field_descriptor(&desc_str)
                    && let Some(entry) = self.catalog.find_type(type_internal, for_removal)
                {
                    usages.push(DeprecationUsage {
                        source_kind,
                        source_class: source_class.clone(),
                        usage_kind: UsageKind::FieldType {
                            field_name: field_name.to_str_lossy().into_owned(),
                        },
                        target: entry.clone(),
                    });
                }
            }
        }

        // 8. Declared methods: parameter types, return type, and override check.
        for method in &class_file.methods {
            let Ok(method_name) = cp.try_get_utf8(method.name_index) else {
                continue;
            };
            let Ok(method_desc) = cp.try_get_utf8(method.descriptor_index) else {
                continue;
            };
            let method_name_str = method_name.to_str_lossy();
            let method_desc_str = method_desc.to_str_lossy();
            let parsed_desc = parse_method_descriptor_classes(&method_desc_str);

            for param_class in parsed_desc.parameter_classes {
                if let Some(entry) = self.catalog.find_type(param_class, for_removal) {
                    usages.push(DeprecationUsage {
                        source_kind,
                        source_class: source_class.clone(),
                        usage_kind: UsageKind::MethodParameter {
                            method_name: method_name_str.clone().into_owned(),
                        },
                        target: entry.clone(),
                    });
                }
            }

            if let Some(ret_class) = parsed_desc.return_class
                && let Some(entry) = self.catalog.find_type(ret_class, for_removal)
            {
                usages.push(DeprecationUsage {
                    source_kind,
                    source_class: source_class.clone(),
                    usage_kind: UsageKind::MethodReturn {
                        method_name: method_name_str.clone().into_owned(),
                    },
                    target: entry.clone(),
                });
            }

            if let Some(overridden) = self.resolver.resolve_method_override(
                super_name.as_deref(),
                &interfaces,
                &method_name_str,
                &method_desc_str,
                self.catalog,
                for_removal,
            ) {
                usages.push(DeprecationUsage {
                    source_kind,
                    source_class: source_class.clone(),
                    usage_kind: UsageKind::OverridesMethod,
                    target: overridden,
                });
            }
        }

        // 9. Optional extended metadata scan (annotations, generic signatures, MethodType /
        // InvokeDynamic, Record components, PermittedSubclasses).
        if self.options.include_extended_references {
            self.scan_extended_references(class_file, source_kind, &source_class, &mut usages);
        }

        Ok(usages)
    }

    /// Scan a collection of raw `.class` byte buffers as a single target, pre-registering all
    /// classes in the resolver so cross-class overrides and inherited references resolve cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if any `.class` buffer cannot be parsed.
    pub fn scan_class_bytes_batch(
        &mut self,
        header: TargetHeader,
        class_bytes: &[&[u8]],
    ) -> Result<TargetScanResult> {
        let mut parsed = Vec::with_capacity(class_bytes.len());
        for bytes in class_bytes {
            let cf = ClassFile::from_slice(bytes)?;
            self.resolver.register_class_file(&cf)?;
            parsed.push(cf);
        }

        let missing_start = self.resolver.missing_classes().len();
        let mut classes_scanned = Vec::new();
        let mut class_usage_counts = Vec::new();
        let mut usages = Vec::new();

        for cf in &parsed {
            if cf.access_flags.contains(ClassAccessFlags::MODULE) {
                continue;
            }
            let name = cf.class_name()?.to_str_lossy().into_owned();
            let found = self.scan_class_file(cf)?;
            classes_scanned.push(name);
            class_usage_counts.push(found.len());
            usages.extend(found);
        }

        let missing_classes = self.resolver.take_new_missing(missing_start);
        Ok(TargetScanResult {
            header,
            classes_scanned,
            class_usage_counts,
            usages,
            missing_classes,
        })
    }

    /// Scan a single raw `.class` byte buffer into a [`ScanReport`].
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `bytes` cannot be parsed.
    pub fn scan_bytes(&mut self, bytes: &[u8]) -> Result<ScanReport> {
        let target = self.scan_class_bytes_batch(TargetHeader::None, &[bytes])?;
        Ok(ScanReport {
            targets: vec![target],
        })
    }

    fn check_method_ref(
        &mut self,
        cp: &ConstantPool<'_>,
        class_index: u16,
        name_and_type_index: u16,
        source_kind: TypeKind,
        source_class: &str,
        usages: &mut Vec<DeprecationUsage>,
    ) {
        let Ok(owner) = cp.try_get_class(class_index) else {
            return;
        };
        let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(name_and_type_index) else {
            return;
        };
        let Ok(name) = cp.try_get_utf8(*name_idx) else {
            return;
        };
        let Ok(desc) = cp.try_get_utf8(*desc_idx) else {
            return;
        };
        let owner_str = owner.to_str_lossy();
        let name_str = name.to_str_lossy();
        let desc_str = desc.to_str_lossy();

        if let Some(entry) = self.resolver.resolve_method_call(
            &owner_str,
            &name_str,
            &desc_str,
            self.catalog,
            self.options.for_removal,
        ) {
            usages.push(DeprecationUsage {
                source_kind,
                source_class: source_class.to_string(),
                usage_kind: UsageKind::UsesMethod,
                target: entry,
            });
        }
    }

    fn check_field_ref(
        &mut self,
        cp: &ConstantPool<'_>,
        class_index: u16,
        name_and_type_index: u16,
        source_kind: TypeKind,
        source_class: &str,
        usages: &mut Vec<DeprecationUsage>,
    ) {
        let Ok(owner) = cp.try_get_class(class_index) else {
            return;
        };
        let Ok((name_idx, _)) = cp.try_get_name_and_type(name_and_type_index) else {
            return;
        };
        let Ok(name) = cp.try_get_utf8(*name_idx) else {
            return;
        };
        let owner_str = owner.to_str_lossy();
        let name_str = name.to_str_lossy();

        if let Some(entry) = self.resolver.resolve_field_access(
            &owner_str,
            &name_str,
            self.catalog,
            self.options.for_removal,
        ) {
            usages.push(DeprecationUsage {
                source_kind,
                source_class: source_class.to_string(),
                usage_kind: UsageKind::UsesField,
                target: entry,
            });
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "scans annotations, signatures, MethodType/InvokeDynamic, Record, and PermittedSubclasses"
    )]
    fn scan_extended_references(
        &self,
        class_file: &ClassFile<'_>,
        source_kind: TypeKind,
        source_class: &str,
        usages: &mut Vec<DeprecationUsage>,
    ) {
        let cp = &class_file.constant_pool;
        let for_removal = self.options.for_removal;

        // Annotations (class, fields, methods, parameters, type annotations, AnnotationDefault)
        let mut annotation_types = BTreeSet::new();
        collect_attr_annotations(cp, &class_file.attributes, &mut annotation_types);
        for field in &class_file.fields {
            collect_attr_annotations(cp, &field.attributes, &mut annotation_types);
        }
        for method in &class_file.methods {
            collect_attr_annotations(cp, &method.attributes, &mut annotation_types);
        }
        for anno_internal in annotation_types {
            if let Some(entry) = self.catalog.find_type(&anno_internal, for_removal) {
                usages.push(DeprecationUsage {
                    source_kind,
                    source_class: source_class.to_string(),
                    usage_kind: UsageKind::Annotation,
                    target: entry.clone(),
                });
            }
        }

        // Generic `Signature` attributes on class, fields, methods, and record components
        let mut sig_types = BTreeSet::new();
        collect_attr_signatures(cp, &class_file.attributes, &mut sig_types);
        for field in &class_file.fields {
            collect_attr_signatures(cp, &field.attributes, &mut sig_types);
        }
        for method in &class_file.methods {
            collect_attr_signatures(cp, &method.attributes, &mut sig_types);
        }
        for sig_internal in sig_types {
            if let Some(entry) = self.catalog.find_type(&sig_internal, for_removal) {
                usages.push(DeprecationUsage {
                    source_kind,
                    source_class: source_class.to_string(),
                    usage_kind: UsageKind::GenericSignature,
                    target: entry.clone(),
                });
            }
        }

        // `MethodType` and `InvokeDynamic` / `Dynamic` descriptors in constant pool
        let mut mt_types = BTreeSet::new();
        for constant in cp {
            match constant {
                Constant::MethodType(desc_idx) => {
                    if let Ok(desc) = cp.try_get_utf8(*desc_idx) {
                        collect_method_descriptor_classes(&desc.to_str_lossy(), &mut mt_types);
                    }
                }
                Constant::InvokeDynamic {
                    name_and_type_index,
                    ..
                }
                | Constant::Dynamic {
                    name_and_type_index,
                    ..
                } => {
                    if let Ok((_, desc_idx)) = cp.try_get_name_and_type(*name_and_type_index)
                        && let Ok(desc) = cp.try_get_utf8(*desc_idx)
                    {
                        let s = desc.to_str_lossy();
                        if s.starts_with('(') {
                            collect_method_descriptor_classes(&s, &mut mt_types);
                        } else if let Some(cls) = class_from_field_descriptor(&s) {
                            mt_types.insert(cls.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        for mt_internal in mt_types {
            if let Some(entry) = self.catalog.find_type(&mt_internal, for_removal) {
                usages.push(DeprecationUsage {
                    source_kind,
                    source_class: source_class.to_string(),
                    usage_kind: UsageKind::MethodType,
                    target: entry.clone(),
                });
            }
        }

        // `Record` components and `PermittedSubclasses`
        for attr in &class_file.attributes {
            match attr {
                Attribute::Record { records, .. } => {
                    for comp in records {
                        if let Ok(name) = cp.try_get_utf8(comp.name_index)
                            && let Ok(desc) = cp.try_get_utf8(comp.descriptor_index)
                            && let Some(cls) = class_from_field_descriptor(&desc.to_str_lossy())
                            && let Some(entry) = self.catalog.find_type(cls, for_removal)
                        {
                            usages.push(DeprecationUsage {
                                source_kind,
                                source_class: source_class.to_string(),
                                usage_kind: UsageKind::RecordComponent {
                                    component_name: name.to_str_lossy().into_owned(),
                                },
                                target: entry.clone(),
                            });
                        }
                    }
                }
                Attribute::PermittedSubclasses { class_indexes, .. } => {
                    for &idx in class_indexes {
                        if let Ok(cls) = cp.try_get_class(idx) {
                            let cls_str = cls.to_str_lossy();
                            if let Some(entry) = self.catalog.find_type(&cls_str, for_removal) {
                                usages.push(DeprecationUsage {
                                    source_kind,
                                    source_class: source_class.to_string(),
                                    usage_kind: UsageKind::PermittedSubclass,
                                    target: entry.clone(),
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn collect_method_descriptor_classes(descriptor: &str, out: &mut BTreeSet<String>) {
    let parsed = parse_method_descriptor_classes(descriptor);
    for p in parsed.parameter_classes {
        out.insert(p.to_string());
    }
    if let Some(r) = parsed.return_class {
        out.insert(r.to_string());
    }
}

fn collect_attr_signatures(
    cp: &ConstantPool<'_>,
    attributes: &[Attribute],
    out: &mut BTreeSet<String>,
) {
    for attr in attributes {
        match attr {
            Attribute::Signature {
                signature_index, ..
            } => {
                if let Ok(sig) = cp.try_get_utf8(*signature_index) {
                    extract_signature_internal_classes(&sig.to_str_lossy(), out);
                }
            }
            Attribute::Record { records, .. } => {
                for comp in records {
                    collect_attr_signatures(cp, &comp.attributes, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_attr_annotations(
    cp: &ConstantPool<'_>,
    attributes: &[Attribute],
    out: &mut BTreeSet<String>,
) {
    for attr in attributes {
        match attr {
            Attribute::RuntimeVisibleAnnotations { annotations, .. }
            | Attribute::RuntimeInvisibleAnnotations { annotations, .. } => {
                for anno in annotations {
                    collect_annotation(cp, anno, out);
                }
            }
            Attribute::RuntimeVisibleParameterAnnotations {
                parameter_annotations,
                ..
            }
            | Attribute::RuntimeInvisibleParameterAnnotations {
                parameter_annotations,
                ..
            } => {
                for param in parameter_annotations {
                    for anno in &param.annotations {
                        collect_annotation(cp, anno, out);
                    }
                }
            }
            Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            }
            | Attribute::RuntimeInvisibleTypeAnnotations {
                type_annotations, ..
            } => {
                for ta in type_annotations {
                    collect_type_annotation(cp, ta, out);
                }
            }
            Attribute::AnnotationDefault { element, .. } => {
                collect_annotation_element(cp, element, out);
            }
            Attribute::Record { records, .. } => {
                for comp in records {
                    collect_attr_annotations(cp, &comp.attributes, out);
                }
            }
            Attribute::Code {
                attributes: code_attrs,
                ..
            } => {
                collect_attr_annotations(cp, code_attrs, out);
            }
            _ => {}
        }
    }
}

fn collect_annotation(cp: &ConstantPool<'_>, anno: &Annotation, out: &mut BTreeSet<String>) {
    if let Ok(desc) = cp.try_get_utf8(anno.type_index)
        && let Some(cls) = class_from_field_descriptor(&desc.to_str_lossy())
    {
        out.insert(cls.to_string());
    }
    for pair in &anno.elements {
        collect_annotation_element(cp, &pair.value, out);
    }
}

fn collect_type_annotation(
    cp: &ConstantPool<'_>,
    anno: &TypeAnnotation,
    out: &mut BTreeSet<String>,
) {
    if let Ok(desc) = cp.try_get_utf8(anno.type_index)
        && let Some(cls) = class_from_field_descriptor(&desc.to_str_lossy())
    {
        out.insert(cls.to_string());
    }
    for pair in &anno.elements {
        collect_annotation_element(cp, &pair.value, out);
    }
}

fn collect_annotation_element(
    cp: &ConstantPool<'_>,
    element: &AnnotationElement,
    out: &mut BTreeSet<String>,
) {
    match element {
        AnnotationElement::Enum {
            type_name_index, ..
        } => {
            if let Ok(desc) = cp.try_get_utf8(*type_name_index)
                && let Some(cls) = class_from_field_descriptor(&desc.to_str_lossy())
            {
                out.insert(cls.to_string());
            }
        }
        AnnotationElement::Class { class_info_index } => {
            if let Ok(desc) = cp.try_get_utf8(*class_info_index)
                && let Some(cls) = class_from_field_descriptor(&desc.to_str_lossy())
            {
                out.insert(cls.to_string());
            }
        }
        AnnotationElement::Annotation { annotation } => {
            collect_annotation(cp, annotation, out);
        }
        AnnotationElement::Array { values } => {
            for val in values {
                collect_annotation_element(cp, val, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DeprecatedEntry, DeprecatedKind};
    use ristretto_classfile::attributes::{
        AnnotationValuePair, ParameterAnnotation, Record, TargetPath, TargetType,
    };
    use ristretto_classfile::{
        BaseType, Field, FieldAccessFlags, FieldType, JAVA_21, Method, MethodAccessFlags,
    };

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises module-info skipping, scan_bytes, and all malformed CP entry error paths"
    )]
    fn test_scanner_module_info_scan_bytes_and_malformed_cp_entries() {
        let catalog = DeprecatedCatalog::for_release(25).unwrap();
        let options = ScanOptions::default();
        let mut scanner = Scanner::new(&catalog, &options);

        // Module class scanned directly AND via scan_class_bytes_batch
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
        assert_eq!(scanner.scan_class_file(&module_file).unwrap(), Vec::new());

        let mut mod_bytes = Vec::new();
        module_file.to_bytes(&mut mod_bytes).unwrap();
        let batch = scanner
            .scan_class_bytes_batch(TargetHeader::None, &[mod_bytes.as_slice()])
            .unwrap();
        assert_eq!(batch.classes_scanned, Vec::<String>::new());

        // Scanner::scan_bytes directly
        let mut simple_pool = ConstantPool::default();
        let simple_cls = simple_pool.add_class("p/Simple").unwrap();
        let obj_cls = simple_pool.add_class("java/lang/Object").unwrap();
        let simple_file = ClassFile {
            version: JAVA_21,
            constant_pool: simple_pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: simple_cls,
            super_class: obj_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut simple_bytes = Vec::new();
        simple_file.to_bytes(&mut simple_bytes).unwrap();
        let report = scanner.scan_bytes(&simple_bytes).unwrap();
        assert!(report.is_empty());

        // In-memory ClassFile with super_class=0, invalid interface/field/method/MethodRef/FieldRef indexes
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("p/BrokenRefs").unwrap();
        let valid_name = cp.add_utf8("validName").unwrap();
        let bad_nat_name = cp
            .add(Constant::NameAndType {
                name_index: 999,
                descriptor_index: 999,
            })
            .unwrap();
        let bad_nat_desc = cp
            .add(Constant::NameAndType {
                name_index: valid_name,
                descriptor_index: 999,
            })
            .unwrap();

        // Malformed MethodRefs covering all 4 early returns in check_method_ref
        let _ = cp.add(Constant::MethodRef {
            class_index: 999,
            name_and_type_index: 999,
        });
        let _ = cp.add(Constant::MethodRef {
            class_index: this_cls,
            name_and_type_index: 999,
        });
        let _ = cp.add(Constant::MethodRef {
            class_index: this_cls,
            name_and_type_index: bad_nat_name,
        });
        let _ = cp.add(Constant::MethodRef {
            class_index: this_cls,
            name_and_type_index: bad_nat_desc,
        });

        // Malformed FieldRefs covering all 3 early returns in check_field_ref
        let _ = cp.add(Constant::FieldRef {
            class_index: 999,
            name_and_type_index: 999,
        });
        let _ = cp.add(Constant::FieldRef {
            class_index: this_cls,
            name_and_type_index: 999,
        });
        let _ = cp.add(Constant::FieldRef {
            class_index: this_cls,
            name_and_type_index: bad_nat_name,
        });

        let broken_cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: 0,
            interfaces: vec![999],
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: 999,
                descriptor_index: 999,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            }],
            methods: vec![
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: 999,
                    descriptor_index: 999,
                    attributes: Vec::new(),
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: valid_name,
                    descriptor_index: 999,
                    attributes: Vec::new(),
                },
            ],
            attributes: Vec::new(),
            code_source_url: None,
        };
        assert_eq!(scanner.scan_class_file(&broken_cf).unwrap(), Vec::new());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "constructs an in-memory ClassFile covering every extended annotation, dynamic, signature, record, and permitted subclass path"
    )]
    fn test_scanner_extended_references_all_attribute_and_element_kinds() {
        let mut catalog = DeprecatedCatalog::for_release(25).unwrap();
        catalog.add_entry(DeprecatedEntry::new_type(
            DeprecatedKind::Annotation,
            "p/DepParamAnno",
            "1.0",
            false,
        ));
        catalog.add_entry(DeprecatedEntry::new_type(
            DeprecatedKind::Annotation,
            "p/DepTypeAnno",
            "1.0",
            false,
        ));
        catalog.add_entry(DeprecatedEntry::new_type(
            DeprecatedKind::Annotation,
            "p/DepNestedAnno",
            "1.0",
            false,
        ));
        catalog.add_entry(DeprecatedEntry::new_type(
            DeprecatedKind::Enum,
            "p/DepEnum",
            "1.0",
            false,
        ));
        catalog.add_entry(DeprecatedEntry::new_type(
            DeprecatedKind::Annotation,
            "p/DepCodeAnno",
            "1.0",
            false,
        ));
        catalog.add_entry(DeprecatedEntry::new_type(
            DeprecatedKind::Class,
            "p/DepClassLiteral",
            "1.0",
            false,
        ));

        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("p/ExtendedAll").unwrap();
        let super_cls = cp.add_class("java/lang/Object").unwrap();

        // MethodType: invalid index + void method with deprecated + non-deprecated param
        let _ = cp.add(Constant::MethodType(999));
        let mt_void = cp
            .add_utf8("(Ljava/util/Observable;Ljava/lang/String;)V")
            .unwrap();
        let _ = cp.add(Constant::MethodType(mt_void));

        // InvokeDynamic (method desc) + Dynamic (field desc) + Dynamic (primitive desc) + Dynamic (bad nat)
        let indy_name = cp.add_utf8("dyn").unwrap();
        let indy_mdesc = cp.add_utf8("(Ljava/util/Observer;)V").unwrap();
        let indy_nat = cp
            .add(Constant::NameAndType {
                name_index: indy_name,
                descriptor_index: indy_mdesc,
            })
            .unwrap();
        let _ = cp.add(Constant::InvokeDynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: indy_nat,
        });
        let dyn_field_desc = cp.add_utf8("Ljava/io/LineNumberInputStream;").unwrap();
        let dyn_field_nat = cp
            .add(Constant::NameAndType {
                name_index: indy_name,
                descriptor_index: dyn_field_desc,
            })
            .unwrap();
        let _ = cp.add(Constant::Dynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: dyn_field_nat,
        });
        let dyn_prim_desc = cp.add_utf8("I").unwrap();
        let dyn_prim_nat = cp
            .add(Constant::NameAndType {
                name_index: indy_name,
                descriptor_index: dyn_prim_desc,
            })
            .unwrap();
        let _ = cp.add(Constant::Dynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: dyn_prim_nat,
        });
        let _ = cp.add(Constant::Dynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: 999,
        });

        // Annotation descriptors and element values
        let elem_key = cp.add_utf8("v").unwrap();
        let param_anno_desc = cp.add_utf8("Lp/DepParamAnno;").unwrap();
        let type_anno_desc = cp.add_utf8("Lp/DepTypeAnno;").unwrap();
        let nested_anno_desc = cp.add_utf8("Lp/DepNestedAnno;").unwrap();
        let code_anno_desc = cp.add_utf8("Lp/DepCodeAnno;").unwrap();
        let enum_desc = cp.add_utf8("Lp/DepEnum;").unwrap();
        let enum_const = cp.add_utf8("VAL").unwrap();
        let class_lit_desc = cp.add_utf8("Lp/DepClassLiteral;").unwrap();
        let str_val = cp.add_utf8("plain").unwrap();

        let method_name = cp.add_utf8("m").unwrap();
        let method_desc = cp.add_utf8("()V").unwrap();
        let rec_name = cp.add_utf8("rc").unwrap();
        let rec_desc = cp.add_utf8("Ljava/util/List;").unwrap();
        let rec_sig = cp
            .add_utf8("Ljava/util/List<Ljava/lang/SecurityManager;>;")
            .unwrap();
        let ok_sub_cls = cp.add_class("java/lang/String").unwrap();
        let dep_sub_cls = cp.add_class("java/applet/Applet").unwrap();

        let rich_elements = vec![
            AnnotationValuePair {
                name_index: elem_key,
                value: AnnotationElement::Enum {
                    type_name_index: enum_desc,
                    const_name_index: enum_const,
                },
            },
            AnnotationValuePair {
                name_index: elem_key,
                value: AnnotationElement::Enum {
                    type_name_index: 999,
                    const_name_index: enum_const,
                },
            },
            AnnotationValuePair {
                name_index: elem_key,
                value: AnnotationElement::Class {
                    class_info_index: class_lit_desc,
                },
            },
            AnnotationValuePair {
                name_index: elem_key,
                value: AnnotationElement::Class {
                    class_info_index: 999,
                },
            },
            AnnotationValuePair {
                name_index: elem_key,
                value: AnnotationElement::Annotation {
                    annotation: Annotation {
                        type_index: nested_anno_desc,
                        elements: Vec::new(),
                    },
                },
            },
            AnnotationValuePair {
                name_index: elem_key,
                value: AnnotationElement::Array {
                    values: vec![AnnotationElement::String {
                        const_value_index: str_val,
                    }],
                },
            },
        ];

        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: method_name,
                descriptor_index: method_desc,
                attributes: vec![
                    Attribute::RuntimeVisibleParameterAnnotations {
                        name_index: 1,
                        parameter_annotations: vec![ParameterAnnotation {
                            annotations: vec![
                                Annotation {
                                    type_index: param_anno_desc,
                                    elements: rich_elements,
                                },
                                Annotation {
                                    type_index: 999, // invalid type_index
                                    elements: Vec::new(),
                                },
                            ],
                        }],
                    },
                    Attribute::RuntimeInvisibleTypeAnnotations {
                        name_index: 1,
                        type_annotations: vec![
                            TypeAnnotation {
                                target_type: TargetType::Empty { target_type: 19 },
                                type_path: vec![TargetPath {
                                    type_path_kind: 0,
                                    type_argument_index: 0,
                                }],
                                type_index: type_anno_desc,
                                elements: vec![AnnotationValuePair {
                                    name_index: elem_key,
                                    value: AnnotationElement::String {
                                        const_value_index: str_val,
                                    },
                                }],
                            },
                            TypeAnnotation {
                                target_type: TargetType::Empty { target_type: 19 },
                                type_path: Vec::new(),
                                type_index: 999,
                                elements: Vec::new(),
                            },
                        ],
                    },
                    Attribute::AnnotationDefault {
                        name_index: 1,
                        element: AnnotationElement::Class {
                            class_info_index: class_lit_desc,
                        },
                    },
                    Attribute::Code {
                        name_index: 1,
                        max_stack: 0,
                        max_locals: 1,
                        code: Vec::new(),
                        exception_table: Vec::new(),
                        attributes: vec![Attribute::RuntimeVisibleAnnotations {
                            name_index: 1,
                            annotations: vec![Annotation {
                                type_index: code_anno_desc,
                                elements: Vec::new(),
                            }],
                        }],
                    },
                ],
            }],
            attributes: vec![
                Attribute::Record {
                    name_index: 1,
                    records: vec![Record {
                        name_index: rec_name,
                        descriptor_index: rec_desc,
                        attributes: vec![
                            Attribute::Signature {
                                name_index: 1,
                                signature_index: rec_sig,
                            },
                            Attribute::RuntimeVisibleAnnotations {
                                name_index: 1,
                                annotations: Vec::new(),
                            },
                        ],
                    }],
                },
                Attribute::PermittedSubclasses {
                    name_index: 1,
                    class_indexes: vec![ok_sub_cls, dep_sub_cls, 999],
                },
            ],
            code_source_url: None,
        };

        let options = ScanOptions::default().with_extended_references(true);
        let mut scanner = Scanner::new(&catalog, &options);
        let usages = scanner.scan_class_file(&cf).unwrap();

        let has = |kind: &UsageKind, owner: &str| {
            usages
                .iter()
                .any(|u| &u.usage_kind == kind && u.target.owner == owner)
        };
        assert!(has(&UsageKind::Annotation, "p/DepParamAnno"));
        assert!(has(&UsageKind::Annotation, "p/DepTypeAnno"));
        assert!(has(&UsageKind::Annotation, "p/DepNestedAnno"));
        assert!(has(&UsageKind::Annotation, "p/DepCodeAnno"));
        assert!(has(&UsageKind::Annotation, "p/DepEnum"));
        assert!(has(&UsageKind::Annotation, "p/DepClassLiteral"));
        assert!(has(
            &UsageKind::GenericSignature,
            "java/lang/SecurityManager"
        ));
        assert!(has(&UsageKind::MethodType, "java/util/Observable"));
        assert!(has(&UsageKind::MethodType, "java/util/Observer"));
        assert!(has(&UsageKind::MethodType, "java/io/LineNumberInputStream"));
        assert!(has(&UsageKind::PermittedSubclass, "java/applet/Applet"));
    }
}
