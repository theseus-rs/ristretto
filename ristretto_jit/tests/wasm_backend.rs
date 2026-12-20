#![cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::panic_in_result_fn,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::unwrap_in_result,
    clippy::unwrap_used,
    reason = "Wasmtime execution harness directly manipulates 32-bit linear-memory layouts and asserts exact results"
)]

use ristretto_classfile::attributes::{
    ArrayType, Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags, Version,
};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    AbiLayout, DeoptReason, FastCompiler, FastFieldKind, FastJitContext, FastValueKind,
    FlatHeapAbi, InlineCalleeCallback, InlineCalleeKind, InlineProvider, ResolvedAllocInfo,
    ResolvedFieldLayout, ResolvedInstanceField, symbols,
};
use std::sync::Arc;
use wasmparser::{Validator, WasmFeatures};
use wasmtime::{
    Caller, Config, Engine, Func, FuncType, Instance, Memory, MemoryType, Module, Ref, RefType,
    Store, Table, TableType, Tag, TagType, ValType,
};

const TEST_HEAP_ABI: FlatHeapAbi = FlatHeapAbi {
    header_size: 16,
    mark_word_offset: 0,
    type_id_offset: 8,
    aux_offset: 12,
    block_mask: 0x7FFF,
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

const CTX_ADDR: u32 = 0x1000;
const SAFEPOINT_FLAG_ADDR: u32 = 0x1800;
const SATB_FLAG_ADDR: u32 = 0x1804;
const JIT_STACK_BASE: u32 = 0x4000;
const TLAB_BLOCK_BASE: u32 = 0x20000; // 32 KiB aligned (`block_mask = 0x7FFF`)
const TLAB_START: u32 = TLAB_BLOCK_BASE + 0x200; // past 512-byte obj_start_bitmap
const TLAB_END: u32 = TLAB_BLOCK_BASE + 0x7F00;
const CARD_TABLE_BASE: u32 = 0x30000;
const ARGS_BUF_ADDR: u32 = 0x50000;

const EXC_NPE: u64 = 0x1111_0001;
const EXC_AIOOBE: u64 = 0x1111_0002;
const EXC_ARITH: u64 = 0x1111_0003;
const EXC_SOE: u64 = 0x1111_0004;

#[derive(Default)]
struct HarnessState {
    memory: Option<Memory>,
    safepoint_polls: u32,
    satb_calls: u32,
    card_slow_calls: u32,
    npe_count: u32,
    aioobe_count: u32,
    arith_count: u32,
    monitorenter_slow: u32,
    monitorexit_slow: u32,
    intrinsic_calls: u32,
    last_intrinsic_desc: u32,
    last_intrinsic_args: Vec<u64>,
    refill_coop_budget: u32,
    trigger_coop_yield_after_polls: Option<u32>,
    monitorenter_triggers_coop_yield: bool,
    exception_matches_result: i32,
    deopt_calls: Vec<(i32, Vec<u64>)>,
}

impl HarnessState {
    fn mem(&self) -> Memory {
        self.memory.expect("memory initialized")
    }
}

struct WasmHarness {
    engine: Engine,
    store: Store<HarnessState>,
    memory: Memory,
    table: Table,
    exc_tag: Tag,
    helper_slots: Vec<(&'static str, u32)>,
    next_slot: u32,
}

impl WasmHarness {
    fn new() -> Self {
        let mut config = Config::new();
        config.wasm_simd(true);
        config.wasm_tail_call(true);
        config.wasm_exceptions(true);
        let engine = Engine::new(&config).expect("wasmtime engine");
        let mut store = Store::new(
            &engine,
            HarnessState {
                refill_coop_budget: 65_536,
                exception_matches_result: 1,
                ..Default::default()
            },
        );
        let memory =
            Memory::new(&mut store, MemoryType::new(16, None).expect("mem type")).expect("memory");
        store.data_mut().memory = Some(memory);
        let table = Table::new(
            &mut store,
            TableType::new(RefType::FUNCREF, 128, None).expect("table type"),
            Ref::Func(None),
        )
        .expect("table");
        let tag_ty = TagType::new(FuncType::new(&engine, [ValType::I64], []));
        let exc_tag = Tag::new(&mut store, &tag_ty).expect("exc tag");

        let mut harness = Self {
            engine,
            store,
            memory,
            table,
            exc_tag,
            helper_slots: Vec::new(),
            next_slot: 1,
        };
        harness.install_default_helpers();
        harness.reset_ctx();
        harness
    }

    fn write_u32(&mut self, addr: u32, val: u32) {
        self.memory
            .write(&mut self.store, addr as usize, &val.to_le_bytes())
            .expect("write u32");
    }

    fn write_u64(&mut self, addr: u32, val: u64) {
        self.memory
            .write(&mut self.store, addr as usize, &val.to_le_bytes())
            .expect("write u64");
    }

    fn read_u8(&self, addr: u32) -> u8 {
        let mut buf = [0u8; 1];
        self.memory
            .read(&self.store, addr as usize, &mut buf)
            .expect("read u8");
        buf[0]
    }

    fn read_u32(&self, addr: u32) -> u32 {
        let mut buf = [0u8; 4];
        self.memory
            .read(&self.store, addr as usize, &mut buf)
            .expect("read u32");
        u32::from_le_bytes(buf)
    }

    fn read_u64(&self, addr: u32) -> u64 {
        let mut buf = [0u8; 8];
        self.memory
            .read(&self.store, addr as usize, &mut buf)
            .expect("read u64");
        u64::from_le_bytes(buf)
    }

    fn reset_ctx(&mut self) {
        let zero_ctx = [0u8; 256];
        self.memory
            .write(&mut self.store, CTX_ADDR as usize, &zero_ctx)
            .expect("zero ctx");
        // Zero TLAB bitmap + card table.
        let zeros = vec![0u8; 0x8000];
        self.memory
            .write(&mut self.store, TLAB_BLOCK_BASE as usize, &zeros)
            .expect("zero tlab");
        self.memory
            .write(&mut self.store, CARD_TABLE_BASE as usize, &zeros)
            .expect("zero cards");
        self.write_u32(SAFEPOINT_FLAG_ADDR, 0);
        self.write_u32(SATB_FLAG_ADDR, 0);

        let abi = AbiLayout::WASM32;
        self.write_u32(CTX_ADDR + abi.ctx_tlab_cursor as u32, TLAB_START);
        self.write_u32(CTX_ADDR + abi.ctx_tlab_limit as u32, TLAB_END);
        self.write_u64(CTX_ADDR + abi.ctx_alloc_mark_word as u32, 0);
        self.write_u32(
            CTX_ADDR + abi.ctx_safepoint_flag as u32,
            SAFEPOINT_FLAG_ADDR,
        );
        self.write_u32(CTX_ADDR + abi.ctx_satb_active as u32, SATB_FLAG_ADDR);
        self.write_u32(CTX_ADDR + abi.ctx_card_table_bias as u32, CARD_TABLE_BASE);
        self.write_u32(CTX_ADDR + abi.ctx_arena_base as u32, 0);
        self.write_u32(CTX_ADDR + abi.ctx_arena_len as u32, 0x10_0000);
        self.write_u32(CTX_ADDR + abi.ctx_object_array_type_id as u32, 99);
        self.write_u32(CTX_ADDR + abi.ctx_jit_stack_ptr as u32, JIT_STACK_BASE);
        self.write_u32(CTX_ADDR + abi.ctx_coop_budget as u32, 65_536);

        let st = self.store.data_mut();
        st.safepoint_polls = 0;
        st.satb_calls = 0;
        st.card_slow_calls = 0;
        st.npe_count = 0;
        st.aioobe_count = 0;
        st.arith_count = 0;
        st.monitorenter_slow = 0;
        st.monitorexit_slow = 0;
        st.intrinsic_calls = 0;
        st.last_intrinsic_args.clear();
        st.trigger_coop_yield_after_polls = None;
        st.monitorenter_triggers_coop_yield = false;
        st.deopt_calls.clear();
    }

    fn pending_exception(&self) -> u64 {
        self.read_u64(CTX_ADDR + AbiLayout::WASM32.ctx_pending_exception as u32)
    }

    fn tlab_cursor(&self) -> u32 {
        self.read_u32(CTX_ADDR + AbiLayout::WASM32.ctx_tlab_cursor as u32)
    }

    fn jit_stack_ptr(&self) -> u32 {
        self.read_u32(CTX_ADDR + AbiLayout::WASM32.ctx_jit_stack_ptr as u32)
    }

    fn register_helper(&mut self, name: &'static str, func: Func) -> u32 {
        let slot = self.next_slot;
        self.next_slot += 1;
        self.table
            .set(&mut self.store, u64::from(slot), Ref::Func(Some(func)))
            .expect("set helper slot");
        self.helper_slots.push((name, slot));
        slot
    }

    fn install_default_helpers(&mut self) {
        let f_safepoint = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32| {
                let mem = caller.data().mem();
                caller.data_mut().safepoint_polls += 1;
                let polls = caller.data().safepoint_polls;
                let refill = caller.data().refill_coop_budget;
                let trigger = caller.data().trigger_coop_yield_after_polls;
                let abi = AbiLayout::WASM32;
                mem.write(
                    &mut caller,
                    (ctx as u32 + abi.ctx_coop_budget as u32) as usize,
                    &refill.to_le_bytes(),
                )
                .expect("refill coop");
                if let Some(limit) = trigger
                    && polls >= limit
                {
                    mem.write(
                        &mut caller,
                        (ctx as u32 + abi.ctx_pending_exception as u32) as usize,
                        &FastJitContext::COOP_YIELD_SENTINEL.to_le_bytes(),
                    )
                    .expect("set coop sentinel");
                }
            },
        );
        self.register_helper(symbols::SAFEPOINT_POLL, f_safepoint);

        let f_satb = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, _ctx: i32, _old: i64| {
                caller.data_mut().satb_calls += 1;
            },
        );
        self.register_helper(symbols::SATB_BARRIER, f_satb);

        let f_card = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, _ctx: i32, _obj: i64, _val: i64| {
                caller.data_mut().card_slow_calls += 1;
            },
        );
        self.register_helper(symbols::CARD_MARK_SLOW, f_card);

        let f_alloc_obj = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _ic: i32, _tbl: i32| -> i64 { 0 },
        );
        self.register_helper(symbols::ALLOC_OBJECT_SLOW, f_alloc_obj);

        let f_newarray = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _at: i32, _len: i32| -> i64 { 0 },
        );
        self.register_helper(symbols::NEWARRAY_SLOW, f_newarray);

        let f_anewarray = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _len: i32, _ic: i32, _tbl: i32| -> i64 {
                0
            },
        );
        self.register_helper(symbols::ANEWARRAY_SLOW, f_anewarray);

        let f_multi = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _dims: i32, _nd: i32| -> i64 { 0 },
        );
        self.register_helper(symbols::MULTIANEWARRAY_SLOW, f_multi);

        let f_getfield = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _obj: i64, _ic: i32, _tbl: i32| -> i64 {
                0
            },
        );
        self.register_helper(symbols::GETFIELD_SLOW, f_getfield);

        let f_putfield = Func::wrap(
            &mut self.store,
            |_ctx: i32,
             _bci: i32,
             _cls: i32,
             _cp: i32,
             _obj: i64,
             _val: i64,
             _ic: i32,
             _tbl: i32| {},
        );
        self.register_helper(symbols::PUTFIELD_SLOW, f_putfield);

        let f_getstatic = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _ic: i32, _tbl: i32| -> i64 { 0 },
        );
        self.register_helper(symbols::GETSTATIC_SLOW, f_getstatic);

        let f_putstatic = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _val: i64, _ic: i32, _tbl: i32| {},
        );
        self.register_helper(symbols::PUTSTATIC_SLOW, f_putstatic);

        let f_aastore = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _arr: i64, _idx: i32, _val: i64, _ic: i32| {},
        );
        self.register_helper(symbols::AASTORE_SLOW, f_aastore);

        let f_checkcast = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _obj: i64, _ic: i32, _tbl: i32| {},
        );
        self.register_helper(symbols::CHECKCAST_SLOW, f_checkcast);

        let f_instanceof = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _obj: i64, _ic: i32, _tbl: i32| -> i32 {
                0
            },
        );
        self.register_helper(symbols::INSTANCEOF_SLOW, f_instanceof);

        let f_ldc = Func::wrap(
            &mut self.store,
            |_ctx: i32, _bci: i32, _cls: i32, _cp: i32, _ic: i32, _tbl: i32| -> i64 { 0 },
        );
        self.register_helper(symbols::LDC_SLOW, f_ldc);

        let f_invoke = Func::wrap(
            &mut self.store,
            |_ctx: i32,
             _bci: i32,
             _cls: i32,
             _kind: i32,
             _cp: i32,
             _args: i32,
             _ic: i32,
             _tbl: i32,
             _n: i32|
             -> i64 { 0 },
        );
        self.register_helper(symbols::INVOKE_SLOW, f_invoke);

        let f_indy = Func::wrap(
            &mut self.store,
            |_ctx: i32,
             _bci: i32,
             _cls: i32,
             _m: i32,
             _cp: i32,
             _args: i32,
             _ic: i32,
             _tbl: i32,
             _n: i32|
             -> i64 { 0 },
        );
        self.register_helper(symbols::INVOKEDYNAMIC_SLOW, f_indy);

        let f_monenter = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32, _bci: i32, _obj: i64| {
                caller.data_mut().monitorenter_slow += 1;
                if caller.data().monitorenter_triggers_coop_yield {
                    let mem = caller.data().mem();
                    mem.write(
                        &mut caller,
                        (ctx as usize) + (AbiLayout::WASM32.ctx_pending_exception as usize),
                        &FastJitContext::COOP_YIELD_SENTINEL.to_le_bytes(),
                    )
                    .unwrap();
                }
            },
        );
        self.register_helper(symbols::MONITORENTER, f_monenter);

        let f_monenter_static = Func::wrap(&mut self.store, |_ctx: i32, _cls: i32| -> i64 { 0 });
        self.register_helper(symbols::MONITORENTER_STATIC, f_monenter_static);

        let f_monexit = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, _ctx: i32, _bci: i32, _obj: i64| {
                caller.data_mut().monitorexit_slow += 1;
            },
        );
        self.register_helper(symbols::MONITOREXIT, f_monexit);

        let f_npe = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32, _bci: i32| {
                caller.data_mut().npe_count += 1;
                let mem = caller.data().mem();
                mem.write(
                    &mut caller,
                    (ctx as u32 + AbiLayout::WASM32.ctx_pending_exception as u32) as usize,
                    &EXC_NPE.to_le_bytes(),
                )
                .expect("write npe");
            },
        );
        self.register_helper(symbols::THROW_NPE, f_npe);

        let f_aioobe = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32, _bci: i32, _idx: i32, _len: i32| {
                caller.data_mut().aioobe_count += 1;
                let mem = caller.data().mem();
                mem.write(
                    &mut caller,
                    (ctx as u32 + AbiLayout::WASM32.ctx_pending_exception as u32) as usize,
                    &EXC_AIOOBE.to_le_bytes(),
                )
                .expect("write aioobe");
            },
        );
        self.register_helper(symbols::THROW_AIOOBE, f_aioobe);

        let f_arith = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32, _bci: i32| {
                caller.data_mut().arith_count += 1;
                let mem = caller.data().mem();
                mem.write(
                    &mut caller,
                    (ctx as u32 + AbiLayout::WASM32.ctx_pending_exception as u32) as usize,
                    &EXC_ARITH.to_le_bytes(),
                )
                .expect("write arith");
            },
        );
        self.register_helper(symbols::THROW_ARITH, f_arith);

        let f_soe = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32, _bci: i32| {
                let mem = caller.data().mem();
                mem.write(
                    &mut caller,
                    (ctx as u32 + AbiLayout::WASM32.ctx_pending_exception as u32) as usize,
                    &EXC_SOE.to_le_bytes(),
                )
                .expect("write soe");
            },
        );
        self.register_helper(symbols::THROW_STACK_OVERFLOW, f_soe);

        let f_athrow = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32, _bci: i32, exc: i64| {
                let mem = caller.data().mem();
                let exc_val = if exc == 0 { EXC_NPE } else { exc as u64 };
                mem.write(
                    &mut caller,
                    (ctx as u32 + AbiLayout::WASM32.ctx_pending_exception as u32) as usize,
                    &exc_val.to_le_bytes(),
                )
                .expect("write athrow");
            },
        );
        self.register_helper(symbols::ATHROW, f_athrow);

        let f_exc_matches = Func::wrap(
            &mut self.store,
            |caller: Caller<'_, HarnessState>, _ctx: i32, _cls: i32, _cp: i32| -> i32 {
                caller.data().exception_matches_result
            },
        );
        self.register_helper(symbols::EXCEPTION_MATCHES, f_exc_matches);

        let f_take_exc = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, ctx: i32| -> i64 {
                let mem = caller.data().mem();
                let off = (ctx as u32 + AbiLayout::WASM32.ctx_pending_exception as u32) as usize;
                let mut buf = [0u8; 8];
                mem.read(&caller, off, &mut buf).expect("read exc");
                mem.write(&mut caller, off, &0u64.to_le_bytes())
                    .expect("clear exc");
                i64::from_le_bytes(buf)
            },
        );
        self.register_helper(symbols::TAKE_EXCEPTION, f_take_exc);

        let f_intrinsic = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>, _ctx: i32, desc: i32, args_ptr: i32| -> i64 {
                let mem = caller.data().mem();
                caller.data_mut().intrinsic_calls += 1;
                caller.data_mut().last_intrinsic_desc = desc as u32;
                let arity = (desc as u32) & 0xFF;
                let mut sum = 0i64;
                let mut args = Vec::with_capacity(arity as usize);
                if args_ptr != 0 {
                    for i in 0..arity {
                        let mut buf = [0u8; 8];
                        mem.read(&caller, (args_ptr as u32 + i * 8) as usize, &mut buf)
                            .expect("read intrinsic arg");
                        let v = u64::from_le_bytes(buf);
                        args.push(v);
                        sum = sum.wrapping_add(v as i64);
                    }
                }
                caller.data_mut().last_intrinsic_args = args;
                sum
            },
        );
        self.register_helper(symbols::CALL_SYNC_INTRINSIC, f_intrinsic);

        let f_deopt = Func::wrap(
            &mut self.store,
            |mut caller: Caller<'_, HarnessState>,
             _ctx: i32,
             site: i32,
             _tbl: i32,
             vals_ptr: i32,
             nvals: i32|
             -> i64 {
                let mem = caller.data().mem();
                let mut vals = Vec::with_capacity(usize::try_from(nvals).unwrap_or(0));
                if vals_ptr != 0 && nvals > 0 {
                    for i in 0..(nvals as u32) {
                        let mut buf = [0u8; 8];
                        mem.read(&caller, (vals_ptr as u32 + i * 8) as usize, &mut buf)
                            .expect("read deopt val");
                        vals.push(u64::from_le_bytes(buf));
                    }
                }
                caller.data_mut().deopt_calls.push((site, vals));
                0
            },
        );
        self.register_helper(symbols::DEOPT_TRAP, f_deopt);

        let f_frem = Func::wrap(&mut self.store, |a: f32, b: f32| -> f32 { a % b });
        self.register_helper(symbols::FREM, f_frem);

        let f_drem = Func::wrap(&mut self.store, |a: f64, b: f64| -> f64 { a % b });
        self.register_helper(symbols::DREM, f_drem);

        let f_sin = Func::wrap(&mut self.store, |a: f64| -> f64 { libm::sin(a) });
        self.register_helper(symbols::SIN, f_sin);

        let f_cos = Func::wrap(&mut self.store, |a: f64| -> f64 { libm::cos(a) });
        self.register_helper(symbols::COS, f_cos);
    }

    fn validate_and_instantiate(&mut self, wasm_bytes: &[u8]) -> (Instance, Func, u32) {
        let mut validator = Validator::new_with_features(WasmFeatures::all());
        if let Err(err) = validator.validate_all(wasm_bytes) {
            let mut dump = String::new();
            for payload in wasmparser::Parser::new(0).parse_all(wasm_bytes) {
                if let Ok(wasmparser::Payload::CodeSectionEntry(body)) = payload {
                    let reader = body.get_operators_reader().expect("ops reader");
                    for (op, off) in reader.into_iter_with_offsets().flatten() {
                        use std::fmt::Write;
                        let _ = writeln!(dump, "  {off:4}: {op:?}");
                    }
                }
            }
            panic!("emitted .wasm module failed wasmparser validation: {err}\n{dump}");
        }
        let module = Module::new(&self.engine, wasm_bytes).expect("wasmtime compile");
        let mut imports = Vec::new();
        for imp in module.imports() {
            match (imp.module(), imp.name()) {
                ("env", "memory") => imports.push(self.memory.into()),
                ("env", "__indirect_function_table") => imports.push(self.table.into()),
                ("env", "__ristretto_exc_tag") => imports.push(self.exc_tag.into()),
                (m, n) => panic!("unexpected import {m}.{n}"),
            }
        }
        let instance = Instance::new(&mut self.store, &module, &imports).expect("instantiate");
        let func = instance.get_func(&mut self.store, "f").expect("export f");
        let slot = self.next_slot;
        self.next_slot += 1;
        self.table
            .set(&mut self.store, u64::from(slot), Ref::Func(Some(func)))
            .expect("install function slot");
        (instance, func, slot)
    }

    fn compile_and_install(
        &mut self,
        cf: &ClassFile<'_>,
        method_idx: usize,
        inliner: &dyn InlineProvider,
    ) -> Func {
        let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
            cf,
            &cf.methods[method_idx],
            0x1000,
            0x2000,
            TEST_HEAP_ABI,
            &self.helper_slots,
            inliner,
            true,
        )
        .expect("compile_wasm_bytes_with_inliner");
        let (_inst, func, _slot) = self.validate_and_instantiate(&compiled.wasm_bytes);
        func
    }

    fn call0(&mut self, func: &Func) -> i64 {
        let typed = func.typed::<i32, i64>(&self.store).expect("sig0");
        typed.call(&mut self.store, CTX_ADDR as i32).expect("call0")
    }

    fn call1(&mut self, func: &Func, a0: i64) -> i64 {
        let typed = func.typed::<(i32, i64), i64>(&self.store).expect("sig1");
        typed
            .call(&mut self.store, (CTX_ADDR as i32, a0))
            .expect("call1")
    }

    fn call2(&mut self, func: &Func, a0: i64, a1: i64) -> i64 {
        let typed = func
            .typed::<(i32, i64, i64), i64>(&self.store)
            .expect("sig2");
        typed
            .call(&mut self.store, (CTX_ADDR as i32, a0, a1))
            .expect("call2")
    }

    fn call3(&mut self, func: &Func, a0: i64, a1: i64, a2: i64) -> i64 {
        let typed = func
            .typed::<(i32, i64, i64, i64), i64>(&self.store)
            .expect("sig3");
        typed
            .call(&mut self.store, (CTX_ADDR as i32, a0, a1, a2))
            .expect("call3")
    }
}

