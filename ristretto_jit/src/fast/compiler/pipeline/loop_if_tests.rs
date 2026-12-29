use super::super::cfg_analysis::BytecodeCfg;
use super::*;
use crate::control_flow_graph::StackType;
use ristretto_classfile::attributes::{ExceptionTableEntry, Instruction};

/// Minimal label-aware JVM bytecode builder for private CFG analysis unit tests.
struct CodeBuilder {
    insns: Vec<Instruction>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize)>,
}

impl CodeBuilder {
    const fn new() -> Self {
        Self {
            insns: Vec::new(),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    fn label(&mut self) -> usize {
        let id = self.labels.len();
        self.labels.push(None);
        id
    }

    fn bind(&mut self, label: usize) {
        self.labels[label] = Some(self.insns.len());
    }

    fn emit(&mut self, ins: Instruction) {
        self.insns.push(ins);
    }

    fn branch(&mut self, ins: Instruction, label: usize) {
        let idx = self.insns.len();
        self.insns.push(ins);
        self.fixups.push((idx, label));
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "synthetic test methods are well under 32 KiB of bytecode"
    )]
    fn finish(mut self) -> Vec<Instruction> {
        let mut pcs = Vec::with_capacity(self.insns.len() + 1);
        let mut pc = 0usize;
        for ins in &self.insns {
            pcs.push(pc);
            pc += ins.byte_len(pc);
        }
        pcs.push(pc);

        for (ins_idx, label) in self.fixups {
            let target_idx = self.labels[label].unwrap_or(self.insns.len());
            let from_pc = pcs[ins_idx] as i64;
            let to_pc = pcs[target_idx] as i64;
            let diff = to_pc - from_pc;
            let d16 = diff as i16;
            self.insns[ins_idx] = match &self.insns[ins_idx] {
                Instruction::Ifne(_) => Instruction::Ifne(d16),
                Instruction::Goto(_) => Instruction::Goto(d16),
                other => other.clone(),
            };
        }
        self.insns
    }
}

#[test]
fn cfg_analysis_preds_dominance_and_local_types_coverage() -> Result<()> {
    let mut cb = CodeBuilder::new();
    let taken_blk = cb.label();
    let merge_blk = cb.label();
    let handler_blk = cb.label();
    cb.emit(Instruction::Iconst_1); // 0
    cb.branch(Instruction::Ifne(0), taken_blk); // 1 -> taken_blk
    cb.emit(Instruction::Iconst_0); // 4
    cb.emit(Instruction::Istore_1); // 5 (overwrites upper half of slot 0..1 Double/Long!)
    cb.branch(Instruction::Goto(0), merge_blk); // 6 -> merge_blk
    cb.bind(taken_blk);
    cb.emit(Instruction::Fconst_0);
    cb.emit(Instruction::Fstore_0);
    cb.emit(Instruction::Fconst_1);
    cb.emit(Instruction::Fstore_1);
    cb.emit(Instruction::Fconst_2);
    cb.emit(Instruction::Fstore_3);
    cb.emit(Instruction::Fconst_0);
    cb.emit(Instruction::Fstore_w(10));
    cb.emit(Instruction::Lconst_0);
    cb.emit(Instruction::Lstore_w(11));
    cb.emit(Instruction::Dconst_0);
    cb.emit(Instruction::Dstore_0);
    cb.emit(Instruction::Dconst_0);
    cb.emit(Instruction::Dstore_w(13));
    cb.emit(Instruction::Aconst_null);
    cb.emit(Instruction::Astore_w(15));
    cb.bind(merge_blk);
    cb.emit(Instruction::Return);
    cb.bind(handler_blk);
    cb.emit(Instruction::Pop);
    cb.emit(Instruction::Return);
    let insns = cb.finish();
    let pc_of_ins: Vec<usize> = Instruction::with_offsets(&insns).map(|(p, _)| p).collect();
    let handler_pc = pc_of_ins[insns.len() - 2];
    let merge_pc = pc_of_ins[insns.len() - 3];
    let taken_pc = pc_of_ins[5];
    let exc = vec![ExceptionTableEntry {
        range_pc: 0..u16::try_from(merge_pc)?,
        handler_pc: u16::try_from(handler_pc)?,
        catch_type: 0,
    }];
    let (mut module_ctx, mut fb_ctx) = crate::test::create_function_builder_contexts()?;
    let mut fb = FunctionBuilder::new(&mut module_ctx.func, &mut fb_ctx);
    let mut blocks = AHashMap::default();
    for &pc in &[0usize, 4, taken_pc, merge_pc, handler_pc] {
        blocks.insert(pc, fb.create_block());
    }
    let cfg = BytecodeCfg::analyze(&insns, &blocks, &exc, 0)?;

    // Dominance & idom_pc queries (including handler block and non-leader PC)
    assert_eq!(cfg.idom_pc(handler_pc), None);
    assert_eq!(cfg.idom_pc(9999), None);
    assert_eq!(cfg.idom_pc(taken_pc), Some(0));
    assert!(cfg.dominates_pc(0, merge_pc));
    assert!(!cfg.dominates_pc(taken_pc, merge_pc));
    assert!(!cfg.dominates_pc(9999, merge_pc));

    // Predecessor queries
    assert_eq!(
        cfg.single_live_pred_pc(taken_pc, &insns, &pc_of_ins, None),
        Some(0)
    );
    assert_eq!(
        cfg.single_live_pred_pc(handler_pc, &insns, &pc_of_ins, None),
        None
    );
    assert!(cfg.all_preds_satisfy(taken_pc, |p| p == 0));
    assert!(!cfg.all_preds_satisfy(handler_pc, |_| true));
    assert!(!cfg.all_preds_satisfy(9999, |_| true));

    // Constant-folded branch edge filtering
    let mut analysis = analysis::analyze_bytecode(&insns, &exc, 0x1000, &NoInline, false);
    analysis.folded_branch[1] = Some(true);
    analysis.reachable[2] = false;
    analysis.reachable[3] = false;
    analysis.reachable[4] = false;
    assert_eq!(
        cfg.single_live_pred_pc(taken_pc, &insns, &pc_of_ins, Some(&analysis)),
        Some(0)
    );
    assert_eq!(
        cfg.single_live_pred_pc(merge_pc, &insns, &pc_of_ins, Some(&analysis)),
        Some(taken_pc)
    );
    assert_eq!(
        cfg.single_live_pred_pc(handler_pc, &insns, &pc_of_ins, Some(&analysis)),
        None
    );
    analysis.folded_branch[1] = Some(false);
    analysis.reachable[2] = true;
    assert_eq!(
        cfg.single_live_pred_pc(4, &insns, &pc_of_ins, Some(&analysis)),
        Some(0)
    );

    // compute_local_types_for_bcis: empty targets, missing entry_bci, and full dataflow with
    // wide Float/Double/Long/Ref stores + two-slot Long/Double clobbered at slot-1 + unsupported StackType!
    let empty_targets = ahash::AHashSet::default();
    assert!(
        cfg.compute_local_types_for_bcis(&insns, &exc, 16, &[], &empty_targets, 0)
            .is_empty()
    );
    let mut targets = ahash::AHashSet::default();
    targets.insert(merge_pc);
    assert!(
        cfg.compute_local_types_for_bcis(&insns, &exc, 16, &[], &targets, 9999)
            .is_empty()
    );
    let entry_locals = [
        (0usize, StackType::Primitive(types::F64)), // slot 0..1 Double, overwritten at slot 1 by Istore_1 -> Conflict!
        (2, StackType::Primitive(types::I8)),       // non-JVM StackType -> continue branch
        (3, StackType::Reference),
    ];
    let typed = cfg.compute_local_types_for_bcis(&insns, &exc, 16, &entry_locals, &targets, 0);
    assert!(typed.contains_key(&merge_pc));
    Ok(())
}
