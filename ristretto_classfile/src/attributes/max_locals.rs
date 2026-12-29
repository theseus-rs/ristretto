use crate::attributes::Instruction;
use crate::{ConstantPool, Error, FieldType, Method, MethodAccessFlags, Result};

mod metadata;

/// Trait for calculating the maximum number of local variables needed by a method.
///
/// The `max_locals` value is a crucial part of a method's `Code` attribute. It specifies the
/// number values required in the local variable array of the method's stack frame.
///
/// This count includes:
///
/// 1.  The `this` reference for instance (non-static) methods (occupies slot `0`).
/// 2.  All method parameters. `long` and `double` parameters each occupy two slots;
///     all other types occupy one slot.
/// 3.  Any additional local variables declared and used within the method body.
///     Again, `long` and `double` types will use two slots.
/// 4.  Local slots required by retained stack maps, local-variable debug tables,
///     and local-variable type annotations in the method's `Code` attributes.
///
/// The JVM uses `max_locals` to determine the size of the local variable array when a new
/// stack frame is created for a method invocation.
///
/// # Calculation Logic
///
/// The calculation proceeds as follows:
/// - Initialize `max_locals` to 1 if it's an instance method (for `this`), or 0 if static.
/// - Add the number of slots required for method parameters based on their types.
/// - Iterate through all instructions in the method's code:
///   - If an instruction accesses a local variable (e.g., `iload`, `istore`, `lload`, `lstore`, `iinc`),
///     determine the highest local variable index it uses.
///   - Update `max_locals` if this instruction uses a higher index than currently recorded.
///     For `long` and `double` types use `index` and `index + 1`.
/// - Include local slots described by retained `StackMapTable`, `LocalVariableTable`,
///   `LocalVariableTypeTable`, and local-variable type annotations.
///
/// # Examples
///
/// ```rust
/// use ristretto_classfile::{ConstantPool, Method, MethodAccessFlags};
/// use ristretto_classfile::attributes::{Instruction, MaxLocals};
/// use std::collections::HashMap;
///
/// // Create a constant pool and add a method descriptor for a method like:
/// // public void exampleMethod(int p1, long p2)
/// let mut constant_pool = ConstantPool::new();
/// let descriptor_index = constant_pool.add_utf8("(IJ)V")?;
///
/// // Define an instance method (non-static)
/// let method = Method {
///     access_flags: MethodAccessFlags::PUBLIC,
///     name_index: constant_pool.add_utf8("exampleMethod")?,
///     descriptor_index,
///     attributes: vec![], // Code attribute would normally be here
/// };
///
/// // Instructions for the method body:
/// // Assume 'this' is at slot 0.
/// // int p1 is at slot 1.
/// // long p2 is at slots 2 and 3.
/// let instructions = [
///     Instruction::Iload_1,     // Load p1 (uses slot 1)
///     Instruction::Lload_2,     // Load p2 (uses slots 2, 3)
///     Instruction::Iconst_5,    // Push 5
///     Instruction::Istore(4),   // Store into new local variable at slot 4
///     Instruction::Lconst_1,
///     Instruction::Lstore(5),   // Store into new long local variable at slots 5, 6
///     Instruction::Return,
/// ];
///
/// // Calculate max locals
/// // Slot 0: this
/// // Slot 1: p1 (int)
/// // Slots 2, 3: p2 (long)
/// // Slot 4: istore(4); int
/// // Slots 5, 6: lstore(5); long
/// // Highest index used is 6. So, max_locals should be 7 (0-6).
/// let max_locals_val = instructions.max_locals(&constant_pool, &method)?;
/// assert_eq!(max_locals_val, 7);
/// # Ok::<(), ristretto_classfile::Error>(())
/// ```
///
/// # References
///
/// - [JVMS §2.6.1](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.6.1)
/// - [JVMS §4.7.3](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.3)
pub trait MaxLocals {
    /// Calculates the maximum number of local variable slots required by the method's code.
    ///
    /// This value accounts for the `this` reference (for instance methods), method parameters,
    /// local variables used by the instructions, and retained code metadata.
    /// `long` and `double` types are correctly handled as occupying two local variable slots.
    /// This sizes the local array; it does not perform full bytecode or metadata verification.
    ///
    /// # Arguments
    ///
    /// * `constant_pool`: A reference to the `ConstantPool` of the class file, used to parse
    ///   the method descriptor for parameter types.
    /// * `method`: A reference to the `Method` structure, used to access its access flags
    ///   (to determine if it's static), its descriptor index, and nested `Code` attributes.
    ///   The previous `max_locals` value and previous instructions are not used.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The method descriptor index in the `method` is invalid or does not point to a
    ///   `CONSTANT_Utf8_info` in the `constant_pool`.
    /// - Parsing a method or local-variable descriptor fails, or parameters including
    ///   `this` exceed the JVM limit of 255 slots.
    /// - A retained stack map has an invalid frame kind or local-entry count.
    /// - Any instruction's `max_locals_index()` method returns an error (e.g., type conversion).
    /// - The calculated `max_locals` value would exceed `u16::MAX`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{ConstantPool, Method, MethodAccessFlags};
    /// use ristretto_classfile::attributes::{Instruction, MaxLocals};
    /// use std::collections::HashMap;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let descriptor_idx = constant_pool.add_utf8("(Ljava/lang/String;I)V")?;
    ///
    /// let instance_method = Method {
    ///     access_flags: MethodAccessFlags::PUBLIC,
    ///     name_index: constant_pool.add_utf8("myMethod")?,
    ///     descriptor_index: descriptor_idx,
    ///     attributes: vec![],
    /// };
    ///
    /// // `this` (slot 0), String (slot 1), int (slot 2)
    /// // Instructions use up to slot 3 for an additional int.
    /// let instructions = [Instruction::Aload_1, Instruction::Iload_2, Instruction::Istore(3)];
    /// // Max index used by params: 0 (this) + 1 (String) + 1 (int) = 3 slots (0,1,2)
    /// // Max index by instructions: istore(3) uses slot 3.
    /// // So, total slots needed = 4 (indices 0, 1, 2, 3)
    /// assert_eq!(instructions.max_locals(&constant_pool, &instance_method)?, 4);
    ///
    /// let static_method = Method {
    ///     access_flags: MethodAccessFlags::STATIC | MethodAccessFlags::PUBLIC,
    ///     name_index: constant_pool.add_utf8("staticMethod")?,
    ///     descriptor_index: descriptor_idx,
    ///     attributes: vec![],
    /// };
    /// // String (slot 0), int (slot 1)
    /// // Instructions use up to slot 2 for an additional int.
    /// let static_instructions = [Instruction::Aload_0, Instruction::Iload_1, Instruction::Istore(2)];
    /// // Max index used by params: 1 (String) + 1 (int) = 2 slots (0,1)
    /// // Max index by instructions: istore(2) uses slot 2.
    /// // So, total slots needed = 3 (indices 0, 1, 2)
    /// assert_eq!(static_instructions.max_locals(&constant_pool, &static_method)?, 3);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    fn max_locals(&self, constant_pool: &ConstantPool<'_>, method: &Method) -> Result<u16>;
}

