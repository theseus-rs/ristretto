//! Class, field, method, and record component attribute formatting matching `OpenJDK` `javap`.

use crate::annotation_writer;
use crate::constant_writer::{
    check_name, format_verbose_constant_value, resolve_class_internal, resolve_module_name,
    resolve_package_name, resolve_utf8_or_fallback, string_value,
};
use crate::signature::{internal_to_java_name, parse_field_type};
use crate::writer::IndentWriter;
use ristretto_classfile::ConstantPool;
use ristretto_classfile::attributes::{
    Attribute, BootstrapMethod, ExportsFlags, InnerClass, MethodParameter,
    MethodParameterAccessFlags, ModuleAccessFlags, ModuleAttribute, NestedClassAccessFlags,
    OpensFlags, Record, RequiresFlags,
};
use std::fmt::{self, Write};

/// Write any non-`Code` attribute in verbose format.
#[expect(
    clippy::too_many_lines,
    reason = "exhaustive dispatch across all 30 JVMS attribute variants"
)]
pub(crate) fn write_attribute<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    attribute: &Attribute,
) -> fmt::Result {
    match attribute {
        Attribute::ConstantValue {
            constant_value_index,
            ..
        } => {
            let formatted = format_verbose_constant_value(cp, *constant_value_index);
            writer.println_fmt(format_args!("ConstantValue: {formatted}"))
        }
        Attribute::Exceptions {
            exception_indexes, ..
        } => write_exceptions(writer, cp, exception_indexes),
        Attribute::InnerClasses { classes, .. } => write_inner_classes(writer, cp, classes),
        Attribute::EnclosingMethod {
            class_index,
            method_index,
            ..
        } => write_enclosing_method(writer, cp, *class_index, *method_index),
        Attribute::Synthetic { .. } => writer.println("Synthetic: true"),
        Attribute::Signature {
            signature_index, ..
        } => {
            writer.print_fmt(format_args!("Signature: #{signature_index}"))?;
            writer.tab();
            writer.println_fmt(format_args!(
                "// {}",
                resolve_utf8_or_fallback(cp, *signature_index)
            ))
        }
        Attribute::SourceFile {
            source_file_index, ..
        } => {
            let name = resolve_utf8_or_fallback(cp, *source_file_index);
            writer.println_fmt(format_args!("SourceFile: \"{name}\""))
        }
        Attribute::SourceDebugExtension {
            debug_extension, ..
        } => write_source_debug_extension(writer, debug_extension),
        Attribute::Deprecated { .. } => writer.println("Deprecated: true"),
        Attribute::RuntimeVisibleAnnotations { annotations, .. } => {
            annotation_writer::write_annotations(
                writer,
                cp,
                "RuntimeVisibleAnnotations",
                annotations,
            )
        }
        Attribute::RuntimeInvisibleAnnotations { annotations, .. } => {
            annotation_writer::write_annotations(
                writer,
                cp,
                "RuntimeInvisibleAnnotations",
                annotations,
            )
        }
        Attribute::RuntimeVisibleParameterAnnotations {
            parameter_annotations,
            ..
        } => annotation_writer::write_parameter_annotations(
            writer,
            cp,
            "RuntimeVisibleParameterAnnotations",
            parameter_annotations,
        ),
        Attribute::RuntimeInvisibleParameterAnnotations {
            parameter_annotations,
            ..
        } => annotation_writer::write_parameter_annotations(
            writer,
            cp,
            "RuntimeInvisibleParameterAnnotations",
            parameter_annotations,
        ),
        Attribute::RuntimeVisibleTypeAnnotations {
            type_annotations, ..
        } => annotation_writer::write_type_annotations(
            writer,
            cp,
            "RuntimeVisibleTypeAnnotations",
            type_annotations,
        ),
        Attribute::RuntimeInvisibleTypeAnnotations {
            type_annotations, ..
        } => annotation_writer::write_type_annotations(
            writer,
            cp,
            "RuntimeInvisibleTypeAnnotations",
            type_annotations,
        ),
        Attribute::AnnotationDefault { element, .. } => {
            annotation_writer::write_annotation_default(writer, cp, element)
        }
        Attribute::BootstrapMethods { methods, .. } => write_bootstrap_methods(writer, cp, methods),
        Attribute::MethodParameters { parameters, .. } => {
            write_method_parameters(writer, cp, parameters)
        }
        Attribute::Module { module, .. } => write_module_attribute(writer, cp, module),
        Attribute::ModulePackages {
            package_indexes, ..
        } => write_module_packages(writer, cp, package_indexes),
        Attribute::ModuleMainClass {
            main_class_index, ..
        } => write_module_main_class(writer, cp, *main_class_index),
        Attribute::NestHost {
            host_class_index, ..
        } => {
            let host = string_value(cp, *host_class_index);
            writer.println_fmt(format_args!("NestHost: class {host}"))
        }
        Attribute::NestMembers { class_indexes, .. } => {
            writer.println("NestMembers:")?;
            writer.indent(1);
            for index in class_indexes {
                writer.println(&string_value(cp, *index))?;
            }
            writer.indent(-1);
            Ok(())
        }
        Attribute::Record { records, .. } => write_record_attribute(writer, cp, records),
        Attribute::PermittedSubclasses { class_indexes, .. } => {
            writer.println("PermittedSubclasses:")?;
            writer.indent(1);
            for index in class_indexes {
                writer.println(&string_value(cp, *index))?;
            }
            writer.indent(-1);
            Ok(())
        }
        Attribute::Unknown { name_index, info } => {
            write_unknown_attribute(writer, cp, *name_index, info)
        }
        Attribute::Code { .. }
        | Attribute::StackMapTable { .. }
        | Attribute::LineNumberTable { .. }
        | Attribute::LocalVariableTable { .. }
        | Attribute::LocalVariableTypeTable { .. } => Ok(()),
    }
}

