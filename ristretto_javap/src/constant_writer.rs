//! Constant pool formatting, value resolution, and Java literal escaping matching `OpenJDK` `javap`.

use crate::writer::IndentWriter;
use ristretto_classfile::{Constant, ConstantPool, ReferenceKind};
use std::fmt::{self, Write};

const MAX_RESOLVE_DEPTH: usize = 16;

/// Write the entire `Constant pool:` table in verbose mode.
pub(crate) fn write_constant_pool<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
) -> fmt::Result {
    writer.println("Constant pool:")?;
    writer.indent(1);
    let max_index = cp.len();
    let index_width = max_index.to_string().len() + 1;

    for idx_usize in 1..=max_index {
        let Ok(index) = u16::try_from(idx_usize) else {
            break;
        };
        let Some(constant) = cp.get(index) else {
            continue;
        };
        let idx_str = format!("#{index}");
        let tag = cp_tag_name(constant);
        writer.print_fmt(format_args!("{idx_str:>index_width$} = {tag:<18} "))?;
        write_constant_entry_body(writer, cp, constant)?;
        writer.newline()?;
    }

    writer.indent(-1);
    Ok(())
}

fn cp_tag_name(constant: &Constant<'_>) -> &'static str {
    match constant {
        Constant::Utf8(_) => "Utf8",
        Constant::Integer(_) => "Integer",
        Constant::Float(_) => "Float",
        Constant::Long(_) => "Long",
        Constant::Double(_) => "Double",
        Constant::Class(_) => "Class",
        Constant::String(_) => "String",
        Constant::FieldRef { .. } => "Fieldref",
        Constant::MethodRef { .. } => "Methodref",
        Constant::InterfaceMethodRef { .. } => "InterfaceMethodref",
        Constant::NameAndType { .. } => "NameAndType",
        Constant::MethodHandle { .. } => "MethodHandle",
        Constant::MethodType(_) => "MethodType",
        Constant::Dynamic { .. } => "Dynamic",
        Constant::InvokeDynamic { .. } => "InvokeDynamic",
        Constant::Module(_) => "Module",
        Constant::Package(_) => "Package",
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive match over all 17 JVMS constant pool entry tags"
)]
fn write_constant_entry_body<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    constant: &Constant<'_>,
) -> fmt::Result {
    match constant {
        Constant::Utf8(value) => {
            writer.print(&escape_cp_string(&value.to_str_lossy()))?;
        }
        Constant::Integer(value) => {
            writer.print_fmt(format_args!("{value}"))?;
        }
        Constant::Float(value) => {
            writer.print(&format_java_float(*value))?;
        }
        Constant::Long(value) => {
            writer.print_fmt(format_args!("{value}l"))?;
        }
        Constant::Double(value) => {
            writer.print(&format_java_double(*value))?;
        }
        Constant::Class(name_index)
        | Constant::Module(name_index)
        | Constant::Package(name_index) => {
            writer.print_fmt(format_args!("#{name_index}"))?;
            writer.tab();
            writer.print_fmt(format_args!(
                "// {}",
                resolve_class_checked(cp, *name_index)
            ))?;
        }
        Constant::String(string_index) => {
            writer.print_fmt(format_args!("#{string_index}"))?;
            writer.tab();
            writer.print_fmt(format_args!(
                "// {}",
                escape_cp_string(&resolve_utf8_or_fallback(cp, *string_index))
            ))?;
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
            writer.print_fmt(format_args!("#{class_index}.#{name_and_type_index}"))?;
            writer.tab();
            writer.print_fmt(format_args!(
                "// {}",
                resolve_member_ref(cp, *class_index, *name_and_type_index, None, 0)
            ))?;
        }
        Constant::NameAndType {
            name_index,
            descriptor_index,
        } => {
            writer.print_fmt(format_args!("#{name_index}:#{descriptor_index}"))?;
            writer.tab();
            writer.print_fmt(format_args!(
                "// {}",
                resolve_name_and_type(cp, *name_index, *descriptor_index)
            ))?;
        }
        Constant::MethodHandle {
            reference_kind,
            reference_index,
        } => {
            let kind_num = reference_kind_code(*reference_kind);
            writer.print_fmt(format_args!("{kind_num}:#{reference_index}"))?;
            writer.tab();
            writer.print_fmt(format_args!(
                "// {} {}",
                reference_kind_name(*reference_kind),
                string_value(cp, *reference_index)
            ))?;
        }
        Constant::MethodType(descriptor_index) => {
            writer.print_fmt(format_args!("#{descriptor_index}"))?;
            writer.tab();
            // OpenJDK javap emits two spaces after `//` for MethodType entries (`//  (...)...`).
            writer.print_fmt(format_args!(
                "//  {}",
                escape_cp_string(&resolve_utf8_or_fallback(cp, *descriptor_index))
            ))?;
        }
        Constant::Dynamic {
            bootstrap_method_attr_index,
            name_and_type_index,
        }
        | Constant::InvokeDynamic {
            bootstrap_method_attr_index,
            name_and_type_index,
        } => {
            writer.print_fmt(format_args!(
                "#{bootstrap_method_attr_index}:#{name_and_type_index}"
            ))?;
            writer.tab();
            writer.print_fmt(format_args!(
                "// #{bootstrap_method_attr_index}:{}",
                string_value(cp, *name_and_type_index)
            ))?;
        }
    }
    Ok(())
}