impl MaxLocals for [Instruction] {
    fn max_locals(&self, constant_pool: &ConstantPool<'_>, method: &Method) -> Result<u16> {
        let method_descriptor = constant_pool.try_get_utf8(method.descriptor_index)?;
        let is_static = method.access_flags.contains(MethodAccessFlags::STATIC);
        let has_code_attrs = method
            .attributes
            .iter()
            .any(|attr| matches!(attr, crate::attributes::Attribute::Code { attributes, .. } if !attributes.is_empty()));

        let mut max_locals = if has_code_attrs {
            // Keep verification entries separate: chop frames remove entries, and
            // a long/double entry occupies two local slots.
            let mut initial_locals = Vec::new();
            if !is_static {
                initial_locals.push(1u8);
            }
            let (param_slots, _) =
                FieldType::scan_method_descriptor_borrowed(method_descriptor, |field| {
                    initial_locals.push(if field.is_category2() { 2 } else { 1 });
                })?;
            let param_total = u16::from(!is_static) + param_slots;
            if param_total > 255 {
                return Err(Error::InvalidMethodDescriptor(
                    method_descriptor.to_string(),
                ));
            }
            let meta = metadata::max_locals(constant_pool, method, &initial_locals)?;
            param_total.max(meta)
        } else {
            let info = FieldType::method_descriptor_info(method_descriptor)?;
            let param_total = u16::from(!is_static) + info.parameter_slots;
            if param_total > 255 {
                return Err(Error::InvalidMethodDescriptor(
                    method_descriptor.to_string(),
                ));
            }
            param_total
        };

        for instruction in self {
            if let Some(local_index) = instruction.max_locals_index()? {
                // Add 1 to convert from 0-based index to a count
                let max_local_index = u16::try_from(u32::from(local_index) + 1)?;
                max_locals = max_locals.max(max_local_index);
            }
        }

        Ok(max_locals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attributes::Instruction;

    fn get_max_locals(
        access_flags: MethodAccessFlags,
        descriptor: &str,
        instructions: &[Instruction],
    ) -> Result<u16> {
        let mut constant_pool = ConstantPool::new();
        let descriptor_index = constant_pool.add_utf8(descriptor)?;
        let method = Method {
            access_flags,
            descriptor_index,
            ..Default::default()
        };
        instructions.max_locals(&constant_pool, &method)
    }

    #[test]
    fn test_static() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::STATIC, "()V", &[])?;
        assert_eq!(0, max_locals);
        Ok(())
    }

