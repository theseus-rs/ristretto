//! Unit tests for the `PlayStation` 2 MIPS32 O32 LE / R5900 JIT backend.

#![expect(
    clippy::indexing_slicing,
    reason = "unit tests index fixed block parameter slices directly"
)]

use super::encode::{CodeSink, is_strict_r5900_insn};
use super::regs::Gpr;
use super::schedule::analyze_ee_machine_code;
use super::{Mips32Target, MipsBuiltin, compile_clif_to_mips};
use crate::fast::{FastCompiler, FlatHeapAbi};
use cranelift::codegen;
use cranelift::codegen::ir::{AbiParam, Signature, types};
use cranelift::codegen::isa::CallConv;
use cranelift::frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift::prelude::{InstBuilder, IntCC};
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassFile, ConstantPool, Method, MethodAccessFlags};

fn test_heap_abi() -> FlatHeapAbi {
    FlatHeapAbi {
        header_size: 16,
        mark_word_offset: 0,
        type_id_offset: 8,
        aux_offset: 12,
        block_mask: 0xFFFF,
        obj_start_bitmap_offset: 64,
        mark_bitmap_offset: 1088,
        inline_cards_offset: 0,
        max_immix_object_size: 8192,
        card_shift: 9,
        card_dirty: 1,
        arena_always_contiguous: false,
        type_id_boolean_array: 1,
        type_id_byte_array: 2,
        type_id_char_array: 3,
        type_id_short_array: 4,
        type_id_int_array: 5,
        type_id_long_array: 6,
        type_id_float_array: 7,
        type_id_double_array: 8,
    }
}

#[test]
fn test_r5900_strict_instruction_validator() {
    let mut sink = CodeSink::new();
    sink.nop();
    sink.addu(Gpr::V0, Gpr::A0, Gpr::A1);
    sink.subu(Gpr::V1, Gpr::A2, Gpr::A3);
    sink.mult(Gpr::A0, Gpr::A1);
    sink.mflo(Gpr::V0);
    sink.movn(Gpr::V0, Gpr::A0, Gpr::A1);
    sink.movz(Gpr::V1, Gpr::A2, Gpr::A3);
    sink.lw(Gpr::V0, 16, Gpr::SP);
    sink.lwl(Gpr::V0, 19, Gpr::SP);
    sink.lwr(Gpr::V0, 16, Gpr::SP);
    sink.sw(Gpr::V0, 16, Gpr::SP);
    sink.swl(Gpr::V0, 19, Gpr::SP);
    sink.swr(Gpr::V0, 16, Gpr::SP);
    sink.ll(Gpr::T8, 0, Gpr::A0);
    sink.sc(Gpr::AT, 0, Gpr::A0);
    sink.sync();
    sink.jalr(Gpr::T9);
    sink.jr(Gpr::RA);
    let bytes = sink.into_bytes();
    let (chunks, _) = bytes.as_chunks::<4>();
    for &chunk in chunks {
        let word = u32::from_le_bytes(chunk);
        assert!(
            is_strict_r5900_insn(word),
            "expected legal R5900 word 0x{word:08x}"
        );
    }

    // Forbidden MIPS32/r2/COP1 instructions must be rejected:
    // MIPS32 SPECIAL2 `mul $v0, $a0, $a1` (0x70851002 — collides with R5900 MMI!)
    assert!(!is_strict_r5900_insn(0x7085_1002));
    // MIPS32r2 SPECIAL3 `seb $v0, $a0` (0x7C041420 — collides with R5900 SQ!)
    assert!(!is_strict_r5900_insn(0x7C04_1420));
    // MIPS32r2 `rotr $v0, $a0, 4` (srl with rs=1: 0x00241102)
    assert!(!is_strict_r5900_insn(0x0024_1102));
    // MIPS32r2 `rotrv $v0, $a0, $a1` (srlv with sa=1: 0x00A41046)
    assert!(!is_strict_r5900_insn(0x00A4_1046));
    // COP1 `add.d $f0, $f2, $f4` (0x46241000)
    assert!(!is_strict_r5900_insn(0x4624_1000));
}

