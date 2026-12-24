use super::{CompileTarget, Wasm32Target, WasmEmitOptions, compile_clif_to_wasm};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::arena::HelperDecls;
use ahash::AHashMap;
use cranelift::codegen;
use cranelift::codegen::ir::condcodes::IntCC;
use cranelift::codegen::ir::{
    AbiParam, AtomicRmwOp, Block, BlockArg, Inst, MemFlagsData, Signature, UserFuncName, Value,
    types,
};
use cranelift::codegen::isa::CallConv;
use cranelift::frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift::prelude::InstBuilder;
use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};
use wasmtime::{
    Config, Engine, Func, Instance, Memory, MemoryType, Module, Ref, RefType, Store, Table,
    TableType,
};

fn map_err<T, E: std::fmt::Display>(res: std::result::Result<T, E>) -> Result<T> {
    res.map_err(|e| InternalError(e.to_string()))
}

fn make_test_env(pages: u32, table_size: u32) -> Result<(Engine, Store<()>, Memory, Table)> {
    let mut config = Config::new();
    config.wasm_simd(true);
    config.wasm_tail_call(true);
    config.wasm_exceptions(true);
    let engine = map_err(Engine::new(&config))?;
    let mut store = Store::new(&engine, ());
    let mem_ty = map_err(MemoryType::new(pages, None))?;
    let memory = map_err(Memory::new(&mut store, mem_ty))?;
    let tbl_ty = map_err(TableType::new(RefType::FUNCREF, table_size, None))?;
    let table = map_err(Table::new(&mut store, tbl_ty, Ref::Func(None)))?;
    Ok((engine, store, memory, table))
}

fn param(b: &FunctionBuilder<'_>, blk: Block, idx: usize) -> Result<Value> {
    b.block_params(blk)
        .get(idx)
        .copied()
        .ok_or_else(|| InternalError(format!("missing block param {idx}")))
}

fn first_result(b: &FunctionBuilder<'_>, inst: Inst) -> Result<Value> {
    b.inst_results(inst)
        .first()
        .copied()
        .ok_or_else(|| InternalError("missing instruction result".to_owned()))
}

fn validate_and_instantiate(
    engine: &Engine,
    store: &mut Store<()>,
    memory: Memory,
    table: Table,
    wasm_bytes: &[u8],
) -> Result<Func> {
    let mut validator = Validator::new_with_features(WasmFeatures::all());
    map_err(validator.validate_all(wasm_bytes))?;
    let module = map_err(Module::new(engine, wasm_bytes))?;
    let mut imports = Vec::new();
    for imp in module.imports() {
        match (imp.module(), imp.name()) {
            ("env", "memory") => imports.push(memory.into()),
            ("env", "__indirect_function_table") => imports.push(table.into()),
            (m, n) => return Err(InternalError(format!("unexpected import {m}.{n}"))),
        }
    }
    let inst = map_err(Instance::new(&mut *store, &module, &imports))?;
    inst.get_func(&mut *store, "f")
        .ok_or_else(|| InternalError("missing export f".to_owned()))
}

#[test]
fn cross_module_call_indirect_and_return_call_indirect_deep_tail_recursion() -> Result<()> {
    let (engine, mut store, memory, table) = make_test_env(4, 32)?;
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let opts = WasmEmitOptions {
        enable_exc_tag: false,
        enable_indirect_tail_calls: true,
    };

    // Module A (slot 1): tail-recursive countdown `(n: i32, acc: i64, self_slot: i32) -> i64`:
    //   if n == 0 { return acc; } else { return call_indirect(self_slot, n - 1, acc + n, self_slot); }
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I64));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx_a = codegen::Context::new();
    ctx_a.func.signature = sig.clone();
    ctx_a.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx_a.func, &mut fbc);
        let entry = b.create_block();
        let base = b.create_block();
        let rec = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let (n, acc, slot) = (
            param(&b, entry, 0)?,
            param(&b, entry, 1)?,
            param(&b, entry, 2)?,
        );
        let is_zero = b.ins().icmp_imm_s(IntCC::Equal, n, 0);
        b.ins().brif(is_zero, base, &[], rec, &[]);

        b.switch_to_block(base);
        b.seal_block(base);
        b.ins().return_(&[acc]);

        b.switch_to_block(rec);
        b.seal_block(rec);
        let sig_ref = b.import_signature(sig.clone());
        let n_minus = b.ins().iadd_imm_s(n, -1);
        let n64 = b.ins().sextend(types::I64, n);
        let next_acc = b.ins().iadd(acc, n64);
        let call = b
            .ins()
            .call_indirect(sig_ref, slot, &[n_minus, next_acc, slot]);
        let res = first_result(&b, call)?;
        b.ins().return_(&[res]);
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm_a = compile_clif_to_wasm(&mut ctx_a, &target, &helpers, &empty_slots, opts)?;
    // Verify our tail-call peephole emitted a real `ReturnCallIndirect` instruction!
    let mut saw_return_call_indirect = false;
    for payload in Parser::new(0).parse_all(&wasm_a) {
        if let Ok(Payload::CodeSectionEntry(body)) = payload {
            for op in map_err(body.get_operators_reader())? {
                if matches!(op, Ok(Operator::ReturnCallIndirect { .. })) {
                    saw_return_call_indirect = true;
                }
            }
        }
    }
    assert!(
        saw_return_call_indirect,
        "expected tail-call peephole to emit return_call_indirect"
    );

    let fn_a = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_a)?;
    map_err(table.set(&mut store, 1, Ref::Func(Some(fn_a))))?;

    // Module B (slot 2): cross-module caller invoking Module A at slot 1!
    let mut sig_b = Signature::new(CallConv::SystemV);
    sig_b.params.push(AbiParam::new(types::I32));
    sig_b.returns.push(AbiParam::new(types::I64));
    let mut ctx_b = codegen::Context::new();
    ctx_b.func.signature = sig_b;
    ctx_b.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx_b.func, &mut fbc);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let n = param(&b, entry, 0)?;
        let sig_a_ref = b.import_signature(sig);
        let slot_a = b.ins().iconst(types::I32, 1);
        let zero = b.ins().iconst(types::I64, 0);
        let call = b.ins().call_indirect(sig_a_ref, slot_a, &[n, zero, slot_a]);
        let res = first_result(&b, call)?;
        b.ins().return_(&[res]);
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm_b = compile_clif_to_wasm(&mut ctx_b, &target, &helpers, &empty_slots, opts)?;
    let fn_b = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_b)?;

    // Execute 50,000 deep tail calls across Module B -> Module A (would stack-overflow without tail calls!).
    let typed_b = map_err(fn_b.typed::<i32, i64>(&store))?;
    let n = 50_000i32;
    let expected = i64::from(n) * i64::from(n + 1) / 2;
    assert_eq!(map_err(typed_b.call(&mut store, n))?, expected);
    Ok(())
}

