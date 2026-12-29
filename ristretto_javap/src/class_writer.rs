//! Top-level class, interface, enum, record, and module disassembly writer matching `OpenJDK`
//! `javap`.

use crate::attribute_writer;
use crate::code_writer;
use crate::constant_writer::{
    format_java_char_literal, format_java_double, format_java_float, format_java_string_literal,
    resolve_class_internal, resolve_module_name, resolve_package_name, resolve_utf8_or_fallback,
    write_constant_pool,
};
use crate::options::{ClassMetadata, Options, Visibility};
use crate::signature::{
    format_parameter_list, format_type_parameters, internal_to_java_name, parse_class_signature,
    parse_field_type, parse_method_signature,
};
use crate::writer::IndentWriter;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use ristretto_classfile::attributes::{
    Attribute, ModuleAccessFlags, ModuleAttribute, RequiresFlags,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Constant, ConstantPool, Field, FieldAccessFlags, Method,
    MethodAccessFlags,
};
use std::fmt::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

/// Format a parsed [`ClassFile`] into `out` according to `options` and optional `metadata`.
pub(crate) fn write_class_file<W: Write>(
    out: W,
    class_file: &ClassFile<'_>,
    metadata: Option<&ClassMetadata>,
    options: &Options,
) -> fmt::Result {
    let mut writer = IndentWriter::new(out);
    let cp = &class_file.constant_pool;

    let show_sysinfo = options.effective_sysinfo();
    let has_classfile_header = show_sysinfo && metadata.is_some_and(|meta| meta.source.is_some());
    if show_sysinfo {
        write_sysinfo(&mut writer, metadata, has_classfile_header)?;
    }

    // Compiled from "<SourceFile>"
    if let Some(source_file) = find_source_file(&class_file.attributes, cp) {
        if has_classfile_header {
            writer.indent(1);
            writer.println_fmt(format_args!("Compiled from \"{source_file}\""))?;
            writer.indent(-1);
        } else {
            writer.println_fmt(format_args!("Compiled from \"{source_file}\""))?;
        }
    }

    let is_module = class_file.access_flags.contains(ClassAccessFlags::MODULE);
    if is_module {
        write_module_header(&mut writer, class_file, options)?;
    } else {
        write_class_header(&mut writer, class_file, options)?;
    }

    if options.verbose {
        writer.newline()?;
        write_verbose_class_metadata(&mut writer, class_file)?;
        write_constant_pool(&mut writer, cp)?;
        writer.println("{")?;
    } else {
        writer.println(" {")?;
    }

    if is_module {
        if !options.verbose
            && let Some(module) = find_module_attribute(&class_file.attributes)
        {
            write_module_directives(&mut writer, cp, module)?;
        }
    } else {
        writer.indent(1);
        write_fields(&mut writer, class_file, options)?;
        write_methods(&mut writer, class_file, options)?;
        writer.indent(-1);
    }

    writer.println("}")?;

    if options.verbose {
        for attribute in &class_file.attributes {
            attribute_writer::write_attribute(&mut writer, cp, attribute)?;
        }
    }

    Ok(())
}

fn write_sysinfo<W: Write>(
    writer: &mut IndentWriter<W>,
    metadata: Option<&ClassMetadata>,
    indent_details: bool,
) -> fmt::Result {
    let Some(meta) = metadata else {
        return Ok(());
    };
    if let Some(source) = &meta.source {
        writer.println_fmt(format_args!("Classfile {source}"))?;
    }
    if indent_details {
        writer.indent(1);
    }
    match (meta.last_modified, meta.size) {
        (Some(modified), Some(size)) => {
            if let Some(date) = format_last_modified(modified) {
                writer.println_fmt(format_args!("Last modified {date}; size {size} bytes"))?;
            } else {
                writer.println_fmt(format_args!("size {size} bytes"))?;
            }
        }
        (Some(modified), None) => {
            if let Some(date) = format_last_modified(modified) {
                writer.println_fmt(format_args!("Last modified {date}"))?;
            }
        }
        (None, Some(size)) => {
            writer.println_fmt(format_args!("size {size} bytes"))?;
        }
        (None, None) => {}
    }
    if let Some(sha256) = &meta.sha256 {
        writer.println_fmt(format_args!("SHA-256 checksum {sha256}"))?;
    }
    if indent_details {
        writer.indent(-1);
    }
    Ok(())
}

