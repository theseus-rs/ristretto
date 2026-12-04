//! Annotation, parameter annotation, type annotation, and `AnnotationDefault` formatting
//! matching `OpenJDK` 25 `javap`.

use crate::constant_writer::{
    format_java_char_literal, format_java_double, format_java_float, format_java_string_literal,
    resolve_utf8_or_fallback,
};
use crate::signature::parse_descriptor_type;
use crate::writer::IndentWriter;
use ristretto_classfile::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, ParameterAnnotation, TargetPath,
    TargetType, TypeAnnotation,
};
use ristretto_classfile::{Constant, ConstantPool};
use std::fmt::{self, Write};

/// Write a `RuntimeVisibleAnnotations` or `RuntimeInvisibleAnnotations` list.
pub(crate) fn write_annotations<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    attr_name: &str,
    annotations: &[Annotation],
) -> fmt::Result {
    writer.println_fmt(format_args!("{attr_name}:"))?;
    writer.indent(1);
    for (index, annotation) in annotations.iter().enumerate() {
        writer.print_fmt(format_args!("{index}: "))?;
        write_raw_annotation(writer, annotation)?;
        writer.newline()?;
        writer.indent(1);
        write_pretty_annotation(writer, cp, annotation, false)?;
        writer.newline()?;
        writer.indent(-1);
    }
    writer.indent(-1);
    Ok(())
}

/// Write a `RuntimeVisibleParameterAnnotations` or `RuntimeInvisibleParameterAnnotations` list.
pub(crate) fn write_parameter_annotations<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    attr_name: &str,
    parameters: &[ParameterAnnotation],
) -> fmt::Result {
    writer.println_fmt(format_args!("{attr_name}:"))?;
    writer.indent(1);
    for (param_index, parameter) in parameters.iter().enumerate() {
        writer.println_fmt(format_args!("parameter {param_index}:"))?;
        writer.indent(1);
        for (ann_index, annotation) in parameter.annotations.iter().enumerate() {
            writer.print_fmt(format_args!("{ann_index}: "))?;
            write_raw_annotation(writer, annotation)?;
            writer.newline()?;
            writer.indent(1);
            write_pretty_annotation(writer, cp, annotation, false)?;
            writer.newline()?;
            writer.indent(-1);
        }
        writer.indent(-1);
    }
    writer.indent(-1);
    Ok(())
}

/// Write a `RuntimeVisibleTypeAnnotations` or `RuntimeInvisibleTypeAnnotations` list.
pub(crate) fn write_type_annotations<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    attr_name: &str,
    type_annotations: &[TypeAnnotation],
) -> fmt::Result {
    writer.println_fmt(format_args!("{attr_name}:"))?;
    writer.indent(1);
    for (index, ta) in type_annotations.iter().enumerate() {
        writer.print_fmt(format_args!("{index}: "))?;
        write_raw_annotation_parts(writer, ta.type_index, &ta.elements)?;
        writer.print(": ")?;
        write_target_info(writer, &ta.target_type)?;
        if !ta.type_path.is_empty() {
            writer.print(", location=[")?;
            for (path_index, path) in ta.type_path.iter().enumerate() {
                if path_index > 0 {
                    writer.print(", ")?;
                }
                write_type_path(writer, path)?;
            }
            writer.print("]")?;
        }
        writer.newline()?;
        writer.indent(1);
        write_pretty_annotation_parts(writer, cp, ta.type_index, &ta.elements, false)?;
        writer.newline()?;
        writer.indent(-1);
    }
    writer.indent(-1);
    Ok(())
}

/// Write an `AnnotationDefault` attribute.
pub(crate) fn write_annotation_default<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    element: &AnnotationElement,
) -> fmt::Result {
    writer.println("AnnotationDefault:")?;
    writer.indent(1);
    writer.print("default_value: ")?;
    write_raw_element(writer, element)?;
    writer.newline()?;
    writer.indent(1);
    write_pretty_element(writer, cp, element)?;
    writer.newline()?;
    writer.indent(-2);
    Ok(())
}

fn write_raw_annotation<W: Write>(
    writer: &mut IndentWriter<W>,
    annotation: &Annotation,
) -> fmt::Result {
    write_raw_annotation_parts(writer, annotation.type_index, &annotation.elements)
}

fn write_raw_annotation_parts<W: Write>(
    writer: &mut IndentWriter<W>,
    type_index: u16,
    elements: &[AnnotationValuePair],
) -> fmt::Result {
    writer.print_fmt(format_args!("#{type_index}("))?;
    for (index, pair) in elements.iter().enumerate() {
        if index > 0 {
            writer.print(",")?;
        }
        writer.print_fmt(format_args!("#{}=", pair.name_index))?;
        write_raw_element(writer, &pair.value)?;
    }
    writer.print(")")
}

