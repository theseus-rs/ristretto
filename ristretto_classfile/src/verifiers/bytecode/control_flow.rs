//! # Control Flow Analysis for Bytecode Verification
//!
//! This module provides control flow analysis utilities including:
//! - Basic block identification
//! - Control flow graph construction
//! - `StackMapTable` validation
//! - Instruction boundary validation
//!
//! # References
//!
//! - [JVMS §4.9 - Constraints on Java Virtual Machine Code](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.9)
//! - [JVMS §4.10.1 - Verification by Type Checking](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.1)

use crate::attributes::{ExceptionTableEntry, Instruction, LookupSwitch, TableSwitch};
use crate::verifiers::error::{Result, VerifyError};
use std::collections::VecDeque;

// Per-thread counters keep the allocation regression independent of parallel tests.
#[cfg(test)]
thread_local! {
    pub(crate) static CODE_INFO_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Information about the bytecode for control flow analysis.
///
/// This struct holds precomputed information about instruction boundaries
/// and provides efficient lookups for validation.
#[derive(Debug)]
pub struct CodeInfo {
    /// Mapping from instruction index to bytecode offset.
    instruction_offsets: Vec<u16>,

    /// Compact bitmap of instruction starts for O(1) boundary checks.
    valid_offsets: Vec<u64>,

    /// Total length of the code array in bytes.
    code_length: u16,

    /// Number of instructions.
    instruction_count: usize,
}

impl CodeInfo {
    /// Creates a new `CodeInfo` from instruction offsets.
    ///
    /// # Arguments
    ///
    /// * `instruction_offsets` - Vector of bytecode offsets for each instruction
    /// * `code_length` - Total length of the code array
    #[must_use]
    pub fn new(instruction_offsets: Vec<u16>, code_length: u16) -> Self {
        let mut valid_offsets = instruction_offsets
            .iter()
            .max()
            .map_or_else(Vec::new, |offset| vec![0; usize::from(*offset) / 64 + 1]);
        for &offset in &instruction_offsets {
            if let Some(bits) = valid_offsets.get_mut(usize::from(offset) / 64) {
                *bits |= 1u64 << (offset % 64);
            }
        }
        let instruction_count = instruction_offsets.len();
        Self {
            instruction_offsets,
            valid_offsets,
            code_length,
            instruction_count,
        }
    }

    /// Build instruction boundaries from a JVM code array.
    ///
    /// # Errors
    /// Returns an error if encoding fails or code exceeds the JVM size limit.
    pub fn from_code(code: &[Instruction]) -> Result<Self> {
        #[cfg(test)]
        CODE_INFO_BUILDS.update(|count| count + 1);
        let mut offsets = Vec::with_capacity(code.len());
        let mut length = 0;
        for instruction in code {
            instruction.validate_encoding()?;
            offsets.push(u16::try_from(length)?);
            length += instruction.byte_len(length);
            // Check each end before another instruction can overflow the accumulator.
            u16::try_from(length)?;
        }
        let info = Self::new(offsets, u16::try_from(length)?);
        for (&position, instruction) in info.instruction_offsets.iter().zip(code) {
            for relative in instruction.branch_offsets() {
                info.branch_target(position, relative)?;
            }
        }
        Ok(info)
    }

    /// Resolve and validate a signed branch offset relative to its opcode.
    ///
    /// # Errors
    /// Returns an error if the target is outside the code or inside an instruction.
    pub fn branch_target(&self, offset: u16, relative: i32) -> Result<u16> {
        let target = i64::from(offset) + i64::from(relative);
        let target = u16::try_from(target).map_err(|_| {
            VerifyError::VerifyError(format!("Branch target {target} is outside the code"))
        })?;
        if !self.is_valid_offset(target) {
            return Err(VerifyError::InvalidInstructionOffset(u32::from(target)));
        }
        Ok(target)
    }

    /// Returns the bytecode offset for an instruction index.
    ///
    /// # Arguments
    ///
    /// * `index` - The instruction index
    ///
    /// # Returns
    ///
    /// The bytecode offset, or `None` if out of bounds.
    #[inline]
    #[must_use]
    pub fn offset_at(&self, index: usize) -> Option<u16> {
        self.instruction_offsets.get(index).copied()
    }

    /// Returns the instruction index for a bytecode offset.
    ///
    /// # Arguments
    ///
    /// * `offset` - The bytecode offset
    ///
    /// # Returns
    ///
    /// The instruction index, or `None` if not a valid instruction boundary.
    #[must_use]
    pub fn index_at(&self, offset: u16) -> Option<usize> {
        self.instruction_offsets.binary_search(&offset).ok()
    }

    /// Checks if an offset is a valid instruction boundary.
    ///
    /// # Arguments
    ///
    /// * `offset` - The bytecode offset to check
    #[inline]
    #[must_use]
    pub fn is_valid_offset(&self, offset: u16) -> bool {
        self.valid_offsets
            .get(usize::from(offset) / 64)
            .is_some_and(|bits| bits & (1u64 << (offset % 64)) != 0)
    }

    /// Returns the total code length.
    #[inline]
    #[must_use]
    pub fn code_length(&self) -> u16 {
        self.code_length
    }

    /// Returns the number of instructions.
    #[inline]
    #[must_use]
    pub fn instruction_count(&self) -> usize {
        self.instruction_count
    }

    /// Returns a slice of all instruction offsets.
    #[inline]
    #[must_use]
    pub fn offsets(&self) -> &[u16] {
        &self.instruction_offsets
    }

    /// Validates that an offset is within code bounds and on an instruction boundary.
    ///
    /// # Arguments
    ///
    /// * `offset` - The offset to validate
    /// * `context` - Description of where the offset comes from (for error messages)
    ///
    /// # Errors
    ///
    /// Returns an error if the offset is invalid.
    pub fn validate_offset(&self, offset: u16, context: impl std::fmt::Display) -> Result<()> {
        if offset >= self.code_length {
            return Err(VerifyError::VerifyError(format!(
                "{context}: offset {offset} exceeds code length {}",
                self.code_length
            )));
        }
        if !self.is_valid_offset(offset) {
            return Err(VerifyError::VerifyError(format!(
                "{context}: offset {offset} is not an instruction boundary"
            )));
        }
        Ok(())
    }
}

/// Validates exception table entries.
///
/// Checks that all exception handler ranges and targets are valid according
/// to [JVMS §4.9.1](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.9.1).
///
/// # Arguments
///
/// * `exception_table` - The exception table to validate
/// * `code_info` - Information about instruction boundaries
///
/// # Errors
///
/// Returns an error if any exception table entry is invalid.
///
/// # JVMS Reference
///
/// - `start_pc` and `end_pc` must be valid instruction boundaries
/// - `start_pc` must be less than `end_pc`
/// - `handler_pc` must be a valid instruction boundary
///
/// # Errors
///
/// Returns a `VerifyError` if the exception table is malformed.
pub fn validate_exception_table(
    exception_table: &[ExceptionTableEntry],
    code_info: &CodeInfo,
) -> Result<()> {
    for (i, handler) in exception_table.iter().enumerate() {
        // Get start and end from range
        let start_pc = handler.range_pc.start;
        let end_pc = handler.range_pc.end;

        // start_pc must be a valid instruction boundary
        code_info.validate_offset(start_pc, format_args!("Exception handler {i} start_pc"))?;

        // end_pc can be code_length (exclusive end) or an instruction boundary
        if end_pc != code_info.code_length() && !code_info.is_valid_offset(end_pc) {
            return Err(VerifyError::VerifyError(format!(
                "Exception handler {i} end_pc {end_pc} is not valid"
            )));
        }

        // start_pc must be less than end_pc
        if start_pc >= end_pc {
            return Err(VerifyError::VerifyError(format!(
                "Exception handler {i}: start_pc ({start_pc}) must be < end_pc ({end_pc})"
            )));
        }

        // handler_pc must be a valid instruction boundary
        code_info.validate_offset(
            handler.handler_pc,
            format_args!("Exception handler {i} handler_pc"),
        )?;
    }

    Ok(())
}

/// Computes the successor offsets for an instruction.
///
/// This determines the possible next instructions considering:
/// - Fallthrough for sequential instructions
/// - Branch targets for conditional/unconditional jumps
/// - Switch targets
///
/// # Arguments
///
/// * `offset` - Current instruction offset
/// * `instruction` - The instruction to analyze
/// * `next_offset` - The next instruction offset for fallthrough
/// * `code_info` - Code boundary information
///
/// # Returns
///
/// A tuple of (successors, `falls_through`) where:
/// - successors: List of possible next instruction offsets
/// - `falls_through`: Whether the instruction falls through to the next
///
/// # Errors
///
/// Returns an error if branch targets are invalid.
pub fn compute_successors(
    offset: u16,
    instruction: &Instruction,
    next_offset: u16,
    code_info: &CodeInfo,
) -> Result<(Vec<u16>, bool)> {
    let mut successors = Vec::new();
    let falls_through =
        visit_explicit_successors(offset, instruction, next_offset, code_info, |target| {
            successors.push(target);
            Ok(())
        })?;

    // Add fallthrough successor if applicable
    if falls_through {
        successors.push(next_offset);
    }

    Ok((successors, falls_through))
}

/// Visits explicit branch/switch targets without allocating a successor vector,
/// validating fallthrough bounds and returning whether control falls through.
pub(crate) fn visit_explicit_successors(
    offset: u16,
    instruction: &Instruction,
    next_offset: u16,
    code_info: &CodeInfo,
    mut on_target: impl FnMut(u16) -> Result<()>,
) -> Result<bool> {
    let mut falls_through = true;

    match instruction {
        // Unconditional branches
        Instruction::Goto(target) => {
            on_target(code_info.branch_target(offset, i32::from(*target))?)?;
            falls_through = false;
        }
        Instruction::Goto_w(target) => {
            on_target(code_info.branch_target(offset, *target)?)?;
            falls_through = false;
        }

        // Returns and athrow don't have successors
        Instruction::Return
        | Instruction::Ireturn
        | Instruction::Lreturn
        | Instruction::Freturn
        | Instruction::Dreturn
        | Instruction::Areturn
        | Instruction::Athrow => {
            falls_through = false;
        }

        // Conditional branches
        Instruction::Ifeq(target)
        | Instruction::Ifne(target)
        | Instruction::Iflt(target)
        | Instruction::Ifge(target)
        | Instruction::Ifgt(target)
        | Instruction::Ifle(target)
        | Instruction::If_icmpeq(target)
        | Instruction::If_icmpne(target)
        | Instruction::If_icmplt(target)
        | Instruction::If_icmpge(target)
        | Instruction::If_icmpgt(target)
        | Instruction::If_icmple(target)
        | Instruction::If_acmpeq(target)
        | Instruction::If_acmpne(target)
        | Instruction::Ifnull(target)
        | Instruction::Ifnonnull(target) => {
            let resolved = code_info.branch_target(offset, i32::from(*target))?;
            if next_offset >= code_info.code_length() {
                return Err(VerifyError::VerifyError(format!(
                    "Instruction at offset {offset} falls off the end of code"
                )));
            }
            on_target(resolved)?;
            return Ok(true);
        }

        // Table switch
        Instruction::Tableswitch(table) => {
            visit_table_switch_successors(offset, table, code_info, &mut on_target)?;
            falls_through = false;
        }

        // Lookup switch
        Instruction::Lookupswitch(lookup) => {
            visit_lookup_switch_successors(offset, lookup, code_info, &mut on_target)?;
            falls_through = false;
        }

        // JSR/RET are rejected for class file version >= 51.0
        Instruction::Jsr(_)
        | Instruction::Jsr_w(_)
        | Instruction::Ret(_)
        | Instruction::Ret_w(_) => {
            return Err(VerifyError::VerifyError(
                "jsr/ret instructions are not allowed in class files version 51.0 or later"
                    .to_string(),
            ));
        }

        // All other instructions fall through
        _ => {}
    }

    if falls_through && next_offset >= code_info.code_length() {
        return Err(VerifyError::VerifyError(format!(
            "Instruction at offset {offset} falls off the end of code"
        )));
    }

    Ok(falls_through)
}

fn visit_table_switch_successors(
    offset: u16,
    table: &TableSwitch,
    code_info: &CodeInfo,
    on_target: &mut impl FnMut(u16) -> Result<()>,
) -> Result<()> {
    on_target(code_info.branch_target(offset, table.default)?)?;
    for &relative in &table.offsets {
        on_target(code_info.branch_target(offset, relative)?)?;
    }
    Ok(())
}

fn visit_lookup_switch_successors(
    offset: u16,
    lookup: &LookupSwitch,
    code_info: &CodeInfo,
    on_target: &mut impl FnMut(u16) -> Result<()>,
) -> Result<()> {
    on_target(code_info.branch_target(offset, lookup.default)?)?;
    for &relative in lookup.pairs.values() {
        on_target(code_info.branch_target(offset, relative)?)?;
    }
    Ok(())
}

/// Worklist-based algorithm state for dataflow analysis.
///
/// Uses a bitset for efficient tracking of which instructions need (re)processing.
#[derive(Debug)]
pub struct Worklist {
    /// Bitset tracking which instruction indices are in the worklist.
    in_worklist: Vec<bool>,

    /// Process pending predecessors before newly discovered joins. In particular,
    /// all queued switch arms can update a shared target before its first visit.
    queue: VecDeque<usize>,
}

impl Worklist {
    /// Creates a new worklist for the given number of instructions.
    #[must_use]
    pub fn new(instruction_count: usize) -> Self {
        Self {
            in_worklist: vec![false; instruction_count],
            queue: VecDeque::new(),
        }
    }

    /// Adds an instruction index to the worklist if not already present.
    pub fn add(&mut self, index: usize) {
        if let Some(in_worklist) = self.in_worklist.get_mut(index)
            && !*in_worklist
        {
            *in_worklist = true;
            self.queue.push_back(index);
        }
    }

    /// Removes and returns the next instruction index to process.
    #[must_use]
    pub fn pop(&mut self) -> Option<usize> {
        let idx = self.queue.pop_front()?;
        if let Some(in_worklist) = self.in_worklist.get_mut(idx) {
            *in_worklist = false;
        }
        Some(idx)
    }

    /// Checks if the worklist is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attributes::{LookupSwitch, TableSwitch};
    use indexmap::IndexMap;

    fn make_code_info() -> CodeInfo {
        // Simulates: offset 0, 1, 3, 6, 10 (instructions of various sizes)
        CodeInfo::new(vec![0, 1, 3, 6, 10], 12)
    }

    #[test]
    fn test_code_info_basics() {
        let info = make_code_info();

        assert_eq!(info.code_length(), 12);
        assert_eq!(info.instruction_count(), 5);
        assert_eq!(info.offsets(), &[0, 1, 3, 6, 10]);

        assert!(info.is_valid_offset(0));
        assert!(info.is_valid_offset(3));
        assert!(!info.is_valid_offset(2));
        assert!(!info.is_valid_offset(100));
    }

    #[test]
    fn test_code_info_index_lookup() {
        let info = make_code_info();

        assert_eq!(info.index_at(0), Some(0));
        assert_eq!(info.index_at(3), Some(2));
        assert_eq!(info.index_at(10), Some(4));
        assert_eq!(info.index_at(2), None);
    }

    #[test]
    fn test_code_info_offset_lookup() {
        let info = make_code_info();

        assert_eq!(info.offset_at(0), Some(0));
        assert_eq!(info.offset_at(2), Some(3));
        assert_eq!(info.offset_at(10), None);
    }

    #[test]
    fn test_validate_offset() {
        let info = make_code_info();

        assert!(info.validate_offset(0, "test").is_ok());
        assert!(info.validate_offset(6, "test").is_ok());

        // Out of bounds
        assert!(info.validate_offset(100, "test").is_err());

        // Not an instruction boundary
        assert!(info.validate_offset(2, "test").is_err());
    }

    #[test]
    fn test_validate_exception_table_valid() {
        let info = make_code_info();

        let handlers = vec![ExceptionTableEntry {
            range_pc: 0..6,
            handler_pc: 10,
            catch_type: 0,
        }];

        assert!(validate_exception_table(&handlers, &info).is_ok());
    }

    #[test]
    fn test_validate_exception_table_invalid_start() {
        let info = make_code_info();

        let handlers = vec![ExceptionTableEntry {
            range_pc: 2..6, // 2 is not valid
            handler_pc: 10,
            catch_type: 0,
        }];

        assert!(validate_exception_table(&handlers, &info).is_err());
    }

    #[test]
    fn test_validate_exception_table_invalid_range() {
        let info = make_code_info();

        #[expect(clippy::reversed_empty_ranges)]
        let handlers = vec![ExceptionTableEntry {
            range_pc: 6..3, // start >= end (empty range)
            handler_pc: 10,
            catch_type: 0,
        }];

        assert!(validate_exception_table(&handlers, &info).is_err());
    }

    #[test]
    fn test_validate_exception_table_invalid_end_and_handler() {
        let info = make_code_info();

        let invalid_end = vec![ExceptionTableEntry {
            range_pc: 0..2,
            handler_pc: 10,
            catch_type: 0,
        }];
        assert!(validate_exception_table(&invalid_end, &info).is_err());

        let invalid_handler = vec![ExceptionTableEntry {
            range_pc: 0..6,
            handler_pc: 2,
            catch_type: 0,
        }];
        assert!(validate_exception_table(&invalid_handler, &info).is_err());
    }

    #[test]
    fn test_compute_successors_all_branch_families() {
        let info = make_code_info();

        assert_eq!(
            compute_successors(0, &Instruction::Goto(3), 1, &info).unwrap(),
            (vec![3], false)
        );
        assert_eq!(
            compute_successors(1, &Instruction::Goto_w(5), 3, &info).unwrap(),
            (vec![6], false)
        );
        assert_eq!(
            compute_successors(0, &Instruction::Ifeq(10), 1, &info).unwrap(),
            (vec![10, 1], true)
        );
        assert_eq!(
            compute_successors(0, &Instruction::Return, 1, &info).unwrap(),
            (Vec::new(), false)
        );
        assert_eq!(
            compute_successors(0, &Instruction::Athrow, 1, &info).unwrap(),
            (Vec::new(), false)
        );

        let table = TableSwitch {
            default: 6,
            low: 4,
            high: 5,
            offsets: vec![1, 3],
        };
        assert_eq!(
            compute_successors(0, &Instruction::Tableswitch(Box::new(table)), 1, &info).unwrap(),
            (vec![6, 1, 3], false)
        );

        let mut pairs = IndexMap::new();
        pairs.insert(10, 1);
        pairs.insert(20, 3);
        let lookup = LookupSwitch { default: 6, pairs };
        assert_eq!(
            compute_successors(0, &Instruction::Lookupswitch(Box::new(lookup)), 1, &info).unwrap(),
            (vec![6, 1, 3], false)
        );

        assert_eq!(
            compute_successors(0, &Instruction::Iconst_0, 1, &info).unwrap(),
            (vec![1], true)
        );
    }

    #[test]
    fn test_compute_successors_error_paths() {
        let info = make_code_info();

        assert!(compute_successors(0, &Instruction::Goto(5), 1, &info).is_err());
        assert!(compute_successors(0, &Instruction::Goto_w(-1), 1, &info).is_err());
        assert!(compute_successors(0, &Instruction::Goto_w(5), 1, &info).is_err());
        assert!(compute_successors(0, &Instruction::Ifne(5), 1, &info).is_err());
        assert!(compute_successors(0, &Instruction::Jsr(1), 1, &info).is_err());
        assert!(compute_successors(0, &Instruction::Ret(0), 1, &info).is_err());
        assert!(compute_successors(10, &Instruction::Nop, 12, &info).is_err());
        assert!(compute_successors(10, &Instruction::Nop, 13, &info).is_err());

        let invalid_table_default = TableSwitch {
            default: 5,
            low: 0,
            high: 0,
            offsets: vec![0],
        };
        assert!(
            compute_successors(
                0,
                &Instruction::Tableswitch(Box::new(invalid_table_default)),
                1,
                &info
            )
            .is_err()
        );

        let table = TableSwitch {
            default: 3,
            low: 0,
            high: 0,
            offsets: vec![5],
        };
        assert!(
            compute_successors(0, &Instruction::Tableswitch(Box::new(table)), 1, &info).is_err()
        );

        let mut pairs = IndexMap::new();
        pairs.insert(10, 5);
        let lookup = LookupSwitch { default: 3, pairs };
        assert!(
            compute_successors(0, &Instruction::Lookupswitch(Box::new(lookup)), 1, &info).is_err()
        );

        let invalid_lookup_default = LookupSwitch {
            default: 5,
            pairs: IndexMap::from([(10, 0)]),
        };
        assert!(
            compute_successors(
                0,
                &Instruction::Lookupswitch(Box::new(invalid_lookup_default)),
                1,
                &info
            )
            .is_err()
        );
    }

    #[test]
    fn test_compute_successors_conditional_variants() {
        let info = make_code_info();
        for instruction in [
            Instruction::Iflt(3),
            Instruction::Ifge(3),
            Instruction::Ifgt(3),
            Instruction::Ifle(3),
            Instruction::If_icmpeq(3),
            Instruction::If_icmpne(3),
            Instruction::If_icmplt(3),
            Instruction::If_icmpge(3),
            Instruction::If_icmpgt(3),
            Instruction::If_icmple(3),
            Instruction::If_acmpeq(3),
            Instruction::If_acmpne(3),
            Instruction::Ifnull(3),
            Instruction::Ifnonnull(3),
        ] {
            assert_eq!(
                compute_successors(0, &instruction, 1, &info).unwrap(),
                (vec![3, 1], true)
            );
        }
    }

    #[test]
    fn test_worklist() {
        let mut worklist = Worklist::new(10);

        assert!(worklist.is_empty());

        worklist.add(5);
        worklist.add(3);
        worklist.add(5); // Duplicate, should be ignored

        assert!(!worklist.is_empty());

        assert_eq!(worklist.pop(), Some(5));
        worklist.add(5);
        assert_eq!(worklist.pop(), Some(3));
        assert_eq!(worklist.pop(), Some(5));

        assert!(worklist.is_empty());
        assert_eq!(worklist.pop(), None);

        // Out-of-bounds add is ignored
        worklist.add(999);
        assert!(worklist.is_empty());

        // Conditional branch falling off the end of code
        let info = make_code_info();
        assert!(compute_successors(10, &Instruction::Ifeq(-10), 12, &info).is_err());
        assert_eq!(CodeInfo::new(vec![], 0).code_length(), 0);
    }

    #[test]
    fn test_signed_byte_targets() {
        let info = make_code_info();
        assert_eq!(info.branch_target(3, 7).unwrap(), 10);
        assert_eq!(info.branch_target(3, -2).unwrap(), 1);
        assert_eq!(info.branch_target(3, 0).unwrap(), 3);
        assert!(info.branch_target(0, -1).is_err());
        assert!(info.branch_target(0, 2).is_err());
        assert!(info.branch_target(3, i32::MAX).is_err());
        assert!(info.branch_target(3, i32::MIN).is_err());
    }

    #[test]
    fn branch_validation_uses_byte_boundaries_without_narrowing_absolute_targets()
    -> crate::Result<()> {
        let mut backward = vec![Instruction::Nop; 32768];
        backward.push(Instruction::Goto(i16::MIN));
        let info = CodeInfo::from_code(&backward)?;
        assert_eq!(info.branch_target(32768, i32::from(i16::MIN))?, 0);

        let mut forward = vec![Instruction::Goto(i16::MAX)];
        forward.extend(vec![Instruction::Nop; 32764]);
        forward.push(Instruction::Return);
        assert_eq!(
            CodeInfo::from_code(&forward)?.branch_target(0, 32767)?,
            32767
        );

        let mut wide = vec![Instruction::Goto_w(40005)];
        wide.extend(vec![Instruction::Nop; 40000]);
        wide.push(Instruction::Goto_w(-40005));
        let info = CodeInfo::from_code(&wide)?;
        assert_eq!(info.branch_target(0, 40005)?, 40005);
        assert_eq!(info.branch_target(40005, -40005)?, 0);

        for code in [
            vec![Instruction::Goto(1), Instruction::Return],
            vec![Instruction::Goto(3)],
            vec![Instruction::Goto(-1)],
            vec![Instruction::Goto_w(i32::MAX)],
            vec![Instruction::Goto_w(i32::MIN)],
            vec![
                Instruction::Goto(4),
                Instruction::Iload_w(256),
                Instruction::Return,
            ],
        ] {
            assert!(CodeInfo::from_code(&code).is_err(), "{code:?}");
        }
        Ok(())
    }
}
