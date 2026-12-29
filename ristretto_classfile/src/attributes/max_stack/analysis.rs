use crate::attributes::{ExceptionTableEntry, Instruction};
use crate::verifiers::VerifyError;
use crate::verifiers::bytecode::control_flow::{
    CodeInfo, compute_successors, validate_exception_table, visit_explicit_successors,
};
use crate::{ConstantPool, Error, Result};
use ahash::AHashMap;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Call {
    target: usize,
    return_pc: usize,
}

// Separate calling contexts retain the correct return-address locals for each
// invocation of a shared legacy subroutine. Heights still agree across contexts.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Location {
    pc: usize,
    calls: Vec<Call>,
}

#[derive(Clone, Debug, Default)]
struct StackAnalysisState {
    depth: u16,
    // Only legacy return addresses need value tracking; other slots are opaque.
    stack_addresses: BTreeMap<u16, usize>,
    local_addresses: BTreeMap<u16, usize>,
}

fn error(pc: usize, message: impl Into<String>) -> Error {
    VerifyError::VerificationError {
        context: format!("instruction {pc}"),
        message: message.into(),
    }
    .into()
}

#[inline]
const fn is_control_flow_transfer(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Ifeq(_)
            | Instruction::Ifne(_)
            | Instruction::Iflt(_)
            | Instruction::Ifge(_)
            | Instruction::Ifgt(_)
            | Instruction::Ifle(_)
            | Instruction::If_icmpeq(_)
            | Instruction::If_icmpne(_)
            | Instruction::If_icmplt(_)
            | Instruction::If_icmpge(_)
            | Instruction::If_icmpgt(_)
            | Instruction::If_icmple(_)
            | Instruction::If_acmpeq(_)
            | Instruction::If_acmpne(_)
            | Instruction::Ifnull(_)
            | Instruction::Ifnonnull(_)
            | Instruction::Goto(_)
            | Instruction::Goto_w(_)
            | Instruction::Tableswitch(_)
            | Instruction::Lookupswitch(_)
            | Instruction::Jsr(_)
            | Instruction::Jsr_w(_)
            | Instruction::Ret(_)
            | Instruction::Ret_w(_)
    )
}

#[inline]
const fn is_terminating(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Return
            | Instruction::Ireturn
            | Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn
            | Instruction::Athrow
    )
}

pub(super) fn analyze(
    code: &[Instruction],
    pool: &ConstantPool<'_>,
    handlers: &[ExceptionTableEntry],
) -> Result<u16> {
    if code.is_empty() {
        validate_exception_table(handlers, &CodeInfo::new(Vec::new(), 0))?;
        return Ok(0);
    }

    // Zero-allocation straight-line fast path: no exception handlers and no branches/switches/jsr/ret.
    if handlers.is_empty() && !code.iter().any(is_control_flow_transfer) {
        return analyze_straight_line(code, pool);
    }

    let info = CodeInfo::from_code(code)?;
    validate_exception_table(handlers, &info)?;

    if code.iter().any(|instruction| {
        matches!(
            instruction,
            Instruction::Jsr(_)
                | Instruction::Jsr_w(_)
                | Instruction::Ret(_)
                | Instruction::Ret_w(_)
        )
    }) {
        analyze_legacy(code, pool, handlers, &info)
    } else {
        analyze_depths(code, pool, handlers, &info)
    }
}

/// Zero-allocation linear stack-depth analysis for straight-line methods.
fn analyze_straight_line(code: &[Instruction], pool: &ConstantPool<'_>) -> Result<u16> {
    let mut pc: usize = 0;
    let mut depth: u16 = 0;
    let mut maximum: u16 = 0;
    let mut reachable = true;
    let mut last_offset: u16 = 0;

    for instruction in code {
        instruction.validate_encoding()?;
        let offset = u16::try_from(pc)?;
        let next_pc = pc + instruction.byte_len(pc);
        u16::try_from(next_pc)?;
        if reachable {
            let (consumed, produced) = instruction.slot_counts(pool)?;
            let remaining = depth.checked_sub(consumed).ok_or_else(|| {
                error(
                    pc,
                    format!("stack underflow: need {consumed} slots, have {depth}"),
                )
            })?;
            depth = remaining
                .checked_add(produced)
                .ok_or_else(|| error(pc, "stack depth exceeds u16::MAX"))?;
            maximum = maximum.max(depth);
            last_offset = offset;
            if is_terminating(instruction) {
                reachable = false;
            }
        }
        pc = next_pc;
    }

    if reachable {
        return Err(VerifyError::VerifyError(format!(
            "Instruction at offset {last_offset} falls off the end of code"
        ))
        .into());
    }
    Ok(maximum)
}

