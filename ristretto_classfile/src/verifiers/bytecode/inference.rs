//! # Type Inference Verifier (Slow Path)
//!
//! This module implements the classic type-inference bytecode verifier that uses iterative dataflow
//! analysis. This is the fallback verifier for older class files (pre-Java 6) or when
//! `StackMapTable` verification fails.
//!
//! # Algorithm Overview
//!
//! 1. Initialize frames for method entry and exception handlers
//! 2. Use worklist-based dataflow analysis
//! 3. At merge points, compute LUB (Least Upper Bound) of incoming types
//! 4. Iterate until fixpoint is reached
//!
//! # When Used
//!
//! - Class files with major version < 50 (pre-Java 6)
//! - When version 50.0 type checking fails
//!
//! Configuration cannot bypass mandatory type checking for later versions.
//!
//! # Performance Note
//!
//! This verifier is slower than the fast path due to iterative merging.
//! It should only be used when necessary.
//!
//! # References
//!
//! - [JVMS §4.10.2 - Verification by Type Inference](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.2)

use crate::JAVA_7;
use crate::attributes::{Attribute, ExceptionTableEntry, Instruction};
use crate::class_file::ClassFile;
use crate::method::Method;
use crate::method_access_flags::MethodAccessFlags;
use crate::verifiers::bytecode::config::VerifierConfig;
use crate::verifiers::bytecode::control_flow::{
    CodeInfo, Worklist, compute_successors, validate_exception_table, visit_explicit_successors,
};
use crate::verifiers::bytecode::diagnostics::VerificationTrace;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers;
use crate::verifiers::bytecode::handlers::references::ConstantPoolResolver;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldType, JavaStr, JavaString};
use ahash::AHashMap;

#[cfg(test)]
thread_local! {
    static FRAME_TABLE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The implicit method entry frame and explicit stack map frames in bytecode order.
type StackMapFrames = (Frame, Vec<(u16, Frame)>);

/// Dense instruction-index target bitmap; stays empty for straight-line code.
struct ControlFlowTargets {
    is_target: Vec<bool>,
    count: usize,
}

impl ControlFlowTargets {
    const fn new() -> Self {
        Self {
            is_target: Vec::new(),
            count: 0,
        }
    }

    const fn is_empty(&self) -> bool {
        self.count == 0
    }

    const fn len(&self) -> usize {
        self.count
    }

    fn contains(&self, index: usize) -> bool {
        self.is_target.get(index).copied().unwrap_or(false)
    }

    fn mark(&mut self, index: usize, code_len: usize) {
        if self.is_target.is_empty() {
            self.is_target.resize(code_len, false);
        }
        if let Some(slot) = self.is_target.get_mut(index)
            && !*slot
        {
            *slot = true;
            self.count += 1;
        }
    }
}

fn is_subroutine_instruction(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Jsr(_) | Instruction::Jsr_w(_) | Instruction::Ret(_) | Instruction::Ret_w(_)
    )
}

/// Only method entry and control-flow targets need saved frames. Reachability
/// is tracked separately so dead code can still be reported at its first byte.
struct InferenceState {
    entries: AHashMap<usize, Frame>,
    reached: Vec<bool>,
    worklist: Worklist,
    iterations: usize,
}

fn unreachable_code(offset: u16) -> VerifyError {
    VerifyError::VerifyError(format!(
        "Cannot infer stack map for unreachable code at offset {offset}"
    ))
}

/// Type inference verifier using iterative dataflow analysis.
///
/// This verifier implements the classic verification algorithm that computes
/// types via iterative merging at control flow merge points.
pub struct InferenceVerifier<'a, C: VerificationContext> {
    /// The class file containing the method.
    class_file: &'a ClassFile<'a>,
    /// The method being verified.
    method: &'a Method,
    /// The verification context for type hierarchy checks.
    context: &'a C,
    /// Verifier configuration.
    config: &'a VerifierConfig,
    /// The bytecode instructions.
    code: &'a Vec<Instruction>,
    /// Exception table entries.
    exception_table: &'a Vec<ExceptionTableEntry>,
    /// Maximum operand stack depth.
    max_stack: u16,
    /// Maximum number of local variables.
    max_locals: u16,
    /// Code information for control flow analysis.
    code_info: CodeInfo,
    /// Parsed method parameter types.
    parameters: Vec<FieldType>,
    /// The method's return type.
    return_type: Option<FieldType>,
    /// Class file major version.
    major_version: u16,
    /// The current class name.
    current_class: &'a JavaStr,
    /// The method name.
    method_name: &'a JavaStr,
    /// Verification trace (for verbose mode).
    trace: VerificationTrace,
}

impl<C: VerificationContext> std::fmt::Debug for InferenceVerifier<'_, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InferenceVerifier")
            .field("current_class", &self.current_class)
            .field("method_name", &self.method_name)
            .field("max_stack", &self.max_stack)
            .field("max_locals", &self.max_locals)
            .field("major_version", &self.major_version)
            .finish_non_exhaustive()
    }
}

impl<'a, C: VerificationContext> InferenceVerifier<'a, C> {
    /// Creates a new inference verifier.
    ///
    /// # Errors
    ///
    /// Returns an error if the method's code cannot be processed.
    #[cfg(test)]
    pub fn new(
        class_file: &'a ClassFile<'a>,
        method: &'a Method,
        context: &'a C,
        config: &'a VerifierConfig,
    ) -> Result<Self> {
        Self::with_code_info(class_file, method, context, config, None)
    }

