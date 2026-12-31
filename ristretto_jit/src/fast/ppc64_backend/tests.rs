//! Unit tests for the `PowerPC64` big-endian (Power ISA 2.02 + VMX/`AltiVec`) Cranelift backend.
//!
//! Runs directly on any 64-bit host (cross-compiling CLIF -> PPC64BE machine code) to validate:
//! - Strict Power ISA 2.02 + VMX encoding legality (zero Power7+ `SIGILL` instructions)
//! - Hardware `lwbrx`/`lhbrx`/`stwbrx`/`sthbrx` byte-reversed load/store fusion
//! - Both `ELFv1` (OPD + TOC) and `ELFv2` (`r12` direct) calling conventions & relocations
//! - `regalloc2` (both `Fastalloc` Tier-1 and `Ion` Tier-2) across loops, critical edges, `br_table`,
//!   atomics, floating point, and 128-bit VMX/`AltiVec` vectors
//! - Cell PPE static cycle/stall analyzer and straight-line scheduler

#![expect(
    clippy::indexing_slicing,
    reason = "unit tests assert exact instruction words and CLIF block parameter indices"
)]

use super::encode::{BranchCond, CodeSink, is_strict_isa_202_or_vmx};
use super::regs::{Fpr, Gpr, Vr};
use super::{Ppc64Abi, Ppc64BeTarget, Ppc64RelocKind, compile_clif_to_ppc64};
use crate::Result;
use cranelift::codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift::codegen::ir::{
    AbiParam, AtomicRmwOp, BlockArg, ExtFuncData, ExternalName, JumpTableData, MemFlagsData,
    Signature, StackSlotData, StackSlotKind, UserExternalName, UserFuncName, types,
};
use cranelift::codegen::isa::CallConv;
use cranelift::frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift::prelude::InstBuilder;

fn assert_all_isa_202(code: &[u8], code_len: usize) {
    assert!(code_len.is_multiple_of(4));
    let (chunks, _) = code[..code_len].as_chunks::<4>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let word = u32::from_be_bytes(*chunk);
        assert!(
            is_strict_isa_202_or_vmx(word),
            "instruction #{idx} at byte {} encoded 0x{word:08X} which is NOT strict Power ISA 2.02 + VMX",
            idx * 4
        );
    }
}

#[test]
fn test_encoder_known_power_isa_202_encodings() {
    let mut s = CodeSink::with_capacity(64);
    s.nop(); // ori 0, 0, 0 => 0x6000_0000
    s.blr(); // 0x4E80_0020
    s.bctr(); // 0x4E80_0420
    s.bctrl(); // 0x4E80_0421
    s.sync(); // 0x7C00_04AC
    s.lwsync(); // 0x7C20_04AC
    s.isync(); // 0x4C00_012C
    s.add(Gpr::R3, Gpr::R4, Gpr::R5); // 0x7C64_2A14
    s.lwbrx(Gpr::R3, Gpr::R0, Gpr::R4); // 0x7C60_242C
    s.stwbrx(Gpr::R3, Gpr::R0, Gpr::R4); // 0x7C60_252C
    s.lhbrx(Gpr::R3, Gpr::R0, Gpr::R4); // 0x7C60_262C
    s.sthbrx(Gpr::R3, Gpr::R0, Gpr::R4); // 0x7C60_272C
    s.vaddubm(Vr(2), Vr(3), Vr(4)); // 0x1043_2000
    s.fadd(Fpr::F1, Fpr(2), Fpr(3)); // 0xFC22_182A

    let (chunks, _) = s.as_bytes().as_chunks::<4>();
    let words: Vec<u32> = chunks.iter().map(|c| u32::from_be_bytes(*c)).collect();
    assert_eq!(words[0], 0x6000_0000);
    assert_eq!(words[1], 0x4E80_0020);
    assert_eq!(words[2], 0x4E80_0420);
    assert_eq!(words[3], 0x4E80_0421);
    assert_eq!(words[4], 0x7C00_04AC);
    assert_eq!(words[5], 0x7C20_04AC);
    assert_eq!(words[6], 0x4C00_012C);
    assert_eq!(words[7], 0x7C64_2A14);
    assert_eq!(words[8], 0x7C60_242C);
    assert_eq!(words[9], 0x7C60_252C);
    assert_eq!(words[10], 0x7C60_262C);
    assert_eq!(words[11], 0x7C60_272C);
    assert_eq!(words[12], 0x1043_2000);
    assert_eq!(words[13], 0xFC22_182A);
    assert_all_isa_202(s.as_bytes(), s.len());

    // Verify Power7+ `popcntd` (op=31, xo=506) and `isel` (op=31, xo=15) are rejected.
    assert!(!is_strict_isa_202_or_vmx((31 << 26) | (506 << 1)));
    assert!(!is_strict_isa_202_or_vmx((31 << 26) | (15 << 1)));
    // Verify `bc` encoding preserves static prediction hint bits.
    let bc_taken = CodeSink::encode_bc(BranchCond::EQ, Some(true), 16);
    let bc_not_taken = CodeSink::encode_bc(BranchCond::EQ, Some(false), 16);
    assert_ne!(bc_taken, bc_not_taken);
    assert!(is_strict_isa_202_or_vmx(bc_taken));
}