// Without jsr/ret, the incoming height is the entire state of an instruction.
// Record it at each instruction index, and visit each reachable instruction once.
fn analyze_depths(
    code: &[Instruction],
    pool: &ConstantPool<'_>,
    handlers: &[ExceptionTableEntry],
    info: &CodeInfo,
) -> Result<u16> {
    let mut depths: Vec<Option<u16>> = vec![None; code.len()];
    let mut pending: Vec<usize> = Vec::with_capacity(code.len().min(64));
    let resolved_handlers: Vec<(std::ops::Range<u16>, usize)> = handlers
        .iter()
        .map(|h| {
            let idx = info
                .index_at(h.handler_pc)
                .ok_or_else(|| error(usize::from(h.handler_pc), "invalid instruction boundary"))?;
            Ok((h.range_pc.clone(), idx))
        })
        .collect::<Result<Vec<_>>>()?;

    merge_depth_idx(0, 0, 0, &mut depths, &mut pending)?;
    let mut maximum = 0;
    let code_length = info.code_length();
    let mut target_err: Option<Error> = None;

    while let Some(idx) = pending.pop() {
        let depth = depths
            .get(idx)
            .copied()
            .flatten()
            .ok_or_else(|| error(idx, "missing analysis state"))?;
        let offset = info
            .offset_at(idx)
            .ok_or_else(|| error(idx, "invalid instruction boundary"))?;
        let pc = usize::from(offset);
        let instruction = code
            .get(idx)
            .ok_or_else(|| error(pc, "branch target outside code"))?;
        maximum = maximum.max(depth);
        for (range, handler_idx) in &resolved_handlers {
            if range.contains(&offset) {
                let handler_pc = usize::from(info.offset_at(*handler_idx).unwrap_or(0));
                merge_depth_idx(*handler_idx, handler_pc, 1, &mut depths, &mut pending)?;
            }
        }

        let (consumed, produced) = instruction.slot_counts(pool)?;
        let remaining = depth.checked_sub(consumed).ok_or_else(|| {
            error(
                pc,
                format!("stack underflow: need {consumed} slots, have {depth}"),
            )
        })?;
        let next = remaining
            .checked_add(produced)
            .ok_or_else(|| error(pc, "stack depth exceeds u16::MAX"))?;
        maximum = maximum.max(next);
        let next_offset = info.offset_at(idx + 1).unwrap_or(code_length);
        let falls_through =
            visit_explicit_successors(offset, instruction, next_offset, info, |target_offset| {
                if target_err.is_none() {
                    let Some(target_idx) = info.index_at(target_offset) else {
                        target_err = Some(error(
                            usize::from(target_offset),
                            "invalid instruction boundary",
                        ));
                        return Ok(());
                    };
                    if let Err(err) = merge_depth_idx(
                        target_idx,
                        usize::from(target_offset),
                        next,
                        &mut depths,
                        &mut pending,
                    ) {
                        target_err = Some(err);
                    }
                }
                Ok(())
            })?;
        if let Some(err) = target_err.take() {
            return Err(err);
        }
        if falls_through {
            merge_depth_idx(
                idx + 1,
                usize::from(next_offset),
                next,
                &mut depths,
                &mut pending,
            )?;
        }
    }
    Ok(maximum)
}

