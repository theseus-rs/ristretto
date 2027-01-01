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
    AbiParam, ArgumentExtension, ArgumentPurpose, AtomicRmwOp, BlockArg, ExtFuncData, ExternalName,
    JumpTableData, MemFlagsData, Signature, StackSlotData, StackSlotKind, UserExternalName,
    UserFuncName, types,
};
use cranelift::codegen::isa::CallConv;
use cranelift::frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift::prelude::InstBuilder;

fn decode_words(code: &[u8], code_len: usize) -> Vec<u32> {
    let (chunks, _) = code[..code_len].as_chunks::<4>();
    chunks.iter().map(|c| u32::from_be_bytes(*c)).collect()
}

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

#[test]
fn test_encoder_mulh_vmx_pack_merge_and_fcfids_rejection() {
    let mut s = CodeSink::with_capacity(64);
    s.mulhw(Gpr::R3, Gpr::R4, Gpr::R5); // op=31, xo=75 => 0x7C64_2896
    s.mulhwu(Gpr::R3, Gpr::R4, Gpr::R5); // op=31, xo=11 => 0x7C64_2816
    s.mulhd(Gpr::R3, Gpr::R4, Gpr::R5); // op=31, xo=73 => 0x7C64_2892
    s.mulhdu(Gpr::R3, Gpr::R4, Gpr::R5); // op=31, xo=9  => 0x7C64_2812
    s.vpkshus(Vr(2), Vr(3), Vr(4)); // op=4, xo=270 => 0x1043_210E
    s.vpkswus(Vr(2), Vr(3), Vr(4)); // op=4, xo=334 => 0x1043_214E
    s.vpkshss(Vr(2), Vr(3), Vr(4)); // op=4, xo=398 => 0x1043_218E
    s.vpkswss(Vr(2), Vr(3), Vr(4)); // op=4, xo=462 => 0x1043_21CE
    s.vmrghb(Vr(2), Vr(1), Vr(3)); // op=4, xo=12  => 0x1041_180C
    s.vmrglb(Vr(2), Vr(1), Vr(3)); // op=4, xo=268 => 0x1041_190C
    s.vmrghh(Vr(2), Vr(1), Vr(3)); // op=4, xo=76  => 0x1041_184C
    s.vmrglh(Vr(2), Vr(1), Vr(3)); // op=4, xo=332 => 0x1041_194C
    s.vmrghw(Vr(2), Vr(1), Vr(3)); // op=4, xo=140 => 0x1041_188C
    s.vmrglw(Vr(2), Vr(1), Vr(3)); // op=4, xo=396 => 0x1041_198C
    s.fadds(Fpr::F1, Fpr(2), Fpr(3));

    let words = decode_words(s.as_bytes(), s.len());
    assert_eq!(words[0], 0x7C64_2896);
    assert_eq!(words[1], 0x7C64_2816);
    assert_eq!(words[2], 0x7C64_2892);
    assert_eq!(words[3], 0x7C64_2812);
    assert_eq!(words[4], 0x1043_210E);
    assert_eq!(words[5], 0x1043_214E);
    assert_eq!(words[6], 0x1043_218E);
    assert_eq!(words[7], 0x1043_21CE);
    assert_eq!(words[8], 0x1041_180C);
    assert_eq!(words[9], 0x1041_190C);
    assert_eq!(words[10], 0x1041_184C);
    assert_eq!(words[11], 0x1041_194C);
    assert_eq!(words[12], 0x1041_188C);
    assert_eq!(words[13], 0x1041_198C);
    assert_all_isa_202(s.as_bytes(), s.len());

    // Reject Power7+ `fcfids` (op=59, xo=846) and `fcfidus` (op=59, xo=974).
    assert!(!is_strict_isa_202_or_vmx((59 << 26) | (846 << 1)));
    assert!(!is_strict_isa_202_or_vmx((59 << 26) | (974 << 1)));
    assert!(is_strict_isa_202_or_vmx(words[14]));

    // Reject Power7+ `isel` across all 32 CR bit encodings (`BC = 0..32`, xo5 == 15).
    for bc in 0..32u32 {
        let isel_word = (31 << 26) | (3 << 21) | (4 << 16) | (5 << 11) | (bc << 6) | (15 << 1);
        assert!(
            !is_strict_isa_202_or_vmx(isel_word),
            "isel with BC={bc} (0x{isel_word:08X}) must be rejected"
        );
    }
}