fn format_last_modified(time: SystemTime) -> Option<String> {
    let timestamp = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => {
            let secs = i64::try_from(duration.as_secs()).ok()?;
            let nanos = i32::try_from(duration.subsec_nanos()).ok()?;
            Timestamp::new(secs, nanos).ok()?
        }
        Err(err) => {
            let duration = err.duration();
            let secs = -i64::try_from(duration.as_secs()).ok()?;
            let nanos = -i32::try_from(duration.subsec_nanos()).ok()?;
            Timestamp::new(secs, nanos).ok()?
        }
    };
    let zoned = timestamp.to_zoned_datetime(TimeZone::system());
    let month = match zoned.month() {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => return None,
    };
    Some(format!("{month} {}, {}", zoned.day(), zoned.year()))
}

fn find_source_file(attributes: &[Attribute], cp: &ConstantPool<'_>) -> Option<String> {
    attributes.iter().find_map(|attr| {
        if let Attribute::SourceFile {
            source_file_index, ..
        } = attr
        {
            cp.try_get_utf8(*source_file_index)
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
        } else {
            None
        }
    })
}

fn find_signature(attributes: &[Attribute], cp: &ConstantPool<'_>) -> Option<String> {
    attributes.iter().find_map(|attr| {
        if let Attribute::Signature {
            signature_index, ..
        } = attr
        {
            cp.try_get_utf8(*signature_index)
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
        } else {
            None
        }
    })
}

fn find_module_attribute(attributes: &[Attribute]) -> Option<&ModuleAttribute> {
    attributes.iter().find_map(|attr| {
        if let Attribute::Module { module, .. } = attr {
            Some(module.as_ref())
        } else {
            None
        }
    })
}

fn write_module_header<W: Write>(
    writer: &mut IndentWriter<W>,
    class_file: &ClassFile<'_>,
    _options: &Options,
) -> fmt::Result {
    let cp = &class_file.constant_pool;
    if let Some(module) = find_module_attribute(&class_file.attributes) {
        if module.flags.contains(ModuleAccessFlags::OPEN) {
            writer.print("open ")?;
        }
        writer.print("module ")?;
        let name = resolve_module_name(cp, module.module_name_index)
            .unwrap_or_else(|| format!("#{}", module.module_name_index));
        writer.print(&name)?;
        if module.version_index != 0 {
            let version = resolve_utf8_or_fallback(cp, module.version_index);
            writer.print_fmt(format_args!("@{version}"))?;
        }
    } else {
        let class_name = resolve_class_internal(cp, class_file.this_class).map_or_else(
            || format!("#{}", class_file.this_class),
            |n| internal_to_java_name(&n),
        );
        writer.print_fmt(format_args!("module {class_name}"))?;
    }
    Ok(())
}