fn write_exceptions<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    exception_indexes: &[u16],
) -> fmt::Result {
    writer.println("Exceptions:")?;
    writer.indent(1);
    writer.print("throws ")?;
    for (index, cp_index) in exception_indexes.iter().enumerate() {
        if index > 0 {
            writer.print(", ")?;
        }
        let name = resolve_class_internal(cp, *cp_index)
            .map_or_else(|| format!("#{cp_index}"), |n| internal_to_java_name(&n));
        writer.print(&name)?;
    }
    writer.newline()?;
    writer.indent(-1);
    Ok(())
}

fn write_inner_classes<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    classes: &[InnerClass],
) -> fmt::Result {
    writer.println("InnerClasses:")?;
    writer.indent(1);
    for inner in classes {
        let flags = inner.access_flags;
        let is_interface = flags.contains(NestedClassAccessFlags::INTERFACE);
        let mut modifiers = Vec::new();
        if flags.contains(NestedClassAccessFlags::PUBLIC) {
            modifiers.push("public");
        }
        if flags.contains(NestedClassAccessFlags::PRIVATE) {
            modifiers.push("private");
        }
        if flags.contains(NestedClassAccessFlags::PROTECTED) {
            modifiers.push("protected");
        }
        if flags.contains(NestedClassAccessFlags::STATIC) {
            modifiers.push("static");
        }
        if flags.contains(NestedClassAccessFlags::FINAL) {
            modifiers.push("final");
        }
        if flags.contains(NestedClassAccessFlags::ABSTRACT) && !is_interface {
            modifiers.push("abstract");
        }
        for modifier in modifiers {
            writer.print_fmt(format_args!("{modifier} "))?;
        }
        if inner.name_index != 0 {
            writer.print_fmt(format_args!("#{}= ", inner.name_index))?;
        }
        writer.print_fmt(format_args!("#{}", inner.class_info_index))?;
        if inner.outer_class_info_index != 0 {
            writer.print_fmt(format_args!(" of #{}", inner.outer_class_info_index))?;
        }
        writer.print(";")?;
        writer.tab();
        writer.print("// ")?;
        if inner.name_index != 0 {
            let simple_name = resolve_utf8_or_fallback(cp, inner.name_index);
            writer.print_fmt(format_args!("{}=", check_name(&simple_name)))?;
        }
        let inner_class = string_value(cp, inner.class_info_index);
        writer.print_fmt(format_args!("class {inner_class}"))?;
        if inner.outer_class_info_index != 0 {
            let outer_class = string_value(cp, inner.outer_class_info_index);
            writer.print_fmt(format_args!(" of class {outer_class}"))?;
        }
        writer.newline()?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_enclosing_method<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    class_index: u16,
    method_index: u16,
) -> fmt::Result {
    writer.print_fmt(format_args!(
        "EnclosingMethod: #{class_index}.#{method_index}"
    ))?;
    writer.tab();
    let class_name = resolve_class_internal(cp, class_index)
        .map_or_else(|| format!("#{class_index}"), |n| internal_to_java_name(&n));
    if method_index == 0 {
        writer.println_fmt(format_args!("// {class_name}"))
    } else {
        let method_name = cp
            .try_get_name_and_type(method_index)
            .ok()
            .and_then(|(name_idx, _)| cp.try_get_utf8(*name_idx).ok())
            .map_or_else(
                || format!("#{method_index}"),
                |s| s.to_str_lossy().into_owned(),
            );
        writer.println_fmt(format_args!("// {class_name}.{method_name}"))
    }
}

fn write_source_debug_extension<W: Write>(
    writer: &mut IndentWriter<W>,
    debug_extension: &str,
) -> fmt::Result {
    writer.println("SourceDebugExtension:")?;
    writer.indent(1);
    for line in debug_extension.lines() {
        writer.println(line)?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_bootstrap_methods<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    methods: &[BootstrapMethod],
) -> fmt::Result {
    writer.println("BootstrapMethods:")?;
    writer.indent(1);
    for (index, bsm) in methods.iter().enumerate() {
        let target = string_value(cp, bsm.bootstrap_method_ref);
        writer.println_fmt(format_args!(
            "{index}: #{} {target}",
            bsm.bootstrap_method_ref
        ))?;
        writer.indent(1);
        writer.println("Method arguments:")?;
        writer.indent(1);
        for arg in &bsm.arguments {
            let value = string_value(cp, *arg);
            writer.println_fmt(format_args!("#{arg} {value}"))?;
        }
        writer.indent(-2);
    }
    writer.indent(-1);
    Ok(())
}

fn write_method_parameters<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    parameters: &[MethodParameter],
) -> fmt::Result {
    writer.println("MethodParameters:")?;
    writer.indent(1);
    writer.println("Name                           Flags")?;
    for param in parameters {
        let name = if param.name_index == 0 {
            "<no name>".to_string()
        } else {
            resolve_utf8_or_fallback(cp, param.name_index)
        };
        let mut flags = Vec::new();
        if param
            .access_flags
            .contains(MethodParameterAccessFlags::FINAL)
        {
            flags.push("final");
        }
        if param
            .access_flags
            .contains(MethodParameterAccessFlags::MANDATED)
        {
            flags.push("mandated");
        }
        if param
            .access_flags
            .contains(MethodParameterAccessFlags::SYNTHETIC)
        {
            flags.push("synthetic");
        }
        if flags.is_empty() {
            writer.println(&name)?;
        } else {
            writer.println_fmt(format_args!("{name:<31}{}", flags.join(" ")))?;
        }
    }
    writer.indent(-1);
    Ok(())
}

fn write_record_attribute<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    records: &[Record],
) -> fmt::Result {
    writer.println("Record:")?;
    writer.indent(1);
    for component in records {
        let name = resolve_utf8_or_fallback(cp, component.name_index);
        let descriptor = resolve_utf8_or_fallback(cp, component.descriptor_index);
        let sig_attr = component.attributes.iter().find_map(|attr| {
            if let Attribute::Signature {
                signature_index, ..
            } = attr
            {
                Some(resolve_utf8_or_fallback(cp, *signature_index))
            } else {
                None
            }
        });
        let type_str = sig_attr
            .as_deref()
            .and_then(parse_field_type)
            .or_else(|| parse_field_type(&descriptor))
            .map_or_else(|| descriptor.clone(), |ty| ty.format());
        writer.println_fmt(format_args!("{type_str} {name};"))?;
        writer.indent(1);
        writer.println_fmt(format_args!("descriptor: {descriptor}"))?;
        for attr in &component.attributes {
            write_attribute(writer, cp, attr)?;
        }
        writer.indent(-1);
        writer.newline()?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_module_attribute<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    module: &ModuleAttribute,
) -> fmt::Result {
    writer.println("Module:")?;
    writer.indent(1);
    write_module_entry_with_flags(
        writer,
        cp,
        module.module_name_index,
        module.flags.bits(),
        &format_module_flags(module.flags),
    )?;
    write_optional_utf8_index(writer, cp, module.version_index)?;

    // requires
    writer.print_fmt(format_args!("{}", module.requires.len()))?;
    writer.tab();
    writer.println("// requires")?;
    writer.indent(1);
    for req in &module.requires {
        write_module_entry_with_flags(
            writer,
            cp,
            req.index,
            req.flags.bits(),
            &format_requires_flags(req.flags),
        )?;
        write_optional_utf8_index(writer, cp, req.version_index)?;
    }
    writer.indent(-1);

    // exports
    writer.print_fmt(format_args!("{}", module.exports.len()))?;
    writer.tab();
    writer.println("// exports")?;
    writer.indent(1);
    for exp in &module.exports {
        write_package_entry_with_targets(
            writer,
            cp,
            exp.index,
            exp.flags.bits(),
            &format_exports_flags(exp.flags),
            &exp.to_index,
        )?;
    }
    writer.indent(-1);

    // opens
    writer.print_fmt(format_args!("{}", module.opens.len()))?;
    writer.tab();
    writer.println("// opens")?;
    writer.indent(1);
    for open in &module.opens {
        write_package_entry_with_targets(
            writer,
            cp,
            open.index,
            open.flags.bits(),
            &format_opens_flags(open.flags),
            &open.to_index,
        )?;
    }
    writer.indent(-1);

    // uses
    writer.print_fmt(format_args!("{}", module.uses.len()))?;
    writer.tab();
    writer.println("// uses")?;
    writer.indent(1);
    for use_idx in &module.uses {
        writer.print_fmt(format_args!("#{use_idx}"))?;
        writer.tab();
        writer.println_fmt(format_args!("// {}", string_value(cp, *use_idx)))?;
    }
    writer.indent(-1);

    // provides
    writer.print_fmt(format_args!("{}", module.provides.len()))?;
    writer.tab();
    writer.println("// provides")?;
    writer.indent(1);
    for prov in &module.provides {
        writer.print_fmt(format_args!("#{}", prov.index))?;
        writer.tab();
        writer.println_fmt(format_args!(
            "// {} with ... {}",
            string_value(cp, prov.index),
            prov.with_index.len()
        ))?;
        writer.indent(1);
        for with_idx in &prov.with_index {
            writer.print_fmt(format_args!("#{with_idx}"))?;
            writer.tab();
            writer.println_fmt(format_args!("// ... with {}", string_value(cp, *with_idx)))?;
        }
        writer.indent(-1);
    }
    writer.indent(-1);

    writer.indent(-1);
    Ok(())
}

fn write_module_entry_with_flags<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    index: u16,
    raw_flags: u16,
    flag_names: &[&str],
) -> fmt::Result {
    writer.print_fmt(format_args!("#{index},{raw_flags:x}"))?;
    writer.tab();
    let name =
        resolve_module_name(cp, index).map_or_else(|| string_value(cp, index), |n| check_name(&n));
    if flag_names.is_empty() {
        writer.println_fmt(format_args!("// {name}"))
    } else {
        writer.println_fmt(format_args!("// {name} {}", flag_names.join(" ")))
    }
}

