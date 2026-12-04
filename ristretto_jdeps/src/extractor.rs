//! Static JVMS bytecode dependency extractor for [`ClassFile`].
//!
//! Extracts every class reference from:
//! - Superclass and implemented interfaces
//! - Constant pool entries (`Class`, `Fieldref`, `Methodref`, `InterfaceMethodref`, `MethodType`,
//!   `MethodHandle`, `Dynamic`, `InvokeDynamic`, and `BootstrapMethods`)
//! - Field and method descriptors and generic `Signature` attributes
//! - `Exceptions` attributes and `Code` exception handler `catch_type` entries
//! - `LocalVariableTable`, `LocalVariableTypeTable`, and `StackMapTable` object frames
//! - Annotations, parameter annotations, type annotations, and `AnnotationDefault` enum/class
//!   values
//! - `Record` components, `PermittedSubclasses`, `NestHost`, `NestMembers`, `EnclosingMethod`,
//!   and `InnerClasses`
//!
//! Also computes the exact `-apionly` subset covering only public/protected classes, superclasses,
//! interfaces, record components, permitted subclasses, public/protected fields, and
//! public/protected method signatures, throws clauses, annotations, and generic signatures.

use crate::descriptor::{
    class_from_constant_name, extract_field_descriptor_classes, extract_method_descriptor_classes,
    extract_signature_classes, internal_to_binary, package_of,
};
use crate::error::Result;
use crate::module_info::ModuleDescriptor;
use ristretto_classfile::attributes::{
    Annotation, AnnotationElement, Attribute, NestedClassAccessFlags, StackFrame, TypeAnnotation,
    VerificationType,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Constant, ConstantPool, FieldAccessFlags, MethodAccessFlags,
};
use std::collections::BTreeSet;

/// Extracted class metadata and static type dependencies from a single `.class` file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractedClass {
    /// Binary class name (e.g., `com.example.App`).
    pub class_name: String,
    /// Dot-separated package name (`""` for the unnamed package).
    pub package_name: String,
    /// Whether this class is part of the public/protected API (`ACC_PUBLIC` or protected inner).
    pub is_public_api: bool,
    /// Whether this class file is a `module-info.class` descriptor (`ACC_MODULE`).
    pub is_module_info: bool,
    /// All referenced binary class names (excluding `self.class_name`).
    pub dependencies: BTreeSet<String>,
    /// Binary class names referenced strictly through the public/protected API surface
    /// (empty if `!self.is_public_api`).
    pub api_dependencies: BTreeSet<String>,
    /// Parsed JPMS module descriptor when `is_module_info` is `true`.
    pub module_descriptor: Option<ModuleDescriptor>,
}

/// Parse raw `.class` bytes and extract all bytecode dependencies.
///
/// # Errors
///
/// Returns [`crate::Error::ClassFile`] if `bytes` cannot be parsed as a valid class file.
pub fn extract_bytes(bytes: &[u8]) -> Result<ExtractedClass> {
    let class_file = ClassFile::from_slice(bytes)?;
    extract_class(&class_file)
}