fn write_module_directives<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    module: &ModuleAttribute,
) -> fmt::Result {
    writer.indent(1);
    for req in &module.requires {
        writer.print("requires ")?;
        if req.flags.contains(RequiresFlags::STATIC_PHASE) {
            writer.print("static ")?;
        }
        if req.flags.contains(RequiresFlags::TRANSITIVE) {
            writer.print("transitive ")?;
        }
        let name = resolve_module_name(cp, req.index).unwrap_or_else(|| format!("#{}", req.index));
        writer.println_fmt(format_args!("{name};"))?;
    }
    for exp in &module.exports {
        writer.print("exports ")?;
        let pkg = resolve_package_name(cp, exp.index)
            .map_or_else(|| format!("#{}", exp.index), |n| internal_to_java_name(&n));
        writer.print(&pkg)?;
        write_directive_targets(writer, cp, "to", &exp.to_index, false)?;
    }
    for open in &module.opens {
        writer.print("opens ")?;
        let pkg = resolve_package_name(cp, open.index)
            .map_or_else(|| format!("#{}", open.index), |n| internal_to_java_name(&n));
        writer.print(&pkg)?;
        write_directive_targets(writer, cp, "to", &open.to_index, false)?;
    }
    for use_idx in &module.uses {
        let name = resolve_class_internal(cp, *use_idx)
            .map_or_else(|| format!("#{use_idx}"), |n| internal_to_java_name(&n));
        writer.println_fmt(format_args!("uses {name};"))?;
    }
    for prov in &module.provides {
        // OpenJDK ClassWriter writes `provides  <service> with` (two spaces after `provides`).
        let service = resolve_class_internal(cp, prov.index)
            .map_or_else(|| format!("#{}", prov.index), |n| internal_to_java_name(&n));
        writer.print_fmt(format_args!("provides  {service}"))?;
        write_directive_targets(writer, cp, "with", &prov.with_index, true)?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_directive_targets<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    keyword: &str,
    targets: &[u16],
    is_class_target: bool,
) -> fmt::Result {
    if targets.is_empty() {
        return writer.println(";");
    }
    writer.println_fmt(format_args!(" {keyword}"))?;
    writer.indent(1);
    for (index, target_idx) in targets.iter().enumerate() {
        let name = if is_class_target {
            resolve_class_internal(cp, *target_idx)
                .map_or_else(|| format!("#{target_idx}"), |n| internal_to_java_name(&n))
        } else {
            resolve_module_name(cp, *target_idx).unwrap_or_else(|| format!("#{target_idx}"))
        };
        let suffix = if index + 1 == targets.len() { ";" } else { "," };
        writer.println_fmt(format_args!("{name}{suffix}"))?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_class_header<W: Write>(
    writer: &mut IndentWriter<W>,
    class_file: &ClassFile<'_>,
    options: &Options,
) -> fmt::Result {
    let cp = &class_file.constant_pool;
    let flags = class_file.access_flags;
    let is_interface = flags.contains(ClassAccessFlags::INTERFACE);

    if flags.contains(ClassAccessFlags::PUBLIC) {
        writer.print("public ")?;
    }
    if flags.contains(ClassAccessFlags::FINAL) {
        writer.print("final ")?;
    }
    if flags.contains(ClassAccessFlags::ABSTRACT) && !is_interface {
        writer.print("abstract ")?;
    }
    if is_interface {
        writer.print("interface ")?;
    } else {
        writer.print("class ")?;
    }

    let class_name = resolve_class_internal(cp, class_file.this_class).map_or_else(
        || format!("#{}", class_file.this_class),
        |n| internal_to_java_name(&n),
    );
    writer.print(&class_name)?;

    if let Some(sig_str) = find_signature(&class_file.attributes, cp)
        && let Some(sig) = parse_class_signature(&sig_str)
    {
        writer.print(&format_type_parameters(
            &sig.type_parameters,
            options.verbose,
        ))?;
        if !is_interface && (options.verbose || !sig.superclass.is_java_lang_object()) {
            writer.print_fmt(format_args!(" extends {}", sig.superclass.format()))?;
        }
        if !sig.superinterfaces.is_empty() {
            let keyword = if is_interface {
                " extends "
            } else {
                " implements "
            };
            writer.print(keyword)?;
            for (index, iface) in sig.superinterfaces.iter().enumerate() {
                if index > 0 {
                    writer.print(", ")?;
                }
                writer.print(&iface.format())?;
            }
        }
        return Ok(());
    }

    if !is_interface
        && class_file.super_class != 0
        && let Some(super_name) = resolve_class_internal(cp, class_file.super_class)
        && super_name != "java/lang/Object"
    {
        writer.print_fmt(format_args!(
            " extends {}",
            internal_to_java_name(&super_name)
        ))?;
    }
    if !class_file.interfaces.is_empty() {
        let keyword = if is_interface {
            " extends "
        } else {
            " implements "
        };
        writer.print(keyword)?;
        for (index, iface_idx) in class_file.interfaces.iter().enumerate() {
            if index > 0 {
                // OpenJDK javap separates raw (non-Signature) interfaces with `,` (no space).
                writer.print(",")?;
            }
            let iface_name = resolve_class_internal(cp, *iface_idx)
                .map_or_else(|| format!("#{iface_idx}"), |n| internal_to_java_name(&n));
            writer.print(&iface_name)?;
        }
    }
    Ok(())
}

fn write_verbose_class_metadata<W: Write>(
    writer: &mut IndentWriter<W>,
    class_file: &ClassFile<'_>,
) -> fmt::Result {
    let cp = &class_file.constant_pool;
    writer.indent(1);
    writer.println_fmt(format_args!(
        "minor version: {}",
        class_file.version.minor()
    ))?;
    writer.println_fmt(format_args!(
        "major version: {}",
        class_file.version.major()
    ))?;
    writer.println_fmt(format_args!(
        "flags: {}",
        format_class_flags(class_file.access_flags)
    ))?;

    writer.print_fmt(format_args!("this_class: #{}", class_file.this_class))?;
    if class_file.this_class != 0
        && let Some(name) = resolve_class_internal(cp, class_file.this_class)
    {
        writer.tab();
        writer.print_fmt(format_args!("// {name}"))?;
    }
    writer.newline()?;

    writer.print_fmt(format_args!("super_class: #{}", class_file.super_class))?;
    if class_file.super_class != 0
        && let Some(name) = resolve_class_internal(cp, class_file.super_class)
    {
        writer.tab();
        writer.print_fmt(format_args!("// {name}"))?;
    }
    writer.newline()?;

    writer.println_fmt(format_args!(
        "interfaces: {}, fields: {}, methods: {}, attributes: {}",
        class_file.interfaces.len(),
        class_file.fields.len(),
        class_file.methods.len(),
        class_file.attributes.len()
    ))?;
    writer.indent(-1);
    Ok(())
}

fn write_fields<W: Write>(
    writer: &mut IndentWriter<W>,
    class_file: &ClassFile<'_>,
    options: &Options,
) -> fmt::Result {
    for field in &class_file.fields {
        if !field_visible(field.access_flags, options.visibility) {
            continue;
        }
        write_field(writer, &class_file.constant_pool, field, options)?;
    }
    Ok(())
}

fn write_field<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    field: &Field,
    options: &Options,
) -> fmt::Result {
    let flags = field.access_flags;
    if flags.contains(FieldAccessFlags::PUBLIC) {
        writer.print("public ")?;
    }
    if flags.contains(FieldAccessFlags::PRIVATE) {
        writer.print("private ")?;
    }
    if flags.contains(FieldAccessFlags::PROTECTED) {
        writer.print("protected ")?;
    }
    if flags.contains(FieldAccessFlags::STATIC) {
        writer.print("static ")?;
    }
    if flags.contains(FieldAccessFlags::FINAL) {
        writer.print("final ")?;
    }
    if flags.contains(FieldAccessFlags::VOLATILE) {
        writer.print("volatile ")?;
    }
    if flags.contains(FieldAccessFlags::TRANSIENT) {
        writer.print("transient ")?;
    }

    let descriptor = resolve_utf8_or_fallback(cp, field.descriptor_index);
    let sig_str = find_signature(&field.attributes, cp);
    let field_type = sig_str
        .as_deref()
        .and_then(parse_field_type)
        .or_else(|| parse_field_type(&descriptor))
        .map_or_else(|| descriptor.clone(), |ty| ty.format());
    let name = resolve_utf8_or_fallback(cp, field.name_index);
    writer.print_fmt(format_args!("{field_type} {name}"))?;

    if options.show_constants
        && let Some(cv_index) = find_constant_value(&field.attributes)
        && let Some(formatted) = format_inline_constant(cp, &descriptor, cv_index)
    {
        writer.print_fmt(format_args!(" = {formatted}"))?;
    }
    writer.println(";")?;

    writer.indent(1);
    if options.effective_descriptors() {
        writer.println_fmt(format_args!("descriptor: {descriptor}"))?;
    }
    if options.verbose {
        writer.println_fmt(format_args!("flags: {}", format_field_flags(flags)))?;
        for attribute in &field.attributes {
            attribute_writer::write_attribute(writer, cp, attribute)?;
        }
    }
    writer.indent(-1);

    if options.verbose || options.show_disassembled || options.show_line_and_local_variable_tables {
        writer.newline()?;
    }

    Ok(())
}

fn find_constant_value(attributes: &[Attribute]) -> Option<u16> {
    attributes.iter().find_map(|attr| {
        if let Attribute::ConstantValue {
            constant_value_index,
            ..
        } = attr
        {
            Some(*constant_value_index)
        } else {
            None
        }
    })
}

fn format_inline_constant(cp: &ConstantPool<'_>, descriptor: &str, index: u16) -> Option<String> {
    match cp.get(index)? {
        Constant::Integer(value) => match descriptor {
            "Z" => Some(if *value != 0 {
                "true".to_string()
            } else {
                "false".to_string()
            }),
            "C" => {
                #[expect(
                    clippy::cast_sign_loss,
                    reason = "JVMS stores char constants as unsigned 16-bit code units in CONSTANT_Integer_info"
                )]
                let code_unit = (*value as u32) & 0xFFFF;
                Some(
                    char::from_u32(code_unit)
                        .map_or_else(|| format!("'\\u{code_unit:04x}'"), format_java_char_literal),
                )
            }
            "B" => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "JVMS stores byte constants in CONSTANT_Integer_info"
                )]
                let byte_val = *value as i8;
                Some(byte_val.to_string())
            }
            "S" => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "JVMS stores short constants in CONSTANT_Integer_info"
                )]
                let short_val = *value as i16;
                Some(short_val.to_string())
            }
            _ => Some(value.to_string()),
        },
        Constant::Long(value) => Some(format!("{value}l")),
        Constant::Float(value) => Some(format_java_float(*value)),
        Constant::Double(value) => Some(format_java_double(*value)),
        Constant::String(utf8_idx) => {
            let text = resolve_utf8_or_fallback(cp, *utf8_idx);
            Some(format_java_string_literal(&text))
        }
        _ => None,
    }
}

