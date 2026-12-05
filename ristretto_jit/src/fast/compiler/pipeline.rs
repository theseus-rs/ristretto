//! Compilation pipeline and precount/inlining analysis for [`FastCompiler`].

use super::dispatch::{
    decode_raw_to_stack_type, emit_bytecode_loop, field_type_to_stack_type,
    field_type_to_value_kind,
};
use super::{
    ENABLE_VERIFIER, EmitCtx, FastCompiler, FastHelpers, IcCursors, InlineProvider,
    MAX_INLINE_DEPTH, MAX_INLINE_INSTRUCTIONS, NoInline, PendingExceptionDispatch, PrecountState,
    ShadowState, ThrowPolicy, call_target_info, classify_intrinsic, jit_drem, jit_frem,
    method_inline_key,
};
use crate::Error::{InternalError, InvalidBlockAddress, UnsupportedMethod, UnsupportedTargetISA};
use crate::Result;
use crate::control_flow_graph::{self, StackType};
use crate::fast::abi::{
    FastFunction, FastIcTable, FastJitContext, FastShadowFrame, FastValueKind, FlatHeapAbi,
    InlineFrameEntry, MAX_FAST_CALL_DEPTH, MAX_REG_ARGS, symbols,
};
use crate::instruction::{CallTarget, call_signature};
use crate::local_type::LocalType;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{BlockArg, MemFlagsData, StackSlotData, StackSlotKind, UserFuncName};
use cranelift::codegen::isa::TargetIsa;
use cranelift::codegen::settings::Flags;
use cranelift::jit::{JITBuilder, JITModule};
use cranelift::module::{Linkage, Module, default_libcall_names};
use cranelift::prelude::*;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassFile, FieldType, Method, MethodAccessFlags};
use std::any::Any;
use std::sync::Arc;

