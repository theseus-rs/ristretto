//! # Miscellaneous Instruction Handlers
//!
//! Handles verification of miscellaneous instructions:
//! - `nop` - no operation
//! - `monitorenter`, `monitorexit` - synchronization
//! - Constants: `aconst_null`, `iconst_*`, `lconst_*`, `fconst_*`, `dconst_*`
//! - `bipush`, `sipush` - push byte/short
//! - `ldc`, `ldc_w`, `ldc2_w` - load constant
//!
//! # References
//!
//! - [JVMS §6.5 - Instructions](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5)

use crate::JAVA_5;

use crate::attributes::Instruction;
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::{ClassName, VerificationType};
use crate::verifiers::error::{Result, VerifyError};

/// Handles `nop` - no operation.
///
/// # Errors
///
/// This function never returns an error.
///
/// # References
///
/// - [JVMS §6.5.nop](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.nop)
#[expect(clippy::unnecessary_wraps)]
#[inline]
pub fn handle_nop() -> Result<()> {
    Ok(())
}

/// Handles `aconst_null` - push null reference.
///
/// Stack: ... -> ..., null
///
/// # Errors
///
/// Returns an error if stack overflow occurs.
///
/// # References
///
/// - [JVMS §6.5.aconst_null](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aconst_null)
pub fn handle_aconst_null(frame: &mut Frame) -> Result<()> {
    frame.push(VerificationType::Null)
}

/// Handles `iconst_*` instructions; push int constant.
///
/// Stack: ... -> ..., value
///
/// # Errors
///
/// Returns an error if stack overflow occurs.
///
/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
pub fn handle_iconst(frame: &mut Frame) -> Result<()> {
    frame.push(VerificationType::Integer)
}

/// Handles `lconst_*` instructions; push long constant.
///
/// Stack: ... -> ..., value
///
/// # Errors
///
/// Returns an error if stack overflow occurs.
///
/// # References
///
/// - [JVMS §6.5.lconst_l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lconst_l)
pub fn handle_lconst(frame: &mut Frame) -> Result<()> {
    frame.push_category2(VerificationType::Long)
}

/// Handles `fconst_*` instructions; push float constant.
///
/// # Errors
///
/// Returns an error if stack overflow occurs.
///
/// # References
///
/// - [JVMS §6.5.fconst_f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fconst_f)
pub fn handle_fconst(frame: &mut Frame) -> Result<()> {
    frame.push(VerificationType::Float)
}

/// Handles `dconst_*` instructions; push double constant.
///
/// # Errors
///
/// Returns an error if stack overflow occurs.
///
/// # References
///
/// - [JVMS §6.5.dconst_d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dconst_d)
pub fn handle_dconst(frame: &mut Frame) -> Result<()> {
    frame.push_category2(VerificationType::Double)
}

/// Handles `bipush` and `sipush` - push byte/short as int.
///
/// # Errors
///
/// Returns an error if stack overflow occurs.
///
/// # References
///
/// - [JVMS §6.5.bipush](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.bipush)
/// - [JVMS §6.5.sipush](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.sipush)
pub fn handle_push_int(frame: &mut Frame) -> Result<()> {
    frame.push(VerificationType::Integer)
}

/// Handles `ldc` and `ldc_w` - load constant from pool.
///
/// # Errors
///
/// Returns an error if the constant pool index is invalid.
///
/// # References
///
/// - [JVMS §6.5.ldc](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc)
/// - [JVMS§6.5.ldc_w](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc_w)
pub fn handle_ldc(frame: &mut Frame, class_file: &ClassFile<'_>, index: u16) -> Result<()> {
    let ty = ldc_type(class_file, index)?;
    frame.push(ty)
}