#[test]
fn test_compile_64bit_loop_and_r5900_short_loop_safety() -> crate::Result<()> {
    // Build a tight 64-bit accumulator loop in CLIF and compile via `compile_clif_to_mips`.
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32)); // count
    sig.returns.push(AbiParam::new(types::I64)); // sum

    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let entry = b.create_block();
        let loop_blk = b.create_block();
        let exit_blk = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.append_block_param(loop_blk, types::I32);
        b.append_block_param(loop_blk, types::I64);
        b.append_block_param(exit_blk, types::I64);

        b.switch_to_block(entry);
        let n = b.block_params(entry)[0];
        let z0 = b.ins().iconst(types::I32, 0);
        let z64 = b.ins().iconst(types::I64, 0);
        b.ins().jump(loop_blk, &[z0.into(), z64.into()]);

        b.switch_to_block(loop_blk);
        let i = b.block_params(loop_blk)[0];
        let acc = b.block_params(loop_blk)[1];
        let i64v = b.ins().sextend(types::I64, i);
        let next_acc = b.ins().iadd(acc, i64v);
        let next_i = b.ins().iadd_imm_s(i, 1);
        let cond = b.ins().icmp(IntCC::SignedLessThan, next_i, n);
        b.ins().brif(
            cond,
            loop_blk,
            &[next_i.into(), next_acc.into()],
            exit_blk,
            &[next_acc.into()],
        );

        b.switch_to_block(exit_blk);
        let ret = b.block_params(exit_blk)[0];
        b.ins().return_(&[ret]);
        b.seal_all_blocks();
        let target_cfg = Mips32Target::frontend_config();
        b.finalize(target_cfg);
    }

    let target = Mips32Target::new(true)?;
    let compiled = compile_clif_to_mips(&mut ctx, &target)?;
    assert!(compiled.code_len > 0);
    assert_eq!(compiled.ee_stats.illegal_insns, 0);
    assert_eq!(compiled.ee_stats.short_loop_hazards, 0);

    let reaudit = analyze_ee_machine_code(&compiled.code, compiled.code_len);
    assert_eq!(reaudit.illegal_insns, 0);
    assert_eq!(reaudit.short_loop_hazards, 0);
    Ok(())
}

#[test]
fn test_fast_compiler_mips_real_bytecode_and_softfloat() -> crate::Result<()> {
    let mut cp = ConstantPool::default();
    let this_idx = cp.add_class("TestMips")?;
    let name_idx = cp.add_utf8("compute")?;
    let desc_idx = cp.add_utf8("(IID)D")?;
    let code_name = cp.add_utf8("Code")?;

    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 6,
            max_locals: 6,
            code: vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Iadd,
                Instruction::I2d,
                Instruction::Dload_2,
                Instruction::Dmul,
                Instruction::Dreturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let class_file = ClassFile {
        constant_pool: cp,
        this_class: this_idx,
        methods: vec![method.clone()],
        ..ClassFile::default()
    };

    let (compiled, _, _, _) = FastCompiler::compile_mips_code_with_inliner(
        &class_file,
        &method,
        0x1000,
        0x2000,
        test_heap_abi(),
        &crate::fast::compiler::NoInline,
    )?;
    assert!(compiled.code_len > 0);
    assert_eq!(compiled.ee_stats.illegal_insns, 0);
    assert_eq!(compiled.ee_stats.short_loop_hazards, 0);
    // Must emit pure soft-float `I32ToF64` and `F64Mul` builtins (zero COP1!).
    assert!(compiled.relocs.iter().any(|r| matches!(
        r.kind,
        super::MipsRelocKind::BuiltinAddr32 {
            builtin: MipsBuiltin::F64Mul
        }
    )));
    Ok(())
}

#[test]
fn test_fastalloc_non_rpo_catch_handler_and_trampoline() -> crate::Result<()> {
    // Reproduces the exact CFG shape of Java `try`/`catch`: `handler_blk` (block param `exc`)
    // is laid out in `Function.layout` BEFORE `dispatch_blk` that defines and passes `exc`, plus
    // a critical-edge trampoline from `entry` directly to `handler_blk`.
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I32));

    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let entry = b.create_block();
        let handler = b.create_block(); // Created BEFORE `dispatch` (non-RPO layout order!)
        let dispatch = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.append_block_param(handler, types::I32);

        b.switch_to_block(entry);
        let cond = b.block_params(entry)[0];
        let x = b.block_params(entry)[1];
        b.ins().brif(
            cond,
            handler,
            &[codegen::ir::BlockArg::Value(x)],
            dispatch,
            &[],
        );

        b.switch_to_block(handler);
        let exc = b.block_params(handler)[0];
        let out = b.ins().iadd_imm_s(exc, 7);
        b.ins().return_(&[out]);

        b.switch_to_block(dispatch);
        let computed = b.ins().imul_imm_s(x, 3);
        b.ins()
            .jump(handler, &[codegen::ir::BlockArg::Value(computed)]);

        b.seal_all_blocks();
        b.finalize(Mips32Target::frontend_config());
    }

    // Verify `MipsVCode::canonicalize_rpo` enforces strict RPO for every non-backedge edge
    // (including critical-edge trampolines) so `regalloc2::Algorithm::Fastalloc` never drops spills.
    let vcode = super::lower::lower_clif_to_vcode(&ctx.func)?;
    for (b_idx, blk) in vcode.blocks.iter().enumerate() {
        for &succ in &blk.succs {
            assert!(
                b_idx < succ.index(),
                "acyclic CFG must satisfy strict RPO: pred {b_idx} >= succ {}",
                succ.index()
            );
        }
    }

    for is_tier2 in [false, true] {
        let mut c = codegen::Context::new();
        c.func = ctx.func.clone();
        let target = Mips32Target::new(is_tier2)?;
        let compiled = compile_clif_to_mips(&mut c, &target)?;
        assert!(compiled.code_len > 0);
        assert_eq!(compiled.ee_stats.illegal_insns, 0);
        assert_eq!(compiled.ee_stats.short_loop_hazards, 0);
    }
    Ok(())
}