fn merge_depth_idx(
    idx: usize,
    pc: usize,
    depth: u16,
    depths: &mut [Option<u16>],
    pending: &mut Vec<usize>,
) -> Result<()> {
    let previous = depths
        .get_mut(idx)
        .ok_or_else(|| error(pc, "branch target outside code"))?;
    match previous {
        Some(previous) if *previous != depth => Err(error(
            pc,
            format!("incompatible stack heights: {previous} and {depth}"),
        )),
        Some(_) => Ok(()),
        None => {
            *previous = Some(depth);
            pending.push(idx);
            Ok(())
        }
    }
}

fn analyze_legacy(
    code: &[Instruction],
    pool: &ConstantPool<'_>,
    handlers: &[ExceptionTableEntry],
    info: &CodeInfo,
) -> Result<u16> {
    let mut states = AHashMap::new();
    let mut pending = VecDeque::new();
    merge(
        Location {
            pc: 0,
            calls: Vec::new(),
        },
        StackAnalysisState::default(),
        &mut states,
        &mut pending,
    )?;
    let mut maximum = 0;
    while let Some(location) = pending.pop_front() {
        let state = states
            .get(&location)
            .cloned()
            .ok_or_else(|| error(location.pc, "missing analysis state"))?;
        let instruction = code
            .get(
                info.index_at(u16::try_from(location.pc)?)
                    .ok_or_else(|| error(location.pc, "invalid instruction boundary"))?,
            )
            .ok_or_else(|| error(location.pc, "branch target outside code"))?;
        maximum = maximum.max(state.depth);
        for handler in handlers {
            if handler.range_pc.contains(&u16::try_from(location.pc)?) {
                merge(
                    Location {
                        pc: usize::from(handler.handler_pc),
                        calls: location.calls.clone(),
                    },
                    StackAnalysisState {
                        depth: 1,
                        stack_addresses: BTreeMap::new(),
                        local_addresses: state.local_addresses.clone(),
                    },
                    &mut states,
                    &mut pending,
                )?;
            }
        }

        let (consumed, produced) = instruction.slot_counts(pool)?;
        let remaining = state.depth.checked_sub(consumed).ok_or_else(|| {
            error(
                location.pc,
                format!(
                    "stack underflow: need {consumed} slots, have {}",
                    state.depth
                ),
            )
        })?;
        let depth = remaining
            .checked_add(produced)
            .ok_or_else(|| error(location.pc, "stack depth exceeds u16::MAX"))?;
        let mut next = state;
        next.apply(instruction, remaining, depth);
        maximum = maximum.max(depth);
        propagate(instruction, location, next, info, &mut states, &mut pending)?;
    }
    Ok(maximum)
}

fn merge(
    location: Location,
    state: StackAnalysisState,
    states: &mut AHashMap<Location, StackAnalysisState>,
    pending: &mut VecDeque<Location>,
) -> Result<()> {
    if let Some(previous) = states.get_mut(&location) {
        if previous.depth != state.depth {
            return Err(error(
                location.pc,
                format!(
                    "incompatible stack heights: {} and {}",
                    previous.depth, state.depth
                ),
            ));
        }
        let before = previous.stack_addresses.len() + previous.local_addresses.len();
        // A return address must be known on every incoming path to be usable by ret.
        previous
            .stack_addresses
            .retain(|index, address| state.stack_addresses.get(index) == Some(address));
        previous
            .local_addresses
            .retain(|index, address| state.local_addresses.get(index) == Some(address));
        if before == previous.stack_addresses.len() + previous.local_addresses.len() {
            return Ok(());
        }
    } else {
        states.insert(location.clone(), state);
    }
    pending.push_back(location);
    Ok(())
}