#[test]
fn irreducible_multi_entry_loop_executes_correctly() -> Result<()> {
    let (engine, mut store, memory, table) = make_test_env(2, 8)?;
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();

    // Irreducible CFG:
    //   entry(which, n): if which == 0 -> L1(n, 0) else -> L2(n, 100)
    //   L1(k, acc): if k <= 0 -> exit(acc) else -> L2(k - 1, acc + 1)
    //   L2(k, acc): if k <= 0 -> exit(acc) else -> L1(k - 1, acc + 10)
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I32));
    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let entry = b.create_block();
        let l1 = b.create_block();
        let l2 = b.create_block();
        let l1_body = b.create_block();
        let l2_body = b.create_block();
        let exit = b.create_block();

        b.append_block_params_for_function_params(entry);
        b.append_block_param(l1, types::I32);
        b.append_block_param(l1, types::I32);
        b.append_block_param(l2, types::I32);
        b.append_block_param(l2, types::I32);
        b.append_block_param(exit, types::I32);

        b.switch_to_block(entry);
        let (which, n) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
        let c0 = b.ins().iconst(types::I32, 0);
        let c100 = b.ins().iconst(types::I32, 100);
        let is_zero = b.ins().icmp_imm_s(IntCC::Equal, which, 0);
        b.ins().brif(
            is_zero,
            l1,
            &[BlockArg::Value(n), BlockArg::Value(c0)],
            l2,
            &[BlockArg::Value(n), BlockArg::Value(c100)],
        );

        b.switch_to_block(l1);
        let (k1, a1) = (param(&b, l1, 0)?, param(&b, l1, 1)?);
        let done1 = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, k1, 0);
        b.ins()
            .brif(done1, exit, &[BlockArg::Value(a1)], l1_body, &[]);

        b.switch_to_block(l1_body);
        let k1_next = b.ins().iadd_imm_s(k1, -1);
        let a1_next = b.ins().iadd_imm_s(a1, 1);
        b.ins()
            .jump(l2, &[BlockArg::Value(k1_next), BlockArg::Value(a1_next)]);

        b.switch_to_block(l2);
        let (k2, a2) = (param(&b, l2, 0)?, param(&b, l2, 1)?);
        let done2 = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, k2, 0);
        b.ins()
            .brif(done2, exit, &[BlockArg::Value(a2)], l2_body, &[]);

        b.switch_to_block(l2_body);
        let k2_next = b.ins().iadd_imm_s(k2, -1);
        let a2_next = b.ins().iadd_imm_s(a2, 10);
        b.ins()
            .jump(l1, &[BlockArg::Value(k2_next), BlockArg::Value(a2_next)]);

        b.switch_to_block(exit);
        let res = param(&b, exit, 0)?;
        b.ins().return_(&[res]);
        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
    }

    let wasm = compile_clif_to_wasm(
        &mut ctx,
        &target,
        &helpers,
        &empty_slots,
        WasmEmitOptions {
            enable_exc_tag: false,
            ..WasmEmitOptions::default()
        },
    )?;
    let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
    let typed = map_err(f.typed::<(i32, i32), i32>(&store))?;
    // which=0, n=4: L1(+1)->L2(+10)->L1(+1)->L2(+10)->L1(done) = 22
    assert_eq!(map_err(typed.call(&mut store, (0, 4)))?, 22);
    // which=1, n=3: 100 + L2(+10)->L1(+1)->L2(+10)->L1(done) = 121
    assert_eq!(map_err(typed.call(&mut store, (1, 3)))?, 121);
    Ok(())
}