#[test]
fn test_smulhi_umulhi_and_bmask() -> crate::Result<()> {
    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I64));
    sig.returns.push(AbiParam::new(types::I64));

    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let a32 = b.block_params(entry)[0];
        let a64 = b.block_params(entry)[1];
        let c32 = b.ins().iconst(types::I32, 0x5555_5556);
        let sh32 = b.ins().smulhi(a32, c32);
        let uh32 = b.ins().umulhi(a32, c32);
        let bm32 = b.ins().bmask(types::I32, sh32);
        let mix32 = b.ins().bxor(uh32, bm32);
        let ext = b.ins().sextend(types::I64, mix32);
        let c64 = b.ins().iconst(types::I64, 0x2AAA_AAAA_AAAA_AAAB);
        let sh64 = b.ins().smulhi(a64, c64);
        let uh64 = b.ins().umulhi(a64, c64);
        let bm64 = b.ins().bmask(types::I64, sh64);
        let res = b.ins().bxor(ext, uh64);
        let res = b.ins().bxor(res, bm64);
        b.ins().return_(&[res]);
        b.seal_all_blocks();
        b.finalize(Mips32Target::frontend_config());
    }

    let target = Mips32Target::new(true)?;
    let compiled = compile_clif_to_mips(&mut ctx, &target)?;
    assert_eq!(compiled.ee_stats.illegal_insns, 0);
    assert!(compiled.relocs.iter().any(|r| matches!(
        r.kind,
        super::MipsRelocKind::BuiltinAddr32 {
            builtin: MipsBuiltin::Smulhi64
        }
    )));
    assert!(compiled.relocs.iter().any(|r| matches!(
        r.kind,
        super::MipsRelocKind::BuiltinAddr32 {
            builtin: MipsBuiltin::Umulhi64
        }
    )));
    Ok(())
}