fn write_package_entry_with_targets<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    index: u16,
    raw_flags: u16,
    flag_names: &[&str],
    to_indices: &[u16],
) -> fmt::Result {
    writer.print_fmt(format_args!("#{index},{raw_flags:x}"))?;
    writer.tab();
    let pkg =
        resolve_package_name(cp, index).map_or_else(|| string_value(cp, index), |n| check_name(&n));
    writer.print_fmt(format_args!("// {pkg}"))?;
    if !flag_names.is_empty() {
        writer.print_fmt(format_args!(" {}", flag_names.join(" ")))?;
    }
    if !to_indices.is_empty() {
        writer.print_fmt(format_args!(" to ... {}", to_indices.len()))?;
    }
    writer.newline()?;
    if !to_indices.is_empty() {
        writer.indent(1);
        for target in to_indices {
            writer.print_fmt(format_args!("#{target}"))?;
            writer.tab();
            let target_name = resolve_module_name(cp, *target)
                .map_or_else(|| string_value(cp, *target), |n| check_name(&n));
            writer.println_fmt(format_args!("// ... to {target_name}"))?;
        }
        writer.indent(-1);
    }
    Ok(())
}

fn write_optional_utf8_index<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    index: u16,
) -> fmt::Result {
    if index == 0 {
        writer.println("#0")
    } else {
        writer.print_fmt(format_args!("#{index}"))?;
        writer.tab();
        writer.println_fmt(format_args!("// {}", resolve_utf8_or_fallback(cp, index)))
    }
}