#[test]
fn simd128_executes_in_wasmtime() -> Result<()> {
    let (engine, mut store, memory, table) = make_test_env(2, 8)?;
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();

    // SIMD128: load two I32X4 vectors from [ptr0], [ptr1], compute (a + b) * splat(3), store to [dst], return lane 2.
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I32));
    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let (p0, p1, dst) = (
            param(&b, entry, 0)?,
            param(&b, entry, 1)?,
            param(&b, entry, 2)?,
        );
        let v0 = b.ins().load(types::I32X4, MemFlagsData::trusted(), p0, 0);
        let v1 = b.ins().load(types::I32X4, MemFlagsData::trusted(), p1, 0);
        let sum = b.ins().iadd(v0, v1);
        let c3 = b.ins().iconst(types::I32, 3);
        let splat3 = b.ins().splat(types::I32X4, c3);
        let prod = b.ins().imul(sum, splat3);
        b.ins().store(MemFlagsData::trusted(), prod, dst, 0);
        let lane2 = b.ins().extractlane(prod, 2);
        b.ins().return_(&[lane2]);
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm_simd = compile_clif_to_wasm(
        &mut ctx,
        &target,
        &helpers,
        &empty_slots,
        WasmEmitOptions {
            enable_exc_tag: false,
            ..WasmEmitOptions::default()
        },
    )?;
    let f_simd = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_simd)?;
    let a_vals: [i32; 4] = [1, 2, 3, 4];
    let b_vals: [i32; 4] = [10, 20, 30, 40];
    for (i, &v) in a_vals.iter().enumerate() {
        map_err(memory.write(&mut store, 0x100 + i * 4, &v.to_le_bytes()))?;
    }
    for (i, &v) in b_vals.iter().enumerate() {
        map_err(memory.write(&mut store, 0x120 + i * 4, &v.to_le_bytes()))?;
    }
    let typed_simd = map_err(f_simd.typed::<(i32, i32, i32), i32>(&store))?;
    let lane2 = map_err(typed_simd.call(&mut store, (0x100, 0x120, 0x140)))?;
    assert_eq!(lane2, (3 + 30) * 3);
    let mut out = [0u8; 16];
    map_err(memory.read(&store, 0x140, &mut out))?;
    let mut got = [0i32; 4];
    let (chunks, _) = out.as_chunks::<4>();
    for (slot, &chunk) in got.iter_mut().zip(chunks) {
        *slot = i32::from_le_bytes(chunk);
    }
    assert_eq!(got, [33, 66, 99, 132]);
    Ok(())
}

#[test]
fn atomics_execute_in_wasmtime() -> Result<()> {
    let (engine, mut store, memory, table) = make_test_env(2, 8)?;
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();

    // Atomic RMW Add + Atomic CAS on I64
    let mut sig_at = Signature::new(CallConv::SystemV);
    sig_at.params.push(AbiParam::new(types::I32));
    sig_at.returns.push(AbiParam::new(types::I64));
    let mut ctx_at = codegen::Context::new();
    ctx_at.func.signature = sig_at;
    ctx_at.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx_at.func, &mut fbc);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let addr = param(&b, entry, 0)?;
        let inc = b.ins().iconst(types::I64, 5);
        let prev = b.ins().atomic_rmw(
            types::I64,
            MemFlagsData::trusted(),
            AtomicRmwOp::Add,
            addr,
            inc,
        );
        let expected = b.ins().iadd_imm_s(prev, 5);
        let replacement = b.ins().iconst(types::I64, 777);
        let cas_old = b
            .ins()
            .atomic_cas(MemFlagsData::trusted(), addr, expected, replacement);
        b.ins().return_(&[cas_old]);
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm_at = compile_clif_to_wasm(
        &mut ctx_at,
        &target,
        &helpers,
        &empty_slots,
        WasmEmitOptions {
            enable_exc_tag: false,
            ..WasmEmitOptions::default()
        },
    )?;
    let f_at = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_at)?;
    map_err(memory.write(&mut store, 0x200, &100i64.to_le_bytes()))?;
    let typed_at = map_err(f_at.typed::<i32, i64>(&store))?;
    assert_eq!(map_err(typed_at.call(&mut store, 0x200))?, 105);
    let mut buf = [0u8; 8];
    map_err(memory.read(&store, 0x200, &mut buf))?;
    assert_eq!(i64::from_le_bytes(buf), 777);
    Ok(())
}

#[test]
fn thread_constant_branches_eliminates_merge_sentinel_dispatch() -> Result<()> {
    // Mirrors an inlined enum-returning dispatch loop:
    //   case 0 -> returns sentinel 0x1000 (continue path)
    //   case 1 -> returns non-sentinel 0x2000 (exit path, returning the reduced value)
    //   case 2 -> returns dynamic param (must still flow through merge_blk)
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I64));
    sig.returns.push(AbiParam::new(types::I32));
    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let entry = b.create_block();
        let case0 = b.create_block();
        let case1 = b.create_block();
        let case2 = b.create_block();
        let merge = b.create_block();
        let exit_blk = b.create_block();
        let cont_blk = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.append_block_param(merge, types::I64);
        b.switch_to_block(entry);
        let (tag, dyn_v) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
        let is0 = b.ins().icmp_imm_s(IntCC::Equal, tag, 0);
        let check1 = b.create_block();
        b.ins().brif(is0, case0, &[], check1, &[]);
        b.switch_to_block(check1);
        let is1 = b.ins().icmp_imm_s(IntCC::Equal, tag, 1);
        b.ins().brif(is1, case1, &[], case2, &[]);

        b.switch_to_block(case0);
        let c_none = b.ins().iconst(types::I64, 0x1000);
        b.ins().jump(merge, &[BlockArg::Value(c_none)]);

        b.switch_to_block(case1);
        let c_exit = b.ins().iconst(types::I64, 0x2000);
        b.ins().jump(merge, &[BlockArg::Value(c_exit)]);

        b.switch_to_block(case2);
        b.ins().jump(merge, &[BlockArg::Value(dyn_v)]);

        b.switch_to_block(merge);
        let ret64 = param(&b, merge, 0)?;
        let ret32 = b.ins().ireduce(types::I32, ret64);
        let sentinel = b.ins().iconst(types::I32, 0x1000);
        let is_ne = b.ins().icmp(IntCC::NotEqual, ret32, sentinel);
        b.ins().brif(is_ne, exit_blk, &[], cont_blk, &[]);

        b.switch_to_block(cont_blk);
        let c99 = b.ins().iconst(types::I32, 99);
        b.ins().return_(&[c99]);

        b.switch_to_block(exit_blk);
        b.ins().return_(&[ret32]);

        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm = compile_clif_to_wasm(
        &mut ctx,
        &target,
        &helpers,
        &empty_slots,
        WasmEmitOptions {
            enable_exc_tag: false,
            ..WasmEmitOptions::default()
        },
    )?;
    let (engine, mut store, memory, table) = make_test_env(2, 8)?;
    let func = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
    let typed = map_err(func.typed::<(i32, i64), i32>(&store))?;
    assert_eq!(map_err(typed.call(&mut store, (0, 0)))?, 99);
    assert_eq!(map_err(typed.call(&mut store, (1, 0)))?, 0x2000);
    assert_eq!(map_err(typed.call(&mut store, (2, 0x1000)))?, 99);
    assert_eq!(map_err(typed.call(&mut store, (2, 0x3333)))?, 0x3333);
    Ok(())
}

