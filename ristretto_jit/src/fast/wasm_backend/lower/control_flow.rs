//! Structured control-flow, phi-move, call, and return lowering for [`LowerCtx`].

use super::{
    BUNDLED_FUNC_NAMESPACE, LowerCtx, ScopeKind, block_call_values, is_pure_inlineable_opcode,
};
use crate::Error::InternalError;
use crate::Result;
use cranelift::codegen::entity::EntityRef;
use cranelift::codegen::ir::{
    Block, BlockCall, ExternalName, Inst, InstructionData, Opcode, Value,
};
use std::borrow::Cow;
use wasm_encoder::{BlockType, Instruction as WasmIns, ValType};

impl LowerCtx<'_> {
    /// Computes the relative Wasm branch depth for a forward or backward edge to `target`.
    fn label_depth(&self, src: Block, target: Block) -> Result<u32> {
        let src_pos = self.cfg.rpo_pos.get(&src).copied().unwrap_or(0);
        let dst_pos = self.cfg.rpo_pos.get(&target).copied().unwrap_or(0);
        let want_loop = dst_pos <= src_pos;
        for (depth, scope) in self.scopes.iter().rev().enumerate() {
            match *scope {
                ScopeKind::LoopHeader(b) if want_loop && b == target => return Ok(depth as u32),
                ScopeKind::ForwardBlock(b) if !want_loop && b == target => {
                    return Ok(depth as u32);
                }
                _ => {}
            }
        }
        Err(InternalError(format!(
            "wasm backend: missing structured label for edge {src} -> {target} (want_loop={want_loop}, scopes={:?})",
            self.scopes
        )))
    }

    /// Emits parallel-copy edge moves for a branch `-> target(args)` into `target`'s param locals.
    fn emit_edge_moves(&mut self, target: Block, args: &[Value]) -> Result<()> {
        // Separate constant sources (never clobbered, emitted last) from local-to-local copies.
        enum Src {
            Local(u32),
            Const(Value),
        }

        let params = self.func.dfg.block_params(target);
        if args.is_empty() || params.is_empty() {
            return Ok(());
        }
        debug_assert_eq!(args.len(), params.len());

        let mut const_moves: Vec<(u32, Value)> = Vec::new();
        let mut copies: Vec<(u32, u32, ValType)> = Vec::new();

        for (&param, &arg) in params.iter().zip(args.iter()) {
            let dst = self
                .alloc
                .get_local(self.resolve(param))
                .ok_or_else(|| InternalError(format!("missing local for block param {param}")))?;
            let arg = self.resolve(arg);
            let src = if self
                .inline_values
                .get(arg.index())
                .copied()
                .unwrap_or(false)
            {
                Src::Const(arg)
            } else {
                let s = self
                    .alloc
                    .get_local(arg)
                    .ok_or_else(|| InternalError(format!("missing local for edge arg {arg}")))?;
                Src::Local(s)
            };
            match src {
                Src::Local(s) if s == dst => {}
                Src::Local(s) => copies.push((dst, s, self.wasm_type(param))),
                Src::Const(c) => const_moves.push((dst, c)),
            }
        }

        // Resolve arbitrary parallel-copy DAGs and permutation cycles using scratch locals.
        while !copies.is_empty() {
            let ready_idx = copies
                .iter()
                .position(|&(dst, _, _)| !copies.iter().any(|&(_, src, _)| src == dst));
            if let Some(idx) = ready_idx {
                let (dst, src, _) = copies.swap_remove(idx);
                self.emit(WasmIns::LocalGet(src));
                self.emit(WasmIns::LocalSet(dst));
            } else {
                // Break a cycle: save `copies[0].dst` into a typed scratch local and rewrite reads.
                let (cycle_dst, _, ty) = copies[0];
                let tmp = self.alloc.scratch(ty, 0);
                self.emit(WasmIns::LocalGet(cycle_dst));
                self.emit(WasmIns::LocalSet(tmp));
                for &mut (_, ref mut src, _) in &mut copies {
                    if *src == cycle_dst {
                        *src = tmp;
                    }
                }
            }
        }

        // Emit constant/inlined edge arguments after all local-to-local copies complete.
        for (dst, c) in const_moves {
            self.push_value(c)?;
            self.emit(WasmIns::LocalSet(dst));
        }
        Ok(())
    }

    pub(super) fn emit_call_inst(&mut self, inst: Inst) -> Result<()> {
        match self.func.dfg.insts[inst] {
            InstructionData::Call { func_ref, args, .. } => {
                let ext = &self.func.dfg.ext_funcs[func_ref];
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                if let Some(func_idx) = self.resolve_bundled_func_index(&ext.name) {
                    for v in arg_vals {
                        self.push_value(v)?;
                    }
                    self.emit(WasmIns::Call(func_idx));
                } else {
                    let sig = &self.func.dfg.signatures[ext.signature];
                    let type_index = self.types.intern_clif(sig);
                    let slot = self.resolve_helper_slot(&ext.name)?;
                    for v in arg_vals {
                        self.push_value(v)?;
                    }
                    self.emit(WasmIns::I32Const(slot as i32));
                    self.emit(WasmIns::CallIndirect {
                        type_index,
                        table_index: 0,
                    });
                }
            }

            InstructionData::CallIndirect { sig_ref, args, .. } => {
                let sig = &self.func.dfg.signatures[sig_ref];
                let type_index = self.types.intern_clif(sig);
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let callee = arg_vals[0];
                for &v in &arg_vals[1..] {
                    self.push_value(v)?;
                }
                self.push_value(callee)?;
                self.emit(WasmIns::CallIndirect {
                    type_index,
                    table_index: 0,
                });
            }
            other => {
                return Err(InternalError(format!(
                    "wasm backend: expected Call or CallIndirect, got {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn resolve_bundled_func_index(&self, name: &ExternalName) -> Option<u32> {
        let ExternalName::User(user_ref) = name else {
            return None;
        };
        let user_name = &self.func.params.user_named_funcs()[*user_ref];
        (user_name.namespace == BUNDLED_FUNC_NAMESPACE).then_some(user_name.index)
    }

    fn resolve_helper_slot(&self, name: &ExternalName) -> Result<u32> {
        let ExternalName::User(user_ref) = name else {
            return Err(InternalError(format!(
                "wasm backend: unsupported non-user external call {name:?}"
            )));
        };
        let user_name = &self.func.params.user_named_funcs()[*user_ref];
        let sym_name = self
            .helper_decls
            .symbol_name(user_name.index)
            .ok_or_else(|| {
                InternalError(format!(
                    "wasm backend: unknown helper index {}",
                    user_name.index
                ))
            })?;
        self.helper_slots.get(sym_name).copied().ok_or_else(|| {
            InternalError(format!(
                "wasm backend: missing table slot for helper symbol '{sym_name}'"
            ))
        })
    }

    /// Emits all non-terminator instructions in `block`, then lowers `block`'s terminator.
    ///
    /// Supports tail-call peephole (`call` / `call_indirect` immediately followed by `return` of
    /// its exact result when `frame_size == 0` -> `return_call_indirect`).
    fn emit_block_body(&mut self, block: Block) -> Result<()> {
        self.frame_known_allocated_in_block = false;
        let insts: Vec<Inst> = self.func.layout.block_insts(block).collect();
        if insts.is_empty() {
            return Ok(());
        }
        let last_idx = insts.len() - 1;
        let last_inst = insts[last_idx];

        // Detect tail-call peephole: leaf function (`frame_size == 0`) or cold-only frame on a hot
        // path where `$fp` is provably unallocated, where the penultimate instruction is `Call` or
        // `CallIndirect` whose result(s) are directly returned by `Return`.
        let tail_call_safe = self.frame_size == 0
            || (self.cold_only_frame && !self.frame_may_be_allocated.contains(&block));
        let tail_call_pair = if tail_call_safe
            && insts.len() >= 2
            && let InstructionData::MultiAry {
                opcode: Opcode::Return,
                args,
            } = self.func.dfg.insts[last_inst]
        {
            let ret_vals: Vec<Value> = args
                .as_slice(&self.func.dfg.value_lists)
                .iter()
                .map(|&v| self.resolve(v))
                .collect();
            let prev_inst = insts[last_idx - 1];
            let prev_results: Vec<Value> = self
                .func
                .dfg
                .inst_results(prev_inst)
                .iter()
                .map(|&v| self.resolve(v))
                .collect();
            let is_call = matches!(
                self.func.dfg.insts[prev_inst],
                InstructionData::Call { .. } | InstructionData::CallIndirect { .. }
            );
            is_call && ret_vals == prev_results
        } else {
            false
        };

        let body_end = if tail_call_pair {
            last_idx - 1
        } else {
            last_idx
        };

        for &inst in &insts[..body_end] {
            let results: Vec<Value> = self
                .func
                .dfg
                .inst_results(inst)
                .iter()
                .map(|&v| self.resolve(v))
                .collect();
            // Skip instructions whose sole result is inlined at its use site.
            if results.len() == 1 && self.inline_values[results[0].index()] {
                continue;
            }
            // Skip pure dead instructions whose result is never used.
            let opcode = self.func.dfg.insts[inst].opcode();
            if results.len() == 1
                && self.alloc.get_local(results[0]).is_none()
                && is_pure_inlineable_opcode(opcode)
            {
                continue;
            }
            self.emit_inst_value(inst)?;
            // Pop results into their assigned Wasm locals (reverse order for multi-result ops) or drop.
            for &res in results.iter().rev() {
                if let Some(local) = self.alloc.get_local(res) {
                    self.emit(WasmIns::LocalSet(local));
                } else {
                    self.emit(WasmIns::Drop);
                }
            }
        }

        if tail_call_pair {
            return self.emit_tail_call(insts[last_idx - 1]);
        }

        self.emit_terminator(block, last_inst)
    }

    fn emit_tail_call(&mut self, call_inst: Inst) -> Result<()> {
        match self.func.dfg.insts[call_inst] {
            InstructionData::Call { func_ref, args, .. } => {
                let ext = &self.func.dfg.ext_funcs[func_ref];
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                if let Some(func_idx) = self.resolve_bundled_func_index(&ext.name) {
                    for v in arg_vals {
                        self.push_value(v)?;
                    }
                    self.emit(WasmIns::ReturnCall(func_idx));
                } else {
                    let sig = &self.func.dfg.signatures[ext.signature];
                    let type_index = self.types.intern_clif(sig);
                    let slot = self.resolve_helper_slot(&ext.name)?;
                    for v in arg_vals {
                        self.push_value(v)?;
                    }
                    self.emit(WasmIns::I32Const(slot as i32));
                    self.emit(WasmIns::CallIndirect {
                        type_index,
                        table_index: 0,
                    });
                    self.emit(WasmIns::Return);
                }
            }
            InstructionData::CallIndirect { sig_ref, args, .. } => {
                let sig = &self.func.dfg.signatures[sig_ref];
                let type_index = self.types.intern_clif(sig);
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let callee = arg_vals[0];
                for &v in &arg_vals[1..] {
                    self.push_value(v)?;
                }
                self.push_value(callee)?;
                if self.enable_indirect_tail_calls {
                    self.emit(WasmIns::ReturnCallIndirect {
                        type_index,
                        table_index: 0,
                    });
                } else {
                    self.emit(WasmIns::CallIndirect {
                        type_index,
                        table_index: 0,
                    });
                    self.emit(WasmIns::Return);
                }
            }
            other => {
                return Err(InternalError(format!(
                    "wasm backend: tail call target is not Call or CallIndirect: {other:?}"
                )));
            }
        }
        Ok(())
    }

    /// Emits a structured branch or inline subtree for an unconditional edge `src -> target(args)`.
    fn emit_branch_or_inline(&mut self, src: Block, target: Block, args: &[Value]) -> Result<()> {
        self.emit_edge_moves(target, args)?;
        if self.cfg.should_inline(src, target) {
            self.emit_node(target)
        } else if self.cfg.is_reducible {
            let depth = self.label_depth(src, target)?;
            self.emit(WasmIns::Br(depth));
            Ok(())
        } else {
            let dst_idx = *self
                .cfg
                .rpo_pos
                .get(&target)
                .ok_or_else(|| InternalError(format!("missing RPO index for {target}")))?;
            let pc_local = self
                .alloc
                .dispatch_local
                .ok_or_else(|| InternalError("missing dispatch local".to_owned()))?;
            self.emit(WasmIns::I32Const(dst_idx as i32));
            self.emit(WasmIns::LocalSet(pc_local));
            // In irreducible mode, `scopes[0]` is always the outer dispatch `loop`.
            let loop_depth = (self.scopes.len() - 1) as u32;
            self.emit(WasmIns::Br(loop_depth));
            Ok(())
        }
    }

    fn emit_terminator(&mut self, block: Block, term: Inst) -> Result<()> {
        match self.func.dfg.insts[term] {
            InstructionData::MultiAry {
                opcode: Opcode::Return,
                args,
            } => {
                let ret_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                self.emit_frame_epilogue(Some(block));
                for v in ret_vals {
                    self.push_value(v)?;
                }
                self.emit(WasmIns::Return);
                Ok(())
            }
            InstructionData::CallIndirect {
                opcode: Opcode::ReturnCallIndirect,
                sig_ref,
                args,
            } => {
                let sig = &self.func.dfg.signatures[sig_ref];
                let type_index = self.types.intern_clif(sig);
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let callee = arg_vals[0];
                // Materialize callee/args before restoring jit_stack_ptr only if needed (safe since
                // all call args are locals or pure expressions; stack_addr args wouldn't survive
                // a tail call anyway).
                self.emit_frame_epilogue(Some(block));
                for &v in &arg_vals[1..] {
                    self.push_value(v)?;
                }
                self.push_value(callee)?;
                if self.enable_indirect_tail_calls {
                    self.emit(WasmIns::ReturnCallIndirect {
                        type_index,
                        table_index: 0,
                    });
                } else {
                    self.emit(WasmIns::CallIndirect {
                        type_index,
                        table_index: 0,
                    });
                    self.emit(WasmIns::Return);
                }
                Ok(())
            }
            InstructionData::Trap { .. } => {
                self.emit(WasmIns::Unreachable);
                Ok(())
            }
            InstructionData::Jump { destination, .. } => {
                let target = destination.block(&self.func.dfg.value_lists);
                let args = block_call_values(self.func, destination);
                self.emit_branch_or_inline(block, target, &args)
            }
            InstructionData::Brif { arg, blocks, .. } => {
                let t_blk = blocks[0].block(&self.func.dfg.value_lists);
                let e_blk = blocks[1].block(&self.func.dfg.value_lists);
                let t_args = block_call_values(self.func, blocks[0]);
                let e_args = block_call_values(self.func, blocks[1]);

                if t_blk == e_blk {
                    if t_args == e_args {
                        return self.emit_branch_or_inline(block, t_blk, &t_args);
                    }
                    self.push_cond_i32(arg)?;
                    self.emit(WasmIns::If(BlockType::Empty));
                    self.scopes.push(ScopeKind::Anonymous);
                    self.emit_edge_moves(t_blk, &t_args)?;
                    self.emit(WasmIns::Else);
                    self.emit_edge_moves(e_blk, &e_args)?;
                    self.emit(WasmIns::End);
                    self.scopes.pop();
                    if self.cfg.should_inline(block, t_blk) {
                        return self.emit_node(t_blk);
                    }
                    return self.emit_branch_or_inline(block, t_blk, &[]);
                }

                let t_inline = self.cfg.should_inline(block, t_blk);
                let e_inline = self.cfg.should_inline(block, e_blk);

                match (t_inline, e_inline) {
                    (true, true) => {
                        let flip =
                            self.func.layout.is_cold(t_blk) && !self.func.layout.is_cold(e_blk);
                        self.push_cond_i32(arg)?;
                        if flip {
                            self.emit(WasmIns::I32Eqz);
                        }
                        self.emit(WasmIns::If(BlockType::Empty));
                        self.scopes.push(ScopeKind::Anonymous);
                        if flip {
                            self.emit_edge_moves(e_blk, &e_args)?;
                            self.emit_node(e_blk)?;
                            self.emit(WasmIns::Else);
                            self.emit_edge_moves(t_blk, &t_args)?;
                            self.emit_node(t_blk)?;
                        } else {
                            self.emit_edge_moves(t_blk, &t_args)?;
                            self.emit_node(t_blk)?;
                            self.emit(WasmIns::Else);
                            self.emit_edge_moves(e_blk, &e_args)?;
                            self.emit_node(e_blk)?;
                        }
                        self.emit(WasmIns::End);
                        self.scopes.pop();
                        Ok(())
                    }
                    (true, false) => {
                        if e_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::I32Eqz);
                            let e_depth = self.label_depth(block, e_blk)?;
                            self.emit(WasmIns::BrIf(e_depth));
                        } else {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::I32Eqz);
                            self.emit(WasmIns::If(BlockType::Empty));
                            self.scopes.push(ScopeKind::Anonymous);
                            self.emit_branch_or_inline(block, e_blk, &e_args)?;
                            self.emit(WasmIns::End);
                            self.scopes.pop();
                        }
                        self.emit_edge_moves(t_blk, &t_args)?;
                        self.emit_node(t_blk)
                    }
                    (false, true) => {
                        if t_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            let t_depth = self.label_depth(block, t_blk)?;
                            self.emit(WasmIns::BrIf(t_depth));
                        } else {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::If(BlockType::Empty));
                            self.scopes.push(ScopeKind::Anonymous);
                            self.emit_branch_or_inline(block, t_blk, &t_args)?;
                            self.emit(WasmIns::End);
                            self.scopes.pop();
                        }
                        self.emit_edge_moves(e_blk, &e_args)?;
                        self.emit_node(e_blk)
                    }
                    (false, false) => {
                        if t_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            let t_depth = self.label_depth(block, t_blk)?;
                            self.emit(WasmIns::BrIf(t_depth));
                            self.emit_branch_or_inline(block, e_blk, &e_args)
                        } else if e_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::I32Eqz);
                            let e_depth = self.label_depth(block, e_blk)?;
                            self.emit(WasmIns::BrIf(e_depth));
                            self.emit_branch_or_inline(block, t_blk, &t_args)
                        } else {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::If(BlockType::Empty));
                            self.scopes.push(ScopeKind::Anonymous);
                            self.emit_branch_or_inline(block, t_blk, &t_args)?;
                            self.emit(WasmIns::End);
                            self.scopes.pop();
                            self.emit_branch_or_inline(block, e_blk, &e_args)
                        }
                    }
                }
            }
            InstructionData::BranchTable { arg, table, .. } => {
                let jt = &self.func.stencil.dfg.jump_tables[table];
                let default_bc = jt.default_block();
                let entries: Vec<BlockCall> = jt.as_slice().to_vec();
                let default_blk = default_bc.block(&self.func.dfg.value_lists);
                let default_args = block_call_values(self.func, default_bc);
                let entry_targets: Vec<(Block, Vec<Value>)> = entries
                    .iter()
                    .map(|&bc| {
                        (
                            bc.block(&self.func.dfg.value_lists),
                            block_call_values(self.func, bc),
                        )
                    })
                    .collect();

                let any_args =
                    !default_args.is_empty() || entry_targets.iter().any(|(_, a)| !a.is_empty());

                if !any_args && self.cfg.is_reducible {
                    let mut depths = Vec::with_capacity(entry_targets.len());
                    for &(t, _) in &entry_targets {
                        depths.push(self.label_depth(block, t)?);
                    }
                    let def_depth = self.label_depth(block, default_blk)?;
                    self.push_value(arg)?;
                    self.emit(WasmIns::BrTable(Cow::Owned(depths), def_depth));
                    return Ok(());
                }

                // General case (edge arguments or irreducible dispatcher): wrap `br_table` in
                // compact trampoline `block`s for each unique `(target, args)` destination.
                let mut unique_dests: Vec<(Block, Vec<Value>)> = Vec::new();
                let mut intern_dest = |dest: (Block, Vec<Value>)| -> u32 {
                    if let Some(pos) = unique_dests.iter().position(|d| *d == dest) {
                        pos as u32
                    } else {
                        let idx = unique_dests.len() as u32;
                        unique_dests.push(dest);
                        idx
                    }
                };
                let mut table_depths = Vec::with_capacity(entry_targets.len());
                for dest in entry_targets {
                    table_depths.push(intern_dest(dest));
                }
                let def_depth = intern_dest((default_blk, default_args));

                // Open `unique_dests.len()` nested anonymous blocks (index 0 = innermost).
                for _ in 0..unique_dests.len() {
                    self.emit(WasmIns::Block(BlockType::Empty));
                    self.scopes.push(ScopeKind::Anonymous);
                }
                self.push_value(arg)?;
                self.emit(WasmIns::BrTable(Cow::Owned(table_depths), def_depth));
                for (target, args) in unique_dests {
                    self.emit(WasmIns::End);
                    self.scopes.pop();
                    self.emit_branch_or_inline(block, target, &args)?;
                }
                Ok(())
            }
            _ => {
                // Non-terminator as last instruction (only possible in malformed IR).
                self.emit_inst_value(term)?;
                self.emit(WasmIns::Unreachable);
                Ok(())
            }
        }
    }

    /// Recursively emits `block` and its entire dominated subtree using Beyond Relooper.
    pub(super) fn emit_node(&mut self, block: Block) -> Result<()> {
        let outer_merges: Vec<Block> = self
            .cfg
            .outer_merge_children
            .get(&block)
            .cloned()
            .unwrap_or_default();
        let inner_merges: Vec<Block> = self
            .cfg
            .inner_merge_children
            .get(&block)
            .cloned()
            .unwrap_or_default();
        let is_loop = self.cfg.is_loop_header.contains(&block);

        // 1. Open outer merge blocks (`highest RPO` = outermost, `lowest RPO` = innermost).
        for &m in outer_merges.iter().rev() {
            self.emit(WasmIns::Block(BlockType::Empty));
            self.scopes.push(ScopeKind::ForwardBlock(m));
        }

        // 2. If `block` is a loop header, open `loop $block` inside outer exits, enclosing inner merges.
        if is_loop {
            self.emit(WasmIns::Loop(BlockType::Empty));
            self.scopes.push(ScopeKind::LoopHeader(block));
        }

        // 3. Open inner merge blocks (`highest RPO` = outermost, `lowest RPO` = innermost).
        for &m in inner_merges.iter().rev() {
            self.emit(WasmIns::Block(BlockType::Empty));
            self.scopes.push(ScopeKind::ForwardBlock(m));
        }

        // 4. Emit `block`'s own instructions and terminator (inlining non-wrapped children).
        self.emit_block_body(block)?;

        // 5. Close inner merge blocks in ascending RPO order and emit each merge child's subtree.
        for &m in &inner_merges {
            self.emit(WasmIns::End);
            self.scopes.pop();
            self.emit_node(m)?;
        }

        // 6. Close `loop $block` if open.
        if is_loop {
            self.emit(WasmIns::End);
            self.scopes.pop();
        }

        // 7. Close outer merge blocks in ascending RPO order and emit each exit child's subtree.
        for &m in &outer_merges {
            self.emit(WasmIns::End);
            self.scopes.pop();
            self.emit_node(m)?;
        }

        Ok(())
    }

    /// Sound fallback emitter for rare irreducible CFGs: single `loop { br_table $pc [0..N] }`.
    pub(super) fn emit_irreducible(&mut self) -> Result<()> {
        let n = self.cfg.rpo.len();
        if n == 0 {
            self.emit(WasmIns::Unreachable);
            return Ok(());
        }
        let pc_local = self
            .alloc
            .dispatch_local
            .ok_or_else(|| InternalError("missing dispatch local".to_owned()))?;
        self.emit(WasmIns::I32Const(0));
        self.emit(WasmIns::LocalSet(pc_local));

        self.emit(WasmIns::Loop(BlockType::Empty));
        self.scopes.push(ScopeKind::Anonymous); // depth = scopes.len() - 1 from any inner point

        for _ in 0..n {
            self.emit(WasmIns::Block(BlockType::Empty));
            self.scopes.push(ScopeKind::Anonymous);
        }
        let targets: Vec<u32> = (0..n as u32).collect();
        self.emit(WasmIns::LocalGet(pc_local));
        self.emit(WasmIns::BrTable(Cow::Owned(targets), 0));

        for i in 0..n {
            self.emit(WasmIns::End);
            self.scopes.pop();
            self.emit_block_body(self.cfg.rpo[i])?;
        }

        self.emit(WasmIns::End);
        self.scopes.pop();
        self.emit(WasmIns::Unreachable);
        Ok(())
    }
}
