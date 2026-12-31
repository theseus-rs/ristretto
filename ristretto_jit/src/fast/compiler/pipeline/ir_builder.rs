//! Cranelift CLIF IR builder ([`build_fast_ir`]) for root, OSR, and bundled Wasm methods.

use super::super::dispatch::{
    decode_raw_to_stack_type, emit_bytecode_loop, field_type_to_stack_type,
    field_type_to_value_kind,
};
use super::super::ea;
use super::super::{
    EmitCtx, FastCompiler, IcCursors, InlineProvider, LeafShadowMeta, PendingExceptionDispatch,
    PrecountState, ShadowState, TailCallTarget, ThrowPolicy, VirtualObject, WasmBundleCollector,
    class_has_final_instance_fields, emit_inline_thin_monitorenter, emit_inline_thin_monitorexit,
    i64_to_ptr, method_inline_key, ptr_to_i64,
};
use super::analysis::{analyze_bytecode_from, has_branch_to_zero, written_local_slots};
use super::jsr_expand::{contains_jsr_or_ret, expand_jsr_subroutines};
use super::precount::precount_method;
use super::{BuiltFastIr, BundleEntryFacts, emit_exception_dispatches, frame_depth_cost};
use crate::Error::{InternalError, InvalidBlockAddress, UnsupportedMethod};
use crate::Result;
use crate::control_flow_graph::{self, StackType};
use crate::fast::abi::{
    DeoptSite, FastFieldKind, FastIcTable, FastJitContext, FastValueKind, FlatHeapAbi,
    MAX_FAST_CALL_DEPTH, MAX_REG_ARGS,
};
use crate::fast::arena::HelperDecls;
use crate::fast::wasm_backend::CompileTarget;
use crate::local_type::LocalType;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{
    BlockArg, MemFlagsData, StackSlot, StackSlotData, StackSlotKind, UserFuncName,
};
use cranelift::prelude::*;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{BaseType, ClassFile, FieldType, Method, MethodAccessFlags};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

