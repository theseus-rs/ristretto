#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use arbitrary::Arbitrary;
use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::fast::{symbols, FastCompiler, FastJitContext, FlatHeapAbi};
use std::sync::OnceLock;

const FUZZ_HEAP_ABI: FlatHeapAbi = FlatHeapAbi {
    header_size: 16,
    mark_word_offset: 0,
    type_id_offset: 8,
    aux_offset: 12,
    block_mask: 0x7FFF,
    mark_bitmap_offset: 0,
    obj_start_bitmap_offset: 0,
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

extern "C" fn stub_void() {}
extern "C" fn stub_i64() -> i64 {
    0
}
extern "C" fn stub_i32() -> i32 {
    0
}

fn stub_symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        (symbols::SAFEPOINT_POLL, stub_void as *const u8),
        (symbols::SATB_BARRIER, stub_void as *const u8),
        (symbols::CARD_MARK_SLOW, stub_void as *const u8),
        (symbols::ALLOC_OBJECT_SLOW, stub_i64 as *const u8),
        (symbols::NEWARRAY_SLOW, stub_i64 as *const u8),
        (symbols::ANEWARRAY_SLOW, stub_i64 as *const u8),
        (symbols::MULTIANEWARRAY_SLOW, stub_i64 as *const u8),
        (symbols::GETFIELD_SLOW, stub_i64 as *const u8),
        (symbols::PUTFIELD_SLOW, stub_void as *const u8),
        (symbols::GETSTATIC_SLOW, stub_i64 as *const u8),
        (symbols::PUTSTATIC_SLOW, stub_void as *const u8),
        (symbols::AASTORE_SLOW, stub_void as *const u8),
        (symbols::CHECKCAST_SLOW, stub_void as *const u8),
        (symbols::INSTANCEOF_SLOW, stub_i32 as *const u8),
        (symbols::LDC_SLOW, stub_i64 as *const u8),
        (symbols::INVOKE_SLOW, stub_i64 as *const u8),
        (symbols::INVOKEDYNAMIC_SLOW, stub_i64 as *const u8),
        (symbols::MONITORENTER, stub_void as *const u8),
        (symbols::MONITORENTER_STATIC, stub_i64 as *const u8),
        (symbols::MONITOREXIT, stub_void as *const u8),
        (symbols::THROW_NPE, stub_void as *const u8),
        (symbols::THROW_AIOOBE, stub_void as *const u8),
        (symbols::THROW_ARITH, stub_void as *const u8),
        (symbols::THROW_STACK_OVERFLOW, stub_void as *const u8),
        (symbols::ATHROW, stub_void as *const u8),
        (symbols::EXCEPTION_MATCHES, stub_i32 as *const u8),
        (symbols::TAKE_EXCEPTION, stub_i64 as *const u8),
        (symbols::CALL_SYNC_INTRINSIC, stub_i64 as *const u8),
        (symbols::DEOPT_TRAP, stub_i64 as *const u8),
    ]
}

#[derive(Arbitrary, Debug, Clone, Copy)]
enum IntOp {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Ushr,
    Neg,
    I2b,
    I2c,
    I2s,
    Const(i8),
    SwapArgs,
}

#[derive(Arbitrary, Debug)]
struct IntProgram {
    a: i32,
    b: i32,
    ops: Vec<IntOp>,
    loop_iters: u8,
}

fn eval_reference_int(prog: &IntProgram) -> i32 {
    let mut acc = prog.a;
    let mut other = prog.b;
    let iters = i32::from(prog.loop_iters % 16);
    for _ in 0..=iters {
        for &op in prog.ops.iter().take(24) {
            match op {
                IntOp::Add => acc = acc.wrapping_add(other),
                IntOp::Sub => acc = acc.wrapping_sub(other),
                IntOp::Mul => acc = acc.wrapping_mul(other),
                IntOp::And => acc &= other,
                IntOp::Or => acc |= other,
                IntOp::Xor => acc ^= other,
                IntOp::Shl => acc = acc.wrapping_shl((other as u32) & 0x1F),
                IntOp::Shr => acc = acc.wrapping_shr((other as u32) & 0x1F),
                IntOp::Ushr => acc = ((acc as u32).wrapping_shr((other as u32) & 0x1F)) as i32,
                IntOp::Neg => acc = acc.wrapping_neg(),
                IntOp::I2b => acc = i32::from(acc as i8),
                IntOp::I2c => acc = i32::from(acc as u16),
                IntOp::I2s => acc = i32::from(acc as i16),
                IntOp::Const(c) => other = other.wrapping_add(i32::from(c)),
                IntOp::SwapArgs => std::mem::swap(&mut acc, &mut other),
            }
        }
    }
    acc
}