#[test]
fn test_compile_arithmetic_loop_and_byte_reversed_fusion() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I64)); // ptr
    sig.params.push(AbiParam::new(types::I32)); // count
    sig.returns.push(AbiParam::new(types::I32));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 1);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    let loop_hdr = fb.create_block();
    let loop_body = fb.create_block();
    let exit = fb.create_block();

    fb.append_block_params_for_function_params(entry);
    fb.append_block_param(loop_hdr, types::I32); // i
    fb.append_block_param(loop_hdr, types::I32); // acc
    fb.append_block_param(exit, types::I32);

    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let ptr = fb.block_params(entry)[0];
    let n = fb.block_params(entry)[1];
    let z = fb.ins().iconst(types::I32, 0);
    fb.ins()
        .jump(loop_hdr, &[BlockArg::Value(z), BlockArg::Value(z)]);

    fb.switch_to_block(loop_hdr);
    let i = fb.block_params(loop_hdr)[0];
    let acc = fb.block_params(loop_hdr)[1];
    let cond = fb.ins().icmp(IntCC::SignedLessThan, i, n);
    fb.ins()
        .brif(cond, loop_body, &[], exit, &[BlockArg::Value(acc)]);

    fb.switch_to_block(loop_body);
    fb.seal_block(loop_body);
    let off = fb.ins().uextend(types::I64, i);
    let off_bytes = fb.ins().ishl_imm_u(off, 2);
    let addr = fb.ins().iadd(ptr, off_bytes);
    // Pattern emitted by `byte_array_peephole` on big-endian -> must fuse to `lwbrx` + `stwbrx`!
    let raw = fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
    let le_val = fb.ins().bswap(raw);
    let next_acc = fb.ins().iadd(acc, le_val);
    let swapped_back = fb.ins().bswap(next_acc);
    fb.ins()
        .store(MemFlagsData::trusted(), swapped_back, addr, 0);
    let next_i = fb.ins().iadd_imm_s(i, 1);
    fb.ins().jump(
        loop_hdr,
        &[BlockArg::Value(next_i), BlockArg::Value(next_acc)],
    );
    fb.seal_block(loop_hdr);

    fb.switch_to_block(exit);
    fb.seal_block(exit);
    let final_acc = fb.block_params(exit)[0];
    fb.ins().return_(&[final_acc]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    for abi in [Ppc64Abi::ElfV1, Ppc64Abi::ElfV2] {
        for tier2 in [false, true] {
            let mut local_ctx = cranelift::codegen::Context::for_function(ctx.func.clone());
            let target = Ppc64BeTarget::new(tier2, abi, true)?;
            let compiled = compile_clif_to_ppc64(&mut local_ctx, &target)?;
            assert_all_isa_202(&compiled.code, compiled.code_len);
            assert!(
                compiled.ppe_stats.byte_reversed_mem_ops >= 2,
                "expected fused lwbrx+stwbrx, got stats {:?}",
                compiled.ppe_stats
            );
            assert!(compiled.ppe_stats.estimated_cycles > 0);
        }
    }
    Ok(())
}