#[test]
fn test_i32_brif_select_and_large_add_offset_boundary() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32)); // cond32
    sig.params.push(AbiParam::new(types::I64)); // x
    sig.params.push(AbiParam::new(types::F64)); // fa
    sig.params.push(AbiParam::new(types::F64)); // fb
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 10);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    let then_blk = fb.create_block();
    let else_blk = fb.create_block();
    fb.append_block_params_for_function_params(entry);

    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let cond32 = fb.block_params(entry)[0];
    let x = fb.block_params(entry)[1];
    let fa = fb.block_params(entry)[2];
    let fb_v = fb.block_params(entry)[3];
    // Add 0x7FFF_FFFF (boundary where addis+addi hi/lo wrapping overflows i32!)
    let big = fb.ins().iadd_imm_s(x, i64::from(i32::MAX));
    let sel_int = fb.ins().select(cond32, big, x);
    let sel_fp = fb.ins().select(cond32, fa, fb_v);
    let fp_bits = fb.ins().bitcast(types::I64, MemFlagsData::new(), sel_fp);
    let sum = fb.ins().iadd(sel_int, fp_bits);
    // Non-fused `brif` on `I32` condition.
    fb.ins().brif(cond32, then_blk, &[], else_blk, &[]);

    fb.switch_to_block(then_blk);
    fb.seal_block(then_blk);
    fb.ins().return_(&[sum]);

    fb.switch_to_block(else_blk);
    fb.seal_block(else_blk);
    fb.ins().return_(&[x]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    let target = Ppc64BeTarget::new(false, Ppc64Abi::ElfV1, true)?;
    let compiled = compile_clif_to_ppc64(&mut ctx, &target)?;
    assert_all_isa_202(&compiled.code, compiled.code_len);
    let words = decode_words(&compiled.code, compiled.code_len);

    // Every `cmpi` against 0 here must be 32-bit `cmpwi` (op=11, L bit 21 == 0), never `cmpdi`.
    let cmpwi_count = words
        .iter()
        .filter(|&&w| (w >> 26) == 11 && ((w >> 21) & 1) == 0 && w.trailing_zeros() >= 16)
        .count();
    let cmpdi_zero_count = words
        .iter()
        .filter(|&&w| (w >> 26) == 11 && ((w >> 21) & 1) == 1 && w.trailing_zeros() >= 16)
        .count();
    assert!(
        cmpwi_count >= 2,
        "expected cmpwi for i32 brif and float select, got {cmpwi_count}"
    );
    assert_eq!(
        cmpdi_zero_count, 0,
        "i32 brif/select must not emit 64-bit cmpdi against 0"
    );

    // Must NOT emit `addis dst, base, -32768` (`op=15, ra!=0, imm=0x8000`) for `+i32::MAX`.
    assert!(
        !words
            .iter()
            .any(|&w| (w >> 26) == 15 && ((w >> 16) & 31) != 0 && (w & 0xFFFF) == 0x8000),
        "emit_add_offset must not emit overflowing addis -32768 for 0x7FFF_FFFF"
    );
    Ok(())
}

#[test]
fn test_vmx_shifts_widen_narrow_f32_neg_abs_mul_and_f64_i64_ops() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::F32X4));
    sig.params.push(AbiParam::new(types::F32X4));
    sig.params.push(AbiParam::new(types::I32X4));
    sig.params.push(AbiParam::new(types::I32X4));
    sig.params.push(AbiParam::new(types::I64X2));
    sig.params.push(AbiParam::new(types::I64X2));
    sig.params.push(AbiParam::new(types::F64X2));
    sig.params.push(AbiParam::new(types::F64X2));
    sig.params.push(AbiParam::new(types::I32)); // scalar shift count
    sig.returns.push(AbiParam::new(types::I32));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 11);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let f32_lhs = fb.block_params(entry)[0];
    let f32_rhs = fb.block_params(entry)[1];
    let i32_lhs = fb.block_params(entry)[2];
    let i32_rhs = fb.block_params(entry)[3];
    let i64_lhs = fb.block_params(entry)[4];
    let i64_rhs = fb.block_params(entry)[5];
    let f64_lhs = fb.block_params(entry)[6];
    let f64_rhs = fb.block_params(entry)[7];
    let shift_cnt = fb.block_params(entry)[8];

    // F32x4 neg, abs, mul (native VMX, -0.0 sign-bit exact).
    let fneg_v = fb.ins().fneg(f32_lhs);
    let fabs_v = fb.ins().fabs(fneg_v);
    let fmul_v = fb.ins().fmul(fabs_v, f32_rhs);

    // Narrow (`unarrow` -> vpkswus, `snarrow` -> vpkswss) and widen (`uwiden_*`, `swiden_*`).
    let unsigned_narrow16 = fb.ins().unarrow(i32_lhs, i32_rhs);
    let signed_narrow16 = fb.ins().snarrow(i32_lhs, i32_rhs);
    let unsigned_narrow8 = fb.ins().unarrow(unsigned_narrow16, signed_narrow16);
    let signed_narrow8 = fb.ins().snarrow(unsigned_narrow16, signed_narrow16);
    let zero_wide16 = fb.ins().uwiden_low(unsigned_narrow8);
    let zero_wide32 = fb.ins().uwiden_high(zero_wide16);
    let zero_wide64 = fb.ins().uwiden_low(zero_wide32);
    let sign_wide64 = fb.ins().swiden_high(i32_lhs);

    // Vector shifts by scalar GPR `shift_cnt` across all 4 integer vector shapes.
    let shifted_b = fb.ins().ishl(signed_narrow8, shift_cnt);
    let shifted_h = fb.ins().ushr(zero_wide16, shift_cnt);
    let shifted_w = fb.ins().sshr(i32_lhs, shift_cnt);
    let shifted_d1 = fb.ins().ushr(i64_lhs, shift_cnt);
    let shifted_d2 = fb.ins().sshr(shifted_d1, shift_cnt);
    let shifted_d3 = fb.ins().ishl(shifted_d2, shift_cnt);

    // I64x2 min/max/unsigned cmp + F64x2 cmp + I8x16 mul + vall_true on I64x2.
    let i8_mul = fb.ins().imul(shifted_b, unsigned_narrow8);
    let i64_min = fb.ins().smin(i64_lhs, i64_rhs);
    let i64_max = fb.ins().umax(i64_min, shifted_d3);
    let i64_cmp = fb
        .ins()
        .icmp(IntCC::UnsignedGreaterThan, i64_max, zero_wide64);
    let f64_cmp = fb.ins().fcmp(FloatCC::GreaterThanOrEqual, f64_lhs, f64_rhs);
    let f64_eq = fb.ins().fcmp(FloatCC::Equal, f64_lhs, f64_rhs);
    let f64_min = fb.ins().fmin(f64_lhs, f64_rhs);
    let f64_max = fb.ins().fmax(f64_min, f64_rhs);
    let f64_gt = fb.ins().fcmp(FloatCC::GreaterThan, f64_max, f64_lhs);
    let comb = fb.ins().bxor(i64_cmp, sign_wide64);
    let comb = fb.ins().bor(comb, f64_cmp);
    let comb = fb.ins().bxor(comb, f64_eq);
    let comb = fb.ins().bor(comb, f64_gt);
    let all64 = fb.ins().vall_true(comb);
    let any8 = fb.ins().vany_true(i8_mul);
    let any16 = fb.ins().vany_true(shifted_h);
    let any32 = fb.ins().vany_true(shifted_w);
    let all64_32 = fb.ins().uextend(types::I32, all64);
    let any8_32 = fb.ins().uextend(types::I32, any8);
    let any16_32 = fb.ins().uextend(types::I32, any16);
    let any32_32 = fb.ins().uextend(types::I32, any32);
    let f0 = fb.ins().extractlane(fmul_v, 0);
    let f0_i = fb.ins().bitcast(types::I32, MemFlagsData::new(), f0);
    let acc = fb.ins().iadd(all64_32, any8_32);
    let acc = fb.ins().iadd(acc, any16_32);
    let acc = fb.ins().iadd(acc, any32_32);
    let acc = fb.ins().iadd(acc, f0_i);
    fb.ins().return_(&[acc]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    for tier2 in [false, true] {
        let mut local_ctx = cranelift::codegen::Context::for_function(ctx.func.clone());
        let target = Ppc64BeTarget::new(tier2, Ppc64Abi::ElfV1, true)?;
        let compiled = compile_clif_to_ppc64(&mut local_ctx, &target)?;
        assert_all_isa_202(&compiled.code, compiled.code_len);
        let words = decode_words(&compiled.code, compiled.code_len);
        // Verify signed-input saturating packs (`vpkshus`=270, `vpkswus`=334, `vpkshss`=398, `vpkswss`=462).
        for expected_xo in [270u32, 334, 398, 462] {
            assert!(
                words
                    .iter()
                    .any(|&w| (w >> 26) == 4 && (w & 0x7FF) == expected_xo),
                "missing expected VMX pack xo={expected_xo} (tier2={tier2})"
            );
        }
        // Verify native `vspltisw v1, -1` (`0x103F_038C`) for F32x4 neg/abs/mul sign-bit mask.
        assert!(
            words
                .iter()
                .any(|&w| (w >> 26) == 4 && (w & 0x7FF) == 908 && ((w >> 16) & 31) == 31),
            "expected vspltisw -1 for F32x4 sign-bit mask"
        );
    }
    Ok(())
}

