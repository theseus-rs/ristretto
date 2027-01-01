use super::super::InlineCalleeKind;
use super::*;
use crate::fast::abi::FastFieldKind;
use cranelift::codegen::RelocTarget;
use cranelift::codegen::binemit::Reloc;
use cranelift::codegen::ir::{ExternalName, LibCall};
use cranelift::codegen::isa::CallConv;
use cranelift::codegen::settings::ProbestackStrategy;
use ristretto_classfile::attributes::{ExceptionTableEntry, Instruction, MaxLocals, MaxStack};
use ristretto_classfile::{BaseType, ClassAccessFlags, ConstantPool, FieldType, MethodAccessFlags};

const TEST_HEAP: FlatHeapAbi = FlatHeapAbi {
    header_size: 16,
    mark_word_offset: 0,
    type_id_offset: 8,
    aux_offset: 12,
    block_mask: 0x7FFF,
    obj_start_bitmap_offset: 0,
    mark_bitmap_offset: 0,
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
};

fn windows_target_isa(triple: &str) -> Result<isa::OwnedTargetIsa> {
    let is_x86_64 = triple.starts_with("x86_64");
    let isa_builder = isa::lookup_by_name(triple)
        .map_err(|e| InternalError(format!("target {triple} unavailable: {e}")))?;
    let flags = build_isa_flags(is_x86_64, false)?;
    Ok(isa_builder.finish(flags)?)
}

fn verify_windows_target_compilation(triple: &str, expect_pic: bool) -> Result<()> {
    let isa = windows_target_isa(triple)?;
    assert_eq!(isa.default_call_conv(), CallConv::WindowsFastcall);
    assert!(isa.flags().enable_probestack());
    assert_eq!(
        isa.flags().probestack_strategy(),
        ProbestackStrategy::Inline
    );
    assert!(!isa.flags().use_colocated_libcalls());
    assert_eq!(isa.flags().is_pic(), expect_pic);

    let helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;

    // 1. Wide-arity (6 args) method calling `invokestatic` (9-arg `jit_fast_invoke_slow`) and
    //    `putfield` (8-arg `jit_fast_putfield_slow`) to exercise stack-passed arguments under
    //    both Win64 (>4 args) and WinARM64 (>8 args) `WindowsFastcall`.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("WinAbiWide")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("wideAndCalls")?;
        let desc_idx = pool.add_utf8("(Ljava/lang/Object;IIIII)I")?;
        let field_ref = pool.add_field_ref(this_class, "f", "I")?;
        let method_ref = pool.add_method_ref(this_class, "callee", "(IIIII)I")?;
        let instructions = vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Putfield(field_ref),
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::Iload_3,
            Instruction::Iload(4),
            Instruction::Iload(5),
            Instruction::Invokestatic(method_ref),
            Instruction::Ireturn,
        ];
        let max_stack = instructions.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![],
        };
        let max_locals = instructions.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code: instructions,
            exception_table: vec![],
            attributes: vec![],
        });
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        assert_compiled_windows_relocs(triple, &compiled)?;
    }

    // 2. Floating-point `frem`/`drem` helper calls (XMM / V-register ABI) + large 16 KiB
    //    shadow root buffer triggering inline stack probing (must NOT emit `__chkstk` libcall).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("WinAbiProbeAndFp")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("fpAndProbe")?;
        let desc_idx = pool.add_utf8("(FFDD)D")?;
        let instructions = vec![
            Instruction::Fload_0,
            Instruction::Fload_1,
            Instruction::Frem,
            Instruction::F2d,
            Instruction::Dload_2,
            Instruction::Dload(4),
            Instruction::Drem,
            Instruction::Dadd,
            Instruction::Dreturn,
        ];
        let max_stack = instructions.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 2048,
                code: instructions,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        assert_compiled_windows_relocs(triple, &compiled)?;
    }

    // 3. Backedge safepoint loop + try/catch exception handler.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("WinAbiLoopExc")?;
        let exc_class = pool.add_class("java/lang/Exception")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("loopWithCatch")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let instructions = vec![
            Instruction::Iconst_0,    // 0
            Instruction::Istore_1,    // 1
            Instruction::Iload_0,     // 2
            Instruction::Ifeq(16),    // 3 -> 19
            Instruction::Iload_1,     // 6
            Instruction::Iload_0,     // 7
            Instruction::Idiv,        // 8 (throwing op inside try)
            Instruction::Istore_1,    // 9
            Instruction::Iinc(1, 1),  // 10
            Instruction::Iinc(0, -1), // 13
            Instruction::Goto(-14),   // 16 -> 2
            Instruction::Iload_1,     // 19
            Instruction::Ireturn,     // 20
            Instruction::Pop,         // 21 (catch handler)
            Instruction::Iconst_m1,   // 22
            Instruction::Ireturn,     // 23
        ];
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 2,
                max_locals: 2,
                code: instructions,
                exception_table: vec![ExceptionTableEntry {
                    range_pc: 2..19,
                    handler_pc: 21,
                    catch_type: exc_class,
                }],
                attributes: vec![],
            }],
        };
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        assert_compiled_windows_relocs(triple, &compiled)?;
    }

    // 4. 128-bit SIMD `VectorSupport.binaryOp` preamble (SSE/AVX on Win64, NEON on WinARM64).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("jdk/internal/vm/vector/VectorSupport")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("binaryOp")?;
        let desc_idx = pool.add_utf8(
            "(ILjava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;ILjdk/internal/vm/vector/VectorSupport$VectorPayload;Ljdk/internal/vm/vector/VectorSupport$VectorPayload;Ljdk/internal/vm/vector/VectorSupport$VectorPayload;Ljdk/internal/vm/vector/VectorSupport$BinaryOperation;)Ljdk/internal/vm/vector/VectorSupport$VectorPayload;",
        )?;
        let instructions = vec![Instruction::Aconst_null, Instruction::Areturn];
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 9,
                code: instructions,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        assert_compiled_windows_relocs(triple, &compiled)?;
    }

    Ok(())
}

