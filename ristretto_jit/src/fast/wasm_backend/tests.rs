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

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "comprehensive Wasm backend lowering coverage test enumerates scalar, memory, and SIMD opcodes"
)]
fn lower_direct_covers_all_scalar_memory_and_simd_ops() -> Result<()> {
    use super::lower::lower_function_to_wasm;
    use cranelift::codegen::ir::condcodes::FloatCC;
    use cranelift::codegen::ir::{ConstantData, TrapCode};

    let target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let opts = WasmEmitOptions {
        enable_exc_tag: false,
        enable_indirect_tail_calls: false,
    };
    let validate = |wasm: &[u8]| -> Result<()> {
        let mut validator = Validator::new_with_features(WasmFeatures::all());
        map_err(validator.validate_all(wasm))?;
        Ok(())
    };

    // 1. Direct lowering (no egraph rewrite) of scalar ops, 64-bit split stores, floats, loads,
    //    stores (aligned + unaligned), bitcasts, traps, mulhi, shifts/rotates, minmax, and IntCC.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // x32
        sig.params.push(AbiParam::new(types::I32)); // y32
        sig.params.push(AbiParam::new(types::I64)); // x64
        sig.params.push(AbiParam::new(types::I64)); // y64
        sig.params.push(AbiParam::new(types::F32)); // f32v
        sig.params.push(AbiParam::new(types::F64)); // f64v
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
            let y32 = param(&b, entry, 2)?;
            let x64 = param(&b, entry, 3)?;
            let y64 = param(&b, entry, 4)?;
            let f32v = param(&b, entry, 5)?;
            let f64v = param(&b, entry, 6)?;

            // Non-simm32 64-bit constant stores: LocalGet base, I32Const base, and computed base.
            let big64 = b.ins().iconst(types::I64, 0x0123_4567_89AB_CDEFu64 as i64);
            b.ins().store(MemFlagsData::trusted(), big64, addr, 0);
            let const_addr = b.ins().iconst(types::I32, 0x100);
            b.ins().store(MemFlagsData::trusted(), big64, const_addr, 8);
            let computed_addr = b.ins().iadd(addr, y32);
            b.ins()
                .store(MemFlagsData::trusted(), big64, computed_addr, 16);

            // Reversed const + base address folding and negative offset fallback in resolve_addr_and_offset.
            let c16 = b.ins().iconst(types::I32, 16);
            let rev_addr = b.ins().iadd(c16, addr);
            let rev_val = b
                .ins()
                .load(types::I32, MemFlagsData::trusted(), rev_addr, 0);
            b.ins().store(MemFlagsData::trusted(), rev_val, addr, 24);
            let neg_val = b.ins().load(types::I32, MemFlagsData::trusted(), addr, -4);
            b.ins().store(MemFlagsData::trusted(), neg_val, addr, 28);

            // Float constants, fence, nop.
            let fc = b.ins().f32const(1.5);
            let dc = b.ins().f64const(2.5);
            b.ins().fence();
            b.ins().nop();
            b.ins().store(MemFlagsData::trusted(), fc, addr, 32);
            b.ins().store(MemFlagsData::trusted(), dc, addr, 40);

            // Unary ops on I8/I16/I32/I64 without egraph folding.
            let x8 = b.ins().ireduce(types::I8, x32);
            let y8 = b.ins().ireduce(types::I8, y32);
            let x16 = b.ins().ireduce(types::I16, x32);
            let y16 = b.ins().ireduce(types::I16, y32);
            for (i, v) in [x8, x16, x32].into_iter().enumerate() {
                let off = 48 + (i as i32) * 16;
                let neg = b.ins().ineg(v);
                let not = b.ins().bnot(v);
                b.ins().store(MemFlagsData::trusted(), neg, addr, off);
                b.ins().store(MemFlagsData::trusted(), not, addr, off + 4);
            }
            let neg64 = b.ins().ineg(x64);
            let not64 = b.ins().bnot(x64);
            b.ins().store(MemFlagsData::trusted(), neg64, addr, 96);
            b.ins().store(MemFlagsData::trusted(), not64, addr, 104);

            // bswap on I8 hits fallback else branch.
            let bs8 = b.ins().bswap(x8);
            b.ins().store(MemFlagsData::trusted(), bs8, addr, 112);

            // bmask & sextend combinations.
            let bm8 = b.ins().bmask(types::I8, x8);
            let bm16 = b.ins().bmask(types::I16, x8);
            let s8_16 = b.ins().sextend(types::I16, x8);
            let s8_32 = b.ins().sextend(types::I32, x8);
            let s16_32 = b.ins().sextend(types::I32, x16);
            let s8_64 = b.ins().sextend(types::I64, x8);
            let s16_64 = b.ins().sextend(types::I64, x16);
            let s32_64 = b.ins().sextend(types::I64, x32);
            b.ins().store(MemFlagsData::trusted(), bm8, addr, 116);
            b.ins().store(MemFlagsData::trusted(), bm16, addr, 118);
            b.ins().store(MemFlagsData::trusted(), s8_16, addr, 120);
            b.ins().store(MemFlagsData::trusted(), s8_32, addr, 124);
            b.ins().store(MemFlagsData::trusted(), s16_32, addr, 128);
            b.ins().store(MemFlagsData::trusted(), s8_64, addr, 136);
            b.ins().store(MemFlagsData::trusted(), s16_64, addr, 144);
            b.ins().store(MemFlagsData::trusted(), s32_64, addr, 152);

            // Float conversions (all signed/unsigned combinations).
            let fs1 = b.ins().fcvt_from_sint(types::F32, x64);
            let fs2 = b.ins().fcvt_from_sint(types::F64, x32);
            let fu1 = b.ins().fcvt_from_uint(types::F32, x64);
            let fu2 = b.ins().fcvt_from_uint(types::F64, x32);
            let ts1 = b.ins().fcvt_to_sint_sat(types::I64, f32v);
            let ts2 = b.ins().fcvt_to_sint_sat(types::I64, f64v);
            let ts3 = b.ins().fcvt_to_sint_sat(types::I32, f32v);
            let ts4 = b.ins().fcvt_to_sint_sat(types::I32, f64v);
            let tu1 = b.ins().fcvt_to_uint_sat(types::I64, f32v);
            let tu2 = b.ins().fcvt_to_uint_sat(types::I64, f64v);
            let tu3 = b.ins().fcvt_to_uint_sat(types::I32, f32v);
            let tu4 = b.ins().fcvt_to_uint_sat(types::I32, f64v);
            b.ins().store(MemFlagsData::trusted(), fs1, addr, 160);
            b.ins().store(MemFlagsData::trusted(), fs2, addr, 168);
            b.ins().store(MemFlagsData::trusted(), fu1, addr, 176);
            b.ins().store(MemFlagsData::trusted(), fu2, addr, 184);
            b.ins().store(MemFlagsData::trusted(), ts1, addr, 192);
            b.ins().store(MemFlagsData::trusted(), ts2, addr, 200);
            b.ins().store(MemFlagsData::trusted(), ts3, addr, 208);
            b.ins().store(MemFlagsData::trusted(), ts4, addr, 212);
            b.ins().store(MemFlagsData::trusted(), tu1, addr, 216);
            b.ins().store(MemFlagsData::trusted(), tu2, addr, 224);
            b.ins().store(MemFlagsData::trusted(), tu3, addr, 232);
            b.ins().store(MemFlagsData::trusted(), tu4, addr, 236);

            // Binary integer ops: smulhi/umulhi (I8/I16/I32/I64), udiv/srem/urem, band/bor/bxor,
            // rotl/rotr, shifts with I64 amount, minmax (I32/I64), float binary ops.
            let sm8 = b.ins().smulhi(x8, y8);
            let um8 = b.ins().umulhi(x8, y8);
            let sm16 = b.ins().smulhi(x16, y16);
            let um16 = b.ins().umulhi(x16, y16);
            let sm32 = b.ins().smulhi(x32, y32);
            let um32 = b.ins().umulhi(x32, y32);
            let sm64 = b.ins().smulhi(x64, y64);
            let um64 = b.ins().umulhi(x64, y64);
            b.ins().store(MemFlagsData::trusted(), sm8, addr, 240);
            b.ins().store(MemFlagsData::trusted(), um8, addr, 241);
            b.ins().store(MemFlagsData::trusted(), sm16, addr, 242);
            b.ins().store(MemFlagsData::trusted(), um16, addr, 244);
            b.ins().store(MemFlagsData::trusted(), sm32, addr, 248);
            b.ins().store(MemFlagsData::trusted(), um32, addr, 252);
            b.ins().store(MemFlagsData::trusted(), sm64, addr, 256);
            b.ins().store(MemFlagsData::trusted(), um64, addr, 264);

            let ud32 = b.ins().udiv(x32, y32);
            let ud64 = b.ins().udiv(x64, y64);
            let sr64 = b.ins().srem(x64, y64);
            let ur32 = b.ins().urem(x32, y32);
            let ur64 = b.ins().urem(x64, y64);
            let c_mask = b.ins().iconst(types::I32, 0xFF);
            let band_const_first = b.ins().band(c_mask, x32);
            let band64 = b.ins().band(x64, y64);
            let bxor64 = b.ins().bxor(x64, y64);
            let rl32 = b.ins().rotl(x32, y64);
            let rr32 = b.ins().rotr(x32, y32);
            let rl64 = b.ins().rotl(x64, y32);
            let rr64 = b.ins().rotr(x64, y64);
            let smin64 = b.ins().smin(x64, y64);
            let umin32 = b.ins().umin(x32, y32);
            let umax32 = b.ins().umax(x32, y32);
            let fsub64 = b.ins().fsub(f64v, dc);
            let fmul32 = b.ins().fmul(f32v, fc);
            let fdiv32 = b.ins().fdiv(f32v, fc);
            b.ins().store(MemFlagsData::trusted(), ud32, addr, 272);
            b.ins().store(MemFlagsData::trusted(), ud64, addr, 280);
            b.ins().store(MemFlagsData::trusted(), sr64, addr, 288);
            b.ins().store(MemFlagsData::trusted(), ur32, addr, 296);
            b.ins().store(MemFlagsData::trusted(), ur64, addr, 304);
            b.ins()
                .store(MemFlagsData::trusted(), band_const_first, addr, 312);
            b.ins().store(MemFlagsData::trusted(), band64, addr, 320);
            b.ins().store(MemFlagsData::trusted(), bxor64, addr, 328);
            b.ins().store(MemFlagsData::trusted(), rl32, addr, 336);
            b.ins().store(MemFlagsData::trusted(), rr32, addr, 340);
            b.ins().store(MemFlagsData::trusted(), rl64, addr, 344);
            b.ins().store(MemFlagsData::trusted(), rr64, addr, 352);
            b.ins().store(MemFlagsData::trusted(), smin64, addr, 360);
            b.ins().store(MemFlagsData::trusted(), umin32, addr, 368);
            b.ins().store(MemFlagsData::trusted(), umax32, addr, 372);
            b.ins().store(MemFlagsData::trusted(), fsub64, addr, 376);
            b.ins().store(MemFlagsData::trusted(), fmul32, addr, 384);
            b.ins().store(MemFlagsData::trusted(), fdiv32, addr, 388);

            // All IntCC for I32 and I64.
            for (i, cc) in [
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
            .into_iter()
            .enumerate()
            {
                let c32 = b.ins().icmp(cc, x32, y32);
                let c64 = b.ins().icmp(cc, x64, y64);
                let off = 400 + (i as i32) * 2;
                b.ins().store(MemFlagsData::trusted(), c32, addr, off);
                b.ins().store(MemFlagsData::trusted(), c64, addr, off + 1);
            }

            // Bitcasts (I32 <-> F32, I64 <-> F64).
            let i2f = b.ins().bitcast(types::F32, MemFlagsData::new(), x32);
            let f2i = b.ins().bitcast(types::I32, MemFlagsData::new(), f32v);
            b.ins().store(MemFlagsData::trusted(), i2f, addr, 424);
            b.ins().store(MemFlagsData::trusted(), f2i, addr, 428);

            // All Load & Store opcodes with both aligned (0) and unaligned (1) offsets,
            // plus LoadNoOffset (atomic_load) & StoreNoOffset (atomic_store).
            let al = b
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), addr);
            b.ins().atomic_store(MemFlagsData::trusted(), al, addr);
            for off in [0i32, 1i32] {
                let lf32 = b.ins().load(types::F32, MemFlagsData::trusted(), addr, off);
                let lf64 = b.ins().load(types::F64, MemFlagsData::trusted(), addr, off);
                let ul8_32 = b
                    .ins()
                    .uload8(types::I32, MemFlagsData::trusted(), addr, off);
                let ul8_64 = b
                    .ins()
                    .uload8(types::I64, MemFlagsData::trusted(), addr, off);
                let sl8_64 = b
                    .ins()
                    .sload8(types::I64, MemFlagsData::trusted(), addr, off);
                let ul16_32 = b
                    .ins()
                    .uload16(types::I32, MemFlagsData::trusted(), addr, off);
                let ul16_64 = b
                    .ins()
                    .uload16(types::I64, MemFlagsData::trusted(), addr, off);
                let sl16_32 = b
                    .ins()
                    .sload16(types::I32, MemFlagsData::trusted(), addr, off);
                let sl16_64 = b
                    .ins()
                    .sload16(types::I64, MemFlagsData::trusted(), addr, off);
                let ul32_64 = b.ins().uload32(MemFlagsData::trusted(), addr, off);
                let sl32_64 = b.ins().sload32(MemFlagsData::trusted(), addr, off);
                b.ins()
                    .store(MemFlagsData::trusted(), lf32, addr, 432 + off);
                b.ins()
                    .store(MemFlagsData::trusted(), lf64, addr, 440 + off);
                b.ins()
                    .istore8(MemFlagsData::trusted(), ul8_32, addr, 456 + off);
                b.ins()
                    .istore8(MemFlagsData::trusted(), ul8_64, addr, 460 + off);
                b.ins()
                    .istore16(MemFlagsData::trusted(), ul16_32, addr, 464 + off);
                b.ins()
                    .istore16(MemFlagsData::trusted(), ul16_64, addr, 468 + off);
                b.ins()
                    .istore32(MemFlagsData::trusted(), sl16_32, addr, 472 + off);
                b.ins()
                    .istore32(MemFlagsData::trusted(), ul32_64, addr, 480 + off);
                b.ins()
                    .store(MemFlagsData::trusted(), sl8_64, addr, 488 + off);
                b.ins()
                    .store(MemFlagsData::trusted(), sl16_64, addr, 496 + off);
                b.ins()
                    .store(MemFlagsData::trusted(), sl32_64, addr, 504 + off);
            }

            // CondTrap: Trapz and Trapnz.
            b.ins().trapz(x32, TrapCode::unwrap_user(1));
            b.ins().trapnz(y32, TrapCode::unwrap_user(2));
            b.ins().return_(&[x64]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        ctx.compute_cfg();
        ctx.compute_domtree();
        let wasm = lower_function_to_wasm(&ctx.func, &ctx.domtree, &helpers, &empty_slots, opts)?;
        validate(&wasm)?;
    }

    // 2. Direct lowering of ALL SIMD128 unary, binary, icmp, fcmp, splat, vany_true, vall_true,
    //    vhigh_bits, bitselect, extractlane, insertlane, shuffle, vector bitcast, band/bor/bxor,
    //    and V128 local recycling (non-overlapping V128 lifetimes).
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // x32
        sig.params.push(AbiParam::new(types::I64)); // x64
        sig.params.push(AbiParam::new(types::F32)); // f32v
        sig.params.push(AbiParam::new(types::F64)); // f64v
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
            let x8 = b.ins().ireduce(types::I8, x32);
            let x16 = b.ins().ireduce(types::I16, x32);

            let mut off = 0i32;
            let mut emit_store_vec = |b: &mut FunctionBuilder<'_>, v: Value| {
                b.ins().store(MemFlagsData::trusted(), v, addr, off);
                off += 16;
            };

            // Vconst + splat + extractlane + insertlane across all 6 vector types.
            let vc_handle = b
                .func
                .dfg
                .constants
                .insert(ConstantData::from([1u8; 16].as_slice()));
            let vc = b.ins().vconst(types::I8X16, vc_handle);
            let sp8 = b.ins().splat(types::I8X16, x8);
            let sp16 = b.ins().splat(types::I16X8, x16);
            let sp32 = b.ins().splat(types::I32X4, x32);
            let sp64 = b.ins().splat(types::I64X2, x64);
            let spf32 = b.ins().splat(types::F32X4, f32v);
            let spf64 = b.ins().splat(types::F64X2, f64v);
            let ins8 = b.ins().insertlane(sp8, x8, 0);
            let ins16 = b.ins().insertlane(sp16, x16, 0);
            let ins32 = b.ins().insertlane(sp32, x32, 0);
            let ins64 = b.ins().insertlane(sp64, x64, 0);
            let insf32 = b.ins().insertlane(spf32, f32v, 0);
            let insf64 = b.ins().insertlane(spf64, f64v, 0);
            let ex8 = b.ins().extractlane(ins8, 1);
            let ex16 = b.ins().extractlane(ins16, 1);
            let ex32 = b.ins().extractlane(ins32, 1);
            let ex64 = b.ins().extractlane(ins64, 1);
            let exf32 = b.ins().extractlane(insf32, 1);
            let exf64 = b.ins().extractlane(insf64, 1);
            let any_t = b.ins().vany_true(vc);
            let all8 = b.ins().vall_true(ins8);
            let all16 = b.ins().vall_true(ins16);
            let all32 = b.ins().vall_true(ins32);
            let all64 = b.ins().vall_true(ins64);
            let hb8 = b.ins().vhigh_bits(types::I32, ins8);
            let hb16 = b.ins().vhigh_bits(types::I32, ins16);
            let hb32 = b.ins().vhigh_bits(types::I32, ins32);
            let hb64 = b.ins().vhigh_bits(types::I32, ins64);
            let bs = b.ins().bitselect(vc, sp8, ins8);
            let shuf_imm = b
                .func
                .dfg
                .immediates
                .push(ConstantData::from([0u8; 16].as_slice()));
            let shuf = b.ins().shuffle(vc, ins8, shuf_imm);
            let vbc = b.ins().bitcast(types::F32X4, MemFlagsData::new(), ins32);
            let vand = b.ins().band(vc, ins8);
            let vor = b.ins().bor(vc, ins8);
            let vxor = b.ins().bxor(vc, ins8);
            emit_store_vec(&mut b, bs);
            emit_store_vec(&mut b, shuf);
            emit_store_vec(&mut b, vbc);
            emit_store_vec(&mut b, vand);
            emit_store_vec(&mut b, vor);
            emit_store_vec(&mut b, vxor);

            // All integer SIMD unary, binary, shift (including I64 shift amt), and icmp.
            for vty in [types::I8X16, types::I16X8, types::I32X4, types::I64X2] {
                let va = b.ins().load(vty, MemFlagsData::trusted(), addr, 0);
                let vb = b.ins().load(vty, MemFlagsData::trusted(), addr, 16);
                let v_neg = b.ins().ineg(va);
                let v_add = b.ins().iadd(va, vb);
                let v_sub = b.ins().isub(va, vb);
                let v_shl = b.ins().ishl(va, x64);
                emit_store_vec(&mut b, v_neg);
                emit_store_vec(&mut b, v_add);
                emit_store_vec(&mut b, v_sub);
                emit_store_vec(&mut b, v_shl);
                if vty != types::I64X2 {
                    let smin = b.ins().smin(va, vb);
                    let smax = b.ins().smax(va, vb);
                    let umin = b.ins().umin(va, vb);
                    let umax = b.ins().umax(va, vb);
                    emit_store_vec(&mut b, smin);
                    emit_store_vec(&mut b, smax);
                    emit_store_vec(&mut b, umin);
                    emit_store_vec(&mut b, umax);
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
                    emit_store_vec(&mut b, cmp);
                }
            }

            // Float vector fcmp across all 6 conditions for F32X4 and F64X2.
            for vty in [types::F32X4, types::F64X2] {
                let va = b.ins().load(vty, MemFlagsData::trusted(), addr, 0);
                let vb = b.ins().load(vty, MemFlagsData::trusted(), addr, 16);
                for cc in [
                    FloatCC::Equal,
                    FloatCC::NotEqual,
                    FloatCC::LessThan,
                    FloatCC::GreaterThan,
                    FloatCC::LessThanOrEqual,
                    FloatCC::GreaterThanOrEqual,
                ] {
                    let cmp = b.ins().fcmp(cc, va, vb);
                    emit_store_vec(&mut b, cmp);
                }
            }

            // Store scalar results so none are dead.
            b.ins().store(MemFlagsData::trusted(), ex8, addr, off);
            b.ins().store(MemFlagsData::trusted(), ex16, addr, off + 2);
            b.ins().store(MemFlagsData::trusted(), ex32, addr, off + 4);
            b.ins().store(MemFlagsData::trusted(), ex64, addr, off + 8);
            b.ins()
                .store(MemFlagsData::trusted(), exf32, addr, off + 16);
            b.ins()
                .store(MemFlagsData::trusted(), exf64, addr, off + 24);
            b.ins()
                .store(MemFlagsData::trusted(), any_t, addr, off + 32);
            b.ins().store(MemFlagsData::trusted(), all8, addr, off + 33);
            b.ins()
                .store(MemFlagsData::trusted(), all16, addr, off + 34);
            b.ins()
                .store(MemFlagsData::trusted(), all32, addr, off + 35);
            b.ins()
                .store(MemFlagsData::trusted(), all64, addr, off + 36);
            b.ins().store(MemFlagsData::trusted(), hb8, addr, off + 40);
            b.ins().store(MemFlagsData::trusted(), hb16, addr, off + 44);
            b.ins().store(MemFlagsData::trusted(), hb32, addr, off + 48);
            b.ins().store(MemFlagsData::trusted(), hb64, addr, off + 52);
            b.ins().return_(&[hb64]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        ctx.compute_cfg();
        ctx.compute_domtree();
        let wasm = lower_function_to_wasm(&ctx.func, &ctx.domtree, &helpers, &empty_slots, opts)?;
        validate(&wasm)?;
    }

    // 3. Execute split 64-bit constant stores + I8/I16/I32/I64 mulhi in Wasmtime to verify values!
    {
        let (engine, mut store, memory, table) = make_test_env(2, 8)?;
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // delta
        sig.params.push(AbiParam::new(types::I64)); // a
        sig.params.push(AbiParam::new(types::I64)); // b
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
            let delta = param(&b, entry, 1)?;
            let a = param(&b, entry, 2)?;
            let bb = param(&b, entry, 3)?;
            let big = b.ins().iconst(types::I64, 0x1122_3344_5566_7788u64 as i64);
            b.ins().store(MemFlagsData::trusted(), big, addr, 0);
            let fixed = b.ins().iconst(types::I32, 0x200);
            b.ins().store(MemFlagsData::trusted(), big, fixed, 0);
            let dyn_addr = b.ins().iadd(addr, delta);
            b.ins().store(MemFlagsData::trusted(), big, dyn_addr, 0);
            let a8 = b.ins().ireduce(types::I8, a);
            let b8 = b.ins().ireduce(types::I8, bb);
            let hi8 = b.ins().smulhi(a8, b8);
            let hi8_64 = b.ins().uextend(types::I64, hi8);
            let a16 = b.ins().ireduce(types::I16, a);
            let b16 = b.ins().ireduce(types::I16, bb);
            let hi16 = b.ins().umulhi(a16, b16);
            let hi16_64 = b.ins().uextend(types::I64, hi16);
            let a32 = b.ins().ireduce(types::I32, a);
            let b32 = b.ins().ireduce(types::I32, bb);
            let hi32 = b.ins().umulhi(a32, b32);
            let hi32_64 = b.ins().uextend(types::I64, hi32);
            let hi64 = b.ins().umulhi(a, bb);
            let s1 = b.ins().iadd(hi8_64, hi16_64);
            let s2 = b.ins().iadd(s1, hi32_64);
            let s3 = b.ins().iadd(s2, hi64);
            b.ins().return_(&[s3]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        ctx.compute_cfg();
        ctx.compute_domtree();
        let wasm = lower_function_to_wasm(&ctx.func, &ctx.domtree, &helpers, &empty_slots, opts)?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<(i32, i32, i64, i64), i64>(&store))?;
        let res = map_err(typed.call(&mut store, (0x100, 16, 0x0001_0000_0000, 0x0001_0000_0000)))?;
        assert_eq!(res, 1);
        for check_addr in [0x100usize, 0x110, 0x200] {
            let mut buf = [0u8; 8];
            map_err(memory.read(&store, check_addr, &mut buf))?;
            assert_eq!(u64::from_le_bytes(buf), 0x1122_3344_5566_7788);
        }
    }

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "covers structured control flow, parallel-copy cycles, br_table args, bundles, emit, and clif_opt"
)]
fn lower_control_flow_bundles_emit_and_clif_opt_paths() -> Result<()> {
    use super::cfg::StructuredCfg;
    use super::compile_clif_bundle_to_wasm;
    use super::emit::{WasmSig, WasmTypeTable, encode_single_function_module};
    use super::lower::{BUNDLED_FUNC_NAMESPACE, lower_function_to_wasm};
    use cranelift::codegen::ir::{ExternalName, JumpTableData, TrapCode, UserExternalName};

    let (engine, mut store, memory, table) = make_test_env(4, 32)?;
    let target = Wasm32Target::for_tier(true)?;
    assert!(format!("{target:?}").contains("Wasm32Target"));
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
    let empty_slots = AHashMap::default();
    let opts = WasmEmitOptions {
        enable_exc_tag: false,
        enable_indirect_tail_calls: false,
    };

    // 1. Parallel-copy cycle in emit_edge_moves: loop swapping (a, b) -> (b, a) n times,
    //    plus an inner merge block inside the loop body (covers inner_merges in control_flow.rs & cfg.rs).
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // n
        sig.params.push(AbiParam::new(types::I32)); // a
        sig.params.push(AbiParam::new(types::I32)); // b
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            let hdr = b.create_block();
            let body = b.create_block();
            let then_blk = b.create_block();
            let else_blk = b.create_block();
            let inner_merge = b.create_block();
            let exit = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.append_block_param(hdr, types::I32);
            b.append_block_param(hdr, types::I32);
            b.append_block_param(hdr, types::I32);
            b.append_block_param(inner_merge, types::I32);

            b.switch_to_block(entry);
            let (n, a0, b0) = (
                param(&b, entry, 0)?,
                param(&b, entry, 1)?,
                param(&b, entry, 2)?,
            );
            b.ins().jump(
                hdr,
                &[BlockArg::Value(n), BlockArg::Value(a0), BlockArg::Value(b0)],
            );

            b.switch_to_block(hdr);
            let (k, a, bv) = (param(&b, hdr, 0)?, param(&b, hdr, 1)?, param(&b, hdr, 2)?);
            let done = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, k, 0);
            b.ins().brif(done, exit, &[], body, &[]);

            b.switch_to_block(body);
            let is_odd = b.ins().band_imm_s(k, 1);
            b.ins().brif(is_odd, then_blk, &[], else_blk, &[]);

            b.switch_to_block(then_blk);
            let a_plus = b.ins().iadd_imm_s(a, 1);
            b.ins().jump(inner_merge, &[BlockArg::Value(a_plus)]);

            b.switch_to_block(else_blk);
            let a_plus2 = b.ins().iadd_imm_s(a, 2);
            b.ins().jump(inner_merge, &[BlockArg::Value(a_plus2)]);

            b.switch_to_block(inner_merge);
            let a_merged = param(&b, inner_merge, 0)?;
            let k_next = b.ins().iadd_imm_s(k, -1);
            // Swap (a_merged, bv) -> (bv, a_merged) to force a cycle in emit_edge_moves!
            b.ins().jump(
                hdr,
                &[
                    BlockArg::Value(k_next),
                    BlockArg::Value(bv),
                    BlockArg::Value(a_merged),
                ],
            );

            b.switch_to_block(exit);
            let diff = b.ins().isub(a, bv);
            b.ins().return_(&[diff]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        ctx.compute_cfg();
        ctx.compute_domtree();
        let wasm = lower_function_to_wasm(&ctx.func, &ctx.domtree, &helpers, &empty_slots, opts)?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<(i32, i32, i32), i32>(&store))?;
        // k=2: (10, 20) -> k=2 even: a_merged=12 -> swap -> (20, 12) -> k=1 odd: a_merged=21 -> swap -> (12, 21) -> 12-21 = -9
        assert_eq!(map_err(typed.call(&mut store, (2, 10, 20)))?, -9);
    }

    // 2. ReturnCallIndirect terminator (both enable_indirect_tail_calls=true and false).
    for allow_tail in [true, false] {
        let mut callee_sig = Signature::new(CallConv::SystemV);
        callee_sig.params.push(AbiParam::new(types::I32));
        callee_sig.returns.push(AbiParam::new(types::I32));
        let mut callee_ctx = codegen::Context::new();
        callee_ctx.func.signature = callee_sig.clone();
        callee_ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut callee_ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let x = param(&b, entry, 0)?;
            let r = b.ins().iadd_imm_s(x, 7);
            b.ins().return_(&[r]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm_callee =
            compile_clif_to_wasm(&mut callee_ctx, &target, &helpers, &empty_slots, opts)?;
        let fn_callee = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_callee)?;
        map_err(table.set(&mut store, 5, Ref::Func(Some(fn_callee))))?;

        let mut caller_sig = Signature::new(CallConv::SystemV);
        caller_sig.params.push(AbiParam::new(types::I32));
        caller_sig.returns.push(AbiParam::new(types::I32));
        let mut caller_ctx = codegen::Context::new();
        caller_ctx.func.signature = caller_sig;
        caller_ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut caller_ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let x = param(&b, entry, 0)?;
            let sig_ref = b.import_signature(callee_sig);
            let slot = b.ins().iconst(types::I32, 5);
            b.ins().return_call_indirect(sig_ref, slot, &[x]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm_caller = compile_clif_to_wasm(
            &mut caller_ctx,
            &target,
            &helpers,
            &empty_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
                enable_indirect_tail_calls: allow_tail,
            },
        )?;
        let fn_caller = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_caller)?;
        let typed = map_err(fn_caller.typed::<i32, i32>(&store))?;
        assert_eq!(map_err(typed.call(&mut store, 35))?, 42);
    }

    // 3. Brif with t_blk == e_blk (same args, different args inlined, different args non-inlined),
    //    Trap terminator, and BranchTable with block args & duplicate destinations.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // mode
        sig.params.push(AbiParam::new(types::I32)); // cond
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            let same_args_blk = b.create_block();
            let diff_inline_blk = b.create_block();
            let loop_hdr = b.create_block();
            let target_a = b.create_block();
            let target_b = b.create_block();
            let trap_blk = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.append_block_param(same_args_blk, types::I32);
            b.append_block_param(diff_inline_blk, types::I32);
            b.append_block_param(loop_hdr, types::I32);
            b.append_block_param(target_a, types::I32);
            b.append_block_param(target_b, types::I32);

            b.switch_to_block(entry);
            let (mode, cond) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
            let c10 = b.ins().iconst(types::I32, 10);
            let c20 = b.ins().iconst(types::I32, 20);
            let c30 = b.ins().iconst(types::I32, 30);
            let bc_a10 = b.func.dfg.block_call(target_a, &[BlockArg::Value(c10)]);
            let bc_a20 = b.func.dfg.block_call(target_a, &[BlockArg::Value(c20)]);
            let bc_b30 = b.func.dfg.block_call(target_b, &[BlockArg::Value(c30)]);
            // Duplicate (target_a, c10) exercises unique_dests deduplication in BranchTable lowering.
            let jt_data = JumpTableData::new(bc_b30, &[bc_a10, bc_a10, bc_a20]);
            let jt = b.create_jump_table(jt_data);
            b.ins().br_table(mode, jt);

            b.switch_to_block(target_a);
            let va = param(&b, target_a, 0)?;
            // t_blk == e_blk with t_args == e_args
            b.ins().brif(
                cond,
                same_args_blk,
                &[BlockArg::Value(va)],
                same_args_blk,
                &[BlockArg::Value(va)],
            );

            b.switch_to_block(same_args_blk);
            let vs = param(&b, same_args_blk, 0)?;
            let vs1 = b.ins().iadd_imm_s(vs, 1);
            let vs2 = b.ins().iadd_imm_s(vs, 2);
            // t_blk == e_blk with t_args != e_args (inlined child)
            b.ins().brif(
                cond,
                diff_inline_blk,
                &[BlockArg::Value(vs1)],
                diff_inline_blk,
                &[BlockArg::Value(vs2)],
            );

            b.switch_to_block(diff_inline_blk);
            let vd = param(&b, diff_inline_blk, 0)?;
            b.ins().return_(&[vd]);

            b.switch_to_block(target_b);
            let vb = param(&b, target_b, 0)?;
            let neg = b.ins().icmp_imm_s(IntCC::SignedLessThan, cond, 0);
            b.ins()
                .brif(neg, trap_blk, &[], loop_hdr, &[BlockArg::Value(vb)]);

            b.switch_to_block(trap_blk);
            b.ins().trap(TrapCode::unwrap_user(3));

            b.switch_to_block(loop_hdr);
            let vl = param(&b, loop_hdr, 0)?;
            let done = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, vl, 0);
            let next_a = b.ins().iadd_imm_s(vl, -1);
            let next_b = b.ins().iadd_imm_s(vl, -2);
            let step_blk = b.create_block();
            let ret_blk = b.create_block();
            b.ins().brif(done, ret_blk, &[], step_blk, &[]);

            b.switch_to_block(step_blk);
            // t_blk == e_blk targeting loop_hdr (not inlined!) with distinct args.
            b.ins().brif(
                cond,
                loop_hdr,
                &[BlockArg::Value(next_a)],
                loop_hdr,
                &[BlockArg::Value(next_b)],
            );

            b.switch_to_block(ret_blk);
            b.ins().return_(&[vl]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        ctx.compute_cfg();
        ctx.compute_domtree();
        let wasm = lower_function_to_wasm(&ctx.func, &ctx.domtree, &helpers, &empty_slots, opts)?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<(i32, i32), i32>(&store))?;
        assert_eq!(map_err(typed.call(&mut store, (0, 1)))?, 11);
        assert_eq!(map_err(typed.call(&mut store, (2, 0)))?, 22);
        assert_eq!(map_err(typed.call(&mut store, (9, 0)))?, 0);
    }

    // 4. Multi-function bundle with intra-module tail call (`ReturnCall(func_idx)`).
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I32));
        let mut root = codegen::Context::new();
        root.func.signature = sig.clone();
        root.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut root.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let x = param(&b, entry, 0)?;
            let sig_ref = b.import_signature(sig.clone());
            let ext_ref = b.func.declare_imported_user_function(UserExternalName {
                namespace: BUNDLED_FUNC_NAMESPACE,
                index: 1,
            });
            let callee = b.func.dfg.ext_funcs.push(codegen::ir::ExtFuncData {
                name: ExternalName::user(ext_ref),
                signature: sig_ref,
                colocated: true,
                patchable: false,
            });
            let call = b.ins().call(callee, &[x]);
            let r = first_result(&b, call)?;
            b.ins().return_(&[r]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let mut sub = codegen::Context::new();
        sub.func.signature = sig;
        sub.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut sub.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let x = param(&b, entry, 0)?;
            let r = b.ins().iadd_imm_s(x, 100);
            b.ins().return_(&[r]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let mut bundle = vec![(root, opts), (sub, opts)];
        let wasm = compile_clif_bundle_to_wasm(&mut bundle, &target, &helpers, &empty_slots)?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<i32, i32>(&store))?;
        assert_eq!(map_err(typed.call(&mut store, 23))?, 123);
    }

    // 5. emit.rs: encode_single_function_module + helper trampoline ReturnCallIndirect rewriting.
    {
        use wasm_encoder::{Instruction as WasmIns, ValType};
        let mut types = WasmTypeTable::default();
        let entry_ty = types.intern(WasmSig {
            params: vec![ValType::I32],
            results: vec![ValType::I32],
        });
        let insns = vec![
            WasmIns::LocalGet(0),
            WasmIns::I32Const(5),
            WasmIns::CallIndirect {
                type_index: entry_ty,
                table_index: 0,
            },
            WasmIns::Drop,
            WasmIns::LocalGet(0),
            WasmIns::I32Const(5),
            WasmIns::CallIndirect {
                type_index: entry_ty,
                table_index: 0,
            },
            WasmIns::Drop,
            WasmIns::LocalGet(0),
            WasmIns::I32Const(5),
            WasmIns::ReturnCallIndirect {
                type_index: entry_ty,
                table_index: 0,
            },
        ];
        let wasm = encode_single_function_module(types, entry_ty, &[], &insns, false);
        let mut validator = Validator::new_with_features(WasmFeatures::all());
        map_err(validator.validate_all(&wasm))?;
    }

    // 6. wasm_backend.rs: lower_single_threaded_atomics_for_wasm (AtomicStore + Fence)
    //    + clif_opt.rs paths (UnsignedLessThan/GreaterThan, Isub/Bor/Bxor, F32 diamond, br_table forwarding).
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // addr
        sig.params.push(AbiParam::new(types::I32)); // x
        sig.returns.push(AbiParam::new(types::F32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            let b_c1 = b.create_block();
            let b_c2 = b.create_block();
            let b_merge = b.create_block();
            let b_f1 = b.create_block();
            let b_f2 = b.create_block();
            let b_exit = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.append_block_param(b_merge, types::I32);
            b.append_block_param(b_exit, types::F32);

            b.switch_to_block(entry);
            let (addr, x) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
            b.ins().atomic_store(MemFlagsData::trusted(), x, addr);
            b.ins().fence();
            let is_zero = b.ins().icmp_imm_s(IntCC::Equal, x, 0);
            b.ins().brif(is_zero, b_c1, &[], b_c2, &[]);

            b.switch_to_block(b_c1);
            let c5 = b.ins().iconst(types::I32, 5);
            b.ins().jump(b_merge, &[BlockArg::Value(c5)]);

            b.switch_to_block(b_c2);
            let c9 = b.ins().iconst(types::I32, 9);
            b.ins().jump(b_merge, &[BlockArg::Value(c9)]);

            b.switch_to_block(b_merge);
            let mv = param(&b, b_merge, 0)?;
            // Exercises Isub, Bor, Bxor, UnsignedLessThan, UnsignedGreaterThan in clif_opt::eval_pure_inst.
            let c1 = b.ins().iconst(types::I32, 1);
            let d = b.ins().isub(mv, c1);
            let o = b.ins().bor(d, c1);
            let xr = b.ins().bxor(o, c1);
            let ult = b.ins().icmp_imm_u(IntCC::UnsignedLessThan, xr, 10);
            let ugt = b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, xr, 2);
            let both = b.ins().band(ult, ugt);
            // F32 diamond (non-I32/I64) exercises clif_opt::collapse_boolean_diamonds type bailout.
            b.ins().brif(both, b_f1, &[], b_f2, &[]);

            b.switch_to_block(b_f1);
            let f1 = b.ins().f32const(1.0);
            b.ins().jump(b_exit, &[BlockArg::Value(f1)]);

            b.switch_to_block(b_f2);
            let f2 = b.ins().f32const(2.0);
            b.ins().jump(b_exit, &[BlockArg::Value(f2)]);

            b.switch_to_block(b_exit);
            let rv = param(&b, b_exit, 0)?;
            b.ins().return_(&[rv]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<(i32, i32), f32>(&store))?;
        assert!((map_err(typed.call(&mut store, (0x300, 0)))? - 1.0).abs() < f32::EPSILON);
        assert!((map_err(typed.call(&mut store, (0x300, 1)))? - 1.0).abs() < f32::EPSILON);
    }

    // 7. Empty function edge case (cfg::analyze, lower, clif_opt::prune_redundant_branches)
    //    and error paths in resolve_helper_slot (non-user name, unknown helper index, missing slot).
    {
        let mut empty_ctx = codegen::Context::new();
        empty_ctx.compute_cfg();
        empty_ctx.compute_domtree();
        let cfg = StructuredCfg::analyze(&empty_ctx.func, &empty_ctx.domtree);
        assert_eq!(cfg.rpo, [] as [Block; 0]);
        let wasm = lower_function_to_wasm(
            &empty_ctx.func,
            &empty_ctx.domtree,
            &helpers,
            &empty_slots,
            opts,
        )?;
        assert_ne!(wasm, [] as [u8; 0]);

        // Missing helper slot -> InternalError
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I64));
        let mut bad_ctx = codegen::Context::new();
        bad_ctx.func.signature = sig;
        bad_ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut bad_ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let p = param(&b, entry, 0)?;
            let helper_ref = helpers.import_into(b.func).invoke_slow;
            let z = b.ins().iconst(types::I32, 0);
            let call = b.ins().call(helper_ref, &[p, z, z]);
            let r = first_result(&b, call)?;
            b.ins().return_(&[r]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        bad_ctx.compute_cfg();
        bad_ctx.compute_domtree();
        assert!(
            lower_function_to_wasm(
                &bad_ctx.func,
                &bad_ctx.domtree,
                &helpers,
                &empty_slots,
                opts,
            )
            .is_err()
        );

        // Unknown helper user index -> InternalError
        let mut unk_ctx = codegen::Context::new();
        unk_ctx.func.signature = Signature::new(CallConv::SystemV);
        unk_ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut unk_ctx.func, &mut fbc);
            let entry = b.create_block();
            b.switch_to_block(entry);
            let sig_ref = b.import_signature(Signature::new(CallConv::SystemV));
            let ext_ref = b.func.declare_imported_user_function(UserExternalName {
                namespace: 0,
                index: 9999,
            });
            let callee = b.func.dfg.ext_funcs.push(codegen::ir::ExtFuncData {
                name: ExternalName::user(ext_ref),
                signature: sig_ref,
                colocated: false,
                patchable: false,
            });
            b.ins().call(callee, &[]);
            b.ins().return_(&[]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        unk_ctx.compute_cfg();
        unk_ctx.compute_domtree();
        assert!(
            lower_function_to_wasm(
                &unk_ctx.func,
                &unk_ctx.domtree,
                &helpers,
                &empty_slots,
                opts,
            )
            .is_err()
        );

        // Non-user external call -> InternalError
        let mut lib_ctx = codegen::Context::new();
        lib_ctx.func.signature = Signature::new(CallConv::SystemV);
        lib_ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut lib_ctx.func, &mut fbc);
            let entry = b.create_block();
            b.switch_to_block(entry);
            let sig_ref = b.import_signature(Signature::new(CallConv::SystemV));
            let callee = b.func.dfg.ext_funcs.push(codegen::ir::ExtFuncData {
                name: ExternalName::LibCall(codegen::ir::LibCall::Probestack),
                signature: sig_ref,
                colocated: false,
                patchable: false,
            });
            b.ins().call(callee, &[]);
            b.ins().return_(&[]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        lib_ctx.compute_cfg();
        lib_ctx.compute_domtree();
        assert!(
            lower_function_to_wasm(
                &lib_ctx.func,
                &lib_ctx.domtree,
                &helpers,
                &empty_slots,
                opts,
            )
            .is_err()
        );
    }

    // 8. Comprehensive unsupported-opcode error paths in `lower/ops.rs`, plus Trap, phi-cycle swap,
    //    inner_merges, empty br_table, non-terminator block, br_table jump-forwarding in `clif_opt`,
    //    V128 local reuse, and >32-hop memory-epoch chain in `lower.rs`!
    #[expect(
        clippy::indexing_slicing,
        reason = "synthetic CLIF builders index their known 6-parameter entry block"
    )]
    {
        let helper_lower_err =
            |label: &str,
             ret_ty: codegen::ir::Type,
             build: &dyn Fn(&mut FunctionBuilder<'_>, Block)| {
                let mut ctx = codegen::Context::new();
                let mut sig = Signature::new(CallConv::SystemV);
                sig.params.push(AbiParam::new(types::I32));
                sig.params.push(AbiParam::new(types::I64));
                sig.params.push(AbiParam::new(types::F32));
                sig.params.push(AbiParam::new(types::I8X16));
                sig.params.push(AbiParam::new(types::F32X4));
                sig.params.push(AbiParam::new(types::I64X2));
                sig.returns.push(AbiParam::new(ret_ty));
                ctx.func.signature = sig;
                ctx.func.name = UserFuncName::default();
                {
                    let mut fbc = FunctionBuilderContext::new();
                    let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
                    let entry = b.create_block();
                    b.append_block_params_for_function_params(entry);
                    b.switch_to_block(entry);
                    build(&mut b, entry);
                    b.seal_all_blocks();
                    b.finalize(Wasm32Target::frontend_config());
                }
                ctx.compute_cfg();
                ctx.compute_domtree();
                let res =
                    lower_function_to_wasm(&ctx.func, &ctx.domtree, &helpers, &empty_slots, opts);
                assert!(
                    res.is_err(),
                    "expected unsupported CLIF op '{label}' to return Err"
                );
            };

        // sextend I8 -> I128 (materialized via ireduce -> I32 return so it stays live!)
        helper_lower_err("sextend_i128", types::I32, &|b, e| {
            let p0 = b.block_params(e)[0];
            let byte = b.ins().ireduce(types::I8, p0);
            let ext = b.ins().sextend(types::I128, byte);
            let back = b.ins().ireduce(types::I32, ext);
            b.ins().return_(&[back]);
        });
        // fcvt_from_sint I32X4 -> F32X4
        helper_lower_err("fcvt_from_sint_vec", types::F32X4, &|b, e| {
            let p3 = b.block_params(e)[3];
            let f = b.ins().fcvt_from_sint(types::F32X4, p3);
            b.ins().return_(&[f]);
        });
        // fcvt_from_uint I32X4 -> F32X4
        helper_lower_err("fcvt_from_uint_vec", types::F32X4, &|b, e| {
            let p3 = b.block_params(e)[3];
            let f = b.ins().fcvt_from_uint(types::F32X4, p3);
            b.ins().return_(&[f]);
        });
        // fcvt_to_sint F32X4 -> I32X4
        helper_lower_err("fcvt_to_sint_vec", types::I32X4, &|b, e| {
            let p4 = b.block_params(e)[4];
            let v = b.ins().fcvt_to_sint(types::I32X4, p4);
            b.ins().return_(&[v]);
        });
        // fcvt_to_uint F32X4 -> I32X4
        helper_lower_err("fcvt_to_uint_vec", types::I32X4, &|b, e| {
            let p4 = b.block_params(e)[4];
            let v = b.ins().fcvt_to_uint(types::I32X4, p4);
            b.ins().return_(&[v]);
        });
        // splat unsupported vector type I8X8 (via extractlane -> return)
        helper_lower_err("splat_i8x8", types::I32, &|b, e| {
            let p0 = b.block_params(e)[0];
            let byte = b.ins().ireduce(types::I8, p0);
            let v = b.ins().splat(types::I8X8, byte);
            let lane = b.ins().extractlane(v, 0);
            let ext = b.ins().uextend(types::I32, lane);
            b.ins().return_(&[ext]);
        });
        // vall_true unsupported type F32X4
        helper_lower_err("vall_true_f32x4", types::I32, &|b, e| {
            let p4 = b.block_params(e)[4];
            let v = b.ins().vall_true(p4);
            let ext = b.ins().uextend(types::I32, v);
            b.ins().return_(&[ext]);
        });
        // vhigh_bits unsupported type F32X4
        helper_lower_err("vhigh_bits_f32x4", types::I32, &|b, e| {
            let p4 = b.block_params(e)[4];
            let v = b.ins().vhigh_bits(types::I32, p4);
            b.ins().return_(&[v]);
        });
        // unsupported unary opcode: bitrev
        helper_lower_err("bitrev", types::I32, &|b, e| {
            let p0 = b.block_params(e)[0];
            let v = b.ins().bitrev(p0);
            b.ins().return_(&[v]);
        });
        // unsupported binary opcode: sadd_sat on scalar I32
        helper_lower_err("sadd_sat_i32", types::I32, &|b, e| {
            let p0 = b.block_params(e)[0];
            let v = b.ins().sadd_sat(p0, p0);
            b.ins().return_(&[v]);
        });
        // unsupported ternary opcode: fma on F32
        helper_lower_err("fma_f32", types::F32, &|b, e| {
            let p2 = b.block_params(e)[2];
            let v = b.ins().fma(p2, p2, p2);
            b.ins().return_(&[v]);
        });
        // unsupported bitcast I64 -> I16X4
        helper_lower_err("bitcast_i16x4", types::I32, &|b, e| {
            let p1 = b.block_params(e)[1];
            let v = b.ins().bitcast(types::I16X4, MemFlagsData::new(), p1);
            let lane = b.ins().extractlane(v, 0);
            let ext = b.ins().uextend(types::I32, lane);
            b.ins().return_(&[ext]);
        });
        // unsupported CLIF instruction: get_frame_pointer
        helper_lower_err("get_frame_pointer", types::I32, &|b, _| {
            let fp = b.ins().get_frame_pointer(types::I32);
            b.ins().return_(&[fp]);
        });
        // unsupported mulhi type: I8X16
        helper_lower_err("smulhi_i8x16", types::I8X16, &|b, e| {
            let p3 = b.block_params(e)[3];
            let m = b.ins().smulhi(p3, p3);
            b.ins().return_(&[m]);
        });
        // unsupported load type: I128
        helper_lower_err("load_i128", types::I32, &|b, e| {
            let p0 = b.block_params(e)[0];
            let big = b.ins().load(types::I128, MemFlagsData::trusted(), p0, 0);
            let r = b.ins().ireduce(types::I32, big);
            b.ins().return_(&[r]);
        });
        // unsupported store type: I128
        helper_lower_err("store_i128", types::I32, &|b, e| {
            let (p0, p1) = (b.block_params(e)[0], b.block_params(e)[1]);
            let big = b.ins().uextend(types::I128, p1);
            b.ins().store(MemFlagsData::trusted(), big, p0, 0);
            b.ins().return_(&[p0]);
        });
        // unsupported SIMD unary: Sqrt on I8X16
        helper_lower_err("simd_unary_sqrt_i8x16", types::I8X16, &|b, e| {
            let p3 = b.block_params(e)[3];
            let v = b.ins().sqrt(p3);
            b.ins().return_(&[v]);
        });
        // unsupported SIMD binary: Imul on I8X16
        helper_lower_err("simd_binary_imul_i8x16", types::I8X16, &|b, e| {
            let p3 = b.block_params(e)[3];
            let v = b.ins().imul(p3, p3);
            b.ins().return_(&[v]);
        });
        // unsupported SIMD icmp: UnsignedLessThan on I64X2
        helper_lower_err("simd_icmp_ult_i64x2", types::I64X2, &|b, e| {
            let p5 = b.block_params(e)[5];
            let v = b.ins().icmp(IntCC::UnsignedLessThan, p5, p5);
            b.ins().return_(&[v]);
        });
        // unsupported SIMD fcmp: Ordered on F32X4
        helper_lower_err("simd_fcmp_ord_f32x4", types::I32X4, &|b, e| {
            let p4 = b.block_params(e)[4];
            let v = b
                .ins()
                .fcmp(codegen::ir::condcodes::FloatCC::Ordered, p4, p4);
            b.ins().return_(&[v]);
        });

        // Phi-cycle swap (`(a, b) -> (b, a)` on loop backedge -> hits control_flow.rs L91-98!),
        // plus `Trap` (ops.rs L921), plus V128 local reuse (lower.rs L83), plus >32-hop chain (L520),
        // plus nested inner merges (control_flow.rs L632-643 & cfg.rs L341-343), plus >6 cold blocks (cfg.rs L229)!
        {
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
                let lp = b.create_block();
                let body = b.create_block();
                let after_lp = b.create_block();
                let trap_blk = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.append_block_param(lp, types::I32);
                b.append_block_param(lp, types::I32);
                b.append_block_param(lp, types::I32);
                b.set_cold_block(trap_blk);

                b.switch_to_block(entry);
                let (n, a0, b0) = (
                    param(&b, entry, 0)?,
                    param(&b, entry, 1)?,
                    param(&b, entry, 2)?,
                );
                // >32-hop chain of pure ops for lower.rs L520!
                let mut acc = a0;
                for _ in 0..36 {
                    acc = b.ins().iadd_imm_s(acc, 1);
                }
                // V128 splat used in two blocks (exercises V128 local pool in lower.rs L83!)
                let v0 = b.ins().splat(types::I32X4, acc);
                let lane0 = b.ins().extractlane(v0, 0);
                let is_neg = b.ins().icmp_imm_s(IntCC::SignedLessThan, n, 0);
                b.ins().brif(
                    is_neg,
                    trap_blk,
                    &[],
                    lp,
                    &[
                        BlockArg::Value(n),
                        BlockArg::Value(lane0),
                        BlockArg::Value(b0),
                    ],
                );

                b.switch_to_block(trap_blk);
                b.ins().trap(TrapCode::unwrap_user(1));

                b.switch_to_block(lp);
                let (rem, x, y) = (param(&b, lp, 0)?, param(&b, lp, 1)?, param(&b, lp, 2)?);
                let done = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, rem, 0);
                b.ins().brif(done, after_lp, &[], body, &[]);

                b.switch_to_block(body);
                let next_rem = b.ins().iadd_imm_s(rem, -1);
                // Swap (x, y) -> (y, x) to create a pure phi copy cycle!
                b.ins().jump(
                    lp,
                    &[
                        BlockArg::Value(next_rem),
                        BlockArg::Value(y),
                        BlockArg::Value(x),
                    ],
                );

                b.switch_to_block(after_lp);
                let v1 = b.ins().splat(types::I32X4, x);
                let l1 = b.ins().extractlane(v1, 1);
                let res = b.ins().iadd(l1, y);
                b.ins().return_(&[res]);
                b.seal_all_blocks();
                b.finalize(Wasm32Target::frontend_config());
            }
            let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
            let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
            let typed = map_err(f.typed::<(i32, i32, i32), i32>(&store))?;
            // 1 iteration swaps (a+36, b) -> (b, a+36), result = b + (a+36)
            assert_eq!(map_err(typed.call(&mut store, (1, 4, 10)))?, 50);
            // 2 iterations swaps back
            assert_eq!(map_err(typed.call(&mut store, (2, 4, 10)))?, 50);
        }

        // `br_table` forwarding through trivial jump blocks (hits clif_opt.rs L440-444!) +
        // side-effect diamond (hits clif_opt.rs L1268-1273 arm_ok=false!) +
        // multi-cold fanout (>MAX_EXTRA_COLD_PER_PARENT -> hits cfg.rs L229!) +
        // empty br_table (n==0 -> control_flow.rs L666-667!) + non-terminator block (L595-597!).
        {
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
                let fwd0 = b.create_block();
                let fwd1 = b.create_block();
                let dst0 = b.create_block();
                let dst1 = b.create_block();
                let side_t = b.create_block();
                let side_f = b.create_block();
                let side_m = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.append_block_param(side_m, types::I32);

                b.switch_to_block(entry);
                let (k, addr) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
                let bc1 = b.func.dfg.block_call(fwd1, &[]);
                let bc0 = b.func.dfg.block_call(fwd0, &[]);
                let jt = b.create_jump_table(JumpTableData::new(bc1, &[bc0]));
                b.ins().br_table(k, jt);

                b.switch_to_block(fwd0);
                b.ins().jump(dst0, &[]);

                b.switch_to_block(fwd1);
                b.ins().jump(dst1, &[]);

                b.switch_to_block(dst0);
                let cond = b.ins().icmp_imm_s(IntCC::Equal, k, 0);
                b.ins().brif(cond, side_t, &[], side_f, &[]);

                b.switch_to_block(side_t);
                // Side-effecting store inside arm -> clif_opt::collapse_boolean_diamonds arm_ok=false!
                let c1 = b.ins().iconst(types::I32, 1);
                b.ins().store(MemFlagsData::trusted(), c1, addr, 0);
                b.ins().jump(side_m, &[BlockArg::Value(c1)]);

                b.switch_to_block(side_f);
                let c2 = b.ins().iconst(types::I32, 2);
                b.ins().jump(side_m, &[BlockArg::Value(c2)]);

                b.switch_to_block(side_m);
                let mv = param(&b, side_m, 0)?;
                b.ins().return_(&[mv]);

                b.switch_to_block(dst1);
                let c9 = b.ins().iconst(types::I32, 9);
                b.ins().return_(&[c9]);

                b.seal_all_blocks();
                b.finalize(Wasm32Target::frontend_config());
            }
            let wasm = compile_clif_to_wasm(&mut ctx, &target, &helpers, &empty_slots, opts)?;
            let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
            let typed = map_err(f.typed::<(i32, i32), i32>(&store))?;
            assert_eq!(map_err(typed.call(&mut store, (0, 0x300)))?, 1);
            assert_eq!(map_err(typed.call(&mut store, (5, 0x300)))?, 9);
        }

        // Non-terminator last inst (control_flow.rs L595-597) and empty block (cfg.rs L43, clif_opt L611/961/1189)!
        {
            let mut sig = Signature::new(CallConv::SystemV);
            sig.params.push(AbiParam::new(types::I32));
            sig.returns.push(AbiParam::new(types::I32));
            let mut ctx = codegen::Context::new();
            ctx.func.signature = sig;
            ctx.func.name = UserFuncName::default();
            let entry = {
                let mut fbc = FunctionBuilderContext::new();
                let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
                let entry = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.switch_to_block(entry);
                let k = param(&b, entry, 0)?;
                let v = b.ins().iadd_imm_s(k, 1);
                b.ins().return_(&[v]);
                b.seal_all_blocks();
                b.finalize(Wasm32Target::frontend_config());
                entry
            };
            // Remove the `return` terminator so the last instruction is non-terminator `iadd_imm`!
            if let Some(term) = ctx.func.layout.last_inst(entry) {
                ctx.func.layout.remove_inst(term);
            }
            ctx.compute_cfg();
            ctx.compute_domtree();
            let wasm =
                lower_function_to_wasm(&ctx.func, &ctx.domtree, &helpers, &empty_slots, opts)?;
            assert_ne!(wasm, [] as [u8; 0]);

            // Also remove remaining inst so `entry` is an empty block (hits cfg.rs L43 & clif_opt empty-block guards)!
            while let Some(inst) = ctx.func.layout.last_inst(entry) {
                ctx.func.layout.remove_inst(inst);
            }
            ctx.compute_cfg();
            ctx.compute_domtree();
            let _ = StructuredCfg::analyze(&ctx.func, &ctx.domtree);
            let _ = super::clif_opt::prune_redundant_branches(&mut ctx);
            let _ = super::clif_opt::forward_constant_jumps(&mut ctx);
            let _ = super::clif_opt::collapse_boolean_diamonds(&mut ctx);
        }
    }

    Ok(())
}

#[test]
fn optimize_clif_strips_volatile_so_wasm_egraph_cse_deduplicates_loads() -> Result<()> {
    let target = Wasm32Target::for_tier(true)?;
    let mut sig = Signature::new(CallConv::SystemV);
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
        let v1 = b.ins().load(
            types::I32,
            MemFlagsData::trusted().with_volatile(true),
            addr,
            0,
        );
        let v2 = b.ins().atomic_load(
            types::I32,
            MemFlagsData::trusted().with_volatile(true),
            addr,
        );
        let sum = b.ins().iadd(v1, v2);
        b.ins().return_(&[sum]);
        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
    }

    super::optimize_clif(&mut ctx, &target)?;
    let ir = ctx.func.display().to_string();
    assert!(
        !ir.contains("volatile"),
        "single-threaded wasm32 lowering must clear volatile flags before egraph:\n{ir}"
    );
    assert_eq!(
        ir.matches("load.i32").count(),
        1,
        "redundant volatile/atomic loads to the same address should CSE into a single load:\n{ir}"
    );
    Ok(())
}