#[test]
fn test_f32x4_neg_abs_only_does_not_overwrite_back_chain() -> Result<()> {
    // Regression: function with ONLY `fneg.f32x4` and `fabs.f32x4` (no other vec scratch user)
    // must compile without touching `0(r1)` via `stvx`.
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::F32X4));
    sig.returns.push(AbiParam::new(types::F32X4));
    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 12);
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let v = fb.block_params(entry)[0];
    let n = fb.ins().fneg(v);
    let a = fb.ins().fabs(n);
    fb.ins().return_(&[a]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    let target = Ppc64BeTarget::new(true, Ppc64Abi::ElfV1, true)?;
    let compiled = compile_clif_to_ppc64(&mut ctx, &target)?;
    assert_all_isa_202(&compiled.code, compiled.code_len);
    let words = decode_words(&compiled.code, compiled.code_len);
    // Pure leaf VMX function: must emit zero `stvx` (op=31, xo=231) instructions!
    assert!(
        !words
            .iter()
            .any(|&w| (w >> 26) == 31 && ((w >> 1) & 0x3FF) == 231),
        "native F32x4 fneg/fabs must not spill via stvx"
    );
    Ok(())
}

#[test]
fn test_bswap_fusion_double_fusion_and_width_mismatch_regressions() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I64)); // p
    sig.params.push(AbiParam::new(types::I64)); // q
    sig.params.push(AbiParam::new(types::I32)); // v32
    sig.returns.push(AbiParam::new(types::I32));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 13);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let p = fb.block_params(entry)[0];
    let q = fb.block_params(entry)[1];
    let v32 = fb.block_params(entry)[2];

    // 1. `store(bswap(load(p)), q)` — must NOT double-fuse and drop the load!
    let loaded = fb.ins().load(types::I32, MemFlagsData::trusted(), p, 0);
    let swapped = fb.ins().bswap(loaded);
    fb.ins().store(MemFlagsData::trusted(), swapped, q, 0);

    // 2. `bswap.i32(uload16.i32(p))` — must NOT fuse to `lhbrx`!
    let u16_as_32 = fb.ins().uload16(types::I32, MemFlagsData::trusted(), p, 4);
    let bad_swap = fb.ins().bswap(u16_as_32);

    // 3. `istore16(bswap.i32(v32), q)` — must NOT fuse to `sthbrx`!
    let sw32 = fb.ins().bswap(v32);
    fb.ins().istore16(MemFlagsData::trusted(), sw32, q, 4);

    fb.ins().return_(&[bad_swap]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    for tier2 in [false, true] {
        let mut local_ctx = cranelift::codegen::Context::for_function(ctx.func.clone());
        let target = Ppc64BeTarget::new(tier2, Ppc64Abi::ElfV1, true)?;
        let compiled = compile_clif_to_ppc64(&mut local_ctx, &target)?;
        assert_all_isa_202(&compiled.code, compiled.code_len);
        let words = decode_words(&compiled.code, compiled.code_len);
        // Must NOT emit `lhbrx` (xo=790) or `sthbrx` (xo=918) for width-mismatched 16/32 bswaps.
        assert!(
            !words
                .iter()
                .any(|&w| (w >> 26) == 31 && matches!((w >> 1) & 0x3FF, 790 | 918)),
            "width-mismatched uload16/istore16 with i32 bswap must not fuse to lhbrx/sthbrx"
        );
        // Must emit exactly one `lwbrx` (xo=534) for `store(bswap(load(p)), q)`.
        let lwbrx_count = words
            .iter()
            .filter(|&&w| (w >> 26) == 31 && ((w >> 1) & 0x3FF) == 534)
            .count();
        assert_eq!(lwbrx_count, 1, "expected 1 lwbrx for store(bswap(load))");
    }
    Ok(())
}