#[test]
fn test_subword_atomic_rmw_no_mem_in_llsc() -> crate::Result<()> {
    use cranelift::codegen::ir::{AtomicRmwOp, MemFlagsData};

    for ty in [types::I8, types::I16] {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.params.push(AbiParam::new(ty));
        sig.returns.push(AbiParam::new(ty));

        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let addr = b.block_params(entry)[0];
            let val = b.block_params(entry)[1];
            let old = b
                .ins()
                .atomic_rmw(ty, MemFlagsData::trusted(), AtomicRmwOp::Add, addr, val);
            b.ins().return_(&[old]);
            b.seal_all_blocks();
            b.finalize(Mips32Target::frontend_config());
        }

        for is_tier2 in [false, true] {
            let mut c = codegen::Context::new();
            c.func = ctx.func.clone();
            let target = Mips32Target::new(is_tier2)?;
            let compiled = compile_clif_to_mips(&mut c, &target)?;
            assert_eq!(compiled.ee_stats.illegal_insns, 0);
            assert_eq!(compiled.ee_stats.short_loop_hazards, 0);

            let words: Vec<u32> = compiled.code[..compiled.code_len]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect();
            let ll_idx = words
                .iter()
                .position(|&w| ((w >> 26) & 0x3F) == 0x30)
                .expect("expected ll instruction");
            let sc_idx = words
                .iter()
                .position(|&w| ((w >> 26) & 0x3F) == 0x38)
                .expect("expected sc instruction");
            assert!(ll_idx < sc_idx);
            for &w in &words[ll_idx + 1..sc_idx] {
                let op = (w >> 26) & 0x3F;
                assert!(
                    !(0x20..=0x2F).contains(&op),
                    "forbidden load/store opcode 0x{op:02x} (word 0x{w:08x}) between ll and sc"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn test_o32_call_argument_extension() -> crate::Result<()> {
    use cranelift::codegen::ir::{ArgumentExtension, ExtFuncData, ExternalName, UserExternalName};

    let mut sig = Signature::new(CallConv::SystemV);
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(types::I32));
    sig.returns.push(AbiParam::new(types::I32));

    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig;
    let mut callee_sig = Signature::new(CallConv::SystemV);
    let mut s8_param = AbiParam::new(types::I8);
    s8_param.extension = ArgumentExtension::Sext;
    callee_sig.params.push(s8_param);
    let mut u16_param = AbiParam::new(types::I16);
    u16_param.extension = ArgumentExtension::Uext;
    callee_sig.params.push(u16_param);
    callee_sig.returns.push(AbiParam::new(types::I32));
    let sig_ref = ctx.func.import_signature(callee_sig);
    let uref = ctx
        .func
        .declare_imported_user_function(UserExternalName::new(0, 0));
    let func_ref = ctx.func.import_function(ExtFuncData {
        name: ExternalName::User(uref),
        signature: sig_ref,
        colocated: false,
        patchable: false,
    });

    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let fn_ptr = b.block_params(entry)[0];
        let a = b.block_params(entry)[1];
        let c = b.block_params(entry)[2];
        let a8 = b.ins().ireduce(types::I8, a);
        let c16 = b.ins().ireduce(types::I16, c);
        let r1 = b.ins().call(func_ref, &[a8, c16]);
        let r1v = b.inst_results(r1)[0];
        let r2 = b.ins().call_indirect(sig_ref, fn_ptr, &[a8, c16]);
        let r2v = b.inst_results(r2)[0];
        let sum = b.ins().iadd(r1v, r2v);
        b.ins().return_(&[sum]);
        b.seal_all_blocks();
        b.finalize(Mips32Target::frontend_config());
    }

    let target = Mips32Target::new(true)?;
    let compiled = compile_clif_to_mips(&mut ctx, &target)?;
    assert_eq!(compiled.ee_stats.illegal_insns, 0);
    assert_eq!(compiled.ee_stats.short_loop_hazards, 0);
    let words: Vec<u32> = compiled.code[..compiled.code_len]
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    let has_sext8 = words
        .iter()
        .any(|&w| (w >> 26) == 0 && (w & 0x3F) == 0x03 && ((w >> 6) & 0x1F) == 24);
    let has_uext16 = words
        .iter()
        .any(|&w| ((w >> 26) & 0x3F) == 0x0C && (w & 0xFFFF) == 0xFFFF);
    assert!(has_sext8, "expected Sext8 normalization before O32 call");
    assert!(has_uext16, "expected Uext16 normalization before O32 call");
    Ok(())
}

#[test]
fn mips_single_block_self_loop_populates_preds() {
    use super::vcode::{BlockInfo, MipsInst, MipsVCode};
    use regalloc2::Block;

    let mut vcode = MipsVCode::new();
    let b0 = Block::new(0);
    vcode.push_inst(b0, MipsInst::Jump { target: b0 }, &[]);
    vcode.blocks.push(BlockInfo {
        inst_start: 0,
        inst_end: 1,
        params: Vec::new(),
        succs: vec![b0],
        preds: Vec::new(),
        is_cold: false,
    });
    vcode.branch_args.push(vec![Vec::new()]);
    vcode.canonicalize_rpo();
    assert_eq!(vcode.blocks[0].preds, vec![b0]);
}

fn sim_mips_step(w: u32, regs: &mut [u32; 32], stack: &mut [u32]) {
    let op = (w >> 26) & 0x3F;
    let rs = ((w >> 21) & 0x1F) as usize;
    let rt = ((w >> 16) & 0x1F) as usize;
    let rd = ((w >> 11) & 0x1F) as usize;
    let funct = w & 0x3F;
    let imm_u = w & 0xFFFF;
    let imm_s = i32::from(imm_u as i16);
    match op {
        0x00 => match funct {
            0x21 => regs[rd] = regs[rs].wrapping_add(regs[rt]), // addu
            0x25 => regs[rd] = regs[rs] | regs[rt],             // or
            0x00 if w == 0 => {}                                // nop
            other => panic!("unexpected R-type funct 0x{other:02x} (0x{w:08x})"),
        },
        0x09 => regs[rt] = regs[rs].wrapping_add(imm_s.cast_unsigned()), // addiu
        0x0D => regs[rt] = regs[rs] | imm_u,                             // ori
        0x0F => regs[rt] = imm_u << 16,                                  // lui
        0x23 => {
            let addr = regs[rs].wrapping_add(imm_s.cast_unsigned()) as usize;
            regs[rt] = stack[addr / 4];
        }
        0x2B => {
            let addr = regs[rs].wrapping_add(imm_s.cast_unsigned()) as usize;
            stack[addr / 4] = regs[rt];
        }
        other => panic!("unexpected opcode 0x{other:02x} (0x{w:08x})"),
    }
    regs[0] = 0;
}

#[test]
fn mips_entry_params_single_argdef_and_permutation_no_clobber() -> crate::Result<()> {
    use super::lower::lower_clif_to_vcode;
    use super::vcode::MipsInst;
    use cranelift::codegen::ir::{ExtFuncData, ExternalName, UserExternalName};
    use regalloc2::Function as _;

    // f(a0, a1, a2, a3) -> call(a1, a0, a3, a2)
    let mut sig = Signature::new(CallConv::SystemV);
    for _ in 0..4 {
        sig.params.push(AbiParam::new(types::I32));
    }
    sig.returns.push(AbiParam::new(types::I32));

    let mut ctx = codegen::Context::new();
    ctx.func.signature = sig.clone();
    let sig_ref = ctx.func.import_signature(sig);
    let uref = ctx
        .func
        .declare_imported_user_function(UserExternalName::new(0, 0));
    let func_ref = ctx.func.import_function(ExtFuncData {
        name: ExternalName::User(uref),
        signature: sig_ref,
        colocated: false,
        patchable: false,
    });

    let mut fb_ctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let &[a0, a1, a2, a3] = b.block_params(entry) else {
            panic!("expected 4 entry parameters");
        };
        let call = b.ins().call(func_ref, &[a1, a0, a3, a2]);
        let rv = b.inst_results(call)[0];
        b.ins().return_(&[rv]);
        b.seal_all_blocks();
        b.finalize(Mips32Target::frontend_config());
    }

    // 1. Lowering must emit a single `ArgDef` at Inst 0 defining all 4 `$a0..$a3` simultaneously.
    let vcode = lower_clif_to_vcode(&ctx.func)?;
    let arg_defs: Vec<usize> = vcode
        .insts
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| matches!(inst, MipsInst::ArgDef).then_some(i))
        .collect();
    assert_eq!(arg_defs, vec![0], "expected exactly one ArgDef at inst 0");
    assert_eq!(
        vcode.inst_operands(regalloc2::Inst::new(0)).len(),
        4,
        "ArgDef must define all four incoming $a0..$a3 registers simultaneously"
    );

    // 2. Simulate the emitted prologue + argument permutation up to `jalr` under both
    //    Fastalloc (`is_tier2 = false`) and Ion (`is_tier2 = true`) and verify exact permutation.
    for is_tier2 in [false, true] {
        let mut c = codegen::Context::new();
        c.func = ctx.func.clone();
        let target = Mips32Target::new(is_tier2)?;
        let compiled = compile_clif_to_mips(&mut c, &target)?;
        assert_eq!(compiled.ee_stats.illegal_insns, 0);
        assert_eq!(compiled.ee_stats.short_loop_hazards, 0);

        let words: Vec<u32> = compiled.code[..compiled.code_len]
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();

        let mut regs = [0u32; 32];
        regs[4] = 0x1111_0001; // $a0
        regs[5] = 0x2222_0002; // $a1
        regs[6] = 0x3333_0003; // $a2
        regs[7] = 0x4444_0004; // $a3
        regs[29] = 4096; // $sp
        let mut stack = vec![0u32; 2048];
        let mut hit_jalr = false;

        let mut pc = 0usize;
        while pc < words.len() {
            let w = words[pc];
            let op = (w >> 26) & 0x3F;
            let funct = w & 0x3F;
            if op == 0 && funct == 0x09 {
                // Execute branch delay slot of `jalr` before checking call arguments.
                sim_mips_step(words[pc + 1], &mut regs, &mut stack);
                hit_jalr = true;
                break;
            }
            sim_mips_step(w, &mut regs, &mut stack);
            pc += 1;
        }
        assert!(hit_jalr, "expected jalr call (is_tier2={is_tier2})");
        assert_eq!(
            (regs[4], regs[5], regs[6], regs[7]),
            (0x2222_0002, 0x1111_0001, 0x4444_0004, 0x3333_0003),
            "4-way argument permutation clobbered under is_tier2={is_tier2}"
        );
    }
    Ok(())
}