struct TierInliner(bool);

impl InlineProvider for TierInliner {
    fn with_inline_callee(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        false
    }

    fn is_tier2(&self) -> bool {
        self.0
    }
}

fn make_single_method_class(
    class_name: &str,
    method_name: &str,
    descriptor: &str,
    code: Vec<Instruction>,
    exception_table: Vec<ExceptionTableEntry>,
    extra_setup: impl FnOnce(&mut ConstantPool<'_>) -> Result<()>,
) -> Result<ClassFile<'static>> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class(class_name)?;
    let obj_class = pool.add_class("java/lang/Object")?;
    let code_idx = pool.add_utf8("Code")?;
    let name_idx = pool.add_utf8(method_name)?;
    let desc_idx = pool.add_utf8(descriptor)?;
    extra_setup(&mut pool)?;
    let max_stack = code.max_stack(&pool)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: Vec::new(),
    };
    let max_locals = code.max_locals(&pool, &method)?;
    method.attributes.push(Attribute::Code {
        name_index: code_idx,
        max_stack,
        max_locals,
        code,
        exception_table,
        attributes: Vec::new(),
    });
    Ok(ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        super_class: obj_class,
        methods: vec![method],
        ..Default::default()
    })
}

#[test]
fn primitives_and_edge_cases_tier1_and_tier2() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        let inliner = TierInliner(tier2);

        // 1. idiv / irem including MIN_VALUE / -1 and divide-by-zero throw
        let cf_div = make_single_method_class(
            "DivRem",
            "div",
            "(II)I",
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_div = h.compile_and_install(&cf_div, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call2(&f_div, 100, 7) as i32, 14);
        assert_eq!(h.call2(&f_div, i64::from(i32::MIN), -1) as i32, i32::MIN);
        assert_eq!(h.pending_exception(), 0);
        let _ = h.call2(&f_div, 42, 0);
        assert_eq!(h.pending_exception(), EXC_ARITH);
        assert_eq!(h.store.data().arith_count, 1);

        let cf_rem = make_single_method_class(
            "DivRem",
            "rem",
            "(II)I",
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Irem,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_rem = h.compile_and_install(&cf_rem, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call2(&f_rem, -100, 7) as i32, -2);
        assert_eq!(h.call2(&f_rem, i64::from(i32::MIN), -1) as i32, 0);

        // 2. Long div/rem + lcmp + shifts
        let cf_ldiv = make_single_method_class(
            "LongOps",
            "ldiv",
            "(JJ)J",
            vec![
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Ldiv,
                Instruction::Lreturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_ldiv = h.compile_and_install(&cf_ldiv, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call2(&f_ldiv, i64::MIN, -1), i64::MIN);
        assert_eq!(h.call2(&f_ldiv, 1_000_000_000_000, -3), -333_333_333_333);

        let cf_lshift = make_single_method_class(
            "LongOps",
            "shifts",
            "(JI)J",
            vec![
                Instruction::Lload_0,
                Instruction::Iload_2,
                Instruction::Lshl,
                Instruction::Iload_2,
                Instruction::Lushr,
                Instruction::Lreturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_lshift = h.compile_and_install(&cf_lshift, 0, &inliner);
        h.reset_ctx();
        assert_eq!(
            h.call2(&f_lshift, -1i64, 65), // shift & 63 == 1
            ((-1i64).wrapping_shl(1) as u64 >> 1) as i64
        );

        // 3. Double math, drem helper, dcmpg/dcmpl NaN, d2i saturation
        let cf_fp = make_single_method_class(
            "FpOps",
            "dremAdd",
            "(DD)D",
            vec![
                Instruction::Dload_0,
                Instruction::Dload_2,
                Instruction::Drem,
                Instruction::Dload_0,
                Instruction::Dadd,
                Instruction::Dreturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_fp = h.compile_and_install(&cf_fp, 0, &inliner);
        h.reset_ctx();
        let res = f64::from_bits(
            h.call2(&f_fp, 10.5f64.to_bits() as i64, 3.0f64.to_bits() as i64) as u64,
        );
        assert!((res - (10.5 % 3.0 + 10.5)).abs() < 1e-12);

        let cf_d2i = make_single_method_class(
            "FpOps",
            "d2i",
            "(D)I",
            vec![Instruction::Dload_0, Instruction::D2i, Instruction::Ireturn],
            vec![],
            |_| Ok(()),
        )?;
        let f_d2i = h.compile_and_install(&cf_d2i, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_d2i, f64::NAN.to_bits() as i64) as i32, 0);
        assert_eq!(
            h.call1(&f_d2i, f64::INFINITY.to_bits() as i64) as i32,
            i32::MAX
        );
        assert_eq!(
            h.call1(&f_d2i, f64::NEG_INFINITY.to_bits() as i64) as i32,
            i32::MIN
        );

        let cf_dcmp = make_single_method_class(
            "FpOps",
            "dcmp",
            "(DD)I",
            vec![
                Instruction::Dload_0,
                Instruction::Dload_2,
                Instruction::Dcmpg,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_dcmp = h.compile_and_install(&cf_dcmp, 0, &inliner);
        h.reset_ctx();
        assert_eq!(
            h.call2(&f_dcmp, f64::NAN.to_bits() as i64, 1.0f64.to_bits() as i64) as i32,
            1
        );
        assert_eq!(
            h.call2(&f_dcmp, 2.0f64.to_bits() as i64, 3.0f64.to_bits() as i64) as i32,
            -1
        );

        // 4. Math.sin + Integer.numberOfLeadingZeros intrinsics
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("Intrinsics")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let integer_cls = pool.add_class("java/lang/Integer")?;
        let clz_ref = pool.add_method_ref(integer_cls, "numberOfLeadingZeros", "(I)I")?;
        let bitcnt_ref = pool.add_method_ref(integer_cls, "bitCount", "(I)I")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("bits")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let code = vec![
            Instruction::Iload_0,
            Instruction::Invokestatic(clz_ref),
            Instruction::Iload_0,
            Instruction::Invokestatic(bitcnt_ref),
            Instruction::Iadd,
            Instruction::Ireturn,
        ];
        let max_stack = code.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 1,
                code,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf_int = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let f_bits = h.compile_and_install(&cf_int, 0, &inliner);
        h.reset_ctx();
        let v: i32 = 0x00F0_1234;
        assert_eq!(
            h.call1(&f_bits, i64::from(v)) as i32,
            (v.leading_zeros() + v.count_ones()) as i32
        );
    }
    Ok(())
}

#[test]
fn loops_switches_phi_swaps_and_rce_tier1_and_tier2() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        let inliner = TierInliner(tier2);

        // 1. Iterative Fibonacci (parallel phi swap: a, b = b, a + b)
        // Byte offsets:
        //  0: iconst_0 (1)   1: istore_1 (1)   2: iconst_1 (1)   3: istore_2 (1)
        //  4: iload_0 (1)    5: ifle +15->20 (3)
        //  8: iload_1 (1)    9: iload_2 (1)   10: iadd (1)      11: istore_3 (1)
        // 12: iload_2 (1)   13: istore_1 (1)  14: iload_3 (1)   15: istore_2 (1)
        // 16: iinc 0 -1 (3) 19: goto -15->4 (3)
        // 22: iload_1 (1)   23: ireturn (1)
        // Wait: 19 + 3 = 22 -> ifle at 5 needs +17 (5 + 17 = 22)!
        let fib_code = vec![
            Instruction::Iconst_0,    // 0 (1)
            Instruction::Istore_1,    // 1 (1)
            Instruction::Iconst_1,    // 2 (1)
            Instruction::Istore_2,    // 3 (1)
            Instruction::Iload_0,     // 4 (1)
            Instruction::Ifle(17),    // 5 (3) -> 22
            Instruction::Iload_1,     // 8 (1)
            Instruction::Iload_2,     // 9 (1)
            Instruction::Iadd,        // 10 (1)
            Instruction::Istore_3,    // 11 (1)
            Instruction::Iload_2,     // 12 (1)
            Instruction::Istore_1,    // 13 (1)
            Instruction::Iload_3,     // 14 (1)
            Instruction::Istore_2,    // 15 (1)
            Instruction::Iinc(0, -1), // 16 (3)
            Instruction::Goto(-15),   // 19 (3) -> 4
            Instruction::Iload_1,     // 22 (1)
            Instruction::Ireturn,     // 23 (1)
        ];
        let cf_fib =
            make_single_method_class("Loops", "fib", "(I)I", fib_code, vec![], |_| Ok(()))?;
        let f_fib = h.compile_and_install(&cf_fib, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_fib, 0) as i32, 0);
        assert_eq!(h.call1(&f_fib, 1) as i32, 1);
        assert_eq!(h.call1(&f_fib, 10) as i32, 55);
        assert_eq!(h.call1(&f_fib, 20) as i32, 6765);

        // 2. tableswitch + lookupswitch
        // Byte offsets for tableswitch at byte 1 (opcode=1, 2 bytes padding to align 4 -> 4,
        // default(4) + low(4) + high(4) + 3*offsets(12) = 24 bytes -> total 1+2+24 = 27 bytes -> ends at 28!):
        //  0: iload_0 (1)
        //  1: tableswitch (27 bytes: 1..28) -> relative to byte 1:
        //     28 (+27): bipush 11 (2)  30: ireturn (1)
        //     31 (+30): bipush 22 (2)  33: ireturn (1)
        //     34 (+33): bipush 33 (2)  36: ireturn (1)
        //     37 (+36): bipush 99 (2)  39: ireturn (1)
        let tswitch_code = vec![
            Instruction::Iload_0, // 0
            Instruction::Tableswitch(Box::new(ristretto_classfile::attributes::TableSwitch {
                default: 36,
                low: -1,
                high: 1,
                offsets: vec![27, 30, 33],
            })), // 1 (27B -> 28)
            Instruction::Bipush(11), // 28
            Instruction::Ireturn, // 30
            Instruction::Bipush(22), // 31
            Instruction::Ireturn, // 33
            Instruction::Bipush(33), // 34
            Instruction::Ireturn, // 36
            Instruction::Bipush(99), // 37
            Instruction::Ireturn, // 39
        ];
        let cf_ts =
            make_single_method_class("Switches", "ts", "(I)I", tswitch_code, vec![], |_| Ok(()))?;
        let f_ts = h.compile_and_install(&cf_ts, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_ts, -1) as i32, 11);
        assert_eq!(h.call1(&f_ts, 0) as i32, 22);
        assert_eq!(h.call1(&f_ts, 1) as i32, 33);
        assert_eq!(h.call1(&f_ts, 42) as i32, 99);

        // Byte offsets for lookupswitch at byte 1: opcode(1) + pad(2) + default(4) + npairs(4) + 2*8(16) = 27 -> ends at 28!
        let mut pairs = indexmap::IndexMap::new();
        pairs.insert(-100, 27);
        pairs.insert(500, 30);
        let lswitch_code = vec![
            Instruction::Iload_0, // 0
            Instruction::Lookupswitch(Box::new(ristretto_classfile::attributes::LookupSwitch {
                default: 33,
                pairs,
            })), // 1 (27B -> 28)
            Instruction::Bipush(7), // 28
            Instruction::Ireturn, // 30
            Instruction::Bipush(77), // 31
            Instruction::Ireturn, // 33
            Instruction::Iconst_m1, // 34
            Instruction::Ireturn, // 35
        ];
        let cf_ls =
            make_single_method_class("Switches", "ls", "(I)I", lswitch_code, vec![], |_| Ok(()))?;
        let f_ls = h.compile_and_install(&cf_ls, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_ls, -100) as i32, 7);
        assert_eq!(h.call1(&f_ls, 500) as i32, 77);
        assert_eq!(h.call1(&f_ls, 0) as i32, -1);

        // 3. Counted-loop array fill & sum (exercises Tier-2 RCE versioning + egraph LICM!)
        // Byte offsets:
        //  0: iload_0 (1)          1: newarray int (2)     3: astore_1 (1)
        //  4: iconst_0 (1)         5: istore_2 (1)
        //  6: iload_2 (1)          7: iload_0 (1)          8: if_icmpge +13->21 (3)
        // 11: aload_1 (1)         12: iload_2 (1)         13: iload_2 (1)
        // 14: iastore (1)         15: iinc 2 1 (3)        18: goto -12->6 (3)
        // 21: iconst_0 (1)        22: istore_3 (1)        23: iconst_0 (1)
        // 24: istore_2 (1)
        // 25: iload_2 (1)         26: aload_1 (1)         27: arraylength (1)
        // 28: if_icmpge +15->43 (3)
        // 31: iload_3 (1)         32: aload_1 (1)         33: iload_2 (1)
        // 34: iaload (1)          35: iadd (1)            36: istore_3 (1)
        // 37: iinc 2 1 (3)        40: goto -15->25 (3)
        // 43: iload_3 (1)         44: ireturn (1)
        let arr_loop_code = vec![
            Instruction::Iload_0,                  // 0 (1)
            Instruction::Newarray(ArrayType::Int), // 1 (2)
            Instruction::Astore_1,                 // 3 (1)
            Instruction::Iconst_0,                 // 4 (1)
            Instruction::Istore_2,                 // 5 (1)
            Instruction::Iload_2,                  // 6 (1)
            Instruction::Iload_0,                  // 7 (1)
            Instruction::If_icmpge(13),            // 8 (3) -> 21
            Instruction::Aload_1,                  // 11 (1)
            Instruction::Iload_2,                  // 12 (1)
            Instruction::Iload_2,                  // 13 (1)
            Instruction::Iastore,                  // 14 (1)
            Instruction::Iinc(2, 1),               // 15 (3)
            Instruction::Goto(-12),                // 18 (3) -> 6
            Instruction::Iconst_0,                 // 21 (1)
            Instruction::Istore_3,                 // 22 (1)
            Instruction::Iconst_0,                 // 23 (1)
            Instruction::Istore_2,                 // 24 (1)
            Instruction::Iload_2,                  // 25 (1)
            Instruction::Aload_1,                  // 26 (1)
            Instruction::Arraylength,              // 27 (1)
            Instruction::If_icmpge(15),            // 28 (3) -> 43
            Instruction::Iload_3,                  // 31 (1)
            Instruction::Aload_1,                  // 32 (1)
            Instruction::Iload_2,                  // 33 (1)
            Instruction::Iaload,                   // 34 (1)
            Instruction::Iadd,                     // 35 (1)
            Instruction::Istore_3,                 // 36 (1)
            Instruction::Iinc(2, 1),               // 37 (3)
            Instruction::Goto(-15),                // 40 (3) -> 25
            Instruction::Iload_3,                  // 43 (1)
            Instruction::Ireturn,                  // 44 (1)
        ];
        let cf_rce =
            make_single_method_class("ArrLoop", "sum", "(I)I", arr_loop_code, vec![], |_| Ok(()))?;
        let f_rce = h.compile_and_install(&cf_rce, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_rce, 100) as i32, 4950);
        assert_eq!(h.pending_exception(), 0);
        // Verify TLAB bumped cleanly and obj_start_bitmap bit (16-byte granules) was set.
        assert!(h.tlab_cursor() >= TLAB_START + 16 + 400);
        let granule_idx = (TLAB_START & TEST_HEAP_ABI.block_mask as u32) >> 4;
        let bmp_byte = h.read_u8(TLAB_BLOCK_BASE + (granule_idx >> 3));
        assert_ne!(bmp_byte & (1 << (granule_idx & 7)), 0);
    }
    Ok(())
}

#[test]
fn flat_heap_arrays_fields_and_32bit_references_tier1_and_tier2() -> Result<()> {
    struct FieldProvider {
        tier2: bool,
        new_cp: u16,
        int_cp: u16,
        ref_cp: u16,
    }
    impl InlineProvider for FieldProvider {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn is_tier2(&self) -> bool {
            self.tier2
        }
        fn resolve_alloc_info(&self, _: usize, cp_index: u16) -> Option<ResolvedAllocInfo> {
            (cp_index == self.new_cp).then(|| ResolvedAllocInfo {
                type_id: 42,
                alloc_size: 32,
                is_initialized: true,
                is_finalizable: false,
                is_reference_subclass: false,
                owner: None,
                fields: vec![
                    ResolvedFieldLayout {
                        byte_offset: 16,
                        kind: FastFieldKind::Int,
                        is_volatile: false,
                    },
                    ResolvedFieldLayout {
                        byte_offset: 20,
                        kind: FastFieldKind::Reference,
                        is_volatile: false,
                    },
                ],
            })
        }
        fn resolve_instance_field(&self, _: usize, cp_index: u16) -> Option<ResolvedInstanceField> {
            if cp_index == self.int_cp {
                Some(ResolvedInstanceField {
                    byte_offset: 16,
                    field_kind: FastFieldKind::Int,
                    is_volatile: false,
                    is_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            } else if cp_index == self.ref_cp {
                Some(ResolvedInstanceField {
                    byte_offset: 20,
                    field_kind: FastFieldKind::Reference,
                    is_volatile: false,
                    is_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            } else {
                None
            }
        }
    }

    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        // 1. Boolean[] bastore masking (& 1) vs Byte[] sign extension, plus OOB throw
        let bool_code = vec![
            Instruction::Iconst_2,                     // 0
            Instruction::Newarray(ArrayType::Boolean), // 1
            Instruction::Dup,                          // 2
            Instruction::Iconst_0,                     // 3
            Instruction::Iload_0,                      // 4: store arg0 (e.g. 5 -> masked to 1)
            Instruction::Bastore,                      // 5
            Instruction::Iconst_0,                     // 6
            Instruction::Baload,                       // 7
            Instruction::Ireturn,                      // 8
        ];
        let cf_bool = make_single_method_class(
            "ArrTypes",
            "boolMask",
            "(I)I",
            bool_code,
            vec![],
            |_| Ok(()),
        )?;
        let f_bool = h.compile_and_install(&cf_bool, 0, &TierInliner(tier2));
        h.reset_ctx();
        assert_eq!(h.call1(&f_bool, 5) as i32, 1);
        assert_eq!(h.call1(&f_bool, 4) as i32, 0);

        // OOB array read throws AIOOBE
        let oob_code = vec![
            Instruction::Iconst_2,                 // 0
            Instruction::Newarray(ArrayType::Int), // 1
            Instruction::Iload_0,                  // 2
            Instruction::Iaload,                   // 3
            Instruction::Ireturn,                  // 4
        ];
        let cf_oob =
            make_single_method_class("ArrTypes", "oob", "(I)I", oob_code, vec![], |_| Ok(()))?;
        let f_oob = h.compile_and_install(&cf_oob, 0, &TierInliner(tier2));
        h.reset_ctx();
        let _ = h.call1(&f_oob, 2);
        assert_eq!(h.pending_exception(), EXC_AIOOBE);
        assert_eq!(h.store.data().aioobe_count, 1);

        // 2. Inline `new` + 32-bit Reference `putfield`/`getfield` + card-table dirtying
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("Node")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let int_field = pool.add_field_ref(this_class, "val", "I")?;
        let ref_field = pool.add_field_ref(this_class, "next", "LNode;")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("makeAndLink")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let code = vec![
            Instruction::New(this_class),     // 0: n1
            Instruction::Astore_1,            // 1
            Instruction::Aload_1,             // 2
            Instruction::Iload_0,             // 3
            Instruction::Putfield(int_field), // 4: n1.val = arg0
            Instruction::New(this_class),     // 5: n2
            Instruction::Astore_2,            // 6
            Instruction::Aload_2,             // 7
            Instruction::Aload_1,             // 8
            Instruction::Putfield(ref_field), // 9: n2.next = n1 (4-byte ref!)
            Instruction::Aload_2,             // 10
            Instruction::Getfield(ref_field), // 11: n2.next
            Instruction::Getfield(int_field), // 12: .val
            Instruction::Ireturn,             // 13
        ];
        let max_stack = code.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 3,
                code,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf_node = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let prov = FieldProvider {
            tier2,
            new_cp: this_class,
            int_cp: int_field,
            ref_cp: ref_field,
        };
        let f_node = h.compile_and_install(&cf_node, 0, &prov);
        h.reset_ctx();
        assert_eq!(h.call1(&f_node, 0x1234_5678) as i32, 0x1234_5678);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}

#[test]
fn monitors_exceptions_and_coop_yield_bypass_finally() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        let inliner = TierInliner(tier2);

        // 1. Nested inline thin-lock monitorenter / monitorexit without slow path!
        let mon_code = vec![
            Instruction::Iconst_1,                 // 0
            Instruction::Newarray(ArrayType::Int), // 1: obj
            Instruction::Astore_0,                 // 2
            Instruction::Aload_0,                  // 3
            Instruction::Monitorenter,             // 4: thin lock depth 1
            Instruction::Aload_0,                  // 5
            Instruction::Monitorenter,             // 6: re-entrant depth 2
            Instruction::Aload_0,                  // 7
            Instruction::Monitorexit,              // 8: depth 1
            Instruction::Aload_0,                  // 9
            Instruction::Monitorexit,              // 10: unlocked!
            Instruction::Bipush(55),               // 11
            Instruction::Ireturn,                  // 12
        ];
        let cf_mon =
            make_single_method_class("Monitors", "reentrant", "()I", mon_code, vec![], |_| Ok(()))?;
        let f_mon = h.compile_and_install(&cf_mon, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call0(&f_mon) as i32, 55);
        assert_eq!(h.store.data().monitorenter_slow, 0);
        assert_eq!(h.store.data().monitorexit_slow, 0);
        // Verify mark word returned to unlocked (0) and ctx.thin_lock_obj == 0!
        assert_eq!(h.read_u64(TLAB_START), 0);
        assert_eq!(
            h.read_u64(CTX_ADDR + AbiLayout::WASM32.ctx_thin_lock_obj as u32),
            0
        );

        // 2. Intra-method try/catch catches Java throw, while COOP_YIELD_SENTINEL unwinds past `finally` (catch_type == 0)!
        // Byte offsets:
        //  0: iload_0 (1)      1: ifle +9->10 (3)
        //  4: iinc 0 -1 (3)    7: goto -7->0 (3)
        // 10: iconst_1 (1)    11: iload_1 (1)     12: idiv (1)   13: ireturn (1)
        // 14: pop (1)         15: bipush 99 (2)   17: ireturn (1)
        let try_code = vec![
            Instruction::Iload_0,     // 0 (1)
            Instruction::Ifle(9),     // 1 (3) -> 10
            Instruction::Iinc(0, -1), // 4 (3)
            Instruction::Goto(-7),    // 7 (3) -> 0
            Instruction::Iconst_1,    // 10 (1)
            Instruction::Iload_1,     // 11 (1)
            Instruction::Idiv,        // 12 (1)
            Instruction::Ireturn,     // 13 (1)
            Instruction::Pop,         // 14 (1): catch-all handler
            Instruction::Bipush(99),  // 15 (2)
            Instruction::Ireturn,     // 17 (1)
        ];
        let cf_try = make_single_method_class(
            "TryCatch",
            "run",
            "(II)I",
            try_code,
            vec![ExceptionTableEntry {
                range_pc: 0..14,
                handler_pc: 14,
                catch_type: 0,
            }],
            |_| Ok(()),
        )?;
        let f_try = h.compile_and_install(&cf_try, 0, &inliner);

        // Normal Java ArithmeticException caught by catch-all -> returns 99
        h.reset_ctx();
        assert_eq!(h.call2(&f_try, 5, 0) as i32, 99);
        assert_eq!(h.pending_exception(), 0);

        // COOP_YIELD_SENTINEL set during safepoint_poll MUST bypass catch-all (NOT return 99!)
        h.reset_ctx();
        h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 3);
        h.store.data_mut().refill_coop_budget = 3;
        h.store.data_mut().trigger_coop_yield_after_polls = Some(2);
        let ret = h.call2(&f_try, 100, 1) as i32;
        assert_ne!(
            ret, 99,
            "COOP_YIELD_SENTINEL must bypass Java catch-all handlers"
        );
        assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
        assert_eq!(h.store.data().safepoint_polls, 2);
        assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);
    }
    Ok(())
}

struct EaInliner<'a> {
    callee_cf: &'a ClassFile<'a>,
    call_ref: u16,
    pair_cls: u16,
    fa: u16,
    fb: u16,
}