pub(crate) fn validate_ldc(class_file: &ClassFile<'_>, index: u16) -> Result<()> {
    let Some(constant) = class_file.constant_pool.get(index) else {
        return Err(VerifyError::InvalidConstantPoolIndex(index));
    };

    match constant {
        Constant::Integer(_)
        | Constant::Float(_)
        | Constant::String(_)
        | Constant::MethodHandle { .. }
        | Constant::MethodType { .. } => Ok(()),
        Constant::Class(_) if class_file.version.major() >= JAVA_5.major() => Ok(()),
        Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let parsed = dynamic_parsed_field(class_file, *name_and_type_index)?;
            if parsed.is_category2() {
                return Err(VerifyError::VerifyError(
                    "ldc cannot load a category 2 dynamic constant".to_string(),
                ));
            }
            Ok(())
        }
        _ => Err(VerifyError::VerifyError(format!(
            "ldc: unsupported constant type at index {index}"
        ))),
    }
}

pub(crate) fn ldc_type(class_file: &ClassFile<'_>, index: u16) -> Result<VerificationType> {
    let Some(constant) = class_file.constant_pool.get(index) else {
        return Err(VerifyError::InvalidConstantPoolIndex(index));
    };

    match constant {
        Constant::Integer(_) => Ok(VerificationType::Integer),
        Constant::Float(_) => Ok(VerificationType::Float),
        Constant::String(_) => Ok(VerificationType::java_lang_string()),
        Constant::Class(_) if class_file.version.major() >= JAVA_5.major() => {
            Ok(VerificationType::java_lang_class())
        }
        Constant::MethodHandle { .. } => Ok(VerificationType::Object(ClassName::method_handle())),
        Constant::MethodType { .. } => Ok(VerificationType::Object(ClassName::method_type())),
        Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let parsed = dynamic_parsed_field(class_file, *name_and_type_index)?;
            if parsed.is_category2() {
                return Err(VerifyError::VerifyError(
                    "ldc cannot load a category 2 dynamic constant".to_string(),
                ));
            }
            VerificationType::from_parsed_field(parsed)
        }
        _ => Err(VerifyError::VerifyError(format!(
            "ldc: unsupported constant type at index {index}"
        ))),
    }
}

/// Handles `ldc2_w` - load long or double constant from pool.
///
/// # Errors
///
/// Returns an error if the constant pool index is invalid.
///
/// # References
///
/// - [JVMS §6.5.ldc2_w](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc2_w)
pub fn handle_ldc2_w(frame: &mut Frame, class_file: &ClassFile<'_>, index: u16) -> Result<()> {
    let ty = ldc2_w_type(class_file, index)?;
    frame.push_category2(ty)
}

pub(crate) fn validate_ldc2_w(class_file: &ClassFile<'_>, index: u16) -> Result<()> {
    let Some(constant) = class_file.constant_pool.get(index) else {
        return Err(VerifyError::InvalidConstantPoolIndex(index));
    };

    match constant {
        Constant::Long(_) | Constant::Double(_) => Ok(()),
        Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let parsed = dynamic_parsed_field(class_file, *name_and_type_index)?;
            if !parsed.is_category2() {
                return Err(VerifyError::VerifyError(
                    "ldc2_w requires a category 2 dynamic constant".to_string(),
                ));
            }
            Ok(())
        }
        _ => Err(VerifyError::VerifyError(format!(
            "ldc2_w: expected long or double constant at index {index}"
        ))),
    }
}

pub(crate) fn ldc2_w_type(class_file: &ClassFile<'_>, index: u16) -> Result<VerificationType> {
    let Some(constant) = class_file.constant_pool.get(index) else {
        return Err(VerifyError::InvalidConstantPoolIndex(index));
    };

    match constant {
        Constant::Long(_) => Ok(VerificationType::Long),
        Constant::Double(_) => Ok(VerificationType::Double),
        Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let parsed = dynamic_parsed_field(class_file, *name_and_type_index)?;
            if !parsed.is_category2() {
                return Err(VerifyError::VerifyError(
                    "ldc2_w requires a category 2 dynamic constant".to_string(),
                ));
            }
            VerificationType::from_parsed_field(parsed)
        }
        _ => Err(VerifyError::VerifyError(format!(
            "ldc2_w: expected long or double constant at index {index}"
        ))),
    }
}

