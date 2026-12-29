use crate::JAVA_7;
use crate::attributes::{
    Attribute, BootstrapMethod, InnerClass, LineNumber, LocalVariableTable, LocalVariableTypeTable,
    MethodParameter, NestedClassAccessFlags,
};
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::field::Field;
use crate::method::Method;
use crate::verifiers::bytecode::control_flow::CodeInfo;
use crate::verifiers::code;
use crate::verifiers::error::Result;
use crate::verifiers::error::VerifyError::{
    InvalidConstantPoolIndex, InvalidConstantPoolIndexType, VerificationError,
};

mod annotations;
mod module;
#[cfg(test)]
mod tests;

/// The context in which attributes are being verified.
#[derive(Clone, Copy, Debug)]
pub(crate) enum AttributeContext<'a> {
    Class,
    Field(&'a Field),
    Method(&'a Method),
    Code(&'a Method, u16),
    RecordComponent,
}

impl AttributeContext<'_> {
    fn location(self) -> crate::attributes::attribute::AttributeLocation {
        match self {
            AttributeContext::Class => crate::attributes::attribute::AttributeLocation::Class,
            AttributeContext::Field(_) => crate::attributes::attribute::AttributeLocation::Field,
            AttributeContext::Method(_) => crate::attributes::attribute::AttributeLocation::Method,
            AttributeContext::Code(..) => crate::attributes::attribute::AttributeLocation::Code,
            AttributeContext::RecordComponent => {
                crate::attributes::attribute::AttributeLocation::RecordComponent
            }
        }
    }
}

/// Controls whether reflective attributes are verified eagerly or deferred to runtime reflection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AttributeVerificationMode {
    /// Strict standalone verification (`ClassFile::verify()`).
    Strict,
    /// Runtime JVM verification (`ClassFile::verify_format()` and `verify_class()`): defers
    /// constant-pool index/tag validation of annotation and `MethodParameters` attributes until
    /// lazy reflective access (`AnnotationFormatError` / `MalformedParametersException`).
    Runtime,
}

/// Verify the attributes strictly.
///
/// # Errors
/// Returns `VerificationError` if the attributes are invalid.
pub(crate) fn verify(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    context: AttributeContext<'_>,
) -> Result<()> {
    verify_with_mode(
        class_file,
        attributes,
        context,
        None,
        AttributeVerificationMode::Strict,
    )
}

/// Verify attributes using runtime JVM laziness for reflective annotation and `MethodParameters`
/// attributes.
///
/// # Errors
/// Returns `VerificationError` if non-deferred attributes are invalid.
pub(crate) fn verify_runtime(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    context: AttributeContext<'_>,
) -> Result<()> {
    verify_with_mode(
        class_file,
        attributes,
        context,
        None,
        AttributeVerificationMode::Runtime,
    )
}

pub(crate) fn verify_with_code_info(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    context: AttributeContext<'_>,
    code_info: Option<&CodeInfo>,
) -> Result<()> {
    verify_with_mode(
        class_file,
        attributes,
        context,
        code_info,
        AttributeVerificationMode::Strict,
    )
}

pub(crate) fn verify_with_code_info_runtime(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    context: AttributeContext<'_>,
    code_info: Option<&CodeInfo>,
) -> Result<()> {
    verify_with_mode(
        class_file,
        attributes,
        context,
        code_info,
        AttributeVerificationMode::Runtime,
    )
}

pub(crate) fn verify_with_mode(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    context: AttributeContext<'_>,
    code_info: Option<&CodeInfo>,
    mode: AttributeVerificationMode,
) -> Result<()> {
    verify_selected(class_file, attributes, context, code_info, mode, |_| true)
}

/// Validate the attributes that will survive stack map regeneration, including
/// names, local variable references and type annotation targets.
pub(super) fn verify_retained_code_attributes(
    class_file: &ClassFile<'_>,
    method: &Method,
    attributes: &[Attribute],
    code_length: u16,
) -> Result<()> {
    verify_selected(
        class_file,
        attributes,
        AttributeContext::Code(method, code_length),
        None,
        AttributeVerificationMode::Strict,
        |attribute| !matches!(attribute, Attribute::StackMapTable { .. }),
    )
}