fn write_methods<W: Write>(
    writer: &mut IndentWriter<W>,
    class_file: &ClassFile<'_>,
    options: &Options,
) -> fmt::Result {
    let separate_methods = options.verbose
        || options.show_descriptors
        || options.show_disassembled
        || options.show_line_and_local_variable_tables;
    let mut emitted = 0usize;
    for method in &class_file.methods {
        if !method_visible(method.access_flags, options.visibility) {
            continue;
        }
        if emitted > 0 && separate_methods {
            writer.newline()?;
        }
        write_method(writer, class_file, method, options)?;
        emitted += 1;
    }
    Ok(())
}

fn write_method<W: Write>(
    writer: &mut IndentWriter<W>,
    class_file: &ClassFile<'_>,
    method: &Method,
    options: &Options,
) -> fmt::Result {
    let cp = &class_file.constant_pool;
    let flags = method.access_flags;
    let is_interface = class_file
        .access_flags
        .contains(ClassAccessFlags::INTERFACE);
    let name = resolve_utf8_or_fallback(cp, method.name_index);
    let descriptor = resolve_utf8_or_fallback(cp, method.descriptor_index);

    if name == "<clinit>" {
        writer.println("static {};")?;
    } else {
        write_method_declaration(
            writer,
            class_file,
            method,
            is_interface,
            &name,
            &descriptor,
            options,
        )?;
    }

    writer.indent(1);
    if options.effective_descriptors() {
        writer.println_fmt(format_args!("descriptor: {descriptor}"))?;
    }
    if options.verbose {
        writer.println_fmt(format_args!("flags: {}", format_method_flags(flags)))?;
    }

    if options.verbose {
        for attribute in &method.attributes {
            match attribute {
                Attribute::Code {
                    max_stack,
                    max_locals,
                    code,
                    exception_table,
                    attributes,
                    ..
                } => {
                    code_writer::write_code(
                        writer,
                        cp,
                        class_file.this_class,
                        flags,
                        &descriptor,
                        *max_stack,
                        *max_locals,
                        code,
                        exception_table,
                        attributes,
                        options,
                    )?;
                }
                other => attribute_writer::write_attribute(writer, cp, other)?,
            }
        }
    } else if options.effective_disassembled() {
        for attribute in &method.attributes {
            if let Attribute::Code {
                max_stack,
                max_locals,
                code,
                exception_table,
                attributes,
                ..
            } = attribute
            {
                code_writer::write_code(
                    writer,
                    cp,
                    class_file.this_class,
                    flags,
                    &descriptor,
                    *max_stack,
                    *max_locals,
                    code,
                    exception_table,
                    attributes,
                    options,
                )?;
            }
        }
    }

    writer.indent(-1);
    Ok(())
}