fn dynamic_parsed_field<'a>(
    class_file: &'a ClassFile<'a>,
    index: u16,
) -> Result<crate::field_type::ParsedField<'a>> {
    let (_, descriptor) = class_file.constant_pool.try_get_name_and_type(index)?;
    let descriptor = class_file.constant_pool.try_get_utf8(*descriptor)?;
    Ok(crate::FieldType::parse_field_descriptor_borrowed(
        descriptor,
    )?)
}

/// Handles `monitorenter` - enter monitor.
///
/// Stack: ..., objectref -> ...
///
/// # Errors
///
/// Returns an error if the operand is not a reference type.
///
/// # References
///
/// - [JVMS §6.5.monitorenter](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.monitorenter)
pub fn handle_monitorenter(frame: &mut Frame) -> Result<()> {
    let objectref = frame.pop()?;
    if !objectref.is_reference() {
        return Err(VerifyError::VerifyError(format!(
            "monitorenter: expected reference, got {objectref}"
        )));
    }
    Ok(())
}

/// Handles `monitorexit` - exit monitor.
///
/// Stack: ..., objectref -> ...
///
/// # Errors
///
/// Returns an error if the operand is not a reference type.
///
/// # References
///
/// - [JVMS §6.5.monitorexit](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.monitorexit)
pub fn handle_monitorexit(frame: &mut Frame) -> Result<()> {
    let objectref = frame.pop()?;
    if !objectref.is_reference() {
        return Err(VerifyError::VerifyError(format!(
            "monitorexit: expected reference, got {objectref}"
        )));
    }
    Ok(())
}

/// Handles `wide` prefix.
///
/// The wide instruction modifies the next instruction to use a 16-bit index.
/// In our representation, wide variants are separate instructions (e.g., `iload_w`).
///
/// # Errors
///
/// This function never returns an error.
///
/// # References
///
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[expect(clippy::unnecessary_wraps)]
pub fn handle_wide() -> Result<()> {
    // Wide is handled by the instruction representation
    // (e.g., Iload_w instead of Wide + Iload)
    Ok(())
}

/// Handles reserved instructions (breakpoint, impdep1, impdep2).
///
/// These are implementation-dependent and generally not allowed.
///
/// # Errors
///
/// Returns an error for implementation-dependent instructions.
pub fn handle_reserved(instruction: &Instruction) -> Result<()> {
    match instruction {
        Instruction::Breakpoint => {
            // Breakpoint is for debuggers; typically a no-op for verification
            Ok(())
        }
        Instruction::Impdep1 | Instruction::Impdep2 => {
            // Implementation-dependent; reject
            Err(VerifyError::VerifyError(
                "Implementation-dependent instructions are not allowed".to_string(),
            ))
        }
        _ => Ok(()),
    }
}

