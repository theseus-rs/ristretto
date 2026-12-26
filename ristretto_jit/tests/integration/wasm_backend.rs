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

#[path = "wasm_backend/core_tests.rs"]
mod core_tests;
#[path = "wasm_backend/inlining_and_coop.rs"]
mod inlining_and_coop;

use ristretto_classfile::attributes::{
    Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags, Version,
};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    AbiLayout, FastCompiler, FastJitContext, FlatHeapAbi, InlineCalleeCallback, InlineProvider,
    symbols,
};
use std::sync::Arc;
use wasmparser::{Validator, WasmFeatures};
use wasmtime::{
    Caller, Config, Engine, Func, FuncType, Instance, Memory, MemoryType, Module, Ref, RefType,
    Store, Table, TableType, Tag, TagType, ValType,
};

pub(crate) const TEST_HEAP_ABI: FlatHeapAbi = FlatHeapAbi {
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

pub(crate) const CTX_ADDR: u32 = 0x1000;
const SAFEPOINT_FLAG_ADDR: u32 = 0x1800;
const SATB_FLAG_ADDR: u32 = 0x1804;
pub(crate) const JIT_STACK_BASE: u32 = 0x4000;
pub(crate) const TLAB_BLOCK_BASE: u32 = 0x20000; // 32 KiB aligned (`block_mask = 0x7FFF`)
pub(crate) const TLAB_START: u32 = TLAB_BLOCK_BASE + 0x200; // past 512-byte obj_start_bitmap
const TLAB_END: u32 = TLAB_BLOCK_BASE + 0x7F00;
const CARD_TABLE_BASE: u32 = 0x30000;
pub(crate) const ARGS_BUF_ADDR: u32 = 0x50000;

const EXC_NPE: u64 = 0x1111_0001;
pub(crate) const EXC_AIOOBE: u64 = 0x1111_0002;
pub(crate) const EXC_ARITH: u64 = 0x1111_0003;
const EXC_SOE: u64 = 0x1111_0004;

#[derive(Default)]
pub(crate) struct HarnessState {
    memory: Option<Memory>,
    pub(crate) safepoint_polls: u32,
    satb_calls: u32,
    card_slow_calls: u32,
    npe_count: u32,
    pub(crate) aioobe_count: u32,
    pub(crate) arith_count: u32,
    pub(crate) monitorenter_slow: u32,
    pub(crate) monitorexit_slow: u32,
    pub(crate) intrinsic_calls: u32,
    pub(crate) last_intrinsic_desc: u32,
    pub(crate) last_intrinsic_args: Vec<u64>,
    pub(crate) refill_coop_budget: u32,
    pub(crate) trigger_coop_yield_after_polls: Option<u32>,
    pub(crate) monitorenter_triggers_coop_yield: bool,
    exception_matches_result: i32,
    pub(crate) deopt_calls: Vec<(i32, Vec<u64>)>,
    pub(crate) last_ic_table: Option<Arc<ristretto_jit::fast::FastIcTable>>,
}

impl HarnessState {
    fn mem(&self) -> Memory {
        self.memory.expect("memory initialized")
    }
}

pub(crate) struct WasmHarness {
    engine: Engine,
    pub(crate) store: Store<HarnessState>,
    memory: Memory,
    pub(crate) table: Table,
    exc_tag: Tag,
    pub(crate) helper_slots: Vec<(&'static str, u32)>,
    next_slot: u32,
}

impl WasmHarness {
    pub(crate) fn new() -> Self {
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

    pub(crate) fn write_u32(&mut self, addr: u32, val: u32) {
        self.memory
            .write(&mut self.store, addr as usize, &val.to_le_bytes())
            .expect("write u32");
    }

    pub(crate) fn write_u64(&mut self, addr: u32, val: u64) {
        self.memory
            .write(&mut self.store, addr as usize, &val.to_le_bytes())
            .expect("write u64");
    }

    pub(crate) fn read_u8(&self, addr: u32) -> u8 {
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

    pub(crate) fn read_u64(&self, addr: u32) -> u64 {
        let mut buf = [0u8; 8];
        self.memory
            .read(&self.store, addr as usize, &mut buf)
            .expect("read u64");
        u64::from_le_bytes(buf)
    }

    pub(crate) fn reset_ctx(&mut self) {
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

    pub(crate) fn pending_exception(&self) -> u64 {
        self.read_u64(CTX_ADDR + AbiLayout::WASM32.ctx_pending_exception as u32)
    }

    pub(crate) fn tlab_cursor(&self) -> u32 {
        self.read_u32(CTX_ADDR + AbiLayout::WASM32.ctx_tlab_cursor as u32)
    }

    pub(crate) fn jit_stack_ptr(&self) -> u32 {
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
            |_ctx: i32, _site: i32, _args: i32| -> i64 { 0 },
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
             desc_ptr: i32,
             vals_ptr: i32|
             -> i64 {
                let (site, nvals) = caller
                    .data()
                    .last_ic_table
                    .as_ref()
                    .and_then(|t| t.find_deopt_trap_site_by_addr32(desc_ptr as u32))
                    .map_or((0, 0), |d| (d.site_id, d.nvals));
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

    pub(crate) fn validate_and_instantiate(&mut self, wasm_bytes: &[u8]) -> (Instance, Func, u32) {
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

    pub(crate) fn compile_and_install(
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
        self.store.data_mut().last_ic_table = Some(compiled.ic_table.clone());
        let (_inst, func, _slot) = self.validate_and_instantiate(&compiled.wasm_bytes);
        func
    }

    pub(crate) fn call0(&mut self, func: &Func) -> i64 {
        let typed = func.typed::<i32, i64>(&self.store).expect("sig0");
        typed.call(&mut self.store, CTX_ADDR as i32).expect("call0")
    }

    pub(crate) fn call1(&mut self, func: &Func, a0: i64) -> i64 {
        let typed = func.typed::<(i32, i64), i64>(&self.store).expect("sig1");
        typed
            .call(&mut self.store, (CTX_ADDR as i32, a0))
            .expect("call1")
    }

    pub(crate) fn call2(&mut self, func: &Func, a0: i64, a1: i64) -> i64 {
        let typed = func
            .typed::<(i32, i64, i64), i64>(&self.store)
            .expect("sig2");
        typed
            .call(&mut self.store, (CTX_ADDR as i32, a0, a1))
            .expect("call2")
    }

    pub(crate) fn call3(&mut self, func: &Func, a0: i64, a1: i64, a2: i64) -> i64 {
        let typed = func
            .typed::<(i32, i64, i64, i64), i64>(&self.store)
            .expect("sig3");
        typed
            .call(&mut self.store, (CTX_ADDR as i32, a0, a1, a2))
            .expect("call3")
    }
}

pub(crate) struct TierInliner(pub(crate) bool);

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

pub(crate) fn make_single_method_class(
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