fn write_raw_element<W: Write>(
    writer: &mut IndentWriter<W>,
    element: &AnnotationElement,
) -> fmt::Result {
    match element {
        AnnotationElement::Byte { const_value_index } => {
            writer.print_fmt(format_args!("B#{const_value_index}"))
        }
        AnnotationElement::Char { const_value_index } => {
            writer.print_fmt(format_args!("C#{const_value_index}"))
        }
        AnnotationElement::Double { const_value_index } => {
            writer.print_fmt(format_args!("D#{const_value_index}"))
        }
        AnnotationElement::Float { const_value_index } => {
            writer.print_fmt(format_args!("F#{const_value_index}"))
        }
        AnnotationElement::Int { const_value_index } => {
            writer.print_fmt(format_args!("I#{const_value_index}"))
        }
        AnnotationElement::Long { const_value_index } => {
            writer.print_fmt(format_args!("J#{const_value_index}"))
        }
        AnnotationElement::Short { const_value_index } => {
            writer.print_fmt(format_args!("S#{const_value_index}"))
        }
        AnnotationElement::Boolean { const_value_index } => {
            writer.print_fmt(format_args!("Z#{const_value_index}"))
        }
        AnnotationElement::String { const_value_index } => {
            writer.print_fmt(format_args!("s#{const_value_index}"))
        }
        AnnotationElement::Enum {
            type_name_index,
            const_name_index,
        } => writer.print_fmt(format_args!("e#{type_name_index}.#{const_name_index}")),
        AnnotationElement::Class { class_info_index } => {
            writer.print_fmt(format_args!("c#{class_info_index}"))
        }
        AnnotationElement::Annotation { annotation } => {
            writer.print("@")?;
            write_raw_annotation(writer, annotation)
        }
        AnnotationElement::Array { values } => {
            writer.print("[")?;
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    writer.print(",")?;
                }
                write_raw_element(writer, value)?;
            }
            writer.print("]")
        }
    }
}

fn write_pretty_annotation<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    annotation: &Annotation,
    with_at_prefix: bool,
) -> fmt::Result {
    write_pretty_annotation_parts(
        writer,
        cp,
        annotation.type_index,
        &annotation.elements,
        with_at_prefix,
    )
}