fn assert_compiled_windows_relocs(triple: &str, compiled: &CompiledFastIr) -> Result<()> {
    assert!(compiled.code_bytes > 0, "{triple} emitted empty code");
    let code = compiled
        .module_ctx
        .compiled_code()
        .ok_or_else(|| InternalError(format!("{triple} compiled code missing")))?;
    for reloc in code.buffer.relocs() {
        // Inline probestack must never emit an external `__chkstk` libcall relocation.
        assert!(
            !matches!(
                reloc.target,
                RelocTarget::ExternalName(ExternalName::LibCall(LibCall::Probestack))
            ),
            "{triple} unexpectedly emitted external Probestack libcall relocation"
        );
        if triple.starts_with("x86_64") {
            // On Windows x64, high-entropy ASLR places JIT pages far beyond ±2 GiB from host
            // symbols. External references must never use un-veneered `Reloc::X86PCRel4`.
            if matches!(reloc.target, RelocTarget::ExternalName(_)) {
                assert_ne!(
                    reloc.kind,
                    Reloc::X86PCRel4,
                    "x86_64 Windows external symbol must not use Reloc::X86PCRel4: {reloc:?}"
                );
            }
            assert!(
                matches!(
                    reloc.kind,
                    Reloc::Abs4
                        | Reloc::Abs8
                        | Reloc::X86PCRel4
                        | Reloc::X86CallPCRel4
                        | Reloc::X86CallPLTRel4
                        | Reloc::X86GOTPCRel4
                ),
                "unsupported x86_64 JIT relocation: {reloc:?}"
            );
        } else {
            assert!(
                matches!(reloc.kind, Reloc::Abs4 | Reloc::Abs8 | Reloc::Arm64Call),
                "unsupported aarch64 Windows JIT relocation: {reloc:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn compiles_and_verifies_for_windows_x64_abi() -> Result<()> {
    verify_windows_target_compilation("x86_64-pc-windows-msvc", true)
}

#[test]
fn compiles_and_verifies_for_windows_arm64_abi() -> Result<()> {
    verify_windows_target_compilation("aarch64-pc-windows-msvc", false)
}

#[test]
fn frame_depth_cost_scales_with_shadow_frame_size() {
    // Small frames cost 1 depth unit, preserving the full 512-call recursion budget.
    assert_eq!(frame_depth_cost(0, 0), 1);
    assert_eq!(frame_depth_cost(64, 8), 1);
    // Large 16 KiB shadow frames charge proportionally so recursion stays well below 1 MiB.
    assert!(frame_depth_cost(2048, 0) >= 8);
    assert!(frame_depth_cost(4096, 0) >= 16);
}

fn ir_fence_count(compiled: &CompiledFastIr) -> usize {
    let func = &compiled.module_ctx.func;
    let mut count = 0usize;
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            if func.dfg.insts[inst].opcode() == codegen::ir::Opcode::Fence {
                count += 1;
            }
        }
    }
    count
}

fn build_init_class(
    class_name: &str,
    field_flags: Option<ristretto_classfile::FieldAccessFlags>,
) -> Result<ClassFile<'static>> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class(class_name)?;
    let code_idx = pool.add_utf8("Code")?;
    let init_name = pool.add_utf8("<init>")?;
    let init_desc = pool.add_utf8("()V")?;
    let mut fields = Vec::new();
    if let Some(flags) = field_flags {
        let f_name = pool.add_utf8("x")?;
        let f_desc = pool.add_utf8("I")?;
        fields.push(ristretto_classfile::Field {
            access_flags: flags,
            name_index: f_name,
            descriptor_index: f_desc,
            field_type: FieldType::Base(BaseType::Int),
            attributes: vec![],
        });
    }
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: init_name,
        descriptor_index: init_desc,
        attributes: vec![Attribute::Code {
            name_index: code_idx,
            max_stack: 1,
            max_locals: 1,
            code: vec![Instruction::Return],
            exception_table: vec![],
            attributes: vec![],
        }],
    };
    Ok(ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        fields,
        methods: vec![method],
        ..Default::default()
    })
}

struct SingleInitInliner {
    callee_cf: ClassFile<'static>,
    cp_idx: u16,
}

impl InlineProvider for SingleInitInliner {
    fn with_inline_callee(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        cp_index: u16,
        f: &mut crate::fast::InlineCalleeCallback<'_>,
    ) -> bool {
        if cp_index == self.cp_idx {
            f(
                &self.callee_cf,
                &self.callee_cf.methods[0],
                0x3000,
                0x4000,
                InlineCalleeKind::Direct,
                None,
            );
            return true;
        }
        false
    }
}

#[test]
fn init_emits_final_field_freeze_fence_for_x64_and_aarch64() -> Result<()> {
    use ristretto_classfile::FieldAccessFlags;

    for triple in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
        let isa = windows_target_isa(triple)?;
        let helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;

        // 1. Class with instance `final` field: weakly-ordered architectures (AArch64) MUST
        // emit a freeze fence, whereas x86-64 TSO guarantees StoreStore ordering in hardware
        // without paying a full `mfence`.
        let with_final = build_init_class(
            "WithFinal",
            Some(FieldAccessFlags::PRIVATE | FieldAccessFlags::FINAL),
        )?;
        let compiled_final = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &with_final,
            &with_final.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        if triple.starts_with("x86_64") {
            assert_eq!(
                ir_fence_count(&compiled_final),
                0,
                "{triple}: x86-64 TSO preserves StoreStore order and should not emit mfence"
            );
        } else {
            assert!(
                ir_fence_count(&compiled_final) >= 1,
                "{triple}: <init> on class with final instance field must emit a Fence instruction"
            );
        }

        // 2. Class without `final` fields: `<init>` should NOT emit a freeze fence.
        let without_final = build_init_class("WithoutFinal", Some(FieldAccessFlags::PRIVATE))?;
        let compiled_plain = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &without_final,
            &without_final.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        assert_eq!(
            ir_fence_count(&compiled_plain),
            0,
            "{triple}: <init> on class without final instance fields should not emit a Fence"
        );

        // 3. Class with ONLY a `static final` field: `<init>` should NOT emit a freeze fence.
        let static_final = build_init_class(
            "StaticFinalOnly",
            Some(FieldAccessFlags::STATIC | FieldAccessFlags::FINAL),
        )?;
        let compiled_static_final = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &static_final,
            &static_final.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        assert_eq!(
            ir_fence_count(&compiled_static_final),
            0,
            "{triple}: <init> on class with only static final fields should not emit a Fence"
        );

        // 4. Inlined `<init>` on class with instance `final` field MUST also emit a fence.
        let mut caller_pool = ConstantPool::default();
        let caller_cls = caller_pool.add_class("FactoryCaller")?;
        let target_cls = caller_pool.add_class("WithFinal")?;
        let init_ref = caller_pool.add_method_ref(target_cls, "<init>", "()V")?;
        let code_idx = caller_pool.add_utf8("Code")?;
        let m_name = caller_pool.add_utf8("callInit")?;
        let m_desc = caller_pool.add_utf8("(LWithFinal;)V")?;
        let caller_method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: m_name,
            descriptor_index: m_desc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Invokespecial(init_ref),
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let caller_cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: caller_pool,
            this_class: caller_cls,
            methods: vec![caller_method],
            ..Default::default()
        };
        let inliner = SingleInitInliner {
            callee_cf: with_final,
            cp_idx: init_ref,
        };
        let compiled_inlined = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &caller_cf,
            &caller_cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &inliner,
            None,
        )?;
        if triple.starts_with("x86_64") {
            assert_eq!(
                ir_fence_count(&compiled_inlined),
                0,
                "{triple}: inlined <init> on x86-64 TSO should not emit mfence"
            );
        } else {
            assert!(
                ir_fence_count(&compiled_inlined) >= 1,
                "{triple}: inlined <init> on class with final instance field must emit a Fence"
            );
        }
    }
    Ok(())
}