#[test]
fn mips_cond_trap_egraph_simplify_skeleton() -> crate::Result<()> {
    use cranelift::codegen::ir::TrapCode;

    // Exercise Cranelift `egraph_pass` `simplify_skeleton`: `brif cond, trap_blk, ok_blk`
    // (and reversed) rewrites to `InstructionData::CondTrap` (`trapnz` / `trapz`).
    for trap_on_nonzero in [true, false] {
        for is_tier2 in [false, true] {
            let mut sig = Signature::new(CallConv::SystemV);
            sig.params.push(AbiParam::new(types::I32));
            sig.returns.push(AbiParam::new(types::I32));

            let mut ctx = codegen::Context::new();
            ctx.func.signature = sig;
            let mut fb_ctx = FunctionBuilderContext::new();
            {
                let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
                let entry = b.create_block();
                let trap_blk = b.create_block();
                let ok_blk = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.switch_to_block(entry);
                let x = b.block_params(entry)[0];
                let cond = b.ins().icmp_imm_s(IntCC::Equal, x, 0);
                if trap_on_nonzero {
                    b.ins().brif(cond, trap_blk, &[], ok_blk, &[]);
                } else {
                    b.ins().brif(cond, ok_blk, &[], trap_blk, &[]);
                }
                b.switch_to_block(trap_blk);
                b.ins().trap(TrapCode::unwrap_user(1));
                b.switch_to_block(ok_blk);
                let res = b.ins().iadd_imm_s(x, 1);
                b.ins().return_(&[res]);
                b.seal_all_blocks();
                b.finalize(Mips32Target::frontend_config());
            }

            let target = Mips32Target::new(is_tier2)?;
            let compiled = compile_clif_to_mips(&mut ctx, &target)?;
            assert_eq!(compiled.ee_stats.illegal_insns, 0);
            assert_eq!(compiled.ee_stats.short_loop_hazards, 0);
            let words: Vec<u32> = compiled.code[..compiled.code_len]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect();
            let expected_funct = if trap_on_nonzero { 0x36 } else { 0x34 }; // tne / teq
            assert!(
                words
                    .iter()
                    .any(|&w| ((w >> 26) == 0) && ((w & 0x3F) == expected_funct)),
                "expected conditional trap funct 0x{expected_funct:02x} for trap_on_nonzero={trap_on_nonzero}, is_tier2={is_tier2}"
            );
        }
    }
    Ok(())
}