impl InlineProvider for EaInliner<'_> {
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        _invoke_kind: u32,
        cp_index: u16,
        f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        if caller_class_ptr == 0x1000 && cp_index == self.call_ref {
            f(
                self.callee_cf,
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
    fn is_tier2(&self) -> bool {
        true
    }
    fn resolve_alloc_info(&self, cls: usize, cp_index: u16) -> Option<ResolvedAllocInfo> {
        (cls == 0x3000 && cp_index == self.pair_cls).then(|| ResolvedAllocInfo {
            type_id: 77,
            alloc_size: 24,
            is_initialized: true,
            is_finalizable: false,
            is_reference_subclass: false,
            owner: None,
            fields: vec![
                ResolvedFieldLayout {
                    byte_offset: 16,
                    kind: FastFieldKind::Int,
                    is_volatile: false,
                },
                ResolvedFieldLayout {
                    byte_offset: 20,
                    kind: FastFieldKind::Int,
                    is_volatile: false,
                },
            ],
        })
    }
    fn resolve_instance_field(&self, cls: usize, cp_index: u16) -> Option<ResolvedInstanceField> {
        if cls != 0x3000 {
            return None;
        }
        if cp_index == self.fa {
            Some(ResolvedInstanceField {
                byte_offset: 16,
                field_kind: FastFieldKind::Int,
                is_volatile: false,
                is_final: false,
                in_arena: true,
                declaring_class_ptr: 0x3000,
                owner: None,
            })
        } else if cp_index == self.fb {
            Some(ResolvedInstanceField {
                byte_offset: 20,
                field_kind: FastFieldKind::Int,
                is_volatile: false,
                is_final: false,
                in_arena: true,
                declaring_class_ptr: 0x3000,
                owner: None,
            })
        } else {
            None
        }
    }
}

#[test]
fn inlining_and_escape_analysis_scalar_replacement_tier2() -> Result<()> {
    // Callee: static int boxSum(int x, int y) { Pair p = new Pair(); p.a = x; p.b = y; return p.a + p.b; }
    let mut callee_pool = ConstantPool::default();
    let pair_cls = callee_pool.add_class("Pair")?;
    let obj_cls = callee_pool.add_class("java/lang/Object")?;
    let fa = callee_pool.add_field_ref(pair_cls, "a", "I")?;
    let fb = callee_pool.add_field_ref(pair_cls, "b", "I")?;
    let code_idx = callee_pool.add_utf8("Code")?;
    let cname = callee_pool.add_utf8("boxSum")?;
    let cdesc = callee_pool.add_utf8("(II)I")?;
    let ccode = vec![
        Instruction::New(pair_cls),
        Instruction::Astore_2,
        Instruction::Aload_2,
        Instruction::Iload_0,
        Instruction::Putfield(fa),
        Instruction::Aload_2,
        Instruction::Iload_1,
        Instruction::Putfield(fb),
        Instruction::Aload_2,
        Instruction::Getfield(fa),
        Instruction::Aload_2,
        Instruction::Getfield(fb),
        Instruction::Iadd,
        Instruction::Ireturn,
    ];
    let c_max_stack = ccode.max_stack(&callee_pool)?;
    let callee_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: callee_pool,
        this_class: pair_cls,
        super_class: obj_cls,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cname,
            descriptor_index: cdesc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: c_max_stack,
                max_locals: 3,
                code: ccode,
                exception_table: vec![],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };

    // Caller invokes boxSum(x, y) * 2
    let mut caller_pool = ConstantPool::default();
    let caller_cls = caller_pool.add_class("Caller")?;
    let obj_cls2 = caller_pool.add_class("java/lang/Object")?;
    let pair_cls2 = caller_pool.add_class("Pair")?;
    let call_ref = caller_pool.add_method_ref(pair_cls2, "boxSum", "(II)I")?;
    let code_idx2 = caller_pool.add_utf8("Code")?;
    let name2 = caller_pool.add_utf8("run")?;
    let desc2 = caller_pool.add_utf8("(II)I")?;
    let caller_code = vec![
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::Invokestatic(call_ref),
        Instruction::Iconst_2,
        Instruction::Imul,
        Instruction::Ireturn,
    ];
    let caller_max_stack = caller_code.max_stack(&caller_pool)?;
    let caller_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: caller_pool,
        this_class: caller_cls,
        super_class: obj_cls2,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name2,
            descriptor_index: desc2,
            attributes: vec![Attribute::Code {
                name_index: code_idx2,
                max_stack: caller_max_stack,
                max_locals: 2,
                code: caller_code,
                exception_table: vec![],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };

    let mut h = WasmHarness::new();
    let inliner = EaInliner {
        callee_cf: &callee_cf,
        call_ref,
        pair_cls,
        fa,
        fb,
    };
    let f = h.compile_and_install(&caller_cf, 0, &inliner);
    h.reset_ctx();
    let before = h.tlab_cursor();
    assert_eq!(h.call2(&f, 17, 25) as i32, 84);
    // Escape analysis scalar-replaced `new Pair()` completely -> ZERO TLAB allocation!
    assert_eq!(h.tlab_cursor(), before);
    Ok(())
}

#[test]
fn coop_budget_osr_and_sync_intrinsic_trampolines() -> Result<()> {
    let mut h = WasmHarness::new();

    // 1. coop_budget countdown on loop backedge calls safepoint_poll ~10 times in 100 iterations
    // Byte offsets:
    //  0: iconst_0 (1)   1: istore_1 (1)
    //  2: iload_0 (1)    3: ifle +13->16 (3)   [OSR entry BCI = 2!]
    //  6: iload_1 (1)    7: iload_0 (1)        8: iadd (1)      9: istore_1 (1)
    // 10: iinc 0 -1 (3) 13: goto -11->2 (3)
    // 16: iload_1 (1)   17: ireturn (1)
    let loop_code = vec![
        Instruction::Iconst_0,    // 0 (1)
        Instruction::Istore_1,    // 1 (1)
        Instruction::Iload_0,     // 2 (1): header (OSR entry BCI = 2!)
        Instruction::Ifle(13),    // 3 (3) -> 16
        Instruction::Iload_1,     // 6 (1)
        Instruction::Iload_0,     // 7 (1)
        Instruction::Iadd,        // 8 (1)
        Instruction::Istore_1,    // 9 (1)
        Instruction::Iinc(0, -1), // 10 (3)
        Instruction::Goto(-11),   // 13 (3) -> 2
        Instruction::Iload_1,     // 16 (1)
        Instruction::Ireturn,     // 17 (1)
    ];
    let cf_loop =
        make_single_method_class("CoopOsr", "sumDown", "(I)I", loop_code, vec![], |_| Ok(()))?;
    let f_loop = h.compile_and_install(&cf_loop, 0, &TierInliner(true));
    h.reset_ctx();
    h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 10);
    h.store.data_mut().refill_coop_budget = 10;
    assert_eq!(h.call1(&f_loop, 100) as i32, 5050);
    assert_eq!(h.store.data().safepoint_polls, 10);

    // 2. OSR entry at instruction index 2 with pre-populated locals: n = 10, sum = 1000
    let osr_compiled = FastCompiler::compile_wasm_osr_bytes(
        &cf_loop,
        &cf_loop.methods[0],
        0x1000,
        0x2000,
        2,
        &[FastValueKind::Int, FastValueKind::Int],
        TEST_HEAP_ABI,
        &h.helper_slots,
        &TierInliner(true),
        true,
    )?;
    let (_inst, f_osr, _slot) = h.validate_and_instantiate(&osr_compiled.wasm_bytes);
    h.reset_ctx();
    h.write_u64(ARGS_BUF_ADDR, 10);
    h.write_u64(ARGS_BUF_ADDR + 8, 1000);
    let typed_osr = f_osr.typed::<(i32, i32), i64>(&h.store).expect("osr sig");
    let osr_ret = typed_osr
        .call(&mut h.store, (CTX_ADDR as i32, ARGS_BUF_ADDR as i32))
        .expect("call osr");
    assert_eq!(osr_ret as i32, 1055);
    assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);

    // 3. Sync intrinsic trampolines: 0-arg, 3-arg (reg packed onto linear jit_stack!), and 6-arg (wide ptr)
    let owner: Arc<dyn std::any::Any + Send + Sync> = Arc::new(0u8);
    let tramp0 = FastCompiler::compile_wasm_sync_intrinsic_trampoline_bytes(
        vec![],
        FastValueKind::Long,
        0x100,
        Arc::clone(&owner),
        &h.helper_slots,
        true,
    )?;
    let (_i0, f_t0, _) = h.validate_and_instantiate(&tramp0.wasm_bytes);
    h.reset_ctx();
    assert_eq!(h.call0(&f_t0), 0);
    assert_eq!(h.store.data().intrinsic_calls, 1);
    assert_eq!(h.store.data().last_intrinsic_desc, 0x100);

    let tramp3 = FastCompiler::compile_wasm_sync_intrinsic_trampoline_bytes(
        vec![FastValueKind::Int, FastValueKind::Int, FastValueKind::Int],
        FastValueKind::Long,
        0x203, // low byte = 3 args
        Arc::clone(&owner),
        &h.helper_slots,
        true,
    )?;
    let (_i3, f_t3, _) = h.validate_and_instantiate(&tramp3.wasm_bytes);
    h.reset_ctx();
    assert_eq!(h.call3(&f_t3, 10, 20, 30), 60);
    assert_eq!(h.store.data().last_intrinsic_args, vec![10, 20, 30]);
    assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);

    let tramp6 = FastCompiler::compile_wasm_sync_intrinsic_trampoline_bytes(
        vec![FastValueKind::Int; 6],
        FastValueKind::Long,
        0x306, // low byte = 6 args
        Arc::clone(&owner),
        &h.helper_slots,
        true,
    )?;
    let (_i6, f_t6, _) = h.validate_and_instantiate(&tramp6.wasm_bytes);
    h.reset_ctx();
    for i in 0..6u32 {
        h.write_u64(ARGS_BUF_ADDR + i * 8, u64::from(i + 1) * 10);
    }
    let typed_t6 = f_t6.typed::<(i32, i32), i64>(&h.store).expect("wide sig");
    assert_eq!(
        typed_t6
            .call(&mut h.store, (CTX_ADDR as i32, ARGS_BUF_ADDR as i32))
            .expect("call wide"),
        210
    );
    assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);

    // 4. `try_table` restores `ctx.jit_stack_ptr` when a callee throws `env.__ristretto_exc_tag`!
    {
        use wasm_encoder::{
            CodeSection, EntityType, ExportKind, ExportSection, Function as WasmFn,
            FunctionSection, ImportSection, Instruction as WI, Module as WasmMod, TagKind,
            TagType as WTagType, TypeSection, ValType as WV,
        };
        let mut m = WasmMod::new();
        let mut ts = TypeSection::new();
        ts.ty().function([WV::I64], []); // type 0: tag sig
        ts.ty().function([WV::I32, WV::I32, WV::I32], [WV::I64]); // type 1: CALL_SYNC_INTRINSIC sig
        m.section(&ts);
        let mut imps = ImportSection::new();
        imps.import(
            "env",
            "__ristretto_exc_tag",
            EntityType::Tag(WTagType {
                kind: TagKind::Exception,
                func_type_idx: 0,
            }),
        );
        m.section(&imps);
        let mut fns = FunctionSection::new();
        fns.function(1);
        m.section(&fns);
        let mut exps = ExportSection::new();
        exps.export("f", ExportKind::Func, 0);
        m.section(&exps);
        let mut body = WasmFn::new([]);
        body.instruction(&WI::I64Const(0xDEAD_BEEFi64));
        body.instruction(&WI::Throw(0));
        body.instruction(&WI::End);
        let mut cs = CodeSection::new();
        cs.function(&body);
        m.section(&cs);
        let thrower_bytes = m.finish();
        let (_ti, thrower_fn, _) = h.validate_and_instantiate(&thrower_bytes);

        // Overwrite CALL_SYNC_INTRINSIC slot with our throwing Wasm function!
        let call_sync_slot = h
            .helper_slots
            .iter()
            .find(|&&(n, _)| n == symbols::CALL_SYNC_INTRINSIC)
            .expect("call_sync_intrinsic slot")
            .1;
        h.table
            .set(
                &mut h.store,
                u64::from(call_sync_slot),
                Ref::Func(Some(thrower_fn)),
            )
            .expect("overwrite slot");

        h.reset_ctx();
        let typed_t3 = f_t3
            .typed::<(i32, i64, i64, i64), i64>(&h.store)
            .expect("sig3");
        let err = typed_t3.call(&mut h.store, (CTX_ADDR as i32, 1, 2, 3));
        assert!(err.is_err(), "thrown tag must unwind out of trampoline");
        assert_eq!(
            h.jit_stack_ptr(),
            JIT_STACK_BASE,
            "try_table unwind handler must restore ctx.jit_stack_ptr to exact pre-call value"
        );
    }
    Ok(())
}