fn write_method_declaration<W: Write>(
    writer: &mut IndentWriter<W>,
    class_file: &ClassFile<'_>,
    method: &Method,
    is_interface: bool,
    name: &str,
    descriptor: &str,
    options: &Options,
) -> fmt::Result {
    let cp = &class_file.constant_pool;
    let flags = method.access_flags;

    if flags.contains(MethodAccessFlags::PUBLIC) {
        writer.print("public ")?;
    }
    if flags.contains(MethodAccessFlags::PRIVATE) {
        writer.print("private ")?;
    }
    if flags.contains(MethodAccessFlags::PROTECTED) {
        writer.print("protected ")?;
    }
    if is_interface
        && flags.contains(MethodAccessFlags::PUBLIC)
        && !flags.contains(MethodAccessFlags::ABSTRACT)
        && !flags.contains(MethodAccessFlags::STATIC)
    {
        writer.print("default ")?;
    }
    if flags.contains(MethodAccessFlags::STATIC) {
        writer.print("static ")?;
    }
    if flags.contains(MethodAccessFlags::FINAL) {
        writer.print("final ")?;
    }
    if flags.contains(MethodAccessFlags::SYNCHRONIZED) {
        writer.print("synchronized ")?;
    }
    if flags.contains(MethodAccessFlags::NATIVE) {
        writer.print("native ")?;
    }
    if flags.contains(MethodAccessFlags::ABSTRACT) {
        writer.print("abstract ")?;
    }
    if flags.contains(MethodAccessFlags::STRICT) {
        writer.print("strictfp ")?;
    }

    let sig_str = find_signature(&method.attributes, cp);
    let parsed_sig = sig_str
        .as_deref()
        .and_then(parse_method_signature)
        .or_else(|| parse_method_signature(descriptor));

    let is_varargs = flags.contains(MethodAccessFlags::VARARGS);
    let is_ctor = name == "<init>";

    if let Some(sig) = parsed_sig {
        if !sig.type_parameters.is_empty() {
            writer.print(&format_type_parameters(
                &sig.type_parameters,
                options.verbose,
            ))?;
            writer.print(" ")?;
        }
        if is_ctor {
            let class_name = resolve_class_internal(cp, class_file.this_class).map_or_else(
                || format!("#{}", class_file.this_class),
                |n| internal_to_java_name(&n),
            );
            writer.print(&class_name)?;
        } else {
            writer.print_fmt(format_args!("{} {name}", sig.return_type.format()))?;
        }
        writer.print(&format_parameter_list(&sig.parameters, is_varargs))?;

        if !sig.throws.is_empty() {
            writer.print(" throws ")?;
            for (index, thrown) in sig.throws.iter().enumerate() {
                if index > 0 {
                    writer.print(", ")?;
                }
                writer.print(&thrown.format())?;
            }
        } else if let Some(exceptions) = find_exceptions(&method.attributes)
            && !exceptions.is_empty()
        {
            writer.print(" throws ")?;
            for (index, ex_idx) in exceptions.iter().enumerate() {
                if index > 0 {
                    writer.print(", ")?;
                }
                let ex_name = resolve_class_internal(cp, *ex_idx)
                    .map_or_else(|| format!("#{ex_idx}"), |n| internal_to_java_name(&n));
                writer.print(&ex_name)?;
            }
        }
    } else {
        writer.print_fmt(format_args!("{name}{descriptor}"))?;
    }

    writer.println(";")
}