#[test]
fn mips_cond_trap_direct_widths_and_strict_validator() -> crate::Result<()> {
    use cranelift::codegen::ir::TrapCode;

    // Direct `trapz` and `trapnz` across narrow (`I8`/`I16`), 32-bit (`I32`), and 64-bit (`I64`)
    // conditions, verifying zero-extension masking for `I8`/`I16` and `or(lo, hi)` for `I64`.
    for ty in [types::I8, types::I16, types::I32, types::I64] {
        for trap_if_zero in [true, false] {
            let mut sig = Signature::new(CallConv::SystemV);
            sig.params.push(AbiParam::new(ty));
            sig.returns.push(AbiParam::new(types::I32));

            let mut ctx = codegen::Context::new();
            ctx.func.signature = sig;
            let mut fb_ctx = FunctionBuilderContext::new();
            {
                let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
                let entry = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.switch_to_block(entry);
                let cond = b.block_params(entry)[0];
                if trap_if_zero {
                    b.ins().trapz(cond, TrapCode::unwrap_user(2));
                } else {
                    b.ins().trapnz(cond, TrapCode::unwrap_user(2));
                }
                let ok = b.ins().iconst(types::I32, 42);
                b.ins().return_(&[ok]);
                b.seal_all_blocks();
                b.finalize(Mips32Target::frontend_config());
            }

            let target = Mips32Target::new(true)?;
            let compiled = compile_clif_to_mips(&mut ctx, &target)?;
            assert_eq!(compiled.ee_stats.illegal_insns, 0);
            assert_eq!(compiled.ee_stats.short_loop_hazards, 0);

            let words: Vec<u32> = compiled.code[..compiled.code_len]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect();
            let want_funct = if trap_if_zero { 0x34 } else { 0x36 };
            assert!(
                words.iter().any(|&w| {
                    let rt = (w >> 16) & 0x1F;
                    (w >> 26) == 0 && (w & 0x3F) == want_funct && rt == 0
                }),
                "missing teq/tne against $zero for {ty} trap_if_zero={trap_if_zero}"
            );
            if ty == types::I8 {
                assert!(
                    words
                        .iter()
                        .any(|&w| ((w >> 26) == 0x0C) && ((w & 0xFFFF) == 0x00FF)),
                    "I8 CondTrap must mask low 8 bits with andi 0xFF"
                );
            } else if ty == types::I16 {
                assert!(
                    words
                        .iter()
                        .any(|&w| ((w >> 26) == 0x0C) && ((w & 0xFFFF) == 0xFFFF)),
                    "I16 CondTrap must mask low 16 bits with andi 0xFFFF"
                );
            } else if ty == types::I64 {
                assert!(
                    words
                        .iter()
                        .any(|&w| ((w >> 26) == 0) && ((w & 0x3F) == 0x25)),
                    "I64 CondTrap must combine (lo | hi) via `or`"
                );
            }
        }
    }

    // Verify `is_strict_r5900_insn` accepts `teq`/`tne` and rejects MIPS32r2 hazard barriers
    // and invalid reserved fields on `blez`/`bgtz`/`lui`.
    let mut sink = CodeSink::new();
    sink.teq(Gpr::A0, Gpr::ZERO);
    sink.tne(Gpr::A0, Gpr::ZERO);
    let bytes = sink.into_bytes();
    for &chunk in bytes.as_chunks::<4>().0 {
        assert!(is_strict_r5900_insn(u32::from_le_bytes(chunk)));
    }
    assert!(!is_strict_r5900_insn(0x03E0_0408)); // jr.hb $ra (sa=16)
    assert!(!is_strict_r5900_insn(0x0320_FC09)); // jalr.hb $t9 (sa=16)
    assert!(!is_strict_r5900_insn(0x1881_0001)); // blez with rt=1 (invalid)
    assert!(!is_strict_r5900_insn(0x1C81_0001)); // bgtz with rt=1 (invalid)
    assert!(!is_strict_r5900_insn(0x3C22_1234)); // lui with rs=1 (invalid)
    Ok(())
}