#[test]
fn test_abi_argument_extension_and_mixed_float_stack_slots() -> Result<()> {
    // Caller passing `(ptr, ptr, f64 x 7, i64, i8 sext, i16 sext, i32 sext, i8 uext)` ->
    // arg 9 (`i64`) occupies param slot 9 (sp + 112 + 8 = sp + 120 on ELFv1, sp + 96 + 8 = sp + 104
    // on ELFv2), NOT slot 8 (sp + 112 / sp + 96)!
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I64)); // callee
    sig.params.push(AbiParam::new(types::I64)); // a0
    sig.params.push(AbiParam::new(types::I64)); // a1
    for _ in 0..7 {
        sig.params.push(AbiParam::new(types::F64));
    }
    sig.params.push(AbiParam::new(types::I64)); // slot 9 (spilled)
    sig.params.push(AbiParam::new(types::I8)); // slot 10 (spilled, sext)
    sig.params.push(AbiParam::new(types::I32)); // slot 11 (spilled, sext)
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 14);

    let mut callee_sig = Signature::new(CallConv::SystemV);
    callee_sig.params.push(AbiParam::new(types::I64));
    callee_sig.params.push(AbiParam::new(types::I64));
    for _ in 0..7 {
        callee_sig.params.push(AbiParam::new(types::F64));
    }
    callee_sig.params.push(AbiParam::new(types::I64));
    callee_sig.params.push(AbiParam {
        value_type: types::I8,
        purpose: ArgumentPurpose::Normal,
        extension: ArgumentExtension::Sext,
    });
    callee_sig.params.push(AbiParam {
        value_type: types::I32,
        purpose: ArgumentPurpose::Normal,
        extension: ArgumentExtension::Sext,
    });
    callee_sig.returns.push(AbiParam::new(types::I64));
    let callee_sig_ref = ctx.func.import_signature(callee_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let params = fb.block_params(entry).to_vec();
    let callee = params[0];
    let call_args: Vec<_> = params[1..].to_vec();
    let call = fb.ins().call_indirect(callee_sig_ref, callee, &call_args);
    let ret = fb.inst_results(call)[0];
    fb.ins().return_(&[ret]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    for (abi, expected_slot9_off) in [(Ppc64Abi::ElfV1, 120i16), (Ppc64Abi::ElfV2, 104i16)] {
        let mut local_ctx = cranelift::codegen::Context::for_function(ctx.func.clone());
        let target = Ppc64BeTarget::new(true, abi, true)?;
        let compiled = compile_clif_to_ppc64(&mut local_ctx, &target)?;
        assert_all_isa_202(&compiled.code, compiled.code_len);
        let words = decode_words(&compiled.code, compiled.code_len);
        // Must emit `extsb` (xo=954) and `extsw` (xo=986) for `ArgumentExtension::Sext` params!
        assert!(
            words
                .iter()
                .any(|&w| (w >> 26) == 31 && ((w >> 1) & 0x3FF) == 954),
            "expected extsb for Sext I8 argument ({abi:?})"
        );
        assert!(
            words
                .iter()
                .any(|&w| (w >> 26) == 31 && ((w >> 1) & 0x3FF) == 986),
            "expected extsw for Sext I32 argument ({abi:?})"
        );
        // Must store arg 9 (param_slot = 9) via `std reg, expected_slot9_off(r1)` (`op=62, ra=1, xo=0`).
        let expected_ds = expected_slot9_off.cast_unsigned() & 0xFFFC;
        assert!(
            words.iter().any(|&w| {
                (w >> 26) == 62
                    && ((w >> 16) & 31) == 1
                    && w.trailing_zeros() >= 2
                    && ((w & 0xFFFC) as u16) == expected_ds
            }),
            "expected outgoing stack store at {expected_slot9_off}(r1) for param_slot 9 ({abi:?})"
        );
    }
    Ok(())
}

#[test]
fn test_egraph_smulhi_umulhi_bmask_scalar_i8_i16_and_fp_conversions() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I64));
    sig.params.push(AbiParam::new(types::I8));
    sig.params.push(AbiParam::new(types::I16));
    sig.params.push(AbiParam::new(types::F64));
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 15);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let x32 = fb.block_params(entry)[0];
    let x64 = fb.block_params(entry)[1];
    let x8 = fb.block_params(entry)[2];
    let x16 = fb.block_params(entry)[3];
    let f64v = fb.block_params(entry)[4];

    // Constant division by 10 triggers Cranelift egraph `smulhi`/`umulhi`; `select(cmp, -1, 0)`
    // triggers `bmask`. Also test explicit `smulhi`/`umulhi`/`bmask` and `I8`/`I16` ops.
    let c10_32 = fb.ins().iconst(types::I32, 10);
    let c10_64 = fb.ins().iconst(types::I64, 10);
    let signed_div32 = fb.ins().sdiv(x32, c10_32);
    let unsigned_div32 = fb.ins().udiv(x32, c10_32);
    let signed_div64 = fb.ins().sdiv(x64, c10_64);
    let unsigned_div64 = fb.ins().udiv(x64, c10_64);
    let bm = fb.ins().bmask(types::I64, x32);
    let bm8 = fb.ins().bmask(types::I32, x8);

    // Scalar `I8` and `I16` width-sensitive ops.
    let s8_abs = fb.ins().iabs(x8);
    let s8_lead = fb.ins().clz(s8_abs);
    let s8_trail = fb.ins().ctz(s8_lead);
    let s8_pop = fb.ins().popcnt(s8_trail);
    let s8_sh = fb.ins().sshr(s8_pop, x8);
    let s8_rot = fb.ins().rotl(s8_sh, x8);
    let s8_hi = fb.ins().smulhi(s8_rot, x8);

    let s16_abs = fb.ins().iabs(x16);
    let s16_lead = fb.ins().clz(s16_abs);
    let s16_trail = fb.ins().ctz(s16_lead);
    let s16_rot = fb.ins().rotr(s16_trail, x16);
    let s16_min = fb.ins().smin(s16_rot, x16);
    let s16_hi = fb.ins().umulhi(s16_min, x16);

    // Unsigned float->int saturation (`u32` and `u64`) and single-rounding `i64`/`u64` -> `f32`.
    let u32_sat = fb.ins().fcvt_to_uint_sat(types::I32, f64v);
    let u64_sat = fb.ins().fcvt_to_uint_sat(types::I64, f64v);
    let signed_f32 = fb.ins().fcvt_from_sint(types::F32, x64);
    let unsigned_f32 = fb.ins().fcvt_from_uint(types::F32, x64);
    let f32_min = fb.ins().fmin(signed_f32, unsigned_f32);
    let f32_max = fb.ins().fmax(f32_min, unsigned_f32);
    let f32_bits = fb.ins().bitcast(types::I32, MemFlagsData::new(), f32_max);

    let mut acc = fb.ins().iadd(signed_div64, unsigned_div64);
    acc = fb.ins().iadd(acc, bm);
    acc = fb.ins().iadd(acc, u64_sat);
    let parts32 = fb.ins().iadd(signed_div32, unsigned_div32);
    let parts32 = fb.ins().iadd(parts32, bm8);
    let parts32 = fb.ins().iadd(parts32, u32_sat);
    let parts32 = fb.ins().iadd(parts32, f32_bits);
    let p32_64 = fb.ins().uextend(types::I64, parts32);
    let p8_64 = fb.ins().sextend(types::I64, s8_hi);
    let p16_64 = fb.ins().uextend(types::I64, s16_hi);
    acc = fb.ins().iadd(acc, p32_64);
    acc = fb.ins().iadd(acc, p8_64);
    acc = fb.ins().iadd(acc, p16_64);
    fb.ins().return_(&[acc]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    let target = Ppc64BeTarget::new(true, Ppc64Abi::ElfV1, true)?;
    let compiled = compile_clif_to_ppc64(&mut ctx, &target)?;
    assert_all_isa_202(&compiled.code, compiled.code_len);
    Ok(())
}

