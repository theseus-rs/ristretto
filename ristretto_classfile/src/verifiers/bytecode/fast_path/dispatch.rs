use super::FastPathVerifier;
use crate::JavaStr;
use crate::attributes::Instruction;
use crate::verifiers::bytecode::control_flow::compute_successors;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers;
use crate::verifiers::bytecode::handlers::references::ConstantPoolResolver;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};

impl<C: VerificationContext> FastPathVerifier<'_, C> {
    /// Executes an instruction, returning the next frame and successors.
    pub(super) fn execute_instruction(
        &self,
        offset: u16,
        index: usize,
        instruction: &Instruction,
        frame: Frame,
    ) -> Result<(Frame, Vec<u16>, bool)> {
        crate::verifiers::bytecode::constraints::verify_state(
            self.class_file,
            self.code,
            &self.code_info,
            instruction,
            &frame,
            self.context,
        )?;
        let mut next_frame = frame;

        // Calculate next offset for fallthrough
        let next_offset = if index + 1 < self.code_info.instruction_count() {
            self.code_info
                .offset_at(index + 1)
                .unwrap_or_else(|| self.code_info.code_length())
        } else {
            self.code_info.code_length()
        };

        // Dispatch to handlers
        let handled = self.dispatch_standard_instruction(instruction, &mut next_frame)?
            || self.handle_reference_instruction(offset, instruction, &mut next_frame)?;

        handled
            .then_some(())
            .ok_or_else(|| VerifyError::VerifyError("Unhandled instruction".to_string()))?;

        // Compute successors
        let (successors, falls_through) =
            compute_successors(offset, instruction, next_offset, &self.code_info)?;

        Ok((next_frame, successors, falls_through))
    }

    pub(super) fn dispatch_standard_instruction(
        &self,
        instruction: &Instruction,
        frame: &mut Frame,
    ) -> Result<bool> {
        if handlers::load_store::dispatch_load_store(instruction, frame, self.context)? {
            return Ok(true);
        }
        if handlers::stack::dispatch_stack(instruction, frame)? {
            return Ok(true);
        }
        if handlers::math::dispatch_math(instruction, frame)? {
            return Ok(true);
        }
        if handlers::conversion::dispatch_conversion(instruction, frame)? {
            return Ok(true);
        }
        if handlers::comparison::dispatch_comparison(instruction, frame)? {
            return Ok(true);
        }
        if handlers::control::dispatch_control(
            instruction,
            frame,
            self.return_type.as_ref(),
            self.major_version,
            self.context,
        )? {
            return Ok(true);
        }
        if handlers::exceptions::dispatch_exceptions(instruction, frame, self.context)? {
            return Ok(true);
        }
        if handlers::misc::dispatch_misc(instruction, frame, self.class_file)? {
            return Ok(true);
        }
        Ok(false)
    }

    /// Handles reference-related instructions.
    pub(super) fn handle_reference_instruction(
        &self,
        offset: u16,
        instruction: &Instruction,
        frame: &mut Frame,
    ) -> Result<bool> {
        let resolver = ConstantPoolResolver::new(self.class_file);

        match instruction {
            Instruction::New(index) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_new(frame, offset, class_name)?;
            }
            Instruction::Newarray(atype) => {
                handlers::references::handle_newarray(frame, atype)?;
            }
            Instruction::Anewarray(index) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_anewarray(frame, class_name)?;
            }
            Instruction::Multianewarray(index, dimensions) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_multianewarray(frame, class_name, *dimensions)?;
            }
            Instruction::Getfield(index) => {
                let (class_name, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                self.verify_getfield(frame, class_name, descriptor)?;
            }
            Instruction::Putfield(index) => {
                let (class_name, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                self.verify_putfield(frame, class_name, descriptor)?;
            }
            Instruction::Getstatic(index) => {
                let (_, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                handlers::references::handle_getstatic(frame, descriptor)?;
            }
            Instruction::Putstatic(index) => {
                let (_, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                handlers::references::handle_putstatic(frame, descriptor, self.context)?;
            }
            Instruction::Invokevirtual(index) | Instruction::Invokeinterface(index, _) => {
                let (class_name, method_name, descriptor) =
                    resolver.resolve_method_ref_borrowed(*index)?;
                self.verify_invoke(frame, class_name, method_name, descriptor, false)?;
            }
            Instruction::Invokespecial(index) => {
                let (class_name, method_name, descriptor) =
                    resolver.resolve_method_ref_borrowed(*index)?;
                self.verify_invokespecial(frame, class_name, method_name, descriptor)?;
            }
            Instruction::Invokestatic(index) => {
                let (class_name, method_name, descriptor) =
                    resolver.resolve_method_ref_borrowed(*index)?;
                self.verify_invoke(frame, class_name, method_name, descriptor, true)?;
            }
            Instruction::Invokedynamic(index) => {
                let descriptor = resolver.resolve_invoke_dynamic_borrowed(*index)?;
                handlers::references::handle_invokedynamic(frame, descriptor, self.context)?;
            }
            Instruction::Checkcast(index) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_checkcast(frame, class_name)?;
            }
            Instruction::Instanceof(index) => {
                resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_instanceof(frame)?;
            }
            Instruction::Arraylength => {
                handlers::references::handle_arraylength(frame)?;
            }
            _ => return Ok(false),
        }

        Ok(true)
    }

    fn verify_getfield(
        &self,
        frame: &mut Frame,
        class_name: &JavaStr,
        descriptor: &JavaStr,
    ) -> Result<()> {
        handlers::references::handle_getfield(frame, class_name, descriptor, self.context)
    }

    fn verify_putfield(
        &self,
        frame: &mut Frame,
        class_name: &JavaStr,
        descriptor: &JavaStr,
    ) -> Result<()> {
        handlers::references::handle_putfield(frame, class_name, descriptor, self.context)
    }

    fn verify_invoke(
        &self,
        frame: &mut Frame,
        class_name: &JavaStr,
        method_name: &JavaStr,
        descriptor: &JavaStr,
        is_static: bool,
    ) -> Result<()> {
        handlers::references::handle_invoke(
            frame,
            class_name,
            method_name,
            descriptor,
            is_static,
            self.context,
        )
        .map(|_| ())
    }

    fn verify_invokespecial(
        &self,
        frame: &mut Frame,
        class_name: &JavaStr,
        method_name: &JavaStr,
        descriptor: &JavaStr,
    ) -> Result<()> {
        handlers::references::handle_invokespecial(
            frame,
            class_name,
            method_name,
            descriptor,
            &self.current_class,
            self.context,
        )
    }

    /// Processes exception handlers for the given offset.
    pub(super) fn process_exception_handlers(
        &self,
        offset: u16,
        current_frame: &Frame,
        anchor_states: &mut [Option<Frame>],
        worklist: &mut Vec<usize>,
    ) -> Result<()> {
        for handler in self.exception_table {
            if !handler.range_pc.contains(&offset) {
                continue;
            }
            let handler_index = self.code_info.index_at(handler.handler_pc).ok_or_else(|| {
                VerifyError::VerifyError(format!("Invalid handler PC {}", handler.handler_pc))
            })?;

            // Get exception type
            let exception_type = if handler.catch_type == 0 {
                VerificationType::java_lang_throwable()
            } else {
                let class_name = self
                    .class_file
                    .constant_pool
                    .try_get_class(handler.catch_type)
                    .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
                VerificationType::object(class_name)
            };

            // Create handler frame: same locals, stack = [exception_type]
            let mut handler_frame = current_frame.exception_frame(usize::from(self.max_stack));
            crate::verifiers::bytecode::constraints::invalidate_constructor_receiver(
                self.class_file,
                self.code,
                &self.code_info,
                offset,
                current_frame,
                &mut handler_frame,
            )?;

            if !exception_type
                .is_assignable_to(&VerificationType::java_lang_throwable(), self.context)?
            {
                return Err(VerifyError::VerifyError(
                    "Exception handler catch type must extend Throwable".to_string(),
                ));
            }
            // Push exception type
            handler_frame.push(exception_type)?;

            // Check if StackMapTable has a frame for this handler
            if let Some(decoded) = self.stack_map_table.get(handler.handler_pc) {
                let anchor_state = anchor_states.get_mut(handler_index).ok_or_else(|| {
                    VerifyError::VerifyError(format!("Invalid handler index {handler_index}"))
                })?;
                let expected = anchor_state.get_or_insert_with(|| {
                    self.stack_map_table
                        .to_frame(decoded, self.max_locals, self.max_stack)
                });
                self.validate_frame_compatibility(&handler_frame, expected, handler.handler_pc)?;
            } else {
                return Err(VerifyError::VerifyError(
                    [
                        "Missing frame for exception handler at ",
                        &handler.handler_pc.to_string(),
                    ]
                    .concat(),
                ));
            }

            worklist.push(handler_index);
        }

        Ok(())
    }
}