#[test]
fn mips_rejects_egraph_i128_and_unsupported_types() -> crate::Result<()> {
    // 1. Scalar 32/64-bit CLIF that Cranelift `egraph_pass` rewrites into `I128` comparisons
    //    (`sextend.i128` / `uextend.i128` / `icmp sle.i128`) must return `Err` instead of silently
    //    truncating to 32-bit registers.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I32));

        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let a32 = b.block_params(entry)[0];
            let b32 = b.block_params(entry)[1];
            let a_lo = b.ins().sextend(types::I64, a32);
            let a_hi = b.ins().sshr_imm_u(a_lo, 63);
            let b_lo = b.ins().uextend(types::I64, b32);
            let b_hi = b.ins().iconst(types::I64, 0);
            let eq_hi = b.ins().icmp(IntCC::Equal, a_hi, b_hi);
            let ule_lo = b.ins().icmp(IntCC::UnsignedLessThanOrEqual, a_lo, b_lo);
            let sle_hi = b.ins().icmp(IntCC::SignedLessThanOrEqual, a_hi, b_hi);
            let cmp = b.ins().select(eq_hi, ule_lo, sle_hi);
            let out = b.ins().uextend(types::I32, cmp);
            b.ins().return_(&[out]);
            b.seal_all_blocks();
            b.finalize(Mips32Target::frontend_config());
        }
        let target = Mips32Target::new(true)?;
        assert!(
            compile_clif_to_mips(&mut ctx, &target).is_err(),
            "egraph-synthesized I128 must be rejected cleanly instead of silently miscompiling"
        );
    }

    // 2. Direct unsupported types (`I128`, `I16X4`, `I32X4`) must be rejected cleanly.
    for unsupported in [types::I128, types::I16X4, types::I32X4] {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(unsupported));
        sig.returns.push(AbiParam::new(unsupported));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let v = b.block_params(entry)[0];
            b.ins().return_(&[v]);
            b.seal_all_blocks();
            b.finalize(Mips32Target::frontend_config());
        }
        let target = Mips32Target::new(false)?;
        assert!(
            compile_clif_to_mips(&mut ctx, &target).is_err(),
            "unsupported type {unsupported} must return Err"
        );
    }
    Ok(())
}

#[test]
fn mips_rejects_multi_returns_and_invalid_user_namespace() -> crate::Result<()> {
    use cranelift::codegen::ir::{ExtFuncData, ExternalName, UserExternalName};

    // Multi-value function returns must return Err.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.returns.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            b.switch_to_block(entry);
            let z = b.ins().iconst(types::I32, 0);
            b.ins().return_(&[z, z]);
            b.seal_all_blocks();
            b.finalize(Mips32Target::frontend_config());
        }
        let target = Mips32Target::new(false)?;
        assert!(compile_clif_to_mips(&mut ctx, &target).is_err());
    }

    // Unknown UserExternalName namespace must return Err.
    {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig.clone();
        let sig_ref = ctx.func.import_signature(sig);
        let user_name = ctx
            .func
            .declare_imported_user_function(UserExternalName::new(99, 0));
        let callee_func = ctx.func.import_function(ExtFuncData {
            name: ExternalName::User(user_name),
            signature: sig_ref,
            colocated: false,
            patchable: false,
        });
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            b.switch_to_block(entry);
            let call = b.ins().call(callee_func, &[]);
            let rv = b.inst_results(call)[0];
            b.ins().return_(&[rv]);
            b.seal_all_blocks();
            b.finalize(Mips32Target::frontend_config());
        }
        let target = Mips32Target::new(false)?;
        assert!(compile_clif_to_mips(&mut ctx, &target).is_err());
    }
    Ok(())
}

#[test]
fn mips_entry_block_loop_never_reexecutes_prologue() -> crate::Result<()> {
    use super::emit::emit_vcode_to_mips;
    use super::lower::lower_clif_to_vcode;
    use super::regs::machine_env;
    use cranelift::codegen::ir::{ExtFuncData, ExternalName, UserExternalName};
    use regalloc2::{Algorithm, RegallocOptions};

    // 0-parameter entry-block loop with a non-zero stack frame (callee call -> saves `$ra` +
    // allocates stack frame). Exercises `lower_clif_to_vcode -> regalloc2 (validate_ssa=true) ->
    // emit_vcode_to_mips` directly (matching release builds where Cranelift's verifier is off).
    // Both `brif -> block0` (critical edge) and `block1 -> jump block0` must compile cleanly
    // under Fastalloc and Ion, and EVERY backward branch must land strictly AFTER the prologue.
    for use_direct_brif_loop in [false, true] {
        for is_tier2 in [false, true] {
            let mut sig = Signature::new(CallConv::SystemV);
            sig.returns.push(AbiParam::new(types::I32));
            let mut ctx = codegen::Context::new();
            ctx.func.signature = sig.clone();
            let sig_ref = ctx.func.import_signature(sig);
            let helper_name = ctx
                .func
                .declare_imported_user_function(UserExternalName::new(0, 0));
            let helper_ref = ctx.func.import_function(ExtFuncData {
                name: ExternalName::User(helper_name),
                signature: sig_ref,
                colocated: false,
                patchable: false,
            });

            let mut fb_ctx = FunctionBuilderContext::new();
            {
                let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
                let entry = b.create_block();
                let exit = b.create_block();
                b.switch_to_block(entry);
                let call = b.ins().call(helper_ref, &[]);
                let rv = b.inst_results(call)[0];
                if use_direct_brif_loop {
                    b.ins().brif(rv, entry, &[], exit, &[]);
                } else {
                    let back = b.create_block();
                    b.ins().brif(rv, back, &[], exit, &[]);
                    b.switch_to_block(back);
                    b.ins().jump(entry, &[]);
                }
                b.switch_to_block(exit);
                b.ins().return_(&[rv]);
                b.seal_all_blocks();
                b.finalize(Mips32Target::frontend_config());
            }

            let vcode = lower_clif_to_vcode(&ctx.func)?;
            let opts = RegallocOptions {
                verbose_log: false,
                validate_ssa: true,
                algorithm: if is_tier2 {
                    Algorithm::Ion
                } else {
                    Algorithm::Fastalloc
                },
            };
            let output = regalloc2::run(&vcode, machine_env(), &opts)
                .map_err(|e| crate::Error::InternalError(format!("regalloc2 failed: {e:?}")))?;
            let compiled = emit_vcode_to_mips(&vcode, &output)?;
            assert_eq!(compiled.ee_stats.illegal_insns, 0);
            assert_eq!(compiled.ee_stats.short_loop_hazards, 0);

            let words: Vec<u32> = compiled.code[..compiled.code_len]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect();
            // Prologue must start with `addiu $sp, $sp, -frame_size` at word 0.
            assert_eq!((words[0] >> 26) & 0x3F, 0x09);
            assert_eq!((words[0] >> 21) & 0x1F, 29);
            assert_eq!((words[0] >> 16) & 0x1F, 29);

            // Every backward branch must land strictly after the prologue (`target_word >= 2`),
            // never re-executing `addiu $sp, $sp, -frame_size` at word 0 or `sw $ra` at word 1.
            let mut saw_backedge = false;
            for (idx, &w) in words.iter().enumerate() {
                let op = (w >> 26) & 0x3F;
                if matches!(op, 0x01 | 0x04..=0x07) {
                    let disp = isize::from(u16::try_from(w & 0xFFFF).unwrap_or(0).cast_signed());
                    if disp < 0 {
                        saw_backedge = true;
                        let target_word = idx.checked_add_signed(1 + disp).unwrap_or(0);
                        assert!(
                            target_word >= 2,
                            "backward branch at word {idx} jumps into prologue word {target_word} (direct={use_direct_brif_loop}, is_tier2={is_tier2})"
                        );
                    }
                }
            }
            assert!(
                saw_backedge,
                "expected at least one backward branch (direct={use_direct_brif_loop}, is_tier2={is_tier2})"
            );
        }
    }
    Ok(())
}