#[test]
fn test_subword_atomic_cas_and_rmw_rejected_explicitly() -> Result<()> {
    for is_cas in [true, false] {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I8));
        sig.returns.push(AbiParam::new(types::I8));

        let mut ctx = cranelift::codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(0, 16);

        let mut fb_ctx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let entry = fb.create_block();
        fb.append_block_params_for_function_params(entry);
        fb.switch_to_block(entry);
        fb.seal_block(entry);
        let addr = fb.block_params(entry)[0];
        let val = fb.block_params(entry)[1];
        let out = if is_cas {
            fb.ins().atomic_cas(MemFlagsData::trusted(), addr, val, val)
        } else {
            fb.ins().atomic_rmw(
                types::I8,
                MemFlagsData::trusted(),
                AtomicRmwOp::Add,
                addr,
                val,
            )
        };
        fb.ins().return_(&[out]);
        fb.finalize(Ppc64BeTarget::frontend_config());

        let target = Ppc64BeTarget::new(false, Ppc64Abi::ElfV1, true)?;
        let res = compile_clif_to_ppc64(&mut ctx, &target);
        assert!(
            res.is_err(),
            "sub-word I8 atomic (is_cas={is_cas}) must return an error instead of emitting 32-bit lwarx"
        );
    }
    Ok(())
}

