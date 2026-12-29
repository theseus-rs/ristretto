//! Constraints shared by both bytecode verification algorithms.
use super::control_flow::CodeInfo;
use super::frame::Frame;
use super::handlers::references::ConstantPoolResolver;
use super::type_system::VerificationType;
use crate::attributes::{Attribute, Instruction};
use crate::verifiers::context::MemberAccess;
use crate::verifiers::error::{Result, VerifyError};
use crate::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, ClassFile, Constant, FieldType, JAVA_7, JAVA_8,
    JavaStr, Method, MethodAccessFlags,
};

fn invalid(message: &str) -> VerifyError {
    VerifyError::VerifyError(message.to_string())
}

fn receiver<'a>(frame: &'a Frame, descriptor: &JavaStr) -> Result<&'a VerificationType> {
    let info = FieldType::method_descriptor_info(descriptor)?;
    frame.peek_at(usize::from(info.parameter_slots))
}

/// Validate operand constraints that apply even to unreachable instructions.
pub(crate) fn verify_static(class: &ClassFile<'_>, method: &Method) -> Result<()> {
    verify_static_with_code_info(class, method, None)
}

/// Validate static operand constraints, reusing precomputed instruction boundaries when available.
#[expect(
    clippy::too_many_lines,
    reason = "static operand rules for opcode families"
)]
pub(crate) fn verify_static_with_code_info(
    class: &ClassFile<'_>,
    method: &Method,
    code_info: Option<&CodeInfo>,
) -> Result<()> {
    let mut code_attributes = method
        .attributes
        .iter()
        .filter(|a| matches!(a, Attribute::Code { .. }));
    let code_attribute = code_attributes.next();
    let needs_code = class.constant_pool.try_get_utf8(method.name_index)? == CLASS_INITIALIZER_NAME
        || !method
            .access_flags
            .intersects(MethodAccessFlags::ABSTRACT | MethodAccessFlags::NATIVE);
    if code_attribute.is_some() != needs_code || code_attributes.next().is_some() {
        return Err(invalid(
            "Method must have exactly one Code attribute unless abstract or native",
        ));
    }
    let Some(Attribute::Code {
        code, max_locals, ..
    }) = code_attribute
    else {
        return Ok(());
    };
    if let Some(info) = code_info {
        if info.code_length() == 0 {
            return Err(invalid("Invalid code length"));
        }
    } else {
        // Validate the same encoding constraints without serializing a temporary byte array.
        let mut code_length = 0;
        for instruction in code {
            instruction.validate_encoding()?;
            code_length += instruction.byte_len(code_length);
            if code_length > 65535 {
                return Err(invalid("Invalid code length"));
            }
        }
        if code_length == 0 {
            return Err(invalid("Invalid code length"));
        }
    }
    let resolver = ConstantPoolResolver::new(class);
    for instruction in code {
        if instruction
            .max_locals_index()?
            .is_some_and(|index| index >= *max_locals)
        {
            return Err(invalid("Instruction local index exceeds max_locals"));
        }
        match instruction {
            Instruction::Ldc(i) => {
                super::handlers::misc::validate_ldc(class, u16::from(*i))?;
            }
            Instruction::Ldc_w(i) => {
                super::handlers::misc::validate_ldc(class, *i)?;
            }
            Instruction::Ldc2_w(i) => {
                super::handlers::misc::validate_ldc2_w(class, *i)?;
            }
            Instruction::Getfield(i)
            | Instruction::Getstatic(i)
            | Instruction::Putfield(i)
            | Instruction::Putstatic(i) => {
                resolver.resolve_field_ref_borrowed(*i)?;
            }
            Instruction::Invokedynamic(i) => {
                resolver.resolve_invoke_dynamic_borrowed(*i)?;
            }
            Instruction::Anewarray(i) => {
                if resolver
                    .resolve_class_borrowed(*i)?
                    .as_bytes()
                    .iter()
                    .copied()
                    .take_while(|b| *b == b'[')
                    .count()
                    >= 255
                {
                    return Err(invalid("anewarray exceeds 255 dimensions"));
                }
            }
            Instruction::Breakpoint
            | Instruction::Impdep1
            | Instruction::Impdep2
            | Instruction::Wide => return Err(invalid("Reserved opcode in class file")),
            _ => {}
        }
        let invocation = match instruction {
            Instruction::Invokevirtual(i) => Some((*i, false, false)),
            Instruction::Invokeinterface(i, _) => Some((*i, true, false)),
            Instruction::Invokestatic(i) | Instruction::Invokespecial(i) => {
                Some((*i, false, class.version.major() >= JAVA_8.major()))
            }
            _ => None,
        };
        if let Some((index, interface, either)) = invocation {
            let constant = class
                .constant_pool
                .try_get(index)
                .map_err(|e| VerifyError::VerifyError(e.to_string()))?;
            if !match constant {
                Constant::MethodRef { .. } => !interface,
                Constant::InterfaceMethodRef { .. } => interface || either,
                _ => false,
            } {
                return Err(invalid(
                    "Invocation has an invalid constant pool reference kind",
                ));
            }
            let (_, name, descriptor) = resolver.resolve_method_ref_borrowed(index)?;
            if name == CLASS_INITIALIZER_NAME
                || (name == CONSTRUCTOR_NAME
                    && !matches!(instruction, Instruction::Invokespecial(_)))
            {
                return Err(invalid("Illegal invocation of a special method"));
            }
            if !matches!(instruction, Instruction::Invokestatic(_)) {
                let info = FieldType::method_descriptor_info(descriptor)?;
                let slots = 1 + usize::from(info.parameter_slots);
                if slots > 255 {
                    return Err(invalid(
                        "Invocation parameters including receiver exceed 255 slots",
                    ));
                }
                if let Instruction::Invokeinterface(_, count) = instruction
                    && usize::from(*count) != slots
                {
                    return Err(invalid("invokeinterface count does not match descriptor"));
                }
            }
        }
        match instruction {
            Instruction::Instanceof(i) | Instruction::Checkcast(i) => {
                resolver.resolve_class_borrowed(*i)?;
            }
            Instruction::New(i)
                if resolver
                    .resolve_class_borrowed(*i)?
                    .as_bytes()
                    .starts_with(b"[") =>
            {
                return Err(invalid("new cannot allocate an array class"));
            }
            Instruction::Multianewarray(i, dimensions) => {
                let name = resolver.resolve_class_borrowed(*i)?;
                let rank = name
                    .as_bytes()
                    .iter()
                    .copied()
                    .take_while(|b| *b == b'[')
                    .count();
                if *dimensions == 0 || usize::from(*dimensions) > rank {
                    return Err(invalid("Invalid multianewarray dimensions"));
                }
            }
            Instruction::Jsr(_)
            | Instruction::Jsr_w(_)
            | Instruction::Ret(_)
            | Instruction::Ret_w(_)
                if class.version.major() >= JAVA_7.major() =>
            {
                return Err(invalid("jsr/ret require class file version below 51"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Validate contextual access to the member referenced by an instruction.
fn verify_member_access<C: crate::verifiers::context::VerificationContext>(
    class: &ClassFile<'_>,
    instruction: &Instruction,
    frame: &Frame,
    context: &C,
) -> Result<()> {
    if !context.checks_member_access() {
        return Ok(());
    }
    let resolver = ConstantPoolResolver::new(class);
    let member = match instruction {
        Instruction::Getfield(i)
        | Instruction::Putfield(i)
        | Instruction::Getstatic(i)
        | Instruction::Putstatic(i) => Some(resolver.resolve_field_ref_borrowed(*i)?),
        Instruction::Invokevirtual(i)
        | Instruction::Invokeinterface(i, _)
        | Instruction::Invokespecial(i)
        | Instruction::Invokestatic(i) => Some(resolver.resolve_method_ref_borrowed(*i)?),
        _ => None,
    };
    if let Some((owner, name, descriptor)) = member {
        let current = class.class_name()?;
        let object = match instruction {
            Instruction::Getfield(_) => Some(frame.peek()?),
            Instruction::Putfield(_) => {
                let parsed = FieldType::parse_field_descriptor_borrowed(descriptor)?;
                Some(frame.peek_at(if parsed.is_category2() { 2 } else { 1 })?)
            }
            Instruction::Invokevirtual(_)
            | Instruction::Invokeinterface(..)
            | Instruction::Invokespecial(_) => Some(receiver(frame, descriptor)?),
            _ => None,
        };
        let receiver_type = object.and_then(|ty| {
            if *ty == VerificationType::UninitializedThis {
                VerificationType::object(current).to_descriptor()
            } else {
                ty.to_descriptor()
            }
        });
        context.verify_member_access(&MemberAccess {
            current_class: current,
            owner,
            name,
            descriptor,
            receiver: receiver_type.as_deref(),
            instruction,
        })?;
    }
    Ok(())
}

/// Validate member access and constructor receiver identity before an instruction changes the frame.
pub(super) fn verify_state<C: crate::verifiers::context::VerificationContext>(
    class: &ClassFile<'_>,
    code: &[Instruction],
    code_info: &CodeInfo,
    instruction: &Instruction,
    frame: &Frame,
    context: &C,
) -> Result<()> {
    if context.checks_member_access() {
        verify_member_access(class, instruction, frame, context)?;
    }
    let resolver = ConstantPoolResolver::new(class);
    match instruction {
        Instruction::Invokespecial(index) => {
            let (owner, name, descriptor) = resolver.resolve_method_ref_borrowed(*index)?;
            if name == CONSTRUCTOR_NAME {
                match receiver(frame, descriptor)? {
                    VerificationType::Uninitialized(offset) => {
                        let Some(Instruction::New(class_index)) = code_info
                            .index_at(*offset)
                            .and_then(|index| code.get(index))
                        else {
                            return Err(invalid("Constructor receiver does not refer to new"));
                        };
                        if resolver.resolve_class_borrowed(*class_index)? != owner {
                            return Err(invalid(
                                "Constructor owner does not match allocated class",
                            ));
                        }
                    }
                    VerificationType::UninitializedThis => {
                        let current = class.class_name()?;
                        let matches_parent = class.super_class != 0
                            && resolver.resolve_class_borrowed(class.super_class)? == owner;
                        if owner != current && !matches_parent {
                            return Err(invalid(
                                "Constructor must initialize this or its direct superclass",
                            ));
                        }
                    }
                    _ => return Err(invalid("Constructor requires an uninitialized receiver")),
                }
            } else {
                let current = class.class_name()?;
                if !receiver(frame, descriptor)?.is_assignable_to_class(current, context)? {
                    return Err(invalid(
                        "invokespecial receiver must be assignable to the current class",
                    ));
                }
                let direct_interface = class.interfaces.iter().any(|index| {
                    resolver
                        .resolve_class_borrowed(*index)
                        .is_ok_and(|name| name == owner)
                });
                if owner != current && !direct_interface && !context.is_subclass(current, owner)? {
                    return Err(invalid(
                        "invokespecial owner must be the current class, a superclass, or a direct superinterface",
                    ));
                }
            }
        }
        Instruction::Putfield(index) => {
            let (owner, name, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
            let parsed = FieldType::parse_field_descriptor_borrowed(descriptor)?;
            let slots = if parsed.is_category2() { 2 } else { 1 };
            if *frame.peek_at(slots)? == VerificationType::UninitializedThis
                && (owner != class.class_name()?
                    || !class.fields.iter().any(|field| {
                        class
                            .constant_pool
                            .try_get_utf8(field.name_index)
                            .is_ok_and(|n| n == name)
                            && class
                                .constant_pool
                                .try_get_utf8(field.descriptor_index)
                                .is_ok_and(|d| d == descriptor)
                    }))
            {
                return Err(invalid(
                    "putfield on uninitialized this must name a field declared by this class",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Returns the receiver verification type that must be invalidated in exception handlers when
/// `instruction` is a constructor `invokespecial <init>` call.
pub(super) fn constructor_receiver_to_invalidate<'a>(
    class: &ClassFile<'_>,
    instruction: &Instruction,
    before: &'a Frame,
) -> Result<Option<&'a VerificationType>> {
    if let Instruction::Invokespecial(index) = instruction {
        let (_, name, descriptor) =
            ConstantPoolResolver::new(class).resolve_method_ref_borrowed(*index)?;
        if name == CONSTRUCTOR_NAME {
            return Ok(Some(receiver(before, descriptor)?));
        }
    }
    Ok(None)
}

/// A failed constructor call makes aliases of its receiver unusable in a handler.
///
/// For `Uninitialized(offset)` (`new`), replacing saved local aliases with `Top` matches
/// `HotSpot`'s pre/post-`<init>` check (only `Top` is assignable from both the uninitialized
/// allocation and the initialized class). For `UninitializedThis` (`super.<init>()` or
/// `this.<init>()`), replacing `UninitializedThis` with `Top` while retaining
/// `handler.this_uninitialized = true` enforces JVMS §4.10.1.6 / §4.10.1.9 and `OpenJDK`'s
/// JDK-7020118 / JDK-8050485 / JDK-8167104 (CVE-2017-3289) rules:
/// - In classfile version 51+ (`StackMapTable` type-checking), no stack map frame can satisfy
///   both pre-init (`uninitializedThis`, `flagThisUninit`) and post-init (`CurrentClass`,
///   `flagThisUninit`), rejecting `try` blocks around `super()`/`this()`.
/// - In classfile version 49/50 (type-inference verifier), handlers covering `super()`/`this()`
///   cannot use `this`, cannot re-invoke `<init>`, and cannot `return` normally, while
///   abruptly rethrowing (`athrow`) remains legal.
pub(super) fn invalidate_constructor_receiver(
    class: &ClassFile<'_>,
    code: &[Instruction],
    code_info: &CodeInfo,
    offset: u16,
    before: &Frame,
    handler: &mut Frame,
) -> Result<()> {
    if let Some(instruction) = code_info.index_at(offset).and_then(|index| code.get(index))
        && let Some(object) = constructor_receiver_to_invalidate(class, instruction, before)?
    {
        for local in &mut handler.locals {
            if local == object {
                *local = VerificationType::Top;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verifiers::bytecode::handlers::test_utils::MockContext;
    use crate::{BaseType, Field, FieldAccessFlags};

    fn class() -> Result<ClassFile<'static>> {
        let mut class = ClassFile::default();
        class.this_class = class.constant_pool.add_class("Test")?;
        class.super_class = class.constant_pool.add_class("Parent")?;
        Ok(class)
    }

    #[test]
    fn constructor_requires_an_allocation_receiver() -> Result<()> {
        let mut class = class()?;
        let constructor =
            class
                .constant_pool
                .add_method_ref(class.this_class, CONSTRUCTOR_NAME, "()V")?;
        let code = [
            Instruction::Sipush(1),
            Instruction::Pop,
            Instruction::New(class.this_class),
        ];
        let code_info = CodeInfo::from_code(&code)?;
        for (receiver, valid) in [
            (VerificationType::Uninitialized(4), true),
            (VerificationType::Uninitialized(0), false),
            (VerificationType::Uninitialized(1), false),
            (VerificationType::Uninitialized(2), false),
            (VerificationType::Uninitialized(3), false),
            (VerificationType::Uninitialized(5), false),
            (VerificationType::Uninitialized(7), false),
            (VerificationType::Null, false),
            (VerificationType::java_lang_object(), false),
        ] {
            let mut frame = Frame::new(0, 1);
            frame.push(receiver)?;
            let result = verify_state(
                &class,
                &code,
                &code_info,
                &Instruction::Invokespecial(constructor),
                &frame,
                &MockContext::PERMISSIVE,
            );
            assert_eq!(result.is_ok(), valid, "{result:?}");
        }
        Ok(())
    }

    #[test]
    fn constructor_receiver_is_below_category_two_arguments() -> Result<()> {
        let mut class = class()?;
        let constructor =
            class
                .constant_pool
                .add_method_ref(class.this_class, CONSTRUCTOR_NAME, "(JD)V")?;
        let mut frame = Frame::new(0, 5);
        frame.push(VerificationType::Uninitialized(0))?;
        frame.push_category2(VerificationType::Long)?;
        frame.push_category2(VerificationType::Double)?;
        verify_state(
            &class,
            &[Instruction::New(class.this_class)],
            &CodeInfo::from_code(&[Instruction::New(class.this_class)])?,
            &Instruction::Invokespecial(constructor),
            &frame,
            &MockContext::STRICT,
        )?;
        assert_eq!(frame.stack_depth(), 5);
        Ok(())
    }

    #[test]
    fn constructor_this_requires_own_class_or_direct_parent() -> Result<()> {
        for root in [false, true] {
            for (owner, valid) in [("Test", true), ("Parent", !root), ("Other", false)] {
                let mut class = class()?;
                if root {
                    class.super_class = 0;
                }
                let owner = class.constant_pool.add_class(owner)?;
                let constructor =
                    class
                        .constant_pool
                        .add_method_ref(owner, CONSTRUCTOR_NAME, "()V")?;
                let mut frame = Frame::new(0, 1);
                frame.push(VerificationType::UninitializedThis)?;
                let result = verify_state(
                    &class,
                    &[],
                    &CodeInfo::from_code(&[])?,
                    &Instruction::Invokespecial(constructor),
                    &frame,
                    &MockContext::PERMISSIVE,
                );
                assert_eq!(result.is_ok(), valid, "{result:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn uninitialized_this_putfield_requires_a_matching_declaration() -> Result<()> {
        for (descriptor, ty) in [("I", BaseType::Int), ("J", BaseType::Long)] {
            for (owner, name, declared_descriptor, valid) in [
                ("Test", "value", descriptor, true),
                ("Parent", "value", descriptor, false),
                ("Test", "other", descriptor, false),
                ("Test", "value", "F", false),
            ] {
                let mut class = class()?;
                class.fields.push(Field {
                    access_flags: FieldAccessFlags::PUBLIC,
                    name_index: class.constant_pool.add_utf8(name)?,
                    descriptor_index: class.constant_pool.add_utf8(declared_descriptor)?,
                    field_type: FieldType::parse(declared_descriptor)?,
                    attributes: vec![],
                });
                let owner = class.constant_pool.add_class(owner)?;
                let field = class
                    .constant_pool
                    .add_field_ref(owner, "value", descriptor)?;
                let mut frame = Frame::new(0, 3);
                frame.push(VerificationType::UninitializedThis)?;
                let value = VerificationType::from_field_type(&FieldType::Base(ty));
                if value.is_category2() {
                    frame.push_category2(value)?;
                } else {
                    frame.push(value)?;
                }
                let result = verify_state(
                    &class,
                    &[],
                    &CodeInfo::from_code(&[])?,
                    &Instruction::Putfield(field),
                    &frame,
                    &MockContext::PERMISSIVE,
                );
                assert_eq!(result.is_ok(), valid, "{result:?}");
            }
        }
        Ok(())
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_static_constraints_member_access_and_invokespecial_state() -> Result<()> {
        struct CheckingContext;
        impl crate::verifiers::context::VerificationContext for CheckingContext {
            fn is_subclass(&self, subclass: &JavaStr, superclass: &JavaStr) -> Result<bool> {
                Ok(subclass == superclass || (subclass == "Test" && superclass == "Parent"))
            }
            fn is_assignable(&self, target: &JavaStr, source: &JavaStr) -> Result<bool> {
                self.is_subclass(source, target)
            }
            fn common_superclass(
                &self,
                _class1: &JavaStr,
                _class2: &JavaStr,
            ) -> Result<crate::JavaString> {
                Ok(crate::JavaString::from("java/lang/Object"))
            }
            fn checks_member_access(&self) -> bool {
                true
            }
            fn verify_member_access(&self, _access: &MemberAccess<'_>) -> Result<()> {
                Ok(())
            }
        }

        let mut cf = class()?;
        cf.version = crate::Version::Java8 { minor: 0 };
        let iface_cls = cf.constant_pool.add_class("MyIface")?;
        cf.interfaces.push(iface_cls);
        let m_name = cf.constant_pool.add_utf8("m")?;
        let desc_void = cf.constant_pool.add_utf8("()V")?;
        let code_name = cf.constant_pool.add_utf8("Code")?;

        let make_method = |flags: MethodAccessFlags, attrs: Vec<Attribute>| Method {
            access_flags: flags,
            name_index: m_name,
            descriptor_index: desc_void,
            attributes: attrs,
        };
        let code_attr = |code: Vec<Instruction>, max_locals: u16| Attribute::Code {
            name_index: code_name,
            max_stack: 4,
            max_locals,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        };

        // Abstract method with Code attribute fails (lines 48-50)
        assert!(
            verify_static_with_code_info(
                &cf,
                &make_method(
                    MethodAccessFlags::ABSTRACT,
                    vec![code_attr(vec![Instruction::Return], 1)]
                ),
                None,
            )
            .is_err()
        );
        // Empty code with Some(code_info) and None (lines 60, 73)
        let empty_m = make_method(MethodAccessFlags::PUBLIC, vec![code_attr(Vec::new(), 1)]);
        let empty_info = CodeInfo::new(Vec::new(), 0);
        assert!(verify_static_with_code_info(&cf, &empty_m, Some(&empty_info)).is_err());
        assert!(verify_static_with_code_info(&cf, &empty_m, None).is_err());

        // Code > 65535 bytes with None (line 69)
        let huge_m = make_method(
            MethodAccessFlags::PUBLIC,
            vec![code_attr(vec![Instruction::Nop; 65536], 1)],
        );
        assert!(verify_static_with_code_info(&cf, &huge_m, None).is_err());

        // Local index >= max_locals (line 82)
        let bad_local = make_method(
            MethodAccessFlags::PUBLIC,
            vec![code_attr(
                vec![Instruction::Iload_3, Instruction::Return],
                2,
            )],
        );
        assert!(verify_static_with_code_info(&cf, &bad_local, None).is_err());

        // Anewarray >= 255 dims (line 113)
        let dims_255_cls = cf
            .constant_pool
            .add_class(format!("{}I", "[".repeat(255)))?;
        let bad_anew = make_method(
            MethodAccessFlags::PUBLIC,
            vec![code_attr(vec![Instruction::Anewarray(dims_255_cls)], 1)],
        );
        assert!(verify_static_with_code_info(&cf, &bad_anew, None).is_err());

        // Reserved opcode (line 119)
        let reserved = make_method(
            MethodAccessFlags::PUBLIC,
            vec![code_attr(vec![Instruction::Breakpoint], 1)],
        );
        assert!(verify_static_with_code_info(&cf, &reserved, None).is_err());

        // Invalid CP index in invokevirtual (line 134), wrong ref kind in invokeinterface (line 138),
        // illegal <clinit>/<init> invocation (line 149), invokeinterface count mismatch (line 162), jsr on Java 8 (line 196)
        let mref = cf.constant_pool.add_method_ref(cf.this_class, "m", "()V")?;
        let clinit_ref = cf
            .constant_pool
            .add_method_ref(cf.this_class, "<clinit>", "()V")?;
        let imref = cf
            .constant_pool
            .add_interface_method_ref(iface_cls, "im", "(I)V")?;
        for instr in [
            Instruction::Invokevirtual(999),
            Instruction::Invokeinterface(mref, 1),
            Instruction::Invokestatic(clinit_ref),
            Instruction::Invokeinterface(imref, 5),
            Instruction::Jsr(0),
        ] {
            let m = make_method(MethodAccessFlags::PUBLIC, vec![code_attr(vec![instr], 1)]);
            assert!(verify_static_with_code_info(&cf, &m, None).is_err());
        }

        // verify_state with member access enabled (CheckingContext) + non-<init> invokespecial
        let long_field = cf.constant_pool.add_field_ref(cf.this_class, "f", "J")?;
        let mut frame = Frame::new(2, 5);
        frame.push(VerificationType::object("Test"))?;
        frame.push_category2(VerificationType::Long)?;
        verify_state(
            &cf,
            &[],
            &empty_info,
            &Instruction::Putfield(long_field),
            &frame,
            &CheckingContext,
        )?;

        // Non-<init> invokespecial: valid self/parent/direct-interface, invalid receiver, invalid unrelated owner
        let parent_m = cf
            .constant_pool
            .add_method_ref(cf.super_class, "p", "()V")?;
        let other_cls = cf.constant_pool.add_class("Other")?;
        let other_m = cf.constant_pool.add_method_ref(other_cls, "o", "()V")?;
        let mut f_ok = Frame::new(1, 2);
        f_ok.push(VerificationType::object("Test"))?;
        verify_state(
            &cf,
            &[],
            &empty_info,
            &Instruction::Invokespecial(mref),
            &f_ok,
            &CheckingContext,
        )?;
        verify_state(
            &cf,
            &[],
            &empty_info,
            &Instruction::Invokespecial(parent_m),
            &f_ok,
            &CheckingContext,
        )?;
        assert!(
            verify_state(
                &cf,
                &[],
                &empty_info,
                &Instruction::Invokespecial(other_m),
                &f_ok,
                &CheckingContext
            )
            .is_err()
        );

        let mut f_bad = Frame::new(1, 2);
        f_bad.push(VerificationType::object("Other"))?;
        assert!(
            verify_state(
                &cf,
                &[],
                &empty_info,
                &Instruction::Invokespecial(mref),
                &f_bad,
                &CheckingContext
            )
            .is_err()
        );

        // invalidate_constructor_receiver replaces matching local alias with Top
        let ctor_ref = cf
            .constant_pool
            .add_method_ref(cf.this_class, CONSTRUCTOR_NAME, "()V")?;
        let ctor_code = [Instruction::Invokespecial(ctor_ref)];
        let ctor_info = CodeInfo::from_code(&ctor_code)?;
        let mut before = Frame::new(2, 2);
        before.set_local(0, VerificationType::UninitializedThis)?;
        before.push(VerificationType::UninitializedThis)?;
        let mut handler = before.clone();
        invalidate_constructor_receiver(&cf, &ctor_code, &ctor_info, 0, &before, &mut handler)?;
        assert_eq!(*handler.get_local(0)?, VerificationType::Top);

        Ok(())
    }
}