pub(crate) fn build_fast_ir(
    target_isa: CompileTarget<'_>,
    helper_decls: &HelperDecls,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    method_ptr: usize,
    heap: FlatHeapAbi,
    inliner: &dyn InlineProvider,
    osr_entry: Option<(usize, &[FastValueKind])>,
    mut bundle: Option<&mut WasmBundleCollector>,
    entry_facts: BundleEntryFacts<'_>,
) -> Result<BuiltFastIr> {
    let is_bundled_callee = entry_facts.is_bundled_callee;
    let entry_non_null_mask = entry_facts.non_null_mask;
    let entry_cha_verified_mask = entry_facts.cha_verified_mask;
    let entry_cha_verified = entry_facts.cha_epoch_verified;
    if !FastCompiler::can_compile(class_file, method) {
        return Err(UnsupportedMethod(
            "method not eligible for fast JIT".to_owned(),
        ));
    }
    if osr_entry.is_some()
        && method
            .access_flags
            .contains(MethodAccessFlags::SYNCHRONIZED)
    {
        return Err(UnsupportedMethod(
            "OSR not supported on synchronized methods".to_owned(),
        ));
    }

    // Expand legacy Java 1.4/1.5 `jsr`/`ret` subroutines into per-call-site copies on native
    // targets so all downstream passes operate on standard CFG bytecode.
    let expanded_method_storage: Option<Method> = if contains_jsr_or_ret(
        method
            .attributes
            .iter()
            .find_map(|attr| match attr {
                Attribute::Code { code, .. } => Some(code.as_slice()),
                _ => None,
            })
            .unwrap_or(&[]),
    ) {
        if matches!(target_isa, CompileTarget::Wasm32(_)) || osr_entry.is_some() {
            return Err(UnsupportedMethod(
                "jsr/ret expansion not supported for wasm32 or OSR".to_owned(),
            ));
        }
        let Some((orig_code, orig_ex)) = method.attributes.iter().find_map(|attr| match attr {
            Attribute::Code {
                code,
                exception_table,
                ..
            } => Some((code.as_slice(), exception_table.as_slice())),
            _ => None,
        }) else {
            return Err(InternalError("No Code attribute found".to_owned()));
        };
        let Some((expanded_code, expanded_ex)) = expand_jsr_subroutines(orig_code, orig_ex) else {
            return Err(UnsupportedMethod(
                "unsupported jsr/ret subroutine structure".to_owned(),
            ));
        };
        let mut cloned = method.clone();
        for attr in &mut cloned.attributes {
            if let Attribute::Code {
                code,
                exception_table,
                ..
            } = attr
            {
                *code = expanded_code;
                *exception_table = expanded_ex;
                break;
            }
        }
        Some(cloned)
    } else {
        None
    };
    let jsr_expanded = expanded_method_storage.is_some();
    let method: &Method = expanded_method_storage.as_ref().unwrap_or(method);

    let Some((max_stack, max_locals, instructions, exception_table)) =
        method.attributes.iter().find_map(|attr| {
            if let Attribute::Code {
                max_stack,
                max_locals,
                code,
                exception_table,
                ..
            } = attr
            {
                Some((*max_stack, *max_locals, code, exception_table))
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
    let is_synchronized = method
        .access_flags
        .contains(MethodAccessFlags::SYNCHRONIZED);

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
    let root_has_loop = instructions
        .iter()
        .any(|ins| ins.branch_offsets().any(|off| off <= 0));
    let root_is_sync_no_loop = is_synchronized && !root_has_loop && instructions.len() <= 32;
    // Loop-free multi-branch object factories (`>= 3` non-throw `new` sites, e.g. switch-based
    // AST/decoder/protocol builders) are dominated by heap allocation; keeping their Tier-2
    // inline budget compact on single-threaded `wasm32` prevents 20-30 KiB constructor-inlining
    // compile stalls while preserving full throughput for allocation-free compute helpers.
    let root_is_alloc_factory = !root_has_loop
        && instructions
            .iter()
            .enumerate()
            .filter(|&(idx, ins)| {
                if !matches!(ins, Instruction::New(_)) {
                    return false;
                }
                !instructions
                    .iter()
                    .skip(idx + 1)
                    .take(12)
                    .take_while(|next| {
                        !matches!(
                            next,
                            Instruction::Return
                                | Instruction::Ireturn
                                | Instruction::Lreturn
                                | Instruction::Freturn
                                | Instruction::Dreturn
                                | Instruction::Areturn
                                | Instruction::Putfield(_)
                                | Instruction::Putstatic(_)
                                | Instruction::Aastore
                        )
                    })
                    .any(|next| matches!(next, Instruction::Athrow))
            })
            .count()
            >= 3;
    let effective_mega_spec = inliner.is_mega_specialized()
        || (is_bundled_callee && root_has_loop && inliner.has_bundled_mega_callee());
    let mut precount = PrecountState::new(
        inliner.is_tier2(),
        inliner.use_wide_inline_budget(),
        effective_mega_spec,
        matches!(target_isa, CompileTarget::Wasm32(_)),
        root_has_loop,
        root_is_sync_no_loop,
        root_is_alloc_factory,
        is_bundled_callee,
    );
    if let Some(map) = entry_facts.fast_leaf_map {
        precount.fast_leaf_ids.extend(map.keys().copied());
    }
    let mut active_methods = AHashMap::default();
    active_methods.insert(method_inline_key(declaring_class_ptr, method), 1);
    let incoming_ref_count = arg_kinds
        .iter()
        .filter(|&&k| k == FastValueKind::Object)
        .count();
    let root_entry_bci = osr_entry.map_or(0, |(bci, _)| bci);
    let root_precomputed_analysis = osr_entry.map(|_| {
        analyze_bytecode_from(
            instructions,
            exception_table,
            declaring_class_ptr,
            inliner,
            false,
            root_entry_bci,
        )
    });
    let empty_root_params = AHashMap::default();
    let raw_shadow_capacity = precount_method(
        &mut precount,
        target_isa,
        inliner,
        &mut bundle,
        &mut active_methods,
        0,
        0,
        0,
        crate::FRAME_ROOT_CAPACITY,
        class_file,
        method,
        declaring_class_ptr,
        method_ptr,
        osr_entry.is_none(),
        true,
        root_precomputed_analysis,
        &empty_root_params,
    )?;

    // Pass 2: intraprocedural escape analysis (Lock Elision + Scalar Replacement) over the planned
    // inline tree (skipped for OSR entries where pre-loop objects already reside on the heap).
    let ea_plan = if osr_entry.is_none() {
        ea::analyze_escape(
            target_isa,
            inliner,
            &precount.inline_plan,
            &precount.indy_plan,
            class_file,
            method,
            declaring_class_ptr,
        )
    } else {
        ea::EaPlan::default()
    };

    let base_shadow = raw_shadow_capacity.saturating_add(ea_plan.extra_shadow_ref_roots);
    let shadow_capacity = if is_synchronized {
        let sync_min = incoming_ref_count.max(2);
        base_shadow.saturating_add(1).max(sync_min)
    } else {
        base_shadow
    };
    if shadow_capacity > crate::FRAME_ROOT_CAPACITY {
        return Err(UnsupportedMethod(
            "fast JIT shadow frame exceeds capacity".to_owned(),
        ));
    }

    let ic_table = Arc::new(FastIcTable::with_extended(
        precount.alloc_count,
        precount.field_count,
        precount.static_count,
        precount.type_check_count,
        precount.aastore_count,
        precount.ldc_count,
        precount.call_count,
        precount.indy_count,
        precount.inline_frames,
    ));
    ic_table.set_has_loops(precount.has_loops);
    let compiled_fast_t1 =
        target_isa.is_fast_tier1_opt_none() && !inliner.is_tier2() && osr_entry.is_none();
    ic_table.set_compiled_fast_t1(compiled_fast_t1);
    let needs_t1_promotion = compiled_fast_t1
        || (!inliner.is_tier2()
            && if inliner.use_wide_inline_budget() {
                precount.has_speculatable_call_sites || precount.indy_count > 0
            } else {
                precount.call_count > 0 || precount.indy_count > 0
            });
    ic_table.set_needs_t1_promotion(needs_t1_promotion);
    for owner in precount.retained_owners {
        ic_table.retain_owner(owner);
    }
    for info in ea_plan.scalar_allocs.values() {
        if let Some(o) = &info.owner {
            ic_table.retain_owner(Arc::clone(o));
        }
    }
    let max_call_args = precount.max_call_args;
    let inline_plan = precount.inline_plan;
    let indy_plan = precount.indy_plan;
    let scope_analyses = precount.scope_analyses;

    let ptr_type = target_isa.pointer_type();
    let abi = target_isa.abi_layout();
    let call_conv = target_isa.default_call_conv();

    // Build function signature:
    // Normal: arity <= 4: (ctx: ptr, a0: i64, ..., a_{k-1}: i64) -> i64
    //         arity >= 5: (ctx: ptr, args_ptr: ptr) -> i64
    // OSR:    (ctx: ptr, locals_ptr: ptr) -> i64
    let make_fast_sig = |arity: usize| -> Signature {
        let mut sig = Signature::new(call_conv);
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

    let native_clif_type = |kind: FastValueKind| -> Option<Type> {
        match kind {
            FastValueKind::Void => None,
            FastValueKind::Int => Some(types::I32),
            FastValueKind::Long => Some(types::I64),
            FastValueKind::Float => Some(types::F32),
            FastValueKind::Double => Some(types::F64),
            FastValueKind::Object => Some(ptr_type),
        }
    };
    let signature = if osr_entry.is_some() {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(ptr_type));
        sig.params.push(AbiParam::new(ptr_type));
        sig.returns.push(AbiParam::new(types::I64));
        sig
    } else if is_bundled_callee {
        // Private intra-module Wasm callees use native-width CLIF parameter and return types
        // (eliminating all caller/callee `i64` boxing/unboxing and `call_args_slot` spills).
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(ptr_type));
        for &kind in &arg_kinds {
            if let Some(ty) = native_clif_type(kind) {
                sig.params.push(AbiParam::new(ty));
            }
        }
        if let Some(ret_ty) = native_clif_type(return_kind) {
            sig.returns.push(AbiParam::new(ret_ty));
        }
        sig
    } else {
        make_fast_sig(arg_kinds.len())
    };
    let class_name = class_file.class_name()?.to_str_lossy();
    let method_name = constant_pool
        .try_get_utf8(method.name_index)?
        .to_str_lossy();
    let mut module_ctx = codegen::Context::new();
    module_ctx.func.signature = signature.clone();
    module_ctx.func.name = UserFuncName::default();

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut module_ctx.func, &mut fb_ctx);

    let helpers = helper_decls.import_into(builder.func);

    // Import direct-call indirect signatures for arities 0..=MAX_REG_ARGS and wide (>MAX_REG_ARGS).
    let direct_sigs: [_; MAX_REG_ARGS + 2] =
        std::array::from_fn(|arity| builder.import_signature(make_fast_sig(arity)));

    let (entry_block, blocks, reference_parameters) = control_flow_graph::get_blocks_for_ptr(
        &mut builder,
        constant_pool,
        instructions,
        exception_table,
        ptr_type,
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

    // Declare and initialize Java local variables from incoming fast ABI parameters (or OSR locals).
    let has_tail_self_call = osr_entry.is_none()
        && !precount.tail_self_call_bcis.is_empty()
        && precount.call_count == precount.tail_self_call_bcis.len()
        && precount.hot_call_count == precount.tail_self_call_bcis.len()
        && precount.indy_count == 0;
    let written_locals = written_local_slots(instructions);
    let mut locals = LocalVariables::new_for_ptr(ptr_type);
    let mut raw_entry_args = Vec::new();
    let mut typed_entry_args = Vec::new();
    let mut param_slots: Vec<(usize, StackType)> = Vec::new();
    if let Some((osr_bci, osr_local_kinds)) = osr_entry {
        if !blocks.contains_key(&osr_bci)
            || !block_stack_params.get(&osr_bci).is_some_and(Vec::is_empty)
        {
            return Err(UnsupportedMethod(
                "OSR entry target must be an empty-stack block header".to_owned(),
            ));
        }
        let locals_ptr = *entry_params
            .get(1)
            .ok_or_else(|| InternalError("missing OSR locals_ptr parameter".to_owned()))?;
        for (slot_idx, &kind) in osr_local_kinds.iter().enumerate() {
            let stack_ty = match kind {
                FastValueKind::Void => continue,
                FastValueKind::Int => StackType::Primitive(types::I32),
                FastValueKind::Long => StackType::Primitive(types::I64),
                FastValueKind::Float => StackType::Primitive(types::F32),
                FastValueKind::Double => StackType::Primitive(types::F64),
                FastValueKind::Object => StackType::Reference,
            };
            let raw_u64 = builder.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                locals_ptr,
                (slot_idx * 8) as i32,
            );
            let typed = decode_raw_to_stack_type(&mut builder, ptr_type, stack_ty, raw_u64);
            if written_locals.contains(&slot_idx) {
                let var = locals.declare(&mut builder, slot_idx, stack_ty);
                builder.def_var(var, typed);
            } else {
                locals.declare_immutable(slot_idx, stack_ty, typed);
            }
            param_slots.push((slot_idx, stack_ty));
        }
    } else {
        let mut local_idx = 0usize;
        let param_stack_types: Vec<StackType> = std::iter::once(StackType::Reference)
            .take(usize::from(!is_static))
            .chain(param_types.iter().map(field_type_to_stack_type))
            .collect();
        raw_entry_args.reserve(param_stack_types.len());
        typed_entry_args.reserve(param_stack_types.len());
        param_slots.reserve(param_stack_types.len());
        for (arg_i, &kind) in param_stack_types.iter().enumerate() {
            let (raw_u64, typed) = if is_bundled_callee {
                let typed = *entry_params
                    .get(arg_i + 1)
                    .ok_or_else(|| InternalError("missing bundled parameter".to_owned()))?;
                let raw = if is_synchronized {
                    super::super::dispatch::encode_stack_value_to_u64(
                        &mut builder,
                        arg_kinds[arg_i],
                        typed,
                    )
                } else {
                    typed
                };
                (raw, typed)
            } else {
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
                let typed = decode_raw_to_stack_type(&mut builder, ptr_type, kind, raw_u64);
                (raw_u64, typed)
            };
            raw_entry_args.push(raw_u64);
            typed_entry_args.push(typed);
            if !has_tail_self_call && !written_locals.contains(&local_idx) {
                locals.declare_immutable(local_idx, kind, typed);
            } else {
                let var = locals.declare(&mut builder, local_idx, kind);
                builder.def_var(var, typed);
            }
            param_slots.push((local_idx, kind));
            local_idx += if kind.is_category_two() { 2 } else { 1 };
        }
    }
    for ins in instructions {
        if let Some((index, ft)) = ins.local_type()? {
            locals.ensure_declared(&mut builder, index, field_type_to_stack_type(&ft));
        }
    }

    // Declare zero-initialized Cranelift SSA variables for all Escape-Analysis scalar-replaced
    // objects so every field variable is defined across the entire CFG and every reference field
    // is tracked in `ShadowState::virtual_ref_vars` for GC safepoints.
    let mut virtual_objs: AHashMap<ea::AllocKey, VirtualObject> = AHashMap::default();
    let mut virtual_ref_vars: Vec<Variable> = Vec::new();
    for (&alloc_key, info) in &ea_plan.scalar_allocs {
        let mut fields = AHashMap::default();
        for f in &info.fields {
            let (ty, zero) = match f.kind {
                FastFieldKind::Boolean
                | FastFieldKind::Byte
                | FastFieldKind::Char
                | FastFieldKind::Short
                | FastFieldKind::Int => (types::I32, builder.ins().iconst(types::I32, 0)),
                FastFieldKind::Long => (types::I64, builder.ins().iconst(types::I64, 0)),
                FastFieldKind::Reference => (ptr_type, builder.ins().iconst(ptr_type, 0)),
                FastFieldKind::Float => (types::F32, builder.ins().f32const(0.0)),
                FastFieldKind::Double => (types::F64, builder.ins().f64const(0.0)),
            };
            let var = builder.declare_var(ty);
            builder.def_var(var, zero);
            if f.kind == FastFieldKind::Reference {
                virtual_ref_vars.push(var);
            }
            fields.insert(f.byte_offset, (var, f.kind));
        }
        virtual_objs.insert(alloc_key, VirtualObject { fields });
    }
    for (&member_key, &rep_key) in &ea_plan.scalar_alloc_aliases {
        if let Some(rep_vobj) = virtual_objs.get(&rep_key).cloned() {
            virtual_objs.insert(member_key, rep_vobj);
        }
    }

    let depth_cost = frame_depth_cost(shadow_capacity, max_call_args);
    let has_calls =
        precount.call_count > 0 || precount.hot_call_count > 0 || precount.indy_count > 0;
    let max_leaf_hot_calls = if abi.is_wasm32 { 8 } else { 2 };
    let effective_hot_calls = precount
        .hot_call_count
        .saturating_sub(precount.fast_leaf_hot_calls);
    let is_leaf_frame = osr_entry.is_none()
        && depth_cost <= 2
        && shadow_capacity <= 96
        && !(is_synchronized && is_static)
        && !precount.has_loops
        && !precount.has_non_root_monitors
        && (effective_hot_calls == 0
            || (effective_hot_calls <= max_leaf_hot_calls && !precount.has_entry_call))
        && precount.indy_count == 0
        && class_name != "jdk/internal/vm/vector/VectorSupport";

    // Compute backward reference liveness and allocate ShadowFrame on native stack.
    // Leaf frames skip prologue shadow-frame allocation/linking completely on the hot path and
    // lazily materialize/link a minimal `FastShadowFrame` only inside cold throw / catch / SATB paths.
    let ref_local_indices = locals.reference_indices();
    let liveness = ReferenceLiveness::new(instructions, exception_table, ref_local_indices)?;
    let class_ptr = builder.ins().iconst(ptr_type, declaring_class_ptr as i64);
    let method_ptr_val = builder.ins().iconst(ptr_type, method_ptr as i64);
    let ic_table_ptr = builder
        .ins()
        .iconst(ptr_type, Arc::as_ptr(&ic_table) as usize as i64);
    let (frame_slot, roots_slot, leaf_meta) = if is_leaf_frame {
        (
            Rc::new(Cell::new(None)),
            Rc::new(Cell::new(None)),
            Some(LeafShadowMeta {
                ctx_ptr,
                class_ptr_raw: declaring_class_ptr,
                method_ptr_raw: method_ptr,
                ic_table_ptr_raw: Arc::as_ptr(&ic_table) as usize,
            }),
        )
    } else {
        let sf = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            abi.sf_size,
            if abi.is_wasm32 { 4 } else { 3 },
        ));
        let rs = (shadow_capacity > 0).then(|| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (shadow_capacity * abi.ptr_bytes as usize) as u32,
                3,
            ))
        });
        (Rc::new(Cell::new(Some(sf))), Rc::new(Cell::new(rs)), None)
    };
    let pinned_roots: Vec<Value> = if !is_leaf_frame && osr_entry.is_none() && !has_tail_self_call {
        let mut pinned = Vec::new();
        for (&(slot_idx, kind), &typed_val) in param_slots.iter().zip(typed_entry_args.iter()) {
            if kind == StackType::Reference
                && !written_locals.contains(&slot_idx)
                && pinned.len() < shadow_capacity
                && !pinned.contains(&typed_val)
            {
                pinned.push(typed_val);
            }
        }
        pinned
    } else {
        Vec::new()
    };
    let mut shadow = ShadowState {
        ptr_type,
        abi,
        is_big_endian: target_isa.is_big_endian(),
        liveness,
        frame_slot,
        roots_slot,
        shared_throws: Rc::new(super::super::SharedThrowBlocks::default()),
        capacity: shadow_capacity,
        pinned_roots,
        inherited_roots: Vec::new(),
        virtual_ref_vars,
        inline_frame_id: 0,
        leaf_meta,
    };

    let call_args_slot = (max_call_args > 0).then(|| {
        builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (max_call_args * 8) as u32,
            3,
        ))
    });

    // Native loop backedges use strip-mined register countdowns (`native_sp_countdown`) so hot
    // inner loops execute zero memory loads and zero `atomic_load` alias barriers; the cold
    // countdown-expiry block loads `safepoint_flag_ptr` lazily with `readonly`.
    let safepoint_flag_ptr: Option<Value> = None;
    let native_sp_countdown = (precount.has_loops && !abi.is_wasm32).then(|| {
        let sp_var = builder.declare_var(types::I32);
        let stride: i64 = if precount.call_count > 0 { 512 } else { 1024 };
        let init = builder.ins().iconst(types::I32, stride);
        builder.def_var(sp_var, init);
        (sp_var, stride)
    });
    let wasm_coop_chunk = (precount.has_loops && abi.is_wasm32).then(|| {
        let chunk_var = builder.declare_var(types::I32);
        let init_var = builder.declare_var(types::I32);
        let b = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_coop_budget,
        );
        let cap = builder.ins().iconst(types::I32, 1024);
        let chunk = builder.ins().smin(b, cap);
        builder.def_var(chunk_var, chunk);
        builder.def_var(init_var, chunk);
        (chunk_var, init_var)
    });
    let (satb_active_ptr, card_table_bias, arena_base, arena_len) = if precount.has_hot_ref_stores {
        let ro = MemFlagsData::trusted().with_readonly(true);
        let satb = Some(
            builder
                .ins()
                .load(ptr_type, ro, ctx_ptr, abi.ctx_satb_active),
        );
        if heap.inline_cards_offset != 0 {
            // Pure slab target uses inline per-block card marking (zero global card-table bias loads).
            (satb, None, None, None)
        } else {
            (
                satb,
                Some(
                    builder
                        .ins()
                        .load(ptr_type, ro, ctx_ptr, abi.ctx_card_table_bias),
                ),
                Some(
                    builder
                        .ins()
                        .load(ptr_type, ro, ctx_ptr, abi.ctx_arena_base),
                ),
                Some(builder.ins().load(ptr_type, ro, ctx_ptr, abi.ctx_arena_len)),
            )
        }
    } else {
        (None, None, None, None)
    };

    // Shared epilogue block: releases `ACC_SYNCHRONIZED` monitor (if any), pops ShadowFrame,
    // decrements call_depth, and returns u64. Leaf frames return directly with zero overhead.
    let epilogue_block = builder.create_block();
    builder.append_block_param(epilogue_block, types::I64);
    let epilogue_no_unlock = if is_synchronized {
        let blk = builder.create_block();
        builder.append_block_param(blk, types::I64);
        blk
    } else {
        epilogue_block
    };

    let skip_call_depth = !is_leaf_frame
        && entry_facts.skip_call_depth_check
        && depth_cost <= 2
        && !precount.has_loops;
    let prev_shadow = if is_leaf_frame {
        None
    } else {
        let entry_depth = if skip_call_depth {
            None
        } else {
            // Call depth guard (prevents native stack overflow on unbounded Java recursion).
            let max_allowed_depth = MAX_FAST_CALL_DEPTH.saturating_sub(depth_cost);
            let depth = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_call_depth,
            );
            let overflowed = builder.ins().icmp_imm_s(
                IntCC::UnsignedGreaterThan,
                depth,
                i64::from(max_allowed_depth),
            );
            let overflow_block = builder.create_block();
            let prologue_ok = builder.create_block();
            builder.set_cold_block(overflow_block);
            builder
                .ins()
                .brif(overflowed, overflow_block, &[], prologue_ok, &[]);
            builder.seal_block(overflow_block);
            builder.seal_block(prologue_ok);

            builder.switch_to_block(overflow_block);
            let bci_zero = builder.ins().iconst(types::I32, 0);
            builder
                .ins()
                .call(helpers.throw_stack_overflow, &[ctx_ptr, bci_zero]);
            if is_bundled_callee {
                match return_kind {
                    FastValueKind::Void => {
                        builder.ins().return_(&[]);
                    }
                    FastValueKind::Int | FastValueKind::Object => {
                        let z = builder.ins().iconst(types::I32, 0);
                        builder.ins().return_(&[z]);
                    }
                    FastValueKind::Long => {
                        let z = builder.ins().iconst(types::I64, 0);
                        builder.ins().return_(&[z]);
                    }
                    FastValueKind::Float => {
                        let z = builder.ins().f32const(0.0);
                        builder.ins().return_(&[z]);
                    }
                    FastValueKind::Double => {
                        let z = builder.ins().f64const(0.0);
                        builder.ins().return_(&[z]);
                    }
                }
            } else {
                let ret_zero = builder.ins().iconst(types::I64, 0);
                builder.ins().return_(&[ret_zero]);
            }

            builder.switch_to_block(prologue_ok);
            let depth_inc = builder.ins().iadd_imm_s(depth, i64::from(depth_cost));
            builder.ins().store(
                MemFlagsData::trusted(),
                depth_inc,
                ctx_ptr,
                abi.ctx_call_depth,
            );
            Some(depth)
        };

        // Link ShadowFrame onto thread's chain (always linked for exact call-frame metadata).
        let sf = shadow.ensure_frame_slot(&mut builder);
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_shadow_frame_top,
        );
        let init_cnt = builder
            .ins()
            .iconst(ptr_type, shadow.pinned_roots.len() as i64);
        let zero_meta = builder.ins().iconst(types::I64, 0);
        let slots_addr = if let Some(rs) = shadow.ensure_roots_slot(&mut builder) {
            let slot_stride = abi.ptr_bytes as usize;
            for (idx, &val) in shadow.pinned_roots.iter().enumerate() {
                builder
                    .ins()
                    .stack_store(ptr_type, val, rs, (idx * slot_stride) as i32);
            }
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder.ins().stack_store(ptr_type, prev, sf, abi.sf_prev);
        builder
            .ins()
            .stack_store(ptr_type, init_cnt, sf, abi.sf_count);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, abi.sf_slots);
        builder
            .ins()
            .stack_store(ptr_type, class_ptr, sf, abi.sf_class_ptr);
        if abi.is_wasm32 {
            // Single 16-byte SIMD store initializes `[method_ptr, ic_table_ptr, bci=0, inline_id=0]`.
            let mut meta_bytes = [0u8; 16];
            meta_bytes[0..4].copy_from_slice(&(method_ptr as u32).to_le_bytes());
            meta_bytes[4..8]
                .copy_from_slice(&(Arc::as_ptr(&ic_table) as usize as u32).to_le_bytes());
            let meta_const = builder
                .func
                .dfg
                .constants
                .insert(codegen::ir::ConstantData::from(meta_bytes.as_slice()));
            let meta_vec = builder.ins().vconst(types::I32X4, meta_const);
            builder.ins().store(
                MemFlagsData::trusted(),
                meta_vec,
                sf_addr,
                abi.sf_method_ptr,
            );
        } else {
            builder
                .ins()
                .stack_store(ptr_type, method_ptr_val, sf, abi.sf_method_ptr);
            builder
                .ins()
                .stack_store(ptr_type, ic_table_ptr, sf, abi.sf_ic_table_ptr);
            // Zero both `current_bci` and `inline_frame_id` in a single 64-bit store.
            builder
                .ins()
                .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
        }
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            ctx_ptr,
            abi.ctx_shadow_frame_top,
        );
        Some((prev, entry_depth))
    };

    let Some(&block_zero) = blocks.get(&0) else {
        return Err(InvalidBlockAddress(0));
    };
    // Only eliminate tail self-recursion when the method contains no other observable calls;
    // otherwise a callee (such as `StackWalker`, `Thread.getStackTrace`, or an exception
    // constructor) could observe the missing recursive stack frames.
    let tail_call = has_tail_self_call.then(|| {
        let depth_var = builder.declare_var(types::I32);
        let zero_d = builder.ins().iconst(types::I32, 0);
        builder.def_var(depth_var, zero_d);
        TailCallTarget {
            loop_block: block_zero,
            param_slots: param_slots.clone(),
            depth_var,
            tail_bcis: precount.tail_self_call_bcis,
        }
    });
    let entry_jump_target = if let Some((osr_bci, _)) = osr_entry {
        let Some(&osr_block) = blocks.get(&osr_bci) else {
            return Err(InvalidBlockAddress(osr_bci));
        };
        osr_block
    } else {
        block_zero
    };
    if osr_entry.is_none() && (!abi.is_wasm32 || cfg!(target_family = "wasm")) && needs_t1_promotion
    {
        // Lightweight Tier-1 invocation counter on both native and `wasm32`: promotes truly hot
        // Tier-1 methods (including monomorphic/direct-call leaf methods cached in `CallIc`) to
        // Tier-2 once they cross `T1_PROMOTE_THRESHOLD`, with zero overhead in Tier-2/T3/T4.
        let inv_ptr = builder
            .ins()
            .iconst(ptr_type, ic_table.t1_invocations_ptr() as usize as i64);
        let inv = builder
            .ins()
            .load(types::I32, MemFlagsData::trusted(), inv_ptr, 0);
        let next_inv = builder.ins().iadd_imm_s(inv, 1);
        builder
            .ins()
            .store(MemFlagsData::trusted(), next_inv, inv_ptr, 0);
        let promote_threshold = if precount.has_loops {
            if abi.is_wasm32 {
                FastIcTable::T1_PROMOTE_LOOP_BACKEDGE_THRESHOLD
            } else {
                FastIcTable::T1_PROMOTE_LOOP_THRESHOLD
            }
        } else if abi.is_wasm32 {
            if instructions.len() > 48 {
                32_768
            } else {
                16_384
            }
        } else if instructions.len() > 80 {
            FastIcTable::T1_PROMOTE_LARGE_THRESHOLD
        } else {
            FastIcTable::T1_PROMOTE_THRESHOLD
        };
        let reached =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, next_inv, i64::from(promote_threshold));
        let t1_mark = builder.create_block();
        let t1_cont = builder.create_block();
        builder.set_cold_block(t1_mark);
        builder.ins().brif(reached, t1_mark, &[], t1_cont, &[]);
        builder.seal_block(t1_mark);
        builder.switch_to_block(t1_mark);
        let ready_ptr = builder
            .ins()
            .iconst(ptr_type, ic_table.t1_promote_ready_ptr() as usize as i64);
        let one = builder.ins().iconst(types::I32, 1);
        builder
            .ins()
            .store(MemFlagsData::trusted(), one, ready_ptr, 0);
        if abi.is_wasm32 {
            let zero = builder.ins().iconst(types::I32, 0);
            builder
                .ins()
                .store(MemFlagsData::trusted(), zero, ctx_ptr, abi.ctx_coop_budget);
        } else {
            // One-shot cold safepoint poll so background Tier-2 compilation enqueues immediately
            // even during allocation-free steady-state execution.
            let sf = shadow.ensure_frame_slot(&mut builder);
            if let Some(rs) = shadow.ensure_roots_slot(&mut builder) {
                let slot_stride = abi.ptr_bytes as usize;
                let mut ref_idx = 0usize;
                for (&typed_arg, &kind) in typed_entry_args.iter().zip(&arg_kinds) {
                    if kind == FastValueKind::Object && ref_idx < shadow.capacity {
                        builder.ins().stack_store(
                            ptr_type,
                            typed_arg,
                            rs,
                            (ref_idx * slot_stride) as i32,
                        );
                        ref_idx += 1;
                    }
                }
                let cnt = builder.ins().iconst(ptr_type, ref_idx as i64);
                builder.ins().stack_store(ptr_type, cnt, sf, abi.sf_count);
            }
            let zero_meta = builder.ins().iconst(types::I64, 0);
            builder
                .ins()
                .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
            let leaf_prev = shadow.link_if_leaf(&mut builder);
            builder.ins().call(helpers.safepoint_poll, &[ctx_ptr]);
            shadow.unlink_if_leaf(&mut builder, leaf_prev);
        }
        builder.ins().jump(t1_cont, &[]);
        builder.seal_block(t1_cont);
        builder.switch_to_block(t1_cont);
    }
    let mut deopt_sites: Vec<DeoptSite> = Vec::new();
    let mut deopt_vals_slot: Option<StackSlot> = None;
    let sync_monitor_obj = if is_synchronized {
        let emit_sync_prologue_pending_check =
            |b: &mut FunctionBuilder<'_>,
             deopt_sites: &mut Vec<DeoptSite>,
             deopt_vals_slot: &mut Option<StackSlot>,
             ok_target: Block| {
                let pending = b.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    ctx_ptr,
                    abi.ctx_pending_exception,
                );
                let zero_ret = b.ins().iconst(types::I64, 0);
                if !abi.is_wasm32 {
                    b.ins().brif(
                        pending,
                        epilogue_no_unlock,
                        &[BlockArg::Value(zero_ret)],
                        ok_target,
                        &[],
                    );
                    return;
                }
                let exc_blk = b.create_block();
                let coop_blk = b.create_block();
                b.set_cold_block(exc_blk);
                b.set_cold_block(coop_blk);
                b.ins().brif(pending, exc_blk, &[], ok_target, &[]);
                b.seal_block(exc_blk);
                b.switch_to_block(exc_blk);
                let is_coop = b.ins().icmp_imm_u(
                    IntCC::Equal,
                    pending,
                    i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
                );
                b.ins().brif(
                    is_coop,
                    coop_blk,
                    &[],
                    epilogue_no_unlock,
                    &[BlockArg::Value(zero_ret)],
                );
                b.seal_block(coop_blk);
                b.switch_to_block(coop_blk);
                let mut local_descs = Vec::with_capacity(param_slots.len());
                let mut flat_vals = Vec::with_capacity(param_slots.len());
                for (&(slot, _), (&raw_arg, &kind)) in param_slots
                    .iter()
                    .zip(raw_entry_args.iter().zip(&arg_kinds))
                {
                    local_descs.push((slot as u16, kind));
                    flat_vals.push(raw_arg);
                }
                let site_id = deopt_sites.len() as i64;
                deopt_sites.push(DeoptSite {
                    frames: vec![crate::fast::abi::DeoptFrameDesc {
                        class_ptr: declaring_class_ptr,
                        method_ptr,
                        bci: 0,
                        locals: local_descs.into_boxed_slice(),
                        stack: Box::new([]),
                        has_return_type: ret_type.is_some(),
                    }]
                    .into_boxed_slice(),
                    reason: crate::fast::abi::DeoptReason::CoopYield,
                });
                let vals_ptr = if flat_vals.is_empty() {
                    b.ins().iconst(ptr_type, 0)
                } else {
                    let need_bytes = (flat_vals.len() * 8) as u32;
                    let slot = if let Some(existing) = *deopt_vals_slot {
                        let data = &mut b.func.sized_stack_slots[existing];
                        if data.size < need_bytes {
                            data.size = need_bytes;
                        }
                        existing
                    } else {
                        let fresh = b.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            need_bytes,
                            3,
                        ));
                        *deopt_vals_slot = Some(fresh);
                        fresh
                    };
                    for (i, &val) in flat_vals.iter().enumerate() {
                        b.ins().stack_store(ptr_type, val, slot, (i * 8) as i32);
                    }
                    b.ins().stack_addr(ptr_type, slot, 0)
                };
                let desc_addr = ic_table.alloc_deopt_trap_site(crate::fast::abi::DeoptTrapSite {
                    site_id: site_id as i32,
                    nvals: flat_vals.len() as i32,
                    ic_table_ptr: std::ptr::from_ref(&*ic_table) as usize,
                });
                let desc_ptr = b.ins().iconst(ptr_type, desc_addr as i64);
                let call = b
                    .ins()
                    .call(helpers.deopt_trap, &[ctx_ptr, desc_ptr, vals_ptr]);
                let ret = b.inst_results(call)[0];
                b.ins().jump(epilogue_no_unlock, &[BlockArg::Value(ret)]);
            };
        let leaf_prev_enter: Cell<Option<Value>> = Cell::new(None);
        let spill_entry_refs = |b: &mut FunctionBuilder<'_>| -> Result<()> {
            let sf = shadow.ensure_frame_slot(b);
            if let Some(rs) = shadow.ensure_roots_slot(b) {
                let slot_stride = abi.ptr_bytes as usize;
                let mut ref_idx = 0usize;
                for (&typed_arg, &kind) in typed_entry_args.iter().zip(&arg_kinds) {
                    if kind == FastValueKind::Object && ref_idx < shadow.capacity {
                        b.ins().stack_store(
                            ptr_type,
                            typed_arg,
                            rs,
                            (ref_idx * slot_stride) as i32,
                        );
                        ref_idx += 1;
                    }
                }
                let cnt = b.ins().iconst(ptr_type, ref_idx as i64);
                b.ins().stack_store(ptr_type, cnt, sf, abi.sf_count);
            }
            let zero_meta = b.ins().iconst(types::I64, 0);
            b.ins()
                .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
            leaf_prev_enter.set(shadow.link_if_leaf(b));
            Ok(())
        };
        let monitor_obj = if is_static {
            spill_entry_refs(&mut builder)?;
            let call = builder
                .ins()
                .call(helpers.monitorenter_static, &[ctx_ptr, class_ptr]);
            let raw_m_obj = builder.inst_results(call)[0];
            let m_obj = i64_to_ptr(&mut builder, ptr_type, raw_m_obj);
            emit_sync_prologue_pending_check(
                &mut builder,
                &mut deopt_sites,
                &mut deopt_vals_slot,
                block_zero,
            );
            m_obj
        } else {
            let this_obj = *typed_entry_args
                .first()
                .ok_or_else(|| InternalError("missing synchronized receiver".to_owned()))?;
            emit_inline_thin_monitorenter(
                &mut builder,
                abi,
                ctx_ptr,
                heap,
                this_obj,
                0,
                helpers.monitorenter,
                spill_entry_refs,
                |b, done| {
                    shadow.unlink_if_leaf(b, leaf_prev_enter.get());
                    emit_sync_prologue_pending_check(
                        b,
                        &mut deopt_sites,
                        &mut deopt_vals_slot,
                        done,
                    );
                },
            )?;
            builder.ins().jump(block_zero, &[]);
            this_obj
        };
        // Keep the locked monitor object rooted across every GC safepoint/call in the method
        // even if bytecode overwrites local 0 (`this`).
        shadow.inherited_roots.push(monitor_obj);
        Some(monitor_obj)
    } else {
        let emitted_simd_preamble = osr_entry.is_none()
            && class_name == "jdk/internal/vm/vector/VectorSupport"
            && crate::fast::simd::supports_simd_128(target_isa)
            && crate::fast::simd::emit_vector_support_preamble(
                &mut builder,
                target_isa,
                &heap,
                ctx_ptr,
                method_name.as_ref(),
                descriptor.to_str_lossy().as_ref(),
                &raw_entry_args,
                block_zero,
                epilogue_block,
            );
        if !emitted_simd_preamble {
            builder.ins().jump(entry_jump_target, &[]);
        }
        None
    };
    if !has_tail_self_call
        && osr_entry.is_none()
        && !has_branch_to_zero(instructions, exception_table)
    {
        builder.seal_block(block_zero);
    }
    let entry_block_switched = osr_entry.is_none();
    if entry_block_switched {
        builder.switch_to_block(block_zero);
    }

    let mut stack = OperandStack::with_capacity_and_ptr(max_stack, ptr_type);
    stack.mark_references(reference_parameters);

    let mut pending_dispatches: Vec<PendingExceptionDispatch> = Vec::new();
    let mut bundled_func_refs: AHashMap<u32, codegen::ir::FuncRef> = AHashMap::default();
    let mut bundled_call_sites: Vec<(u32, u64, u64, bool)> = Vec::new();
    let mut cursors = IcCursors::default();
    let mut call_site_locations: Vec<(usize, usize, u32)> = Vec::with_capacity(precount.call_count);

    let method_kind_flags: i32 = match method_name.as_ref() {
        "<init>" => 1 << 30,
        "<clinit>" => 1 << 29,
        _ => 0,
    };
    let emit_final_freeze =
        method_name.as_ref() == "<init>" && class_has_final_instance_fields(class_file);
    let mut initial_elision = super::super::BarrierElisionState::default();
    // Every non-static JVM method is guaranteed to have a non-null receiver (`this`) at entry.
    if !is_static && let Some(&this_val) = typed_entry_args.first() {
        initial_elision.record_non_null(this_val);
    }
    // Inter-procedural entry facts proven across all intra-module callers of a private bundled callee.
    if entry_non_null_mask != 0 {
        for (i, (&(_, kind), &arg_val)) in param_slots
            .iter()
            .zip(typed_entry_args.iter())
            .enumerate()
            .take(64)
        {
            if kind == StackType::Reference && ((entry_non_null_mask >> i) & 1) != 0 {
                initial_elision.record_non_null(arg_val);
            }
        }
    }
    if entry_cha_verified_mask != 0 {
        for (i, (&(_, kind), &arg_val)) in param_slots
            .iter()
            .zip(typed_entry_args.iter())
            .enumerate()
            .take(64)
        {
            if kind == StackType::Reference && ((entry_cha_verified_mask >> i) & 1) != 0 {
                initial_elision.record_cha_verified(arg_val);
            }
        }
    }
    if entry_cha_verified {
        initial_elision.record_cha_epoch_verified();
    }
    // Every incoming reference parameter was constructed before this method began.
    if method_kind_flags != (1 << 30) {
        for (&(_, kind), &arg_val) in param_slots.iter().zip(typed_entry_args.iter()) {
            if kind == StackType::Reference {
                initial_elision.record_preexisting(arg_val);
            }
        }
    }
    // Primitive `byte[]` / `boolean[]` and `final` reference/array parameters have exact runtime
    // `type_id`s (when non-null), enabling compile-time safe `bastore`/`aastore`/`checkcast`.
    let param_arg_offset = usize::from(!is_static);
    for (idx, ft) in param_types.iter().enumerate() {
        if let Some(&arg_val) = typed_entry_args.get(idx + param_arg_offset) {
            match ft {
                FieldType::Array(inner) if matches!(**inner, FieldType::Base(BaseType::Byte)) => {
                    initial_elision.record_type_id(arg_val, heap.type_id_byte_array);
                }
                FieldType::Array(inner)
                    if matches!(**inner, FieldType::Base(BaseType::Boolean)) =>
                {
                    initial_elision.record_type_id(arg_val, heap.type_id_boolean_array);
                }
                FieldType::Object(_) | FieldType::Array(_) => {
                    let desc = ft.descriptor();
                    if let Some((tid, owner)) =
                        inliner.resolve_exact_type_id(declaring_class_ptr, &desc)
                    {
                        if let Some(o) = owner {
                            ic_table.retain_owner(o);
                        }
                        initial_elision.record_type_id(arg_val, tid);
                    }
                }
                FieldType::Base(_) => {}
            }
        }
    }
    let self_call_ref = (precount.has_direct_self_call
        && !abi.is_wasm32
        && osr_entry.is_none()
        && !needs_t1_promotion
        && !is_bundled_callee)
        .then(|| {
            let user_name_ref =
                builder
                    .func
                    .declare_imported_user_function(codegen::ir::UserExternalName {
                        namespace: crate::fast::arena::SELF_CALL_NAMESPACE,
                        index: 0,
                    });
            let sig_ref = builder.import_signature(builder.func.signature.clone());
            builder.import_function(ExtFuncData {
                name: ExternalName::user(user_name_ref),
                signature: sig_ref,
                colocated: true,
                patchable: false,
            })
        });

    {
        let root_has_monitors = is_synchronized
            || instructions
                .iter()
                .any(|ins| matches!(ins, Instruction::Monitorenter | Instruction::Monitorexit));
        let mut emit = EmitCtx {
            isa: target_isa,
            ptr_type,
            abi,
            heap,
            constant_pool,
            exception_table,
            helpers: &helpers,
            shadow: &shadow,
            ctx_ptr,
            class_ptr,
            method_ptr: method_ptr_val,
            declaring_class_ptr,
            declaring_method_ptr: method_ptr,
            ic_table_ptr,
            safepoint_flag_ptr,
            native_sp_countdown,
            wasm_coop_chunk,
            satb_active_ptr,
            card_table_bias,
            arena_base,
            arena_len,
            has_calls,
            has_allocs: precount.has_allocs,
            has_hot_allocs: precount.has_hot_allocs,
            has_monitors: root_has_monitors,
            sync_monitor_obj: if is_static { None } else { sync_monitor_obj },
            max_locals: usize::from(max_locals),
            param_slots,
            deopt_local_types: AHashMap::default(),
            tail_call,
            block_terminated_override: false,
            rce_elided_bcis: AHashSet::default(),
            epilogue_block,
            epilogue_no_unlock_block: epilogue_no_unlock,
            return_block: epilogue_block,
            return_emitted: false,
            call_args_slot,
            deopt_vals_slot: &mut deopt_vals_slot,
            direct_sigs,
            self_call_ref,
            bundled_func_refs: &mut bundled_func_refs,
            fast_leaf_map: entry_facts.fast_leaf_map,
            bundled_call_sites: &mut bundled_call_sites,
            pending_dispatches: &mut pending_dispatches,
            shared_dispatch_blocks: AHashMap::default(),
            direct_npe_handlers: AHashMap::default(),
            direct_aioobe_handlers: AHashMap::default(),
            outer_direct_npe: None,
            outer_direct_aioobe: None,
            outer_caught_builtins: 0,
            lazy_shared_throws: None,
            lazy_caught_builtins: 0b111,
            throw_policy: ThrowPolicy::Local { fallback: None },
            ic_table: &ic_table,
            cha_valid_ptr: entry_facts
                .cha_valid_ptr
                .unwrap_or_else(|| ic_table.cha_valid_ptr() as usize),
            method_kind_flags,
            in_init_method: method_kind_flags == (1 << 30),
            emit_final_freeze,
            return_base_type,
            return_is_raw_i64: true,
            has_return_type: ret_type.is_some(),
            coop_yield_block: None,
            scope_id: 0,
            entry_bci: root_entry_bci,
            entry_block_switched,
            cursors: &mut cursors,
            call_site_locations: &mut call_site_locations,
            deopt_sites: &mut deopt_sites,
            deopt_chain: &[],
            inliner,
            inline_plan: &inline_plan,
            indy_plan: &indy_plan,
            scope_analyses: &scope_analyses,
            ea_plan: &ea_plan,
            virtual_objs: &virtual_objs,
            barrier_elision: initial_elision,
            return_exit_facts: None,
            return_val_fact: None,
            in_cold_bytecode: false,
            in_throw_only_bytecode: false,
            in_synthetic_thunk: jsr_expanded || inliner.is_synthetic_thunk(declaring_class_ptr),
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
    ic_table.set_call_site_locations(call_site_locations);
    if !deopt_sites.is_empty() {
        if jsr_expanded {
            return Err(UnsupportedMethod(
                "jsr-expanded method cannot emit deopt sites".to_owned(),
            ));
        }
        ic_table.set_deopt_sites(deopt_sites);
    }

    // Emit all exception dispatch blocks for covered throwing instructions.
    emit_exception_dispatches(
        &mut builder,
        ctx_ptr,
        class_ptr,
        &helpers,
        &shadow,
        &locals,
        exception_table,
        &blocks,
        pending_dispatches,
        |b| {
            let zero = b.ins().iconst(types::I64, 0);
            b.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);
        },
    )?;

    // Emit shared out-of-loop throw blocks on `wasm32` (outside all loops so Wasmtime LICM
    // never hoists cold throw `type_id`s or `0` immediates into hot loop preheaders).
    if let Some(npe_blk) = shadow.shared_throws.npe.get() {
        builder.seal_block(npe_blk);
        builder.switch_to_block(npe_blk);
        let sf = shadow.ensure_frame_slot(&mut builder);
        let zero_cnt = builder.ins().iconst(ptr_type, 0);
        builder
            .ins()
            .stack_store(ptr_type, zero_cnt, sf, abi.sf_count);
        let zero_meta = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
        let leaf_prev = shadow.link_if_leaf(&mut builder);
        let zero_bci = builder.ins().iconst(types::I32, 0);
        builder.ins().call(helpers.throw_npe, &[ctx_ptr, zero_bci]);
        shadow.unlink_if_leaf(&mut builder, leaf_prev);
        let zero_ret = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(epilogue_block, &[BlockArg::Value(zero_ret)]);
    }
    if let Some(aioobe_blk) = shadow.shared_throws.aioobe.get() {
        builder.seal_block(aioobe_blk);
        builder.switch_to_block(aioobe_blk);
        let idx = builder.block_params(aioobe_blk)[0];
        let len = builder.block_params(aioobe_blk)[1];
        let sf = shadow.ensure_frame_slot(&mut builder);
        let zero_cnt = builder.ins().iconst(ptr_type, 0);
        builder
            .ins()
            .stack_store(ptr_type, zero_cnt, sf, abi.sf_count);
        let zero_meta = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
        let leaf_prev = shadow.link_if_leaf(&mut builder);
        let zero_bci = builder.ins().iconst(types::I32, 0);
        builder
            .ins()
            .call(helpers.throw_aioobe, &[ctx_ptr, zero_bci, idx, len]);
        shadow.unlink_if_leaf(&mut builder, leaf_prev);
        let zero_ret = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(epilogue_block, &[BlockArg::Value(zero_ret)]);
    }
    if let Some(arith_blk) = shadow.shared_throws.arith.get() {
        builder.seal_block(arith_blk);
        builder.switch_to_block(arith_blk);
        let sf = shadow.ensure_frame_slot(&mut builder);
        let zero_cnt = builder.ins().iconst(ptr_type, 0);
        builder
            .ins()
            .stack_store(ptr_type, zero_cnt, sf, abi.sf_count);
        let zero_meta = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
        let leaf_prev = shadow.link_if_leaf(&mut builder);
        let zero_bci = builder.ins().iconst(types::I32, 0);
        builder
            .ins()
            .call(helpers.throw_arith, &[ctx_ptr, zero_bci]);
        shadow.unlink_if_leaf(&mut builder, leaf_prev);
        let zero_ret = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(epilogue_block, &[BlockArg::Value(zero_ret)]);
    }
    if let Some(so_blk) = shadow.shared_throws.stack_overflow.get() {
        builder.seal_block(so_blk);
        builder.switch_to_block(so_blk);
        let zero_bci = builder.ins().iconst(types::I32, 0);
        builder
            .ins()
            .call(helpers.throw_stack_overflow, &[ctx_ptr, zero_bci]);
        let zero_ret = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(epilogue_block, &[BlockArg::Value(zero_ret)]);
    }

    // Emit shared epilogue block.
    builder.switch_to_block(epilogue_block);
    let ret_val = builder.block_params(epilogue_block)[0];
    if let Some(monitor_obj) = sync_monitor_obj {
        let leaf_prev_exit: Cell<Option<Value>> = Cell::new(None);
        let spill_exit_roots = |b: &mut FunctionBuilder<'_>| -> Result<()> {
            let sf = shadow.ensure_frame_slot(b);
            // Root both the locked monitor object and any returned reference while releasing the
            // monitor (in case an unbalanced unlock triggers `IllegalMonitorStateException`).
            if let Some(rs) = shadow.ensure_roots_slot(b) {
                b.ins().stack_store(ptr_type, monitor_obj, rs, 0);
                let root_cnt = if return_kind == FastValueKind::Object {
                    let ret_ptr = i64_to_ptr(b, ptr_type, ret_val);
                    b.ins()
                        .stack_store(ptr_type, ret_ptr, rs, abi.ptr_bytes as i32);
                    2i64
                } else {
                    1i64
                };
                let cnt = b.ins().iconst(ptr_type, root_cnt);
                b.ins().stack_store(ptr_type, cnt, sf, abi.sf_count);
            }
            let zero_meta = b.ins().iconst(types::I64, 0);
            b.ins()
                .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
            leaf_prev_exit.set(shadow.link_if_leaf(b));
            Ok(())
        };
        if is_static {
            spill_exit_roots(&mut builder)?;
            let zero_u32 = builder.ins().iconst(types::I32, 0);
            let monitor_obj64 = ptr_to_i64(&mut builder, ptr_type, monitor_obj);
            builder
                .ins()
                .call(helpers.monitorexit, &[ctx_ptr, zero_u32, monitor_obj64]);
        } else {
            emit_inline_thin_monitorexit(
                &mut builder,
                abi,
                ctx_ptr,
                heap,
                monitor_obj,
                0,
                helpers.monitorexit,
                spill_exit_roots,
                |b, done| {
                    shadow.unlink_if_leaf(b, leaf_prev_exit.get());
                    b.ins().jump(done, &[]);
                },
            )?;
        }
        builder
            .ins()
            .jump(epilogue_no_unlock, &[BlockArg::Value(ret_val)]);

        builder.switch_to_block(epilogue_no_unlock);
    }
    let final_ret = builder.block_params(epilogue_no_unlock)[0];
    if let Some((chunk_var, init_var)) = wasm_coop_chunk {
        let taken = builder.use_var(init_var);
        let cur = builder.use_var(chunk_var);
        let used = builder.ins().isub(taken, cur);
        let global_b = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_coop_budget,
        );
        let rem = builder.ins().isub(global_b, used);
        let zero_b = builder.ins().iconst(types::I32, 0);
        let clamped = builder.ins().smax(rem, zero_b);
        builder.ins().store(
            MemFlagsData::trusted(),
            clamped,
            ctx_ptr,
            abi.ctx_coop_budget,
        );
    }
    if let Some((prev, entry_depth)) = prev_shadow {
        builder.ins().store(
            MemFlagsData::trusted(),
            prev,
            ctx_ptr,
            abi.ctx_shadow_frame_top,
        );
        if let Some(d) = entry_depth {
            builder
                .ins()
                .store(MemFlagsData::trusted(), d, ctx_ptr, abi.ctx_call_depth);
        }
    }
    if is_bundled_callee {
        match return_kind {
            FastValueKind::Void => {
                builder.ins().return_(&[]);
            }
            FastValueKind::Int | FastValueKind::Object => {
                let v = builder.ins().ireduce(types::I32, final_ret);
                builder.ins().return_(&[v]);
            }
            FastValueKind::Long => {
                builder.ins().return_(&[final_ret]);
            }
            FastValueKind::Float => {
                let i = builder.ins().ireduce(types::I32, final_ret);
                let f = builder.ins().bitcast(types::F32, MemFlagsData::new(), i);
                builder.ins().return_(&[f]);
            }
            FastValueKind::Double => {
                let f = builder
                    .ins()
                    .bitcast(types::F64, MemFlagsData::new(), final_ret);
                builder.ins().return_(&[f]);
            }
        }
    } else {
        builder.ins().return_(&[final_ret]);
    }

    builder.seal_all_blocks();
    builder.finalize(target_isa.frontend_config());

    if cfg!(debug_assertions)
        && let Err(errors) = codegen::verify_function(&module_ctx.func, target_isa.flags_or_isa())
    {
        return Err(InternalError(format!(
            "fast JIT IR verification failed for {method_name}{descriptor}: {errors}"
        )));
    }

    Ok(BuiltFastIr {
        signature,
        module_ctx,
        arg_kinds,
        return_kind,
        ic_table,
        bundled_call_sites,
        skipped_call_depth: skip_call_depth,
        is_leaf_frame,
        has_loops: precount.has_loops,
        is_synchronized,
    })
}