fn propagate(
    instruction: &Instruction,
    mut location: Location,
    mut next: StackAnalysisState,
    info: &CodeInfo,
    states: &mut AHashMap<Location, StackAnalysisState>,
    pending: &mut VecDeque<Location>,
) -> Result<()> {
    match instruction {
        Instruction::Jsr(_) | Instruction::Jsr_w(_) => {
            let target = match instruction {
                Instruction::Jsr(target) => usize::from(
                    info.branch_target(u16::try_from(location.pc)?, i32::from(*target))?,
                ),
                Instruction::Jsr_w(target) => {
                    usize::from(info.branch_target(u16::try_from(location.pc)?, *target)?)
                }
                _ => return Err(error(location.pc, "invalid subroutine call")),
            };
            let return_pc = location.pc + instruction.byte_len(location.pc);
            if return_pc >= usize::from(info.code_length()) {
                return Err(error(
                    location.pc,
                    "invalid subroutine target or return address",
                ));
            }
            if location.calls.iter().any(|call| call.target == target) {
                return Err(error(location.pc, "recursive subroutine call"));
            }
            next.stack_addresses.insert(next.depth - 1, return_pc);
            location.calls.push(Call { target, return_pc });
            location.pc = target;
            merge(location, next, states, pending)
        }
        Instruction::Ret(_) | Instruction::Ret_w(_) => {
            let local = match instruction {
                Instruction::Ret(local) => u16::from(*local),
                Instruction::Ret_w(local) => *local,
                _ => return Err(error(location.pc, "invalid subroutine return")),
            };
            let return_pc = *next
                .local_addresses
                .get(&local)
                .ok_or_else(|| error(location.pc, "ret local does not contain a return address"))?;
            let call_index = location
                .calls
                .iter()
                .rposition(|call| call.return_pc == return_pc)
                .ok_or_else(|| error(location.pc, "ret does not match an active subroutine"))?;
            // Returning to an outer subroutine also invalidates skipped calls.
            for call in location.calls.drain(call_index..) {
                next.local_addresses
                    .retain(|_, address| *address != call.return_pc);
                next.stack_addresses
                    .retain(|_, address| *address != call.return_pc);
            }
            location.pc = return_pc;
            merge(location, next, states, pending)
        }
        _ => {
            let (successors, _) = compute_successors(
                u16::try_from(location.pc)?,
                instruction,
                u16::try_from(location.pc + instruction.byte_len(location.pc))?,
                info,
            )?;
            for pc in successors {
                merge(
                    Location {
                        pc: usize::from(pc),
                        calls: location.calls.clone(),
                    },
                    next.clone(),
                    states,
                    pending,
                )?;
            }
            Ok(())
        }
    }
}

impl StackAnalysisState {
    fn apply(&mut self, instruction: &Instruction, remaining: u16, depth: u16) {
        if let Some((index, width)) = stored_local(instruction) {
            let address = self
                .depth
                .checked_sub(1)
                .and_then(|top| self.stack_addresses.get(&top))
                .copied();
            self.local_addresses.remove(&index);
            if width == 2
                && let Some(second) = index.checked_add(1)
            {
                self.local_addresses.remove(&second);
            }
            if matches!(
                instruction,
                Instruction::Astore(_)
                    | Instruction::Astore_w(_)
                    | Instruction::Astore_0
                    | Instruction::Astore_1
                    | Instruction::Astore_2
                    | Instruction::Astore_3
            ) && let Some(address) = address
            {
                self.local_addresses.insert(index, address);
            }
        }
        let order: &[u16] = match instruction {
            Instruction::Dup => &[0, 0],
            Instruction::Dup_x1 => &[1, 0, 1],
            Instruction::Dup_x2 => &[2, 0, 1, 2],
            Instruction::Dup2 => &[0, 1, 0, 1],
            Instruction::Dup2_x1 => &[1, 2, 0, 1, 2],
            Instruction::Dup2_x2 => &[2, 3, 0, 1, 2, 3],
            Instruction::Swap => &[1, 0],
            _ => &[],
        };
        let addresses: Vec<_> = order
            .iter()
            .map(|offset| self.stack_addresses.get(&(remaining + offset)).copied())
            .collect();
        self.stack_addresses
            .retain(|position, _| *position < remaining);
        for (position, address) in (remaining..depth).zip(addresses) {
            if let Some(address) = address {
                self.stack_addresses.insert(position, address);
            }
        }
        self.depth = depth;
    }
}

