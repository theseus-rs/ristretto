//! Class-file constraints that relate names, descriptors, flags, and attributes.
use super::error::{Result, VerifyError};
use crate::attributes::StackFrame::{
    AppendFrame, FullFrame, SameLocals1StackItemFrame, SameLocals1StackItemFrameExtended,
};
use crate::attributes::{Attribute, AttributeKind, TargetType};
use crate::{
    BaseType, CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, Constant,
    FieldType, JAVA_6, JAVA_7, JAVA_8, JAVA_9, JAVA_10, JavaStr, Method, MethodAccessFlags,
    ReferenceKind, Version,
};
use ahash::AHashSet;

fn invalid(message: &str) -> VerifyError {
    VerifyError::ClassFormatError(message.to_string())
}

pub(super) fn member_name(name: &JavaStr, method: bool) -> Result<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes
            .iter()
            .any(|c| b".;[/".contains(c) || (method && b"<>".contains(c)))
    {
        return Err(invalid("Invalid member name"));
    }
    Ok(())
}

fn class_name(name: &JavaStr, arrays: bool) -> Result<()> {
    if arrays && name.as_bytes().starts_with(b"[") {
        FieldType::parse_java_str(name)?;
        return Ok(());
    }
    for part in name.as_bytes().split(|b| *b == b'/') {
        if part.is_empty() || part.iter().any(|b| b".;[".contains(b)) {
            return Err(invalid("Invalid internal class name"));
        }
    }
    Ok(())
}

pub(super) fn verify_non_array_class(class: &ClassFile<'_>, index: u16) -> Result<()> {
    match class.constant_pool.get(index) {
        Some(Constant::Class(name_index)) => {
            class_name(class.constant_pool.try_get_utf8(*name_index)?, false)
        }
        Some(_) => Err(VerifyError::InvalidConstantPoolIndexType(index)),
        None => Err(VerifyError::InvalidConstantPoolIndex(index)),
    }
}