fn find_exceptions(attributes: &[Attribute]) -> Option<&[u16]> {
    attributes.iter().find_map(|attr| {
        if let Attribute::Exceptions {
            exception_indexes, ..
        } = attr
        {
            Some(exception_indexes.as_slice())
        } else {
            None
        }
    })
}

fn field_visible(flags: FieldAccessFlags, visibility: Visibility) -> bool {
    match visibility {
        Visibility::Public => flags.contains(FieldAccessFlags::PUBLIC),
        Visibility::Protected => {
            flags.contains(FieldAccessFlags::PUBLIC) || flags.contains(FieldAccessFlags::PROTECTED)
        }
        Visibility::Package => !flags.contains(FieldAccessFlags::PRIVATE),
        Visibility::Private => true,
    }
}

fn method_visible(flags: MethodAccessFlags, visibility: Visibility) -> bool {
    match visibility {
        Visibility::Public => flags.contains(MethodAccessFlags::PUBLIC),
        Visibility::Protected => {
            flags.contains(MethodAccessFlags::PUBLIC)
                || flags.contains(MethodAccessFlags::PROTECTED)
        }
        Visibility::Package => !flags.contains(MethodAccessFlags::PRIVATE),
        Visibility::Private => true,
    }
}

fn format_class_flags(flags: ClassAccessFlags) -> String {
    let mut names = Vec::new();
    if flags.contains(ClassAccessFlags::PUBLIC) {
        names.push("ACC_PUBLIC");
    }
    if flags.contains(ClassAccessFlags::FINAL) {
        names.push("ACC_FINAL");
    }
    if flags.contains(ClassAccessFlags::SUPER) {
        names.push("ACC_SUPER");
    }
    if flags.contains(ClassAccessFlags::INTERFACE) {
        names.push("ACC_INTERFACE");
    }
    if flags.contains(ClassAccessFlags::ABSTRACT) {
        names.push("ACC_ABSTRACT");
    }
    if flags.contains(ClassAccessFlags::SYNTHETIC) {
        names.push("ACC_SYNTHETIC");
    }
    if flags.contains(ClassAccessFlags::ANNOTATION) {
        names.push("ACC_ANNOTATION");
    }
    if flags.contains(ClassAccessFlags::ENUM) {
        names.push("ACC_ENUM");
    }
    if flags.contains(ClassAccessFlags::MODULE) {
        names.push("ACC_MODULE");
    }
    format_flags_line(flags.bits(), &names)
}