#[test]
fn smulhi_umulhi_and_loop_call_ic_tier2() -> Result<()> {
    let mut h = WasmHarness::new();
    // 1. Constant signed integer division & modulo for i32 and i64 -> Cranelift egraph emits
    //    `smulhi (i32)` and `smulhi (i64)`.
    {
        let cf32 = make_single_method_class(
            "Mulhi32",
            "divmod32",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Bipush(50),
                Instruction::Idiv,
                Instruction::Iload_0,
                Instruction::Bipush(50),
                Instruction::Irem,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let compiled32 = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf32,
            &cf32.methods[0],
            0x2000,
            0x2001,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(true),
            false,
        )?;
        let (_, f32, _) = h.validate_and_instantiate(&compiled32.wasm_bytes);
        for x in [
            0i32,
            1,
            -1,
            49,
            50,
            51,
            -50,
            -51,
            123_456,
            -987_654,
            i32::MAX,
            i32::MIN,
        ] {
            h.reset_ctx();
            assert_eq!(h.call1(&f32, i64::from(x)) as i32, (x / 50) + (x % 50));
        }

        let mut ten_l = 0u16;
        let cf64 = make_single_method_class(
            "Mulhi64",
            "divmod64",
            "(J)J",
            vec![
                Instruction::Lload_0,
                Instruction::Ldc2_w(10),
                Instruction::Ldiv,
                Instruction::Lload_0,
                Instruction::Ldc2_w(10),
                Instruction::Lrem,
                Instruction::Ladd,
                Instruction::Lreturn,
            ],
            vec![],
            |pool| {
                ten_l = pool.add_long(10)?;
                Ok(())
            },
        )?;
        // Patch the actual constant pool index for `10L` into the instructions.
        let mut cf64 = cf64;
        if let Attribute::Code { code, .. } = &mut cf64.methods[0].attributes[0] {
            code[1] = Instruction::Ldc2_w(ten_l);
            code[4] = Instruction::Ldc2_w(ten_l);
        }
        let compiled64 = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf64,
            &cf64.methods[0],
            0x2000,
            0x2002,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(true),
            false,
        )?;
        let (_, f64, _) = h.validate_and_instantiate(&compiled64.wasm_bytes);
        for x in [
            0i64,
            1,
            -1,
            9,
            10,
            11,
            -10,
            -11,
            123_456_789_012_345,
            -987_654_321_098_765,
            i64::MAX,
            i64::MIN,
        ] {
            h.reset_ctx();
            assert_eq!(h.call1(&f64, x), (x / 10) + (x % 10));
        }
    }

    // 2. Loop with virtual CallIc inside (reproduces exact CFG of `runChaVirtual`).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("LoopCallTest")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("runLoop")?;
        let desc_idx = pool.add_utf8("(LBase;I)J")?;
        let base_cls = pool.add_class("Base")?;
        let compute_mr = pool.add_method_ref(base_cls, "compute", "(I)I")?;
        let code = vec![
            Instruction::Lconst_0,
            Instruction::Lstore_2,
            Instruction::Iconst_0,
            Instruction::Istore(4),
            Instruction::Iload(4),
            Instruction::Iload_1,
            Instruction::If_icmpge(19),
            Instruction::Lload_2,
            Instruction::Aload_0,
            Instruction::Iload(4),
            Instruction::Invokevirtual(compute_mr),
            Instruction::I2l,
            Instruction::Ladd,
            Instruction::Lstore_2,
            Instruction::Iinc(4, 1),
            Instruction::Goto(-19),
            Instruction::Lload_2,
            Instruction::Lreturn,
        ];
        let max_stack = code.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let max_locals = code.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        let cf = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x2010,
            0x2011,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(true),
            false,
        )?;
        let _ = h.validate_and_instantiate(&compiled.wasm_bytes);
    }
    Ok(())
}