/// Extract all static bytecode dependencies (both full and `-apionly`) from a parsed
/// [`ClassFile`].
///
/// # Errors
///
/// Returns [`crate::Error::ClassFile`] if required constant-pool entries (such as `this_class`)
/// cannot be resolved.
pub fn extract_class(class_file: &ClassFile<'_>) -> Result<ExtractedClass> {
    let cp = &class_file.constant_pool;
    let is_module_info = class_file.access_flags.contains(ClassAccessFlags::MODULE);

    let class_name = if is_module_info {
        cp.try_get_class(class_file.this_class).map_or_else(
            |_| "module-info".to_string(),
            |s| internal_to_binary(&s.to_str_lossy()),
        )
    } else {
        internal_to_binary(&class_file.class_name()?.to_str_lossy())
    };
    let package_name = package_of(&class_name).to_string();

    if is_module_info {
        let module_descriptor = ModuleDescriptor::from_class_file(class_file)?;
        return Ok(ExtractedClass {
            class_name,
            package_name,
            is_public_api: false,
            is_module_info: true,
            dependencies: BTreeSet::new(),
            api_dependencies: BTreeSet::new(),
            module_descriptor,
        });
    }

    let is_public_api = is_class_public_api(class_file);
    let mut all_deps = BTreeSet::new();
    let mut api_deps = BTreeSet::new();

    // 1. Superclass and interfaces (both full and API).
    if class_file.super_class != 0 {
        add_class_ref(cp, class_file.super_class, &mut all_deps);
        if is_public_api {
            add_class_ref(cp, class_file.super_class, &mut api_deps);
        }
    }
    for &iface_idx in &class_file.interfaces {
        add_class_ref(cp, iface_idx, &mut all_deps);
        if is_public_api {
            add_class_ref(cp, iface_idx, &mut api_deps);
        }
    }

    // 2. Full constant pool scan (only for non-apionly analysis).
    extract_constant_pool_refs(cp, &mut all_deps);

    // 3. Fields.
    for field in &class_file.fields {
        let field_is_api = is_public_api
            && (field.access_flags.contains(FieldAccessFlags::PUBLIC)
                || field.access_flags.contains(FieldAccessFlags::PROTECTED));
        if let Ok(desc) = cp.try_get_utf8(field.descriptor_index) {
            let desc_str = desc.to_str_lossy();
            extract_field_descriptor_classes(&desc_str, &mut all_deps);
            if field_is_api {
                extract_field_descriptor_classes(&desc_str, &mut api_deps);
            }
        }
        extract_member_attributes(cp, &field.attributes, &mut all_deps, false);
        if field_is_api {
            extract_member_attributes(cp, &field.attributes, &mut api_deps, true);
        }
    }

    // 4. Methods.
    for method in &class_file.methods {
        let method_is_api = is_public_api
            && (method.access_flags.contains(MethodAccessFlags::PUBLIC)
                || method.access_flags.contains(MethodAccessFlags::PROTECTED));
        if let Ok(desc) = cp.try_get_utf8(method.descriptor_index) {
            let desc_str = desc.to_str_lossy();
            extract_method_descriptor_classes(&desc_str, &mut all_deps);
            if method_is_api {
                extract_method_descriptor_classes(&desc_str, &mut api_deps);
            }
        }
        extract_member_attributes(cp, &method.attributes, &mut all_deps, false);
        if method_is_api {
            extract_member_attributes(cp, &method.attributes, &mut api_deps, true);
        }
    }

    // 5. Class-level attributes.
    extract_class_attributes(cp, &class_file.attributes, &mut all_deps, false);
    if is_public_api {
        extract_class_attributes(cp, &class_file.attributes, &mut api_deps, true);
    }

    // A class never depends on itself.
    all_deps.remove(&class_name);
    api_deps.remove(&class_name);

    Ok(ExtractedClass {
        class_name,
        package_name,
        is_public_api,
        is_module_info: false,
        dependencies: all_deps,
        api_dependencies: api_deps,
        module_descriptor: None,
    })
}

fn is_class_public_api(class_file: &ClassFile<'_>) -> bool {
    if class_file.access_flags.contains(ClassAccessFlags::PUBLIC) {
        return true;
    }
    // Nested classes declare `protected` visibility in their own `InnerClasses` entry (JVMS §4.7.6).
    for attr in &class_file.attributes {
        if let Attribute::InnerClasses { classes, .. } = attr {
            for inner in classes {
                if inner.class_info_index == class_file.this_class {
                    return inner.access_flags.contains(NestedClassAccessFlags::PUBLIC)
                        || inner
                            .access_flags
                            .contains(NestedClassAccessFlags::PROTECTED);
                }
            }
        }
    }
    false
}