/// Resolve a constant pool entry to `OpenJDK` `javap`'s `ConstantWriter.stringValue` representation.
pub(crate) fn string_value(cp: &ConstantPool<'_>, index: u16) -> String {
    string_value_depth(cp, index, 0)
}

fn string_value_depth(cp: &ConstantPool<'_>, index: u16, depth: usize) -> String {
    if depth >= MAX_RESOLVE_DEPTH {
        return format!("#{index}");
    }
    let Some(constant) = cp.get(index) else {
        return format!("#{index}");
    };
    match constant {
        Constant::Utf8(value) => escape_cp_string(&value.to_str_lossy()),
        Constant::Integer(value) => value.to_string(),
        Constant::Float(value) => format_java_float(*value),
        Constant::Long(value) => format!("{value}l"),
        Constant::Double(value) => format_java_double(*value),
        Constant::Class(name_index)
        | Constant::Module(name_index)
        | Constant::Package(name_index) => resolve_class_checked(cp, *name_index),
        Constant::String(string_index) => {
            escape_cp_string(&resolve_utf8_or_fallback(cp, *string_index))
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
        } => resolve_member_ref(cp, *class_index, *name_and_type_index, None, depth + 1),
        Constant::NameAndType {
            name_index,
            descriptor_index,
        } => resolve_name_and_type(cp, *name_index, *descriptor_index),
        Constant::MethodHandle {
            reference_kind,
            reference_index,
        } => format!(
            "{} {}",
            reference_kind_name(*reference_kind),
            string_value_depth(cp, *reference_index, depth + 1)
        ),
        Constant::MethodType(descriptor_index) => {
            escape_cp_string(&resolve_utf8_or_fallback(cp, *descriptor_index))
        }
        Constant::Dynamic {
            bootstrap_method_attr_index,
            name_and_type_index,
        }
        | Constant::InvokeDynamic {
            bootstrap_method_attr_index,
            name_and_type_index,
        } => format!(
            "#{bootstrap_method_attr_index}:{}",
            string_value_depth(cp, *name_and_type_index, depth + 1)
        ),
    }
}

/// Format the `// <tag> <value>` comment for a constant pool reference in bytecode disassembly.
///
/// Mirrors `OpenJDK` `javap`'s `CodeWriter.printConstantPoolRefAndValue`: omits the owner class
/// prefix when a `Fieldref`, `Methodref`, or `InterfaceMethodref` belongs to `this_class`.
pub(crate) fn format_instruction_comment(
    cp: &ConstantPool<'_>,
    this_class: u16,
    index: u16,
) -> String {
    let Some(constant) = cp.get(index) else {
        return format!("#{index}");
    };
    let tag = instruction_tag_name(constant);
    let value = match constant {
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
        } => resolve_member_ref(cp, *class_index, *name_and_type_index, Some(this_class), 0),
        _ => string_value(cp, index),
    };
    format!("{tag} {value}")
}