#[test]
fn coop_yield_preserves_dead_synchronized_receiver_monitor() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        // Instance `ACC_SYNCHRONIZED` method `int spin(int n)` where local slot 0 (`this`) is
        // never read in the bytecode body, so liveness marks slot 0 dead at the loop backedge.
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SyncDeadThis")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("spin")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let code = vec![
            Instruction::Iload_1,     // 0 (1)
            Instruction::Ifle(9),     // 1 (3) -> 10
            Instruction::Iinc(1, -1), // 4 (3)
            Instruction::Goto(-7),    // 7 (3) -> 0
            Instruction::Bipush(42),  // 10 (2)
            Instruction::Ireturn,     // 12 (1)
        ];
        let max_stack = code.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let max_locals = code.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        let cf = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x3000,
            0x3001,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(tier2),
            false,
        )?;
        let (_inst, f_sync, _slot) = h.validate_and_instantiate(&compiled.wasm_bytes);

        let recv_addr = TLAB_START + 0x400;

        // 1. Normal execution acquires and releases the thin lock inline with zero slow calls.
        h.reset_ctx();
        h.write_u64(recv_addr, 0);
        h.write_u32(recv_addr + TEST_HEAP_ABI.type_id_offset, 77);
        assert_eq!(h.call2(&f_sync, i64::from(recv_addr), 5) as i32, 42);
        assert_eq!(h.pending_exception(), 0);
        assert_eq!(
            h.read_u64(recv_addr),
            0,
            "thin lock must be released on return"
        );
        assert_eq!(
            h.read_u64(CTX_ADDR + AbiLayout::WASM32.ctx_thin_lock_obj as u32),
            0
        );
        assert_eq!(h.store.data().monitorenter_slow, 0);
        assert_eq!(h.store.data().monitorexit_slow, 0);

        // 2. Cooperative yield at backedge safepoint keeps the monitor locked for interpreter
        // resume AND preserves `this` (recv_addr) in the captured deopt locals despite dead slot 0.
        h.reset_ctx();
        h.write_u64(recv_addr, 0);
        h.write_u32(recv_addr + TEST_HEAP_ABI.type_id_offset, 77);
        h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 3);
        h.store.data_mut().refill_coop_budget = 3;
        h.store.data_mut().trigger_coop_yield_after_polls = Some(2);
        let _ = h.call2(&f_sync, i64::from(recv_addr), 100);
        assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
        assert_ne!(
            h.read_u64(recv_addr) & 0x1000,
            0,
            "CoopYield must exit via epilogue_no_unlock_block while monitor stays locked"
        );
        assert_eq!(
            h.store.data().deopt_calls.len(),
            1,
            "CoopYield must capture continuation frame via deopt_trap"
        );
        let (site_id, captured_vals) = &h.store.data().deopt_calls[0];
        let site = compiled
            .ic_table
            .deopt_site(*site_id as usize)
            .expect("deopt site metadata");
        assert_eq!(site.reason, DeoptReason::CoopYield);
        assert_eq!(site.frames.len(), 1);
        let frame = &site.frames[0];
        let mut preserved_monitor = None;
        for (i, &(slot, kind)) in frame.locals.iter().enumerate() {
            if (slot == 0 || slot == u16::MAX) && kind == FastValueKind::Object {
                preserved_monitor = Some(captured_vals[i]);
            }
        }
        assert_eq!(
            preserved_monitor,
            Some(u64::from(recv_addr)),
            "dead slot-0 ACC_SYNCHRONIZED receiver must be preserved on CoopYield (tier2={tier2})"
        );
    }
    Ok(())
}