#[test]
fn materialized_iadd_does_not_read_recycled_base_local() -> Result<()> {
    // Regression test: `base = ireduce(p0)` is used in `b0` to compute materialized
    // `addr = iadd(base, 16)` (used across multiple blocks). After `base`'s last direct use
    // in `b0`, `b1` allocates a fresh temporary that may recycle `base`'s Wasm local slot,
    // and `b2` loads/stores via `addr`. Lowering must NOT bypass `addr` to read `base`'s
    // recycled local!
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I64));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I32));
    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let b0 = b.create_block();
        let b1 = b.create_block();
        let b2 = b.create_block();
        b.append_block_params_for_function_params(b0);
        b.switch_to_block(b0);
        let (p0, p1) = (param(&b, b0, 0)?, param(&b, b0, 1)?);
        let base = b.ins().ireduce(types::I32, p0);
        let addr = b.ins().iadd_imm_s(base, 16);
        let first = b.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
        let cond = b.ins().icmp_imm_s(IntCC::NotEqual, p1, 0);
        b.ins().brif(cond, b1, &[], b2, &[]);

        b.switch_to_block(b1);
        // Force a fresh i32 temporary in `b1` after `base`'s last direct use in `b0`.
        let clobber = b.ins().iadd_imm_s(p1, 0x1234_5678);
        b.ins().store(MemFlagsData::trusted(), clobber, addr, 0);
        b.ins().jump(b2, &[]);

        b.switch_to_block(b2);
        let second = b.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
        let sum = b.ins().iadd(first, second);
        b.ins().return_(&[sum]);
        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm = compile_clif_to_wasm(
        &mut ctx,
        &target,
        &helpers,
        &empty_slots,
        WasmEmitOptions {
            enable_exc_tag: false,
            ..WasmEmitOptions::default()
        },
    )?;
    let (engine, mut store, memory, table) = make_test_env(2, 8)?;
    let func = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
    map_err(memory.write(&mut store, 0x210, &10i32.to_le_bytes()))?;
    let typed = map_err(func.typed::<(i64, i32), i32>(&store))?;
    let got = map_err(typed.call(&mut store, (0x200, 1)))?;
    assert_eq!(got, 10 + (1 + 0x1234_5678));
    Ok(())
}