#[test]
fn test_compile_jump_table_atomics_floats_calls_and_vmx() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I64)); // ptr
    sig.params.push(AbiParam::new(types::I32)); // tag
    sig.params.push(AbiParam::new(types::F64)); // x
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 2);

    let mut helper_sig = Signature::new(CallConv::SystemV);
    helper_sig.params.push(AbiParam::new(types::I64));
    helper_sig.returns.push(AbiParam::new(types::I64));
    let helper_sig_ref = ctx.func.import_signature(helper_sig);
    let helper_uname = ctx
        .func
        .declare_imported_user_function(UserExternalName::new(0, 5));
    let helper_ref = ctx.func.import_function(ExtFuncData {
        name: ExternalName::User(helper_uname),
        signature: helper_sig_ref,
        colocated: false,
        patchable: false,
    });

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let slot = fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 32, 4));
    let entry = fb.create_block();
    let arm0 = fb.create_block();
    let arm1 = fb.create_block();
    let arm_def = fb.create_block();
    let done = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.append_block_param(done, types::I64);

    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let ptr = fb.block_params(entry)[0];
    let tag = fb.block_params(entry)[1];
    let x = fb.block_params(entry)[2];

    let def_bc = fb.func.dfg.block_call(arm_def, &[]);
    let a0_bc = fb.func.dfg.block_call(arm0, &[]);
    let a1_bc = fb.func.dfg.block_call(arm1, &[]);
    let jt = fb.create_jump_table(JumpTableData::new(def_bc, &[a0_bc, a1_bc]));
    fb.ins().br_table(tag, jt);

    // Arm 0: atomics + popcnt/ctz/clz + helper call
    fb.switch_to_block(arm0);
    fb.seal_block(arm0);
    let one = fb.ins().iconst(types::I64, 1);
    let prev = fb.ins().atomic_rmw(
        types::I64,
        MemFlagsData::trusted(),
        AtomicRmwOp::Add,
        ptr,
        one,
    );
    let cas = fb.ins().atomic_cas(MemFlagsData::trusted(), ptr, prev, one);
    let bits = fb.ins().popcnt(cas);
    let tz = fb.ins().ctz(bits);
    let lz = fb.ins().clz(tz);
    let call_inst = fb.ins().call(helper_ref, &[lz]);
    let call_res = fb.inst_results(call_inst)[0];
    fb.ins().jump(done, &[BlockArg::Value(call_res)]);

    // Arm 1: float math + VMX I32X4 add + F32X4 add + stack_addr
    fb.switch_to_block(arm1);
    fb.seal_block(arm1);
    let half = fb.ins().f64const(0.5);
    let sum_f = fb.ins().fadd(x, half);
    let is_gt = fb.ins().fcmp(FloatCC::GreaterThan, sum_f, half);
    let sat = fb.ins().fcvt_to_sint_sat(types::I64, sum_f);
    let v_addr = fb.ins().stack_addr(types::I64, slot, 0);
    let v_a = fb.ins().splat(types::I32X4, tag);
    let v_b = fb.ins().iadd(v_a, v_a);
    fb.ins().store(MemFlagsData::trusted(), v_b, v_addr, 0);
    let lane0 = fb.ins().extractlane(v_b, 0);
    let lane0_64 = fb.ins().sextend(types::I64, lane0);
    let sel = fb.ins().select(is_gt, sat, lane0_64);
    fb.ins().jump(done, &[BlockArg::Value(sel)]);

    // Default arm
    fb.switch_to_block(arm_def);
    fb.seal_block(arm_def);
    let z = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(done, &[BlockArg::Value(z)]);

    fb.switch_to_block(done);
    fb.seal_block(done);
    let res = fb.block_params(done)[0];
    fb.ins().return_(&[res]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    for abi in [Ppc64Abi::ElfV1, Ppc64Abi::ElfV2] {
        let mut local_ctx = cranelift::codegen::Context::for_function(ctx.func.clone());
        let target = Ppc64BeTarget::new(true, abi, true)?;
        let compiled = compile_clif_to_ppc64(&mut local_ctx, &target)?;
        assert_all_isa_202(&compiled.code, compiled.code_len);
        assert!(
            compiled.ppe_stats.vmx_ops > 0,
            "expected VMX vector instructions emitted"
        );
        assert!(
            compiled
                .relocs
                .iter()
                .any(|r| r.kind == Ppc64RelocKind::HelperAddr64 { index: 5 }),
            "expected HelperAddr64 relocation for helper index 5"
        );
    }
    Ok(())
}