    pub(crate) fn with_code_info(
        class_file: &'a ClassFile<'a>,
        method: &'a Method,
        context: &'a C,
        config: &'a VerifierConfig,
        code_info: Option<CodeInfo>,
    ) -> Result<Self> {
        // Extract Code attribute
        let (code, max_stack, max_locals, _, exception_table) = method
            .attributes
            .iter()
            .find_map(|attr| match attr {
                Attribute::Code {
                    code,
                    max_stack,
                    max_locals,
                    attributes,
                    exception_table,
                    ..
                } => Some((code, *max_stack, *max_locals, attributes, exception_table)),
                _ => None,
            })
            .ok_or_else(|| {
                VerifyError::ClassFormatError("Method has no Code attribute".to_string())
            })?;

        let code_info = match code_info {
            Some(info) => info,
            None => CodeInfo::from_code(code)?,
        };

        // Get class and method names
        let current_class = class_file
            .constant_pool
            .try_get_class(class_file.this_class)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let method_name = class_file
            .constant_pool
            .try_get_utf8(method.name_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        // Parse method descriptor once for parameters and return type
        let descriptor = class_file
            .constant_pool
            .try_get_utf8(method.descriptor_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let (parameters, return_type) = FieldType::parse_method_descriptor(descriptor)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        // Get major version
        let major_version = class_file.version.major();

        let trace = VerificationTrace::new(config.verbose() || config.trace());

        Ok(Self {
            class_file,
            method,
            context,
            config,
            code,
            exception_table,
            max_stack,
            max_locals,
            code_info,
            parameters,
            return_type,
            major_version,
            current_class,
            method_name,
            trace,
        })
    }

    /// Verifies the method using type inference.
    ///
    /// # Errors
    ///
    /// Returns an error if verification fails.
    pub fn verify(&mut self) -> Result<()> {
        validate_exception_table(self.exception_table, &self.code_info)?;
        if self.has_subroutines() {
            if self.major_version >= JAVA_7.major()
                || !self
                    .config
                    .flags
                    .contains(super::config::VerifierFlags::ALLOW_JSR_RET)
            {
                return Err(VerifyError::VerifyError(
                    "Legacy subroutines are disabled".to_string(),
                ));
            }
            return self.verify_subroutines();
        }

        let initial = self.create_initial_frame()?;
        let targets = self.control_flow_targets()?;
        self.infer_frames(initial, &targets)?;
        Ok(())
    }

    /// Infer frames after the generator validates the Code metadata, including
    /// exception ranges and handler targets. Omit the table for straight-line code.
    pub(super) fn infer_stack_map_frames(&mut self) -> Result<Option<StackMapFrames>> {
        let targets = self.collect_targets(true)?;
        let initial = self.create_initial_frame()?;
        if targets.is_empty() && !self.code.is_empty() {
            self.verify_straight_line(initial)?;
            return Ok(None);
        }

        let mut inferred = self.infer_frames(initial.clone(), &targets)?;
        let mut entries = Vec::with_capacity(targets.len());
        for (index, (&offset, reached)) in self
            .code_info
            .offsets()
            .iter()
            .zip(inferred.reached)
            .enumerate()
        {
            if !reached {
                return Err(unreachable_code(offset));
            }
            if targets.contains(index) {
                let frame = inferred.entries.remove(&index).ok_or_else(|| {
                    VerifyError::VerifyError(format!(
                        "Missing inferred stack map frame at offset {offset}"
                    ))
                })?;
                entries.push((offset, frame));
            }
        }
        Ok(Some((initial, entries)))
    }

    /// No branch or handler can revisit an instruction, so move one frame through the method.
    fn verify_straight_line(&mut self, mut frame: Frame) -> Result<()> {
        for (index, (&offset, instruction)) in
            self.code_info.offsets().iter().zip(self.code).enumerate()
        {
            self.trace.log_anchor(offset, &frame);
            let next = self.execute_instruction_body(offset, instruction, frame)?;
            let next_offset = self.next_offset(index);
            let falls_through = visit_explicit_successors(
                offset,
                instruction,
                next_offset,
                &self.code_info,
                |_| Ok(()),
            )?;
            if !falls_through && let Some(unreachable) = self.code_info.offset_at(index + 1) {
                return Err(unreachable_code(unreachable));
            }
            frame = next;
        }
        Ok(())
    }

    /// Find targets before the walk so a fallthrough into a later backedge target
    /// preserves the incoming state even before that backedge is encountered.
    fn control_flow_targets(&self) -> Result<ControlFlowTargets> {
        self.collect_targets(false)
    }

    fn collect_targets(&self, reject_subroutines: bool) -> Result<ControlFlowTargets> {
        let mut targets = ControlFlowTargets::new();
        let code_len = self.code.len();
        for (&offset, instruction) in self.code_info.offsets().iter().zip(self.code) {
            if reject_subroutines && is_subroutine_instruction(instruction) {
                return Err(VerifyError::VerifyError(
                    "Legacy subroutines (jsr/ret) are not supported in StackMapTable".to_string(),
                ));
            }
            for relative in instruction.branch_offsets() {
                let target = self.code_info.branch_target(offset, relative)?;
                let index = self
                    .code_info
                    .index_at(target)
                    .ok_or_else(|| VerifyError::InvalidInstructionOffset(u32::from(target)))?;
                targets.mark(index, code_len);
            }
        }
        for handler in self.exception_table {
            let index = self.code_info.index_at(handler.handler_pc).ok_or_else(|| {
                VerifyError::InvalidInstructionOffset(u32::from(handler.handler_pc))
            })?;
            targets.mark(index, code_len);
        }
        Ok(targets)
    }

    /// Stream through each block, queuing a target only when its entry state changes.
    fn infer_frames(
        &mut self,
        initial_frame: Frame,
        targets: &ControlFlowTargets,
    ) -> Result<InferenceState> {
        if self.code.is_empty() {
            return Err(VerifyError::VerifyError(
                "Missing initial instruction".to_string(),
            ));
        }
        #[cfg(test)]
        FRAME_TABLE_BUILDS.update(|count| count + 1);
        let mut entries = AHashMap::with_capacity(targets.len() + 1);
        entries.insert(0, initial_frame);
        let mut state = InferenceState {
            entries,
            reached: vec![false; self.code.len()],
            worklist: Worklist::new(self.code.len()),
            iterations: 0,
        };
        state.worklist.add(0);
        while let Some(start) = state.worklist.pop() {
            self.infer_block(start, targets, &mut state)?;
        }
        Ok(state)
    }

    /// Walk fallthrough instructions until another saved entry or a terminating transfer.
    fn infer_block(
        &mut self,
        start: usize,
        targets: &ControlFlowTargets,
        state: &mut InferenceState,
    ) -> Result<()> {
        let max_iterations = self
            .config
            .max_inference_iterations
            .saturating_mul(self.code.len());

        // Slice first so starting a block never walks the preceding instructions.
        let (Some(entry), Some(offsets), Some(code), Some(reached)) = (
            state.entries.get(&start),
            self.code_info.offsets().get(start..),
            self.code.get(start..),
            state.reached.get_mut(start..),
        ) else {
            return Err(VerifyError::VerifyError("Missing frame".to_string()));
        };
        let mut frame = entry.clone();
        let instructions = offsets.iter().zip(code).zip(reached);
        for (relative, ((&offset, instruction), visited)) in instructions.enumerate() {
            let index = start + relative;
            if index != start && targets.contains(index) {
                self.merge_entry_index(index, &frame, &mut state.entries, &mut state.worklist)?;
                break;
            }
            state.iterations += 1;
            if state.iterations > max_iterations {
                return Err(VerifyError::VerifyError(format!(
                    "Type inference exceeded maximum iterations ({max_iterations})"
                )));
            }

            *visited = true;
            self.trace.log_anchor(offset, &frame);
            // Handlers see the state before the instruction consumes its operands.
            self.process_exception_handlers(
                offset,
                &frame,
                &mut state.entries,
                &mut state.worklist,
            )?;
            let next = self.execute_instruction_body(offset, instruction, frame)?;
            let next_offset = self.next_offset(index);
            let falls_through = visit_explicit_successors(
                offset,
                instruction,
                next_offset,
                &self.code_info,
                |target| self.merge_entry(target, &next, &mut state.entries, &mut state.worklist),
            )?;
            if !falls_through {
                break;
            }
            frame = next;
        }
        Ok(())
    }

    fn merge_entry(
        &self,
        offset: u16,
        incoming: &Frame,
        entries: &mut AHashMap<usize, Frame>,
        worklist: &mut Worklist,
    ) -> Result<()> {
        let index = self
            .code_info
            .index_at(offset)
            .ok_or_else(|| VerifyError::InvalidInstructionOffset(u32::from(offset)))?;
        self.merge_entry_index(index, incoming, entries, worklist)
    }

    fn merge_entry_index(
        &self,
        index: usize,
        incoming: &Frame,
        entries: &mut AHashMap<usize, Frame>,
        worklist: &mut Worklist,
    ) -> Result<()> {
        if let Some(existing) = entries.get_mut(&index) {
            if existing.merge(incoming, self.context)? {
                worklist.add(index);
            }
        } else {
            entries.insert(index, incoming.clone());
            worklist.add(index);
        }
        Ok(())
    }

    fn has_subroutines(&self) -> bool {
        self.code.iter().any(is_subroutine_instruction)
    }

    /// Analyze each legacy subroutine in its calling context, keeping return addresses distinct.
    fn verify_subroutines(&self) -> Result<()> {
        use std::collections::HashMap;
        type State = (u16, Vec<(u16, u16)>);
        let mut frames: HashMap<State, Frame> = HashMap::new();
        let entry = (0, Vec::new());
        frames.insert(entry.clone(), self.create_initial_frame()?);
        let mut pending = vec![entry];
        let limit = self
            .config
            .max_inference_iterations
            .saturating_mul(self.code.len().max(1));
        let mut iterations = 0;
        while let Some((offset, calls)) = pending.pop() {
            iterations += 1;
            if iterations > limit {
                return Err(VerifyError::VerifyError(
                    "Subroutine inference exceeded iteration limit".to_string(),
                ));
            }
            let before = frames
                .get(&(offset, calls.clone()))
                .cloned()
                .ok_or_else(|| VerifyError::VerifyError("Missing subroutine frame".to_string()))?;
            let mut next_calls = calls.clone();
            let (output, successors) =
                self.execute_subroutine_instruction(offset, before.clone(), &mut next_calls)?;
            let mut edges: Vec<_> = successors
                .into_iter()
                .map(|pc| ((pc, next_calls.clone()), output.clone()))
                .collect();
            for handler in self.exception_table {
                if !handler.range_pc.contains(&offset) {
                    continue;
                }
                let mut frame = before.clone();
                frame.clear_stack();
                super::constraints::invalidate_constructor_receiver(
                    self.class_file,
                    self.code,
                    &self.code_info,
                    offset,
                    &before,
                    &mut frame,
                )?;
                let exception = if handler.catch_type == 0 {
                    VerificationType::java_lang_throwable()
                } else {
                    VerificationType::Object(
                        self.class_file
                            .constant_pool
                            .try_get_class(handler.catch_type)?
                            .to_owned(),
                    )
                };
                if !exception
                    .is_assignable_to(&VerificationType::java_lang_throwable(), self.context)?
                {
                    return Err(VerifyError::VerifyError("Invalid catch type".to_string()));
                }
                frame.push(exception)?;
                edges.push(((handler.handler_pc, calls.clone()), frame));
            }
            for (key, frame) in edges {
                if !self.code_info.is_valid_offset(key.0) {
                    return Err(VerifyError::VerifyError(
                        "Invalid subroutine target".to_string(),
                    ));
                }
                if let Some(existing) = frames.get_mut(&key) {
                    if existing.merge(&frame, self.context)? {
                        pending.push(key);
                    }
                } else {
                    frames.insert(key.clone(), frame);
                    pending.push(key);
                }
            }
        }
        Ok(())
    }

    /// Executes an instruction, updating the subroutine calls and returning the frame and successors.
    fn execute_subroutine_instruction(
        &self,
        offset: u16,
        mut frame: Frame,
        calls: &mut Vec<(u16, u16)>,
    ) -> Result<(Frame, Vec<u16>)> {
        let index = self
            .code_info
            .index_at(offset)
            .ok_or_else(|| VerifyError::VerifyError("Invalid instruction boundary".to_string()))?;
        let instruction = self.code.get(index).ok_or_else(|| {
            VerifyError::VerifyError("Invalid subroutine instruction".to_string())
        })?;
        let successors = match instruction {
            Instruction::Jsr(_) | Instruction::Jsr_w(_) => {
                if frame
                    .locals
                    .iter()
                    .chain(&frame.stack)
                    .any(VerificationType::is_uninitialized)
                {
                    return Err(VerifyError::VerifyError(
                        "jsr cannot execute with an uninitialized reference".to_string(),
                    ));
                }
                let target = match instruction {
                    Instruction::Jsr(target) => {
                        self.code_info.branch_target(offset, i32::from(*target))?
                    }
                    Instruction::Jsr_w(target) => self.code_info.branch_target(offset, *target)?,
                    _ => {
                        return Err(VerifyError::VerifyError("Invalid subroutine".to_string()));
                    }
                };
                let next = self.code_info.offset_at(index + 1).ok_or_else(|| {
                    VerifyError::VerifyError("Invalid subroutine return address".to_string())
                })?;
                if next >= self.code_info.code_length()
                    || calls.iter().any(|(entry, _)| *entry == target)
                {
                    return Err(VerifyError::VerifyError(
                        "Recursive subroutine or invalid return address".to_string(),
                    ));
                }
                frame.push(VerificationType::ReturnAddress(next))?;
                calls.push((target, next));
                vec![target]
            }
            Instruction::Ret(index) => {
                let (_, target) = calls.pop().ok_or_else(|| {
                    VerifyError::VerifyError("ret outside a subroutine".to_string())
                })?;
                if *frame.get_local(u16::from(*index))? != VerificationType::ReturnAddress(target) {
                    return Err(VerifyError::VerifyError("Invalid ret local".to_string()));
                }
                vec![target]
            }
            Instruction::Ret_w(index) => {
                let (_, target) = calls.pop().ok_or_else(|| {
                    VerifyError::VerifyError("ret outside a subroutine".to_string())
                })?;
                if *frame.get_local(*index)? != VerificationType::ReturnAddress(target) {
                    return Err(VerifyError::VerifyError("Invalid ret local".to_string()));
                }
                vec![target]
            }
            _ => {
                let (after, successors, _) =
                    self.execute_instruction(offset, index, instruction, frame)?;
                frame = after;
                successors
            }
        };
        Ok((frame, successors))
    }

    /// Creates the initial frame for the method.
    fn create_initial_frame(&self) -> Result<Frame> {
        let mut frame = Frame::new(self.max_locals as usize, self.max_stack as usize);
        let mut local_index = 0;

        // For non-static methods, local 0 is 'this'
        if !self.method.access_flags.contains(MethodAccessFlags::STATIC)
            && self.method_name != CLASS_INITIALIZER_NAME
        {
            if self.method_name == CONSTRUCTOR_NAME && self.current_class != "java/lang/Object" {
                frame.this_uninitialized = true;
                frame.set_local(local_index, VerificationType::UninitializedThis)?;
            } else {
                let this_type = VerificationType::Object(self.current_class.to_owned());
                frame.set_local(local_index, this_type)?;
            }
            local_index += 1;
        }

        for param in &self.parameters {
            if local_index >= self.max_locals {
                let message = "Arguments exceed max_locals".to_string();
                return Err(VerifyError::VerifyError(message));
            }

            let v_type = VerificationType::from_field_type(param);

            if v_type.is_category2() {
                frame.set_local_category2(local_index, v_type)?;
                local_index += 2;
            } else {
                frame.set_local(local_index, v_type)?;
                local_index += 1;
            }
        }

        Ok(frame)
    }

    fn next_offset(&self, index: usize) -> u16 {
        if index + 1 < self.code_info.instruction_count() {
            self.code_info
                .offset_at(index + 1)
                .unwrap_or_else(|| self.code_info.code_length())
        } else {
            self.code_info.code_length()
        }
    }

    fn execute_instruction_body(
        &self,
        offset: u16,
        instruction: &Instruction,
        frame: Frame,
    ) -> Result<Frame> {
        super::constraints::verify_state(
            self.class_file,
            self.code,
            &self.code_info,
            instruction,
            &frame,
            self.context,
        )?;
        let mut next_frame = frame;

        let handled = self.dispatch_standard_instruction(instruction, &mut next_frame)?
            || self.handle_reference_instruction(offset, instruction, &mut next_frame)?;

        handled
            .then_some(next_frame)
            .ok_or_else(|| VerifyError::VerifyError("Unhandled instruction".to_string()))
    }

    /// Executes an instruction, returning the next frame and successors.
    fn execute_instruction(
        &self,
        offset: u16,
        index: usize,
        instruction: &Instruction,
        frame: Frame,
    ) -> Result<(Frame, Vec<u16>, bool)> {
        let next_frame = self.execute_instruction_body(offset, instruction, frame)?;
        let next_offset = self.next_offset(index);
        let (successors, falls_through) =
            compute_successors(offset, instruction, next_offset, &self.code_info)?;
        Ok((next_frame, successors, falls_through))
    }

    fn dispatch_standard_instruction(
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
    fn handle_reference_instruction(
        &self,
        offset: u16,
        instruction: &Instruction,
        frame: &mut Frame,
    ) -> Result<bool> {
        let resolver = ConstantPoolResolver::new(self.class_file);

        match instruction {
            Instruction::New(index) => {
                let class_name = resolver.resolve_class(*index)?;
                handlers::references::handle_new(frame, offset, &class_name)?;
            }
            Instruction::Newarray(atype) => {
                handlers::references::handle_newarray(frame, atype)?;
            }
            Instruction::Anewarray(index) => {
                let class_name = resolver.resolve_class(*index)?;
                handlers::references::handle_anewarray(frame, &class_name)?;
            }
            Instruction::Multianewarray(index, dimensions) => {
                let class_name = resolver.resolve_class(*index)?;
                handlers::references::handle_multianewarray(frame, &class_name, *dimensions)?;
            }
            Instruction::Getfield(index) => {
                let (class_name, _, descriptor) = resolver.resolve_field_ref(*index)?;
                self.verify_getfield(frame, &class_name, &descriptor)?;
            }
            Instruction::Putfield(index) => {
                let (class_name, _, descriptor) = resolver.resolve_field_ref(*index)?;
                self.verify_putfield(frame, &class_name, &descriptor)?;
            }
            Instruction::Getstatic(index) => {
                let (_, _, descriptor) = resolver.resolve_field_ref(*index)?;
                handlers::references::handle_getstatic(frame, &descriptor)?;
            }
            Instruction::Putstatic(index) => {
                let (_, _, descriptor) = resolver.resolve_field_ref(*index)?;
                handlers::references::handle_putstatic(frame, &descriptor, self.context)?;
            }
            Instruction::Invokevirtual(index) | Instruction::Invokeinterface(index, _) => {
                let (class_name, method_name, descriptor) = resolver.resolve_method_ref(*index)?;
                self.verify_invoke(frame, &class_name, &method_name, &descriptor, false)?;
            }
            Instruction::Invokespecial(index) => {
                let (class_name, method_name, descriptor) = resolver.resolve_method_ref(*index)?;
                self.verify_invokespecial(frame, &class_name, &method_name, &descriptor)?;
            }
            Instruction::Invokestatic(index) => {
                let (class_name, method_name, descriptor) = resolver.resolve_method_ref(*index)?;
                self.verify_invoke(frame, &class_name, &method_name, &descriptor, true)?;
            }
            Instruction::Invokedynamic(index) => {
                let descriptor = resolver.resolve_invoke_dynamic(*index)?;
                handlers::references::handle_invokedynamic(frame, &descriptor, self.context)?;
            }
            Instruction::Checkcast(index) => {
                let class_name = resolver.resolve_class(*index)?;
                handlers::references::handle_checkcast(frame, &class_name)?;
            }
            Instruction::Instanceof(index) => {
                resolver.resolve_class(*index)?;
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
            self.current_class,
            self.context,
        )
    }

    /// Processes exception handlers for the given offset.
    fn process_exception_handlers(
        &self,
        offset: u16,
        current_frame: &Frame,
        frames: &mut AHashMap<usize, Frame>,
        worklist: &mut Worklist,
    ) -> Result<()> {
        for handler in self.exception_table {
            if !handler.range_pc.contains(&offset) {
                continue;
            }

            // Create handler frame with only exception on stack
            let mut handler_frame = current_frame.exception_frame(usize::from(self.max_stack));
            super::constraints::invalidate_constructor_receiver(
                self.class_file,
                self.code,
                &self.code_info,
                offset,
                current_frame,
                &mut handler_frame,
            )?;

            // Push exception type
            let exception_type = if handler.catch_type == 0 {
                VerificationType::java_lang_throwable()
            } else {
                let class_name = self
                    .class_file
                    .constant_pool
                    .try_get_class(handler.catch_type)
                    .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
                VerificationType::Object(JavaString::from(class_name))
            };
            if !exception_type
                .is_assignable_to(&VerificationType::java_lang_throwable(), self.context)?
            {
                return Err(VerifyError::VerifyError(
                    "Exception handler catch type must extend Throwable".to_string(),
                ));
            }
            handler_frame.push(exception_type)?;

            self.merge_entry(handler.handler_pc, &handler_frame, frames, worklist)?;
        }

        Ok(())
    }

    /// Returns the verification trace.
    #[must_use]
    pub fn trace(&self) -> &VerificationTrace {
        &self.trace
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Version;
    use crate::attributes::{ArrayType, TableSwitch};
    use crate::constant::Constant;
    use crate::constant_pool::ConstantPool;
    use crate::verifiers::bytecode::handlers::test_utils::MockContext;

    type TestInferenceVerifier<'a> = InferenceVerifier<'a, MockContext>;

    fn create_mock_class_file() -> ClassFile<'static> {
        let mut constant_pool = ConstantPool::default();
        constant_pool.add(Constant::utf8("TestClass")).unwrap();
        let this_class_index = constant_pool.add(Constant::Class(1)).unwrap();
        constant_pool.add(Constant::utf8("testMethod")).unwrap();
        constant_pool.add(Constant::utf8("()V")).unwrap();
        constant_pool.add(Constant::utf8("Code")).unwrap();

        ClassFile {
            version: Version::Java5 { minor: 0 }, // Pre-Java 6 for inference testing
            constant_pool,
            access_flags: crate::ClassAccessFlags::PUBLIC,
            this_class: this_class_index,
            super_class: 0,
            interfaces: vec![],
            fields: vec![],
            methods: vec![],
            attributes: vec![],
            code_source_url: None,
        }
    }

    struct ReferenceClassFile {
        class_file: ClassFile<'static>,
        class_index: u16,
        array_class_index: u16,
        field_index: u16,
        long_field_index: u16,
        init_index: u16,
        virtual_index: u16,
        static_index: u16,
        interface_index: u16,
        dynamic_index: u16,
    }

    fn create_reference_class_file() -> ReferenceClassFile {
        let mut class_file = create_mock_class_file();
        let class_index = class_file.this_class;
        let array_class_index = class_file.constant_pool.add_class("[[LTestClass;").unwrap();
        let field_index = class_file
            .constant_pool
            .add_field_ref(class_index, "value", "I")
            .unwrap();
        let long_field_index = class_file
            .constant_pool
            .add_field_ref(class_index, "wide", "J")
            .unwrap();
        let init_index = class_file
            .constant_pool
            .add_method_ref(class_index, CONSTRUCTOR_NAME, "()V")
            .unwrap();
        let virtual_index = class_file
            .constant_pool
            .add_method_ref(class_index, "virtualMethod", "()I")
            .unwrap();
        let static_index = class_file
            .constant_pool
            .add_method_ref(class_index, "staticMethod", "()I")
            .unwrap();
        let interface_index = class_file
            .constant_pool
            .add_interface_method_ref(class_index, "interfaceMethod", "()I")
            .unwrap();
        let dynamic_index = class_file
            .constant_pool
            .add_invoke_dynamic(0, "dynamicMethod", "()I")
            .unwrap();

        ReferenceClassFile {
            class_file,
            class_index,
            array_class_index,
            field_index,
            long_field_index,
            init_index,
            virtual_index,
            static_index,
            interface_index,
            dynamic_index,
        }
    }

    fn method_with(
        access_flags: MethodAccessFlags,
        descriptor_index: u16,
        code: Vec<Instruction>,
        max_stack: u16,
        max_locals: u16,
        exception_table: Vec<ExceptionTableEntry>,
    ) -> Method {
        Method {
            access_flags,
            name_index: 3,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: 5,
                max_stack,
                max_locals,
                code,
                exception_table,
                attributes: Vec::new(),
            }],
        }
    }

    fn static_method(code: Vec<Instruction>, max_stack: u16, max_locals: u16) -> Method {
        method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            code,
            max_stack,
            max_locals,
            Vec::new(),
        )
    }

    fn inference_verifier<'a>(
        class_file: &'a ClassFile<'static>,
        method: &'a Method,
        context: &'a MockContext,
        config: &'a VerifierConfig,
    ) -> TestInferenceVerifier<'a> {
        TestInferenceVerifier::new(class_file, method, context, config).unwrap()
    }

    #[test]
    fn straight_line_stack_map_does_not_allocate_a_frame_table() {
        let class = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut code = Vec::new();
        for index in 0..512 {
            code.extend([Instruction::Iconst_0, Instruction::Istore_w(index)]);
        }
        code.extend([
            Instruction::Iload_w(511),
            Instruction::Pop,
            Instruction::Return,
        ]);
        let method = static_method(code, 1, 512);
        let mut verifier = inference_verifier(&class, &method, &context, &config);

        FRAME_TABLE_BUILDS.set(0);
        assert!(verifier.infer_stack_map_frames().unwrap().is_none());
        assert_eq!(FRAME_TABLE_BUILDS.get(), 0);
    }

    #[test]
    fn switch_arms_merge_before_the_common_tail_runs() {
        use Instruction::{Aconst_null, Aload_0, Goto, Iconst_0, Nop, Pop, Return, Tableswitch};

        let mut class = create_mock_class_file();
        let descriptor = class
            .constant_pool
            .add_utf8("(Ljava/lang/Object;)V")
            .unwrap();
        // Each arm contributes a different type to the same Pop. Once popped,
        // the rest of the method has exactly the same state on both paths.
        let mut code = vec![
            Iconst_0,
            Tableswitch(Box::new(TableSwitch {
                default: 23,
                low: 0,
                high: 1,
                offsets: vec![23, 27],
            })),
            Aload_0,
            Goto(7),
            Aconst_null,
            Goto(3),
            Pop,
        ];
        code.extend(std::iter::repeat_n(Nop, 128));
        code.push(Return);
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            descriptor,
            code,
            1,
            1,
            vec![],
        );
        // A single pass suffices for this acyclic graph. Keep the budget small
        // to expose the same regression as a switch with thousands of arms.
        let config = VerifierConfig::default().with_max_inference_iterations(1);
        inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config)
            .verify()
            .unwrap();
    }

    #[test]
    fn dense_branch_targets_keep_absolute_instruction_indices() {
        let class = create_mock_class_file();
        let mut code = vec![Instruction::Goto(3); 21_000];
        code.push(Instruction::Return);
        let method = static_method(code, 0, 0);
        let config = VerifierConfig::default();
        let mut verifier = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);
        let initial = verifier.create_initial_frame().unwrap();
        let targets = verifier.control_flow_targets().unwrap();
        let state = verifier.infer_frames(initial, &targets).unwrap();
        assert_eq!(state.iterations, 21_001);
        assert!(state.entries.contains_key(&21_000));
        assert!(state.reached.iter().all(|&visited| visited));
    }

    #[test]
    fn long_blocks_retain_only_entry_and_target_frames() {
        let class = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        for with_handler in [false, true] {
            let mut code = vec![Instruction::Nop; 1_000];
            let mut handlers = Vec::new();
            if with_handler {
                code.extend([Instruction::Return, Instruction::Pop, Instruction::Return]);
                handlers.push(ExceptionTableEntry {
                    range_pc: 0..1_000,
                    handler_pc: 1_001,
                    catch_type: 0,
                });
            } else {
                code.extend([Instruction::Goto(3), Instruction::Return]);
            }
            let method = method_with(
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                4,
                code,
                1,
                256,
                handlers,
            );
            let mut verifier = inference_verifier(&class, &method, &context, &config);
            let initial = verifier.create_initial_frame().unwrap();
            let targets = verifier.control_flow_targets().unwrap();
            let mut state = verifier.infer_frames(initial, &targets).unwrap();
            assert_eq!(state.entries.len(), 2);
            assert!(state.reached.iter().all(|&reached| reached));
            // A block cannot be resumed from an interior instruction.
            let error = verifier.infer_block(500, &targets, &mut state).unwrap_err();
            assert_eq!(error, VerifyError::VerifyError("Missing frame".to_string()));
        }
    }

    #[test]
    fn rejects_empty_code_and_inconsistent_branch_boundaries() {
        let class = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let empty = static_method(vec![], 0, 0);
        let mut verifier = inference_verifier(&class, &empty, &context, &config);
        assert!(verifier.infer_stack_map_frames().is_err());

        // A precomputed offset table must still contain every explicit target.
        let method = static_method(vec![Instruction::Goto(3), Instruction::Return], 0, 0);
        let mut verifier = InferenceVerifier::with_code_info(
            &class,
            &method,
            &context,
            &config,
            Some(CodeInfo::new(vec![0, 4], 5)),
        )
        .unwrap();
        assert_eq!(
            verifier.verify().unwrap_err(),
            VerifyError::InvalidInstructionOffset(3)
        );
        assert_eq!(
            verifier.infer_stack_map_frames().unwrap_err(),
            VerifyError::InvalidInstructionOffset(3)
        );

        // A trailing conditional branch must report falling off the end before merging its target.
        let trailing_branch = static_method(
            vec![
                Instruction::Iconst_0,
                Instruction::Dup,
                Instruction::Ifeq(-2),
            ],
            2,
            0,
        );
        let error = inference_verifier(&class, &trailing_branch, &context, &config)
            .verify()
            .unwrap_err();
        assert!(error.to_string().contains("falls off the end"), "{error}");
    }

    #[test]
    fn test_inference_simple_method() {
        let class_file = create_mock_class_file();
        let code = vec![Instruction::Return];
        let code_attribute = Attribute::Code {
            name_index: 5,
            max_stack: 1,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        };

        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![code_attribute],
        };

        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let mut verifier =
            TestInferenceVerifier::new(&class_file, &method, &context, &config).unwrap();
        let result = verifier.verify();

        assert!(result.is_ok());
    }

    #[test]
    fn test_debug_trace_context_and_no_code_error() {
        let class_file = create_mock_class_file();
        let method = static_method(vec![Instruction::Return], 0, 0);
        let config = VerifierConfig::default().with_trace(true);
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        assert!(format!("{verifier:?}").contains("InferenceVerifier"));
        assert!(verifier.trace().is_enabled());
        assert!(verifier.verify().is_ok());
        assert!(
            context
                .is_subclass(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
                .unwrap()
        );
        assert!(
            context
                .is_assignable(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
                .unwrap()
        );
        assert_eq!(
            "java/lang/Object",
            context
                .common_superclass(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
                .unwrap()
        );

        let missing_code = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: Vec::new(),
        };
        assert!(TestInferenceVerifier::new(&class_file, &missing_code, &context, &config).is_err());

        let non_code_attr = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![Attribute::Deprecated { name_index: 5 }],
        };
        assert!(
            TestInferenceVerifier::new(&class_file, &non_code_attr, &context, &config).is_err()
        );
    }

    #[test]
    fn test_inference_rejects_invalid_class_method_metadata() {
        let mut class_file = create_mock_class_file();
        let invalid_descriptor = class_file.constant_pool.add_utf8("invalid").unwrap();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let bad_code = static_method(vec![Instruction::Goto(i16::MAX)], 0, 0);
        assert!(TestInferenceVerifier::new(&class_file, &bad_code, &context, &config).is_err());

        let method = static_method(vec![Instruction::Return], 0, 0);
        let mut bad_class_file = class_file.clone();
        bad_class_file.this_class = 999;
        assert!(TestInferenceVerifier::new(&bad_class_file, &method, &context, &config).is_err());

        let mut bad_name = method.clone();
        bad_name.name_index = 999;
        assert!(TestInferenceVerifier::new(&class_file, &bad_name, &context, &config).is_err());

        let mut bad_descriptor_index = method;
        bad_descriptor_index.descriptor_index = 999;
        assert!(
            TestInferenceVerifier::new(&class_file, &bad_descriptor_index, &context, &config)
                .is_err()
        );

        let bad_descriptor_text = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            invalid_descriptor,
            vec![Instruction::Return],
            0,
            0,
            Vec::new(),
        );
        assert!(
            TestInferenceVerifier::new(&class_file, &bad_descriptor_text, &context, &config)
                .is_err()
        );
    }

    #[test]
    fn test_inference_exception_handler_rejects_missing_catch_type() {
        let class_file = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let invalid_catch = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![Instruction::Nop],
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 0,
                catch_type: 999,
            }],
        );
        let invalid_catch_verifier =
            inference_verifier(&class_file, &invalid_catch, &context, &config);
        let mut frames = AHashMap::default();
        let mut worklist = Worklist::new(1);
        assert!(
            invalid_catch_verifier
                .process_exception_handlers(0, &Frame::new(1, 1), &mut frames, &mut worklist)
                .is_err()
        );
    }

    #[test]
    fn test_constructor_and_parameter_initial_frames() {
        let mut class_file = create_mock_class_file();
        let init_name = class_file.constant_pool.add_utf8(CONSTRUCTOR_NAME).unwrap();
        let descriptor = class_file
            .constant_pool
            .add_utf8("(JDLTestClass;)V")
            .unwrap();
        let method = method_with(
            MethodAccessFlags::PUBLIC,
            descriptor,
            vec![Instruction::Return],
            0,
            7,
            Vec::new(),
        );
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let mut constructor = method;
        constructor.name_index = init_name;
        let verifier = inference_verifier(&class_file, &constructor, &context, &config);
        let frame = verifier.create_initial_frame().unwrap();
        assert_eq!(frame.locals[0], VerificationType::UninitializedThis);
        assert_eq!(frame.locals[1], VerificationType::Long);
        assert_eq!(frame.locals[2], VerificationType::Top);
        assert_eq!(frame.locals[3], VerificationType::Double);
        assert_eq!(frame.locals[4], VerificationType::Top);
        assert_eq!(
            frame.locals[5],
            VerificationType::Object(JavaString::from("TestClass"))
        );

        let small = method_with(
            MethodAccessFlags::PUBLIC,
            descriptor,
            vec![Instruction::Return],
            0,
            2,
            Vec::new(),
        );
        let small_verifier = inference_verifier(&class_file, &small, &context, &config);
        assert!(small_verifier.create_initial_frame().is_err());

        let int_descriptor = class_file.constant_pool.add_utf8("(I)V").unwrap();
        let no_local_slot = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            int_descriptor,
            vec![Instruction::Return],
            0,
            0,
            Vec::new(),
        );
        let mut no_local_slot_verifier =
            inference_verifier(&class_file, &no_local_slot, &context, &config);
        let error = no_local_slot_verifier.create_initial_frame().unwrap_err();
        assert_eq!(no_local_slot_verifier.verify().unwrap_err(), error);
        assert_eq!(
            no_local_slot_verifier.infer_stack_map_frames().unwrap_err(),
            error
        );
    }

    #[test]
    fn test_reference_instruction_dispatch() {
        let ReferenceClassFile {
            class_file,
            class_index,
            array_class_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        assert!(
            verifier
                .handle_reference_instruction(0, &Instruction::New(class_index), &mut frame)
                .unwrap()
        );
        assert_eq!(frame.pop().unwrap(), VerificationType::Uninitialized(0));

        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Newarray(ArrayType::Int), &mut frame)
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));

        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Anewarray(class_index), &mut frame)
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));

        frame.push(VerificationType::Integer).unwrap();
        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(
                0,
                &Instruction::Multianewarray(array_class_index, 2),
                &mut frame,
            )
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));
    }

    #[test]
    fn test_reference_instruction_dispatch_field_access() {
        let ReferenceClassFile {
            class_file,
            field_index,
            long_field_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Getfield(field_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame.push(VerificationType::Null).unwrap();
        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Putfield(field_index), &mut frame)
            .unwrap();

        verifier
            .handle_reference_instruction(0, &Instruction::Getstatic(long_field_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop_category2().unwrap(), VerificationType::Long);

        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Putstatic(field_index), &mut frame)
            .unwrap();
    }

    #[test]
    fn test_reference_instruction_dispatch_invoke() {
        let ReferenceClassFile {
            class_file,
            init_index,
            virtual_index,
            static_index,
            interface_index,
            dynamic_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Invokevirtual(virtual_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        verifier
            .handle_reference_instruction(0, &Instruction::Invokestatic(static_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(
                0,
                &Instruction::Invokeinterface(interface_index, 1),
                &mut frame,
            )
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame.push(VerificationType::Uninitialized(0)).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Invokespecial(init_index), &mut frame)
            .unwrap();

        verifier
            .handle_reference_instruction(0, &Instruction::Invokedynamic(dynamic_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);
    }

    #[test]
    fn test_reference_instruction_dispatch_type_ops() {
        let ReferenceClassFile {
            class_file,
            class_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Checkcast(class_index), &mut frame)
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Object(_)));

        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Instanceof(class_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame
            .push(VerificationType::Array(Box::new(VerificationType::Integer)))
            .unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Arraylength, &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        assert!(
            !verifier
                .handle_reference_instruction(0, &Instruction::Return, &mut frame)
                .unwrap()
        );
    }

    #[test]
    fn test_execute_instruction_dispatch_and_errors() {
        let ReferenceClassFile {
            class_file,
            class_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let verifier = inference_verifier(&class_file, &method, &context, &config);

        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Nop, Frame::new(4, 8))
                .is_ok()
        );

        let mut load = Frame::new(4, 8);
        load.locals[0] = VerificationType::Integer;
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Iload_0, load)
                .is_ok()
        );

        let mut stack = Frame::new(4, 8);
        stack.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Pop, stack)
                .is_ok()
        );

        let mut math = Frame::new(4, 8);
        math.push(VerificationType::Integer).unwrap();
        math.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Iadd, math)
                .is_ok()
        );

        let mut conversion = Frame::new(4, 8);
        conversion.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::I2l, conversion)
                .is_ok()
        );

        let mut comparison = Frame::new(4, 8);
        comparison.push_category2(VerificationType::Long).unwrap();
        comparison.push_category2(VerificationType::Long).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Lcmp, comparison)
                .is_ok()
        );

        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Return, Frame::new(4, 8))
                .is_ok()
        );
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Ireturn, Frame::new(4, 8))
                .is_err()
        );

        let mut throwing = Frame::new(4, 8);
        throwing
            .push(VerificationType::Object(JavaString::from(
                "java/lang/Throwable",
            )))
            .unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Athrow, throwing)
                .is_ok()
        );

        let mut reference = Frame::new(4, 8);
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::New(class_index), reference.clone())
                .is_ok()
        );
        reference.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Impdep1, reference)
                .is_err()
        );
    }

    #[test]
    fn test_exception_handlers_typed_catch_merge() {
        let mut class_file = create_mock_class_file();
        let catch_index = class_file
            .constant_pool
            .add_class("java/lang/Exception")
            .unwrap();
        let code = vec![Instruction::Nop, Instruction::Return];
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            code,
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 1,
                catch_type: catch_index,
            }],
        );
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let verifier = inference_verifier(&class_file, &method, &context, &config);
        let mut frames = AHashMap::default();
        let mut worklist = Worklist::new(2);
        let mut current = Frame::new(1, 1);
        current.locals[0] = VerificationType::Object(JavaString::from("java/lang/String"));
        let mut existing = Frame::new(1, 1);
        existing.locals[0] = VerificationType::Object(JavaString::from("java/lang/Integer"));
        existing
            .push(VerificationType::Object(JavaString::from(
                "java/lang/Exception",
            )))
            .unwrap();
        frames.insert(1, existing);
        verifier
            .process_exception_handlers(0, &current, &mut frames, &mut worklist)
            .unwrap();
        assert!(!worklist.is_empty());
    }

    #[test]
    fn test_exception_handler_validates_invokespecial() {
        let mut class_file = create_mock_class_file();
        let ordinary_method = class_file
            .constant_pool
            .add_method_ref(class_file.this_class, "ordinary", "()V")
            .unwrap();
        let context = MockContext::PERMISSIVE;
        let config = VerifierConfig::default();
        for (index, valid) in [(0, false), (ordinary_method, true)] {
            let method = method_with(
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                4,
                vec![Instruction::Invokespecial(index), Instruction::Return],
                1,
                1,
                vec![ExceptionTableEntry {
                    range_pc: 0..3,
                    handler_pc: 3,
                    catch_type: 0,
                }],
            );
            let verifier = inference_verifier(&class_file, &method, &context, &config);
            let mut current = Frame::new(1, 1);
            current.locals = vec![VerificationType::Integer];
            let mut frames = AHashMap::default();
            let mut worklist = Worklist::new(2);
            let result =
                verifier.process_exception_handlers(0, &current, &mut frames, &mut worklist);
            if valid {
                result.unwrap();
                assert_eq!(frames[&1].locals, current.locals);
                assert!(!worklist.is_empty());
            } else {
                assert!(result.is_err());
                assert!(frames.is_empty());
                assert!(worklist.is_empty());
            }
        }
    }

    #[test]
    fn test_exception_handlers_catch_all() {
        let class_file = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let catch_all = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![Instruction::Nop, Instruction::Return],
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 1,
                catch_type: 0,
            }],
        );
        let catch_all_verifier = inference_verifier(&class_file, &catch_all, &context, &config);
        let mut catch_all_frames = AHashMap::default();
        let mut catch_all_worklist = Worklist::new(2);
        catch_all_verifier
            .process_exception_handlers(
                0,
                &Frame::new(1, 1),
                &mut catch_all_frames,
                &mut catch_all_worklist,
            )
            .unwrap();
        assert!(catch_all_frames.contains_key(&1));

        let mut no_match_frames = AHashMap::default();
        let mut no_match_worklist = Worklist::new(2);
        catch_all_verifier
            .process_exception_handlers(
                1,
                &Frame::new(1, 1),
                &mut no_match_frames,
                &mut no_match_worklist,
            )
            .unwrap();
        assert!(no_match_worklist.is_empty());
    }

    #[test]
    fn test_exception_handlers_invalid_handler_pc() {
        let class_file = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let invalid_handler = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![Instruction::Nop, Instruction::Return],
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 99,
                catch_type: 0,
            }],
        );
        let invalid_handler_verifier =
            inference_verifier(&class_file, &invalid_handler, &context, &config);
        let mut invalid_frames = AHashMap::default();
        let mut invalid_worklist = Worklist::new(2);
        assert!(
            invalid_handler_verifier
                .process_exception_handlers(
                    0,
                    &Frame::new(1, 1),
                    &mut invalid_frames,
                    &mut invalid_worklist,
                )
                .is_err()
        );

        let low_iteration_config = VerifierConfig::default().with_max_inference_iterations(0);
        let low_iteration_method = static_method(vec![Instruction::Return], 0, 0);
        let mut low_iteration = inference_verifier(
            &class_file,
            &low_iteration_method,
            &context,
            &low_iteration_config,
        );
        assert!(low_iteration.verify().is_err());
    }

    #[test]
    fn test_inference_requeues_changed_merge_point() {
        let mut class_file = create_mock_class_file();
        let class_a = class_file.constant_pool.add_class("A").unwrap();
        let class_b = class_file.constant_pool.add_class("B").unwrap();
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![
                Instruction::Iconst_0,
                Instruction::Ifeq(10),
                Instruction::Aconst_null,
                Instruction::Checkcast(class_a),
                Instruction::Goto(7),
                Instruction::Aconst_null,
                Instruction::Checkcast(class_b),
                Instruction::Pop,
                Instruction::Return,
            ],
            1,
            0,
            Vec::new(),
        );
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        assert!(verifier.verify().is_ok());
    }

    #[test]
    fn test_inference_with_loop() {
        let class_file = create_mock_class_file();
        // Simple loop: iconst_0, istore_0, iload_0, iconst_1, iadd, istore_0, goto 2
        let code = vec![
            Instruction::Iconst_0, // 0
            Instruction::Istore_0, // 1
            Instruction::Iload_0,  // 2; loop target
            Instruction::Iconst_1, // 3
            Instruction::Iadd,     // 4
            Instruction::Pop,      // 5
            Instruction::Return,   // 6
        ];
        let code_attribute = Attribute::Code {
            name_index: 5,
            max_stack: 2,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        };

        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![code_attribute],
        };

        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let mut verifier =
            TestInferenceVerifier::new(&class_file, &method, &context, &config).unwrap();
        let result = verifier.verify();

        assert!(result.is_ok());
    }

    #[test]
    fn test_inference_max_iterations() {
        let class_file = create_mock_class_file();
        let code = vec![Instruction::Return];
        let code_attribute = Attribute::Code {
            name_index: 5,
            max_stack: 1,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        };

        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![code_attribute],
        };

        let config = VerifierConfig::default().with_max_inference_iterations(1);
        let context = MockContext::PERMISSIVE;

        let mut verifier =
            TestInferenceVerifier::new(&class_file, &method, &context, &config).unwrap();
        let result = verifier.verify();

        // Should succeed with just one instruction
        assert!(result.is_ok());
    }
}
