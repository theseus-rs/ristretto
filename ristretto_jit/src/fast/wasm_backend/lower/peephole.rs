//! Linear peephole optimizer over emitted WebAssembly instructions.

use wasm_encoder::Instruction as WasmIns;

/// Returns `true` if `ins` always pushes a canonical `0` or `1` `i32` boolean onto the Wasm stack.
const fn is_bool_producing(ins: &WasmIns<'_>) -> bool {
    matches!(
        ins,
        WasmIns::I32Eqz
            | WasmIns::I32Eq
            | WasmIns::I32Ne
            | WasmIns::I32LtS
            | WasmIns::I32LtU
            | WasmIns::I32GtS
            | WasmIns::I32GtU
            | WasmIns::I32LeS
            | WasmIns::I32LeU
            | WasmIns::I32GeS
            | WasmIns::I32GeU
            | WasmIns::I64Eqz
            | WasmIns::I64Eq
            | WasmIns::I64Ne
            | WasmIns::I64LtS
            | WasmIns::I64LtU
            | WasmIns::I64GtS
            | WasmIns::I64GtU
            | WasmIns::I64LeS
            | WasmIns::I64LeU
            | WasmIns::I64GeS
            | WasmIns::I64GeU
            | WasmIns::F32Eq
            | WasmIns::F32Ne
            | WasmIns::F32Lt
            | WasmIns::F32Gt
            | WasmIns::F32Le
            | WasmIns::F32Ge
            | WasmIns::F64Eq
            | WasmIns::F64Ne
            | WasmIns::F64Lt
            | WasmIns::F64Gt
            | WasmIns::F64Le
            | WasmIns::F64Ge
    )
}