fn format_module_flags(flags: ModuleAccessFlags) -> Vec<&'static str> {
    let mut out = Vec::new();
    if flags.contains(ModuleAccessFlags::OPEN) {
        out.push("ACC_OPEN");
    }
    if flags.contains(ModuleAccessFlags::SYNTHETIC) {
        out.push("ACC_SYNTHETIC");
    }
    if flags.contains(ModuleAccessFlags::MANDATED) {
        out.push("ACC_MANDATED");
    }
    out
}

fn format_requires_flags(flags: RequiresFlags) -> Vec<&'static str> {
    let mut out = Vec::new();
    if flags.contains(RequiresFlags::TRANSITIVE) {
        out.push("ACC_TRANSITIVE");
    }
    if flags.contains(RequiresFlags::STATIC_PHASE) {
        out.push("ACC_STATIC_PHASE");
    }
    if flags.contains(RequiresFlags::SYNTHETIC) {
        out.push("ACC_SYNTHETIC");
    }
    if flags.contains(RequiresFlags::MANDATED) {
        out.push("ACC_MANDATED");
    }
    out
}

fn format_exports_flags(flags: ExportsFlags) -> Vec<&'static str> {
    let mut out = Vec::new();
    if flags.contains(ExportsFlags::SYNTHETIC) {
        out.push("ACC_SYNTHETIC");
    }
    if flags.contains(ExportsFlags::MANDATED) {
        out.push("ACC_MANDATED");
    }
    out
}

