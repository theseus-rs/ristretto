use super::FastPathVerifier;
use crate::attributes::Instruction;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};

struct StackMapWorkState {
    anchor_states: Vec<Option<Frame>>,
    worklist: Vec<usize>,
    visited: Vec<bool>,
}

impl<C: VerificationContext> FastPathVerifier<'_, C> {
    /// Core verification using StackMapTable-driven algorithm.
    pub(super) fn verify_with_stackmaps(&mut self, initial_frame: &Frame) -> Result<()> {
        let mut state = StackMapWorkState {
            anchor_states: self.initialize_anchor_states(initial_frame)?,
            worklist: self
                .stack_map_table
                .frames()
                .filter_map(|f| self.code_info.index_at(f.offset))
                .chain(std::iter::once(0))
                .collect(),
            visited: vec![false; self.code_info.instruction_count()],
        };

        while let Some(start_index) = state.worklist.pop() {
            self.process_worklist_entry(start_index, &mut state)?;
        }

        Ok(())
    }

    fn initialize_anchor_states(&self, initial_frame: &Frame) -> Result<Vec<Option<Frame>>> {
        let mut anchor_states: Vec<Option<Frame>> = vec![None; self.code_info.instruction_count()];
        let initial_anchor = anchor_states
            .get_mut(0)
            .ok_or_else(|| VerifyError::VerifyError("Missing initial instruction".to_string()))?;
        *initial_anchor = Some(initial_frame.clone());

        for decoded in self.stack_map_table.frames() {
            if let Some(index) = self.code_info.index_at(decoded.offset) {
                let frame = self
                    .stack_map_table
                    .to_frame(decoded, self.max_locals, self.max_stack);
                let anchor = anchor_states.get_mut(index).ok_or_else(|| {
                    VerifyError::VerifyError(format!("Invalid stack map index {index}"))
                })?;
                if index == 0 {
                    self.validate_frame_compatibility(initial_frame, &frame, 0)?;
                }
                *anchor = Some(frame);
            }
        }

        Ok(anchor_states)
    }

    fn process_worklist_entry(
        &mut self,
        start_index: usize,
        state: &mut StackMapWorkState,
    ) -> Result<()> {
        if Self::is_visited(&state.visited, start_index, "worklist")? {
            return Ok(());
        }

        let start_frame = state
            .anchor_states
            .get(start_index)
            .and_then(Clone::clone)
            .ok_or_else(|| VerifyError::VerifyError("Missing frame".to_string()))?;

        self.process_straight_line(start_index, start_frame, state)
    }

    fn process_straight_line(
        &mut self,
        start_index: usize,
        start_frame: Frame,
        state: &mut StackMapWorkState,
    ) -> Result<()> {
        let mut current_frame = start_frame;
        let mut index = start_index;

        while index < self.code.len() {
            let offset = self.instruction_offset(index)?;
            if index != start_index && self.is_anchor_point(offset) {
                self.validate_and_queue_anchor(index, offset, &current_frame, state)?;
                break;
            }

            Self::mark_visited(&mut state.visited, index)?;
            self.log_pre_instruction_frame(offset, &current_frame);
            let instruction = self.instruction_at(index)?;

            let (next_frame, falls_through) =
                self.execute_instruction_step(offset, index, instruction, &current_frame, state)?;

            if !falls_through {
                break;
            }
            current_frame = next_frame;
            index += 1;
        }

        Ok(())
    }

    fn validate_and_queue_anchor(
        &self,
        index: usize,
        offset: u16,
        current_frame: &Frame,
        state: &mut StackMapWorkState,
    ) -> Result<()> {
        let changed =
            self.handle_successor(index, offset, current_frame, &mut state.anchor_states)?;
        if changed {
            Self::reset_visited(&mut state.visited, index)?;
        }

        if !Self::is_visited(&state.visited, index, "instruction")? {
            state.worklist.push(index);
        }
        Ok(())
    }

    fn execute_instruction_step(
        &self,
        offset: u16,
        index: usize,
        instruction: &Instruction,
        current_frame: &Frame,
        state: &mut StackMapWorkState,
    ) -> Result<(Frame, bool)> {
        let next_offset = self.next_offset(index);
        let (next_frame, successors, falls_through) =
            self.execute_instruction(offset, index, instruction, current_frame.clone())?;

        self.process_exception_handlers(
            offset,
            current_frame,
            &mut state.anchor_states,
            &mut state.worklist,
        )?;
        self.queue_successors(&successors, next_offset, falls_through, &next_frame, state)?;

        Ok((next_frame, falls_through))
    }

    fn queue_successors(
        &self,
        successors: &[u16],
        next_offset: u16,
        falls_through: bool,
        next_frame: &Frame,
        state: &mut StackMapWorkState,
    ) -> Result<()> {
        for succ_offset in successors {
            if *succ_offset == next_offset && falls_through {
                continue;
            }
            let succ_index = self
                .code_info
                .index_at(*succ_offset)
                .ok_or_else(|| VerifyError::VerifyError("Invalid successor".to_string()))?;
            let changed = self.handle_successor(
                succ_index,
                *succ_offset,
                next_frame,
                &mut state.anchor_states,
            )?;
            if changed {
                Self::reset_visited(&mut state.visited, succ_index)?;
            }
            if !Self::is_visited(&state.visited, succ_index, "successor")? {
                state.worklist.push(succ_index);
            }
        }
        Ok(())
    }

    fn instruction_offset(&self, index: usize) -> Result<u16> {
        self.code_info
            .offset_at(index)
            .ok_or_else(|| VerifyError::VerifyError("Invalid index".to_string()))
    }

    fn instruction_at(&self, index: usize) -> Result<&Instruction> {
        self.code
            .get(index)
            .ok_or_else(|| VerifyError::VerifyError(format!("Invalid instruction index {index}")))
    }

    fn next_offset(&self, index: usize) -> u16 {
        self.code_info
            .offset_at(index + 1)
            .unwrap_or_else(|| self.code_info.code_length())
    }

    fn log_pre_instruction_frame(&mut self, offset: u16, current_frame: &Frame) {
        if self.trace.is_enabled() {
            self.trace.log_anchor(offset, current_frame);
        }
    }

    fn is_visited(visited: &[bool], index: usize, label: &str) -> Result<bool> {
        visited
            .get(index)
            .copied()
            .ok_or_else(|| VerifyError::VerifyError(format!("Invalid {label} index {index}")))
    }

    fn mark_visited(visited: &mut [bool], index: usize) -> Result<()> {
        let visited_entry = visited.get_mut(index).ok_or_else(|| {
            VerifyError::VerifyError(format!("Invalid instruction index {index}"))
        })?;
        *visited_entry = true;
        Ok(())
    }

    fn reset_visited(visited: &mut [bool], index: usize) -> Result<()> {
        let entry = visited.get_mut(index).ok_or_else(|| {
            VerifyError::VerifyError(format!("Invalid instruction index {index}"))
        })?;
        *entry = false;
        Ok(())
    }

    /// Checks if an offset is an anchor point (`StackMapTable` frame, jump target, or handler).
    fn is_anchor_point(&self, offset: u16) -> bool {
        self.stack_map_table.has_frame_at(offset)
            || self.jump_targets.contains(&offset)
            || self.handler_entries.contains(&offset)
    }

    /// Checks if an offset is a merge point (multiple predecessors possible).
    fn is_merge_point(&self, offset: u16) -> bool {
        self.jump_targets.contains(&offset) || self.handler_entries.contains(&offset)
    }

    /// Handles a successor during verification.
    pub(super) fn handle_successor(
        &self,
        succ_index: usize,
        succ_offset: u16,
        next_frame: &Frame,
        anchor_states: &mut [Option<Frame>],
    ) -> Result<bool> {
        // Check if there's a StackMapTable frame
        let anchor_state = anchor_states.get_mut(succ_index).ok_or_else(|| {
            VerifyError::VerifyError(format!("Invalid successor index {succ_index}"))
        })?;
        if let Some(decoded) = self.stack_map_table.get(succ_offset) {
            let expected = self
                .stack_map_table
                .to_frame(decoded, self.max_locals, self.max_stack);
            self.validate_frame_compatibility(next_frame, &expected, succ_offset)?;
            *anchor_state = Some(expected);
        } else if self.is_merge_point(succ_offset) {
            // Merge point without StackMapTable frame
            if !self.allows_inference_fallback() {
                return Err(VerifyError::VerifyError(format!(
                    "Merge point at offset {succ_offset} requires StackMapTable frame"
                )));
            }
            // Store computed frame for merge
            if let Some(existing) = anchor_state.as_mut() {
                return existing.merge(next_frame, self.context);
            }
            *anchor_state = Some(next_frame.clone());
            return Ok(true);
        } else {
            *anchor_state = Some(next_frame.clone());
        }
        Ok(false)
    }

    /// Validates that the computed frame is compatible with the expected frame.
    pub(super) fn validate_frame_compatibility(
        &self,
        computed: &Frame,
        expected: &Frame,
        offset: u16,
    ) -> Result<()> {
        if computed.this_uninitialized && !expected.this_uninitialized {
            return Err(VerifyError::VerifyError(format!(
                "Constructor initialization state mismatch at offset {offset}"
            )));
        }
        // Stack depths must match
        if computed.stack.len() != expected.stack.len() {
            let computed_len = computed.stack.len();
            let expected_len = expected.stack.len();
            return Err(VerifyError::VerifyError(format!(
                "Stack depth mismatch at offset {offset}: computed {computed_len} vs expected {expected_len}"
            )));
        }

        // Validate stack types are assignable
        for (i, (comp_type, exp_type)) in computed.stack.iter().zip(&expected.stack).enumerate() {
            if comp_type.is_assignable_to(exp_type, self.context)? {
                continue;
            }
            let message = format!(
                "Stack type mismatch at offset {offset}, slot {i}: {comp_type} not assignable to {exp_type}"
            );
            return Err(VerifyError::VerifyError(message));
        }

        // Validate local types are assignable (for used locals)
        let min_locals = computed.locals.len().min(expected.locals.len());
        for (i, (comp_type, exp_type)) in computed
            .locals
            .iter()
            .zip(&expected.locals)
            .take(min_locals)
            .enumerate()
        {
            // Top is compatible with anything
            if *exp_type == VerificationType::Top {
                continue;
            }

            if comp_type.is_assignable_to(exp_type, self.context)? {
                continue;
            }
            let message = format!(
                "Local type mismatch at offset {offset}, local {i}: {comp_type} not assignable to {exp_type}"
            );
            return Err(VerifyError::VerifyError(message));
        }

        Ok(())
    }
}