    #[test]
    fn test_static_with_int_parameter() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::STATIC, "(I)V", &[])?;
        assert_eq!(1, max_locals);
        Ok(())
    }

    #[test]
    fn test_static_with_double_parameter() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::STATIC, "(D)V", &[])?;
        assert_eq!(2, max_locals);
        Ok(())
    }

    #[test]
    fn test_static_with_long_parameter() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::STATIC, "(J)V", &[])?;
        assert_eq!(2, max_locals);
        Ok(())
    }

    #[test]
    fn test_virtual() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::empty(), "()V", &[])?;
        assert_eq!(1, max_locals);
        Ok(())
    }

    #[test]
    fn test_virtual_with_int_parameter() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::empty(), "(I)V", &[])?;
        assert_eq!(2, max_locals);
        Ok(())
    }

    #[test]
    fn test_virtual_with_double_parameter() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::empty(), "(D)V", &[])?;
        assert_eq!(3, max_locals);
        Ok(())
    }

    #[test]
    fn test_virtual_with_long_parameter() -> Result<()> {
        let max_locals = get_max_locals(MethodAccessFlags::empty(), "(J)V", &[])?;
        assert_eq!(3, max_locals);
        Ok(())
    }

    #[test]
    fn test_instruction_int_constant() -> Result<()> {
        let instructions = [Instruction::Iconst_0, Instruction::Iload_0];
        let max_locals = get_max_locals(MethodAccessFlags::empty(), "()V", &instructions)?;
        assert_eq!(1, max_locals);
        Ok(())
    }

    #[test]
    fn test_instruction_long_constant() -> Result<()> {
        let instructions = [Instruction::Lconst_0, Instruction::Lload_0];
        let max_locals = get_max_locals(MethodAccessFlags::empty(), "()V", &instructions)?;
        assert_eq!(2, max_locals);
        Ok(())
    }

    #[test]
    fn test_parameters_and_instructions() -> Result<()> {
        let instructions = [
            Instruction::Iload_0,
            Instruction::Lload_1,
            Instruction::Return,
        ];
        let max_locals = get_max_locals(MethodAccessFlags::empty(), "(IJ)V", &instructions)?;
        assert_eq!(4, max_locals);
        Ok(())
    }

    #[test]
    fn test_code_attrs_with_excessive_params_and_non_local_type_annotation() -> Result<()> {
        use crate::attributes::{Attribute, TargetType, TypeAnnotation};

        let mut cp = ConstantPool::new();
        let code_name = cp.add_utf8("Code")?;
        let ta_name = cp.add_utf8("RuntimeVisibleTypeAnnotations")?;
        let type_idx = cp.add_utf8("LMarker;")?;
        let ok_desc = cp.add_utf8("(I)V")?;
        let too_many_desc = cp.add_utf8(format!("({})V", "I".repeat(256)))?;

        let code_with_ta = Attribute::Code {
            name_index: code_name,
            max_stack: 0,
            max_locals: 0,
            code: vec![Instruction::Return],
            exception_table: vec![],
            attributes: vec![Attribute::RuntimeVisibleTypeAnnotations {
                name_index: ta_name,
                type_annotations: vec![TypeAnnotation {
                    target_type: TargetType::Catch {
                        target_type: 0x42,
                        exception_table_index: 0,
                    },
                    type_path: vec![],
                    type_index: type_idx,
                    elements: vec![],
                }],
            }],
        };

        let ok_method = Method {
            access_flags: MethodAccessFlags::STATIC,
            descriptor_index: ok_desc,
            attributes: vec![code_with_ta.clone()],
            ..Default::default()
        };
        assert_eq!([Instruction::Return].max_locals(&cp, &ok_method)?, 1);

        let too_many_method = Method {
            access_flags: MethodAccessFlags::STATIC,
            descriptor_index: too_many_desc,
            attributes: vec![code_with_ta],
            ..Default::default()
        };
        assert!(matches!(
            [Instruction::Return].max_locals(&cp, &too_many_method),
            Err(Error::InvalidMethodDescriptor(_))
        ));
        Ok(())
    }
}