/// Compact linear peephole pass over emitted WebAssembly instructions:
/// - `local.set $x; local.get $x` -> `local.tee $x`
/// - `i32.const 0; i32.eq` -> `i32.eqz` (and `i64` equivalent)
/// - `i32.const 0; i32.add|sub` -> elided (and `i64` equivalent)
/// - `i32.const 0; i32.ne; if|br_if` -> `if|br_if`
/// - `i64.const 0; i64.ne; i32.eqz` -> `i64.eqz`
/// - `<bool_op>; [local.tee $x]; i32.const 1; i32.and` -> `<bool_op>; [local.tee $x]`
/// - `<cmp>; i32.eqz` -> inverted `<cmp>` (all signed/unsigned `i32` and `i64` comparisons)
/// - `i32.eqz; i32.eqz; if|br_if` -> `if|br_if`
pub(super) fn peephole_optimize(insns: &mut Vec<WasmIns<'static>>) {
    for _pass in 0..3 {
        let mut out = Vec::with_capacity(insns.len());
        let n = insns.len();
        let mut i = 0;
        let mut changed = false;
        while i < n {
            if i + 3 < n {
                if is_bool_producing(&insns[i])
                    && matches!(insns[i + 1], WasmIns::LocalTee(_))
                    && matches!(insns[i + 2], WasmIns::I32Const(1))
                    && matches!(insns[i + 3], WasmIns::I32And)
                {
                    out.push(insns[i].clone());
                    out.push(insns[i + 1].clone());
                    i += 4;
                    changed = true;
                    continue;
                }
                match (&insns[i], &insns[i + 1], &insns[i + 2], &insns[i + 3]) {
                    (
                        WasmIns::I32Const(255),
                        WasmIns::I32And,
                        WasmIns::I32Const(255),
                        WasmIns::I32And,
                    ) => {
                        out.push(WasmIns::I32Const(255));
                        out.push(WasmIns::I32And);
                        i += 4;
                        changed = true;
                        continue;
                    }
                    (
                        WasmIns::I32Const(65535),
                        WasmIns::I32And,
                        WasmIns::I32Const(65535),
                        WasmIns::I32And,
                    ) => {
                        out.push(WasmIns::I32Const(65535));
                        out.push(WasmIns::I32And);
                        i += 4;
                        changed = true;
                        continue;
                    }
                    _ => {}
                }
            }
            if i + 2 < n {
                if is_bool_producing(&insns[i])
                    && matches!(insns[i + 1], WasmIns::I32Const(1))
                    && matches!(insns[i + 2], WasmIns::I32And)
                {
                    out.push(insns[i].clone());
                    i += 3;
                    changed = true;
                    continue;
                }
                match (&insns[i], &insns[i + 1], &insns[i + 2]) {
                    (WasmIns::I32Const(0), WasmIns::I32Ne, WasmIns::If(_) | WasmIns::BrIf(_))
                    | (WasmIns::I32Eqz, WasmIns::I32Eqz, WasmIns::If(_) | WasmIns::BrIf(_)) => {
                        out.push(insns[i + 2].clone());
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I64Const(0), WasmIns::I64Ne, WasmIns::I32Eqz) => {
                        out.push(WasmIns::I64Eqz);
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (
                        WasmIns::I32Load8S(m) | WasmIns::I32Load8U(m),
                        WasmIns::I32Const(255),
                        WasmIns::I32And,
                    ) => {
                        out.push(WasmIns::I32Load8U(*m));
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (
                        WasmIns::I32Load16S(m) | WasmIns::I32Load16U(m),
                        WasmIns::I32Const(65535),
                        WasmIns::I32And,
                    ) => {
                        out.push(WasmIns::I32Load16U(*m));
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(255), WasmIns::I32And, WasmIns::I32Extend8S) => {
                        out.push(WasmIns::I32Extend8S);
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(65535), WasmIns::I32And, WasmIns::I32Extend16S) => {
                        out.push(WasmIns::I32Extend16S);
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Extend8S, WasmIns::I32Const(255), WasmIns::I32And) => {
                        out.push(WasmIns::I32Const(255));
                        out.push(WasmIns::I32And);
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Extend16S, WasmIns::I32Const(65535), WasmIns::I32And) => {
                        out.push(WasmIns::I32Const(65535));
                        out.push(WasmIns::I32And);
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(255), WasmIns::I32And, WasmIns::I32Store8(m)) => {
                        out.push(WasmIns::I32Store8(*m));
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(65535), WasmIns::I32And, WasmIns::I32Store16(m)) => {
                        out.push(WasmIns::I32Store16(*m));
                        i += 3;
                        changed = true;
                        continue;
                    }
                    _ => {}
                }
            }
            if i + 1 < n {
                match (&insns[i], &insns[i + 1]) {
                    (WasmIns::I32Extend8S, WasmIns::I32Store8(m)) => {
                        out.push(WasmIns::I32Store8(*m));
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Extend16S, WasmIns::I32Store16(m)) => {
                        out.push(WasmIns::I32Store16(*m));
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::LocalSet(a), WasmIns::LocalGet(b)) if a == b => {
                        out.push(WasmIns::LocalTee(*a));
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(0), WasmIns::I32Eq) => {
                        out.push(WasmIns::I32Eqz);
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I64Const(0), WasmIns::I64Eq) => {
                        out.push(WasmIns::I64Eqz);
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(0), WasmIns::I32Add | WasmIns::I32Sub)
                    | (WasmIns::I64Const(0), WasmIns::I64Add | WasmIns::I64Sub)
                    | (WasmIns::I64ExtendI32U | WasmIns::I64ExtendI32S, WasmIns::I32WrapI64) => {
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (cmp, WasmIns::I32Eqz) => {
                        let inverted = match cmp {
                            WasmIns::I32Eq => Some(WasmIns::I32Ne),
                            WasmIns::I32Ne => Some(WasmIns::I32Eq),
                            WasmIns::I32LtS => Some(WasmIns::I32GeS),
                            WasmIns::I32GeS => Some(WasmIns::I32LtS),
                            WasmIns::I32GtS => Some(WasmIns::I32LeS),
                            WasmIns::I32LeS => Some(WasmIns::I32GtS),
                            WasmIns::I32LtU => Some(WasmIns::I32GeU),
                            WasmIns::I32GeU => Some(WasmIns::I32LtU),
                            WasmIns::I32GtU => Some(WasmIns::I32LeU),
                            WasmIns::I32LeU => Some(WasmIns::I32GtU),
                            WasmIns::I64Eq => Some(WasmIns::I64Ne),
                            WasmIns::I64Ne => Some(WasmIns::I64Eq),
                            WasmIns::I64LtS => Some(WasmIns::I64GeS),
                            WasmIns::I64GeS => Some(WasmIns::I64LtS),
                            WasmIns::I64GtS => Some(WasmIns::I64LeS),
                            WasmIns::I64LeS => Some(WasmIns::I64GtS),
                            WasmIns::I64LtU => Some(WasmIns::I64GeU),
                            WasmIns::I64GeU => Some(WasmIns::I64LtU),
                            WasmIns::I64GtU => Some(WasmIns::I64LeU),
                            WasmIns::I64LeU => Some(WasmIns::I64GtU),
                            _ => None,
                        };
                        if let Some(inv) = inverted {
                            out.push(inv);
                            i += 2;
                            changed = true;
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            out.push(insns[i].clone());
            i += 1;
        }
        *insns = out;
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::mem_arg;
    use super::peephole_optimize;
    use wasm_encoder::{BlockType, Instruction as WasmIns};

    #[test]
    fn peephole_optimize_covers_all_patterns() {
        let mem = mem_arg(0, 0);
        let cases: Vec<(Vec<WasmIns<'static>>, Vec<WasmIns<'static>>)> = vec![
            (
                vec![
                    WasmIns::I32Eq,
                    WasmIns::LocalTee(1),
                    WasmIns::I32Const(1),
                    WasmIns::I32And,
                ],
                vec![WasmIns::I32Eq, WasmIns::LocalTee(1)],
            ),
            (
                vec![
                    WasmIns::I32Const(255),
                    WasmIns::I32And,
                    WasmIns::I32Const(255),
                    WasmIns::I32And,
                ],
                vec![WasmIns::I32Const(255), WasmIns::I32And],
            ),
            (
                vec![
                    WasmIns::I32Const(65535),
                    WasmIns::I32And,
                    WasmIns::I32Const(65535),
                    WasmIns::I32And,
                ],
                vec![WasmIns::I32Const(65535), WasmIns::I32And],
            ),
            (
                vec![WasmIns::I32LtS, WasmIns::I32Const(1), WasmIns::I32And],
                vec![WasmIns::I32LtS],
            ),
            (
                vec![WasmIns::I32Const(0), WasmIns::I32Ne, WasmIns::BrIf(0)],
                vec![WasmIns::BrIf(0)],
            ),
            (
                vec![
                    WasmIns::I32Eqz,
                    WasmIns::I32Eqz,
                    WasmIns::If(BlockType::Empty),
                ],
                vec![WasmIns::If(BlockType::Empty)],
            ),
            (
                vec![WasmIns::I64Const(0), WasmIns::I64Ne, WasmIns::I32Eqz],
                vec![WasmIns::I64Eqz],
            ),
            (
                vec![
                    WasmIns::I32Load8S(mem),
                    WasmIns::I32Const(255),
                    WasmIns::I32And,
                ],
                vec![WasmIns::I32Load8U(mem)],
            ),
            (
                vec![
                    WasmIns::I32Load16S(mem),
                    WasmIns::I32Const(65535),
                    WasmIns::I32And,
                ],
                vec![WasmIns::I32Load16U(mem)],
            ),
            (
                vec![
                    WasmIns::I32Const(255),
                    WasmIns::I32And,
                    WasmIns::I32Extend8S,
                ],
                vec![WasmIns::I32Extend8S],
            ),
            (
                vec![
                    WasmIns::I32Const(65535),
                    WasmIns::I32And,
                    WasmIns::I32Extend16S,
                ],
                vec![WasmIns::I32Extend16S],
            ),
            (
                vec![
                    WasmIns::I32Extend8S,
                    WasmIns::I32Const(255),
                    WasmIns::I32And,
                ],
                vec![WasmIns::I32Const(255), WasmIns::I32And],
            ),
            (
                vec![
                    WasmIns::I32Extend16S,
                    WasmIns::I32Const(65535),
                    WasmIns::I32And,
                ],
                vec![WasmIns::I32Const(65535), WasmIns::I32And],
            ),
            (
                vec![
                    WasmIns::I32Const(255),
                    WasmIns::I32And,
                    WasmIns::I32Store8(mem),
                ],
                vec![WasmIns::I32Store8(mem)],
            ),
            (
                vec![
                    WasmIns::I32Const(65535),
                    WasmIns::I32And,
                    WasmIns::I32Store16(mem),
                ],
                vec![WasmIns::I32Store16(mem)],
            ),
            (
                vec![WasmIns::I32Extend8S, WasmIns::I32Store8(mem)],
                vec![WasmIns::I32Store8(mem)],
            ),
            (
                vec![WasmIns::I32Extend16S, WasmIns::I32Store16(mem)],
                vec![WasmIns::I32Store16(mem)],
            ),
            (
                vec![WasmIns::LocalSet(3), WasmIns::LocalGet(3)],
                vec![WasmIns::LocalTee(3)],
            ),
            (
                vec![WasmIns::I32Const(0), WasmIns::I32Eq],
                vec![WasmIns::I32Eqz],
            ),
            (
                vec![WasmIns::I64Const(0), WasmIns::I64Eq],
                vec![WasmIns::I64Eqz],
            ),
            (
                vec![
                    WasmIns::I32Const(0),
                    WasmIns::I32Add,
                    WasmIns::I64Const(0),
                    WasmIns::I64Sub,
                    WasmIns::I64ExtendI32U,
                    WasmIns::I32WrapI64,
                ],
                vec![],
            ),
        ];
        for (mut input, expected) in cases {
            peephole_optimize(&mut input);
            assert_eq!(format!("{input:?}"), format!("{expected:?}"));
        }

        // Cover all 20 comparison-inversion rules `(cmp, I32Eqz) -> inv`.
        let cmp_pairs = [
            (WasmIns::I32Eq, WasmIns::I32Ne),
            (WasmIns::I32Ne, WasmIns::I32Eq),
            (WasmIns::I32LtS, WasmIns::I32GeS),
            (WasmIns::I32GeS, WasmIns::I32LtS),
            (WasmIns::I32GtS, WasmIns::I32LeS),
            (WasmIns::I32LeS, WasmIns::I32GtS),
            (WasmIns::I32LtU, WasmIns::I32GeU),
            (WasmIns::I32GeU, WasmIns::I32LtU),
            (WasmIns::I32GtU, WasmIns::I32LeU),
            (WasmIns::I32LeU, WasmIns::I32GtU),
            (WasmIns::I64Eq, WasmIns::I64Ne),
            (WasmIns::I64Ne, WasmIns::I64Eq),
            (WasmIns::I64LtS, WasmIns::I64GeS),
            (WasmIns::I64GeS, WasmIns::I64LtS),
            (WasmIns::I64GtS, WasmIns::I64LeS),
            (WasmIns::I64LeS, WasmIns::I64GtS),
            (WasmIns::I64LtU, WasmIns::I64GeU),
            (WasmIns::I64GeU, WasmIns::I64LtU),
            (WasmIns::I64GtU, WasmIns::I64LeU),
            (WasmIns::I64LeU, WasmIns::I64GtU),
        ];
        for (cmp, inv) in cmp_pairs {
            let mut insns = vec![cmp, WasmIns::I32Eqz];
            peephole_optimize(&mut insns);
            assert_eq!(format!("{insns:?}"), format!("{:?}", vec![inv]));
        }
    }
}