fn precount_method(
    state: &mut PrecountState,
    isa: &dyn TargetIsa,
    inliner: &dyn InlineProvider,
    active_methods: &mut AHashSet<(usize, usize)>,
    scope_id: usize,
    parent_inline_frame_id: u32,
    depth: usize,
    remaining_shadow_budget: usize,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
) -> Result<usize> {
    let Some((max_stack, max_locals, instructions)) = method.attributes.iter().find_map(|attr| {
        if let Attribute::Code {
            max_stack,
            max_locals,
            code,
            ..
        } = attr
        {
            Some((*max_stack, *max_locals, code))
        } else {
            None
        }
    }) else {
        return Err(InternalError("No Code attribute found".to_owned()));
    };

    let constant_pool = &class_file.constant_pool;
    let base_self_roots = usize::from(max_locals) + usize::from(max_stack);
    let mut self_max_call_args = 0usize;
    let mut max_child_shadow = 0usize;

    for (bci, ins) in Instruction::with_offsets(instructions) {
        match ins {
            Instruction::New(_) | Instruction::Anewarray(_) => state.alloc_count += 1,
            Instruction::Getfield(_) | Instruction::Putfield(_) => state.field_count += 1,
            Instruction::Getstatic(_) | Instruction::Putstatic(_) => state.static_count += 1,
            Instruction::Checkcast(_) | Instruction::Instanceof(_) => state.type_check_count += 1,
            Instruction::Multianewarray(_, dims) => {
                let d = usize::from(*dims);
                self_max_call_args = self_max_call_args.max(d);
                state.max_call_args = state.max_call_args.max(d);
            }
            _ => {
                if let Some(target) = CallTarget::from_instruction(ins)
                    && classify_intrinsic(
                        constant_pool,
                        target,
                        inliner.is_object_init_noop(declaring_class_ptr),
                    )
                    .is_none()
                {
                    let (cp_idx, has_recv, kind_code) = call_target_info(target);
                    let is_vector_inline = crate::fast::simd::supports_simd_128(isa)
                        && crate::fast::simd::classify_vector_inline_op(
                            constant_pool,
                            target,
                            isa.has_native_fma(),
                        )
                        .is_some();
                    let inlined_shadow = if !is_vector_inline
                        && depth < MAX_INLINE_DEPTH
                        && let Some(child_budget) = remaining_shadow_budget
                            .checked_sub(base_self_roots + self_max_call_args)
                        && child_budget > 0
                    {
                        let mut attempt_res: Result<Option<usize>> = Ok(None);
                        let mut attempt = |callee_cf: &ClassFile<'_>,
                                           callee_method: &Method,
                                           callee_class_ptr: usize,
                                           callee_method_ptr: usize,
                                           owner: Option<Arc<dyn Any + Send + Sync>>| {
                            let callee_key = method_inline_key(callee_class_ptr, callee_method);
                            if active_methods.contains(&callee_key)
                                || !FastCompiler::can_compile(callee_cf, callee_method)
                            {
                                return;
                            }
                            let Some((callee_code, callee_exc_table)) =
                                callee_method.attributes.iter().find_map(|attr| {
                                    if let Attribute::Code {
                                        code,
                                        exception_table,
                                        ..
                                    } = attr
                                    {
                                        Some((code, exception_table))
                                    } else {
                                        None
                                    }
                                })
                            else {
                                return;
                            };
                            if !callee_exc_table.is_empty()
                                || callee_code.len() > MAX_INLINE_INSTRUCTIONS
                            {
                                return;
                            }
                            let has_return = callee_code.iter().any(|i| {
                                matches!(
                                    i,
                                    Instruction::Return
                                        | Instruction::Ireturn
                                        | Instruction::Lreturn
                                        | Instruction::Freturn
                                        | Instruction::Dreturn
                                        | Instruction::Areturn
                                )
                            });
                            if !has_return {
                                return;
                            }
                            let child_scope_id = state.next_scope_id;
                            state.next_scope_id += 1;
                            let saved_inline_frames = state.inline_frames.len();
                            let child_inline_frame_id = (saved_inline_frames + 1) as u32;
                            state.inline_frames.push(InlineFrameEntry {
                                parent: parent_inline_frame_id,
                                caller_bci: bci as u32,
                                class_ptr: callee_class_ptr,
                                method_ptr: callee_method_ptr,
                            });
                            active_methods.insert(callee_key);
                            let res = precount_method(
                                state,
                                isa,
                                inliner,
                                active_methods,
                                child_scope_id,
                                child_inline_frame_id,
                                depth + 1,
                                child_budget,
                                callee_cf,
                                callee_method,
                                callee_class_ptr,
                            );
                            active_methods.remove(&callee_key);
                            match res {
                                Ok(child_shadow) if child_shadow <= child_budget => {
                                    state.inline_plan.insert(
                                        (scope_id, bci),
                                        (child_scope_id, child_inline_frame_id),
                                    );
                                    if let Some(o) = owner {
                                        state.retained_owners.push(o);
                                    }
                                    attempt_res = Ok(Some(child_shadow));
                                }
                                Ok(_) => {
                                    state.inline_frames.truncate(saved_inline_frames);
                                }
                                Err(err) => {
                                    state.inline_frames.truncate(saved_inline_frames);
                                    attempt_res = Err(err);
                                }
                            }
                        };
                        let _ = inliner.with_inline_callee(
                            declaring_class_ptr,
                            kind_code,
                            cp_idx,
                            &mut attempt,
                        );
                        attempt_res?
                    } else {
                        None
                    };

                    if let Some(child_shadow) = inlined_shadow {
                        max_child_shadow = max_child_shadow.max(child_shadow);
                    }
                    // Retired compiled frames can still reach an inline site after class
                    // redefinition. Reserve the same slow-call arguments and IC as a regular call.
                    state.call_count += 1;
                    let (ps, _) = call_signature(constant_pool, target)?;
                    let nargs = ps.len() + usize::from(has_recv);
                    self_max_call_args = self_max_call_args.max(nargs);
                    state.max_call_args = state.max_call_args.max(nargs);
                }
            }
        }
    }

    Ok(base_self_roots + self_max_call_args + max_child_shadow)
}