#[test]
fn default_jvm_emit_options_avoid_return_call_indirect() -> Result<()> {
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let mut helper_slots: AHashMap<&'static str, u32> = AHashMap::default();
    helper_slots.insert(crate::fast::symbols::INVOKE_SLOW, 3);

    // Emit repeated static-slot helper calls (triggers `collect_helper_trampolines`) plus a
    // tail-positioned `CallIndirect` with `WasmEmitOptions::default()`, verifying that ZERO
    // `return_call_indirect` instructions are emitted (avoiding WebKit's `RestoreFrameMode`
    // JSPI stack-scan failure).
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig.clone();
    ctx.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let entry = b.create_block();
        let branch_a = b.create_block();
        let branch_b = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let (ctx_ptr, slot) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
        let helper_ref = helpers.import_into(b.func).invoke_slow;
        let zero32 = b.ins().iconst(types::I32, 0);
        let _ = b.ins().call(helper_ref, &[ctx_ptr, zero32, zero32]);
        let cond = b.ins().icmp_imm_s(IntCC::NotEqual, slot, 0);
        b.ins().brif(cond, branch_a, &[], branch_b, &[]);

        b.switch_to_block(branch_a);
        let sig_ref = b.import_signature(sig.clone());
        let tail_ind = b.ins().call_indirect(sig_ref, slot, &[ctx_ptr, slot]);
        let r_a = first_result(&b, tail_ind)?;
        b.ins().return_(&[r_a]);

        b.switch_to_block(branch_b);
        let tail_helper = b.ins().call(helper_ref, &[ctx_ptr, zero32, zero32]);
        let r_b = first_result(&b, tail_helper)?;
        b.ins().return_(&[r_b]);

        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm = compile_clif_to_wasm(
        &mut ctx,
        &target,
        &helpers,
        &helper_slots,
        WasmEmitOptions::default(),
    )?;
    let mut saw_return_call_indirect = false;
    let mut saw_call_indirect = false;
    for payload in Parser::new(0).parse_all(&wasm) {
        if let Ok(Payload::CodeSectionEntry(body)) = payload {
            for op in map_err(body.get_operators_reader())? {
                match op {
                    Ok(Operator::ReturnCallIndirect { .. }) => saw_return_call_indirect = true,
                    Ok(Operator::CallIndirect { .. }) => saw_call_indirect = true,
                    _ => {}
                }
            }
        }
    }
    assert!(
        !saw_return_call_indirect,
        "default JVM Wasm emission must not emit cross-instance return_call_indirect"
    );
    assert!(saw_call_indirect, "expected call_indirect instructions");
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "white-box Wasm lowering coverage test enumerates scalar, atomic, and SIMD opcodes"
)]
fn lower_covers_simd_unary_binary_cmp_atomics_bswap_and_fcmp() -> Result<()> {
    use cranelift_codegen::ir::AtomicRmwOp;
    use cranelift_codegen::ir::condcodes::FloatCC;

    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let opts = WasmEmitOptions {
        enable_exc_tag: false,
        ..WasmEmitOptions::default()
    };
    let validate = |wasm: &[u8]| -> Result<()> {
        let mut validator =
            Validator::new_with_features(WasmFeatures::default() | WasmFeatures::TAIL_CALL);
        map_err(validator.validate_all(wasm))?;
        Ok(())
    };

    // 1. Scalar unary ops + bswap (I16/I32/I64) + bmask + sextend (stored to memory to keep
    //    expression tree depth shallow).
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // x32
        sig.params.push(AbiParam::new(types::I64)); // x64
        sig.returns.push(AbiParam::new(types::I64));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let addr = param(&b, entry, 0)?;
            let x32 = param(&b, entry, 1)?;
            let x64 = param(&b, entry, 2)?;
            let x8 = b.ins().ireduce(types::I8, x32);
            let x16 = b.ins().ireduce(types::I16, x32);
            for (i, v) in [x8, x16, x32].into_iter().enumerate() {
                let n = b.ins().ineg(v);
                let bn = b.ins().bnot(n);
                let ab = b.ins().iabs(bn);
                let cz = b.ins().clz(ab);
                let ct = b.ins().ctz(cz);
                let pc = b.ins().popcnt(ct);
                let u = b.ins().uextend(types::I64, pc);
                b.ins()
                    .store(MemFlagsData::trusted(), u, addr, (i * 8) as i32);
            }
            let n64 = b.ins().ineg(x64);
            let bn64 = b.ins().bnot(n64);
            let ab64 = b.ins().iabs(bn64);
            let cz64 = b.ins().clz(ab64);
            let ct64 = b.ins().ctz(cz64);
            let pc64 = b.ins().popcnt(ct64);
            b.ins().store(MemFlagsData::trusted(), pc64, addr, 24);

            let bs16 = b.ins().bswap(x16);
            let bs32 = b.ins().bswap(x32);
            let bs64 = b.ins().bswap(x64);
            b.ins().store(MemFlagsData::trusted(), bs16, addr, 32);
            b.ins().store(MemFlagsData::trusted(), bs32, addr, 36);
            b.ins().store(MemFlagsData::trusted(), bs64, addr, 40);

            let bm8 = b.ins().bmask(types::I8, x8);
            let bm16 = b.ins().bmask(types::I16, x8);
            let bm32 = b.ins().bmask(types::I32, x8);
            let bm64 = b.ins().bmask(types::I64, x8);
            let s8_16 = b.ins().sextend(types::I16, bm8);
            let s8_32 = b.ins().sextend(types::I32, bm8);
            let s16_32 = b.ins().sextend(types::I32, s8_16);
            let s8_64 = b.ins().sextend(types::I64, bm8);
            let s16_64 = b.ins().sextend(types::I64, bm16);
            let s32_64 = b.ins().sextend(types::I64, bm32);
            b.ins().store(MemFlagsData::trusted(), s8_32, addr, 48);
            b.ins().store(MemFlagsData::trusted(), s16_32, addr, 52);
            b.ins().store(MemFlagsData::trusted(), s8_64, addr, 56);
            b.ins().store(MemFlagsData::trusted(), s16_64, addr, 64);
            b.ins().store(MemFlagsData::trusted(), s32_64, addr, 72);
            b.ins().return_(&[bm64]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        validate(&wasm)?;
    }

    // 2. Float unary/binary/convert + all 14 FloatCC on both F32 and F64.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // x32
        sig.params.push(AbiParam::new(types::I64)); // x64
        sig.params.push(AbiParam::new(types::F32)); // f32
        sig.params.push(AbiParam::new(types::F64)); // f64
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let addr = param(&b, entry, 0)?;
            let x32 = param(&b, entry, 1)?;
            let x64 = param(&b, entry, 2)?;
            let f32v = param(&b, entry, 3)?;
            let f64v = param(&b, entry, 4)?;

            let fa = b.ins().fneg(f32v);
            let fb = b.ins().fabs(fa);
            let fc = b.ins().sqrt(fb);
            let fd = b.ins().ceil(fc);
            let fe = b.ins().floor(fd);
            let ff = b.ins().trunc(fe);
            let fg = b.ins().nearest(ff);
            let fh = b.ins().fmin(fg, f32v);
            let fi = b.ins().fmax(fh, f32v);
            let fj = b.ins().fcopysign(fi, f32v);
            let f_prom = b.ins().fpromote(types::F64, fj);

            let da = b.ins().fneg(f64v);
            let db = b.ins().fabs(da);
            let dc = b.ins().sqrt(db);
            let dd = b.ins().ceil(dc);
            let de = b.ins().floor(dd);
            let df = b.ins().trunc(de);
            let dg = b.ins().nearest(df);
            let dh = b.ins().fmin(dg, f_prom);
            let di = b.ins().fmax(dh, f64v);
            let dj = b.ins().fcopysign(di, f64v);
            let d_dem = b.ins().fdemote(types::F32, dj);

            let c_s32 = b.ins().fcvt_from_sint(types::F32, x32);
            let c_s64 = b.ins().fcvt_from_sint(types::F64, x64);
            let c_u32 = b.ins().fcvt_from_uint(types::F32, x32);
            let c_u64 = b.ins().fcvt_from_uint(types::F64, x64);
            let f32_mix = b.ins().fadd(d_dem, c_s32);
            let f32_mix2 = b.ins().fsub(f32_mix, c_u32);
            let f64_mix = b.ins().fmul(c_s64, c_u64);
            let f64_mix2 = b.ins().fdiv(f64_mix, dj);

            for (i, cc) in [
                FloatCC::Equal,
                FloatCC::NotEqual,
                FloatCC::LessThan,
                FloatCC::LessThanOrEqual,
                FloatCC::GreaterThan,
                FloatCC::GreaterThanOrEqual,
                FloatCC::UnorderedOrLessThan,
                FloatCC::UnorderedOrLessThanOrEqual,
                FloatCC::UnorderedOrGreaterThan,
                FloatCC::UnorderedOrGreaterThanOrEqual,
                FloatCC::Ordered,
                FloatCC::Unordered,
                FloatCC::OrderedNotEqual,
                FloatCC::UnorderedOrEqual,
            ]
            .into_iter()
            .enumerate()
            {
                let c1 = b.ins().fcmp(cc, f32_mix2, f32v);
                let c2 = b.ins().fcmp(cc, f64_mix2, f64v);
                b.ins()
                    .store(MemFlagsData::trusted(), c1, addr, (i * 2) as i32);
                b.ins()
                    .store(MemFlagsData::trusted(), c2, addr, (i * 2 + 1) as i32);
            }
            let zero = b.ins().iconst(types::I32, 0);
            b.ins().return_(&[zero]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        validate(&wasm)?;
    }

    // 3. Single-threaded atomic_rmw across all ops & I8/I16/I32/I64 + atomic_cas.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // x32
        sig.params.push(AbiParam::new(types::I64)); // x64
        sig.returns.push(AbiParam::new(types::I64));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let addr = param(&b, entry, 0)?;
            let x32 = param(&b, entry, 1)?;
            let x64 = param(&b, entry, 2)?;
            let x8 = b.ins().ireduce(types::I8, x32);
            let x16 = b.ins().ireduce(types::I16, x32);
            for op in [
                AtomicRmwOp::Xchg,
                AtomicRmwOp::Add,
                AtomicRmwOp::Sub,
                AtomicRmwOp::And,
                AtomicRmwOp::Nand,
                AtomicRmwOp::Or,
                AtomicRmwOp::Xor,
                AtomicRmwOp::Smin,
                AtomicRmwOp::Smax,
                AtomicRmwOp::Umin,
                AtomicRmwOp::Umax,
            ] {
                let r8 = b
                    .ins()
                    .atomic_rmw(types::I8, MemFlagsData::trusted(), op, addr, x8);
                let r16 = b
                    .ins()
                    .atomic_rmw(types::I16, MemFlagsData::trusted(), op, addr, x16);
                let r32 = b
                    .ins()
                    .atomic_rmw(types::I32, MemFlagsData::trusted(), op, addr, x32);
                let r64 = b
                    .ins()
                    .atomic_rmw(types::I64, MemFlagsData::trusted(), op, addr, x64);
                b.ins().store(MemFlagsData::trusted(), r8, addr, 16);
                b.ins().store(MemFlagsData::trusted(), r16, addr, 20);
                b.ins().store(MemFlagsData::trusted(), r32, addr, 24);
                b.ins().store(MemFlagsData::trusted(), r64, addr, 32);
            }
            let cas32 = b.ins().atomic_cas(MemFlagsData::trusted(), addr, x32, x32);
            let cas64 = b.ins().atomic_cas(MemFlagsData::trusted(), addr, x64, x64);
            b.ins().store(MemFlagsData::trusted(), cas32, addr, 40);
            b.ins().return_(&[cas64]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        validate(&wasm)?;
    }

    // 4. All SIMD unary, binary, icmp, fcmp, swizzle, popcnt, bnot ops.
    for vty in [types::I8X16, types::I16X8, types::I32X4, types::I64X2] {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // shift
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let addr = param(&b, entry, 0)?;
            let shift = param(&b, entry, 1)?;
            let va = b.ins().load(vty, MemFlagsData::trusted(), addr, 0);
            let vb = b.ins().load(vty, MemFlagsData::trusted(), addr, 16);
            let v = b.ins().ineg(va);
            let v = b.ins().iabs(v);
            let v = b.ins().bnot(v);
            let v = b.ins().iadd(v, vb);
            let v = b.ins().isub(v, vb);
            let v = b.ins().ishl(v, shift);
            let v = b.ins().sshr(v, shift);
            let mut v = b.ins().ushr(v, shift);
            b.ins().store(MemFlagsData::trusted(), v, addr, 32);
            if vty != types::I8X16 {
                v = b.ins().imul(va, vb);
                b.ins().store(MemFlagsData::trusted(), v, addr, 48);
            }
            if vty != types::I64X2 {
                let s1 = b.ins().smin(va, vb);
                let s2 = b.ins().smax(s1, vb);
                let s3 = b.ins().umin(s2, vb);
                let s4 = b.ins().umax(s3, vb);
                b.ins().store(MemFlagsData::trusted(), s4, addr, 64);
            }
            if vty == types::I8X16 || vty == types::I16X8 {
                let s1 = b.ins().sadd_sat(va, vb);
                let s2 = b.ins().uadd_sat(s1, vb);
                let s3 = b.ins().ssub_sat(s2, vb);
                let s4 = b.ins().usub_sat(s3, vb);
                b.ins().store(MemFlagsData::trusted(), s4, addr, 80);
            }
            if vty == types::I8X16 {
                let p = b.ins().popcnt(va);
                let sw = b.ins().swizzle(p, vb);
                b.ins().store(MemFlagsData::trusted(), sw, addr, 96);
            }
            let ccs: &[IntCC] = if vty == types::I64X2 {
                &[
                    IntCC::Equal,
                    IntCC::NotEqual,
                    IntCC::SignedLessThan,
                    IntCC::SignedGreaterThan,
                    IntCC::SignedLessThanOrEqual,
                    IntCC::SignedGreaterThanOrEqual,
                ]
            } else {
                &[
                    IntCC::Equal,
                    IntCC::NotEqual,
                    IntCC::SignedLessThan,
                    IntCC::UnsignedLessThan,
                    IntCC::SignedGreaterThan,
                    IntCC::UnsignedGreaterThan,
                    IntCC::SignedLessThanOrEqual,
                    IntCC::UnsignedLessThanOrEqual,
                    IntCC::SignedGreaterThanOrEqual,
                    IntCC::UnsignedGreaterThanOrEqual,
                ]
            };
            for &cc in ccs {
                let cmp = b.ins().icmp(cc, va, vb);
                b.ins().store(MemFlagsData::trusted(), cmp, addr, 112);
            }
            let ret = b.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
            b.ins().return_(&[ret]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        validate(&wasm)?;
    }

    // 5. Float vector ops across F32X4 and F64X2.
    for vty in [types::F32X4, types::F64X2] {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let addr = param(&b, entry, 0)?;
            let va = b.ins().load(vty, MemFlagsData::trusted(), addr, 0);
            let vb = b.ins().load(vty, MemFlagsData::trusted(), addr, 16);
            let v = b.ins().fneg(va);
            let v = b.ins().fabs(v);
            let v = b.ins().sqrt(v);
            let v = b.ins().ceil(v);
            let v = b.ins().floor(v);
            let v = b.ins().trunc(v);
            let v = b.ins().nearest(v);
            b.ins().store(MemFlagsData::trusted(), v, addr, 32);
            let v2 = b.ins().fadd(va, vb);
            let v2 = b.ins().fsub(v2, vb);
            let v2 = b.ins().fmul(v2, vb);
            let v2 = b.ins().fdiv(v2, vb);
            let v2 = b.ins().fmin(v2, vb);
            let v2 = b.ins().fmax(v2, vb);
            b.ins().store(MemFlagsData::trusted(), v2, addr, 48);
            for cc in [
                FloatCC::Equal,
                FloatCC::NotEqual,
                FloatCC::LessThan,
                FloatCC::GreaterThan,
                FloatCC::LessThanOrEqual,
                FloatCC::GreaterThanOrEqual,
            ] {
                let cmp = b.ins().fcmp(cc, va, vb);
                b.ins().store(MemFlagsData::trusted(), cmp, addr, 64);
            }
            let ret = b.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
            b.ins().return_(&[ret]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        validate(&wasm)?;
    }
    Ok(())
}

#[test]
fn nested_minmax_does_not_clobber_scratch_locals() -> Result<()> {
    let (engine, mut store, memory, table) = make_test_env(4, 16)?;
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let opts = WasmEmitOptions {
        enable_exc_tag: false,
        enable_indirect_tail_calls: false,
    };

    // 1. Nested `smin(b - a + 1, size - smin(a, size))` (the ANTLR4 `CodePoint8BitCharStream.getText`
    //    pattern where tree-inlining the inner `smin` used to clobber the outer `smin`'s scratch `sa`).
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // a
        sig.params.push(AbiParam::new(types::I32)); // b
        sig.params.push(AbiParam::new(types::I32)); // size
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let a = param(&b, entry, 0)?;
            let bb = param(&b, entry, 1)?;
            let size = param(&b, entry, 2)?;
            let diff = b.ins().isub(bb, a);
            let one = b.ins().iconst(types::I32, 1);
            let req_len = b.ins().iadd(diff, one);
            let start_idx = b.ins().smin(a, size);
            let avail = b.ins().isub(size, start_idx);
            let len = b.ins().smin(req_len, avail);
            b.ins().return_(&[len]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<(i32, i32, i32), i32>(&store))?;
        for (a, bb, size) in [
            (0, 5, 200),
            (10, 14, 200),
            (128, 134, 200), // a > size - a: used to return 72 instead of 7
            (195, 250, 200),
            (210, 220, 200),
            (-10, -5, 50),
        ] {
            let expected = (bb - a + 1).min(size - a.min(size));
            let actual = map_err(typed.call(&mut store, (a, bb, size)))?;
            assert_eq!(actual, expected, "nested i32 smin({a}, {bb}, {size})");
        }
    }

    // 2. Nested 64-bit `smax`/`umin`/`umax` with non-constant second operand.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let x = param(&b, entry, 0)?;
            let y = param(&b, entry, 1)?;
            let z = param(&b, entry, 2)?;
            let lhs = b.ins().iadd(x, y);
            let inner = b.ins().smax(y, z);
            let rhs = b.ins().umax(inner, x);
            let res = b.ins().umin(lhs, rhs);
            b.ins().return_(&[res]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<(i64, i64, i64), i64>(&store))?;
        for (x, y, z) in [(100i64, 20, 50), (-5, 3, -10), (1, 1000, 500)] {
            let lhs = x.wrapping_add(y).cast_unsigned();
            let rhs = y.max(z).cast_unsigned().max(x.cast_unsigned());
            let expected = lhs.min(rhs).cast_signed();
            let actual = map_err(typed.call(&mut store, (x, y, z)))?;
            assert_eq!(actual, expected, "nested i64 minmax({x}, {y}, {z})");
        }
    }

    Ok(())
}