fn format_field_flags(flags: FieldAccessFlags) -> String {
    let mut names = Vec::new();
    if flags.contains(FieldAccessFlags::PUBLIC) {
        names.push("ACC_PUBLIC");
    }
    if flags.contains(FieldAccessFlags::PRIVATE) {
        names.push("ACC_PRIVATE");
    }
    if flags.contains(FieldAccessFlags::PROTECTED) {
        names.push("ACC_PROTECTED");
    }
    if flags.contains(FieldAccessFlags::STATIC) {
        names.push("ACC_STATIC");
    }
    if flags.contains(FieldAccessFlags::FINAL) {
        names.push("ACC_FINAL");
    }
    if flags.contains(FieldAccessFlags::VOLATILE) {
        names.push("ACC_VOLATILE");
    }
    if flags.contains(FieldAccessFlags::TRANSIENT) {
        names.push("ACC_TRANSIENT");
    }
    if flags.contains(FieldAccessFlags::SYNTHETIC) {
        names.push("ACC_SYNTHETIC");
    }
    if flags.contains(FieldAccessFlags::ENUM) {
        names.push("ACC_ENUM");
    }
    format_flags_line(flags.bits(), &names)
}

fn format_method_flags(flags: MethodAccessFlags) -> String {
    let mut names = Vec::new();
    if flags.contains(MethodAccessFlags::PUBLIC) {
        names.push("ACC_PUBLIC");
    }
    if flags.contains(MethodAccessFlags::PRIVATE) {
        names.push("ACC_PRIVATE");
    }
    if flags.contains(MethodAccessFlags::PROTECTED) {
        names.push("ACC_PROTECTED");
    }
    if flags.contains(MethodAccessFlags::STATIC) {
        names.push("ACC_STATIC");
    }
    if flags.contains(MethodAccessFlags::FINAL) {
        names.push("ACC_FINAL");
    }
    if flags.contains(MethodAccessFlags::SYNCHRONIZED) {
        names.push("ACC_SYNCHRONIZED");
    }
    if flags.contains(MethodAccessFlags::BRIDGE) {
        names.push("ACC_BRIDGE");
    }
    if flags.contains(MethodAccessFlags::VARARGS) {
        names.push("ACC_VARARGS");
    }
    if flags.contains(MethodAccessFlags::NATIVE) {
        names.push("ACC_NATIVE");
    }
    if flags.contains(MethodAccessFlags::ABSTRACT) {
        names.push("ACC_ABSTRACT");
    }
    if flags.contains(MethodAccessFlags::STRICT) {
        names.push("ACC_STRICT");
    }
    if flags.contains(MethodAccessFlags::SYNTHETIC) {
        names.push("ACC_SYNTHETIC");
    }
    format_flags_line(flags.bits(), &names)
}