fn module_name(name: &JavaStr) -> Result<()> {
    if name.is_empty() {
        return Err(invalid("Invalid module name"));
    }
    let mut bytes = name.as_bytes().iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            0..=31 | b':' | b'@' => return Err(invalid("Invalid module name")),
            b'\\' if !matches!(bytes.next(), Some(b'\\' | b':' | b'@')) => {
                return Err(invalid("Invalid module name escape"));
            }
            // Modified UTF-8 encodes U+0000 as C0 80.
            0xC0 if bytes.peek() == Some(&0x80) => return Err(invalid("Invalid module name")),
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn verify_class_header(class: &ClassFile<'_>) -> Result<()> {
    Version::from(class.version.major(), class.version.minor())?;
    if class.constant_pool.len() > 65534 {
        return Err(invalid("Constant pool exceeds u2 count"));
    }
    let pool = &class.constant_pool;
    let name = class.class_name()?;
    class_name(name, false)?;
    let module = class.access_flags.contains(ClassAccessFlags::MODULE);
    if module {
        if class.version.major() < JAVA_9.major()
            || class.access_flags != ClassAccessFlags::MODULE
            || name != "module-info"
            || class.super_class != 0
            || !class.interfaces.is_empty()
            || !class.fields.is_empty()
            || !class.methods.is_empty()
            || class
                .attributes
                .iter()
                .filter(|a| matches!(a, Attribute::Module { .. }))
                .count()
                != 1
        {
            return Err(invalid("Invalid module-info class"));
        }
        for attribute in &class.attributes {
            // Check names even for Unknown variants: predefined attributes in an
            // unrecognized location are retained as raw bytes by the parser.
            let name = pool.try_get_utf8(attribute.name_index())?;
            if AttributeKind::from_name(name.as_bytes())
                .is_some_and(|kind| !kind.allowed_on_module())
            {
                return Err(invalid(
                    "Predefined attribute is not allowed on a module class",
                ));
            }
        }
    } else {
        if (class.super_class == 0) != (name == "java/lang/Object") {
            return Err(invalid("Only java/lang/Object may have no superclass"));
        }
        if class.super_class != 0 {
            let parent = pool.try_get_class(class.super_class)?;
            class_name(parent, false)?;
            if parent == name {
                return Err(invalid("Class cannot be its own superclass"));
            }
            if class.access_flags.contains(ClassAccessFlags::INTERFACE)
                && parent != "java/lang/Object"
            {
                return Err(invalid("Interface superclass must be java/lang/Object"));
            }
        }
    }
    let mut interfaces = AHashSet::new();
    for index in &class.interfaces {
        let interface = pool.try_get_class(*index)?;
        class_name(interface, false)?;
        if !interfaces.insert(interface) {
            return Err(invalid("Duplicate interface"));
        }
    }
    Ok(())
}

pub(super) fn verify_method(class: &ClassFile<'_>, method: &Method) -> Result<()> {
    super::method_access_flags::verify(class, method)?;
    verify_method_contents(class, method)
}

pub(super) fn verify_method_with_code_info(
    class: &ClassFile<'_>,
    method: &Method,
) -> Result<Option<super::bytecode::control_flow::CodeInfo>> {
    super::method_access_flags::verify(class, method)?;
    verify_method_format(class, method)?;
    let Some(Attribute::Code { code, .. }) = method
        .attributes
        .iter()
        .find(|attr| matches!(attr, Attribute::Code { .. }))
    else {
        return Ok(None);
    };
    let info = super::bytecode::control_flow::CodeInfo::from_code(code)?;
    super::bytecode::constraints::verify_static_with_code_info(class, method, Some(&info))?;
    Ok(Some(info))
}

pub(super) fn verify_method_contents(class: &ClassFile<'_>, method: &Method) -> Result<()> {
    verify_method_format(class, method)?;
    super::bytecode::constraints::verify_static(class, method)?;
    Ok(())
}

pub(super) fn verify_method_format(class: &ClassFile<'_>, method: &Method) -> Result<()> {
    let name = class.constant_pool.try_get_utf8(method.name_index)?;
    let descriptor = class.constant_pool.try_get_utf8(method.descriptor_index)?;
    let descriptor_info = FieldType::method_descriptor_info(descriptor)?;
    let flags = method.access_flags;
    if name == CONSTRUCTOR_NAME {
        let disallowed = MethodAccessFlags::STATIC
            | MethodAccessFlags::FINAL
            | MethodAccessFlags::SYNCHRONIZED
            | MethodAccessFlags::BRIDGE
            | MethodAccessFlags::NATIVE
            | MethodAccessFlags::ABSTRACT;
        if !descriptor_info.returns_void
            || flags.intersects(disallowed)
            || class.access_flags.contains(ClassAccessFlags::INTERFACE)
        {
            return Err(invalid("Invalid constructor flags or descriptor"));
        }
    } else if name == CLASS_INITIALIZER_NAME {
        if !descriptor_info.returns_void
            || (class.version.major() >= JAVA_7.major()
                && (descriptor_info.parameter_slots != 0
                    || !flags.contains(MethodAccessFlags::STATIC)))
        {
            return Err(invalid("Invalid class initializer flags or descriptor"));
        }
    } else {
        member_name(name, true)?;
        if class.access_flags.contains(ClassAccessFlags::INTERFACE) {
            if class.version.major() < JAVA_8.major()
                && !flags.contains(MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT)
            {
                return Err(invalid(
                    "Legacy interface method must be public and abstract",
                ));
            }
            if class.version.major() >= JAVA_8.major()
                && !flags.intersects(MethodAccessFlags::PUBLIC | MethodAccessFlags::PRIVATE)
            {
                return Err(invalid("Interface method must be public or private"));
            }
        }
    }
    let receiver =
        usize::from(!flags.contains(MethodAccessFlags::STATIC) && name != CLASS_INITIALIZER_NAME);
    let slots = receiver + usize::from(descriptor_info.parameter_slots);
    if slots > 255 {
        return Err(invalid(
            "Method parameters including receiver exceed 255 slots",
        ));
    }
    let mut code_count = 0;
    for attr in &method.attributes {
        if let Attribute::Code { max_locals, .. } = attr {
            code_count += 1;
            if usize::from(*max_locals) < slots {
                return Err(invalid("Arguments exceed max_locals"));
            }
        }
    }
    if code_count
        != usize::from(
            name == CLASS_INITIALIZER_NAME
                || !flags.intersects(MethodAccessFlags::ABSTRACT | MethodAccessFlags::NATIVE),
        )
    {
        return Err(invalid("Invalid number of Code attributes"));
    }
    Ok(())
}

pub(super) fn verify_attribute(
    class: &ClassFile<'_>,
    attribute: &Attribute,
    previous: &[Attribute],
    location: crate::attributes::attribute::AttributeLocation,
) -> Result<bool> {
    let pool = &class.constant_pool;
    let name = pool.try_get_utf8(attribute.name_index())?;
    if matches!(attribute, Attribute::Unknown { .. }) {
        return Ok(false);
    }
    if name != attribute.name() {
        return Err(invalid("Attribute name index disagrees with its contents"));
    }
    if !location.recognizes(attribute.kind()) {
        return Ok(false);
    }
    // Known variants have distinct, validated names. Compare their tags to
    // avoid allocating a set for each small attribute table. Only the fixed
    // set of non-repeatable variants scans predecessors; unknown and debug
    // attributes can repeat without making this quadratic in table length.
    if !matches!(
        attribute,
        Attribute::Synthetic { .. }
            | Attribute::Deprecated { .. }
            | Attribute::LineNumberTable { .. }
            | Attribute::LocalVariableTable { .. }
            | Attribute::LocalVariableTypeTable { .. }
            | Attribute::NestHost { .. }
            | Attribute::NestMembers { .. }
            | Attribute::Record { .. }
            | Attribute::PermittedSubclasses { .. }
    ) && previous
        .iter()
        .any(|previous| std::mem::discriminant(previous) == std::mem::discriminant(attribute))
    {
        return Err(invalid("Duplicate attribute"));
    }
    if let Attribute::BootstrapMethods { methods, .. } = attribute {
        for bootstrap in methods {
            let Constant::MethodHandle { reference_kind, .. } =
                pool.try_get(bootstrap.bootstrap_method_ref)?
            else {
                return Err(invalid("Bootstrap method must reference a method handle"));
            };
            if class.version.major() < JAVA_8.major()
                && !matches!(
                    reference_kind,
                    ReferenceKind::InvokeStatic | ReferenceKind::NewInvokeSpecial
                )
            {
                return Err(invalid(
                    "Java 7 bootstrap method must be an invokestatic or newinvokespecial method handle",
                ));
            }
            for argument in &bootstrap.arguments {
                if !matches!(
                    pool.try_get(*argument)?,
                    Constant::Integer(_)
                        | Constant::Float(_)
                        | Constant::Long(_)
                        | Constant::Double(_)
                        | Constant::String(_)
                        | Constant::Class(_)
                        | Constant::MethodHandle { .. }
                        | Constant::MethodType(_)
                        | Constant::Dynamic { .. }
                ) {
                    return Err(invalid("Bootstrap argument must be a loadable constant"));
                }
            }
        }
    }
    verify_module_attribute(class, attribute)?;
    Ok(true)
}

pub(super) fn verify_field(class: &ClassFile<'_>, field: &crate::Field) -> Result<()> {
    let pool = &class.constant_pool;
    let name = pool.try_get_utf8(field.name_index)?;
    member_name(name, false)?;
    let descriptor = pool.try_get_utf8(field.descriptor_index)?;
    let ty = FieldType::parse_java_str(descriptor)?;
    if ty != field.field_type {
        return Err(invalid("Field type disagrees with descriptor"));
    }
    for attribute in &field.attributes {
        if let Attribute::ConstantValue {
            constant_value_index,
            ..
        } = attribute
        {
            let valid = match (&ty, pool.try_get(*constant_value_index)?) {
                (
                    FieldType::Base(
                        BaseType::Boolean
                        | BaseType::Byte
                        | BaseType::Char
                        | BaseType::Short
                        | BaseType::Int,
                    ),
                    Constant::Integer(_),
                )
                | (FieldType::Base(BaseType::Long), Constant::Long(_))
                | (FieldType::Base(BaseType::Double), Constant::Double(_))
                | (FieldType::Base(BaseType::Float), Constant::Float(_)) => true,
                (FieldType::Object(name), Constant::String(_)) => name == "java/lang/String",
                _ => false,
            };
            if !valid {
                return Err(invalid(
                    "ConstantValue type disagrees with field descriptor",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn verify_constant(class: &ClassFile<'_>, constant: &Constant<'_>) -> Result<()> {
    let pool = &class.constant_pool;
    let module = class.access_flags.contains(ClassAccessFlags::MODULE);
    match constant {
        Constant::Class(index) => class_name(pool.try_get_utf8(*index)?, true)?,
        Constant::Module(_) | Constant::Package(_) if !module => {
            return Err(invalid("Module and Package constants require ACC_MODULE"));
        }
        Constant::Module(index) => module_name(pool.try_get_utf8(*index)?)?,
        Constant::Package(index) => class_name(pool.try_get_utf8(*index)?, false)?,
        Constant::MethodType(index) => {
            FieldType::method_descriptor_info(pool.try_get_utf8(*index)?)?;
        }
        Constant::NameAndType {
            name_index,
            descriptor_index,
        } => {
            let name = pool.try_get_utf8(*name_index)?;
            let descriptor = pool.try_get_utf8(*descriptor_index)?;
            if descriptor.as_bytes().starts_with(b"(") {
                let descriptor_info = FieldType::method_descriptor_info(descriptor)?;
                if name == CONSTRUCTOR_NAME {
                    if !descriptor_info.returns_void {
                        return Err(invalid("Constructor descriptor must return void"));
                    }
                } else if name != CLASS_INITIALIZER_NAME {
                    // Kotlin uses <clinit> in EnclosingMethod metadata. A NameAndType
                    // is not itself an invocation; method references are checked below.
                    member_name(name, true)?;
                }
            } else {
                member_name(name, false)?;
                FieldType::parse_java_str(descriptor)?;
            }
        }
        Constant::FieldRef {
            name_and_type_index,
            ..
        }
        | Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let (name, descriptor) = pool.try_get_name_and_type(*name_and_type_index)?;
            member_name(
                pool.try_get_utf8(*name)?,
                matches!(constant, Constant::Dynamic { .. }),
            )?;
            FieldType::parse_java_str(pool.try_get_utf8(*descriptor)?)?;
        }
        Constant::MethodRef {
            name_and_type_index,
            ..
        }
        | Constant::InterfaceMethodRef {
            name_and_type_index,
            ..
        }
        | Constant::InvokeDynamic {
            name_and_type_index,
            ..
        } => {
            let (name, descriptor) = pool.try_get_name_and_type(*name_and_type_index)?;
            let name = pool.try_get_utf8(*name)?;
            if name != CONSTRUCTOR_NAME || !matches!(constant, Constant::MethodRef { .. }) {
                member_name(name, true)?;
            }
            let descriptor_info =
                FieldType::method_descriptor_info(pool.try_get_utf8(*descriptor)?)?;
            if name == CONSTRUCTOR_NAME && !descriptor_info.returns_void {
                return Err(invalid("Constructor reference must return void"));
            }
        }
        Constant::MethodHandle {
            reference_kind,
            reference_index,
        } => {
            if let Constant::MethodRef {
                name_and_type_index,
                ..
            }
            | Constant::InterfaceMethodRef {
                name_and_type_index,
                ..
            } = pool.try_get(*reference_index)?
            {
                let (name, _) = pool.try_get_name_and_type(*name_and_type_index)?;
                let name = pool.try_get_utf8(*name)?;
                if (*reference_kind == ReferenceKind::NewInvokeSpecial)
                    != (name == CONSTRUCTOR_NAME)
                    || name == CLASS_INITIALIZER_NAME
                {
                    return Err(invalid("Illegal MethodHandle target name"));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn unique_names<'a>(
    indexes: impl IntoIterator<Item = u16>,
    resolve: impl Fn(u16) -> crate::Result<&'a JavaStr>,
) -> Result<()> {
    let mut names = AHashSet::new();
    for index in indexes {
        if !names.insert(resolve(index)?) {
            return Err(invalid("Duplicate module table entry"));
        }
    }
    Ok(())
}

fn verify_module_attribute(class: &ClassFile<'_>, attribute: &Attribute) -> Result<()> {
    use crate::attributes::{ModuleAccessFlags, RequiresFlags};
    let pool = &class.constant_pool;
    if let Attribute::Module { module, .. } = attribute {
        let crate::attributes::ModuleAttribute {
            module_name_index,
            flags,
            requires,
            exports,
            opens,
            uses,
            provides,
            ..
        } = module.as_ref();
        let name = pool.try_get_module(*module_name_index)?;
        unique_names(requires.iter().map(|r| r.index), |i| pool.try_get_module(i))?;
        if name == "java.base" {
            if !requires.is_empty() {
                return Err(invalid("java.base must have no requires entries"));
            }
        } else {
            let base = requires
                .iter()
                .find(|r| pool.try_get_module(r.index).is_ok_and(|n| n == "java.base"));
            let Some(base) = base else {
                return Err(invalid("Module must require java.base"));
            };
            if base.flags.contains(RequiresFlags::SYNTHETIC)
                || (class.version.major() >= JAVA_10.major()
                    && base.flags.contains(RequiresFlags::STATIC_PHASE))
            {
                return Err(invalid("Invalid flags on java.base dependency"));
            }
        }
        if flags.contains(ModuleAccessFlags::OPEN) && !opens.is_empty() {
            return Err(invalid("Open module must have an empty opens table"));
        }
        unique_names(exports.iter().map(|e| e.index), |i| pool.try_get_package(i))?;
        for export in exports {
            unique_names(export.to_index.iter().copied(), |i| pool.try_get_module(i))?;
        }
        unique_names(opens.iter().map(|e| e.index), |i| pool.try_get_package(i))?;
        for open in opens {
            unique_names(open.to_index.iter().copied(), |i| pool.try_get_module(i))?;
        }
        unique_names(uses.iter().copied(), |i| pool.try_get_class(i))?;
        for &index in uses {
            verify_non_array_class(class, index)?;
        }
        unique_names(provides.iter().map(|p| p.index), |i| pool.try_get_class(i))?;
        for provider in provides {
            verify_non_array_class(class, provider.index)?;
            if provider.with_index.is_empty() {
                return Err(invalid("Module provider must name an implementation"));
            }
            unique_names(provider.with_index.iter().copied(), |i| {
                pool.try_get_class(i)
            })?;
            for &index in &provider.with_index {
                verify_non_array_class(class, index)?;
            }
        }
    }
    if let Attribute::ModulePackages {
        package_indexes, ..
    } = attribute
    {
        unique_names(package_indexes.iter().copied(), |i| pool.try_get_package(i))?;
    }
    Ok(())
}

pub(super) fn verify_code_metadata(
    class: &ClassFile<'_>,
    attribute: &Attribute,
    info: &super::bytecode::control_flow::CodeInfo,
    check_stack_maps: bool,
) -> Result<()> {
    verify_code_metadata_with_mode(
        class,
        attribute,
        info,
        check_stack_maps,
        super::attributes::AttributeVerificationMode::Strict,
    )
}

pub(super) fn verify_code_metadata_with_mode(
    class: &ClassFile<'_>,
    attribute: &Attribute,
    info: &super::bytecode::control_flow::CodeInfo,
    check_stack_maps: bool,
    mode: super::attributes::AttributeVerificationMode,
) -> Result<()> {
    let pool = &class.constant_pool;
    let Attribute::Code {
        code,
        max_locals,
        attributes,
        exception_table,
        ..
    } = attribute
    else {
        return Ok(());
    };
    let count = info.code_length();
    for handler in exception_table {
        if handler.catch_type != 0 {
            class_name(pool.try_get_class(handler.catch_type)?, false)?;
        }
        if handler.range_pc.start >= handler.range_pc.end
            || (handler.range_pc.end != count && !info.is_valid_offset(handler.range_pc.end))
            || !info.is_valid_offset(handler.range_pc.start)
            || !info.is_valid_offset(handler.handler_pc)
        {
            return Err(invalid("Invalid exception handler range"));
        }
    }
    for nested in attributes {
        // Java 6 can fall back to inference. Regeneration replaces stale maps
        // on every version. Both paths still need the other structural checks.
        if (!check_stack_maps || class.version.major() == JAVA_6.major())
            && matches!(nested, Attribute::StackMapTable { .. })
        {
            continue;
        }
        if mode == super::attributes::AttributeVerificationMode::Runtime
            && matches!(
                nested,
                Attribute::RuntimeVisibleTypeAnnotations { .. }
                    | Attribute::RuntimeInvisibleTypeAnnotations { .. }
            )
        {
            continue;
        }
        crate::attributes::code_metadata::validate(nested, count, |pc| info.is_valid_offset(pc))?;
        match nested {
            Attribute::LocalVariableTable { variables, .. } => {
                for local in variables {
                    let ty = FieldType::parse_java_str(pool.try_get_utf8(local.descriptor_index)?)?;
                    let width = if matches!(ty, FieldType::Base(BaseType::Long | BaseType::Double))
                    {
                        2
                    } else {
                        1
                    };
                    if u32::from(local.index) + width > u32::from(*max_locals) {
                        return Err(invalid("Invalid LocalVariableTable local index"));
                    }
                }
            }
            Attribute::LocalVariableTypeTable { variable_types, .. } => {
                for local in variable_types {
                    if local.index >= *max_locals {
                        return Err(invalid("Invalid LocalVariableTypeTable local index"));
                    }
                }
            }
            Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            }
            | Attribute::RuntimeInvisibleTypeAnnotations {
                type_annotations, ..
            } => {
                for annotation in type_annotations {
                    let TargetType::LocalVar {
                        local_variable_targets,
                        ..
                    } = &annotation.target_type
                    else {
                        continue;
                    };
                    for local in local_variable_targets {
                        if local.index >= *max_locals {
                            return Err(invalid("Invalid local variable type annotation index"));
                        }
                    }
                }
            }
            Attribute::StackMapTable { frames, .. } => {
                verify_stack_map_uninitialized_offsets(frames, code, info)?;
            }
            _ => {}
        }
    }

    Ok(())
}

fn verify_stack_map_uninitialized_offsets(
    frames: &[crate::attributes::StackFrame],
    code: &[crate::attributes::Instruction],
    info: &super::bytecode::control_flow::CodeInfo,
) -> Result<()> {
    for frame in frames {
        let (locals, stack): (&[_], &[_]) = match frame {
            FullFrame { locals, stack, .. } => (locals, stack),
            AppendFrame { locals, .. } => (locals, &[]),
            SameLocals1StackItemFrame { stack, .. }
            | SameLocals1StackItemFrameExtended { stack, .. } => (&[], stack),
            _ => (&[], &[]),
        };
        for ty in locals.iter().chain(stack) {
            if let crate::attributes::VerificationType::Uninitialized { offset } = ty
                && !matches!(
                    info.index_at(*offset).and_then(|index| code.get(index)),
                    Some(crate::attributes::Instruction::New(_))
                )
            {
                return Err(invalid("Stack map uninitialized type must refer to new"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attributes::attribute::AttributeLocation;
    use crate::attributes::{BootstrapMethod, ExceptionTableEntry, Instruction};

    fn verify_attributes(
        class: &ClassFile<'_>,
        attributes: &[Attribute],
        location: AttributeLocation,
    ) -> Result<()> {
        for (index, attribute) in attributes.iter().enumerate() {
            verify_attribute(class, attribute, &attributes[..index], location)?;
        }
        Ok(())
    }

    fn verify_constants(class: &ClassFile<'_>) -> Result<()> {
        for constant in &class.constant_pool {
            verify_constant(class, constant)?;
        }
        Ok(())
    }

    fn verify_code_metadata(class: &ClassFile<'_>, attribute: &Attribute) -> Result<()> {
        let Attribute::Code { code, .. } = attribute else {
            return Ok(());
        };
        let info = crate::verifiers::bytecode::control_flow::CodeInfo::from_code(code)?;
        super::verify_code_metadata(class, attribute, &info, true)
    }

    #[test]
    fn attribute_duplicates_respect_names_and_location() -> Result<()> {
        let mut class = ClassFile::default();
        let source_name = class.constant_pool.add_utf8("SourceFile")?;
        let source = Attribute::SourceFile {
            name_index: source_name,
            source_file_index: class.constant_pool.add_utf8("Test.java")?,
        };
        let duplicate = [source.clone(), source];
        assert!(verify_attributes(&class, &duplicate, AttributeLocation::Class).is_err());
        // A known attribute in an unrecognized location must still be ignored.
        verify_attributes(&class, &duplicate, AttributeLocation::Code)?;

        let line = Attribute::LineNumberTable {
            name_index: class.constant_pool.add_utf8("LineNumberTable")?,
            line_numbers: Vec::new(),
        };
        verify_attributes(&class, &[line.clone(), line], AttributeLocation::Code)?;
        let unknown = Attribute::Unknown {
            name_index: class.constant_pool.add_utf8("VendorExtension")?,
            info: Vec::new(),
        };
        verify_attributes(
            &class,
            &[unknown.clone(), unknown],
            AttributeLocation::Class,
        )?;
        Ok(())
    }

    #[test]
    fn bootstrap_handle_kind_rules_follow_class_version() -> Result<()> {
        for kind in [
            ReferenceKind::GetField,
            ReferenceKind::GetStatic,
            ReferenceKind::InvokeVirtual,
            ReferenceKind::InvokeStatic,
            ReferenceKind::NewInvokeSpecial,
        ] {
            let mut class = ClassFile::default();
            let name_index = class.constant_pool.add_utf8("BootstrapMethods")?;
            let reference = class.constant_pool.add(Constant::MethodHandle {
                reference_kind: kind,
                reference_index: 1,
            })?;
            let attribute = Attribute::BootstrapMethods {
                name_index,
                methods: vec![BootstrapMethod {
                    bootstrap_method_ref: reference,
                    arguments: vec![],
                }],
            };
            class.version = JAVA_8;
            verify_attributes(
                &class,
                std::slice::from_ref(&attribute),
                AttributeLocation::Class,
            )?;
            class.version = JAVA_7;
            assert_eq!(
                verify_attributes(&class, &[attribute], AttributeLocation::Class).is_ok(),
                matches!(
                    kind,
                    ReferenceKind::InvokeStatic | ReferenceKind::NewInvokeSpecial
                )
            );
            let invalid = Attribute::BootstrapMethods {
                name_index,
                methods: vec![BootstrapMethod {
                    bootstrap_method_ref: name_index,
                    arguments: vec![],
                }],
            };
            class.version = JAVA_8;
            assert!(verify_attributes(&class, &[invalid], AttributeLocation::Class).is_err());
        }
        Ok(())
    }

    #[test]
    fn unused_virtual_bootstrap_handle_passes_class_verification() -> Result<()> {
        let mut class = ClassFile {
            version: JAVA_8,
            ..ClassFile::default()
        };
        class.this_class = class.constant_pool.add_class("BootstrapOwner")?;
        class.super_class = class.constant_pool.add_class("java/lang/Object")?;
        let method = class
            .constant_pool
            .add_method_ref(class.this_class, "bootstrap", "()V")?;
        let handle = class.constant_pool.add(Constant::MethodHandle {
            reference_kind: ReferenceKind::InvokeVirtual,
            reference_index: method,
        })?;
        class.attributes.push(Attribute::BootstrapMethods {
            name_index: class.constant_pool.add_utf8("BootstrapMethods")?,
            methods: vec![BootstrapMethod {
                bootstrap_method_ref: handle,
                arguments: vec![],
            }],
        });
        class.verify()?;
        Ok(())
    }

    #[test]
    fn module_and_package_names_follow_their_own_grammars() -> Result<()> {
        for name in [
            "",
            "bad:name",
            "bad@name",
            "bad\\q",
            "bad\\",
            "bad\0name",
            "bad\u{1F}name",
        ] {
            assert!(module_name(&JavaStr::cow_from_str(name)).is_err());
        }
        for name in [
            "java.base",
            "module/name",
            "escaped\\:name",
            "escaped\\@name",
            "escaped\\\\name",
        ] {
            module_name(&JavaStr::cow_from_str(name))?;
        }
        for (name, accepted) in [
            ("valid/package", true),
            ("bad.package", false),
            ("bad//package", false),
            ("[I", false),
            ("", false),
        ] {
            let mut class = ClassFile {
                access_flags: ClassAccessFlags::MODULE,
                ..ClassFile::default()
            };
            let index = class.constant_pool.add_utf8(name)?;
            class.constant_pool.add(Constant::Package(index))?;
            assert_eq!(verify_constants(&class).is_ok(), accepted);
        }
        Ok(())
    }

    #[test]
    fn marker_attributes_may_repeat() -> Result<()> {
        let mut class = ClassFile::default();
        let attributes = [
            Attribute::Synthetic {
                name_index: class.constant_pool.add_utf8("Synthetic")?,
            },
            Attribute::Deprecated {
                name_index: class.constant_pool.add_utf8("Deprecated")?,
            },
        ];
        for attribute in attributes {
            for location in [
                AttributeLocation::Class,
                AttributeLocation::Field,
                AttributeLocation::Method,
            ] {
                verify_attributes(&class, &[attribute.clone(), attribute.clone()], location)?;
            }
        }
        Ok(())
    }

    #[test]
    fn method_verification_checks_visibility_before_code() -> Result<()> {
        let mut class = ClassFile::default();
        let method = Method {
            name_index: class.constant_pool.add_utf8("method")?,
            descriptor_index: class.constant_pool.add_utf8("()V")?,
            access_flags: MethodAccessFlags::PUBLIC
                | MethodAccessFlags::PRIVATE
                | MethodAccessFlags::NATIVE,
            attributes: vec![],
        };
        assert!(matches!(
            verify_method(&class, &method),
            Err(VerifyError::InvalidMethodAccessFlags(_))
        ));
        let valid = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
            ..method
        };
        verify_method(&class, &valid)?;
        Ok(())
    }

    #[test]
    fn exception_catch_type_must_reference_a_non_array_class() -> Result<()> {
        let mut class = ClassFile::default();
        let wrong_kind = class.constant_pool.add_utf8("java/lang/Throwable")?;
        let valid = class.constant_pool.add_class("java/lang/Throwable")?;
        let array = class.constant_pool.add_class("[Ljava/lang/Throwable;")?;
        for (catch_type, accepted) in [
            (0, true),
            (valid, true),
            (wrong_kind, false),
            (array, false),
            (u16::MAX, false),
        ] {
            let code = Attribute::Code {
                name_index: 0,
                max_stack: 1,
                max_locals: 0,
                code: vec![Instruction::Return],
                exception_table: vec![ExceptionTableEntry {
                    range_pc: 0..1,
                    handler_pc: 0,
                    catch_type,
                }],
                attributes: vec![],
            };
            assert_eq!(verify_code_metadata(&class, &code).is_ok(), accepted);
        }
        Ok(())
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_format_header_method_attribute_field_constant_module_and_code_edges() -> Result<()> {
        use crate::attributes::{
            BootstrapMethod, LocalVariableTable, LocalVariableTypeTable, ModuleAccessFlags,
            ModuleAttribute, Opens, Provides, Requires, RequiresFlags,
        };
        use crate::{BaseType, Field, FieldAccessFlags, FieldType};

        // 1. Class header: self-superclass (line 123) and module with disallowed attribute
        let mut cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            ..ClassFile::default()
        };
        let cls_a = cf.constant_pool.add_class("A")?;
        cf.this_class = cls_a;
        cf.super_class = cls_a;
        assert!(verify_class_header(&cf).is_err());

        // 2. Method format: >255 param slots (line 206) and invalid Code count (line 223)
        let mut mf = ClassFile {
            version: Version::Java21 { minor: 0 },
            ..ClassFile::default()
        };
        mf.this_class = mf.constant_pool.add_class("M")?;
        mf.super_class = mf.constant_pool.add_class("java/lang/Object")?;
        let big_desc = mf
            .constant_pool
            .add_utf8(format!("({})V", "I".repeat(255)))?;
        let m_name = mf.constant_pool.add_utf8("m")?;
        let bad_slots_m = Method {
            access_flags: MethodAccessFlags::PUBLIC, // +1 receiver = 256 > 255!
            name_index: m_name,
            descriptor_index: big_desc,
            attributes: Vec::new(),
        };
        assert!(verify_method_format(&mf, &bad_slots_m).is_err());

        let void_desc = mf.constant_pool.add_utf8("()V")?;
        let missing_code_m = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: m_name,
            descriptor_index: void_desc,
            attributes: Vec::new(),
        };
        assert!(verify_method_format(&mf, &missing_code_m).is_err());

        // 3. Attribute: Unknown (line 250), Java 7 BootstrapMethods ref kind & bad argument (lines 281, 289-291)
        let unk_name = mf.constant_pool.add_utf8("CustomAttr")?;
        assert!(!verify_attribute(
            &mf,
            &Attribute::Unknown {
                name_index: unk_name,
                info: vec![1, 2],
            },
            &[],
            AttributeLocation::Class,
        )?);
        let mut cf7 = ClassFile {
            version: Version::Java7 { minor: 0 },
            ..ClassFile::default()
        };
        let bsm_name = cf7.constant_pool.add_utf8("BootstrapMethods")?;
        let cls7 = cf7.constant_pool.add_class("B")?;
        let fref = cf7.constant_pool.add_field_ref(cls7, "f", "I")?;
        let mh_getfield = cf7
            .constant_pool
            .add_method_handle(ReferenceKind::GetField, fref)?;
        let mref = cf7.constant_pool.add_method_ref(cls7, "bsm", "()V")?;
        let mh_static = cf7
            .constant_pool
            .add_method_handle(ReferenceKind::InvokeStatic, mref)?;
        let utf_bad_arg = cf7.constant_pool.add_utf8("not_loadable")?;
        assert!(
            verify_attribute(
                &cf7,
                &Attribute::BootstrapMethods {
                    name_index: bsm_name,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: mh_getfield,
                        arguments: Vec::new(),
                    }],
                },
                &[],
                AttributeLocation::Class,
            )
            .is_err()
        );
        assert!(
            verify_attribute(
                &cf7,
                &Attribute::BootstrapMethods {
                    name_index: bsm_name,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: mh_static,
                        arguments: vec![utf_bad_arg],
                    }],
                },
                &[],
                AttributeLocation::Class,
            )
            .is_err()
        );

        // 4. Field type disagrees with descriptor (line 322)
        let fname = mf.constant_pool.add_utf8("f")?;
        let fdesc = mf.constant_pool.add_utf8("I")?;
        let bad_field = Field {
            access_flags: FieldAccessFlags::PUBLIC,
            name_index: fname,
            descriptor_index: fdesc,
            field_type: FieldType::Base(BaseType::Long),
            attributes: Vec::new(),
        };
        assert!(verify_field(&mf, &bad_field).is_err());

        // 5. verify_constant: Module on non-module (line 380), <init> returning non-void in NameAndType (404) and MethodRef (427)
        let mod_name = mf.constant_pool.add_utf8("my.mod")?;
        assert!(verify_constant(&mf, &Constant::Module(mod_name)).is_err());
        let init_utf = mf.constant_pool.add_utf8("<init>")?;
        let bad_init_desc = mf.constant_pool.add_utf8("()I")?;
        assert!(
            verify_constant(
                &mf,
                &Constant::NameAndType {
                    name_index: init_utf,
                    descriptor_index: bad_init_desc,
                },
            )
            .is_err()
        );
        let bad_nat = mf.constant_pool.add_name_and_type("<init>", "()I")?;
        assert!(
            verify_constant(
                &mf,
                &Constant::MethodRef {
                    class_index: mf.this_class,
                    name_and_type_index: bad_nat,
                },
            )
            .is_err()
        );

        // 6. Module attribute validation (lines 489, 502, 506, 524, 528)
        let mut mod_cf = ClassFile {
            version: Version::Java11 { minor: 0 },
            access_flags: ClassAccessFlags::MODULE,
            ..ClassFile::default()
        };
        let mod_attr_name = mod_cf.constant_pool.add_utf8("Module")?;
        let java_base_mod = mod_cf.constant_pool.add_module("java.base")?;
        let app_mod = mod_cf.constant_pool.add_module("com.app")?;
        let pkg_idx = mod_cf.constant_pool.add_package("com/app")?;
        let svc_cls = mod_cf.constant_pool.add_class("com/app/Svc")?;
        for bad_mod in [
            ModuleAttribute {
                module_name_index: java_base_mod,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![Requires {
                    index: app_mod,
                    flags: RequiresFlags::empty(),
                    version_index: 0,
                }],
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            },
            ModuleAttribute {
                module_name_index: app_mod,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: Vec::new(),
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            },
            ModuleAttribute {
                module_name_index: app_mod,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![Requires {
                    index: java_base_mod,
                    flags: RequiresFlags::STATIC_PHASE,
                    version_index: 0,
                }],
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            },
            ModuleAttribute {
                module_name_index: app_mod,
                flags: ModuleAccessFlags::OPEN,
                version_index: 0,
                requires: vec![Requires {
                    index: java_base_mod,
                    flags: RequiresFlags::empty(),
                    version_index: 0,
                }],
                exports: Vec::new(),
                opens: vec![Opens {
                    index: pkg_idx,
                    flags: crate::attributes::OpensFlags::empty(),
                    to_index: Vec::new(),
                }],
                uses: Vec::new(),
                provides: Vec::new(),
            },
            ModuleAttribute {
                module_name_index: app_mod,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![Requires {
                    index: java_base_mod,
                    flags: RequiresFlags::empty(),
                    version_index: 0,
                }],
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: vec![Provides {
                    index: svc_cls,
                    with_index: Vec::new(),
                }],
            },
        ] {
            let attr = Attribute::Module {
                name_index: mod_attr_name,
                module: Box::new(bad_mod),
            };
            assert!(verify_module_attribute(&mod_cf, &attr).is_err());
        }

        // 7. verify_code_metadata_with_mode: Runtime mode skipping type annotations, LVT & LVTT index bounds (lines 574, 586, 604, 625)
        let lvt_name = mf.constant_pool.add_utf8("LocalVariableTable")?;
        let type_table_name = mf.constant_pool.add_utf8("LocalVariableTypeTable")?;
        let rta_name = mf.constant_pool.add_utf8("RuntimeVisibleTypeAnnotations")?;
        let long_desc = mf.constant_pool.add_utf8("J")?;
        let info =
            crate::verifiers::bytecode::control_flow::CodeInfo::from_code(&[Instruction::Return])?;
        let rt_code = Attribute::Code {
            name_index: 0,
            max_stack: 1,
            max_locals: 1,
            code: vec![Instruction::Return],
            exception_table: Vec::new(),
            attributes: vec![Attribute::RuntimeVisibleTypeAnnotations {
                name_index: rta_name,
                type_annotations: Vec::new(),
            }],
        };
        verify_code_metadata_with_mode(
            &mf,
            &rt_code,
            &info,
            true,
            crate::verifiers::attributes::AttributeVerificationMode::Runtime,
        )?;
        let bad_lvt_code = Attribute::Code {
            name_index: 0,
            max_stack: 1,
            max_locals: 1,
            code: vec![Instruction::Return],
            exception_table: Vec::new(),
            attributes: vec![Attribute::LocalVariableTable {
                name_index: lvt_name,
                variables: vec![LocalVariableTable {
                    start_pc: 0,
                    length: 1,
                    name_index: fname,
                    descriptor_index: long_desc,
                    index: 0, // width 2 > max_locals 1!
                }],
            }],
        };
        assert!(
            verify_code_metadata_with_mode(
                &mf,
                &bad_lvt_code,
                &info,
                true,
                crate::verifiers::attributes::AttributeVerificationMode::Strict
            )
            .is_err()
        );

        let bad_type_table_code = Attribute::Code {
            name_index: 0,
            max_stack: 1,
            max_locals: 1,
            code: vec![Instruction::Return],
            exception_table: Vec::new(),
            attributes: vec![Attribute::LocalVariableTypeTable {
                name_index: type_table_name,
                variable_types: vec![LocalVariableTypeTable {
                    start_pc: 0,
                    length: 1,
                    name_index: fname,
                    signature_index: long_desc,
                    index: 2, // >= max_locals 1!
                }],
            }],
        };
        assert!(
            verify_code_metadata_with_mode(
                &mf,
                &bad_type_table_code,
                &info,
                true,
                crate::verifiers::attributes::AttributeVerificationMode::Strict
            )
            .is_err()
        );

        Ok(())
    }
}