#[test]
fn test_vconst_big_endian_lane_bytes_after_egraph_splat_folding() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I16X8));
    sig.params.push(AbiParam::new(types::I32X4));
    sig.params.push(AbiParam::new(types::F32X4));
    sig.params.push(AbiParam::new(types::I64X2));
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 17);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let vec_h = fb.block_params(entry)[0];
    let vec_w = fb.block_params(entry)[1];
    let vec_float = fb.block_params(entry)[2];
    let vec_d = fb.block_params(entry)[3];

    let half_imm = fb.ins().iconst(types::I16, 0x00FF);
    let half_splat = fb.ins().splat(types::I16X8, half_imm);
    let half_out = fb.ins().band(vec_h, half_splat);

    let word_imm = fb.ins().iconst(types::I32, 1);
    let word_splat = fb.ins().splat(types::I32X4, word_imm);
    let word_out = fb.ins().band(vec_w, word_splat);

    let float_imm = fb.ins().f32const(1.0);
    let float_splat = fb.ins().splat(types::F32X4, float_imm);
    let float_out = fb.ins().fadd(vec_float, float_splat);

    let dword_imm = fb.ins().iconst(types::I64, 0x0102_0304_0506_0708);
    let dword_splat = fb.ins().splat(types::I64X2, dword_imm);
    let dword_out = fb.ins().iadd(vec_d, dword_splat);

    let lane_h = fb.ins().extractlane(half_out, 0);
    let ext_h = fb.ins().uextend(types::I64, lane_h);
    let lane_w = fb.ins().extractlane(word_out, 0);
    let ext_w = fb.ins().uextend(types::I64, lane_w);
    let lane_float = fb.ins().extractlane(float_out, 0);
    let float_bits = fb
        .ins()
        .bitcast(types::I32, MemFlagsData::new(), lane_float);
    let ext_float = fb.ins().uextend(types::I64, float_bits);
    let lane_d = fb.ins().extractlane(dword_out, 0);
    let acc = fb.ins().bxor(ext_h, ext_w);
    let acc = fb.ins().bxor(acc, ext_float);
    let acc = fb.ins().bxor(acc, lane_d);
    fb.ins().return_(&[acc]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    let target = Ppc64BeTarget::new(true, Ppc64Abi::ElfV1, true)?;
    let compiled = compile_clif_to_ppc64(&mut ctx, &target)?;
    assert_all_isa_202(&compiled.code, compiled.code_len);
    let pool = &compiled.code[compiled.code_len..];

    let half_expected = [
        0x00u8, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00,
        0xFF,
    ];
    let word_expected = [
        0x00u8, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x01,
    ];
    let float_expected = [
        0x3Fu8, 0x80, 0x00, 0x00, 0x3F, 0x80, 0x00, 0x00, 0x3F, 0x80, 0x00, 0x00, 0x3F, 0x80, 0x00,
        0x00,
    ];
    let dword_expected = [
        0x01u8, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
        0x08,
    ];
    for (label, expected) in [
        ("i16x8(0x00FF)", half_expected),
        ("i32x4(1)", word_expected),
        ("f32x4(1.0)", float_expected),
        ("i64x2(0x0102030405060708)", dword_expected),
    ] {
        assert!(
            pool.windows(16).any(|w| w == expected),
            "expected big-endian constant pool bytes for {label} in {pool:02X?}"
        );
    }
    Ok(())
}

#[test]
fn test_fcvt_from_narrow_i8_i16_after_egraph_extension_elision() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I8));
    sig.params.push(AbiParam::new(types::I16));
    sig.returns.push(AbiParam::new(types::F64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 18);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let x32 = fb.block_params(entry)[0];
    let raw_i8 = fb.block_params(entry)[1];
    let raw_i16 = fb.block_params(entry)[2];

    // JVM `i2b; i2d` and `i2s; i2f` patterns: egraph strips `sextend` feeding `fcvt_from_sint`.
    let b = fb.ins().ireduce(types::I8, x32);
    let b_ext = fb.ins().sextend(types::I32, b);
    let d1 = fb.ins().fcvt_from_sint(types::F64, b_ext);

    let s = fb.ins().ireduce(types::I16, x32);
    let s_ext = fb.ins().sextend(types::I32, s);
    let f1 = fb.ins().fcvt_from_sint(types::F32, s_ext);
    let d2 = fb.ins().fpromote(types::F64, f1);

    // Unsigned `I8` / `I16` conversions.
    let u8_ext = fb.ins().uextend(types::I32, raw_i8);
    let d3 = fb.ins().fcvt_from_uint(types::F64, u8_ext);
    let u16_ext = fb.ins().uextend(types::I32, raw_i16);
    let d4 = fb.ins().fcvt_from_uint(types::F64, u16_ext);

    let sum = fb.ins().fadd(d1, d2);
    let sum = fb.ins().fadd(sum, d3);
    let sum = fb.ins().fadd(sum, d4);
    fb.ins().return_(&[sum]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    let target = Ppc64BeTarget::new(true, Ppc64Abi::ElfV1, true)?;
    let compiled = compile_clif_to_ppc64(&mut ctx, &target)?;
    assert_all_isa_202(&compiled.code, compiled.code_len);
    let words = decode_words(&compiled.code, compiled.code_len);

    // Must emit `extsb` (xo=954) for signed `I8` and `extsh` (xo=922) for signed `I16`!
    assert!(
        words
            .iter()
            .any(|&w| (w >> 26) == 31 && ((w >> 1) & 0x3FF) == 954),
        "expected extsb for egraph-folded i2b -> fcvt_from_sint"
    );
    assert!(
        words
            .iter()
            .any(|&w| (w >> 26) == 31 && ((w >> 1) & 0x3FF) == 922),
        "expected extsh for egraph-folded i2s -> fcvt_from_sint"
    );
    Ok(())
}

#[test]
fn test_bswap_load_does_not_cross_atomic_or_volatile_barriers() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I64)); // data_ptr
    sig.params.push(AbiParam::new(types::I64)); // flag_ptr
    sig.returns.push(AbiParam::new(types::I32));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 19);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let data_ptr = fb.block_params(entry)[0];
    let flag_ptr = fb.block_params(entry)[1];

    // 1. Plain load separated from `bswap` by an `atomic_load` barrier must NOT sink across it.
    let v1 = fb
        .ins()
        .load(types::I32, MemFlagsData::trusted(), data_ptr, 0);
    let flag = fb
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), flag_ptr);
    let sw1 = fb.ins().bswap(v1);

    // 2. Volatile load must NOT be fused/moved into `bswap`.
    let v2 = fb.ins().load(
        types::I32,
        MemFlagsData::trusted().with_volatile(true),
        data_ptr,
        4,
    );
    let sw2 = fb.ins().bswap(v2);

    let acc = fb.ins().iadd(sw1, flag);
    let acc = fb.ins().iadd(acc, sw2);
    fb.ins().return_(&[acc]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    let target = Ppc64BeTarget::new(false, Ppc64Abi::ElfV1, true)?;
    let compiled = compile_clif_to_ppc64(&mut ctx, &target)?;
    assert_all_isa_202(&compiled.code, compiled.code_len);
    let words = decode_words(&compiled.code, compiled.code_len);
    // Neither load may fuse to `lwbrx` (op=31, xo=534).
    assert!(
        !words
            .iter()
            .any(|&w| (w >> 26) == 31 && ((w >> 1) & 0x3FF) == 534),
        "bswap must not fuse across atomic_load or volatile load"
    );
    Ok(())
}