fn add_class_ref(cp: &ConstantPool<'_>, class_index: u16, out: &mut BTreeSet<String>) {
    if class_index == 0 {
        return;
    }
    if let Ok(raw) = cp.try_get_class(class_index)
        && let Some(binary) = class_from_constant_name(&raw.to_str_lossy())
    {
        out.insert(binary);
    }
}

fn add_name_and_type_descriptor(
    cp: &ConstantPool<'_>,
    name_and_type_index: u16,
    out: &mut BTreeSet<String>,
) {
    if let Ok((_, desc_index)) = cp.try_get_name_and_type(name_and_type_index)
        && let Ok(desc) = cp.try_get_utf8(*desc_index)
    {
        let desc_str = desc.to_str_lossy();
        if desc_str.starts_with('(') {
            extract_method_descriptor_classes(&desc_str, out);
        } else {
            extract_field_descriptor_classes(&desc_str, out);
        }
    }
}

fn extract_constant_pool_refs(cp: &ConstantPool<'_>, out: &mut BTreeSet<String>) {
    for constant in cp {
        match constant {
            Constant::Class(name_index) => {
                if let Ok(raw) = cp.try_get_utf8(*name_index)
                    && let Some(binary) = class_from_constant_name(&raw.to_str_lossy())
                {
                    out.insert(binary);
                }
            }
            Constant::FieldRef {
                class_index,
                name_and_type_index,
            }
            | Constant::MethodRef {
                class_index,
                name_and_type_index,
            }
            | Constant::InterfaceMethodRef {
                class_index,
                name_and_type_index,
            } => {
                add_class_ref(cp, *class_index, out);
                add_name_and_type_descriptor(cp, *name_and_type_index, out);
            }
            Constant::MethodType(descriptor_index) => {
                if let Ok(desc) = cp.try_get_utf8(*descriptor_index) {
                    extract_method_descriptor_classes(&desc.to_str_lossy(), out);
                }
            }
            Constant::MethodHandle {
                reference_index, ..
            } => {
                extract_cp_index_ref(cp, *reference_index, out);
            }
            Constant::Dynamic {
                name_and_type_index,
                ..
            }
            | Constant::InvokeDynamic {
                name_and_type_index,
                ..
            } => {
                add_name_and_type_descriptor(cp, *name_and_type_index, out);
            }
            _ => {}
        }
    }
}

fn extract_cp_index_ref(cp: &ConstantPool<'_>, index: u16, out: &mut BTreeSet<String>) {
    let Some(constant) = cp.get(index) else {
        return;
    };
    match constant {
        Constant::Class(name_index) => {
            if let Ok(raw) = cp.try_get_utf8(*name_index)
                && let Some(binary) = class_from_constant_name(&raw.to_str_lossy())
            {
                out.insert(binary);
            }
        }
        Constant::FieldRef {
            class_index,
            name_and_type_index,
        }
        | Constant::MethodRef {
            class_index,
            name_and_type_index,
        }
        | Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        } => {
            add_class_ref(cp, *class_index, out);
            add_name_and_type_descriptor(cp, *name_and_type_index, out);
        }
        Constant::MethodType(descriptor_index) => {
            if let Ok(desc) = cp.try_get_utf8(*descriptor_index) {
                extract_method_descriptor_classes(&desc.to_str_lossy(), out);
            }
        }
        Constant::MethodHandle {
            reference_index, ..
        } => {
            if *reference_index != index {
                extract_cp_index_ref(cp, *reference_index, out);
            }
        }
        Constant::Dynamic {
            name_and_type_index,
            ..
        }
        | Constant::InvokeDynamic {
            name_and_type_index,
            ..
        } => {
            add_name_and_type_descriptor(cp, *name_and_type_index, out);
        }
        _ => {}
    }
}