#[test]
fn mips_parameterized_entry_loop_and_midblock_debugtrap() -> crate::Result<()> {
    use super::emit::emit_vcode_to_mips;
    use super::lower::lower_clif_to_vcode;
    use super::regs::machine_env;
    use cranelift::codegen::ir::BlockArg;
    use regalloc2::{Algorithm, RegallocOptions};

    // 1. Parameterized entry-block loop with register (`$a0..$a3`), 64-bit, and incoming stack
    //    parameters looping directly back via `brif` to `entry` with updated arguments.
    for is_tier2 in [false, true] {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // $a0
        sig.params.push(AbiParam::new(types::I64)); // $a2/$a3 (even-aligned)
        sig.params.push(AbiParam::new(types::I32)); // stack [sp + 16]
        sig.returns.push(AbiParam::new(types::I64));

        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            let exit = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let n = b.block_params(entry)[0];
            let acc = b.block_params(entry)[1];
            let step = b.block_params(entry)[2];
            let step64 = b.ins().sextend(types::I64, step);
            let next_acc = b.ins().iadd(acc, step64);
            let next_n = b.ins().iadd_imm_s(n, -1);
            let keep_going = b.ins().icmp_imm_s(IntCC::SignedGreaterThan, next_n, 0);
            b.ins().brif(
                keep_going,
                entry,
                &[
                    BlockArg::Value(next_n),
                    BlockArg::Value(next_acc),
                    BlockArg::Value(step),
                ],
                exit,
                &[],
            );
            b.switch_to_block(exit);
            b.ins().return_(&[next_acc]);
            b.seal_all_blocks();
            b.finalize(Mips32Target::frontend_config());
        }

        let vcode = lower_clif_to_vcode(&ctx.func)?;
        let opts = RegallocOptions {
            verbose_log: false,
            validate_ssa: true,
            algorithm: if is_tier2 {
                Algorithm::Ion
            } else {
                Algorithm::Fastalloc
            },
        };
        let output = regalloc2::run(&vcode, machine_env(), &opts)
            .map_err(|e| crate::Error::InternalError(format!("regalloc2 failed: {e:?}")))?;
        let compiled = emit_vcode_to_mips(&vcode, &output)?;
        assert_eq!(compiled.ee_stats.illegal_insns, 0);
        assert_eq!(compiled.ee_stats.short_loop_hazards, 0);
    }

    // 2. Non-terminating `debugtrap` in the middle of a block must compile cleanly through the
    //    full `compile_clif_to_mips` pipeline under both Fastalloc and Ion.
    for is_tier2 in [false, true] {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let x = b.block_params(entry)[0];
            b.ins().debugtrap();
            let y = b.ins().iadd_imm_s(x, 7);
            b.ins().return_(&[y]);
            b.seal_all_blocks();
            b.finalize(Mips32Target::frontend_config());
        }
        let target = Mips32Target::new(is_tier2)?;
        let compiled = compile_clif_to_mips(&mut ctx, &target)?;
        assert_eq!(compiled.ee_stats.illegal_insns, 0);
        assert_eq!(compiled.ee_stats.short_loop_hazards, 0);
    }
    Ok(())
}