fn ir_call_indirect_count(compiled: &CompiledFastIr) -> usize {
    let func = &compiled.module_ctx.func;
    let mut count = 0usize;
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            if func.dfg.insts[inst].opcode() == codegen::ir::Opcode::CallIndirect {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn tail_recursion_skips_methods_with_non_tail_calls_or_athrow() -> Result<()> {
    let isa = windows_target_isa("x86_64-pc-windows-msvc")?;
    let helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;

    let compile_case = |extra: Option<Instruction>| -> Result<CompiledFastIr> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("TceGuard")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("recurse")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let self_ref = pool.add_method_ref(this_class, "recurse", "(I)I")?;
        let helper_ref = pool.add_method_ref(this_class, "walk", "()I")?;
        // Byte offsets: 0:Iload_0(1B), 1:Ifne(3B), 4:base-case(2B or 4B), 6 or 8:Iload_0
        let branch_off = if matches!(extra, Some(Instruction::Invokestatic(_))) {
            7
        } else {
            5
        };
        let mut code = vec![Instruction::Iload_0, Instruction::Ifne(branch_off)];
        match extra {
            Some(Instruction::Invokestatic(_)) => {
                code.push(Instruction::Invokestatic(helper_ref));
                code.push(Instruction::Ireturn);
            }
            Some(Instruction::Athrow) => {
                code.push(Instruction::Aconst_null);
                code.push(Instruction::Athrow);
            }
            _ => {
                code.push(Instruction::Iconst_0);
                code.push(Instruction::Ireturn);
            }
        }
        code.push(Instruction::Iload_0);
        code.push(Instruction::Iconst_1);
        code.push(Instruction::Isub);
        code.push(Instruction::Invokestatic(self_ref));
        code.push(Instruction::Ireturn);

        let max_stack = code.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![],
        };
        let max_locals = code.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: vec![],
            attributes: vec![],
        });
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )
    };

    // 1. Pure tail self-recursion: eliminated into a loop (`0` indirect calls).
    let pure = compile_case(None)?;
    assert_eq!(ir_call_indirect_count(&pure), 0);

    // 2. Tail self-recursion with another observable call (`walk()`): NOT eliminated so
    //    stack walkers observe every recursive frame (both calls remain `CallIndirect`).
    let with_call = compile_case(Some(Instruction::Invokestatic(0)))?;
    assert_eq!(ir_call_indirect_count(&with_call), 2);

    // 3. Tail self-recursion with `athrow`: NOT eliminated so exception stack traces preserve
    //    every recursive frame (`recurse` remains a real `CallIndirect`).
    let with_athrow = compile_case(Some(Instruction::Athrow))?;
    assert_eq!(ir_call_indirect_count(&with_athrow), 1);
    Ok(())
}