fn verify_selected(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    context: AttributeContext<'_>,
    code_info: Option<&CodeInfo>,
    mode: AttributeVerificationMode,
    include: impl Fn(&Attribute) -> bool,
) -> Result<()> {
    let location = context.location();
    for (index, attribute) in attributes.iter().enumerate() {
        if !include(attribute) {
            continue;
        }
        let previous = attributes.get(..index).unwrap_or_default();
        if super::format::verify_attribute(class_file, attribute, previous, location)? {
            verify_attribute(class_file, attribute, previous, context, code_info, mode)?;
        }
    }
    Ok(())
}

#[expect(clippy::too_many_lines)]
fn verify_attribute(
    class_file: &ClassFile<'_>,
    attribute: &Attribute,
    previous: &[Attribute],
    context: AttributeContext<'_>,
    code_info: Option<&CodeInfo>,
    mode: AttributeVerificationMode,
) -> Result<()> {
    match (attribute, context) {
        (
            Attribute::ConstantValue {
                constant_value_index,
                ..
            },
            _,
        ) => verify_constant_value(class_file, *constant_value_index)?,
        (
            Attribute::Code {
                max_stack,
                max_locals,
                code,
                attributes,
                exception_table,
                ..
            },
            AttributeContext::Method(method),
        ) => {
            let owned_info;
            let info = if let Some(info) = code_info {
                info
            } else {
                owned_info = CodeInfo::from_code(code)?;
                &owned_info
            };
            let code_length = code::verify(
                class_file,
                method,
                *max_stack,
                *max_locals,
                code,
                exception_table,
                attributes,
                info,
            )?;
            super::format::verify_code_metadata_with_mode(class_file, attribute, info, true, mode)?;
            verify_with_mode(
                class_file,
                attributes,
                AttributeContext::Code(method, code_length),
                None,
                mode,
            )?;
        }
        (
            Attribute::Exceptions {
                exception_indexes, ..
            },
            _,
        ) => verify_exceptions(class_file, exception_indexes)?,
        (Attribute::InnerClasses { classes, .. }, _) => {
            verify_inner_classes(class_file, classes)?;
        }
        (
            Attribute::EnclosingMethod {
                class_index,
                method_index,
                ..
            },
            _,
        ) => verify_enclosing_method(class_file, *class_index, *method_index)?,
        (
            Attribute::Signature {
                signature_index, ..
            },
            _,
        ) => verify_signature(class_file, *signature_index)?,
        (
            Attribute::SourceFile {
                source_file_index, ..
            },
            _,
        ) => verify_source_file(class_file, *source_file_index)?,
        (
            Attribute::LineNumberTable { line_numbers, .. },
            AttributeContext::Code(_, code_length),
        ) => {
            verify_line_number_table(code_length, line_numbers)?;
        }
        (
            Attribute::LocalVariableTable { variables, .. },
            AttributeContext::Code(_, code_length),
        ) => {
            verify_local_variable_table(class_file, code_length, variables)?;
        }
        (
            Attribute::LocalVariableTypeTable { variable_types, .. },
            AttributeContext::Code(_, code_length),
        ) => {
            verify_local_variable_type_table(class_file, code_length, variable_types)?;
        }
        (
            Attribute::RuntimeVisibleAnnotations { annotations, .. }
            | Attribute::RuntimeInvisibleAnnotations { annotations, .. },
            _,
        ) => {
            if mode == AttributeVerificationMode::Strict {
                annotations::verify_annotations(class_file, annotations)?;
            }
        }
        (
            Attribute::RuntimeVisibleParameterAnnotations {
                parameter_annotations,
                ..
            }
            | Attribute::RuntimeInvisibleParameterAnnotations {
                parameter_annotations,
                ..
            },
            _,
        ) => {
            if mode == AttributeVerificationMode::Strict {
                annotations::verify_parameter_annotations(class_file, parameter_annotations)?;
            }
        }
        (
            Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            }
            | Attribute::RuntimeInvisibleTypeAnnotations {
                type_annotations, ..
            },
            _,
        ) => {
            annotations::verify_type_annotations(
                class_file,
                context,
                type_annotations,
                mode == AttributeVerificationMode::Strict,
            )?;
        }
        (Attribute::AnnotationDefault { element, .. }, _) => {
            if mode == AttributeVerificationMode::Strict {
                annotations::verify_annotation_default(class_file, element)?;
            }
        }
        (Attribute::BootstrapMethods { methods, .. }, _) => {
            verify_bootstrap_methods(class_file, methods)?;
        }
        (Attribute::MethodParameters { parameters, .. }, _) => {
            if mode == AttributeVerificationMode::Strict {
                verify_method_parameters(class_file, parameters)?;
            }
        }
        (Attribute::Module { module, .. }, _) => module::verify_module(
            class_file,
            module.module_name_index,
            module.version_index,
            &module.requires,
            &module.exports,
            &module.opens,
            &module.uses,
            &module.provides,
        )?,
        (
            Attribute::ModulePackages {
                package_indexes, ..
            },
            _,
        ) => module::verify_module_packages(class_file, package_indexes)?,
        (
            Attribute::ModuleMainClass {
                main_class_index, ..
            },
            _,
        ) => module::verify_module_main_class(class_file, *main_class_index)?,
        (Attribute::NestHost { .. } | Attribute::NestMembers { .. }, _) => {
            super::nest::verify_with_mode(class_file, attribute, previous, mode)?;
        }
        (Attribute::Record { .. }, _) => {
            super::record::verify_with_mode(class_file, attribute, previous, mode)?;
        }
        (Attribute::PermittedSubclasses { .. }, _) => {
            super::permitted_subclasses::verify(class_file, attribute, previous)?;
        }
        _ => {}
    }
    Ok(())
}