#[test]
fn test_scalar_bitselect_and_f32_snan_const_preservation() -> Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I64)); // mask
    sig.params.push(AbiParam::new(types::I64)); // a
    sig.params.push(AbiParam::new(types::I64)); // b
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 20);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let mask = fb.block_params(entry)[0];
    let lhs = fb.block_params(entry)[1];
    let rhs = fb.block_params(entry)[2];

    let sel64 = fb.ins().bitselect(mask, lhs, rhs);
    let snan = fb
        .ins()
        .f32const(cranelift::codegen::ir::immediates::Ieee32::with_bits(
            0x7F80_0001,
        ));
    let snan_bits = fb.ins().bitcast(types::I32, MemFlagsData::new(), snan);
    let snan_64 = fb.ins().uextend(types::I64, snan_bits);
    let out = fb.ins().iadd(sel64, snan_64);
    fb.ins().return_(&[out]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    let target = Ppc64BeTarget::new(false, Ppc64Abi::ElfV1, true)?;
    let compiled = compile_clif_to_ppc64(&mut ctx, &target)?;
    assert_all_isa_202(&compiled.code, compiled.code_len);
    let words = decode_words(&compiled.code, compiled.code_len);
    let pool = &compiled.code[compiled.code_len..];

    // Raw sNaN bits `0x7F80_0001` must appear un-quieted in the 4-byte constant pool.
    assert!(
        pool.windows(4).any(|w| w == [0x7F, 0x80, 0x00, 0x01]),
        "expected un-quieted f32 sNaN 0x7F80_0001 in const4_pool, got {pool:02X?}"
    );
    // Loaded via `lfs` (primary opcode 48), without `frsp` (op=63, xo=12).
    assert!(
        words.iter().any(|&w| (w >> 26) == 48),
        "expected lfs for f32 constant"
    );
    assert!(
        !words
            .iter()
            .any(|&w| (w >> 26) == 63 && ((w >> 1) & 0x3FF) == 12),
        "f32 constant load must not run frsp"
    );
    Ok(())
}