/// Dispatches miscellaneous instructions.
///
/// # Errors
///
/// Returns an error if the instruction verification fails.
pub fn dispatch_misc(
    instruction: &Instruction,
    frame: &mut Frame,
    class_file: &ClassFile<'_>,
) -> Result<bool> {
    match instruction {
        // No-op
        Instruction::Nop => handle_nop()?,

        // Null constant
        Instruction::Aconst_null => handle_aconst_null(frame)?,

        // Integer constants
        Instruction::Iconst_m1
        | Instruction::Iconst_0
        | Instruction::Iconst_1
        | Instruction::Iconst_2
        | Instruction::Iconst_3
        | Instruction::Iconst_4
        | Instruction::Iconst_5 => handle_iconst(frame)?,

        // Long constants
        Instruction::Lconst_0 | Instruction::Lconst_1 => handle_lconst(frame)?,

        // Float constants
        Instruction::Fconst_0 | Instruction::Fconst_1 | Instruction::Fconst_2 => {
            handle_fconst(frame)?;
        }

        // Double constants
        Instruction::Dconst_0 | Instruction::Dconst_1 => handle_dconst(frame)?,

        // Push byte/short
        Instruction::Bipush(_) | Instruction::Sipush(_) => handle_push_int(frame)?,

        // Load constant
        Instruction::Ldc(index) => handle_ldc(frame, class_file, u16::from(*index))?,
        Instruction::Ldc_w(index) => handle_ldc(frame, class_file, *index)?,
        Instruction::Ldc2_w(index) => handle_ldc2_w(frame, class_file, *index)?,

        // Monitor operations
        Instruction::Monitorenter => handle_monitorenter(frame)?,
        Instruction::Monitorexit => handle_monitorexit(frame)?,

        // Wide prefix
        Instruction::Wide => handle_wide()?,

        // Reserved
        Instruction::Breakpoint | Instruction::Impdep1 | Instruction::Impdep2 => {
            handle_reserved(instruction)?;
        }

        // Not a misc instruction
        _ => return Ok(false),
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Version;
    use crate::constant_pool::ConstantPool;

    fn create_test_class_file() -> ClassFile<'static> {
        let mut constant_pool = ConstantPool::default();
        // Index 1: Utf8 "Test"
        constant_pool.add(Constant::utf8("Test")).unwrap();
        // Index 2: Class(1)
        constant_pool.add(Constant::Class(1)).unwrap();
        // Index 3: Integer(42)
        constant_pool.add(Constant::Integer(42)).unwrap();
        // Index 4: Float(3.14)
        constant_pool
            .add(Constant::Float(std::f32::consts::PI))
            .unwrap();
        // Index 5-6: Long(100); takes 2 slots
        constant_pool.add(Constant::Long(100)).unwrap();
        // Index 7-8: Double(2.718); takes 2 slots
        constant_pool
            .add(Constant::Double(std::f64::consts::E))
            .unwrap();
        // Index 9: Utf8 "Hello"
        constant_pool.add(Constant::utf8("Hello")).unwrap();
        // Index 10: String(9); references Utf8 at index 9
        constant_pool.add(Constant::String(9)).unwrap();

        ClassFile {
            version: Version::Java8 { minor: 0 },
            constant_pool,
            access_flags: crate::ClassAccessFlags::PUBLIC,
            this_class: 2,
            super_class: 0,
            interfaces: vec![],
            fields: vec![],
            methods: vec![],
            attributes: vec![],
            code_source_url: None,
        }
    }

    #[test]
    fn test_nop_success() {
        assert!(handle_nop().is_ok());
    }

    #[test]
    fn test_aconst_null_success() {
        let mut frame = Frame::new(5, 10);
        handle_aconst_null(&mut frame).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::Null);
    }

    #[test]
    fn test_iconst_success() {
        let mut frame = Frame::new(5, 10);
        handle_iconst(&mut frame).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
    }

    #[test]
    fn test_lconst_success() {
        let mut frame = Frame::new(5, 10);
        handle_lconst(&mut frame).unwrap();
        assert_eq!(frame.stack_depth(), 2);
    }

    #[test]
    fn test_fconst_success() {
        let mut frame = Frame::new(5, 10);
        handle_fconst(&mut frame).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::Float);
    }

    #[test]
    fn test_dconst_success() {
        let mut frame = Frame::new(5, 10);
        handle_dconst(&mut frame).unwrap();
        assert_eq!(frame.stack_depth(), 2);
    }

    #[test]
    fn test_push_int_success() {
        let mut frame = Frame::new(5, 10);
        handle_push_int(&mut frame).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
    }

    #[test]
    fn test_ldc_integer_success() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        handle_ldc(&mut frame, &class_file, 3).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
    }

    #[test]
    fn test_ldc_float_success() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        handle_ldc(&mut frame, &class_file, 4).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::Float);
    }

    #[test]
    fn test_ldc_string_success() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        handle_ldc(&mut frame, &class_file, 10).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::java_lang_string());
    }

    #[test]
    fn test_ldc_class_success() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        handle_ldc(&mut frame, &class_file, 2).unwrap();
        assert_eq!(*frame.peek().unwrap(), VerificationType::java_lang_class());
    }

    #[test]
    fn test_ldc_invalid_index_fails() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let result = handle_ldc(&mut frame, &class_file, 999);
        assert!(result.is_err());
    }

    #[test]
    fn test_ldc_long_not_allowed_fails() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        // Long at index 5; should fail for ldc (use ldc2_w instead)
        let result = handle_ldc(&mut frame, &class_file, 5);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("unsupported constant type")
        );
    }

    #[test]
    fn test_ldc2_w_long_success() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        // Long is at index 5
        handle_ldc2_w(&mut frame, &class_file, 5).unwrap();
        assert_eq!(frame.stack_depth(), 2);
    }

    #[test]
    fn test_ldc2_w_double_success() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        // Double is at index 7
        handle_ldc2_w(&mut frame, &class_file, 7).unwrap();
        assert_eq!(frame.stack_depth(), 2);
    }

    #[test]
    fn test_ldc2_w_invalid_index_fails() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let result = handle_ldc2_w(&mut frame, &class_file, 999);
        assert!(result.is_err());
    }

    #[test]
    fn test_ldc2_w_integer_not_allowed_fails() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        // Integer at index 3; should fail for ldc2_w (use ldc instead)
        let result = handle_ldc2_w(&mut frame, &class_file, 3);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("expected long or double")
        );
    }

    #[test]
    fn test_ldc_method_handle_method_type_and_dynamic() {
        let mut constant_pool = ConstantPool::default();
        let method_name = constant_pool.add(Constant::utf8("method")).unwrap();
        let descriptor = constant_pool.add(Constant::utf8("()V")).unwrap();
        let name_and_type = constant_pool
            .add(Constant::NameAndType {
                name_index: method_name,
                descriptor_index: descriptor,
            })
            .unwrap();
        let method_type = constant_pool.add(Constant::MethodType(descriptor)).unwrap();
        let method_handle = constant_pool
            .add(Constant::MethodHandle {
                reference_kind: crate::ReferenceKind::InvokeStatic,
                reference_index: name_and_type,
            })
            .unwrap();
        let name_and_type = constant_pool.add_name_and_type("value", "I").unwrap();
        let dynamic = constant_pool
            .add(Constant::Dynamic {
                bootstrap_method_attr_index: 0,
                name_and_type_index: name_and_type,
            })
            .unwrap();
        let class_file = ClassFile {
            constant_pool,
            ..Default::default()
        };

        let mut frame = Frame::new(5, 10);
        handle_ldc(&mut frame, &class_file, method_handle).unwrap();
        assert_eq!(
            frame.pop().unwrap(),
            VerificationType::object("java/lang/invoke/MethodHandle")
        );

        handle_ldc(&mut frame, &class_file, method_type).unwrap();
        assert_eq!(
            frame.pop().unwrap(),
            VerificationType::object("java/lang/invoke/MethodType")
        );

        handle_ldc(&mut frame, &class_file, dynamic).unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);
    }

    #[test]
    fn test_monitorenter_success() {
        let mut frame = Frame::new(5, 10);
        frame.push(VerificationType::java_lang_object()).unwrap();

        handle_monitorenter(&mut frame).unwrap();
        assert!(frame.is_stack_empty());
    }

    #[test]
    fn test_monitorenter_null_success() {
        let mut frame = Frame::new(5, 10);
        frame.push(VerificationType::Null).unwrap();

        handle_monitorenter(&mut frame).unwrap();
        assert!(frame.is_stack_empty());
    }

    #[test]
    fn test_monitorenter_non_reference_fails() {
        let mut frame = Frame::new(5, 10);
        frame.push(VerificationType::Integer).unwrap();

        let result = handle_monitorenter(&mut frame);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("expected reference")
        );
    }

    #[test]
    fn test_monitorexit_success() {
        let mut frame = Frame::new(5, 10);
        frame.push(VerificationType::java_lang_object()).unwrap();

        handle_monitorexit(&mut frame).unwrap();
        assert!(frame.is_stack_empty());
    }

    #[test]
    fn test_monitorexit_non_reference_fails() {
        let mut frame = Frame::new(5, 10);
        frame.push(VerificationType::Integer).unwrap();

        let result = handle_monitorexit(&mut frame);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("expected reference")
        );
    }

    #[test]
    fn test_wide_success() {
        assert!(handle_wide().is_ok());
    }

    #[test]
    fn test_reserved_breakpoint_success() {
        assert!(handle_reserved(&Instruction::Breakpoint).is_ok());
        assert!(handle_reserved(&Instruction::Iadd).is_ok());
    }

    #[test]
    fn test_reserved_impdep1_fails() {
        let result = handle_reserved(&Instruction::Impdep1);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Implementation-dependent")
        );
    }

    #[test]
    fn test_reserved_impdep2_fails() {
        let result = handle_reserved(&Instruction::Impdep2);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Implementation-dependent")
        );
    }

    #[test]
    fn test_dispatch_nop() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Nop, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_aconst_null() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Aconst_null, &mut frame, &class_file).unwrap();
        assert!(handled);
        assert_eq!(*frame.peek().unwrap(), VerificationType::Null);
    }

    #[test]
    fn test_dispatch_iconst() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Iconst_0, &mut frame, &class_file).unwrap();
        assert!(handled);
        assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
    }

    #[test]
    fn test_dispatch_lconst() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Lconst_0, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_fconst() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Fconst_0, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_dconst() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Dconst_0, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_bipush() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Bipush(42), &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_sipush() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Sipush(1000), &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_ldc() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Ldc(3), &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_ldc_w() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Ldc_w(3), &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_ldc2_w() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Ldc2_w(5), &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_monitorenter() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);
        frame.push(VerificationType::java_lang_object()).unwrap();

        let handled = dispatch_misc(&Instruction::Monitorenter, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_monitorexit() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);
        frame.push(VerificationType::java_lang_object()).unwrap();

        let handled = dispatch_misc(&Instruction::Monitorexit, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_wide() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Wide, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_breakpoint() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Breakpoint, &mut frame, &class_file).unwrap();
        assert!(handled);
    }

    #[test]
    fn test_dispatch_impdep1_fails() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let result = dispatch_misc(&Instruction::Impdep1, &mut frame, &class_file);
        assert!(result.is_err());
    }

    #[test]
    fn test_dispatch_non_misc() {
        let class_file = create_test_class_file();
        let mut frame = Frame::new(5, 10);

        let handled = dispatch_misc(&Instruction::Iadd, &mut frame, &class_file).unwrap();
        assert!(!handled);
    }

    #[test]
    fn test_validate_and_type_ldc_and_ldc2_w_dynamic_and_errors() {
        let mut cf = create_test_class_file();
        let dyn_int = cf.constant_pool.add_dynamic(0, "c1", "I").unwrap();
        let dyn_long = cf.constant_pool.add_dynamic(0, "c2", "J").unwrap();
        let int_idx = cf.constant_pool.add_integer(42).unwrap();
        let long_idx = cf.constant_pool.add_long(42).unwrap();

        // validate_ldc
        assert!(validate_ldc(&cf, 999).is_err());
        assert!(validate_ldc(&cf, dyn_int).is_ok());
        assert!(validate_ldc(&cf, dyn_long).is_err());
        assert!(validate_ldc(&cf, long_idx).is_err());

        // ldc_type with category-2 dynamic fails
        assert!(ldc_type(&cf, dyn_long).is_err());

        // validate_ldc2_w
        assert!(validate_ldc2_w(&cf, 999).is_err());
        assert!(validate_ldc2_w(&cf, long_idx).is_ok());
        assert!(validate_ldc2_w(&cf, dyn_long).is_ok());
        assert!(validate_ldc2_w(&cf, dyn_int).is_err());
        assert!(validate_ldc2_w(&cf, int_idx).is_err());

        // ldc2_w_type with category-2 dynamic succeeds and category-1 dynamic fails
        assert_eq!(ldc2_w_type(&cf, dyn_long).unwrap(), VerificationType::Long);
        assert!(ldc2_w_type(&cf, dyn_int).is_err());
    }
}