fn verify_constant_value(class_file: &ClassFile<'_>, constant_value_index: u16) -> Result<()> {
    match class_file.constant_pool.get(constant_value_index) {
        Some(
            Constant::Long(_)
            | Constant::Float(_)
            | Constant::Double(_)
            | Constant::Integer(_)
            | Constant::String(_),
        ) => Ok(()),
        Some(_) => Err(InvalidConstantPoolIndexType(constant_value_index)),
        None => Err(InvalidConstantPoolIndex(constant_value_index)),
    }
}

fn verify_exceptions(class_file: &ClassFile<'_>, exception_indexes: &[u16]) -> Result<()> {
    for index in exception_indexes {
        super::format::verify_non_array_class(class_file, *index)?;
    }
    Ok(())
}

fn verify_inner_classes(class_file: &ClassFile<'_>, classes: &[InnerClass]) -> Result<()> {
    for class in classes {
        // class_info_index
        super::format::verify_non_array_class(class_file, class.class_info_index)?;
        // outer_class_info_index (can be 0)
        if class.outer_class_info_index != 0 {
            super::format::verify_non_array_class(class_file, class.outer_class_info_index)?;
        }
        if class.class_info_index == class.outer_class_info_index {
            return Err(VerificationError {
                context: "InnerClasses Attribute".to_string(),
                message: "Inner and outer class indexes must differ".to_string(),
            });
        }
        verify_inner_class_flags(class.access_flags)?;
        // inner_name_index (can be 0)
        if class.name_index == 0 {
            if class_file.version.major() >= JAVA_7.major() && class.outer_class_info_index != 0 {
                return Err(VerificationError {
                    context: "InnerClasses Attribute".to_string(),
                    message: "Anonymous inner class must have zero outer class index".to_string(),
                });
            }
            continue;
        }
        match class_file.constant_pool.get(class.name_index) {
            Some(Constant::Utf8(name)) => super::format::member_name(name, false)?,
            Some(_) => return Err(InvalidConstantPoolIndexType(class.name_index)),
            None => return Err(InvalidConstantPoolIndex(class.name_index)),
        }
    }
    Ok(())
}

fn verify_inner_class_flags(flags: NestedClassAccessFlags) -> Result<()> {
    let visibility = flags
        & (NestedClassAccessFlags::PUBLIC
            | NestedClassAccessFlags::PRIVATE
            | NestedClassAccessFlags::PROTECTED);
    // Reserved bits are ignored; only combinations of defined flags matter.
    if visibility.bits().count_ones() > 1
        || flags.contains(NestedClassAccessFlags::FINAL | NestedClassAccessFlags::ABSTRACT)
        || (flags.contains(NestedClassAccessFlags::ANNOTATION)
            && !flags.contains(NestedClassAccessFlags::INTERFACE))
        || (flags.contains(NestedClassAccessFlags::INTERFACE)
            && (!flags.contains(NestedClassAccessFlags::ABSTRACT)
                || flags.intersects(NestedClassAccessFlags::FINAL | NestedClassAccessFlags::ENUM)))
    {
        return Err(VerificationError {
            context: "InnerClasses Attribute".to_string(),
            message: format!("Invalid inner class access flags: {:#06x}", flags.bits()),
        });
    }
    Ok(())
}