#[test]
fn test_egraph_cond_trap_trapz_trapnz() -> Result<()> {
    // `brif` targeting a `trap`-only block is rewritten by Cranelift `egraph_pass`
    // (`simplify_skeleton`) into `InstructionData::CondTrap` (`trapz` / `trapnz`).
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32)); // cond32
    sig.params.push(AbiParam::new(types::I64)); // cond64
    sig.params.push(AbiParam::new(types::I64)); // first_i64
    sig.params.push(AbiParam::new(types::I32X4)); // vec_arg
    sig.params.push(AbiParam::new(types::I64)); // second_i64
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = cranelift::codegen::Context::new();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, 21);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry = fb.create_block();
    let trap_blk1 = fb.create_block();
    let mid = fb.create_block();
    let trap_blk2 = fb.create_block();
    let ok_blk = fb.create_block();
    fb.append_block_params_for_function_params(entry);

    fb.switch_to_block(entry);
    fb.seal_block(entry);
    let cond32 = fb.block_params(entry)[0];
    let cond64 = fb.block_params(entry)[1];
    let first_i64 = fb.block_params(entry)[2];
    let vec_arg = fb.block_params(entry)[3];
    let second_i64 = fb.block_params(entry)[4];

    // `brif(cond32, trap_blk1, mid)` -> egraph synthesizes `trapnz cond32; jump mid`.
    fb.ins().brif(cond32, trap_blk1, &[], mid, &[]);

    fb.switch_to_block(trap_blk1);
    fb.seal_block(trap_blk1);
    fb.ins()
        .trap(cranelift::codegen::ir::TrapCode::unwrap_user(1));

    fb.switch_to_block(mid);
    fb.seal_block(mid);
    // `brif(cond64, ok_blk, trap_blk2)` -> egraph synthesizes `trapz cond64; jump ok_blk`.
    fb.ins().brif(cond64, ok_blk, &[], trap_blk2, &[]);

    fb.switch_to_block(trap_blk2);
    fb.seal_block(trap_blk2);
    fb.ins()
        .trap(cranelift::codegen::ir::TrapCode::unwrap_user(2));

    fb.switch_to_block(ok_blk);
    fb.seal_block(ok_blk);
    let lane0 = fb.ins().extractlane(vec_arg, 0);
    let lane0_64 = fb.ins().uextend(types::I64, lane0);
    let sum = fb.ins().iadd(first_i64, second_i64);
    let sum = fb.ins().iadd(sum, lane0_64);
    fb.ins().return_(&[sum]);
    fb.finalize(Ppc64BeTarget::frontend_config());

    for tier2 in [false, true] {
        let mut local_ctx = cranelift::codegen::Context::for_function(ctx.func.clone());
        let target = Ppc64BeTarget::new(tier2, Ppc64Abi::ElfV1, true)?;
        let compiled = compile_clif_to_ppc64(&mut local_ctx, &target)?;
        assert_all_isa_202(&compiled.code, compiled.code_len);
        let words = decode_words(&compiled.code, compiled.code_len);
        // Must emit at least 2 `tw 31, r0, r0` (`0x7FE0_0008`) hardware trap instructions.
        let trap_count = words.iter().filter(|&&w| w == 0x7FE0_0008).count();
        assert!(
            trap_count >= 2,
            "expected >=2 trap words for CondTrap (tier2={tier2}), got {trap_count}"
        );
    }
    Ok(())
}

#[test]
fn test_mixed_vector_abi_param_slots() -> Result<()> {
    // Verify mixed `(i64, v128, i64)` ABI slot alignment: arg0 in `r3` (slot 0), `v128` in
    // `v2` (aligns to slots 2..3), arg2 in `r7` (slot 4).
    let mut mixed_sig = Signature::new(CallConv::SystemV);
    mixed_sig.params.push(AbiParam::new(types::I64));
    mixed_sig.params.push(AbiParam::new(types::I32X4));
    mixed_sig.params.push(AbiParam::new(types::I64));
    mixed_sig.returns.push(AbiParam::new(types::I64));
    let mut mixed_ctx = cranelift::codegen::Context::new();
    mixed_ctx.func.signature = mixed_sig;
    mixed_ctx.func.name = UserFuncName::user(0, 22);
    let mut m_fb_ctx = FunctionBuilderContext::new();
    let mut m_fb = FunctionBuilder::new(&mut mixed_ctx.func, &mut m_fb_ctx);
    let m_entry = m_fb.create_block();
    m_fb.append_block_params_for_function_params(m_entry);
    m_fb.switch_to_block(m_entry);
    m_fb.seal_block(m_entry);
    let first_arg = m_fb.block_params(m_entry)[0];
    let third_arg = m_fb.block_params(m_entry)[2];
    let msum = m_fb.ins().iadd(first_arg, third_arg);
    m_fb.ins().return_(&[msum]);
    m_fb.finalize(Ppc64BeTarget::frontend_config());

    for tier2 in [false, true] {
        let mut local_ctx = cranelift::codegen::Context::for_function(mixed_ctx.func.clone());
        let mixed_target = Ppc64BeTarget::new(tier2, Ppc64Abi::ElfV1, true)?;
        let mixed_compiled = compile_clif_to_ppc64(&mut local_ctx, &mixed_target)?;
        assert_all_isa_202(&mixed_compiled.code, mixed_compiled.code_len);
        let mixed_words = decode_words(&mixed_compiled.code, mixed_compiled.code_len);
        // Track register moves (`or ra, rs, rs`) and verify the `add` consumes original `r3` and
        // `r7` (NOT `r4`/`r5`/`r6`, which are skipped by the 16-byte-aligned `v128` slot).
        let mut origin: [u32; 32] = std::array::from_fn(|i| u32::try_from(i).unwrap_or(0));
        let mut found_add_r3_r7 = false;
        for &w in &mixed_words {
            if (w >> 26) == 31 {
                let xo = (w >> 1) & 0x3FF;
                if xo == 444 {
                    let rs = (w >> 21) & 31;
                    let ra = (w >> 16) & 31;
                    let rb = (w >> 11) & 31;
                    if rs == rb {
                        origin[ra as usize] = origin[rs as usize];
                    }
                } else if xo == 266 {
                    let ra = (w >> 16) & 31;
                    let rb = (w >> 11) & 31;
                    let src_a = origin[ra as usize];
                    let src_b = origin[rb as usize];
                    if (src_a == 3 && src_b == 7) || (src_a == 7 && src_b == 3) {
                        found_add_r3_r7 = true;
                    }
                }
            }
        }
        assert!(
            found_add_r3_r7,
            "expected add consuming r3 and r7 for (i64, v128, i64) (tier2={tier2}), got {mixed_words:08X?}"
        );
    }
    Ok(())
}