fn extract_member_attributes(
    cp: &ConstantPool<'_>,
    attributes: &[Attribute],
    out: &mut BTreeSet<String>,
    api_only: bool,
) {
    for attr in attributes {
        match attr {
            Attribute::Signature {
                signature_index, ..
            } => {
                if let Ok(sig) = cp.try_get_utf8(*signature_index) {
                    extract_signature_classes(&sig.to_str_lossy(), out);
                }
            }
            Attribute::Exceptions {
                exception_indexes, ..
            } => {
                for &exc_idx in exception_indexes {
                    add_class_ref(cp, exc_idx, out);
                }
            }
            Attribute::RuntimeVisibleAnnotations { annotations, .. }
            | Attribute::RuntimeInvisibleAnnotations { annotations, .. } => {
                for annotation in annotations {
                    extract_annotation(cp, annotation, out);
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
                    for annotation in &param.annotations {
                        extract_annotation(cp, annotation, out);
                    }
                }
            }
            Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            }
            | Attribute::RuntimeInvisibleTypeAnnotations {
                type_annotations, ..
            } => {
                for type_annotation in type_annotations {
                    extract_type_annotation(cp, type_annotation, out);
                }
            }
            Attribute::AnnotationDefault { element, .. } => {
                extract_annotation_element(cp, element, out);
            }
            Attribute::Code {
                exception_table,
                attributes: code_attrs,
                ..
            } if !api_only => {
                for handler in exception_table {
                    if handler.catch_type != 0 {
                        add_class_ref(cp, handler.catch_type, out);
                    }
                }
                extract_code_attributes(cp, code_attrs, out);
            }
            _ => {}
        }
    }
}

fn extract_code_attributes(
    cp: &ConstantPool<'_>,
    attributes: &[Attribute],
    out: &mut BTreeSet<String>,
) {
    for attr in attributes {
        match attr {
            Attribute::LocalVariableTable { variables, .. } => {
                for var in variables {
                    if let Ok(desc) = cp.try_get_utf8(var.descriptor_index) {
                        extract_field_descriptor_classes(&desc.to_str_lossy(), out);
                    }
                }
            }
            Attribute::LocalVariableTypeTable { variable_types, .. } => {
                for var in variable_types {
                    if let Ok(sig) = cp.try_get_utf8(var.signature_index) {
                        extract_signature_classes(&sig.to_str_lossy(), out);
                    }
                }
            }
            Attribute::StackMapTable { frames, .. } => {
                for frame in frames {
                    extract_stack_frame_refs(cp, frame, out);
                }
            }
            Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            }
            | Attribute::RuntimeInvisibleTypeAnnotations {
                type_annotations, ..
            } => {
                for type_annotation in type_annotations {
                    extract_type_annotation(cp, type_annotation, out);
                }
            }
            _ => {}
        }
    }
}

fn extract_stack_frame_refs(cp: &ConstantPool<'_>, frame: &StackFrame, out: &mut BTreeSet<String>) {
    match frame {
        StackFrame::SameLocals1StackItemFrame { stack, .. }
        | StackFrame::SameLocals1StackItemFrameExtended { stack, .. } => {
            for vt in stack {
                if let VerificationType::Object { cpool_index } = vt {
                    add_class_ref(cp, *cpool_index, out);
                }
            }
        }
        StackFrame::AppendFrame { locals, .. } => {
            for vt in locals {
                if let VerificationType::Object { cpool_index } = vt {
                    add_class_ref(cp, *cpool_index, out);
                }
            }
        }
        StackFrame::FullFrame { locals, stack, .. } => {
            for vt in locals.iter().chain(stack.iter()) {
                if let VerificationType::Object { cpool_index } = vt {
                    add_class_ref(cp, *cpool_index, out);
                }
            }
        }
        _ => {}
    }
}