#[test]
fn nested_fcmp_does_not_clobber_scratch_locals() -> Result<()> {
    use cranelift::codegen::ir::condcodes::FloatCC;

    let (engine, mut store, memory, table) = make_test_env(4, 16)?;
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let opts = WasmEmitOptions {
        enable_exc_tag: false,
        enable_indirect_tail_calls: false,
    };

    // Nested `fcmp(OrderedNotEqual)` / `fcmp(UnorderedOrEqual)` where second operand evaluates
    // a tree-inlined `fcmp(OrderedNotEqual)` selecting a float of the same type.
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::F64));
    sig.params.push(AbiParam::new(types::F64));
    sig.params.push(AbiParam::new(types::F64));
    sig.returns.push(AbiParam::new(types::I32));
    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let a = param(&b, entry, 0)?;
        let c = param(&b, entry, 1)?;
        let d = param(&b, entry, 2)?;
        let inner_cond = b.ins().fcmp(FloatCC::OrderedNotEqual, c, d);
        let sel = b.ins().select(inner_cond, c, d);
        let outer_ne = b.ins().fcmp(FloatCC::OrderedNotEqual, a, sel);
        let outer_eq = b.ins().fcmp(FloatCC::UnorderedOrEqual, a, sel);
        let ne_i32 = b.ins().uextend(types::I32, outer_ne);
        let eq_i32 = b.ins().uextend(types::I32, outer_eq);
        let two = b.ins().iconst(types::I32, 2);
        let hi = b.ins().imul(eq_i32, two);
        let packed = b.ins().iadd(ne_i32, hi);
        b.ins().return_(&[packed]);
        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
    let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
    let typed = map_err(f.typed::<(f64, f64, f64), i32>(&store))?;
    for (a, c, d) in [
        (1.0, 2.0, 3.0),      // sel = 2.0; a != 2.0 (ordered) -> ne=1, eq=0
        (2.0, 2.0, 3.0),      // sel = 2.0; a == 2.0 -> ne=0, eq=1
        (f64::NAN, 1.0, 2.0), // sel = 1.0; unordered -> ne=0, eq=1
        (1.0, f64::NAN, 1.0), // inner unordered -> sel = 1.0; a == 1.0 -> ne=0, eq=1
    ] {
        let inner = c.partial_cmp(&d).is_some_and(std::cmp::Ordering::is_ne);
        let sel = if inner { c } else { d };
        let ordered_ne = a.partial_cmp(&sel).is_some_and(std::cmp::Ordering::is_ne);
        let expected = i32::from(ordered_ne) + 2 * i32::from(!ordered_ne);
        let actual = map_err(typed.call(&mut store, (a, c, d)))?;
        assert_eq!(actual, expected, "nested fcmp({a}, {c}, {d})");
    }
    Ok(())
}