#[test]
fn try_derive_fast_leaf_clif_covers_accept_and_reject_paths() -> Result<()> {
    let wasm_target = Wasm32Target::for_tier(true)?;
    let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&wasm_target))?;

    let make_func = |ret_ty: Option<Type>,
                     build: &dyn Fn(&mut FunctionBuilder<'_>, Block, &HelperDecls)|
     -> codegen::ir::Function {
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32)); // ctx
        sig.params.push(AbiParam::new(types::I32)); // arg
        if let Some(t) = ret_ty {
            sig.returns.push(AbiParam::new(t));
        }
        let mut func = codegen::ir::Function::with_name_signature(UserFuncName::default(), sig);
        let mut fbc = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut func, &mut fbc);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        build(&mut b, entry, &helpers);
        b.seal_all_blocks();
        b.finalize(Wasm32Target::frontend_config());
        func
    };

    // 1. Valid Int leaf with a bailout block calling a helper -> derives I64 fast companion.
    let int_leaf = make_func(Some(types::I32), &|b, entry, h| {
        let ctx = b.block_params(entry)[0];
        let arg = b.block_params(entry)[1];
        let ok = b.create_block();
        let bail = b.create_block();
        let cond = b.ins().icmp_imm_s(IntCC::NotEqual, arg, 0);
        b.ins().brif(cond, ok, &[], bail, &[]);
        b.switch_to_block(ok);
        let out = b.ins().iadd_imm_s(arg, 7);
        b.ins().return_(&[out]);
        b.switch_to_block(bail);
        let throw_npe = h.import_into(b.func).throw_npe;
        let z = b.ins().iconst(types::I32, 0);
        b.ins().call(throw_npe, &[ctx, z]);
        b.ins().return_(&[z]);
    });
    let derived_int = try_derive_fast_leaf_clif(&int_leaf, FastValueKind::Int, &wasm_target);
    assert!(derived_int.is_some());
    assert_eq!(
        derived_int.unwrap().func.signature.returns[0].value_type,
        types::I64
    );

    // 2. Valid Void leaf with store ONLY on fast path after bailout guard -> derives I32 companion.
    let void_leaf = make_func(None, &|b, entry, h| {
        let ctx = b.block_params(entry)[0];
        let arg = b.block_params(entry)[1];
        let ok = b.create_block();
        let bail = b.create_block();
        let cond = b.ins().icmp_imm_s(IntCC::NotEqual, arg, 0);
        b.ins().brif(cond, ok, &[], bail, &[]);
        b.switch_to_block(ok);
        b.ins().store(MemFlagsData::trusted(), arg, ctx, 0);
        b.ins().return_(&[]);
        b.switch_to_block(bail);
        let throw_npe = h.import_into(b.func).throw_npe;
        let z = b.ins().iconst(types::I32, 0);
        b.ins().call(throw_npe, &[ctx, z]);
        b.ins().return_(&[]);
    });
    let derived_void = try_derive_fast_leaf_clif(&void_leaf, FastValueKind::Void, &wasm_target);
    assert!(derived_void.is_some());
    assert_eq!(
        derived_void.unwrap().func.signature.returns[0].value_type,
        types::I32
    );

    // 3. Reject unsupported return kind (Float / signature mismatch).
    assert!(try_derive_fast_leaf_clif(&int_leaf, FastValueKind::Float, &wasm_target).is_none());
    assert!(try_derive_fast_leaf_clif(&int_leaf, FastValueKind::Void, &wasm_target).is_none());
    assert!(try_derive_fast_leaf_clif(&void_leaf, FastValueKind::Int, &wasm_target).is_none());

    // 4. Reject cycle in fast blocks.
    let cyclic = make_func(Some(types::I32), &|b, entry, _| {
        let arg = b.block_params(entry)[1];
        let lp = b.create_block();
        let done = b.create_block();
        b.ins().jump(lp, &[]);
        b.switch_to_block(lp);
        let c = b.ins().icmp_imm_s(IntCC::Equal, arg, 0);
        b.ins().brif(c, done, &[], lp, &[]);
        b.switch_to_block(done);
        b.ins().return_(&[arg]);
    });
    assert!(try_derive_fast_leaf_clif(&cyclic, FastValueKind::Int, &wasm_target).is_none());

    // 5. Reject store in block that can still reach a bailout block (`no_bailout_after_write`).
    let store_before_bail = make_func(None, &|b, entry, h| {
        let ctx = b.block_params(entry)[0];
        let arg = b.block_params(entry)[1];
        b.ins().store(MemFlagsData::trusted(), arg, ctx, 0);
        let ok = b.create_block();
        let bail = b.create_block();
        let cond = b.ins().icmp_imm_s(IntCC::NotEqual, arg, 0);
        b.ins().brif(cond, ok, &[], bail, &[]);
        b.switch_to_block(ok);
        b.ins().return_(&[]);
        b.switch_to_block(bail);
        let throw_npe = h.import_into(b.func).throw_npe;
        let z = b.ins().iconst(types::I32, 0);
        b.ins().call(throw_npe, &[ctx, z]);
        b.ins().return_(&[]);
    });
    assert!(
        try_derive_fast_leaf_clif(&store_before_bail, FastValueKind::Void, &wasm_target).is_none()
    );

    // 6. Reject void method whose only store is inside a bailout block (degenerate no-op fast path).
    let void_bail_only_store = make_func(None, &|b, entry, h| {
        let ctx = b.block_params(entry)[0];
        let arg = b.block_params(entry)[1];
        let ok = b.create_block();
        let bail = b.create_block();
        let cond = b.ins().icmp_imm_s(IntCC::NotEqual, arg, 0);
        b.ins().brif(cond, ok, &[], bail, &[]);
        b.switch_to_block(ok);
        b.ins().return_(&[]);
        b.switch_to_block(bail);
        b.ins().store(MemFlagsData::trusted(), arg, ctx, 0);
        let throw_npe = h.import_into(b.func).throw_npe;
        let z = b.ins().iconst(types::I32, 0);
        b.ins().call(throw_npe, &[ctx, z]);
        b.ins().return_(&[]);
    });
    assert!(
        try_derive_fast_leaf_clif(&void_bail_only_store, FastValueKind::Void, &wasm_target)
            .is_none()
    );

    // 7. Reject entry block that unconditionally leads to bailout (backward propagation).
    let all_bail = make_func(Some(types::I32), &|b, entry, h| {
        let ctx = b.block_params(entry)[0];
        let mid = b.create_block();
        let bail = b.create_block();
        b.ins().jump(mid, &[]);
        b.switch_to_block(mid);
        b.ins().jump(bail, &[]);
        b.switch_to_block(bail);
        let throw_npe = h.import_into(b.func).throw_npe;
        let z = b.ins().iconst(types::I32, 0);
        b.ins().call(throw_npe, &[ctx, z]);
        b.ins().return_(&[z]);
    });
    assert!(try_derive_fast_leaf_clif(&all_bail, FastValueKind::Int, &wasm_target).is_none());
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::assert_is_empty,
    clippy::items_after_statements,
    reason = "white-box trampoline and inline-card barrier coverage test"
)]
fn sync_intrinsic_trampoline_ir_and_inline_card_barriers() -> Result<()> {
    use crate::fast::{
        InlineCalleeCallback, ResolvedAllocInfo, ResolvedInstanceField, ResolvedStaticField,
        ResolvedTypeCheck,
    };
    let wasm_target = Wasm32Target::for_tier(true)?;
    let wasm_helpers = HelperDecls::for_target(CompileTarget::Wasm32(&wasm_target))?;
    for (arity, id_hash) in [(0, false), (1, true), (2, false), (8, false)] {
        let (_, ctx) = build_sync_intrinsic_trampoline_ir(
            CompileTarget::Wasm32(&wasm_target),
            &wasm_helpers,
            arity,
            0x1234,
            id_hash,
        )?;
        assert!(ctx.func.layout.blocks().next().is_some());
    }
    let isa = windows_target_isa("x86_64-pc-windows-msvc")?;
    let native_helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;
    let _ = build_sync_intrinsic_trampoline_ir(
        CompileTarget::Native(isa.as_ref()),
        &native_helpers,
        1,
        0x5678,
        true,
    )?;

    // Exercise inline-card reference store barrier (`inline_cards_offset != 0`, both
    // `slot_in_arena = false` external-LOS check and `slot_in_arena = true`) on both Wasm32
    // and native targets, plus Debug impls on Resolved* metadata structs.
    let inline_card_heap = FlatHeapAbi {
        inline_cards_offset: 64,
        arena_always_contiguous: false,
        ..TEST_HEAP
    };
    struct FieldInliner {
        in_arena: bool,
    }
    impl InlineProvider for FieldInliner {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn resolve_instance_field(&self, _: usize, _: u16) -> Option<ResolvedInstanceField> {
            Some(ResolvedInstanceField {
                byte_offset: 16,
                field_kind: FastFieldKind::Reference,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: self.in_arena,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
    }

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("RefStore")?;
    let field_ref = pool.add_field_ref(this_class, "refField", "Ljava/lang/Object;")?;
    let code_idx = pool.add_utf8("Code")?;
    let name_idx = pool.add_utf8("store")?;
    let desc_idx = pool.add_utf8("(Ljava/lang/Object;Ljava/lang/Object;)V")?;
    let code = vec![
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Putfield(field_ref),
        Instruction::Return,
    ];
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![],
    };
    let max_stack = code.max_stack(&pool)?;
    let max_locals = code.max_locals(&pool, &method)?;
    method.attributes.push(Attribute::Code {
        name_index: code_idx,
        max_stack,
        max_locals,
        code,
        exception_table: vec![],
        attributes: vec![],
    });
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![method],
        ..Default::default()
    };

    let wasm_helper_slots: Vec<(&str, u32)> = vec![
        (crate::fast::symbols::SAFEPOINT_POLL, 1),
        (crate::fast::symbols::SATB_BARRIER, 2),
        (crate::fast::symbols::CARD_MARK_SLOW, 3),
        (crate::fast::symbols::ALLOC_OBJECT_SLOW, 4),
        (crate::fast::symbols::NEWARRAY_SLOW, 5),
        (crate::fast::symbols::ANEWARRAY_SLOW, 6),
        (crate::fast::symbols::MULTIANEWARRAY_SLOW, 7),
        (crate::fast::symbols::GETFIELD_SLOW, 8),
        (crate::fast::symbols::PUTFIELD_SLOW, 9),
        (crate::fast::symbols::GETSTATIC_SLOW, 10),
        (crate::fast::symbols::PUTSTATIC_SLOW, 11),
        (crate::fast::symbols::AASTORE_SLOW, 12),
        (crate::fast::symbols::CHECKCAST_SLOW, 13),
        (crate::fast::symbols::INSTANCEOF_SLOW, 14),
        (crate::fast::symbols::LDC_SLOW, 15),
        (crate::fast::symbols::INVOKE_SLOW, 16),
        (crate::fast::symbols::INVOKEDYNAMIC_SLOW, 17),
        (crate::fast::symbols::MONITORENTER, 18),
        (crate::fast::symbols::MONITORENTER_STATIC, 19),
        (crate::fast::symbols::MONITOREXIT, 20),
        (crate::fast::symbols::THROW_NPE, 21),
        (crate::fast::symbols::THROW_AIOOBE, 22),
        (crate::fast::symbols::THROW_ARITH, 23),
        (crate::fast::symbols::THROW_STACK_OVERFLOW, 24),
        (crate::fast::symbols::ATHROW, 25),
        (crate::fast::symbols::EXCEPTION_MATCHES, 26),
        (crate::fast::symbols::TAKE_EXCEPTION, 27),
        (crate::fast::symbols::CALL_SYNC_INTRINSIC, 28),
        (crate::fast::symbols::DEOPT_TRAP, 29),
    ];
    for in_arena in [false, true] {
        let inliner = FieldInliner { in_arena };
        let _ = compile_to_ir_and_code(
            isa.as_ref(),
            &native_helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            inline_card_heap,
            &inliner,
            None,
        )?;
        let wasm_mod = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            inline_card_heap,
            &wasm_helper_slots,
            &inliner,
            false,
        )?;
        assert!(!wasm_mod.wasm_bytes.is_empty());
    }

    // Cover Debug impls on compiler metadata structs.
    let alloc_info = ResolvedAllocInfo {
        type_id: 7,
        alloc_size: 32,
        is_initialized: true,
        is_finalizable: false,
        is_reference_subclass: false,
        fields: vec![],
        owner: None,
    };
    let inst_field = ResolvedInstanceField {
        byte_offset: 16,
        field_kind: FastFieldKind::Int,
        is_volatile: false,
        is_final: false,
        trust_final: false,
        in_arena: true,
        declaring_class_ptr: 0x1000,
        owner: None,
    };
    let static_field = ResolvedStaticField {
        cell_ptr: 0x2000,
        is_volatile: false,
        is_final: true,
        constant_bits: Some(42),
        declaring_class_ptr: 0x1000,
        owner: None,
    };
    let type_check = ResolvedTypeCheck {
        target_type_id: 9,
        is_exact_iff: true,
        is_any_object: false,
        primary_depth: None,
        owner: None,
    };
    assert!(format!("{alloc_info:?}").contains("ResolvedAllocInfo"));
    assert!(format!("{inst_field:?}").contains("ResolvedInstanceField"));
    assert!(format!("{static_field:?}").contains("ResolvedStaticField"));
    assert!(format!("{type_check:?}").contains("ResolvedTypeCheck"));
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::items_after_statements,
    reason = "white-box combined byte-array peephole coverage test"
)]
fn combined_byte_array_le_peepholes_local_and_field() -> Result<()> {
    use crate::fast::{InlineCalleeCallback, ResolvedInstanceField};
    let isa = windows_target_isa("x86_64-pc-windows-msvc")?;
    let helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;

    struct ByteFieldInliner {
        volatile: bool,
    }
    impl InlineProvider for ByteFieldInliner {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn resolve_instance_field(&self, _: usize, _: u16) -> Option<ResolvedInstanceField> {
            Some(ResolvedInstanceField {
                byte_offset: 16,
                field_kind: FastFieldKind::Reference,
                is_volatile: self.volatile,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x1000,
                owner: Some(Arc::new(())),
            })
        }
    }

    let build_and_compile = |desc: &str,
                             code: Vec<Instruction>,
                             pool: ConstantPool<'static>,
                             this_class: u16,
                             inliner: &dyn InlineProvider|
     -> Result<()> {
        let mut pool = pool;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("op")?;
        let desc_idx = pool.add_utf8(desc)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![],
        };
        let max_stack = code.max_stack(&pool)?;
        let max_locals = code.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: vec![],
            attributes: vec![],
        });
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let _ = compile_to_ir_and_code(
            isa.as_ref(),
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            inliner,
            None,
        )?;
        Ok(())
    };

    // Helper to emit `arr[idx] & 0xFF` (masked=true) or `arr[idx]` (masked=false) for local 0 / field.
    let push_load = |v: &mut Vec<Instruction>, field: Option<u16>, masked: bool| {
        v.push(Instruction::Aload_0);
        if let Some(f) = field {
            v.push(Instruction::Getfield(f));
        }
        v.push(Instruction::Iload_1);
        v.push(Instruction::Baload);
        if masked {
            v.push(Instruction::Sipush(255));
            v.push(Instruction::Iand);
        }
    };

    // 1. LoadLe32 (local [B AND instance field [B)
    for use_field in [false, true] {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("BytePeep")?;
        let fld = use_field
            .then(|| pool.add_field_ref(this_class, "buf", "[B"))
            .transpose()?;
        let mut code = Vec::new();
        push_load(&mut code, fld, true);
        code.push(Instruction::Istore_2);
        code.push(Instruction::Iinc(1, 1));
        code.push(Instruction::Iload_2);
        push_load(&mut code, fld, true);
        code.push(Instruction::Bipush(8));
        code.push(Instruction::Ishl);
        code.push(Instruction::Ior);
        code.push(Instruction::Istore_2);
        code.push(Instruction::Iinc(1, 1));
        code.push(Instruction::Iload_2);
        push_load(&mut code, fld, true);
        code.push(Instruction::Bipush(16));
        code.push(Instruction::Ishl);
        code.push(Instruction::Ior);
        code.push(Instruction::Istore_2);
        code.push(Instruction::Iinc(1, 1));
        code.push(Instruction::Iload_2);
        push_load(&mut code, fld, true);
        code.push(Instruction::Bipush(24));
        code.push(Instruction::Ishl);
        code.push(Instruction::Ior);
        code.push(Instruction::Istore_2);
        code.push(Instruction::Iload_2);
        code.push(Instruction::Ireturn);
        let desc = if use_field {
            "(Ljava/lang/Object;I)I"
        } else {
            "([BI)I"
        };
        let inl = ByteFieldInliner { volatile: false };
        build_and_compile(desc, code, pool, this_class, &inl)?;
    }

    // 2. LoadLe16 (both unsigned and signed high byte)
    for unsigned in [true, false] {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("BytePeep16")?;
        let mut code = Vec::new();
        push_load(&mut code, None, true);
        code.push(Instruction::Istore_2);
        code.push(Instruction::Iinc(1, 1));
        code.push(Instruction::Iload_2);
        push_load(&mut code, None, unsigned);
        code.push(Instruction::Bipush(8));
        code.push(Instruction::Ishl);
        code.push(Instruction::Ior);
        code.push(Instruction::Istore_2);
        code.push(Instruction::Iload_2);
        code.push(Instruction::Ireturn);
        build_and_compile("([BI)I", code, pool, this_class, &NoInline)?;
    }

    // 3. StoreLe32 (local [B + volatile rejection on field)
    for (use_field, volatile) in [(false, false), (true, false), (true, true)] {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("ByteStore32")?;
        let fld = use_field
            .then(|| pool.add_field_ref(this_class, "buf", "[B"))
            .transpose()?;
        let push_arr = |v: &mut Vec<Instruction>| {
            v.push(Instruction::Aload_0);
            if let Some(f) = fld {
                v.push(Instruction::Getfield(f));
            }
        };
        let mut code = Vec::new();
        push_arr(&mut code);
        code.extend([
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
        ]);
        for step in 0..3 {
            if step > 0 {
                code.push(Instruction::Iinc(1, 1));
            }
            code.extend([
                Instruction::Iload_2,
                Instruction::Bipush(8),
                Instruction::Ishr,
                Instruction::Istore_2,
            ]);
            push_arr(&mut code);
            code.extend([
                Instruction::Iload_1,
                Instruction::Iload_2,
                Instruction::I2b,
                Instruction::Bastore,
            ]);
        }
        code.push(Instruction::Return);
        let desc = if use_field {
            "(Ljava/lang/Object;II)V"
        } else {
            "([BII)V"
        };
        let inl = ByteFieldInliner { volatile };
        build_and_compile(desc, code, pool, this_class, &inl)?;
    }

    // 4. StoreLe16 (local [B)
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("ByteStore16")?;
        let code = vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::Bipush(8),
            Instruction::Ishr,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Return,
        ];
        build_and_compile("([BII)V", code, pool, this_class, &NoInline)?;
    }
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::similar_names,
    clippy::assert_is_empty,
    reason = "white-box multi-callee Wasm bundling coverage test"
)]
fn wasm_bundle_multi_callee_fast_leaf_rebuild_and_guarded_bundled_calls() -> Result<()> {
    use crate::fast::{
        BundledCalleeCallback, InlineCalleeCallback, ResolvedInstanceField,
        SpeculativeCalleeCallback,
    };
    // Build a synthetic class with:
    // - root(Object, int) -> int: has a loop, calls midA (non-leaf, loop-free), calls midB
    //   (weakening non-null facts back into midA to trigger rebuild_queue), calls
    //   virtual chaTarget (BundledCall CHA deopt path), calls monitored_cha (BundledCall IC
    //   fallback path), and calls poly_target (GuardedTargetBody::BundledCall with 2+ non-pure
    //   bundled arms + 12-target hash dispatch triggering build_tid_hash_table).
    // - midA(Object, int) -> int: loop-free non-leaf calling leafInt (derives H_fast!) and
    //   leafVoid (derives H_fast!).
    // - leafInt(Object, int) -> int: large enough (>40 insns) so it stays bundled instead of
    //   inlined, with a guard/bailout block and pure fast return so try_derive_fast_leaf_clif
    //   succeeds!
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("BundleTest")?;
    let code_idx = pool.add_utf8("Code")?;
    let m_mid_a = pool.add_method_ref(this_class, "midA", "(Ljava/lang/Object;I)I")?;
    let m_mid_b = pool.add_method_ref(this_class, "midB", "(Ljava/lang/Object;I)I")?;
    let m_leaf_int = pool.add_method_ref(this_class, "leafInt", "(Ljava/lang/Object;I)I")?;
    let m_leaf_void = pool.add_method_ref(this_class, "leafVoid", "(Ljava/lang/Object;I)V")?;
    let m_cha_virt = pool.add_method_ref(this_class, "chaVirt", "(I)I")?;
    let m_poly_virt = pool.add_method_ref(this_class, "polyVirt", "(I)I")?;
    let f_val = pool.add_field_ref(this_class, "val", "I")?;

    let make_method = |pool: &mut ConstantPool<'static>,
                       name: &str,
                       desc: &str,
                       flags: MethodAccessFlags,
                       code: Vec<Instruction>|
     -> Result<Method> {
        let name_index = pool.add_utf8(name)?;
        let descriptor_index = pool.add_utf8(desc)?;
        let mut m = Method {
            access_flags: flags,
            name_index,
            descriptor_index,
            attributes: vec![],
        };
        let max_stack = code.max_stack(pool)?;
        let max_locals = code.max_locals(pool, &m)?;
        m.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: vec![],
            attributes: vec![],
        });
        Ok(m)
    };

    // leafInt: >60 instructions so it is bundled (not inlined), loop-free leaf with a
    // getfield NPE guard so try_derive_fast_leaf_clif emits a fast companion!
    let mut leaf_int_code = vec![
        Instruction::Aload_0,
        Instruction::Getfield(f_val),
        Instruction::Iload_1,
        Instruction::Iadd,
    ];
    for _ in 0..35 {
        leaf_int_code.push(Instruction::Iconst_1);
        leaf_int_code.push(Instruction::Iadd);
    }
    leaf_int_code.push(Instruction::Ireturn);

    // leafVoid: >60 instructions, loop-free leaf writing a field after null check -> derives Void H_fast!
    let mut leaf_void_code = vec![Instruction::Aload_0, Instruction::Iload_1];
    for _ in 0..35 {
        leaf_void_code.push(Instruction::Iconst_1);
        leaf_void_code.push(Instruction::Iadd);
    }
    leaf_void_code.push(Instruction::Putfield(f_val));
    leaf_void_code.push(Instruction::Return);

    // midA: loop-free non-leaf (>60 insns) calling leafInt and leafVoid.
    let mut mid_a_code = vec![
        Instruction::Aload_0,
        Instruction::Iload_1,
        Instruction::Invokestatic(m_leaf_int),
        Instruction::Istore_2,
        Instruction::Aload_0,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_leaf_void),
        Instruction::Iload_2,
    ];
    for _ in 0..35 {
        mid_a_code.push(Instruction::Iconst_1);
        mid_a_code.push(Instruction::Iadd);
    }
    mid_a_code.push(Instruction::Ireturn);

    // midB: calls midA with null (weakens midA's arg 0 non-null mask -> triggers rebuild_queue!)
    // and uses monitorenter/monitorexit around a CHA virtual call (triggers IC fallback path!).
    let mut mid_b_code = vec![
        Instruction::Aconst_null,
        Instruction::Iload_1,
        Instruction::Invokestatic(m_mid_a),
        Instruction::Istore_2,
        Instruction::Aload_0,
        Instruction::Monitorenter,
        Instruction::Aload_0,
        Instruction::Iload_2,
        Instruction::Invokevirtual(m_cha_virt),
        Instruction::Istore_2,
        Instruction::Aload_0,
        Instruction::Monitorexit,
        Instruction::Iload_2,
    ];
    for _ in 0..35 {
        mid_b_code.push(Instruction::Iconst_1);
        mid_b_code.push(Instruction::Iadd);
    }
    mid_b_code.push(Instruction::Ireturn);

    // chaVirt / polyVirt: >60 insns so bundled.
    let mut virt_code = vec![
        Instruction::Aload_0,
        Instruction::Getfield(f_val),
        Instruction::Iload_1,
        Instruction::Iadd,
    ];
    for _ in 0..35 {
        virt_code.push(Instruction::Iconst_1);
        virt_code.push(Instruction::Iadd);
    }
    virt_code.push(Instruction::Ireturn);

    // root: looping method calling midA (with non-null receiver via getfield first), midB,
    // chaVirt (CHA deopt BundledCall), and polyVirt (guarded BundledCall with 10 targets).
    let root_code = vec![
        Instruction::Iconst_0,
        Instruction::Istore_2,
        // Loop header at pc 2 (instruction index 2):
        Instruction::Iload_2,
        Instruction::Iload_1,
        Instruction::If_icmpge(38), // pc 4 + 38 = pc 42 (Iload_2)
        Instruction::Aload_0,
        Instruction::Getfield(f_val), // proves aload_0 non-null!
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_mid_a),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_mid_b),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Iload_2,
        Instruction::Invokevirtual(m_cha_virt),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Iload_2,
        Instruction::Invokevirtual(m_poly_virt),
        Instruction::Pop,
        Instruction::Iinc(2, 1),
        Instruction::Goto(-37), // pc 39 - 37 = pc 2 (Iload_2)
        Instruction::Iload_2,
        Instruction::Ireturn,
    ];

    let methods = vec![
        make_method(
            &mut pool,
            "root",
            "(Ljava/lang/Object;I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            root_code,
        )?,
        make_method(
            &mut pool,
            "midA",
            "(Ljava/lang/Object;I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            mid_a_code,
        )?,
        make_method(
            &mut pool,
            "midB",
            "(Ljava/lang/Object;I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            mid_b_code,
        )?,
        make_method(
            &mut pool,
            "leafInt",
            "(Ljava/lang/Object;I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            leaf_int_code,
        )?,
        make_method(
            &mut pool,
            "leafVoid",
            "(Ljava/lang/Object;I)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            leaf_void_code,
        )?,
        make_method(
            &mut pool,
            "chaVirt",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            virt_code.clone(),
        )?,
        make_method(
            &mut pool,
            "polyVirt",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            virt_code,
        )?,
    ];
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods,
        ..Default::default()
    };

    struct BundleInliner<'a> {
        cf: &'a ClassFile<'static>,
        m_mid_a: u16,
        m_mid_b: u16,
        m_leaf_int: u16,
        m_leaf_void: u16,
        m_cha_virt: u16,
        m_poly_virt: u16,
    }
    impl InlineProvider for BundleInliner<'_> {
        fn is_tier2(&self) -> bool {
            true
        }
        fn is_mega_specialized(&self) -> bool {
            true
        }
        fn resolve_instance_field(&self, _: usize, _: u16) -> Option<ResolvedInstanceField> {
            Some(ResolvedInstanceField {
                byte_offset: 16,
                field_kind: FastFieldKind::Int,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            cp_index: u16,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            let (idx, kind) = if cp_index == self.m_mid_a {
                (1, InlineCalleeKind::Direct)
            } else if cp_index == self.m_mid_b {
                (2, InlineCalleeKind::Direct)
            } else if cp_index == self.m_leaf_int {
                (3, InlineCalleeKind::Direct)
            } else if cp_index == self.m_leaf_void {
                (4, InlineCalleeKind::Direct)
            } else if cp_index == self.m_cha_virt {
                (5, InlineCalleeKind::ChaSpeculative)
            } else {
                return false;
            };
            f(
                self.cf,
                &self.cf.methods[idx],
                0x1000,
                0x2000 + idx,
                kind,
                None,
            );
            true
        }
        fn with_speculative_callees(
            &self,
            _: usize,
            _: usize,
            _: usize,
            _: u32,
            cp_index: u16,
            f: &mut SpeculativeCalleeCallback<'_>,
        ) -> usize {
            if cp_index != self.m_poly_virt {
                return 0;
            }
            // Supply 10 distinct targets (triggers build_tid_hash_table + shared_bundled_exc_blk).
            for tid in 1..=10u32 {
                let target_m = if tid % 2 == 0 { 6 } else { 5 };
                f(
                    tid,
                    self.cf,
                    &self.cf.methods[target_m],
                    0x1000,
                    0x2000 + target_m,
                    None,
                );
            }
            10
        }
        fn with_bundled_callee(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut BundledCalleeCallback<'_>,
        ) -> bool {
            let idx = method_ptr.saturating_sub(0x2000);
            if let Some(m) = self.cf.methods.get(idx) {
                f(self.cf, m);
                true
            } else {
                false
            }
        }
    }

    let inliner = BundleInliner {
        cf: &cf,
        m_mid_a,
        m_mid_b,
        m_leaf_int,
        m_leaf_void,
        m_cha_virt,
        m_poly_virt,
    };
    let wasm_helper_slots: Vec<(&str, u32)> = vec![
        (crate::fast::symbols::SAFEPOINT_POLL, 1),
        (crate::fast::symbols::SATB_BARRIER, 2),
        (crate::fast::symbols::CARD_MARK_SLOW, 3),
        (crate::fast::symbols::ALLOC_OBJECT_SLOW, 4),
        (crate::fast::symbols::NEWARRAY_SLOW, 5),
        (crate::fast::symbols::ANEWARRAY_SLOW, 6),
        (crate::fast::symbols::MULTIANEWARRAY_SLOW, 7),
        (crate::fast::symbols::GETFIELD_SLOW, 8),
        (crate::fast::symbols::PUTFIELD_SLOW, 9),
        (crate::fast::symbols::GETSTATIC_SLOW, 10),
        (crate::fast::symbols::PUTSTATIC_SLOW, 11),
        (crate::fast::symbols::AASTORE_SLOW, 12),
        (crate::fast::symbols::CHECKCAST_SLOW, 13),
        (crate::fast::symbols::INSTANCEOF_SLOW, 14),
        (crate::fast::symbols::LDC_SLOW, 15),
        (crate::fast::symbols::INVOKE_SLOW, 16),
        (crate::fast::symbols::INVOKEDYNAMIC_SLOW, 17),
        (crate::fast::symbols::MONITORENTER, 18),
        (crate::fast::symbols::MONITORENTER_STATIC, 19),
        (crate::fast::symbols::MONITOREXIT, 20),
        (crate::fast::symbols::THROW_NPE, 21),
        (crate::fast::symbols::THROW_AIOOBE, 22),
        (crate::fast::symbols::THROW_ARITH, 23),
        (crate::fast::symbols::THROW_STACK_OVERFLOW, 24),
        (crate::fast::symbols::ATHROW, 25),
        (crate::fast::symbols::EXCEPTION_MATCHES, 26),
        (crate::fast::symbols::TAKE_EXCEPTION, 27),
        (crate::fast::symbols::CALL_SYNC_INTRINSIC, 28),
        (crate::fast::symbols::DEOPT_TRAP, 29),
    ];
    let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP,
        &wasm_helper_slots,
        &inliner,
        false,
    )?;
    assert!(!compiled.wasm_bytes.is_empty());
    assert!(!compiled.ic_table.bundled_ic_tables().is_empty());

    // Also validate the multi-function Wasm bundle with wasmparser!
    let mut validator = wasmparser::Validator::new_with_features(
        wasmparser::WasmFeatures::default() | wasmparser::WasmFeatures::TAIL_CALL,
    );
    validator
        .validate_all(&compiled.wasm_bytes)
        .map_err(|e| InternalError(format!("invalid bundled wasm: {e}")))?;

    // Also exercise build_tid_hash_table fallback path (>512 colliding entries -> bucketed hash).
    let many_checks: Vec<(u32, usize)> = (1..=600u32).map(|t| (t * 512, t as usize)).collect();
    let (len, _shift, buckets) = crate::fast::compiler::calls::build_tid_hash_table(&many_checks);
    assert_eq!(len, 512);
    assert_eq!(buckets.iter().map(Vec::len).sum::<usize>(), 600);
    Ok(())
}