fn extract_class_attributes(
    cp: &ConstantPool<'_>,
    attributes: &[Attribute],
    out: &mut BTreeSet<String>,
    api_only: bool,
) {
    for attr in attributes {
        match attr {
            Attribute::Signature {
                signature_index, ..
            } => {
                if let Ok(sig) = cp.try_get_utf8(*signature_index) {
                    extract_signature_classes(&sig.to_str_lossy(), out);
                }
            }
            Attribute::RuntimeVisibleAnnotations { annotations, .. }
            | Attribute::RuntimeInvisibleAnnotations { annotations, .. } => {
                for annotation in annotations {
                    extract_annotation(cp, annotation, out);
                }
            }
            Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            }
            | Attribute::RuntimeInvisibleTypeAnnotations {
                type_annotations, ..
            } => {
                for type_annotation in type_annotations {
                    extract_type_annotation(cp, type_annotation, out);
                }
            }
            Attribute::Record { records, .. } => {
                for component in records {
                    if let Ok(desc) = cp.try_get_utf8(component.descriptor_index) {
                        extract_field_descriptor_classes(&desc.to_str_lossy(), out);
                    }
                    extract_member_attributes(cp, &component.attributes, out, api_only);
                }
            }
            Attribute::PermittedSubclasses { class_indexes, .. } => {
                for &idx in class_indexes {
                    add_class_ref(cp, idx, out);
                }
            }
            Attribute::BootstrapMethods { methods, .. } if !api_only => {
                for bsm in methods {
                    extract_cp_index_ref(cp, bsm.bootstrap_method_ref, out);
                    for &arg_idx in &bsm.arguments {
                        extract_cp_index_ref(cp, arg_idx, out);
                    }
                }
            }
            Attribute::NestHost {
                host_class_index, ..
            } if !api_only => {
                add_class_ref(cp, *host_class_index, out);
            }
            Attribute::NestMembers { class_indexes, .. } if !api_only => {
                for &idx in class_indexes {
                    add_class_ref(cp, idx, out);
                }
            }
            Attribute::EnclosingMethod {
                class_index,
                method_index,
                ..
            } if !api_only => {
                add_class_ref(cp, *class_index, out);
                if *method_index != 0 {
                    add_name_and_type_descriptor(cp, *method_index, out);
                }
            }
            Attribute::InnerClasses { classes, .. } if !api_only => {
                for inner in classes {
                    add_class_ref(cp, inner.class_info_index, out);
                    if inner.outer_class_info_index != 0 {
                        add_class_ref(cp, inner.outer_class_info_index, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn extract_annotation(cp: &ConstantPool<'_>, annotation: &Annotation, out: &mut BTreeSet<String>) {
    if let Ok(desc) = cp.try_get_utf8(annotation.type_index) {
        extract_field_descriptor_classes(&desc.to_str_lossy(), out);
    }
    for pair in &annotation.elements {
        extract_annotation_element(cp, &pair.value, out);
    }
}

fn extract_type_annotation(
    cp: &ConstantPool<'_>,
    annotation: &TypeAnnotation,
    out: &mut BTreeSet<String>,
) {
    if let Ok(desc) = cp.try_get_utf8(annotation.type_index) {
        extract_field_descriptor_classes(&desc.to_str_lossy(), out);
    }
    for pair in &annotation.elements {
        extract_annotation_element(cp, &pair.value, out);
    }
}

fn extract_annotation_element(
    cp: &ConstantPool<'_>,
    element: &AnnotationElement,
    out: &mut BTreeSet<String>,
) {
    match element {
        AnnotationElement::Enum {
            type_name_index, ..
        } => {
            if let Ok(desc) = cp.try_get_utf8(*type_name_index) {
                extract_field_descriptor_classes(&desc.to_str_lossy(), out);
            }
        }
        AnnotationElement::Class { class_info_index } => {
            if let Ok(desc) = cp.try_get_utf8(*class_info_index) {
                extract_field_descriptor_classes(&desc.to_str_lossy(), out);
            }
        }
        AnnotationElement::Annotation { annotation } => {
            extract_annotation(cp, annotation, out);
        }
        AnnotationElement::Array { values } => {
            for value in values {
                extract_annotation_element(cp, value, out);
            }
        }
        _ => {}
    }
}