fn format_flags_line(bits: u16, names: &[&str]) -> String {
    if names.is_empty() {
        format!("(0x{bits:04x})")
    } else {
        format!("(0x{bits:04x}) {}", names.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{
        Exports, ExportsFlags, Opens, OpensFlags, Provides, Requires,
    };
    use ristretto_classfile::{Field, FieldAccessFlags, Method, MethodAccessFlags, Version};
    use std::time::Duration;

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_sysinfo_dates_module_and_dangling_cp_fallbacks() {
        // Cover all 12 months, pre-1970, and overflow returning None in format_last_modified
        for month_idx in 0u64..12 {
            let secs = month_idx * 31 * 86_400 + 86_400;
            assert!(format_last_modified(UNIX_EPOCH + Duration::from_secs(secs)).is_some());
        }
        assert!(format_last_modified(UNIX_EPOCH - Duration::from_hours(24)).is_some());
        let far_future = UNIX_EPOCH + Duration::from_hours(80_000_000);
        assert!(format_last_modified(far_future).is_none());

        let mut out = String::new();
        let mut writer = IndentWriter::new(&mut out);
        let meta_mod_only = ClassMetadata {
            source: Some("Test.class".to_string()),
            last_modified: Some(UNIX_EPOCH + Duration::from_hours(24)),
            size: None,
            sha256: None,
        };
        write_sysinfo(&mut writer, Some(&meta_mod_only), true).unwrap();
        let meta_bad_date = ClassMetadata {
            source: None,
            last_modified: Some(far_future),
            size: Some(42),
            sha256: None,
        };
        write_sysinfo(&mut writer, Some(&meta_bad_date), false).unwrap();
        assert!(out.contains("size 42 bytes"));

        // Module class without Module attribute
        let mut cp = ConstantPool::default();
        let init_name = cp.add_utf8("<init>").unwrap();
        let void_desc = cp.add_utf8("()V").unwrap();
        let bad_field_desc = cp.add_utf8("???").unwrap();
        let field_name = cp.add_utf8("x").unwrap();
        let sig_name = cp.add_utf8("Signature").unwrap();
        let multi_iface_sig = cp
            .add_utf8("Ljava/lang/Object;Ljava/io/Serializable;Ljava/lang/Cloneable;")
            .unwrap();
        let exc_name = cp.add_utf8("Exceptions").unwrap();

        let no_attr_module = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp.clone(),
            access_flags: ClassAccessFlags::MODULE,
            this_class: 99,
            super_class: 0,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut out = String::new();
        write_class_file(&mut out, &no_attr_module, None, &Options::verbose()).unwrap();
        assert!(out.contains("module #99"));

        // Module class WITH Module attribute containing dangling indices
        let dangling_module = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp.clone(),
            access_flags: ClassAccessFlags::MODULE,
            this_class: 99,
            super_class: 0,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: vec![Attribute::Module {
                name_index: 1,
                module: Box::new(ModuleAttribute {
                    module_name_index: 99,
                    flags: ModuleAccessFlags::OPEN,
                    version_index: 0,
                    requires: vec![Requires {
                        index: 99,
                        flags: RequiresFlags::STATIC_PHASE | RequiresFlags::TRANSITIVE,
                        version_index: 0,
                    }],
                    exports: vec![Exports {
                        index: 99,
                        flags: ExportsFlags::empty(),
                        to_index: vec![98, 97],
                    }],
                    opens: vec![Opens {
                        index: 99,
                        flags: OpensFlags::empty(),
                        to_index: vec![98],
                    }],
                    uses: vec![99],
                    provides: vec![Provides {
                        index: 99,
                        with_index: vec![98, 97],
                    }],
                }),
            }],
            code_source_url: None,
        };
        let mut out = String::new();
        write_class_file(&mut out, &dangling_module, None, &Options::default()).unwrap();
        assert!(out.contains("open module #99"));

        // Regular class with dangling this_class, multiple interfaces, bad field descriptor,
        // dangling <init> constructor & Exceptions, and super_class = 0
        let dangling_class = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp.clone(),
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: 99,
            super_class: 0,
            interfaces: vec![98, 97],
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: field_name,
                descriptor_index: bad_field_desc,
                field_type: ristretto_classfile::FieldType::Base(
                    ristretto_classfile::BaseType::Int,
                ),
                attributes: Vec::new(),
            }],
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: init_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::Exceptions {
                    name_index: exc_name,
                    exception_indexes: vec![98],
                }],
            }],
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut out = String::new();
        write_class_file(&mut out, &dangling_class, None, &Options::verbose()).unwrap();
        assert!(out.contains("class #99"));
        assert!(out.contains("??? x;"));
        assert!(out.contains("throws #98"));

        // Class with Signature implementing 2 interfaces (covers `, ` separator at line 364)
        let sig_class = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: 99,
            super_class: 0,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: vec![Attribute::Signature {
                name_index: sig_name,
                signature_index: multi_iface_sig,
            }],
            code_source_url: None,
        };
        let mut out = String::new();
        write_class_file(&mut out, &sig_class, None, &Options::default()).unwrap();
        assert!(out.contains("java.io.Serializable, java.lang.Cloneable"));
    }
}