fn write_pretty_annotation_parts<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    type_index: u16,
    elements: &[AnnotationValuePair],
    with_at_prefix: bool,
) -> fmt::Result {
    if with_at_prefix {
        writer.print("@")?;
    }
    let raw_type = resolve_utf8_or_fallback(cp, type_index);
    let type_name = parse_descriptor_type(&raw_type).map_or(raw_type, |ty| ty.format());
    writer.print(&type_name)?;
    if !elements.is_empty() {
        writer.println("(")?;
        writer.indent(1);
        for pair in elements {
            let name = resolve_utf8_or_fallback(cp, pair.name_index);
            writer.print_fmt(format_args!("{name}="))?;
            write_pretty_element(writer, cp, &pair.value)?;
            writer.newline()?;
        }
        writer.indent(-1);
        writer.print(")")?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive match over all 13 JVMS annotation element value tags"
)]
fn write_pretty_element<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    element: &AnnotationElement,
) -> fmt::Result {
    match element {
        AnnotationElement::Byte { const_value_index } => {
            if let Some(Constant::Integer(value)) = cp.get(*const_value_index) {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "JVMS stores byte annotation constants in CONSTANT_Integer_info"
                )]
                let byte_val = *value as i8;
                writer.print_fmt(format_args!("(byte) {byte_val}"))
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::Short { const_value_index } => {
            if let Some(Constant::Integer(value)) = cp.get(*const_value_index) {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "JVMS stores short annotation constants in CONSTANT_Integer_info"
                )]
                let short_val = *value as i16;
                writer.print_fmt(format_args!("(short) {short_val}"))
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::Char { const_value_index } => {
            if let Some(Constant::Integer(value)) = cp.get(*const_value_index) {
                #[expect(
                    clippy::cast_sign_loss,
                    reason = "JVMS stores char annotation constants as unsigned 16-bit code units in CONSTANT_Integer_info"
                )]
                let code_unit = (*value as u32) & 0xFFFF;
                if let Some(ch) = char::from_u32(code_unit) {
                    writer.print(&format_java_char_literal(ch))
                } else {
                    writer.print_fmt(format_args!("'\\u{code_unit:04x}'"))
                }
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::Int { const_value_index } => {
            if let Some(Constant::Integer(value)) = cp.get(*const_value_index) {
                writer.print_fmt(format_args!("{value}"))
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::Long { const_value_index } => {
            if let Some(Constant::Long(value)) = cp.get(*const_value_index) {
                writer.print_fmt(format_args!("{value}l"))
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::Float { const_value_index } => {
            if let Some(Constant::Float(value)) = cp.get(*const_value_index) {
                writer.print(&format_java_float(*value))
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::Double { const_value_index } => {
            if let Some(Constant::Double(value)) = cp.get(*const_value_index) {
                writer.print(&format_java_double(*value))
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::Boolean { const_value_index } => {
            if let Some(Constant::Integer(value)) = cp.get(*const_value_index) {
                writer.print(if *value != 0 { "true" } else { "false" })
            } else {
                writer.print_fmt(format_args!("#{const_value_index}"))
            }
        }
        AnnotationElement::String { const_value_index } => {
            let value = resolve_utf8_or_fallback(cp, *const_value_index);
            writer.print(&format_java_string_literal(&value))
        }
        AnnotationElement::Enum {
            type_name_index,
            const_name_index,
        } => {
            let type_name = resolve_utf8_or_fallback(cp, *type_name_index);
            let const_name = resolve_utf8_or_fallback(cp, *const_name_index);
            writer.print_fmt(format_args!("{type_name}.{const_name}"))
        }
        AnnotationElement::Class { class_info_index } => {
            let descriptor = resolve_utf8_or_fallback(cp, *class_info_index);
            writer.print_fmt(format_args!("class {descriptor}"))
        }
        AnnotationElement::Annotation { annotation } => {
            write_pretty_annotation(writer, cp, annotation, true)
        }
        AnnotationElement::Array { values } => {
            writer.print("[")?;
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    writer.print(",")?;
                }
                write_pretty_element(writer, cp, value)?;
            }
            writer.print("]")
        }
    }
}

fn write_target_info<W: Write>(writer: &mut IndentWriter<W>, target: &TargetType) -> fmt::Result {
    let name = target_type_name(target.target_type());
    writer.print(name)?;
    match target {
        TargetType::TypeParameter {
            type_parameter_index,
            ..
        } => writer.print_fmt(format_args!(", param_index={type_parameter_index}")),
        TargetType::SuperType {
            supertype_index, ..
        } => writer.print_fmt(format_args!(", type_index={supertype_index}")),
        TargetType::TypeParameterBound {
            type_parameter_index,
            bound_index,
            ..
        } => writer.print_fmt(format_args!(
            ", param_index={type_parameter_index}, bound_index={bound_index}"
        )),
        TargetType::Empty { .. } => Ok(()),
        TargetType::FormalParameter {
            formal_parameter_index,
            ..
        } => writer.print_fmt(format_args!(", param_index={formal_parameter_index}")),
        TargetType::Throws {
            throws_type_index, ..
        } => writer.print_fmt(format_args!(", type_index={throws_type_index}")),
        TargetType::LocalVar {
            local_variable_targets,
            ..
        } => {
            for entry in local_variable_targets {
                writer.print_fmt(format_args!(
                    ", {{start_pc={}, length={}, index={}}}",
                    entry.start_pc, entry.length, entry.index
                ))?;
            }
            Ok(())
        }
        TargetType::Catch {
            exception_table_index,
            ..
        } => writer.print_fmt(format_args!(", exception_index={exception_table_index}")),
        TargetType::Offset { offset, .. } => writer.print_fmt(format_args!(", offset={offset}")),
        TargetType::TypeArgument {
            offset,
            type_argument_index,
            ..
        } => writer.print_fmt(format_args!(
            ", offset={offset}, type_index={type_argument_index}"
        )),
    }
}

fn target_type_name(tag: u8) -> &'static str {
    match tag {
        0x00 => "CLASS_TYPE_PARAMETER",
        0x01 => "METHOD_TYPE_PARAMETER",
        0x10 => "CLASS_EXTENDS",
        0x11 => "CLASS_TYPE_PARAMETER_BOUND",
        0x12 => "METHOD_TYPE_PARAMETER_BOUND",
        0x13 => "FIELD",
        0x14 => "METHOD_RETURN",
        0x15 => "METHOD_RECEIVER",
        0x16 => "METHOD_FORMAL_PARAMETER",
        0x17 => "THROWS",
        0x40 => "LOCAL_VARIABLE",
        0x41 => "RESOURCE_VARIABLE",
        0x42 => "EXCEPTION_PARAMETER",
        0x43 => "INSTANCEOF",
        0x44 => "NEW",
        0x45 => "CONSTRUCTOR_REFERENCE",
        0x46 => "METHOD_REFERENCE",
        0x47 => "CAST",
        0x48 => "CONSTRUCTOR_INVOCATION_TYPE_ARGUMENT",
        0x49 => "METHOD_INVOCATION_TYPE_ARGUMENT",
        0x4A => "CONSTRUCTOR_REFERENCE_TYPE_ARGUMENT",
        0x4B => "METHOD_REFERENCE_TYPE_ARGUMENT",
        _ => "UNKNOWN",
    }
}

fn write_type_path<W: Write>(writer: &mut IndentWriter<W>, path: &TargetPath) -> fmt::Result {
    match path.type_path_kind {
        0 => writer.print("ARRAY"),
        1 => writer.print("INNER_TYPE"),
        2 => writer.print("WILDCARD"),
        3 => writer.print_fmt(format_args!("TYPE_ARGUMENT({})", path.type_argument_index)),
        kind => writer.print_fmt(format_args!("UNKNOWN({kind})")),
    }
}