struct SyncCalleeInliner<'a> {
    callee_cf: &'a ClassFile<'a>,
    work_ref: u16,
}

impl InlineProvider for SyncCalleeInliner<'_> {
    fn is_tier2(&self) -> bool {
        true
    }
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        _invoke_kind: u32,
        cp_index: u16,
        f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        if caller_class_ptr == 0x5000 && cp_index == self.work_ref {
            f(
                self.callee_cf,
                &self.callee_cf.methods[0],
                0x6000,
                0x6001,
                InlineCalleeKind::Direct,
                None,
            );
            true
        } else {
            false
        }
    }
}

#[test]
fn inlined_synchronized_callee_contended_enter_coop_yield_captures_chain_and_skips_unlock()
-> Result<()> {
    // Regression test: a caller unconditionally inlines an `ACC_SYNCHRONIZED` callee. When the
    // callee's entry `monitorenter` contends and triggers `COOP_YIELD_SENTINEL`, the compiled code
    // must capture BOTH `[caller(call_bci), callee(bci=0)]` with `DeoptReason::CoopYield` AND exit
    // via `epilogue_no_unlock_block` without prematurely invoking `monitorexit`.
    let mut callee_pool = ConstantPool::default();
    let callee_this = callee_pool.add_class("InnerLock")?;
    let callee_obj = callee_pool.add_class("java/lang/Object")?;
    let callee_code_idx = callee_pool.add_utf8("Code")?;
    let callee_name = callee_pool.add_utf8("work")?;
    let callee_desc = callee_pool.add_utf8("(I)I")?;
    let callee_code = vec![
        Instruction::Iload_1,
        Instruction::Bipush(7),
        Instruction::Iadd,
        Instruction::Ireturn,
    ];
    let callee_max_stack = callee_code.max_stack(&callee_pool)?;
    let mut callee_method = Method {
        access_flags: MethodAccessFlags::PUBLIC
            | MethodAccessFlags::FINAL
            | MethodAccessFlags::SYNCHRONIZED,
        name_index: callee_name,
        descriptor_index: callee_desc,
        attributes: Vec::new(),
    };
    let callee_max_locals = callee_code.max_locals(&callee_pool, &callee_method)?;
    callee_method.attributes.push(Attribute::Code {
        name_index: callee_code_idx,
        max_stack: callee_max_stack,
        max_locals: callee_max_locals,
        code: callee_code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let callee_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: callee_pool,
        this_class: callee_this,
        super_class: callee_obj,
        methods: vec![callee_method],
        ..Default::default()
    };

    let mut caller_pool = ConstantPool::default();
    let caller_this = caller_pool.add_class("OuterLock")?;
    let caller_obj = caller_pool.add_class("java/lang/Object")?;
    let inner_cls_ref = caller_pool.add_class("InnerLock")?;
    let work_ref = caller_pool.add_method_ref(inner_cls_ref, "work", "(I)I")?;
    let caller_code_idx = caller_pool.add_utf8("Code")?;
    let caller_name = caller_pool.add_utf8("outer")?;
    let caller_desc = caller_pool.add_utf8("(LInnerLock;I)I")?;
    // Byte offsets:
    //  0: aload_1 (1)
    //  1: iload_2 (1)
    //  2: invokevirtual work (3)
    //  5: ireturn (1)
    let caller_code = vec![
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokevirtual(work_ref),
        Instruction::Ireturn,
    ];
    let caller_max_stack = caller_code.max_stack(&caller_pool)?;
    let mut caller_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: caller_name,
        descriptor_index: caller_desc,
        attributes: Vec::new(),
    };
    let caller_max_locals = caller_code.max_locals(&caller_pool, &caller_method)?;
    caller_method.attributes.push(Attribute::Code {
        name_index: caller_code_idx,
        max_stack: caller_max_stack,
        max_locals: caller_max_locals,
        code: caller_code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let caller_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: caller_pool,
        this_class: caller_this,
        super_class: caller_obj,
        methods: vec![caller_method],
        ..Default::default()
    };

    let mut h = WasmHarness::new();
    let inliner = SyncCalleeInliner {
        callee_cf: &callee_cf,
        work_ref,
    };
    let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
        &caller_cf,
        &caller_cf.methods[0],
        0x5000,
        0x5001,
        TEST_HEAP_ABI,
        &h.helper_slots,
        &inliner,
        false,
    )?;
    let (_inst, f_outer, _slot) = h.validate_and_instantiate(&compiled.wasm_bytes);

    let outer_obj = TLAB_START + 0x500;
    let inner_obj = TLAB_START + 0x540;

    // Force `outer_obj` to acquire its thin lock cleanly, while `inner_obj` is inflated/contended
    // (bit 0 set in mark word) so the inlined callee's entry `monitorenter` calls `MONITORENTER`
    // and triggers `COOP_YIELD_SENTINEL`.
    h.reset_ctx();
    h.write_u64(outer_obj, 0);
    h.write_u32(outer_obj + TEST_HEAP_ABI.type_id_offset, 88);
    h.write_u64(inner_obj, 0x3000); // inflated lock bits (`LOCK_MASK`) force slow-path monitorenter
    h.write_u32(inner_obj + TEST_HEAP_ABI.type_id_offset, 89);
    h.store.data_mut().monitorenter_triggers_coop_yield = true;

    let _ = h.call3(&f_outer, i64::from(outer_obj), i64::from(inner_obj), 35);

    assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
    assert_eq!(h.store.data().monitorenter_slow, 1);
    assert_eq!(
        h.store.data().monitorexit_slow,
        0,
        "CoopYield on contended inlined monitorenter must not call monitorexit"
    );
    assert_eq!(
        h.store.data().deopt_calls.len(),
        1,
        "contended inlined monitorenter CoopYield must capture full frame chain"
    );
    let (site_id, _vals) = &h.store.data().deopt_calls[0];
    let site = compiled
        .ic_table
        .deopt_site(*site_id as usize)
        .expect("deopt site metadata");
    assert_eq!(site.reason, DeoptReason::CoopYield);
    assert_eq!(
        site.frames.len(),
        2,
        "deopt chain must include both outer caller and inlined synchronized callee"
    );
    assert_eq!(site.frames[0].method_ptr, 0x5001);
    assert_eq!(site.frames[0].bci, 2);
    assert_eq!(site.frames[1].method_ptr, 0x6001);
    assert_eq!(site.frames[1].bci, 0);
    Ok(())
}