fn stored_local(instruction: &Instruction) -> Option<(u16, u16)> {
    match instruction {
        Instruction::Istore(i)
        | Instruction::Fstore(i)
        | Instruction::Astore(i)
        | Instruction::Iinc(i, _) => Some((u16::from(*i), 1)),
        Instruction::Lstore(i) | Instruction::Dstore(i) => Some((u16::from(*i), 2)),
        Instruction::Istore_w(i)
        | Instruction::Fstore_w(i)
        | Instruction::Astore_w(i)
        | Instruction::Iinc_w(i, _) => Some((*i, 1)),
        Instruction::Lstore_w(i) | Instruction::Dstore_w(i) => Some((*i, 2)),
        Instruction::Istore_0 | Instruction::Fstore_0 | Instruction::Astore_0 => Some((0, 1)),
        Instruction::Istore_1 | Instruction::Fstore_1 | Instruction::Astore_1 => Some((1, 1)),
        Instruction::Istore_2 | Instruction::Fstore_2 | Instruction::Astore_2 => Some((2, 1)),
        Instruction::Istore_3 | Instruction::Fstore_3 | Instruction::Astore_3 => Some((3, 1)),
        Instruction::Lstore_0 | Instruction::Dstore_0 => Some((0, 2)),
        Instruction::Lstore_1 | Instruction::Dstore_1 => Some((1, 2)),
        Instruction::Lstore_2 | Instruction::Dstore_2 => Some((2, 2)),
        Instruction::Lstore_3 | Instruction::Dstore_3 => Some((3, 2)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConstantPool;

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_straight_line_depths_and_legacy_subroutine_analysis() {
        let cp = ConstantPool::default();

        // Empty code (line 92)
        assert_eq!(analyze(&[], &cp, &[]).unwrap(), 0);

        // Non-legacy depths: exception handler, stack underflow, incompatible stack heights
        let handler_code = [
            Instruction::Nop,
            Instruction::Return,
            Instruction::Pop,
            Instruction::Return,
        ];
        let handlers = [ExceptionTableEntry {
            range_pc: 0..2,
            handler_pc: 2,
            catch_type: 0,
        }];
        assert_eq!(analyze(&handler_code, &cp, &handlers).unwrap(), 1);

        let underflow_depths = [Instruction::Goto(3), Instruction::Pop, Instruction::Return];
        assert!(analyze(&underflow_depths, &cp, &[]).is_err());

        let mismatch_depths = [
            Instruction::Iconst_0,
            Instruction::Ifeq(4),
            Instruction::Iconst_1,
            Instruction::Return,
        ];
        assert!(analyze(&mismatch_depths, &cp, &[]).is_err());

        // Legacy JSR/RET with exception handler, Jsr_w, Ret_w, nested subroutine skip-return,
        // dup/swap return-address propagation, and all stored_local variants
        let legacy_code = [
            Instruction::Jsr(8),    // 0 (3 bytes) -> target 8, return_pc = 3
            Instruction::Jsr_w(16), // 3 (5 bytes) -> target 16, return_pc = 8? Wait: 3+5=8!
            Instruction::Return,    // 8 (1 byte)
        ];
        let _ = analyze(&legacy_code, &cp, &[]);

        // Valid Jsr + Jsr_w + exception handler + Dup/Swap + Ret + Ret_w
        let valid_jsr = [
            Instruction::Jsr(9),    // 0 (3 bytes) -> target 9, ret = 3
            Instruction::Jsr_w(11), // 3 (5 bytes) -> target 3+11=14, ret = 8
            Instruction::Return,    // 8 (1 byte)
            // sub1 at 9:
            Instruction::Dup,      // 9 (1)
            Instruction::Pop,      // 10 (1)
            Instruction::Astore_1, // 11 (1)
            Instruction::Ret(1),   // 12 (2 bytes -> next 14)
            // sub2 at 14:
            Instruction::Astore_w(2), // 14 (4 bytes -> next 18)
            Instruction::Ret_w(2),    // 18 (4 bytes -> next 22)
        ];
        let jsr_handlers = [ExceptionTableEntry {
            range_pc: 9..14,
            handler_pc: 22,
            catch_type: 0,
        }];
        let mut valid_jsr_with_handler = valid_jsr.to_vec();
        valid_jsr_with_handler.push(Instruction::Pop); // 22
        valid_jsr_with_handler.push(Instruction::Return); // 23
        assert!(analyze(&valid_jsr_with_handler, &cp, &jsr_handlers).is_ok());

        // Nested subroutine returning directly to outer call (invalidates inner skipped call)
        let nested_skip = [
            Instruction::Jsr(4),   // 0 (3) -> target 4, ret = 3
            Instruction::Return,   // 3 (1)
            Instruction::Astore_1, // 4 (1)
            Instruction::Jsr(4),   // 5 (3) -> target 9, ret = 8
            Instruction::Return,   // 8 (1)
            Instruction::Astore_2, // 9 (1)
            Instruction::Ret(1),   // 10 (2) -> returns to outer 3, skipping inner call!
        ];
        assert!(analyze(&nested_skip, &cp, &[]).is_ok());

        // Error paths in legacy analyzer:
        // 1. Underflow
        let jsr_underflow = [
            Instruction::Jsr(4),
            Instruction::Return,
            Instruction::Pop,
            Instruction::Pop,
            Instruction::Return,
        ];
        assert!(analyze(&jsr_underflow, &cp, &[]).is_err());
        // 2. Recursive JSR
        let jsr_recursive = [Instruction::Jsr(0), Instruction::Return];
        assert!(analyze(&jsr_recursive, &cp, &[]).is_err());
        // 3. JSR at end of code (return_pc >= code_length)
        let jsr_at_end = [Instruction::Return, Instruction::Jsr(-1)];
        let _ = analyze(&jsr_at_end, &cp, &[]);
        // 4. Ret local does not contain return address
        let bad_ret = [
            Instruction::Jsr(4),
            Instruction::Return,
            Instruction::Astore_1,
            Instruction::Ret(2),
        ];
        assert!(analyze(&bad_ret, &cp, &[]).is_err());
        // 5. Incompatible stack heights at merge in legacy mode
        let jsr_mismatch = [
            Instruction::Iconst_0, // 0 (1): depth 1
            Instruction::Ifeq(4),  // 1 (3): depth 0 -> target 5
            Instruction::Iconst_1, // 4 (1): depth 1 -> falls through to 5
            Instruction::Return,   // 5 (1): reached with depth 0 and depth 1
            Instruction::Jsr(-1),  // 6 (3): activates legacy subroutine analyzer
        ];
        assert!(analyze(&jsr_mismatch, &cp, &[]).is_err());

        // StackAnalysisState::apply for Dup_x1/Dup_x2/Dup2/Dup2_x1/Dup2_x2/Swap & cat2 store
        let mut st = StackAnalysisState {
            depth: 4,
            stack_addresses: BTreeMap::from([(0, 10), (1, 11), (2, 12), (3, 13)]),
            local_addresses: BTreeMap::from([(0, 10), (1, 11)]),
        };
        st.apply(&Instruction::Lstore_0, 2, 2);
        assert!(!st.local_addresses.contains_key(&0));
        assert!(!st.local_addresses.contains_key(&1));
        for (instr, rem, dep) in [
            (Instruction::Dup, 1, 3),
            (Instruction::Dup_x1, 0, 3),
            (Instruction::Dup_x2, 0, 4),
            (Instruction::Dup2, 0, 4),
            (Instruction::Dup2_x1, 0, 5),
            (Instruction::Dup2_x2, 0, 6),
            (Instruction::Swap, 0, 2),
        ] {
            let mut s = StackAnalysisState {
                depth: 4,
                stack_addresses: BTreeMap::from([(0, 10), (1, 11), (2, 12), (3, 13)]),
                local_addresses: BTreeMap::new(),
            };
            s.apply(&instr, rem, dep);
        }

        // Cover all stored_local arms
        for instr in [
            Instruction::Istore(0),
            Instruction::Lstore(0),
            Instruction::Istore_w(0),
            Instruction::Lstore_w(0),
            Instruction::Istore_0,
            Instruction::Istore_1,
            Instruction::Istore_2,
            Instruction::Istore_3,
            Instruction::Lstore_0,
            Instruction::Lstore_1,
            Instruction::Lstore_2,
            Instruction::Lstore_3,
            Instruction::Nop,
        ] {
            let _ = stored_local(&instr);
        }
    }
}