#[test]
fn emit_ldc_skips_interned_string_folding_when_constant_pool_is_patched() -> Result<()> {
    struct PatchInliner {
        patched_idx: Option<u16>,
    }
    impl InlineProvider for PatchInliner {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut crate::fast::InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn resolve_interned_string(
            &self,
            _text: &str,
        ) -> Option<(usize, Arc<dyn Any + Send + Sync>)> {
            Some((0x1234_5678, Arc::new(42u32)))
        }
        fn has_constant_pool_patch(&self, _caller_class_ptr: usize, cp_index: u16) -> bool {
            self.patched_idx == Some(cp_index)
        }
    }

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("AnonPatched")?;
    let str_idx = pool.add_string("PLACEHOLDER")?;
    let code_idx = pool.add_utf8("Code")?;
    let name_idx = pool.add_utf8("get")?;
    let desc_idx = pool.add_utf8("()Ljava/lang/Object;")?;
    let instructions = vec![
        Instruction::Ldc(u8::try_from(str_idx)?),
        Instruction::Areturn,
    ];
    let max_stack = instructions.max_stack(&pool)?;
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals: 0,
            code: instructions,
            exception_table: vec![],
            attributes: vec![],
        }],
    };
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![method],
        ..Default::default()
    };

    let compiler = FastCompiler::new()?;
    let isa = compiler.target_isa.as_ref();
    let helpers = HelperDecls::for_target(CompileTarget::Native(isa))?;

    // Unpatched slot folds directly to the interned String pointer (no `ldc_slow` call).
    let unpatched = compile_to_ir_and_code(
        isa,
        &helpers,
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP,
        &PatchInliner { patched_idx: None },
        None,
    )?;
    let unpatched_ir = unpatched.module_ctx.func.display().to_string();
    assert!(
        !unpatched_ir.contains("call fn"),
        "unpatched Constant::String should fold directly without ldc_slow:\n{unpatched_ir}"
    );
    assert!(
        unpatched_ir.contains("0x1234_5678"),
        "unpatched Constant::String should fold the interned string pointer:\n{unpatched_ir}"
    );

    // Patched slot MUST NOT fold the placeholder interned String and MUST emit `LdcIc` + `ldc_slow`.
    let patched = compile_to_ir_and_code(
        isa,
        &helpers,
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP,
        &PatchInliner {
            patched_idx: Some(str_idx),
        },
        None,
    )?;
    let patched_ir = patched.module_ctx.func.display().to_string();
    assert!(
        patched_ir.contains("atomic_load") && patched_ir.contains("call fn"),
        "patched Constant::String must route through LdcIc + ldc_slow:\n{patched_ir}"
    );
    assert!(
        !patched_ir.contains("0x1234_5678"),
        "patched Constant::String must not fold the unpatched interned string pointer:\n{patched_ir}"
    );
    Ok(())
}