#[test]
fn osr_entry_skips_unreachable_pre_loop_prologue_and_handles_try_finally() -> Result<()> {
    // Regression test: OSR entry into a loop whose pre-loop prologue (`bci = 0..osr_bci`) reads a
    // mutable local variable and whose loop body sits inside a `try/finally` exception table must
    // compile without referencing unreachable pre-OSR SSA values (`Value::reserved_value()`),
    // validate as Wasm, execute accurately from `osr_bci`, and capture `CoopYield` cleanly.
    //
    // Byte offsets:
    //  0: iload_0 (1)       // reads mutable local 0 in unreachable pre-OSR prologue!
    //  1: iconst_1 (1)
    //  2: iadd (1)
    //  3: istore_0 (1)
    //  4: iconst_0 (1)
    //  5: istore_1 (1)
    //  6: iload_0 (1)       // <--- OSR entry BCI = 6 (empty stack!)
    //  7: ifle +13->20 (3)
    // 10: iload_1 (1)
    // 11: iload_0 (1)
    // 12: iadd (1)
    // 13: istore_1 (1)
    // 14: iinc 0 -1 (3)
    // 17: goto -11->6 (3)
    // 20: iload_1 (1)
    // 21: ireturn (1)
    // 22: astore_2 (1)      // catch-any handler for [6..20)
    // 23: aload_2 (1)
    // 24: athrow (1)
    let code = vec![
        Instruction::Iload_0,     // 0 (1)
        Instruction::Iconst_1,    // 1 (1)
        Instruction::Iadd,        // 2 (1)
        Instruction::Istore_0,    // 3 (1)
        Instruction::Iconst_0,    // 4 (1)
        Instruction::Istore_1,    // 5 (1)
        Instruction::Iload_0,     // 6 (1): OSR loop header
        Instruction::Ifle(13),    // 7 (3) -> 20
        Instruction::Iload_1,     // 10 (1)
        Instruction::Iload_0,     // 11 (1)
        Instruction::Iadd,        // 12 (1)
        Instruction::Istore_1,    // 13 (1)
        Instruction::Iinc(0, -1), // 14 (3)
        Instruction::Goto(-11),   // 17 (3) -> 6
        Instruction::Iload_1,     // 20 (1)
        Instruction::Ireturn,     // 21 (1)
        Instruction::Astore_2,    // 22 (1)
        Instruction::Aload_2,     // 23 (1)
        Instruction::Athrow,      // 24 (1)
    ];
    let exc_table = vec![ExceptionTableEntry {
        range_pc: 6..20,
        handler_pc: 22,
        catch_type: 0,
    }];
    let cf = make_single_method_class("OsrTryFinally", "sum", "(I)I", code, exc_table, |_| Ok(()))?;

    let mut h = WasmHarness::new();
    let local_kinds = [FastValueKind::Int, FastValueKind::Int, FastValueKind::Void];
    let compiled = FastCompiler::compile_wasm_osr_bytes(
        &cf,
        &cf.methods[0],
        0x7000,
        0x7001,
        6,
        &local_kinds,
        TEST_HEAP_ABI,
        &h.helper_slots,
        &TierInliner(true),
        false,
    )?;
    let (_inst, f_osr, _slot) = h.validate_and_instantiate(&compiled.wasm_bytes);

    // 1. Enter mid-loop at BCI 6 with local0 = 10, local1 = 500 -> 500 + (10+9+...+1) = 555.
    h.reset_ctx();
    let locals_addr = ARGS_BUF_ADDR + 0x200;
    h.write_u64(locals_addr, 10);
    h.write_u64(locals_addr + 8, 500);
    h.write_u64(locals_addr + 16, 0);
    let typed = f_osr.typed::<(i32, i32), i64>(&h.store).unwrap();
    let res = typed
        .call(&mut h.store, (CTX_ADDR as i32, locals_addr as i32))
        .unwrap();
    assert_eq!(res as i32, 555);
    assert_eq!(h.pending_exception(), 0);

    // 2. Cooperative yield inside OSR loop captures live locals at BCI 6 without entering catch-any.
    h.reset_ctx();
    h.write_u64(locals_addr, 50);
    h.write_u64(locals_addr + 8, 1000);
    h.write_u64(locals_addr + 16, 0);
    h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 4);
    h.store.data_mut().refill_coop_budget = 4;
    h.store.data_mut().trigger_coop_yield_after_polls = Some(2);
    let _ = typed
        .call(&mut h.store, (CTX_ADDR as i32, locals_addr as i32))
        .unwrap();
    assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
    assert_eq!(h.store.data().deopt_calls.len(), 1);
    let (site_id, _vals) = &h.store.data().deopt_calls[0];
    let site = compiled
        .ic_table
        .deopt_site(*site_id as usize)
        .expect("OSR CoopYield deopt site");
    assert_eq!(site.reason, DeoptReason::CoopYield);
    assert_eq!(site.frames[0].bci, 6);
    Ok(())
}