impl FastCompiler {
    /// Creates a new native [`FastCompiler`] for the host ISA.
    ///
    /// Enables inline stack probing (`enable_probestack = true`, `probestack_strategy = inline`)
    /// so frames with large stack slots (e.g. shadow root buffers) probe Windows guard pages
    /// safely without requiring an external `__chkstk` runtime symbol.
    ///
    /// # Errors
    /// Returns an error if the host ISA is unsupported or Cranelift flag setup fails.
    pub fn new() -> Result<Self> {
        let isa_builder = cranelift::native::builder().map_err(UnsupportedTargetISA)?;
        let mut flag_builder = settings::builder();
        let settings = [
            ("opt_level", "speed"),
            ("enable_verifier", ENABLE_VERIFIER),
            ("enable_probestack", "true"),
            ("probestack_strategy", "inline"),
        ];
        for (name, value) in &settings {
            if flag_builder.set(name, value).is_err() {
                return Err(InternalError(
                    ["unable to set jit compiler flag '", name, "'='", value, "'"].concat(),
                ));
            }
        }
        let flags = Flags::new(flag_builder);
        let target_isa = isa_builder.finish(flags)?;
        if !matches!(target_isa.name(), "x64" | "aarch64" | "riscv64") {
            return Err(UnsupportedTargetISA(
                "fast JIT compilation is only supported on x64, aarch64, and riscv64",
            ));
        }
        Ok(Self { target_isa })
    }

    /// Returns the first reason `method` is ineligible for fast JIT compilation, or `None` if it
    /// is eligible.
    #[must_use]
    pub fn rejection_in(
        class_file: &ClassFile<'_>,
        method: &Method,
    ) -> Option<crate::CompilationRejection> {
        crate::rejection_in(class_file, method)
    }

    /// Returns `true` if `method` is eligible for production flat-heap native compilation.
    #[must_use]
    pub fn can_compile(class_file: &ClassFile<'_>, method: &Method) -> bool {
        Self::rejection_in(class_file, method).is_none()
    }

    /// Returns `true` if `method` contains at least one backward branch (loop).
    #[must_use]
    pub fn has_loop(method: &Method) -> bool {
        method.attributes.iter().any(|attr| {
            if let Attribute::Code { code, .. } = attr {
                code.iter()
                    .any(|ins| ins.branch_offsets().any(|offset| offset <= 0))
            } else {
                false
            }
        })
    }