fn format_opens_flags(flags: OpensFlags) -> Vec<&'static str> {
    let mut out = Vec::new();
    if flags.contains(OpensFlags::SYNTHETIC) {
        out.push("ACC_SYNTHETIC");
    }
    if flags.contains(OpensFlags::MANDATED) {
        out.push("ACC_MANDATED");
    }
    out
}

fn write_module_packages<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    package_indexes: &[u16],
) -> fmt::Result {
    writer.println("ModulePackages:")?;
    writer.indent(1);
    for pkg_index in package_indexes {
        writer.print_fmt(format_args!("#{pkg_index}"))?;
        writer.tab();
        let pkg = resolve_package_name(cp, *pkg_index).map_or_else(
            || string_value(cp, *pkg_index),
            |n| internal_to_java_name(&n),
        );
        writer.println_fmt(format_args!("// {pkg}"))?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_module_main_class<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    main_class_index: u16,
) -> fmt::Result {
    writer.print_fmt(format_args!("ModuleMainClass: #{main_class_index}"))?;
    writer.tab();
    let main_class = resolve_class_internal(cp, main_class_index).map_or_else(
        || format!("#{main_class_index}"),
        |n| internal_to_java_name(&n),
    );
    writer.println_fmt(format_args!("// {main_class}"))
}

fn write_unknown_attribute<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    name_index: u16,
    info: &[u8],
) -> fmt::Result {
    let name = resolve_utf8_or_fallback(cp, name_index);
    match name.as_str() {
        "ModuleTarget" if info.len() == 2 => {
            if let Some(target_idx) = read_u16_be(info, 0) {
                writer.println("ModuleTarget:")?;
                writer.indent(1);
                writer.print_fmt(format_args!("target_platform: #{target_idx}"))?;
                writer.tab();
                writer.println_fmt(format_args!(
                    "// {}",
                    resolve_utf8_or_fallback(cp, target_idx)
                ))?;
                writer.indent(-1);
                return Ok(());
            }
        }
        "ModuleResolution" if info.len() == 2 => {
            if let Some(flags) = read_u16_be(info, 0) {
                writer.println("ModuleResolution:")?;
                writer.indent(1);
                writer.print_fmt(format_args!("{flags}"))?;
                let mut names = Vec::new();
                if flags & 0x0001 != 0 {
                    names.push("DO_NOT_RESOLVE_BY_DEFAULT");
                }
                if flags & 0x0002 != 0 {
                    names.push("WARN_DEPRECATED");
                }
                if flags & 0x0004 != 0 {
                    names.push("WARN_DEPRECATED_FOR_REMOVAL");
                }
                if flags & 0x0008 != 0 {
                    names.push("WARN_INCUBATING");
                }
                if !names.is_empty() {
                    writer.tab();
                    writer.print_fmt(format_args!("//  {}", names.join(" ")))?;
                }
                writer.newline()?;
                writer.indent(-1);
                return Ok(());
            }
        }
        "ModuleHashes" if try_write_module_hashes(writer, cp, info)? => {
            return Ok(());
        }
        _ => {}
    }

    writer.indent(1);
    writer.println_fmt(format_args!(
        "{name}: length = 0x{:x} (unknown attribute)",
        info.len()
    ))?;
    for chunk in info.chunks(16) {
        writer.print(" ")?;
        for (idx, byte) in chunk.iter().enumerate() {
            if idx > 0 {
                writer.print(" ")?;
            }
            writer.print_fmt(format_args!("{byte:02X}"))?;
        }
        writer.newline()?;
    }
    writer.indent(-1);
    Ok(())
}