fn verify_enclosing_method(
    class_file: &ClassFile<'_>,
    class_index: u16,
    method_index: u16,
) -> Result<()> {
    super::format::verify_non_array_class(class_file, class_index)?;
    if method_index != 0 {
        match class_file.constant_pool.get(method_index) {
            Some(Constant::NameAndType { .. }) => {}
            Some(_) => return Err(InvalidConstantPoolIndexType(method_index)),
            None => return Err(InvalidConstantPoolIndex(method_index)),
        }
    }
    Ok(())
}

fn verify_signature(class_file: &ClassFile<'_>, signature_index: u16) -> Result<()> {
    match class_file.constant_pool.get(signature_index) {
        Some(Constant::Utf8(_)) => {}
        Some(_) => return Err(InvalidConstantPoolIndexType(signature_index)),
        None => return Err(InvalidConstantPoolIndex(signature_index)),
    }
    Ok(())
}

fn verify_source_file(class_file: &ClassFile<'_>, source_file_index: u16) -> Result<()> {
    match class_file.constant_pool.get(source_file_index) {
        Some(Constant::Utf8(_)) => {}
        Some(_) => return Err(InvalidConstantPoolIndexType(source_file_index)),
        None => return Err(InvalidConstantPoolIndex(source_file_index)),
    }
    Ok(())
}

fn verify_line_number_table(code_length: u16, line_numbers: &[LineNumber]) -> Result<()> {
    for line_number in line_numbers {
        if line_number.start_pc >= code_length {
            return Err(VerificationError {
                context: "LineNumberTable Attribute".to_string(),
                message: format!(
                    "Invalid start_pc {} in LineNumberTable (code length {})",
                    line_number.start_pc, code_length
                ),
            });
        }
    }
    Ok(())
}

fn verify_local_variable_table(
    class_file: &ClassFile<'_>,
    code_length: u16,
    variables: &[LocalVariableTable],
) -> Result<()> {
    for local_variable in variables {
        if u32::from(local_variable.start_pc) + u32::from(local_variable.length)
            > u32::from(code_length)
        {
            return Err(VerificationError {
                context: "LocalVariableTable Attribute".to_string(),
                message: format!(
                    "Invalid range start_pc {} + length {} in LocalVariableTable (code length {})",
                    local_variable.start_pc, local_variable.length, code_length
                ),
            });
        }
        // Verify name_index and descriptor_index
        match class_file.constant_pool.get(local_variable.name_index) {
            Some(Constant::Utf8(_)) => {}
            Some(_) => {
                return Err(InvalidConstantPoolIndexType(local_variable.name_index));
            }
            None => return Err(InvalidConstantPoolIndex(local_variable.name_index)),
        }
        match class_file
            .constant_pool
            .get(local_variable.descriptor_index)
        {
            Some(Constant::Utf8(_)) => {}
            Some(_) => {
                return Err(InvalidConstantPoolIndexType(
                    local_variable.descriptor_index,
                ));
            }
            None => {
                return Err(InvalidConstantPoolIndex(local_variable.descriptor_index));
            }
        }
    }
    Ok(())
}