/// Format `ConstantValue: <tag> <value>` (used inside `-v` field output).
pub(crate) fn format_verbose_constant_value(cp: &ConstantPool<'_>, index: u16) -> String {
    let Some(constant) = cp.get(index) else {
        return format!("#{index}");
    };
    let tag = instruction_tag_name(constant);
    format!("{tag} {}", string_value(cp, index))
}

fn instruction_tag_name(constant: &Constant<'_>) -> &'static str {
    match constant {
        Constant::Utf8(_) => "Utf8",
        Constant::Integer(_) => "int",
        Constant::Float(_) => "float",
        Constant::Long(_) => "long",
        Constant::Double(_) => "double",
        Constant::Class(_) => "class",
        Constant::String(_) => "String",
        Constant::FieldRef { .. } => "Field",
        Constant::MethodRef { .. } => "Method",
        Constant::InterfaceMethodRef { .. } => "InterfaceMethod",
        Constant::NameAndType { .. } => "NameAndType",
        Constant::MethodHandle { .. } => "MethodHandle",
        Constant::MethodType(_) => "MethodType",
        Constant::Dynamic { .. } => "Dynamic",
        Constant::InvokeDynamic { .. } => "InvokeDynamic",
        Constant::Module(_) => "Module",
        Constant::Package(_) => "Package",
    }
}

fn resolve_member_ref(
    cp: &ConstantPool<'_>,
    class_index: u16,
    name_and_type_index: u16,
    omit_owner: Option<u16>,
    depth: usize,
) -> String {
    let nat = string_value_depth(cp, name_and_type_index, depth + 1);
    if omit_owner == Some(class_index) {
        nat
    } else {
        let owner = string_value_depth(cp, class_index, depth + 1);
        format!("{owner}.{nat}")
    }
}

fn resolve_name_and_type(cp: &ConstantPool<'_>, name_index: u16, descriptor_index: u16) -> String {
    let name = check_name(&resolve_utf8_or_fallback(cp, name_index));
    let descriptor = escape_cp_string(&resolve_utf8_or_fallback(cp, descriptor_index));
    format!("{name}:{descriptor}")
}

pub(crate) fn resolve_utf8_or_fallback(cp: &ConstantPool<'_>, index: u16) -> String {
    cp.try_get_utf8(index).map_or_else(
        |_| format!("#{index}"),
        |value| value.to_str_lossy().into_owned(),
    )
}

pub(crate) fn resolve_class_internal(cp: &ConstantPool<'_>, index: u16) -> Option<String> {
    cp.try_get_class(index)
        .ok()
        .map(|s| s.to_str_lossy().into_owned())
}

pub(crate) fn resolve_module_name(cp: &ConstantPool<'_>, index: u16) -> Option<String> {
    cp.try_get_module(index)
        .ok()
        .map(|s| s.to_str_lossy().into_owned())
}

pub(crate) fn resolve_package_name(cp: &ConstantPool<'_>, index: u16) -> Option<String> {
    cp.try_get_package(index)
        .ok()
        .map(|s| s.to_str_lossy().into_owned())
}

fn resolve_class_checked(cp: &ConstantPool<'_>, utf8_index: u16) -> String {
    check_name(&resolve_utf8_or_fallback(cp, utf8_index))
}

/// Quote identifiers that are not simple Java identifier / slash-separated paths (e.g. `<init>`,
/// `"[I"`, `"module-info"`, `"java.base"`), mirroring `OpenJDK` `ConstantWriter.checkName`.
pub(crate) fn check_name(name: &str) -> String {
    if name.is_empty() {
        return "\"\"".to_string();
    }
    let needs_quotes = !is_unquoted_cp_name(name);
    if needs_quotes {
        format!("\"{}\"", escape_cp_string(name))
    } else {
        name.to_string()
    }
}

fn is_unquoted_cp_name(name: &str) -> bool {
    let mut at_start = true;
    for ch in name.chars() {
        if ch == '/' {
            if at_start {
                return false;
            }
            at_start = true;
            continue;
        }
        if at_start {
            if !is_java_identifier_start(ch) {
                return false;
            }
            at_start = false;
        } else if !is_java_identifier_part(ch) {
            return false;
        }
    }
    !at_start
}

fn is_java_identifier_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphabetic()
}