fn try_write_module_hashes<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    info: &[u8],
) -> Result<bool, fmt::Error> {
    let Some(algo_idx) = read_u16_be(info, 0) else {
        return Ok(false);
    };
    let Some(count) = read_u16_be(info, 2) else {
        return Ok(false);
    };
    let mut pos = 4usize;
    let mut entries = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let Some(mod_idx) = read_u16_be(info, pos) else {
            return Ok(false);
        };
        let Some(hash_len) = read_u16_be(info, pos + 2) else {
            return Ok(false);
        };
        pos += 4;
        let end = pos.saturating_add(usize::from(hash_len));
        let Some(hash_bytes) = info.get(pos..end) else {
            return Ok(false);
        };
        pos = end;
        entries.push((mod_idx, hash_bytes));
    }
    if pos != info.len() {
        return Ok(false);
    }

    writer.println("ModuleHashes:")?;
    writer.indent(1);
    writer.print_fmt(format_args!("algorithm: #{algo_idx}"))?;
    writer.tab();
    writer.println_fmt(format_args!(
        "// {}",
        resolve_utf8_or_fallback(cp, algo_idx)
    ))?;
    writer.print_fmt(format_args!("{count}"))?;
    writer.tab();
    writer.println("// hashes")?;
    for (mod_idx, hash_bytes) in entries {
        writer.print_fmt(format_args!("#{mod_idx}"))?;
        writer.tab();
        writer.println_fmt(format_args!("// {}", resolve_utf8_or_fallback(cp, mod_idx)))?;
        writer.println_fmt(format_args!("hash_length: {}", hash_bytes.len()))?;
        writer.print("hash: [")?;
        for byte in hash_bytes {
            writer.print_fmt(format_args!("{byte:02x}"))?;
        }
        writer.println("]")?;
    }
    writer.indent(-1);
    Ok(true)
}