fn verify_local_variable_type_table(
    class_file: &ClassFile<'_>,
    code_length: u16,
    variable_types: &[LocalVariableTypeTable],
) -> Result<()> {
    for local_variable in variable_types {
        if u32::from(local_variable.start_pc) + u32::from(local_variable.length)
            > u32::from(code_length)
        {
            return Err(VerificationError {
                context: "LocalVariableTypeTable Attribute".to_string(),
                message: format!(
                    "Invalid range start_pc {} + length {} in LocalVariableTypeTable (code length {})",
                    local_variable.start_pc, local_variable.length, code_length
                ),
            });
        }
        // Verify name_index and signature_index
        match class_file.constant_pool.get(local_variable.name_index) {
            Some(Constant::Utf8(_)) => {}
            Some(_) => {
                return Err(InvalidConstantPoolIndexType(local_variable.name_index));
            }
            None => return Err(InvalidConstantPoolIndex(local_variable.name_index)),
        }
        match class_file.constant_pool.get(local_variable.signature_index) {
            Some(Constant::Utf8(_)) => {}
            Some(_) => {
                return Err(InvalidConstantPoolIndexType(local_variable.signature_index));
            }
            None => {
                return Err(InvalidConstantPoolIndex(local_variable.signature_index));
            }
        }
    }
    Ok(())
}

fn verify_bootstrap_methods(class_file: &ClassFile<'_>, methods: &[BootstrapMethod]) -> Result<()> {
    for method in methods {
        match class_file.constant_pool.get(method.bootstrap_method_ref) {
            Some(Constant::MethodHandle { .. }) => {}
            Some(_) => return Err(InvalidConstantPoolIndexType(method.bootstrap_method_ref)),
            None => return Err(InvalidConstantPoolIndex(method.bootstrap_method_ref)),
        }
        for argument in &method.arguments {
            match class_file.constant_pool.get(*argument) {
                Some(_) => {} // Can be various constants
                None => return Err(InvalidConstantPoolIndex(*argument)),
            }
        }
    }
    Ok(())
}

fn verify_method_parameters(
    class_file: &ClassFile<'_>,
    parameters: &[MethodParameter],
) -> Result<()> {
    for parameter in parameters {
        if parameter.name_index == 0 {
            continue;
        }
        match class_file.constant_pool.get(parameter.name_index) {
            Some(Constant::Utf8(_)) => {}
            Some(_) => return Err(InvalidConstantPoolIndexType(parameter.name_index)),
            None => return Err(InvalidConstantPoolIndex(parameter.name_index)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod code_info_tests {
    use super::*;
    use crate::attributes::{AnnotationElement, Instruction};

    #[test]
    fn test_verify_with_code_info_strict_and_runtime() -> Result<()> {
        let mut class_file = ClassFile {
            version: JAVA_7,
            ..ClassFile::default()
        };
        verify_with_code_info(&class_file, &[], AttributeContext::Class, None)?;
        verify_with_code_info_runtime(&class_file, &[], AttributeContext::Class, None)?;

        // Code attribute verified with code_info = None
        let code_name = class_file.constant_pool.add_utf8("Code")?;
        let m_name = class_file.constant_pool.add_utf8("m")?;
        let m_desc = class_file.constant_pool.add_utf8("()V")?;
        let method = Method {
            access_flags: crate::MethodAccessFlags::PUBLIC | crate::MethodAccessFlags::STATIC,
            name_index: m_name,
            descriptor_index: m_desc,
            attributes: vec![],
        };
        let code_attr = Attribute::Code {
            name_index: code_name,
            max_stack: 0,
            max_locals: 0,
            code: vec![Instruction::Return],
            exception_table: vec![],
            attributes: vec![],
        };
        verify(&class_file, &[code_attr], AttributeContext::Method(&method))?;

        // AnnotationDefault skipped in Runtime mode even with invalid element index
        let ad_name = class_file.constant_pool.add_utf8("AnnotationDefault")?;
        let ad_attr = Attribute::AnnotationDefault {
            name_index: ad_name,
            element: AnnotationElement::Int {
                const_value_index: 999,
            },
        };
        verify_runtime(&class_file, &[ad_attr], AttributeContext::Method(&method))?;

        // Java 7+ anonymous inner class with non-zero outer class index
        let ic_name = class_file.constant_pool.add_utf8("InnerClasses")?;
        let inner = class_file.constant_pool.add_class("Outer$1")?;
        let outer = class_file.constant_pool.add_class("Outer")?;
        let ic_attr = Attribute::InnerClasses {
            name_index: ic_name,
            classes: vec![InnerClass {
                class_info_index: inner,
                outer_class_info_index: outer,
                name_index: 0,
                access_flags: NestedClassAccessFlags::PUBLIC,
            }],
        };
        assert!(verify(&class_file, &[ic_attr], AttributeContext::Class).is_err());

        Ok(())
    }
}