/// Regression test for `java/math/BigInteger.stripLeadingZeroInts` SSA dominance across
/// versioned counted loops: `arraylength` loaded inside the checked loop copy must not be
/// cached into post-loop dominator facts (since the fast loop copy also exits into the same
/// post-loop merge block).
#[test]
fn versioned_loop_post_exit_arraylength_preserves_ssa_dominance() -> Result<()> {
    let mut h = WasmHarness::new();
    let arr_addr: u32 = 0x1_0000;
    h.write_u32(arr_addr + TEST_HEAP_ABI.aux_offset, 4);
    let data = arr_addr + TEST_HEAP_ABI.header_size;
    h.write_u32(data, 0);
    h.write_u32(data + 4, 0);
    h.write_u32(data + 8, 7);
    h.write_u32(data + 12, 9);

    let code = vec![
        Instruction::Iconst_0,      // 0 (1)
        Instruction::Istore_2,      // 1 (1)
        Instruction::Iload_2,       // 2 (1)  <- versioned loop header
        Instruction::Aload_0,       // 3 (1)
        Instruction::Arraylength,   // 4 (1)  <- loads array length inside checked loop
        Instruction::If_icmpge(15), // 5 (3)  -> 20
        Instruction::Aload_0,       // 8 (1)
        Instruction::Iload_2,       // 9 (1)
        Instruction::Iaload,        // 10 (1)
        Instruction::Ifne(9),       // 11 (3) -> 20
        Instruction::Iinc(2, 1),    // 14 (3)
        Instruction::Goto(-15),     // 17 (3) -> 2
        Instruction::Iload_1,       // 20 (1) <- post-loop merge block
        Instruction::Ifeq(5),       // 21 (3) -> 26
        Instruction::Iload_2,       // 24 (1)
        Instruction::Ireturn,       // 25 (1)
        Instruction::Aload_0,       // 26 (1)
        Instruction::Arraylength,   // 27 (1) <- must not reuse checked-loop SSA value!
        Instruction::Iload_2,       // 28 (1)
        Instruction::Isub,          // 29 (1)
        Instruction::Ireturn,       // 30 (1)
    ];
    let cf =
        make_single_method_class("StripLeadingZeros", "strip", "([II)I", code, vec![], |_| {
            Ok(())
        })?;
    for tier2 in [false, true] {
        let f = h.compile_and_install(&cf, 0, &TierInliner(tier2));
        h.reset_ctx();
        // flag == 1 -> returns index of first non-zero element (2)
        assert_eq!(h.call2(&f, i64::from(arr_addr), 1) as i32, 2);
        // flag == 0 -> returns length - index (4 - 2 = 2)
        assert_eq!(h.call2(&f, i64::from(arr_addr), 0) as i32, 2);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}

/// Regression test for unreachable dead bytecode padding (e.g. Scala 3's `nop; nop; athrow`)
/// immediately following a `goto` before the next block leader: `BytecodeCfg` must stop each
/// block at its first control-flow terminator so outgoing edges are never erased and live
/// targets are not misclassified into `dead_after_cut_pcs`.
#[test]
fn dead_padding_after_goto_preserves_live_successor_edge() -> Result<()> {
    let mut h = WasmHarness::new();
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("DeadAfterGoto")?;
    let name_idx = cp.add_utf8("check")?;
    let desc_idx = cp.add_utf8("(I)I")?;
    let code_name = cp.add_utf8("Code")?;
    let exc_class = cp.add_class("java/lang/RuntimeException")?;
    let code = vec![
        Instruction::Iload_0,  // 0 (1)
        Instruction::Ifne(16), // 1 (3) -> 17
        Instruction::Iload_0,  // 4 (1)
        Instruction::Ifeq(7),  // 5 (3) -> 12
        // Cold heavy throw tail (triggers `cold_throw_cut_pcs` on wasm32):
        Instruction::New(exc_class), // 8 (3)
        Instruction::Athrow,         // 11 (1)
        Instruction::Iconst_0,       // 12 (1)
        Instruction::Goto(11),       // 13 (3) -> 24
        Instruction::Athrow,         // 16 (1) <- unreachable dead padding after `goto 24`!
        Instruction::Iconst_1,       // 17 (1) <- live target of `ifne 17`
        Instruction::Goto(6),        // 18 (3) -> 24
        Instruction::Nop,            // 21 (1) <- unreachable dead padding after `goto 24`!
        Instruction::Nop,            // 22 (1)
        Instruction::Athrow,         // 23 (1)
        Instruction::Ireturn,        // 24 (1) <- live return block reached from 13 and 18
    ];
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 4,
            max_locals: 2,
            code,
            exception_table: vec![],
            attributes: vec![],
        }],
    };
    let cf = ClassFile {
        version: Version::Java21 { minor: 0 },
        constant_pool: cp,
        this_class,
        methods: vec![method],
        ..Default::default()
    };
    for tier2 in [false, true] {
        let f = h.compile_and_install(&cf, 0, &TierInliner(tier2));
        h.reset_ctx();
        assert_eq!(h.call1(&f, 0) as i32, 0);
        assert_eq!(h.call1(&f, 1) as i32, 1);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}

/// Regression test for `thread_constant_branches` on loop back-edges: when a loop body jumps
/// back to the header passing a constant for a header parameter that feeds a branch while
/// another value defined in the header escapes into the loop body, back-edge threading must
/// not violate SSA dominance.
#[test]
fn thread_constant_branches_skips_loop_backedge_dominance() -> Result<()> {
    let mut h = WasmHarness::new();
    let cf = make_single_method_class(
        "BackedgeThread",
        "run",
        "(II)I",
        vec![
            Instruction::Iconst_0,    // 0 (1)
            Instruction::Istore_2,    // 1 (1)
            Instruction::Iload_1,     // 2 (1) <- loop header
            Instruction::Ifeq(15),    // 3 (3) -> 18
            Instruction::Iload_2,     // 6 (1)
            Instruction::Iload_0,     // 7 (1)
            Instruction::Iadd,        // 8 (1)
            Instruction::Istore_2,    // 9 (1)
            Instruction::Iconst_0,    // 10 (1)
            Instruction::Istore_1,    // 11 (1)
            Instruction::Iinc(0, -1), // 12 (3)
            Instruction::Goto(-13),   // 15 (3) -> 2 (back-edge!)
            Instruction::Iload_2,     // 18 (1)
            Instruction::Ireturn,     // 19 (1)
        ],
        vec![],
        |_| Ok(()),
    )?;
    for tier2 in [false, true] {
        let f = h.compile_and_install(&cf, 0, &TierInliner(tier2));
        h.reset_ctx();
        assert_eq!(h.call2(&f, 42, 0) as i32, 0);
        assert_eq!(h.call2(&f, 42, 1) as i32, 42);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}