fn read_u16_be(data: &[u8], offset: usize) -> Option<u16> {
    let hi = *data.get(offset)?;
    let lo = *data.get(offset + 1)?;
    Some(u16::from_be_bytes([hi, lo]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{Exports, Opens, Provides, Requires};

    #[test]
    fn covers_attribute_writer_fallbacks_records_modules_and_unknowns() {
        let mut cp = ConstantPool::default();
        let comp_name = cp.add_utf8("items").unwrap();
        let comp_desc = cp.add_utf8("Ljava/util/List;").unwrap();
        let comp_sig = cp.add_utf8("Ljava/util/List<Ljava/lang/String;>;").unwrap();
        let bad_desc = cp.add_utf8("???").unwrap();
        let mod_target_name = cp.add_utf8("ModuleTarget").unwrap();
        let mod_res_name = cp.add_utf8("ModuleResolution").unwrap();
        let mod_hashes_name = cp.add_utf8("ModuleHashes").unwrap();
        let platform = cp.add_utf8("linux-amd64").unwrap();

        let mut out = String::new();
        let mut writer = IndentWriter::new(&mut out);

        // Code-level attributes are no-ops in write_attribute
        write_attribute(
            &mut writer,
            &cp,
            &Attribute::Code {
                name_index: 1,
                max_stack: 0,
                max_locals: 0,
                code: Vec::new(),
                exception_table: Vec::new(),
                attributes: Vec::new(),
            },
        )
        .unwrap();

        // Exceptions & EnclosingMethod fallbacks on invalid CP indices
        write_exceptions(&mut writer, &cp, &[99]).unwrap();
        write_enclosing_method(&mut writer, &cp, 99, 98).unwrap();

        // Record with generic Signature + extra attribute + invalid descriptor fallback
        write_record_attribute(
            &mut writer,
            &cp,
            &[
                Record {
                    name_index: comp_name,
                    descriptor_index: comp_desc,
                    attributes: vec![
                        Attribute::Signature {
                            name_index: 1,
                            signature_index: comp_sig,
                        },
                        Attribute::Deprecated { name_index: 1 },
                    ],
                },
                Record {
                    name_index: comp_name,
                    descriptor_index: bad_desc,
                    attributes: Vec::new(),
                },
            ],
        )
        .unwrap();

        // Module attribute with dangling indices + empty flags
        let module = ModuleAttribute {
            module_name_index: 99,
            flags: ModuleAccessFlags::empty(),
            version_index: 0,
            requires: vec![Requires {
                index: 99,
                flags: RequiresFlags::empty(),
                version_index: 0,
            }],
            exports: vec![Exports {
                index: 99,
                flags: ExportsFlags::empty(),
                to_index: vec![98],
            }],
            opens: vec![Opens {
                index: 99,
                flags: OpensFlags::empty(),
                to_index: vec![98],
            }],
            uses: vec![99],
            provides: vec![Provides {
                index: 99,
                with_index: vec![98],
            }],
        };
        write_module_attribute(&mut writer, &cp, &module).unwrap();
        write_module_packages(&mut writer, &cp, &[99]).unwrap();
        write_module_main_class(&mut writer, &cp, 99).unwrap();

        // Unknown attributes: ModuleTarget (valid + wrong len), ModuleResolution (0 + all flags + wrong len), ModuleHashes (bad len)
        write_unknown_attribute(&mut writer, &cp, mod_target_name, &platform.to_be_bytes())
            .unwrap();
        write_unknown_attribute(&mut writer, &cp, mod_target_name, &[1]).unwrap();
        write_unknown_attribute(&mut writer, &cp, mod_res_name, &0u16.to_be_bytes()).unwrap();
        write_unknown_attribute(&mut writer, &cp, mod_res_name, &0x000Fu16.to_be_bytes()).unwrap();
        write_unknown_attribute(&mut writer, &cp, mod_res_name, &[1]).unwrap();
        write_unknown_attribute(&mut writer, &cp, mod_hashes_name, &[1]).unwrap();

        assert!(out.contains("java.util.List<java.lang.String> items;"));
        assert!(out.contains("??? items;"));
        assert!(out.contains("DO_NOT_RESOLVE_BY_DEFAULT"));
    }
}