fn is_java_identifier_part(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphanumeric()
}

/// Escape characters for constant pool UTF-8 / string comments (matching `ConstantWriter.stringValue`).
pub(crate) fn escape_cp_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\'' => out.push_str("\\'"),
            '\"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (0x7F..=0x9F).contains(&(c as u32)) => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Format a Java `String` literal for `-constants` and pretty-printed annotations (matching
/// `ClassWriter.getConstantStringValue`).
pub(crate) fn format_java_string_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        escape_java_literal_char(ch, '"', &mut out);
    }
    out.push('"');
    out
}

/// Format a Java `char` literal for `-constants` and pretty-printed annotations (matching
/// `ClassWriter.getConstantCharValue`).
pub(crate) fn format_java_char_literal(ch: char) -> String {
    let mut out = String::with_capacity(8);
    out.push('\'');
    escape_java_literal_char(ch, '\'', &mut out);
    out.push('\'');
    out
}

fn escape_java_literal_char(ch: char, quote: char, out: &mut String) {
    match ch {
        '\u{0008}' => out.push_str("\\b"),
        '\u{000C}' => out.push_str("\\f"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\\' => out.push_str("\\\\"),
        c if c == quote => {
            out.push('\\');
            out.push(quote);
        }
        c if (c as u32) < 0x20 || (c as u32) > 0x7E => {
            let code = c as u32;
            if code <= 0xFFFF {
                let _ = write!(out, "\\u{code:04x}");
            } else {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
        c => out.push(c),
    }
}

/// Format a `f32` value matching Java's `Float.toString(v) + "f"`.
pub(crate) fn format_java_float(value: f32) -> String {
    if value.is_nan() {
        return "NaNf".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinityf".to_string()
        } else {
            "Infinityf".to_string()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0f".to_string()
        } else {
            "0.0f".to_string()
        };
    }
    // Java's Float.toString formats Float.MIN_VALUE (subnormal 0x0000_0001) as 1.4E-45.
    if value.to_bits() & 0x7FFF_FFFF == 1 {
        return if value.is_sign_negative() {
            "-1.4E-45f".to_string()
        } else {
            "1.4E-45f".to_string()
        };
    }
    let abs = value.abs();
    let formatted = if (1e-3f32..1e7f32).contains(&abs) {
        ensure_decimal_in_fixed(&format!("{value}"))
    } else {
        ensure_decimal_in_scientific(&format!("{value:E}"))
    };
    format!("{formatted}f")
}

/// Format a `f64` value matching Java's `Double.toString(v) + "d"`.
pub(crate) fn format_java_double(value: f64) -> String {
    if value.is_nan() {
        return "NaNd".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinityd".to_string()
        } else {
            "Infinityd".to_string()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0d".to_string()
        } else {
            "0.0d".to_string()
        };
    }
    // Java's Double.toString formats Double.MIN_VALUE (subnormal 0x0000_0000_0000_0001) as 4.9E-324.
    if value.to_bits() & 0x7FFF_FFFF_FFFF_FFFF == 1 {
        return if value.is_sign_negative() {
            "-4.9E-324d".to_string()
        } else {
            "4.9E-324d".to_string()
        };
    }
    let abs = value.abs();
    let formatted = if (1e-3f64..1e7f64).contains(&abs) {
        ensure_decimal_in_fixed(&format!("{value}"))
    } else {
        ensure_decimal_in_scientific(&format!("{value:E}"))
    };
    format!("{formatted}d")
}

fn ensure_decimal_in_fixed(raw: &str) -> String {
    if raw.contains('.') {
        raw.to_string()
    } else {
        format!("{raw}.0")
    }
}

fn ensure_decimal_in_scientific(raw: &str) -> String {
    if let Some((mantissa, exponent)) = raw.split_once('E') {
        let mantissa_with_dot = if mantissa.contains('.') {
            mantissa.to_string()
        } else {
            format!("{mantissa}.0")
        };
        format!("{mantissa_with_dot}E{exponent}")
    } else {
        raw.to_string()
    }
}

/// Numeric reference kind code (1..=9).
pub(crate) const fn reference_kind_code(kind: ReferenceKind) -> u8 {
    match kind {
        ReferenceKind::GetField => 1,
        ReferenceKind::GetStatic => 2,
        ReferenceKind::PutField => 3,
        ReferenceKind::PutStatic => 4,
        ReferenceKind::InvokeVirtual => 5,
        ReferenceKind::InvokeStatic => 6,
        ReferenceKind::InvokeSpecial => 7,
        ReferenceKind::NewInvokeSpecial => 8,
        ReferenceKind::InvokeInterface => 9,
    }
}

/// Symbolic reference kind name (`REF_getField`, ..., `REF_invokeInterface`).
pub(crate) const fn reference_kind_name(kind: ReferenceKind) -> &'static str {
    match kind {
        ReferenceKind::GetField => "REF_getField",
        ReferenceKind::GetStatic => "REF_getStatic",
        ReferenceKind::PutField => "REF_putField",
        ReferenceKind::PutStatic => "REF_putStatic",
        ReferenceKind::InvokeVirtual => "REF_invokeVirtual",
        ReferenceKind::InvokeStatic => "REF_invokeStatic",
        ReferenceKind::InvokeSpecial => "REF_invokeSpecial",
        ReferenceKind::NewInvokeSpecial => "REF_newInvokeSpecial",
        ReferenceKind::InvokeInterface => "REF_invokeInterface",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::JavaString;

    #[test]
    fn covers_constant_writer_fallbacks_and_all_instruction_tags() {
        let mut cp = ConstantPool::default();
        let utf8_idx = cp.add_utf8("hello").unwrap();
        assert_eq!(
            string_value_depth(&cp, utf8_idx, MAX_RESOLVE_DEPTH),
            format!("#{utf8_idx}")
        );
        assert_eq!(string_value(&cp, 99), "#99");
        assert_eq!(string_value(&cp, utf8_idx), "hello");
        assert_eq!(format_instruction_comment(&cp, 1, 99), "#99");
        assert_eq!(format_verbose_constant_value(&cp, 99), "#99");
        assert_eq!(resolve_utf8_or_fallback(&cp, 99), "#99");
        assert_eq!(ensure_decimal_in_scientific("123"), "123");

        assert_eq!(
            instruction_tag_name(&Constant::Utf8(JavaString::from("a").into())),
            "Utf8"
        );
        assert_eq!(
            instruction_tag_name(&Constant::NameAndType {
                name_index: 1,
                descriptor_index: 1,
            }),
            "NameAndType"
        );
        assert_eq!(
            instruction_tag_name(&Constant::MethodHandle {
                reference_kind: ReferenceKind::InvokeStatic,
                reference_index: 1,
            }),
            "MethodHandle"
        );
        assert_eq!(instruction_tag_name(&Constant::MethodType(1)), "MethodType");
        assert_eq!(
            instruction_tag_name(&Constant::Dynamic {
                bootstrap_method_attr_index: 0,
                name_and_type_index: 1,
            }),
            "Dynamic"
        );
        assert_eq!(
            instruction_tag_name(&Constant::InvokeDynamic {
                bootstrap_method_attr_index: 0,
                name_and_type_index: 1,
            }),
            "InvokeDynamic"
        );
        assert_eq!(instruction_tag_name(&Constant::Module(1)), "Module");
        assert_eq!(instruction_tag_name(&Constant::Package(1)), "Package");
    }
}