    /// Compiles `method` into a flat-heap [`FastFunction`] with inline TLAB/barrier/IC fast paths.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    pub fn compile(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_with_inliner(
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            helper_symbols,
            &NoInline,
        )
    }

    /// Compiles `method` into a flat-heap [`FastFunction`], recursively inlining eligible hot
    /// callees supplied by `inliner` up to `MAX_INLINE_DEPTH`.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    pub fn compile_with_inliner(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        if !Self::can_compile(class_file, method) {
            return Err(UnsupportedMethod(
                "method not eligible for fast JIT".to_owned(),
            ));
        }

        let Some((max_stack, instructions, exception_table)) =
            method.attributes.iter().find_map(|attr| {
                if let Attribute::Code {
                    max_stack,
                    code,
                    exception_table,
                    ..
                } = attr
                {
                    Some((*max_stack, code, exception_table))
                } else {
                    None
                }
            })
        else {
            return Err(InternalError("No Code attribute found".to_owned()));
        };

        let constant_pool = &class_file.constant_pool;
        let descriptor = constant_pool.try_get_utf8(method.descriptor_index)?;
        let (param_types, ret_type) = FieldType::parse_method_descriptor(descriptor)?;
        let is_static = method.access_flags.contains(MethodAccessFlags::STATIC);

        let mut arg_kinds = Vec::with_capacity(param_types.len() + usize::from(!is_static));
        if !is_static {
            arg_kinds.push(FastValueKind::Object);
        }
        for ft in &param_types {
            arg_kinds.push(field_type_to_value_kind(ft));
        }
        let return_kind = ret_type
            .as_ref()
            .map_or(FastValueKind::Void, field_type_to_value_kind);
        let return_base_type = match ret_type {
            Some(FieldType::Base(bt)) => Some(bt),
            _ => None,
        };

        // Pass 1: recursively plan eligible inline sites and pre-count pinned IC slots + shadow budget.
        let mut precount = PrecountState::new();
        let mut active_methods = AHashSet::default();
        active_methods.insert(method_inline_key(declaring_class_ptr, method));
        let shadow_capacity = precount_method(
            &mut precount,
            self.target_isa.as_ref(),
            inliner,
            &mut active_methods,
            0,
            0,
            0,
            crate::FRAME_ROOT_CAPACITY,
            class_file,
            method,
            declaring_class_ptr,
        )?;
        if shadow_capacity > crate::FRAME_ROOT_CAPACITY {
            return Err(UnsupportedMethod(
                "fast JIT shadow frame exceeds capacity".to_owned(),
            ));
        }

        let ic_table = Arc::new(FastIcTable::new(
            precount.alloc_count,
            precount.field_count,
            precount.static_count,
            precount.type_check_count,
            precount.call_count,
            precount.inline_frames,
        ));
        for owner in precount.retained_owners {
            ic_table.retain_owner(owner);
        }
        let max_call_args = precount.max_call_args;
        let inline_plan = precount.inline_plan;

        let mut jit_builder =
            JITBuilder::with_isa(Arc::clone(&self.target_isa), default_libcall_names());
        jit_builder.symbol(symbols::FREM, jit_frem as *const u8);
        jit_builder.symbol(symbols::DREM, jit_drem as *const u8);
        for &(name, ptr) in helper_symbols {
            jit_builder.symbol(name, ptr);
        }
        let mut jit_module = JITModule::new(jit_builder);
        let ptr_type = jit_module.target_config().pointer_type();

        // Build function signature:
        // arity <= 4: (ctx: ptr, a0: i64, ..., a_{k-1}: i64) -> i64
        // arity >= 5: (ctx: ptr, args_ptr: ptr) -> i64
        let make_fast_sig = |module: &JITModule, arity: usize| -> Signature {
            let mut sig = module.make_signature();
            sig.params.push(AbiParam::new(ptr_type));
            if arity <= MAX_REG_ARGS {
                for _ in 0..arity {
                    sig.params.push(AbiParam::new(types::I64));
                }
            } else {
                sig.params.push(AbiParam::new(ptr_type));
            }
            sig.returns.push(AbiParam::new(types::I64));
            sig
        };

        let signature = make_fast_sig(&jit_module, arg_kinds.len());
        let class_name = class_file.class_name()?.to_str_lossy();
        let method_name = constant_pool
            .try_get_utf8(method.name_index)?
            .to_str_lossy();
        let func_name = format!(
            "fast_{}__{}",
            class_name.replace('/', "_"),
            method_name.trim_matches(|c| c == '<' || c == '>')
        );
        let func_id = jit_module.declare_function(&func_name, Linkage::Local, &signature)?;
        let mut module_ctx = jit_module.make_context();
        module_ctx.func.signature = signature;
        module_ctx.func.name = UserFuncName::user(0, func_id.as_u32());

        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut module_ctx.func, &mut fb_ctx);

        let helpers = FastHelpers::declare(&mut jit_module, &mut builder)?;

        // Import direct-call indirect signatures for arities 0..=4 and wide (>=5).
        let direct_sigs = [
            builder.import_signature(make_fast_sig(&jit_module, 0)),
            builder.import_signature(make_fast_sig(&jit_module, 1)),
            builder.import_signature(make_fast_sig(&jit_module, 2)),
            builder.import_signature(make_fast_sig(&jit_module, 3)),
            builder.import_signature(make_fast_sig(&jit_module, 4)),
            builder.import_signature(make_fast_sig(&jit_module, MAX_REG_ARGS + 1)),
        ];

        let (entry_block, blocks, reference_parameters) = control_flow_graph::get_blocks(
            &mut builder,
            constant_pool,
            instructions,
            exception_table,
        )?;
        let ref_param_set: AHashSet<Value> = reference_parameters.iter().copied().collect();
        // Snapshot the exact Java operand-stack parameter signature of every bytecode block
        // BEFORE Cranelift's SSA builder lazily appends local-variable phi parameters via `use_var`.
        let block_stack_params: AHashMap<usize, Vec<(Type, bool)>> = blocks
            .iter()
            .map(|(&pc, &blk)| {
                let params = builder
                    .block_params(blk)
                    .iter()
                    .map(|&v| (builder.func.dfg.value_type(v), ref_param_set.contains(&v)))
                    .collect();
                (pc, params)
            })
            .collect();

        builder.switch_to_block(entry_block);
        builder.append_block_params_for_function_params(entry_block);
        let entry_params: Vec<Value> = builder.block_params(entry_block).to_vec();
        let ctx_ptr = *entry_params
            .first()
            .ok_or_else(|| InternalError("missing FastJitContext parameter".to_owned()))?;

        // Declare and initialize Java local variables from incoming fast ABI parameters.
        let mut locals = LocalVariables::new();
        let mut local_idx = 0usize;
        let param_stack_types: Vec<StackType> = std::iter::once(StackType::Reference)
            .take(usize::from(!is_static))
            .chain(param_types.iter().map(field_type_to_stack_type))
            .collect();
        let mut raw_entry_args = Vec::with_capacity(param_stack_types.len());
        for (arg_i, &kind) in param_stack_types.iter().enumerate() {
            let raw_u64 = if arg_kinds.len() <= MAX_REG_ARGS {
                *entry_params
                    .get(arg_i + 1)
                    .ok_or_else(|| InternalError("missing register argument".to_owned()))?
            } else {
                let args_ptr = *entry_params
                    .get(1)
                    .ok_or_else(|| InternalError("missing args_ptr".to_owned()))?;
                builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    args_ptr,
                    (arg_i * 8) as i32,
                )
            };
            raw_entry_args.push(raw_u64);
            let var = locals.declare(&mut builder, local_idx, kind);
            let typed = decode_raw_to_stack_type(&mut builder, kind, raw_u64);
            builder.def_var(var, typed);
            local_idx += if kind.is_category_two() { 2 } else { 1 };
        }
        for ins in instructions {
            if let Some((index, ft)) = ins.local_type()? {
                locals.declare(&mut builder, index, field_type_to_stack_type(&ft));
            }
        }

        // Compute backward reference liveness and allocate ShadowFrame on native stack.
        // `frame_slot` is always linked so direct JIT calls and inlined callees carry exact
        // class/method/bci metadata; `roots_slot` is only allocated when `shadow_capacity > 0`.
        let ref_local_indices = locals.reference_indices();
        let liveness = ReferenceLiveness::new(instructions, exception_table, ref_local_indices)?;
        let frame_slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            FastShadowFrame::SIZE,
            3,
        ));
        let roots_slot = (shadow_capacity > 0).then(|| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (shadow_capacity * 8) as u32,
                3,
            ))
        });
        let shadow = ShadowState {
            liveness,
            frame_slot,
            roots_slot,
            capacity: shadow_capacity,
            inherited_roots: Vec::new(),
            inline_frame_id: 0,
        };

        let call_args_slot = (max_call_args > 0).then(|| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (max_call_args * 8) as u32,
                3,
            ))
        });

        // Load loop-invariant context fields once in prologue!
        let class_ptr = builder.ins().iconst(ptr_type, declaring_class_ptr as i64);
        let method_ptr_val = builder.ins().iconst(ptr_type, method_ptr as i64);
        let ic_table_ptr = builder
            .ins()
            .iconst(ptr_type, Arc::as_ptr(&ic_table) as usize as i64);
        let safepoint_flag_ptr = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::SAFEPOINT_FLAG_OFFSET,
        );
        let satb_active_ptr = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::SATB_ACTIVE_OFFSET,
        );
        let card_table_bias = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::CARD_TABLE_BIAS_OFFSET,
        );
        let arena_base = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::ARENA_BASE_OFFSET,
        );
        let arena_len = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::ARENA_LEN_OFFSET,
        );

        // Shared epilogue block: pops ShadowFrame, decrements call_depth, returns u64.
        let epilogue_block = builder.create_block();
        builder.append_block_param(epilogue_block, types::I64);

        // Call depth guard (prevents native stack overflow on unbounded Java recursion).
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );
        let overflowed = builder.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            depth,
            i64::from(MAX_FAST_CALL_DEPTH),
        );
        let overflow_block = builder.create_block();
        let prologue_ok = builder.create_block();
        builder.set_cold_block(overflow_block);
        builder
            .ins()
            .brif(overflowed, overflow_block, &[], prologue_ok, &[]);

        builder.switch_to_block(overflow_block);
        let bci_zero = builder.ins().iconst(types::I32, 0);
        builder
            .ins()
            .call(helpers.throw_stack_overflow, &[ctx_ptr, bci_zero]);
        let ret_zero = builder.ins().iconst(types::I64, 0);
        builder.ins().return_(&[ret_zero]);

        builder.switch_to_block(prologue_ok);
        let depth_inc = builder.ins().iadd_imm_s(depth, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            depth_inc,
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );

        // Link ShadowFrame onto thread's chain (always linked for exact call-frame metadata).
        let prev_shadow = {
            let sf = shadow.frame_slot;
            let prev = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                FastJitContext::SHADOW_FRAME_TOP_OFFSET,
            );
            let zero_cnt = builder.ins().iconst(types::I64, 0);
            let zero_u32 = builder.ins().iconst(types::I32, 0);
            let slots_addr = if let Some(rs) = shadow.roots_slot {
                builder.ins().stack_addr(ptr_type, rs, 0)
            } else {
                builder.ins().iconst(ptr_type, 0)
            };
            let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
            builder
                .ins()
                .stack_store(ptr_type, prev, sf, FastShadowFrame::PREV_OFFSET);
            builder
                .ins()
                .stack_store(types::I64, zero_cnt, sf, FastShadowFrame::COUNT_OFFSET);
            builder
                .ins()
                .stack_store(ptr_type, slots_addr, sf, FastShadowFrame::SLOTS_OFFSET);
            builder
                .ins()
                .stack_store(ptr_type, class_ptr, sf, FastShadowFrame::CLASS_PTR_OFFSET);
            builder.ins().stack_store(
                ptr_type,
                method_ptr_val,
                sf,
                FastShadowFrame::METHOD_PTR_OFFSET,
            );
            builder.ins().stack_store(
                ptr_type,
                ic_table_ptr,
                sf,
                FastShadowFrame::IC_TABLE_PTR_OFFSET,
            );
            builder
                .ins()
                .stack_store(ptr_type, zero_u32, sf, FastShadowFrame::CURRENT_BCI_OFFSET);
            builder.ins().stack_store(
                ptr_type,
                zero_u32,
                sf,
                FastShadowFrame::INLINE_FRAME_ID_OFFSET,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                sf_addr,
                ctx_ptr,
                FastJitContext::SHADOW_FRAME_TOP_OFFSET,
            );
            prev
        };

        let block_zero = *blocks.get(&0).ok_or(InvalidBlockAddress(0))?;
        let emitted_simd_preamble = class_name == "jdk/internal/vm/vector/VectorSupport"
            && crate::fast::simd::supports_simd_128(self.target_isa.as_ref())
            && crate::fast::simd::emit_vector_support_preamble(
                &mut builder,
                self.target_isa.as_ref(),
                &heap,
                ctx_ptr,
                method_name.as_ref(),
                descriptor.to_str_lossy().as_ref(),
                &raw_entry_args,
                block_zero,
                epilogue_block,
            );
        if !emitted_simd_preamble {
            builder.ins().jump(block_zero, &[]);
        }
        builder.switch_to_block(block_zero);

        let mut stack = OperandStack::with_capacity(max_stack);
        stack.mark_references(reference_parameters);

        let mut pending_dispatches: Vec<PendingExceptionDispatch> = Vec::new();
        let mut cursors = IcCursors::default();

        let method_kind_flags: i32 = match method_name.as_ref() {
            "<init>" => 1 << 30,
            "<clinit>" => 1 << 29,
            _ => 0,
        };
        {
            let mut emit = EmitCtx {
                isa: self.target_isa.as_ref(),
                heap,
                constant_pool,
                exception_table,
                helpers: &helpers,
                shadow: &shadow,
                ctx_ptr,
                class_ptr,
                declaring_class_ptr,
                ic_table_ptr,
                safepoint_flag_ptr,
                satb_active_ptr,
                card_table_bias,
                arena_base,
                arena_len,
                epilogue_block,
                return_block: epilogue_block,
                return_emitted: false,
                call_args_slot,
                direct_sigs,
                pending_dispatches: &mut pending_dispatches,
                throw_policy: ThrowPolicy::Local,
                ic_table: &ic_table,
                method_kind_flags,
                return_base_type,
                scope_id: 0,
                cursors: &mut cursors,
                inliner,
                inline_plan: &inline_plan,
            };
            emit_bytecode_loop(
                &mut emit,
                &mut builder,
                &blocks,
                &block_stack_params,
                &locals,
                &mut stack,
                instructions,
            )?;
        }

        // Emit all exception dispatch blocks for covered throwing instructions.
        for disp in pending_dispatches {
            builder.switch_to_block(disp.dispatch_block);
            builder.set_cold_block(disp.dispatch_block);
            // Host errors (`Error::Exit`, runtime shutdown, etc.) store `HOST_ERROR_SENTINEL`
            // rather than a Java Throwable pointer and must unwind past all Java handlers,
            // including `finally` (`catch_type == 0`).
            let pending = builder.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                ctx_ptr,
                FastJitContext::PENDING_EXCEPTION_OFFSET,
            );
            let is_host_error = builder.ins().icmp_imm_u(
                IntCC::Equal,
                pending,
                i64::try_from(FastJitContext::HOST_ERROR_SENTINEL).unwrap_or(1),
            );
            let host_unwind_block = builder.create_block();
            let java_dispatch_block = builder.create_block();
            builder.ins().brif(
                is_host_error,
                host_unwind_block,
                &[],
                java_dispatch_block,
                &[],
            );

            builder.switch_to_block(host_unwind_block);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);

            builder.switch_to_block(java_dispatch_block);
            let pc_u16 = u16::try_from(disp.bci).unwrap_or(u16::MAX);
            let mut matched_catch_all = false;
            for entry in exception_table {
                if !entry.range_pc.contains(&pc_u16) {
                    continue;
                }
                let handler_pc = usize::from(entry.handler_pc);
                let handler_block = *blocks
                    .get(&handler_pc)
                    .ok_or(InvalidBlockAddress(handler_pc))?;
                if entry.catch_type == 0 {
                    shadow.spill(&mut builder, &locals, &[], &[], disp.bci)?;
                    let call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
                    let exc = builder.inst_results(call)[0];
                    builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);
                    matched_catch_all = true;
                    break;
                }
                shadow.spill(&mut builder, &locals, &[], &[], disp.bci)?;
                let catch_idx = builder
                    .ins()
                    .iconst(types::I32, i64::from(entry.catch_type));
                let call = builder
                    .ins()
                    .call(helpers.exception_matches, &[ctx_ptr, class_ptr, catch_idx]);
                let is_match = builder.inst_results(call)[0];
                let take_block = builder.create_block();
                let next_entry = builder.create_block();
                builder
                    .ins()
                    .brif(is_match, take_block, &[], next_entry, &[]);

                builder.switch_to_block(take_block);
                let take_call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
                let exc = builder.inst_results(take_call)[0];
                builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);

                builder.switch_to_block(next_entry);
            }
            if !matched_catch_all {
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);
            }
        }

        // Emit shared epilogue block.
        builder.switch_to_block(epilogue_block);
        let ret_val = builder.block_params(epilogue_block)[0];
        builder.ins().store(
            MemFlagsData::trusted(),
            prev_shadow,
            ctx_ptr,
            FastJitContext::SHADOW_FRAME_TOP_OFFSET,
        );
        let cur_depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );
        let dec_depth = builder.ins().iadd_imm_s(cur_depth, -1);
        builder.ins().store(
            MemFlagsData::trusted(),
            dec_depth,
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );
        builder.ins().return_(&[ret_val]);

        builder.seal_all_blocks();
        builder.finalize(jit_module.target_config());

        if let Err(errors) = codegen::verify_function(&module_ctx.func, &*self.target_isa) {
            return Err(InternalError(format!(
                "fast JIT IR verification failed for {method_name}{descriptor}: {errors}"
            )));
        }

        jit_module.define_function(func_id, &mut module_ctx)?;
        let code_bytes = module_ctx
            .compiled_code()
            .map_or(0, |code| code.code_buffer().len());
        jit_module.clear_context(&mut module_ctx);
        jit_module.finalize_definitions()?;
        let code = jit_module.get_finalized_function(func_id);

        Ok(FastFunction::new(
            code,
            code_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            jit_module,
        ))
    }
}