fn build_bytecode(prog: &IntProgram) -> Vec<Instruction> {
    // locals: 0 = acc (a), 1 = other (b), 2 = loop counter
    let mut code = Vec::new();
    let iters = i8::try_from(prog.loop_iters % 16).unwrap_or(0);
    code.push(Instruction::Bipush(iters));
    code.push(Instruction::Istore_2);

    let loop_head_idx = u16::try_from(code.len()).unwrap_or(0);
    for &op in prog.ops.iter().take(24) {
        match op {
            IntOp::Add => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Iadd,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Sub => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Isub,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Mul => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Imul,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::And => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Iand,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Or => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Ior,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Xor => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Ixor,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Shl => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Ishl,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Shr => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Ishr,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Ushr => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Iushr,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Neg => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Ineg,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::I2b => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::I2b,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::I2c => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::I2c,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::I2s => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::I2s,
                    Instruction::Istore_0,
                ]);
            }
            IntOp::Const(c) => {
                code.extend([
                    Instruction::Iload_1,
                    Instruction::Bipush(c),
                    Instruction::Iadd,
                    Instruction::Istore_1,
                ]);
            }
            IntOp::SwapArgs => {
                code.extend([
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Istore_0,
                    Instruction::Istore_1,
                ]);
            }
        }
    }
    code.push(Instruction::Iinc(2, -1));
    code.push(Instruction::Iload_2);
    code.push(Instruction::Ifge(i16::try_from(loop_head_idx).unwrap_or(0)));
    code.push(Instruction::Iload_0);
    code.push(Instruction::Ireturn);
    code
}

fn compiler() -> &'static FastCompiler {
    static COMPILER: OnceLock<FastCompiler> = OnceLock::new();
    COMPILER.get_or_init(|| FastCompiler::new().expect("FastCompiler init"))
}

fuzz_target!(|prog: IntProgram| {
    let instructions = build_bytecode(&prog);
    let mut constant_pool = ConstantPool::default();
    let Ok(this_class) = constant_pool.add_class("FuzzJit") else {
        return;
    };
    let Ok(code_index) = constant_pool.add_utf8("Code") else {
        return;
    };
    let Ok(name_index) = constant_pool.add_utf8("eval") else {
        return;
    };
    let Ok(descriptor_index) = constant_pool.add_utf8("(II)I") else {
        return;
    };
    let Ok(max_stack) = instructions.max_stack(&constant_pool) else {
        return;
    };
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };
    let Ok(max_locals) = instructions.max_locals(&constant_pool, &method) else {
        return;
    };
    method.attributes.push(Attribute::Code {
        name_index: code_index,
        max_stack,
        max_locals: max_locals.max(3),
        code: instructions,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let class_file = ClassFile {
        constant_pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![method],
        ..Default::default()
    };
    if class_file.verify().is_err() {
        return;
    }

    let Ok(func) = compiler().compile(
        &class_file,
        &class_file.methods[0],
        0x1000,
        0x2000,
        FUZZ_HEAP_ABI,
        &stub_symbols(),
    ) else {
        return;
    };

    let zero_flag = 0u8;
    let mut ctx = FastJitContext {
        tlab_cursor: std::ptr::null_mut(),
        tlab_limit: std::ptr::null_mut(),
        tlab_span_start: std::ptr::null_mut(),
        alloc_mark_word: 0,
        local_alloc_objects: 0,
        safepoint_flag: &zero_flag,
        satb_active: &zero_flag,
        card_table_bias: std::ptr::null_mut(),
        arena_base: 0,
        arena_len: 0,
        shadow_frame_top: std::ptr::null(),
        pending_exception: 0,
        vm_ctx: std::ptr::null_mut(),
        object_array_type_id: 0,
        call_depth: 0,
        vector_tids: std::ptr::null(),
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
        jit_stack_ptr: std::ptr::null_mut(),
        coop_budget: 0,
        coop_yield_pending: 0,
        bias_mark_pattern: 0,
        class_mirrors: std::ptr::null(),
        native_mem_occupancy: std::ptr::null(),
        cached_jni_env: std::ptr::null_mut(),
        gc_slot_state: std::ptr::null_mut(),
        gc_slot_shadow_frame_top: std::ptr::null_mut(),
        gc_slot_tlab_epoch: std::ptr::null(),
        instance_meta: std::ptr::null(),
        primary_displays: std::ptr::null(),
    };

    let expected = eval_reference_int(&prog);
    // SAFETY: `ctx` is initialized for pure integer execution matching `(II)I`.
    let actual = unsafe {
        func.call_raw(
            &mut ctx,
            &[u64::from(prog.a as u32), u64::from(prog.b as u32)],
        ) as i32
    };
    assert_eq!(
        actual, expected,
        "JIT vs reference mismatch for a={}, b={}, iters={}, ops={:?}",
        prog.a, prog.b, prog.loop_iters, prog.ops
    );
});