#[test]
fn atomic_rmw_and_cas_do_not_clobber_scratch_locals() -> Result<()> {
    let (engine, mut store, memory, table) = make_test_env(4, 16)?;
    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let opts = WasmEmitOptions {
        enable_exc_tag: false,
        enable_indirect_tail_calls: false,
    };

    // `atomic_rmw` and `atomic_cas` with tree-inlined `smin`/`smax` operands (would clobber
    // `addr_local = scratch(I32, 0)` if `addr_local` were stored before evaluating operands).
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I32));
    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::default();
    {
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let addr = param(&b, entry, 0)?;
        let x = param(&b, entry, 1)?;
        let y = param(&b, entry, 2)?;
        let delta = b.ins().smin(x, y);
        let old = b.ins().atomic_rmw(
            types::I32,
            MemFlagsData::trusted(),
            AtomicRmwOp::Add,
            addr,
            delta,
        );
        let exp = b.ins().iadd(old, delta);
        let repl = b.ins().smax(x, y);
        let cas_old = b.ins().atomic_cas(MemFlagsData::trusted(), addr, exp, repl);
        b.ins().return_(&[cas_old]);
        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
    }
    let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
    let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
    let typed = map_err(f.typed::<(i32, i32, i32), i32>(&store))?;
    let addr_usize = 64usize;
    let addr_i32 = 64i32;
    map_err(memory.write(&mut store, addr_usize, &10i32.to_le_bytes()))?;
    let cas_old = map_err(typed.call(&mut store, (addr_i32, 30, 7)))?;
    // atomic_rmw adds min(30, 7) = 7 -> cell becomes 17; atomic_cas expects 17 and writes max(30, 7) = 30.
    assert_eq!(cas_old, 17);
    let mut buf = [0u8; 4];
    map_err(memory.read(&store, addr_usize, &mut buf))?;
    assert_eq!(i32::from_le_bytes(buf), 30);
    Ok(())
}