#[test]
fn satb_cold_path_and_call_ic_tables_and_refers_to_preserve_acquire_loads() -> Result<()> {
    struct RefFieldAndRefersToInliner;
    impl InlineProvider for RefFieldAndRefersToInliner {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut crate::fast::InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn resolve_instance_field(
            &self,
            _caller_class_ptr: usize,
            _cp_index: u16,
        ) -> Option<crate::fast::ResolvedInstanceField> {
            Some(crate::fast::ResolvedInstanceField {
                byte_offset: 16,
                field_kind: FastFieldKind::Reference,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
        fn resolve_reference_referent_offset(&self) -> Option<u32> {
            Some(16)
        }
    }

    let compiler = FastCompiler::new()?;
    let isa = compiler.target_isa.as_ref();
    let helpers = HelperDecls::for_target(CompileTarget::Native(isa))?;
    let mut heap = TEST_HEAP;
    heap.mark_bitmap_offset = 128;

    // 1. Reference `putfield` must poll `satb_active` via volatile byte load on the hot path and
    //    acquire-reload `satb_active` via `atomic_load.i8` on the cold path before `mark_bitmap`.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SatbHolder")?;
        let fld = pool.add_field_ref(this_class, "next", "Ljava/lang/Object;")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("setNext")?;
        let desc_idx = pool.add_utf8("(LSatbHolder;Ljava/lang/Object;)V")?;
        let instructions = vec![
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Putfield(fld),
            Instruction::Return,
        ];
        let max_stack = instructions.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 2,
                code: instructions,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let built = compile_to_ir_and_code(
            isa,
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            heap,
            &RefFieldAndRefersToInliner,
            None,
        )?;
        let ir = built.module_ctx.func.display().to_string();
        let lines: Vec<&str> = ir.lines().collect();
        let fast_poll_idx = lines
            .iter()
            .position(|line| line.contains("load.i8 notrap aligned volatile"))
            .ok_or_else(|| {
                InternalError(format!(
                    "missing fast-path volatile satb_active load:\n{ir}"
                ))
            })?;
        let acquire_reload_idx = lines
            .iter()
            .position(|line| line.contains("atomic_load.i8 notrap aligned volatile"))
            .ok_or_else(|| {
                InternalError(format!(
                    "missing cold-path acquire atomic_load.i8 of satb_active:\n{ir}"
                ))
            })?;
        let bitmap_load_idx = lines
            .iter()
            .position(|line| line.contains("load.i64 notrap aligned ") && line.contains("+128"))
            .ok_or_else(|| {
                InternalError(format!("missing mark_bitmap load in SATB cold path:\n{ir}"))
            })?;
        assert!(
            fast_poll_idx < acquire_reload_idx && acquire_reload_idx < bitmap_load_idx,
            "expected hot volatile load < cold acquire atomic_load.i8 < mark_bitmap load:\n{ir}"
        );
    }

    // 2. Virtual `invokevirtual` IC dispatch must use `atomic_load` for `fn_ptr`, `pic_ptr`,
    //    and `mega_ptr` so weak-memory-model targets establish Release-Acquire with published code.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("VirtualCaller")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let hash_m = pool.add_method_ref(obj_class, "hashCode", "()I")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("callHash")?;
        let desc_idx = pool.add_utf8("(Ljava/lang/Object;)I")?;
        let instructions = vec![
            Instruction::Aload_0,
            Instruction::Invokevirtual(hash_m),
            Instruction::Ireturn,
        ];
        let max_stack = instructions.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 1,
                code: instructions,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let built = compile_to_ir_and_code(
            isa,
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            heap,
            &NoInline,
            None,
        )?;
        let ir = built.module_ctx.func.display().to_string();
        let atomic_ptr_loads = ir
            .matches("atomic_load.i64 notrap aligned volatile")
            .count();
        assert!(
            atomic_ptr_loads >= 3,
            "expected atomic_load.i64 for CallIc::fn_ptr, pic_ptr, and mega_ptr (got {atomic_ptr_loads}):\n{ir}"
        );
    }

    // 3. `java/lang/ref/Reference.refersTo` fast path must acquire-load `satb_active` via
    //    `atomic_load.i8` before bypassing `reference_lock` to load `Reference.referent`.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("RefCaller")?;
        let ref_class = pool.add_class("java/lang/ref/Reference")?;
        let refers_to = pool.add_method_ref(ref_class, "refersTo", "(Ljava/lang/Object;)Z")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("check")?;
        let desc_idx = pool.add_utf8("(Ljava/lang/ref/Reference;Ljava/lang/Object;)Z")?;
        let instructions = vec![
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Invokevirtual(refers_to),
            Instruction::Ireturn,
        ];
        let max_stack = instructions.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 2,
                code: instructions,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let built = compile_to_ir_and_code(
            isa,
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            heap,
            &RefFieldAndRefersToInliner,
            None,
        )?;
        let ir = built.module_ctx.func.display().to_string();
        assert!(
            ir.contains("atomic_load.i8 notrap aligned volatile"),
            "Reference.refersTo0 fast path must acquire-load satb_active via atomic_load.i8:\n{ir}"
        );
    }

    Ok(())
}
