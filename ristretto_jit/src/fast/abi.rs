//! `#[repr(C)]` ABI contract shared between Cranelift-generated fast flat-heap code
//! and the Ristretto VM runtime (`ristretto_vm`).

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "small #[repr(C)] struct field offsets always fit in i32/u32"
)]

#[cfg(not(target_family = "wasm"))]
use crate::fast::arena::SharedJitArena;
use ahash::AHashMap;
use std::any::Any;
use std::fmt::{Debug, Formatter};
use std::mem::offset_of;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Maximum native call depth for fast JIT-to-JIT calls before throwing `StackOverflowError`.
///
/// Sized above 1,000 frames so deep recursive compiler passes (such as Scala 3's
/// `Scopes$MutableScope.enterAllInHash`, which recurses up to 1,000 entries before switching to
/// a heap list) complete natively while still throwing `StackOverflowError` well before
/// exhausting native or browser WebAssembly call stacks.
pub const MAX_FAST_CALL_DEPTH: u32 = 1536;

/// Maximum logical parameter count (including receiver) passed directly in CPU registers.
pub const MAX_REG_ARGS: usize = 4;

/// `ObjectHeader::mark_word` bit positions shared with `ristretto_gc::header` and verified at
/// compile time in `ristretto_vm`.
pub mod header_bits {
    /// Bit shift of the 2-bit monitor lock state (`00` unlocked, `01` thin, `10` inflated, `11` thin+contended).
    pub const LOCK_SHIFT: u32 = 12;
    /// Bitmask selecting the 2-bit monitor lock state.
    pub const LOCK_MASK: u64 = 0b11 << LOCK_SHIFT;
    /// Lock state `01`: owned as an uncontended per-thread thin lock.
    pub const THIN_LOCK_BIT: u64 = 0b01 << LOCK_SHIFT;
    /// Lock state `10`: inflated into `vm.monitor_registry()`.
    pub const INFLATED_LOCK_BIT: u64 = 0b10 << LOCK_SHIFT;
    /// Lock state `11`: thin-locked with another thread waiting to inflate.
    pub const THIN_CONTENDED_BITS: u64 = 0b11 << LOCK_SHIFT;
    /// Bit 14: bits 16..63 hold an initialized 48-bit identity hash / `ObjectId`.
    pub const HASH_BIT: u64 = 1 << 14;
    /// Bit 15: object lives in external Large Object Space (not inside a 64 KiB Immix block).
    pub const EXTERNAL_LOS_BIT: u64 = 1 << 15;
    pub const EXTERNAL_LOS_DIRTY_BIT: u64 = 1 << 9;
    /// Bit shift of the 48-bit `ObjectId` stored in `mark_word[16..64]`.
    pub const ID_HASH_SHIFT: u32 = 16;
}

/// Discriminant for JVM value representations carried across the fast native ABI.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum FastValueKind {
    Void = 0,
    Int = 1,
    Long = 2,
    Float = 3,
    Double = 4,
    Object = 5,
}

/// Discriminant for packed flat instance field storage widths (matches `FlatFieldKind`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum FastFieldKind {
    Boolean = 0,
    Byte = 1,
    Char = 2,
    Short = 3,
    Int = 4,
    Long = 5,
    Float = 6,
    Double = 7,
    Reference = 8,
}

/// Compile-time flat Immix heap geometry passed from the VM (`ristretto_gc`) to `FastCompiler`.
#[derive(Clone, Copy, Debug)]
pub struct FlatHeapAbi {
    pub header_size: u32,
    pub mark_word_offset: u32,
    pub type_id_offset: u32,
    pub aux_offset: u32,
    pub block_mask: u64,
    pub obj_start_bitmap_offset: u32,
    /// Byte offset of inline per-block `cards` inside every 64 KiB Immix `BlockHeader` (`0` when
    /// using the contiguous flat card table via `ctx.card_table_bias`).
    pub inline_cards_offset: u32,
    pub max_immix_object_size: u32,
    pub card_shift: u32,
    pub card_dirty: u8,
    pub arena_always_contiguous: bool,
    pub type_id_boolean_array: u32,
    pub type_id_byte_array: u32,
    pub type_id_char_array: u32,
    pub type_id_short_array: u32,
    pub type_id_int_array: u32,
    pub type_id_long_array: u32,
    pub type_id_float_array: u32,
    pub type_id_double_array: u32,
}

/// Per-VM lazily populated GC `type_id`s and field offsets for 128-bit `jdk.incubator.vector`
/// concrete classes, shared between [`FastJitContext`] and Cranelift SIMD lowering.
///
/// Entries hold only `u32` type IDs and field offsets (never raw `HeapRef`s), so the table is
/// always GC-safe. A `0` entry indicates the corresponding class is not yet linked and causes the
/// SIMD fast path to fall back cleanly to Java bytecode.
#[repr(C)]
#[derive(Debug, Default)]
pub struct FastVectorTypeIds {
    pub byte128: AtomicU32,
    pub short128: AtomicU32,
    pub int128: AtomicU32,
    pub long128: AtomicU32,
    pub float128: AtomicU32,
    pub double128: AtomicU32,
    pub byte128_mask: AtomicU32,
    pub short128_mask: AtomicU32,
    pub int128_mask: AtomicU32,
    pub long128_mask: AtomicU32,
    pub float128_mask: AtomicU32,
    pub double128_mask: AtomicU32,
    pub byte_species: AtomicU32,
    pub short_species: AtomicU32,
    pub int_species: AtomicU32,
    pub long_species: AtomicU32,
    pub float_species: AtomicU32,
    pub double_species: AtomicU32,
    /// Byte offset of `jdk/incubator/vector/AbstractSpecies.vectorBitSize` (`0` if unlinked).
    pub species_bit_size_offset: AtomicU32,
    /// Byte offset of `jdk/internal/vm/vector/VectorSupport$VectorPayload.payload` (`16` when linked).
    pub payload_offset: AtomicU32,
    /// `1` when `VectorSupport.$assertionsDisabled` is `true`, `0` otherwise (ensures `-ea` runs assertions).
    pub assertions_disabled: AtomicU32,
}

impl FastVectorTypeIds {
    pub const BYTE128_OFFSET: i32 = offset_of!(Self, byte128) as i32;
    pub const SHORT128_OFFSET: i32 = offset_of!(Self, short128) as i32;
    pub const INT128_OFFSET: i32 = offset_of!(Self, int128) as i32;
    pub const LONG128_OFFSET: i32 = offset_of!(Self, long128) as i32;
    pub const FLOAT128_OFFSET: i32 = offset_of!(Self, float128) as i32;
    pub const DOUBLE128_OFFSET: i32 = offset_of!(Self, double128) as i32;
    pub const BYTE128_MASK_OFFSET: i32 = offset_of!(Self, byte128_mask) as i32;
    pub const SHORT128_MASK_OFFSET: i32 = offset_of!(Self, short128_mask) as i32;
    pub const INT128_MASK_OFFSET: i32 = offset_of!(Self, int128_mask) as i32;
    pub const LONG128_MASK_OFFSET: i32 = offset_of!(Self, long128_mask) as i32;
    pub const FLOAT128_MASK_OFFSET: i32 = offset_of!(Self, float128_mask) as i32;
    pub const DOUBLE128_MASK_OFFSET: i32 = offset_of!(Self, double128_mask) as i32;
    pub const BYTE_SPECIES_OFFSET: i32 = offset_of!(Self, byte_species) as i32;
    pub const SHORT_SPECIES_OFFSET: i32 = offset_of!(Self, short_species) as i32;
    pub const INT_SPECIES_OFFSET: i32 = offset_of!(Self, int_species) as i32;
    pub const LONG_SPECIES_OFFSET: i32 = offset_of!(Self, long_species) as i32;
    pub const FLOAT_SPECIES_OFFSET: i32 = offset_of!(Self, float_species) as i32;
    pub const DOUBLE_SPECIES_OFFSET: i32 = offset_of!(Self, double_species) as i32;
    pub const SPECIES_BIT_SIZE_OFFSET: i32 = offset_of!(Self, species_bit_size_offset) as i32;
    pub const PAYLOAD_OFFSET: i32 = offset_of!(Self, payload_offset) as i32;
    pub const ASSERTIONS_DISABLED_OFFSET: i32 = offset_of!(Self, assertions_disabled) as i32;
}

/// Pinned thread-local execution context passed in register 0 to every fast-compiled function.
///
/// While native code runs, this thread is attached (`MUTATOR_ATTACHED`) so no other thread
/// touches its TLAB span. Before any cold slow-path helper or safepoint poll, the runtime
/// flushes `tlab_cursor`, `tlab_span_start`, `local_alloc_objects`, and `shadow_frame_top`
/// back into `ExecutionContext` and reloads them on return.
#[repr(C)]
#[derive(Debug)]
pub struct FastJitContext {
    pub tlab_cursor: *mut u8,
    pub tlab_limit: *mut u8,
    pub tlab_span_start: *mut u8,
    pub alloc_mark_word: u64,
    pub local_alloc_objects: usize,
    pub safepoint_flag: *const u8,
    pub satb_active: *const u8,
    pub card_table_bias: *mut u8,
    pub arena_base: usize,
    pub arena_len: usize,
    pub shadow_frame_top: *const u8,
    pub pending_exception: u64,
    pub vm_ctx: *mut u8,
    pub object_array_type_id: u32,
    pub call_depth: u32,
    pub vector_tids: *const FastVectorTypeIds,
    /// Raw `ObjectHeader` pointer of the most recently acquired uncontended thin-lock monitor
    /// held by this thread (`0` if none). Always inflated before leaving JIT or blocking.
    pub thin_lock_obj: u64,
    /// Re-entrant acquisition depth of `thin_lock_obj` (`>= 1` while `thin_lock_obj != 0`).
    pub thin_lock_depth: u32,
    /// Number of outer thin-lock entries pushed into `thin_lock_prev_*` (`0..=THIN_LOCK_PREV_SLOTS`).
    pub thin_lock_prev_len: u32,
    /// Saved outer thin-lock object pointers (LIFO stack below `thin_lock_obj`).
    pub thin_lock_prev_objs: [u64; Self::THIN_LOCK_PREV_SLOTS],
    /// Saved outer thin-lock re-entrant depths matching `thin_lock_prev_objs`.
    pub thin_lock_prev_depths: [u32; Self::THIN_LOCK_PREV_SLOTS],
    /// Reserved alignment padding.
    pub thin_lock_pad: u32,
    /// Linear-memory stack pointer for Cranelift stack slots on `wasm32` targets (unused on native).
    pub jit_stack_ptr: *mut u8,
    /// Cooperative backedge yield countdown on single-threaded `wasm32` runtimes (`0` triggers poll).
    pub coop_budget: u32,
    /// Set to `1` when a `wasm32` slow-path helper encountered `Poll::Pending` or cooperative yield.
    pub coop_yield_pending: u32,
}

impl FastJitContext {
    /// Number of overflow thin-lock slots below the top-of-stack slot (total 8 nested distinct locks).
    pub const THIN_LOCK_PREV_SLOTS: usize = 7;
    /// Sentinel value stored in [`Self::pending_exception`] when a non-Java host error (such as
    /// `System.exit` or runtime shutdown) must unwind straight out of JIT frames without being
    /// intercepted by Java `catch` or `finally` (`catch_type == 0`) handlers.
    pub const HOST_ERROR_SENTINEL: u64 = 1;
    /// Sentinel value stored in [`Self::pending_exception`] when a single-threaded `wasm32` JIT
    /// frame must yield cooperatively back to the async interpreter without invalidating compiled
    /// code or entering Java `catch`/`finally` handlers.
    pub const COOP_YIELD_SENTINEL: u64 = 2;
    pub const TLAB_CURSOR_OFFSET: i32 = offset_of!(Self, tlab_cursor) as i32;
    pub const TLAB_LIMIT_OFFSET: i32 = offset_of!(Self, tlab_limit) as i32;
    pub const ALLOC_MARK_WORD_OFFSET: i32 = offset_of!(Self, alloc_mark_word) as i32;
    pub const LOCAL_ALLOC_OBJECTS_OFFSET: i32 = offset_of!(Self, local_alloc_objects) as i32;
    pub const SAFEPOINT_FLAG_OFFSET: i32 = offset_of!(Self, safepoint_flag) as i32;
    pub const SATB_ACTIVE_OFFSET: i32 = offset_of!(Self, satb_active) as i32;
    pub const CARD_TABLE_BIAS_OFFSET: i32 = offset_of!(Self, card_table_bias) as i32;
    pub const ARENA_BASE_OFFSET: i32 = offset_of!(Self, arena_base) as i32;
    pub const ARENA_LEN_OFFSET: i32 = offset_of!(Self, arena_len) as i32;
    pub const SHADOW_FRAME_TOP_OFFSET: i32 = offset_of!(Self, shadow_frame_top) as i32;
    pub const PENDING_EXCEPTION_OFFSET: i32 = offset_of!(Self, pending_exception) as i32;
    pub const OBJECT_ARRAY_TYPE_ID_OFFSET: i32 = offset_of!(Self, object_array_type_id) as i32;
    pub const CALL_DEPTH_OFFSET: i32 = offset_of!(Self, call_depth) as i32;
    pub const VECTOR_TIDS_OFFSET: i32 = offset_of!(Self, vector_tids) as i32;
    pub const THIN_LOCK_OBJ_OFFSET: i32 = offset_of!(Self, thin_lock_obj) as i32;
    pub const THIN_LOCK_DEPTH_OFFSET: i32 = offset_of!(Self, thin_lock_depth) as i32;
    pub const THIN_LOCK_PREV_LEN_OFFSET: i32 = offset_of!(Self, thin_lock_prev_len) as i32;
    pub const THIN_LOCK_PREV_OBJS_OFFSET: i32 = offset_of!(Self, thin_lock_prev_objs) as i32;
    pub const THIN_LOCK_PREV_DEPTHS_OFFSET: i32 = offset_of!(Self, thin_lock_prev_depths) as i32;
    pub const JIT_STACK_PTR_OFFSET: i32 = offset_of!(Self, jit_stack_ptr) as i32;
    pub const COOP_BUDGET_OFFSET: i32 = offset_of!(Self, coop_budget) as i32;
    pub const COOP_YIELD_PENDING_OFFSET: i32 = offset_of!(Self, coop_yield_pending) as i32;
}

/// Native stack-allocated shadow frame for Fast-JIT GC root scanning and stack walking.
///
/// Its leading three fields (`prev`, `count`, `slots`) match `ristretto_gc::ShadowFrame`
/// byte-for-byte, followed by lightweight call-frame metadata for exact exception stack traces
/// and `StackWalker` / `@CallerSensitive` resolution.
#[repr(C)]
#[derive(Debug)]
pub struct FastShadowFrame {
    pub prev: *const u8,
    pub count: usize,
    pub slots: *mut u64,
    pub class_ptr: usize,
    pub method_ptr: usize,
    pub ic_table_ptr: usize,
    pub current_bci: u32,
    pub inline_frame_id: u32,
}

impl FastShadowFrame {
    pub const SIZE: u32 = size_of::<Self>() as u32;
    pub const PREV_OFFSET: i32 = offset_of!(Self, prev) as i32;
    pub const COUNT_OFFSET: i32 = offset_of!(Self, count) as i32;
    pub const SLOTS_OFFSET: i32 = offset_of!(Self, slots) as i32;
    pub const CLASS_PTR_OFFSET: i32 = offset_of!(Self, class_ptr) as i32;
    pub const METHOD_PTR_OFFSET: i32 = offset_of!(Self, method_ptr) as i32;
    pub const IC_TABLE_PTR_OFFSET: i32 = offset_of!(Self, ic_table_ptr) as i32;
    pub const CURRENT_BCI_OFFSET: i32 = offset_of!(Self, current_bci) as i32;
    pub const INLINE_FRAME_ID_OFFSET: i32 = offset_of!(Self, inline_frame_id) as i32;
}

/// Target-width-parameterized `#[repr(C)]` ABI struct offsets shared by `FastCompiler`.
///
/// Ensures both native 64-bit codegen and 32-bit `wasm32` codegen (including cross-compilation
/// from 64-bit hosts in tests) emit bit-exact field offsets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AbiLayout {
    pub is_wasm32: bool,
    pub ptr_bytes: u32,
    pub ref_shift: u32,
    // FastJitContext offsets
    pub ctx_tlab_cursor: i32,
    pub ctx_tlab_limit: i32,
    pub ctx_alloc_mark_word: i32,
    pub ctx_local_alloc_objects: i32,
    pub ctx_safepoint_flag: i32,
    pub ctx_satb_active: i32,
    pub ctx_card_table_bias: i32,
    pub ctx_arena_base: i32,
    pub ctx_arena_len: i32,
    pub ctx_shadow_frame_top: i32,
    pub ctx_pending_exception: i32,
    pub ctx_object_array_type_id: i32,
    pub ctx_call_depth: i32,
    pub ctx_vector_tids: i32,
    pub ctx_thin_lock_obj: i32,
    pub ctx_thin_lock_depth: i32,
    pub ctx_thin_lock_prev_len: i32,
    pub ctx_thin_lock_prev_objs: i32,
    pub ctx_thin_lock_prev_depths: i32,
    pub ctx_jit_stack_ptr: i32,
    pub ctx_coop_budget: i32,
    pub ctx_coop_yield_pending: i32,
    // FastShadowFrame layout
    pub sf_size: u32,
    pub sf_prev: i32,
    pub sf_count: i32,
    pub sf_slots: i32,
    pub sf_class_ptr: i32,
    pub sf_method_ptr: i32,
    pub sf_ic_table_ptr: i32,
    pub sf_current_bci: i32,
    pub sf_inline_frame_id: i32,
    // CallIc / CallIcPic / IndyIc / StaticIc pointer-width-dependent offsets
    pub call_ic_fn_ptr: i32,
    pub call_ic_pic_ptr: i32,
    pub call_ic_mega_ptr: i32,
    pub call_ic_pic_fns: i32,
    pub indy_ic_fn_ptr: i32,
    pub indy_ic_payload: i32,
    pub static_ic_cell_ptr: i32,
}

impl AbiLayout {
    /// Exact 64-bit little-endian native ABI layout.
    pub const NATIVE64: Self = Self {
        is_wasm32: false,
        ptr_bytes: 8,
        ref_shift: 3,
        ctx_tlab_cursor: 0,
        ctx_tlab_limit: 8,
        ctx_alloc_mark_word: 24,
        ctx_local_alloc_objects: 32,
        ctx_safepoint_flag: 40,
        ctx_satb_active: 48,
        ctx_card_table_bias: 56,
        ctx_arena_base: 64,
        ctx_arena_len: 72,
        ctx_shadow_frame_top: 80,
        ctx_pending_exception: 88,
        ctx_object_array_type_id: 104,
        ctx_call_depth: 108,
        ctx_vector_tids: 112,
        ctx_thin_lock_obj: 120,
        ctx_thin_lock_depth: 128,
        ctx_thin_lock_prev_len: 132,
        ctx_thin_lock_prev_objs: 136,
        ctx_thin_lock_prev_depths: 192,
        ctx_jit_stack_ptr: 224,
        ctx_coop_budget: 232,
        ctx_coop_yield_pending: 236,
        sf_size: 56,
        sf_prev: 0,
        sf_count: 8,
        sf_slots: 16,
        sf_class_ptr: 24,
        sf_method_ptr: 32,
        sf_ic_table_ptr: 40,
        sf_current_bci: 48,
        sf_inline_frame_id: 52,
        call_ic_fn_ptr: 16,
        call_ic_pic_ptr: 24,
        call_ic_mega_ptr: 32,
        call_ic_pic_fns: 16,
        indy_ic_fn_ptr: 16,
        indy_ic_payload: 24,
        static_ic_cell_ptr: 8,
    };

    /// Exact 32-bit `wasm32` ABI layout.
    pub const WASM32: Self = Self {
        is_wasm32: true,
        ptr_bytes: 4,
        ref_shift: 2,
        ctx_tlab_cursor: 0,
        ctx_tlab_limit: 4,
        ctx_alloc_mark_word: 16,
        ctx_local_alloc_objects: 24,
        ctx_safepoint_flag: 28,
        ctx_satb_active: 32,
        ctx_card_table_bias: 36,
        ctx_arena_base: 40,
        ctx_arena_len: 44,
        ctx_shadow_frame_top: 48,
        ctx_pending_exception: 56,
        ctx_object_array_type_id: 68,
        ctx_call_depth: 72,
        ctx_vector_tids: 76,
        ctx_thin_lock_obj: 80,
        ctx_thin_lock_depth: 88,
        ctx_thin_lock_prev_len: 92,
        ctx_thin_lock_prev_objs: 96,
        ctx_thin_lock_prev_depths: 152,
        ctx_jit_stack_ptr: 184,
        ctx_coop_budget: 188,
        ctx_coop_yield_pending: 192,
        sf_size: 32,
        sf_prev: 0,
        sf_count: 4,
        sf_slots: 8,
        sf_class_ptr: 12,
        sf_method_ptr: 16,
        sf_ic_table_ptr: 20,
        sf_current_bci: 24,
        sf_inline_frame_id: 28,
        call_ic_fn_ptr: 16,
        call_ic_pic_ptr: 20,
        call_ic_mega_ptr: 24,
        call_ic_pic_fns: 16,
        indy_ic_fn_ptr: 16,
        indy_ic_payload: 24,
        static_ic_cell_ptr: 8,
    };

    /// Selects the ABI layout matching a Cranelift pointer type (`I32` vs `I64`).
    #[inline]
    #[must_use]
    pub fn for_ptr_type(ptr_type: cranelift::prelude::Type) -> Self {
        if ptr_type == cranelift::prelude::types::I32 {
            Self::WASM32
        } else {
            Self::NATIVE64
        }
    }

    /// Byte offset of `CallIcPic::fns[slot]` for this target pointer width.
    #[inline]
    #[must_use]
    pub const fn call_ic_pic_fn_offset(self, slot: usize) -> i32 {
        self.call_ic_pic_fns + (slot as i32) * (self.ptr_bytes as i32)
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    let a = AbiLayout::NATIVE64;
    assert!(a.ctx_tlab_cursor == FastJitContext::TLAB_CURSOR_OFFSET);
    assert!(a.ctx_tlab_limit == FastJitContext::TLAB_LIMIT_OFFSET);
    assert!(a.ctx_alloc_mark_word == FastJitContext::ALLOC_MARK_WORD_OFFSET);
    assert!(a.ctx_local_alloc_objects == FastJitContext::LOCAL_ALLOC_OBJECTS_OFFSET);
    assert!(a.ctx_safepoint_flag == FastJitContext::SAFEPOINT_FLAG_OFFSET);
    assert!(a.ctx_satb_active == FastJitContext::SATB_ACTIVE_OFFSET);
    assert!(a.ctx_card_table_bias == FastJitContext::CARD_TABLE_BIAS_OFFSET);
    assert!(a.ctx_arena_base == FastJitContext::ARENA_BASE_OFFSET);
    assert!(a.ctx_arena_len == FastJitContext::ARENA_LEN_OFFSET);
    assert!(a.ctx_shadow_frame_top == FastJitContext::SHADOW_FRAME_TOP_OFFSET);
    assert!(a.ctx_pending_exception == FastJitContext::PENDING_EXCEPTION_OFFSET);
    assert!(a.ctx_object_array_type_id == FastJitContext::OBJECT_ARRAY_TYPE_ID_OFFSET);
    assert!(a.ctx_call_depth == FastJitContext::CALL_DEPTH_OFFSET);
    assert!(a.ctx_vector_tids == FastJitContext::VECTOR_TIDS_OFFSET);
    assert!(a.ctx_thin_lock_obj == FastJitContext::THIN_LOCK_OBJ_OFFSET);
    assert!(a.ctx_thin_lock_depth == FastJitContext::THIN_LOCK_DEPTH_OFFSET);
    assert!(a.ctx_thin_lock_prev_len == FastJitContext::THIN_LOCK_PREV_LEN_OFFSET);
    assert!(a.ctx_thin_lock_prev_objs == FastJitContext::THIN_LOCK_PREV_OBJS_OFFSET);
    assert!(a.ctx_thin_lock_prev_depths == FastJitContext::THIN_LOCK_PREV_DEPTHS_OFFSET);
    assert!(a.ctx_jit_stack_ptr == FastJitContext::JIT_STACK_PTR_OFFSET);
    assert!(a.ctx_coop_budget == FastJitContext::COOP_BUDGET_OFFSET);
    assert!(a.ctx_coop_yield_pending == FastJitContext::COOP_YIELD_PENDING_OFFSET);
    assert!(a.sf_size == FastShadowFrame::SIZE);
    assert!(a.sf_prev == FastShadowFrame::PREV_OFFSET);
    assert!(a.sf_count == FastShadowFrame::COUNT_OFFSET);
    assert!(a.sf_slots == FastShadowFrame::SLOTS_OFFSET);
    assert!(a.sf_class_ptr == FastShadowFrame::CLASS_PTR_OFFSET);
    assert!(a.sf_method_ptr == FastShadowFrame::METHOD_PTR_OFFSET);
    assert!(a.sf_ic_table_ptr == FastShadowFrame::IC_TABLE_PTR_OFFSET);
    assert!(a.sf_current_bci == FastShadowFrame::CURRENT_BCI_OFFSET);
    assert!(a.sf_inline_frame_id == FastShadowFrame::INLINE_FRAME_ID_OFFSET);
    assert!(a.call_ic_fn_ptr == CallIc::FN_PTR_OFFSET);
    assert!(a.call_ic_pic_ptr == CallIc::PIC_PTR_OFFSET);
    assert!(a.call_ic_mega_ptr == CallIc::MEGA_PTR_OFFSET);
    assert!(a.call_ic_pic_fns == CallIcPic::FNS_OFFSET);
    assert!(a.indy_ic_fn_ptr == IndyIc::FN_PTR_OFFSET);
    assert!(a.indy_ic_payload == IndyIc::PAYLOAD_OFFSET);
    assert!(a.static_ic_cell_ptr == StaticIc::CELL_PTR_OFFSET);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    let a = AbiLayout::WASM32;
    assert!(a.ctx_tlab_cursor == FastJitContext::TLAB_CURSOR_OFFSET);
    assert!(a.ctx_tlab_limit == FastJitContext::TLAB_LIMIT_OFFSET);
    assert!(a.ctx_alloc_mark_word == FastJitContext::ALLOC_MARK_WORD_OFFSET);
    assert!(a.ctx_local_alloc_objects == FastJitContext::LOCAL_ALLOC_OBJECTS_OFFSET);
    assert!(a.ctx_safepoint_flag == FastJitContext::SAFEPOINT_FLAG_OFFSET);
    assert!(a.ctx_satb_active == FastJitContext::SATB_ACTIVE_OFFSET);
    assert!(a.ctx_card_table_bias == FastJitContext::CARD_TABLE_BIAS_OFFSET);
    assert!(a.ctx_arena_base == FastJitContext::ARENA_BASE_OFFSET);
    assert!(a.ctx_arena_len == FastJitContext::ARENA_LEN_OFFSET);
    assert!(a.ctx_shadow_frame_top == FastJitContext::SHADOW_FRAME_TOP_OFFSET);
    assert!(a.ctx_pending_exception == FastJitContext::PENDING_EXCEPTION_OFFSET);
    assert!(a.ctx_object_array_type_id == FastJitContext::OBJECT_ARRAY_TYPE_ID_OFFSET);
    assert!(a.ctx_call_depth == FastJitContext::CALL_DEPTH_OFFSET);
    assert!(a.ctx_vector_tids == FastJitContext::VECTOR_TIDS_OFFSET);
    assert!(a.ctx_thin_lock_obj == FastJitContext::THIN_LOCK_OBJ_OFFSET);
    assert!(a.ctx_thin_lock_depth == FastJitContext::THIN_LOCK_DEPTH_OFFSET);
    assert!(a.ctx_thin_lock_prev_len == FastJitContext::THIN_LOCK_PREV_LEN_OFFSET);
    assert!(a.ctx_thin_lock_prev_objs == FastJitContext::THIN_LOCK_PREV_OBJS_OFFSET);
    assert!(a.ctx_thin_lock_prev_depths == FastJitContext::THIN_LOCK_PREV_DEPTHS_OFFSET);
    assert!(a.ctx_jit_stack_ptr == FastJitContext::JIT_STACK_PTR_OFFSET);
    assert!(a.ctx_coop_budget == FastJitContext::COOP_BUDGET_OFFSET);
    assert!(a.ctx_coop_yield_pending == FastJitContext::COOP_YIELD_PENDING_OFFSET);
    assert!(a.sf_size == FastShadowFrame::SIZE);
    assert!(a.sf_prev == FastShadowFrame::PREV_OFFSET);
    assert!(a.sf_count == FastShadowFrame::COUNT_OFFSET);
    assert!(a.sf_slots == FastShadowFrame::SLOTS_OFFSET);
    assert!(a.sf_class_ptr == FastShadowFrame::CLASS_PTR_OFFSET);
    assert!(a.sf_method_ptr == FastShadowFrame::METHOD_PTR_OFFSET);
    assert!(a.sf_ic_table_ptr == FastShadowFrame::IC_TABLE_PTR_OFFSET);
    assert!(a.sf_current_bci == FastShadowFrame::CURRENT_BCI_OFFSET);
    assert!(a.sf_inline_frame_id == FastShadowFrame::INLINE_FRAME_ID_OFFSET);
    assert!(a.call_ic_fn_ptr == CallIc::FN_PTR_OFFSET);
    assert!(a.call_ic_pic_ptr == CallIc::PIC_PTR_OFFSET);
    assert!(a.call_ic_mega_ptr == CallIc::MEGA_PTR_OFFSET);
    assert!(a.call_ic_pic_fns == CallIcPic::FNS_OFFSET);
    assert!(a.indy_ic_fn_ptr == IndyIc::FN_PTR_OFFSET);
    assert!(a.indy_ic_payload == IndyIc::PAYLOAD_OFFSET);
    assert!(a.static_ic_cell_ptr == StaticIc::CELL_PTR_OFFSET);
};

/// Metadata for a single inlined callee frame inside a [`FastFunction`].
///
/// An `inline_frame_id` of `0` in [`FastShadowFrame`] refers to the outer compiled method itself;
/// values `id >= 1` index `FastIcTable::inline_frames[id - 1]`.
#[derive(Clone, Copy, Debug)]
pub struct InlineFrameEntry {
    /// Parent inline-frame index (`0` = outer compiled method, `>= 1` = enclosing inlined frame).
    pub parent: u32,
    /// Bytecode offset (`bci`) in the parent frame where this callee was invoked.
    pub caller_bci: u32,
    /// Raw `Arc<Class>` pointer for this inlined callee's declaring class (retained in `owners`).
    pub class_ptr: usize,
    /// Raw `Arc<Method>` pointer for this inlined callee (retained in `owners`).
    pub method_ptr: usize,
}

/// Inline cache slot for `new` and `anewarray`.
///
/// `state`: `0` = unresolved, `1` = fast-path ready, `2` = always slow (e.g. `Reference` subclass).
#[repr(C)]
#[derive(Debug, Default)]
pub struct AllocIc {
    pub state: AtomicU32,
    pub type_id: AtomicU32,
    pub alloc_size: AtomicU32,
    pub extra_flags: AtomicU32,
}

impl AllocIc {
    pub const UNRESOLVED: u32 = 0;
    pub const READY: u32 = 1;
    pub const ALWAYS_SLOW: u32 = 2;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const TYPE_ID_OFFSET: i32 = offset_of!(Self, type_id) as i32;
    pub const ALLOC_SIZE_OFFSET: i32 = offset_of!(Self, alloc_size) as i32;
}

/// Inline cache slot for `getfield` and `putfield`.
///
/// `state`: `0` = unresolved, `1` = ready normal, `2` = ready volatile, `3` = always slow (`referent` or protected).
#[repr(C)]
#[derive(Debug, Default)]
pub struct FieldIc {
    pub state: AtomicU32,
    pub byte_offset: AtomicU32,
    pub field_kind: AtomicU32,
    pub reserved: AtomicU32,
}

impl FieldIc {
    pub const UNRESOLVED: u32 = 0;
    pub const READY: u32 = 1;
    pub const READY_VOLATILE: u32 = 2;
    pub const ALWAYS_SLOW: u32 = 3;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const BYTE_OFFSET_OFFSET: i32 = offset_of!(Self, byte_offset) as i32;
    pub const FIELD_KIND_OFFSET: i32 = offset_of!(Self, field_kind) as i32;
}

/// Inline cache slot for `getstatic` and `putstatic`.
///
/// `state`: `0` = unresolved, `1` = ready (`cell_ptr` points to pinned `StaticFieldStorage::raw`).
#[repr(C)]
#[derive(Debug, Default)]
pub struct StaticIc {
    pub state: AtomicU32,
    pub volatile: AtomicU32,
    pub cell_ptr: AtomicUsize,
}

impl StaticIc {
    pub const UNRESOLVED: u32 = 0;
    pub const READY: u32 = 1;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const VOLATILE_OFFSET: i32 = offset_of!(Self, volatile) as i32;
    pub const CELL_PTR_OFFSET: i32 = offset_of!(Self, cell_ptr) as i32;
}

/// Number of inline positive subtype cache slots per [`TypeCheckIc`] (`checkcast`/`instanceof`).
pub const TYPE_CHECK_CACHE_LEN: usize = 6;

/// Inline cache slot for `checkcast` and `instanceof`.
///
/// `state`:
/// - `0` = unresolved
/// - `1` = concrete non-final class / reference array (`header.type_id == target_type_id` or `pos_tids` match)
/// - `2` = `java/lang/Object` (matches every non-null reference)
/// - `3` = primitive array (`header.type_id == target_type_id` is exact iff)
/// - `4` = final non-array class (`header.type_id == target_type_id` is exact iff)
/// - `5` = interface or abstract class (`pos_tids` caches proven positive concrete `type_id`s)
#[repr(C)]
#[derive(Debug, Default)]
pub struct TypeCheckIc {
    pub state: AtomicU32,
    pub target_type_id: AtomicU32,
    pub pos_tids: [AtomicU32; TYPE_CHECK_CACHE_LEN],
}

impl TypeCheckIc {
    pub const UNRESOLVED: u32 = 0;
    pub const EXACT_MATCH_ONLY: u32 = 1;
    pub const ANY_OBJECT: u32 = 2;
    pub const EXACT_IFF_PRIM_ARRAY: u32 = 3;
    pub const EXACT_IFF_FINAL: u32 = 4;
    pub const SUBTYPE_CACHE: u32 = 5;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const TARGET_TYPE_ID_OFFSET: i32 = offset_of!(Self, target_type_id) as i32;

    /// Byte offset of `pos_tids[slot]`.
    #[inline]
    #[must_use]
    pub const fn pos_tid_offset(slot: usize) -> i32 {
        (offset_of!(Self, pos_tids) + slot * size_of::<AtomicU32>()) as i32
    }

    /// Records a verified positive concrete `type_id` into the first free `pos_tids` slot.
    ///
    /// Because Java class/interface inheritance is immutable once loaded (even across class
    /// redefinition), published positive entries never become stale.
    #[inline]
    pub fn record_positive_tid(&self, tid: u32) {
        if tid == 0 {
            return;
        }
        for slot in &self.pos_tids {
            let cur = slot.load(Ordering::Acquire);
            if cur == tid {
                return;
            }
            if cur == 0 {
                match slot.compare_exchange(0, tid, Ordering::Release, Ordering::Acquire) {
                    Ok(_) => return,
                    Err(observed) if observed == tid => return,
                    Err(_) => {}
                }
            }
        }
    }
}

/// Inline cache slot for non-primitive `ldc` / `ldc_w` constants (`String`, `Class`, `MethodType`,
/// `MethodHandle`, `ConstantDynamic`).
///
/// Stores the raw `ObjectHeader` pointer (`0` = unresolved) of the immutable constant object,
/// whose `GcObject` root is retained in `FastIcTable::owners`.
#[repr(C)]
#[derive(Debug, Default)]
pub struct LdcIc {
    pub value: AtomicU64,
}

/// 2-entry lock-free inline cache for typed reference array stores (`aastore`).
///
/// Each slot holds a packed `(arr_type_id << 32) | val_type_id` pair (`0` = empty) that has
/// already passed JVMS `aastore` subtype assignability. Because Java class inheritance and array
/// element types are immutable once loaded (even across JVMS class redefinition), cached valid
/// pairs never become stale and require no epoch seqlock.
#[repr(C)]
#[derive(Debug, Default)]
pub struct AastoreIc {
    pub pair0: AtomicU64,
    pub pair1: AtomicU64,
}

impl AastoreIc {
    pub const PAIR0_OFFSET: i32 = offset_of!(Self, pair0) as i32;
    pub const PAIR1_OFFSET: i32 = offset_of!(Self, pair1) as i32;

    /// Packs a nonzero `(arr_type_id, val_type_id)` pair into a single 64-bit key.
    #[inline]
    #[must_use]
    pub const fn pack(arr_type_id: u32, val_type_id: u32) -> u64 {
        ((arr_type_id as u64) << 32) | (val_type_id as u64)
    }

    /// Records a verified `(arr_type_id, val_type_id)` pair into the first free slot.
    #[inline]
    pub fn record_valid_pair(&self, arr_type_id: u32, val_type_id: u32) {
        if arr_type_id == 0 || val_type_id == 0 {
            return;
        }
        let packed = Self::pack(arr_type_id, val_type_id);
        let p0 = self.pair0.load(Ordering::Relaxed);
        if p0 == packed {
            return;
        }
        if p0 == 0
            && self
                .pair0
                .compare_exchange(0, packed, Ordering::Release, Ordering::Relaxed)
                .is_ok()
        {
            return;
        }
        let p1 = self.pair1.load(Ordering::Relaxed);
        if p1 == 0 {
            let _ = self
                .pair1
                .compare_exchange(0, packed, Ordering::Release, Ordering::Relaxed);
        }
    }
}

/// Number of polymorphic `(receiver_type_id, fn_ptr)` slots stored inline in [`CallIcPic`].
pub const PIC_ENTRIES: usize = 4;

/// Immutable published PIC table for [`CallIc::POLYMORPHIC_FAST`].
///
/// Writers allocate a new `Arc<CallIcPic>`, retain it in `FastIcTable::owners` so in-flight
/// JIT readers never observe use-after-free, and publish its pointer into [`CallIc::pic_ptr`]
/// with `Release`. JIT readers perform a single `Acquire` load of `pic_ptr` followed by plain
/// `readonly` loads of `tids` and `fns`, eliminating per-slot atomics and seqlock epoch checks.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CallIcPic {
    pub tids: [u32; PIC_ENTRIES],
    pub fns: [usize; PIC_ENTRIES],
}

impl CallIcPic {
    pub const TIDS_OFFSET: i32 = offset_of!(Self, tids) as i32;
    pub const FNS_OFFSET: i32 = offset_of!(Self, fns) as i32;

    /// Byte offset of `tids[slot]` within [`CallIcPic`].
    #[inline]
    #[must_use]
    pub const fn tid_offset(slot: usize) -> i32 {
        Self::TIDS_OFFSET + (slot * size_of::<u32>()) as i32
    }

    /// Byte offset of `fns[slot]` within [`CallIcPic`].
    #[inline]
    #[must_use]
    pub const fn fn_offset(slot: usize) -> i32 {
        Self::FNS_OFFSET + (slot * size_of::<usize>()) as i32
    }
}

/// Single open-addressed slot in [`CallIcMega`].
#[repr(C)]
#[derive(Debug, Default)]
pub struct CallIcMegaEntry {
    pub tid: u32,
    pub hit_count: AtomicU32,
    pub fn_ptr: usize,
    #[cfg(target_pointer_width = "32")]
    pub pad2: u32,
}

impl CallIcMegaEntry {
    pub const SIZE: usize = size_of::<Self>();
    pub const TID_OFFSET: i32 = offset_of!(Self, tid) as i32;
    pub const HIT_COUNT_OFFSET: i32 = offset_of!(Self, hit_count) as i32;
    pub const FN_PTR_OFFSET: i32 = offset_of!(Self, fn_ptr) as i32;
}

const _: () = assert!(CallIcMegaEntry::SIZE == 16);
const _: () = assert!(CallIcMegaEntry::HIT_COUNT_OFFSET == 4);
const _: () = assert!(CallIcMegaEntry::FN_PTR_OFFSET == 8);

/// Immutable single-allocation power-of-two open-addressed dispatch table for
/// [`CallIc::MEGAMORPHIC`] virtual and interface sites.
///
/// Layout of the contiguous `entries` buffer (`table_addr()` stored in [`CallIc::mega_ptr`]):
/// - `entries[0]`: 16-byte header with `tid = mask`, `hit_count = len`, `fn_ptr = 0`.
/// - `entries[1..=cap]`: `cap` (power of two) open-addressed [`CallIcMegaEntry`] slots.
///
/// Retained in `FastIcTable::owners` so megamorphic call sites probe inline in Cranelift JIT code
/// with ONE single base pointer (`mega_ptr + 16 + (idx << 4)`), zero secondary pointer indirection,
/// zero FFI, and zero locks.
#[derive(Debug)]
pub struct CallIcMega {
    entries: Box<[CallIcMegaEntry]>,
}

impl CallIcMega {
    /// Byte offset of `mask: u32` inside the contiguous `entries` buffer (`entries[0].tid`).
    pub const MASK_OFFSET: i32 = CallIcMegaEntry::TID_OFFSET;
    /// Byte offset of `entries[1]` (hash slot 0) from `table_addr()`.
    pub const ENTRIES_OFFSET: i32 = CallIcMegaEntry::SIZE as i32;
    /// Per-receiver hit count at which an unspecialized megamorphic site signals readiness for
    /// Top-K frequency-weighted partial megamorphic inlining.
    pub const MEGA_PROFILE_PROMOTE_THRESHOLD: u32 = 16_384;
    /// Per-receiver miss count on a Tier-3a partial-megamorphic fallback site that signals a
    /// workload phase shift (triggering one unbiased Phase-2 re-profile and final Tier-3b compile).
    pub const MEGA_PROFILE_RESPECIALIZE_THRESHOLD: u32 = 1_200_000;
    /// Per-receiver hit count collected during an unbiased Phase-2 re-profile before promoting to
    /// final Tier-3b specialization.
    pub const MEGA_PROFILE_REPROFILE_THRESHOLD: u32 = 150_000;

    /// Computes the unmasked 2-cycle bucket hash for `tid` (mirrored in Cranelift IR in
    /// `compiler::calls`). Dense sequential Immix `type_id`s distribute collision-free.
    #[inline]
    #[must_use]
    pub const fn hash_tid(tid: u32) -> u32 {
        tid ^ (tid >> 8)
    }

    /// Returns the raw base pointer of the contiguous `[header, slots...]` allocation stored in
    /// [`CallIc::mega_ptr`].
    #[inline]
    #[must_use]
    pub fn table_addr(&self) -> usize {
        self.entries.as_ptr() as usize
    }

    /// Snapshots non-zero `(tid, hit_count)` counters from a live contiguous `CallIcMega` buffer.
    ///
    /// # Safety
    /// `table_addr` must be zero or a live pointer returned by [`Self::table_addr`] whose owning
    /// `Arc<CallIcMega>` is still alive (e.g. retained in `FastIcTable::owners`).
    #[must_use]
    pub unsafe fn snapshot_hit_counts(table_addr: usize) -> AHashMap<u32, u32> {
        let mut counts = AHashMap::default();
        if table_addr == 0 {
            return counts;
        }
        let base = table_addr as *const CallIcMegaEntry;
        // SAFETY: `entries[0]` is always the header with `tid = mask`.
        let mask = unsafe { (*base).tid as usize };
        let cap = mask.saturating_add(1);
        for i in 1..=cap {
            // SAFETY: `entries` has length `cap + 1` (`0..=cap`).
            let slot = unsafe { &*base.add(i) };
            if slot.tid != 0 {
                let hits = slot.hit_count.load(Ordering::Relaxed);
                if hits != 0 {
                    counts.insert(slot.tid, hits);
                }
            }
        }
        counts
    }

    /// Builds an immutable single-allocation open-addressed table (load factor <= 25%) from
    /// `(tid, fn_ptr)` pairs.
    ///
    /// Guarantees at least one empty (`tid == 0`) sentinel slot so inline linear probing always
    /// terminates without bounds checks.
    #[must_use]
    pub fn build(items: &[(u32, usize)]) -> Arc<Self> {
        Self::build_with_hits(items, &AHashMap::default())
    }

    /// Builds an open-addressed megamorphic table while preserving existing per-receiver hit
    /// counts from `prev_hits` across table growth or target replacement.
    #[must_use]
    pub fn build_with_hits(items: &[(u32, usize)], prev_hits: &AHashMap<u32, u32>) -> Arc<Self> {
        let valid_count = items
            .iter()
            .filter(|&&(tid, fn_ptr)| tid != 0 && fn_ptr != 0)
            .count();
        let cap = valid_count
            .saturating_mul(4)
            .checked_next_power_of_two()
            .unwrap_or(16)
            .max(16);
        let mask = cap - 1;
        let max_entries = u32::try_from(cap - 1).unwrap_or(u32::MAX);
        let mut table: Box<[CallIcMegaEntry]> = std::iter::repeat_with(CallIcMegaEntry::default)
            .take(cap + 1)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let mut count = 0u32;
        for &(tid, fn_ptr) in items {
            if tid == 0 || fn_ptr == 0 {
                continue;
            }
            let hits = prev_hits.get(&tid).copied().unwrap_or(0);
            let mut idx = (Self::hash_tid(tid) as usize) & mask;
            for _ in 0..cap {
                if let Some(slot) = table.get_mut(idx + 1) {
                    if slot.tid == tid {
                        slot.fn_ptr = fn_ptr;
                        slot.hit_count.store(hits, Ordering::Relaxed);
                        break;
                    }
                    if slot.tid == 0 {
                        if count >= max_entries {
                            break;
                        }
                        count = count.saturating_add(1);
                        slot.tid = tid;
                        slot.fn_ptr = fn_ptr;
                        slot.hit_count.store(hits, Ordering::Relaxed);
                        break;
                    }
                }
                idx = (idx + 1) & mask;
            }
        }
        if let Some(header) = table.first_mut() {
            header.tid = mask as u32;
            header.hit_count.store(count, Ordering::Relaxed);
            header.fn_ptr = 0;
        }
        Arc::new(Self { entries: table })
    }
}

/// Inline cache slot for `invokestatic`, `invokespecial`, `invokevirtual`, `invokeinterface`.
///
/// `state`:
/// - `0` = unresolved
/// - `1` = direct static/special/devirtualized `FastFunction` target (`fn_ptr`)
/// - `2` = polymorphic virtual/interface `FastFunction` table (`pic_ptr -> CallIcPic`)
/// - `3` = `java/lang/Object.<init>()V` no-op
/// - `4` = slow VM dispatch fallback (non-fast static/special target)
/// - `5` = megamorphic virtual/interface table (`mega_ptr -> CallIcMega`, >[`PIC_ENTRIES`] types)
/// - `6` = inlined callee guard (invalidated back to `UNRESOLVED` on class redefinition)
///
/// Memory-ordering protocol:
/// - Writers synchronize via `lock` (`0 -> 1`) and verify [`FastIcTable::call_epoch`] so an
///   in-flight resolution cannot publish a stale target after a concurrent
///   [`FastIcTable::reset_calls`].
/// - `fn_ptr`, `pic_ptr`, and `mega_ptr` occupy distinct fields and point only to immutable
///   targets retained in `FastIcTable::owners`, so concurrent readers never observe type
///   confusion, torn `(type_id, fn_ptr)` pairs, or use-after-free on any architecture.
#[repr(C)]
#[derive(Debug, Default)]
pub struct CallIc {
    pub state: AtomicU32,
    pub pic_count: AtomicU32,
    pub lock: AtomicU32,
    /// Per-site static metadata flags (e.g. [`Self::FLAG_GUARDED_MISS`]).
    pub flags: AtomicU32,
    /// `DIRECT_FAST` target function pointer.
    pub fn_ptr: AtomicUsize,
    /// `POLYMORPHIC_FAST` immutable [`CallIcPic`] pointer (`0` when empty or reset).
    pub pic_ptr: AtomicUsize,
    /// `MEGAMORPHIC` immutable [`CallIcMega`] pointer (`0` when empty or reset).
    pub mega_ptr: AtomicUsize,
}

impl CallIc {
    pub const UNRESOLVED: u32 = 0;
    pub const DIRECT_FAST: u32 = 1;
    pub const POLYMORPHIC_FAST: u32 = 2;
    pub const NOOP_INIT: u32 = 3;
    pub const SLOW_ONLY: u32 = 4;
    pub const MEGAMORPHIC: u32 = 5;
    /// The compiled caller can enter the embedded bytecode until its call sites are invalidated.
    pub const INLINED: u32 = 6;
    /// Flag bit indicating this `CallIc` is the fallback miss site of a speculatively guarded
    /// virtual/interface inline (as opposed to an ordinary uninlined call site).
    pub const FLAG_GUARDED_MISS: u32 = 1 << 0;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const PIC_COUNT_OFFSET: i32 = offset_of!(Self, pic_count) as i32;
    pub const LOCK_OFFSET: i32 = offset_of!(Self, lock) as i32;
    pub const FN_PTR_OFFSET: i32 = offset_of!(Self, fn_ptr) as i32;
    pub const PIC_PTR_OFFSET: i32 = offset_of!(Self, pic_ptr) as i32;
    pub const MEGA_PTR_OFFSET: i32 = offset_of!(Self, mega_ptr) as i32;

    /// Returns the current IC state.
    #[inline]
    #[must_use]
    pub fn state_value(&self) -> u32 {
        self.state.load(Ordering::Acquire)
    }

    /// Marks this `CallIc` as the fallback miss site of a guarded speculative inline.
    #[inline]
    pub fn mark_guarded_miss(&self) {
        self.flags
            .fetch_or(Self::FLAG_GUARDED_MISS, Ordering::Relaxed);
    }

    /// Returns `true` if this `CallIc` is the fallback miss site of a guarded speculative inline.
    #[inline]
    #[must_use]
    pub fn is_guarded_miss(&self) -> bool {
        (self.flags.load(Ordering::Relaxed) & Self::FLAG_GUARDED_MISS) != 0
    }

    /// Returns the number of populated polymorphic receiver-type entries (`0..=PIC_ENTRIES`).
    #[inline]
    #[must_use]
    pub fn pic_len(&self) -> usize {
        self.pic_count.load(Ordering::Acquire) as usize
    }

    /// Returns the observed concrete receiver `type_id`s from this site's polymorphic inline cache
    /// (up to [`PIC_ENTRIES`], empty if unresolved/direct/megamorphic).
    #[must_use]
    pub fn observed_pic_type_ids(&self) -> Vec<u32> {
        if self.state.load(Ordering::Acquire) != Self::POLYMORPHIC_FAST {
            return Vec::new();
        }
        let pic_addr = self.pic_ptr.load(Ordering::Acquire);
        if pic_addr == 0 {
            return Vec::new();
        }
        let count = (self.pic_count.load(Ordering::Acquire) as usize).min(PIC_ENTRIES);
        // SAFETY: `pic_addr` points to an immutable `Arc<CallIcPic>` retained in `FastIcTable::owners`.
        let pic = unsafe { &*(pic_addr as *const CallIcPic) };
        pic.tids
            .iter()
            .take(count)
            .copied()
            .filter(|&tid| tid != 0)
            .collect()
    }

    /// Returns the top `max_k` observed `(tid, hit_count)` receivers sorted by descending
    /// `hit_count` along with the total observed hit count across all megamorphic entries.
    #[must_use]
    pub fn hot_megamorphic_targets(&self, max_k: usize) -> (Vec<(u32, u32)>, u64) {
        if self.state.load(Ordering::Acquire) != Self::MEGAMORPHIC {
            return (Vec::new(), 0);
        }
        let mega_addr = self.mega_ptr.load(Ordering::Acquire);
        if mega_addr == 0 {
            return (Vec::new(), 0);
        }
        // SAFETY: `mega_addr` points to an `Arc<CallIcMega>` retained in `FastIcTable::owners`.
        let counts = unsafe { CallIcMega::snapshot_hit_counts(mega_addr) };
        let mut total: u64 = 0;
        let mut entries: Vec<(u32, u32)> = Vec::with_capacity(counts.len());
        for (tid, hits) in counts {
            total = total.saturating_add(u64::from(hits));
            entries.push((tid, hits));
        }
        entries.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        entries.truncate(max_k);
        (entries, total)
    }

    fn reset_locked(&self) {
        self.mega_ptr.store(0, Ordering::Release);
        self.pic_ptr.store(0, Ordering::Release);
        self.pic_count.store(0, Ordering::Release);
        self.state.store(Self::UNRESOLVED, Ordering::Release);
    }

    /// Resets this call site back to [`Self::UNRESOLVED`] and clears published PIC/megamorphic
    /// table pointers (used after class redefinition or native-method prefix updates).
    pub fn reset(&self) {
        let _lock = CallIcLockGuard::acquire(self);
        self.reset_locked();
        // Existing `fn_ptr`, `CallIcPic`, and `CallIcMega` objects remain retained in
        // `FastIcTable::owners` so any in-flight reader completes safely.
    }
}

struct CallIcLockGuard<'a>(&'a CallIc);

impl<'a> CallIcLockGuard<'a> {
    #[inline]
    fn acquire(ic: &'a CallIc) -> Self {
        while ic
            .lock
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        Self(ic)
    }
}

impl Drop for CallIcLockGuard<'_> {
    fn drop(&mut self) {
        self.0.lock.store(0, Ordering::Release);
    }
}

/// Inline cache slot for `invokedynamic`.
///
/// `state`:
/// - `0` (`UNRESOLVED`) = not yet linked
/// - `1` (`CONSTANT_VALUE`) = frozen `ConstantCallSite` returning a constant value in `payload`
///   (e.g., zero-capture `LambdaMetafactory` singleton or `MethodHandles.constant`)
/// - `2` (`DIRECT_STATIC_FAST`) = frozen `ConstantCallSite` targeting a direct static `FastFunction`
/// - `3` (`DIRECT_RECEIVER_FAST`) = frozen `ConstantCallSite` targeting a direct instance
///   `FastFunction` (null-checks argument 0 before direct `call_indirect`)
/// - `4` (`SLOW_ONLY`) = dynamic or adapted call site (`MutableCallSite`, `VolatileCallSite`,
///   `StringConcatFactory` recipe, or non-JIT target)
/// - `5` (`CONSTRUCT_FAST`) = frozen `ConstantCallSite` targeting a `DirectMethodHandle$Constructor`
///   (e.g., capturing `LambdaMetafactory` lambda): `fn_ptr` holds the compiled `<init>` entry point
///   and `payload` packs `(type_id as u64) | ((alloc_size as u64) << 32)` for inline TLAB alloc.
#[repr(C)]
#[derive(Debug, Default)]
pub struct IndyIc {
    pub state: AtomicU32,
    pub epoch: AtomicU32,
    pub lock: AtomicU32,
    pub reserved: u32,
    pub fn_ptr: AtomicUsize,
    pub payload: AtomicU64,
}

impl IndyIc {
    pub const UNRESOLVED: u32 = 0;
    pub const CONSTANT_VALUE: u32 = 1;
    pub const DIRECT_STATIC_FAST: u32 = 2;
    pub const DIRECT_RECEIVER_FAST: u32 = 3;
    pub const SLOW_ONLY: u32 = 4;
    pub const CONSTRUCT_FAST: u32 = 5;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const EPOCH_OFFSET: i32 = offset_of!(Self, epoch) as i32;
    pub const LOCK_OFFSET: i32 = offset_of!(Self, lock) as i32;
    pub const FN_PTR_OFFSET: i32 = offset_of!(Self, fn_ptr) as i32;
    pub const PAYLOAD_OFFSET: i32 = offset_of!(Self, payload) as i32;

    /// Returns the current IC state.
    #[inline]
    #[must_use]
    pub fn state_value(&self) -> u32 {
        self.state.load(Ordering::Acquire)
    }

    /// Resets this `invokedynamic` IC back to [`Self::UNRESOLVED`] under the seqlock epoch
    /// protocol (used after class redefinition so constant direct targets re-link cleanly).
    pub fn reset(&self) {
        while self
            .lock
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.state.store(Self::UNRESOLVED, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.lock.store(0, Ordering::Release);
    }
}

/// Target state committed to a [`CallIc`] slot via [`FastIcTable::try_populate_call`] or
/// [`CallIcPopulateGuard::commit`].
pub enum CallIcTarget {
    /// Static or special direct fast-JIT call target.
    DirectFast {
        fn_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
    },
    /// Polymorphic virtual or interface fast-JIT call entry guarded by `expected_type_id`.
    PolymorphicFast {
        expected_type_id: u32,
        fn_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
    },
    /// Elidable `java/lang/Object.<init>()V` invocation.
    NoopInit,
    /// Permanently dispatch via the VM slow path until invalidated.
    SlowOnly,
}

impl Debug for CallIcTarget {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DirectFast { fn_ptr, .. } => f
                .debug_struct("DirectFast")
                .field("fn_ptr", &(*fn_ptr as *const ()))
                .finish_non_exhaustive(),
            Self::PolymorphicFast {
                expected_type_id,
                fn_ptr,
                ..
            } => f
                .debug_struct("PolymorphicFast")
                .field("expected_type_id", expected_type_id)
                .field("fn_ptr", &(*fn_ptr as *const ()))
                .finish_non_exhaustive(),
            Self::NoopInit => f.write_str("NoopInit"),
            Self::SlowOnly => f.write_str("SlowOnly"),
        }
    }
}

/// Exclusive writer guard for a single [`CallIc`] slot claimed via
/// [`FastIcTable::begin_populate_call`].
///
/// Holds [`CallIc::lock`] until dropped, guaranteeing the lock is never left wedged on panic or
/// early return and that [`Self::commit`] refuses to publish a stale target if
/// [`FastIcTable::reset_calls`] incremented [`FastIcTable::call_epoch`] concurrently.
#[derive(Debug)]
pub struct CallIcPopulateGuard<'a> {
    table: &'a FastIcTable,
    ic: &'a CallIc,
    expected_epoch: u64,
}

impl CallIcPopulateGuard<'_> {
    /// Writes target metadata under [`CallIc::lock`] if no concurrent [`FastIcTable::reset_calls`]
    /// invalidated `expected_epoch`.
    ///
    /// Returns `true` if the target was published (or already cached in the PIC), or `false` if a
    /// concurrent invalidation occurred or the slot state was incompatible.
    #[must_use]
    pub fn commit(self, target: CallIcTarget) -> bool {
        if self.table.call_epoch.load(Ordering::SeqCst) != self.expected_epoch {
            return false;
        }
        let cur_state = self.ic.state.load(Ordering::Acquire);
        match target {
            CallIcTarget::DirectFast { fn_ptr, owner } => {
                if cur_state != CallIc::UNRESOLVED {
                    return false;
                }
                self.table.retain_owner(owner);
                self.ic.fn_ptr.store(fn_ptr, Ordering::Release);
                self.ic.state.store(CallIc::DIRECT_FAST, Ordering::Release);
            }
            CallIcTarget::PolymorphicFast {
                expected_type_id,
                fn_ptr,
                owner,
            } => {
                if expected_type_id == 0
                    || !matches!(cur_state, CallIc::UNRESOLVED | CallIc::POLYMORPHIC_FAST)
                {
                    return false;
                }
                let count = (self.ic.pic_count.load(Ordering::Acquire) as usize).min(PIC_ENTRIES);
                let cur_pic_addr = self.ic.pic_ptr.load(Ordering::Acquire);
                let mut pic = if cur_pic_addr != 0 {
                    // SAFETY: `cur_pic_addr` points to an immutable `Arc<CallIcPic>` retained in
                    // `self.table.owners`.
                    unsafe { *(cur_pic_addr as *const CallIcPic) }
                } else {
                    CallIcPic::default()
                };
                for &tid in pic.tids.iter().take(count) {
                    if tid == expected_type_id {
                        return true;
                    }
                }
                self.table.retain_owner(owner);
                if count < PIC_ENTRIES {
                    if let (Some(tid_slot), Some(fn_slot)) =
                        (pic.tids.get_mut(count), pic.fns.get_mut(count))
                    {
                        *tid_slot = expected_type_id;
                        *fn_slot = fn_ptr;
                    }
                    let new_pic = Arc::new(pic);
                    let new_pic_addr = Arc::as_ptr(&new_pic) as usize;
                    self.table.retain_owner(new_pic);
                    self.ic.pic_ptr.store(new_pic_addr, Ordering::Release);
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "count < PIC_ENTRIES (4) always fits in u32"
                    )]
                    self.ic
                        .pic_count
                        .store((count + 1) as u32, Ordering::Release);
                    self.ic
                        .state
                        .store(CallIc::POLYMORPHIC_FAST, Ordering::Release);
                } else {
                    // Transition from 4-entry PIC to inline open-addressed `CallIcMega`, pre-seeding
                    // all existing PIC targets plus the new 5th receiver class immediately!
                    let ic_addr = std::ptr::from_ref(self.ic) as usize;
                    let mut items = Vec::with_capacity(PIC_ENTRIES + 1);
                    {
                        let mut guard = self
                            .table
                            .megamorphic
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        for (&tid, &f) in pic.tids.iter().zip(pic.fns.iter()) {
                            if tid != 0 && f != 0 {
                                guard.insert((ic_addr, tid), f);
                            }
                        }
                        guard.insert((ic_addr, expected_type_id), fn_ptr);
                        for (&(addr, tid), &f) in guard.iter() {
                            if addr == ic_addr {
                                items.push((tid, f));
                            }
                        }
                    }
                    let mega = CallIcMega::build(&items);
                    let mega_addr = mega.table_addr();
                    self.table.retain_owner(mega);
                    self.ic.mega_ptr.store(mega_addr, Ordering::Release);
                    self.ic.state.store(CallIc::MEGAMORPHIC, Ordering::Release);
                }
            }
            CallIcTarget::NoopInit => {
                if cur_state != CallIc::UNRESOLVED {
                    return false;
                }
                self.ic.state.store(CallIc::NOOP_INIT, Ordering::Release);
            }
            CallIcTarget::SlowOnly => {
                if cur_state != CallIc::UNRESOLVED {
                    return false;
                }
                self.ic.state.store(CallIc::SLOW_ONLY, Ordering::Release);
            }
        }
        true
    }
}

impl Drop for CallIcPopulateGuard<'_> {
    fn drop(&mut self) {
        self.ic.lock.store(0, Ordering::Release);
    }
}

/// Call-kind discriminant passed to `jit_fast_invoke_slow`.
pub const FAST_INVOKE_STATIC: u32 = 0;
pub const FAST_INVOKE_SPECIAL: u32 = 1;
pub const FAST_INVOKE_VIRTUAL: u32 = 2;
pub const FAST_INVOKE_INTERFACE: u32 = 3;

/// Reason why a compiled Tier-2 function triggered on-stack deoptimization to the Register VM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum DeoptReason {
    /// A Class Hierarchy Analysis (CHA) single-implementation assumption was invalidated.
    ClassHierarchyInvalidated = 0,
    /// A speculative monomorphic/bimorphic receiver `type_id` guard failed.
    TypeGuardFailed = 1,
    /// An uncommon-trap cold path was reached.
    UncommonTrap = 2,
    /// Single-threaded `wasm32` cooperative yield (non-invalidating continuation capture).
    CoopYield = 3,
    /// Single-threaded `wasm32` cold `athrow`-only tail offloaded to the interpreter without
    /// invalidating compiled code, keeping hot Wasm functions compact and L1i-resident.
    ColdThrow = 4,
}

/// Static frame-reconstruction descriptor for one logical Java frame inside a [`DeoptSite`].
///
/// Ordered from outer compiled method (index `0`) to innermost inlined callee so the runtime can
/// push exact reconstructed frames onto `JavaStack` and resume execution in the Stage-3 Register VM.
#[derive(Clone, Debug)]
pub struct DeoptFrameDesc {
    /// Raw `Arc<CompiledClassOwner>` pointer retained in `FastIcTable`'s owner table.
    pub class_ptr: usize,
    /// Raw `Arc<Method>` pointer retained in `FastIcTable`'s owner table.
    pub method_ptr: usize,
    /// Exact JVM bytecode offset (`bci`) at which execution resumes in this frame.
    pub bci: u32,
    /// Local variable indices and value kinds serialized into the deopt value buffer.
    pub locals: Box<[(u16, FastValueKind)]>,
    /// Operand stack slot value kinds serialized into the deopt value buffer (bottom to top).
    pub stack: Box<[FastValueKind]>,
    /// Whether this frame expects a return value from the nested callee above it (non-top frames).
    pub has_return_type: bool,
}

/// Complete Register-VM deoptimization metadata for a single uncommon-trap site inside a
/// [`FastFunction`].
#[derive(Clone, Debug)]
pub struct DeoptSite {
    pub frames: Box<[DeoptFrameDesc]>,
    pub reason: DeoptReason,
}

/// Pinned inline-cache storage owned by a single [`FastFunction`].
pub struct FastIcTable {
    pub allocs: Box<[AllocIc]>,
    pub fields: Box<[FieldIc]>,
    pub statics: Box<[StaticIc]>,
    pub type_checks: Box<[TypeCheckIc]>,
    pub aastores: Box<[AastoreIc]>,
    pub ldcs: Box<[LdcIc]>,
    pub calls: Box<[CallIc]>,
    pub indys: Box<[IndyIc]>,
    pub inline_frames: Box<[InlineFrameEntry]>,
    /// Per-`CallIc` `(scope_id, declaring_method_ptr, bci)` metadata for Tier-2/Tier-3 profile
    /// extraction across both root and inlined call scopes.
    call_site_locations: OnceLock<Box<[(usize, usize, u32)]>>,
    /// Deoptimization descriptors indexed by `site_id` passed to [`symbols::DEOPT_TRAP`].
    deopt_sites: OnceLock<Box<[DeoptSite]>>,
    /// Number of times a deoptimization trap has fired on this compiled function.
    deopt_count: AtomicU32,
    /// Per-function Class Hierarchy Analysis validity flag (`1` = valid, `0` = invalidated).
    /// Checked by speculative CHA-inlined sites and cleared by [`Self::reset_calls`].
    cha_valid: AtomicU32,
    /// Set to `1` by an unspecialized megamorphic call site once a receiver hits
    /// [`CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD`], signaling Top-K recompilation readiness.
    mega_profile_ready: AtomicU32,
    /// Set to `1` when a Tier-2 guarded function populates a fallback `POLYMORPHIC_FAST` site on
    /// a newly observed receiver class and its guarded-miss counter crosses
    /// [`Self::GUARDED_MISS_REOPT_THRESHOLD`], signaling batched safepoint re-specialization.
    pic_miss_reopt_ready: AtomicU32,
    /// Runtime count of speculative guard misses across guarded-inline `miss_block`s in this
    /// function; triggers `pic_miss_reopt_ready` once it crosses
    /// [`Self::GUARDED_MISS_REOPT_THRESHOLD`].
    guarded_miss_hits: AtomicU32,
    /// Tier-1 invocation counter on `wasm32`; triggers `t1_promote_ready` once it crosses
    /// [`Self::T1_PROMOTE_THRESHOLD`] so cold 1-shot methods never pay synchronous T2 compile cost.
    t1_invocations: AtomicU32,
    /// Set to `1` when a Tier-1 `wasm32` function crosses [`Self::T1_PROMOTE_THRESHOLD`].
    t1_promote_ready: AtomicU32,
    /// One-shot flag ensuring safepoint-sampled Tier-2 checks fire at most once per IC table.
    safepoint_tier2_checked: AtomicU32,
    /// Monotonically incremented by [`Self::reset_calls`] to fence off stale pre-invalidation
    /// call resolutions from populating [`CallIc`] slots after class redefinition.
    call_epoch: AtomicU64,
    /// Synchronous dispatch cache for `CallIc::MEGAMORPHIC` sites mapping `(ic_addr, recv_tid) -> fn_ptr`.
    /// Cleared on [`Self::reset_calls`] under `call_epoch` fencing.
    megamorphic: RwLock<AHashMap<(usize, u32), usize>>,
    owners: Mutex<Vec<Arc<dyn Any + Send + Sync>>>,
}

impl Debug for FastIcTable {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastIcTable")
            .field("allocs", &self.allocs.len())
            .field("fields", &self.fields.len())
            .field("statics", &self.statics.len())
            .field("type_checks", &self.type_checks.len())
            .field("aastores", &self.aastores.len())
            .field("ldcs", &self.ldcs.len())
            .field("calls", &self.calls.len())
            .field("indys", &self.indys.len())
            .field("inline_frames", &self.inline_frames.len())
            .finish_non_exhaustive()
    }
}

// SAFETY: All IC slots use atomics; `megamorphic` uses `RwLock`; `owners` uses `Mutex`.
unsafe impl Send for FastIcTable {}
// SAFETY: All IC slots use atomics; `megamorphic` uses `RwLock`; `owners` uses `Mutex`.
unsafe impl Sync for FastIcTable {}

impl FastIcTable {
    /// Creates a new pinned IC table with the given per-kind site counts and inline-frame entries.
    #[must_use]
    pub fn new(
        alloc_count: usize,
        field_count: usize,
        static_count: usize,
        type_check_count: usize,
        call_count: usize,
        indy_count: usize,
        inline_frames: Vec<InlineFrameEntry>,
    ) -> Self {
        Self::with_extended(
            alloc_count,
            field_count,
            static_count,
            type_check_count,
            0,
            0,
            call_count,
            indy_count,
            inline_frames,
        )
    }

    /// Creates a new pinned IC table including typed `aastore` and `ldc` inline-cache slots.
    #[expect(clippy::too_many_arguments)]
    #[must_use]
    pub fn with_extended(
        alloc_count: usize,
        field_count: usize,
        static_count: usize,
        type_check_count: usize,
        aastore_count: usize,
        ldc_count: usize,
        call_count: usize,
        indy_count: usize,
        inline_frames: Vec<InlineFrameEntry>,
    ) -> Self {
        Self {
            allocs: std::iter::repeat_with(AllocIc::default)
                .take(alloc_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            fields: std::iter::repeat_with(FieldIc::default)
                .take(field_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            statics: std::iter::repeat_with(StaticIc::default)
                .take(static_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            type_checks: std::iter::repeat_with(TypeCheckIc::default)
                .take(type_check_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            aastores: std::iter::repeat_with(AastoreIc::default)
                .take(aastore_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            ldcs: std::iter::repeat_with(LdcIc::default)
                .take(ldc_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            calls: std::iter::repeat_with(CallIc::default)
                .take(call_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            indys: std::iter::repeat_with(IndyIc::default)
                .take(indy_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            inline_frames: inline_frames.into_boxed_slice(),
            call_site_locations: OnceLock::new(),
            deopt_sites: OnceLock::new(),
            deopt_count: AtomicU32::new(0),
            cha_valid: AtomicU32::new(1),
            mega_profile_ready: AtomicU32::new(0),
            pic_miss_reopt_ready: AtomicU32::new(0),
            guarded_miss_hits: AtomicU32::new(0),
            t1_invocations: AtomicU32::new(0),
            t1_promote_ready: AtomicU32::new(0),
            safepoint_tier2_checked: AtomicU32::new(0),
            call_epoch: AtomicU64::new(0),
            megamorphic: RwLock::new(AHashMap::default()),
            owners: Mutex::new(Vec::new()),
        }
    }

    /// Publishes the `(scope_id, declaring_method_ptr, bci)` mapping for each [`CallIc`] slot once
    /// at compile end.
    pub fn set_call_site_locations(&self, locations: Vec<(usize, usize, u32)>) {
        let _ = self.call_site_locations.set(locations.into_boxed_slice());
    }

    /// Returns all observed concrete receiver `type_id`s at root-method call site `bci` from this
    /// function's populated [`CallIc`] PICs (used by Tier-2 speculative recompilation).
    #[must_use]
    pub fn observed_call_receivers_at(&self, bci: u32) -> Vec<u32> {
        let Some(locs) = self.call_site_locations.get() else {
            return Vec::new();
        };
        for (idx, &(scope_id, _, site_bci)) in locs.iter().enumerate() {
            if scope_id == 0
                && site_bci == bci
                && let Some(ic) = self.calls.get(idx)
            {
                return ic.observed_pic_type_ids();
            }
        }
        Vec::new()
    }

    /// Returns all observed concrete receiver `type_id`s at `(method_ptr, bci)` across both root
    /// and inlined call scopes in this function's populated [`CallIc`] PICs.
    #[must_use]
    pub fn observed_call_receivers_for_method(&self, method_ptr: usize, bci: u32) -> Vec<u32> {
        let Some(locs) = self.call_site_locations.get() else {
            return Vec::new();
        };
        let mut tids = Vec::new();
        for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
            if mptr == method_ptr
                && site_bci == bci
                && let Some(ic) = self.calls.get(idx)
            {
                for tid in ic.observed_pic_type_ids() {
                    if !tids.contains(&tid) {
                        tids.push(tid);
                    }
                }
            }
        }
        tids
    }

    /// Returns `true` if root-method call site `bci` has already observed more than 4 concrete
    /// receiver classes (`CallIc::MEGAMORPHIC`).
    #[must_use]
    pub fn is_call_site_megamorphic_at(&self, bci: u32) -> bool {
        let Some(locs) = self.call_site_locations.get() else {
            return false;
        };
        for (idx, &(scope_id, _, site_bci)) in locs.iter().enumerate() {
            if scope_id == 0
                && site_bci == bci
                && let Some(ic) = self.calls.get(idx)
            {
                return ic.state_value() == CallIc::MEGAMORPHIC;
            }
        }
        false
    }

    /// Returns the `(scope_id, method_ptr, bci)` metadata for call IC slot `idx`, if recorded.
    #[inline]
    #[must_use]
    pub fn call_site_location(&self, idx: usize) -> Option<(usize, usize, u32)> {
        self.call_site_locations.get()?.get(idx).copied()
    }

    /// Returns `true` if `(method_ptr, bci)` at any root or inlined scope is `CallIc::MEGAMORPHIC`.
    #[must_use]
    pub fn is_call_site_megamorphic_for_method(&self, method_ptr: usize, bci: u32) -> bool {
        let Some(locs) = self.call_site_locations.get() else {
            return false;
        };
        for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
            if mptr == method_ptr
                && site_bci == bci
                && let Some(ic) = self.calls.get(idx)
                && ic.state_value() == CallIc::MEGAMORPHIC
            {
                return true;
            }
        }
        false
    }

    /// Returns the top `max_k` observed `(tid, hit_count)` receivers and total observed hits at
    /// root-method megamorphic call site `bci`.
    #[must_use]
    pub fn hot_megamorphic_targets_at(&self, bci: u32, max_k: usize) -> (Vec<(u32, u32)>, u64) {
        let Some(locs) = self.call_site_locations.get() else {
            return (Vec::new(), 0);
        };
        for (idx, &(scope_id, _, site_bci)) in locs.iter().enumerate() {
            if scope_id == 0
                && site_bci == bci
                && let Some(ic) = self.calls.get(idx)
            {
                return ic.hot_megamorphic_targets(max_k);
            }
        }
        (Vec::new(), 0)
    }

    /// Aggregates the top `max_k` observed `(tid, hit_count)` receivers and total hits at
    /// `(method_ptr, bci)` across all root and inlined megamorphic call scopes in this table.
    #[must_use]
    pub fn hot_megamorphic_targets_for_method(
        &self,
        method_ptr: usize,
        bci: u32,
        max_k: usize,
    ) -> (Vec<(u32, u32)>, u64) {
        let Some(locs) = self.call_site_locations.get() else {
            return (Vec::new(), 0);
        };
        let mut combined: AHashMap<u32, u32> = AHashMap::default();
        let mut total: u64 = 0;
        for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
            if mptr == method_ptr
                && site_bci == bci
                && let Some(ic) = self.calls.get(idx)
                && ic.state_value() == CallIc::MEGAMORPHIC
            {
                let mega_addr = ic.mega_ptr.load(Ordering::Acquire);
                if mega_addr != 0 {
                    // SAFETY: `mega_addr` points to an `Arc<CallIcMega>` retained in `owners`.
                    let counts = unsafe { CallIcMega::snapshot_hit_counts(mega_addr) };
                    for (tid, hits) in counts {
                        total = total.saturating_add(u64::from(hits));
                        let entry = combined.entry(tid).or_insert(0);
                        *entry = entry.saturating_add(hits);
                    }
                }
            }
        }
        if combined.is_empty() {
            return (Vec::new(), 0);
        }
        let mut entries: Vec<(u32, u32)> = combined.into_iter().collect();
        entries.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        entries.truncate(max_k);
        (entries, total)
    }

    /// Returns `true` if any megamorphic call site in this table has accumulated enough dynamic
    /// receiver frequency samples to justify Top-K partial megamorphic specialization.
    #[must_use]
    pub fn has_hot_megamorphic_profile(&self) -> bool {
        self.has_hot_megamorphic_profile_above(CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD)
    }

    /// Returns `true` if any megamorphic call site in this table has at least `threshold` hits on
    /// its hottest receiver.
    #[must_use]
    pub fn has_hot_megamorphic_profile_above(&self, threshold: u32) -> bool {
        for ic in &self.calls {
            let (top, total) = ic.hot_megamorphic_targets(1);
            if total >= u64::from(threshold)
                && top.first().is_some_and(|&(_, hits)| hits >= threshold)
            {
                return true;
            }
        }
        false
    }

    /// Returns the pinned address of [`Self::mega_profile_ready`] for JIT profile triggers.
    #[must_use]
    pub fn mega_profile_ready_ptr(&self) -> *const AtomicU32 {
        &raw const self.mega_profile_ready
    }

    /// Guarded-inline runtime miss threshold before a Tier-2 function re-specializes to include
    /// newly observed receiver subclasses (prevents cold misses from triggering recompiles).
    pub const GUARDED_MISS_REOPT_THRESHOLD: u32 = 65_536;
    /// Tier-1 runtime invocation threshold before promoting a loop-free method to Tier-2 on
    /// single-threaded `wasm32` (promotes hot leaf methods during warmup before steady state while
    /// keeping 1-shot cold methods in compact Tier-1).
    pub const T1_PROMOTE_THRESHOLD: u32 = 2_048;
    /// Higher Tier-1 promotion threshold on `wasm32` for larger loop-free methods (`> 80`
    /// instructions) so hot switch-heavy methods promote while cold factory/decoder methods stay
    /// in compact Tier-1.
    pub const T1_PROMOTE_LARGE_THRESHOLD: u32 = 8_192;
    /// Tier-1 runtime invocation threshold before promoting a looping method to Tier-2 on
    /// single-threaded `wasm32`.
    pub const T1_PROMOTE_LOOP_THRESHOLD: u32 = 128;

    /// Atomically consumes and returns whether a megamorphic call site signaled profile readiness.
    #[inline]
    #[must_use]
    pub fn take_mega_profile_ready(&self) -> bool {
        self.mega_profile_ready.load(Ordering::Relaxed) != 0
            && self.mega_profile_ready.swap(0, Ordering::AcqRel) != 0
    }

    /// Returns the pinned address of [`Self::pic_miss_reopt_ready`] for JIT guard-miss triggers.
    #[must_use]
    pub fn pic_miss_reopt_ready_ptr(&self) -> *const AtomicU32 {
        &raw const self.pic_miss_reopt_ready
    }

    /// Returns the pinned address of [`Self::guarded_miss_hits`] for JIT guard-miss counting.
    #[must_use]
    pub fn guarded_miss_hits_ptr(&self) -> *const AtomicU32 {
        &raw const self.guarded_miss_hits
    }

    /// Returns the current runtime count of guarded-inline misses recorded on this table.
    #[inline]
    #[must_use]
    pub fn guarded_miss_hits_count(&self) -> u32 {
        self.guarded_miss_hits.load(Ordering::Relaxed)
    }

    /// Returns the pinned address of [`Self::t1_invocations`] for `wasm32` Tier-1 hotness counting.
    #[must_use]
    pub fn t1_invocations_ptr(&self) -> *const AtomicU32 {
        &raw const self.t1_invocations
    }

    /// Returns the pinned address of [`Self::t1_promote_ready`] for `wasm32` Tier-1->Tier-2 promotion.
    #[must_use]
    pub fn t1_promote_ready_ptr(&self) -> *const AtomicU32 {
        &raw const self.t1_promote_ready
    }

    /// Returns `true` if this table has any call/indy IC sites that benefit from Tier-2 deeper
    /// inlining or profile-guided specialization (matching the `wasm32` Tier-1 prologue counter
    /// guard; 0-call methods already fold field/static layouts at Tier-1 compile time).
    #[inline]
    #[must_use]
    pub fn has_t1_promotion_sites(&self) -> bool {
        !self.calls.is_empty() || !self.indys.is_empty()
    }

    /// Atomically consumes and returns whether a `wasm32` Tier-1 function crossed
    /// [`Self::T1_PROMOTE_THRESHOLD`].
    #[inline]
    #[must_use]
    pub fn take_t1_promote_ready(&self) -> bool {
        self.t1_promote_ready.load(Ordering::Relaxed) != 0
            && self.t1_promote_ready.swap(0, Ordering::AcqRel) != 0
    }

    /// Signals that a fallback `POLYMORPHIC_FAST` call site on a Tier-2 function observed a new
    /// receiver class and should be re-specialized at the next safepoint.
    #[inline]
    pub fn mark_pic_miss_reopt_ready(&self) {
        self.pic_miss_reopt_ready.store(1, Ordering::Release);
    }

    /// Atomically consumes and returns whether a Tier-2 guard-miss PIC site signaled readiness.
    #[inline]
    #[must_use]
    pub fn take_pic_miss_reopt_ready(&self) -> bool {
        self.pic_miss_reopt_ready.load(Ordering::Relaxed) != 0
            && self.pic_miss_reopt_ready.swap(0, Ordering::AcqRel) != 0
    }

    /// Fast relaxed check for whether any tier-up or re-specialization signal is pending on this
    /// table, allowing `poll_reopt_candidates` to skip cold entries in three word loads.
    #[inline]
    #[must_use]
    pub fn has_any_reopt_ready(&self) -> bool {
        (self.mega_profile_ready.load(Ordering::Relaxed)
            | self.t1_promote_ready.load(Ordering::Relaxed)
            | self.pic_miss_reopt_ready.load(Ordering::Relaxed))
            != 0
    }

    /// Returns `true` if any `CallIc` in this table is currently in `MEGAMORPHIC` state.
    #[must_use]
    pub fn has_megamorphic_sites(&self) -> bool {
        self.calls
            .iter()
            .any(|ic| ic.state_value() == CallIc::MEGAMORPHIC)
    }

    /// Returns `true` if any guarded-inline fallback `CallIc` in this table has been populated
    /// with a runtime target (indicating an unguarded receiver class missed the speculative guard).
    #[must_use]
    pub fn has_populated_guarded_miss(&self) -> bool {
        self.calls.iter().any(|ic| {
            ic.is_guarded_miss()
                && matches!(
                    ic.state_value(),
                    CallIc::DIRECT_FAST | CallIc::POLYMORPHIC_FAST | CallIc::MEGAMORPHIC
                )
        })
    }

    /// Atomically claims the one-shot safepoint-sampled Tier-2 promotion check for this table.
    #[inline]
    #[must_use]
    pub fn try_claim_safepoint_tier2_check(&self) -> bool {
        self.safepoint_tier2_checked.swap(1, Ordering::AcqRel) == 0
    }

    /// Returns `true` if this Tier-1 function has populated polymorphic call sites, unfolded
    /// runtime `FieldIc`/`StaticIc` slots, or `CONSTRUCT_FAST` indy sites that will benefit from
    /// Tier-2 profile-guided specialization, constant folding, and deeper inlining.
    #[must_use]
    pub fn has_populated_pic_sites(&self) -> bool {
        self.calls
            .iter()
            .any(|ic| ic.state_value() == CallIc::POLYMORPHIC_FAST && ic.pic_len() <= 4)
            || self
                .fields
                .iter()
                .any(|ic| ic.state.load(Ordering::Acquire) != FieldIc::UNRESOLVED)
            || self
                .statics
                .iter()
                .any(|ic| ic.state.load(Ordering::Acquire) != StaticIc::UNRESOLVED)
            || self
                .indys
                .iter()
                .any(|ic| ic.state_value() == IndyIc::CONSTRUCT_FAST)
    }

    /// Publishes finalized [`DeoptSite`] descriptors for this function once at compile end.
    pub fn set_deopt_sites(&self, sites: Vec<DeoptSite>) {
        let _ = self.deopt_sites.set(sites.into_boxed_slice());
    }

    /// Looks up a [`DeoptSite`] by index during [`symbols::DEOPT_TRAP`].
    #[must_use]
    pub fn deopt_site(&self, site_id: usize) -> Option<&DeoptSite> {
        let sites = self.deopt_sites.get()?;
        sites.get(site_id)
    }

    /// Increments and returns the deoptimization count for this compiled function.
    pub fn record_deopt(&self) -> u32 {
        self.deopt_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Looks up a previously cached fast-JIT entry point for a `CallIc::MEGAMORPHIC` site.
    #[inline]
    #[must_use]
    pub fn lookup_megamorphic(&self, ic_addr: usize, recv_tid: u32) -> Option<usize> {
        let guard = self
            .megamorphic
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&(ic_addr, recv_tid)).copied()
    }

    /// Inserts a compiled target into both the megamorphic dispatch map and `ic`'s inline
    /// open-addressed [`CallIcMega`] table under `call_epoch` fencing.
    pub fn insert_megamorphic(
        &self,
        expected_epoch: u64,
        ic: &CallIc,
        recv_tid: u32,
        fn_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
    ) -> bool {
        if recv_tid == 0 || fn_ptr == 0 {
            return false;
        }
        let Some(_lock_guard) = self.begin_populate_call(ic, expected_epoch) else {
            return false;
        };
        let ic_addr = std::ptr::from_ref(ic) as usize;
        let items: Vec<(u32, usize)> = {
            let mut guard = self
                .megamorphic
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.call_epoch.load(Ordering::SeqCst) != expected_epoch {
                return false;
            }
            self.retain_owner(owner);
            guard.insert((ic_addr, recv_tid), fn_ptr);
            guard
                .iter()
                .filter_map(|(&(addr, tid), &f)| (addr == ic_addr).then_some((tid, f)))
                .collect()
        };
        let prev_mega_addr = ic.mega_ptr.load(Ordering::Acquire);
        // SAFETY: `prev_mega_addr` is either 0 or an `Arc<CallIcMega>` retained in `self.owners`.
        let prev_hits = unsafe { CallIcMega::snapshot_hit_counts(prev_mega_addr) };
        let mega = CallIcMega::build_with_hits(&items, &prev_hits);
        let mega_addr = mega.table_addr();
        self.retain_owner(mega);
        ic.mega_ptr.store(mega_addr, Ordering::Release);
        true
    }

    /// Retains a strong reference (`Arc<Class>`, `Arc<StaticFieldStorage>`, `Arc<FastFunction>`,
    /// etc.) so raw pointers cached inside this table stay valid for the table's lifetime.
    pub fn retain_owner(&self, owner: Arc<dyn Any + Send + Sync>) {
        let mut guard = self
            .owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(owner);
    }

    /// Returns the current call-site invalidation epoch for this IC table.
    ///
    /// Callers must capture this epoch *before* resolving a target method so
    /// [`Self::try_populate_call`] / [`Self::begin_populate_call`] can reject stale resolutions if
    /// [`Self::reset_calls`] runs concurrently (e.g. during class redefinition).
    #[inline]
    #[must_use]
    pub fn call_epoch(&self) -> u64 {
        self.call_epoch.load(Ordering::Acquire)
    }

    /// Claims exclusive writer access (`ic.lock`) to `ic` if no call-site invalidation occurred
    /// since `expected_epoch` was captured.
    #[must_use]
    pub fn begin_populate_call<'a>(
        &'a self,
        ic: &'a CallIc,
        expected_epoch: u64,
    ) -> Option<CallIcPopulateGuard<'a>> {
        if self.call_epoch.load(Ordering::SeqCst) != expected_epoch {
            return None;
        }
        ic.lock
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Acquire)
            .ok()?;
        let guard = CallIcPopulateGuard {
            table: self,
            ic,
            expected_epoch,
        };
        if self.call_epoch.load(Ordering::SeqCst) != expected_epoch {
            return None;
        }
        Some(guard)
    }

    /// Atomically populates `ic` with `target` if no [`Self::reset_calls`] invalidation occurred
    /// since `expected_epoch` was captured.
    pub fn try_populate_call(
        &self,
        ic: &CallIc,
        expected_epoch: u64,
        target: CallIcTarget,
    ) -> bool {
        let Some(guard) = self.begin_populate_call(ic, expected_epoch) else {
            return false;
        };
        guard.commit(target)
    }

    /// Removes any `DIRECT_FAST`, `POLYMORPHIC_FAST`, or `MEGAMORPHIC` entry pointing at
    /// `old_fn_ptr` without disturbing unrelated receiver classes cached at polymorphic or
    /// megamorphic sites (and without disturbing `CallIc::INLINED` slots).
    pub fn invalidate_target_addr(&self, old_fn_ptr: usize) {
        self.replace_or_invalidate_target_addr(old_fn_ptr, None);
    }

    /// Patches any `DIRECT_FAST`, `POLYMORPHIC_FAST`, or `MEGAMORPHIC` entry pointing at
    /// `old_fn_ptr` in place to dispatch directly to `new_fn_ptr` (retaining `new_owner`),
    /// avoiding IC resets and megamorphic table wipes during Tier-2 promotions.
    pub fn replace_target_addr(
        &self,
        old_fn_ptr: usize,
        new_fn_ptr: usize,
        new_owner: &Arc<dyn Any + Send + Sync>,
    ) {
        if new_fn_ptr == 0 || new_fn_ptr == old_fn_ptr {
            return;
        }
        self.replace_or_invalidate_target_addr(old_fn_ptr, Some((new_fn_ptr, new_owner)));
    }

    fn update_megamorphic_locked(
        &self,
        ic: &CallIc,
        old_fn_ptr: usize,
        replacement: Option<(usize, &Arc<dyn Any + Send + Sync>)>,
    ) {
        let ic_addr = std::ptr::from_ref(ic) as usize;
        let items: Option<Vec<(u32, usize)>> = {
            let mut guard = self
                .megamorphic
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut changed = false;
            if let Some((new_fn_ptr, _)) = replacement {
                for (&(addr, _), fn_ptr) in guard.iter_mut() {
                    if addr == ic_addr && *fn_ptr == old_fn_ptr {
                        *fn_ptr = new_fn_ptr;
                        changed = true;
                    }
                }
            } else {
                guard.retain(|&(addr, _), &mut fn_ptr| {
                    if addr == ic_addr && fn_ptr == old_fn_ptr {
                        changed = true;
                        false
                    } else {
                        true
                    }
                });
            }
            changed.then(|| {
                guard
                    .iter()
                    .filter_map(|(&(addr, tid), &f)| (addr == ic_addr).then_some((tid, f)))
                    .collect()
            })
        };
        let Some(items) = items else {
            return;
        };
        if items.is_empty() {
            ic.reset_locked();
            return;
        }
        if let Some((_, new_owner)) = replacement {
            self.retain_owner(Arc::clone(new_owner));
        }
        let prev_mega_addr = ic.mega_ptr.load(Ordering::Acquire);
        // SAFETY: `prev_mega_addr` is either 0 or an `Arc<CallIcMega>` retained in `self.owners`.
        let prev_hits = unsafe { CallIcMega::snapshot_hit_counts(prev_mega_addr) };
        let mega = CallIcMega::build_with_hits(&items, &prev_hits);
        let mega_addr = mega.table_addr();
        self.retain_owner(mega);
        ic.mega_ptr.store(mega_addr, Ordering::Release);
    }

    fn update_polymorphic_locked(
        &self,
        ic: &CallIc,
        old_fn_ptr: usize,
        replacement: Option<(usize, &Arc<dyn Any + Send + Sync>)>,
    ) {
        let cur_pic_addr = ic.pic_ptr.load(Ordering::Acquire);
        if cur_pic_addr == 0 {
            return;
        }
        let cur_count = (ic.pic_count.load(Ordering::Acquire) as usize).min(PIC_ENTRIES);
        // SAFETY: `cur_pic_addr` is an immutable `Arc<CallIcPic>` retained in `owners`.
        let cur_pic = unsafe { &*(cur_pic_addr as *const CallIcPic) };
        let mut next_pic = CallIcPic::default();
        let mut next_count = 0usize;
        let mut changed = false;
        for (&tid, &f) in cur_pic.tids.iter().zip(cur_pic.fns.iter()).take(cur_count) {
            if f == old_fn_ptr {
                changed = true;
                if let Some((new_fn_ptr, _)) = replacement
                    && let (Some(t_slot), Some(f_slot)) = (
                        next_pic.tids.get_mut(next_count),
                        next_pic.fns.get_mut(next_count),
                    )
                {
                    *t_slot = tid;
                    *f_slot = new_fn_ptr;
                    next_count += 1;
                }
            } else if let (Some(t_slot), Some(f_slot)) = (
                next_pic.tids.get_mut(next_count),
                next_pic.fns.get_mut(next_count),
            ) {
                *t_slot = tid;
                *f_slot = f;
                next_count += 1;
            }
        }
        if !changed {
            return;
        }
        if next_count == 0 {
            ic.reset_locked();
            return;
        }
        if let Some((_, new_owner)) = replacement {
            self.retain_owner(Arc::clone(new_owner));
        }
        let arc_pic = Arc::new(next_pic);
        let next_pic_addr = Arc::as_ptr(&arc_pic) as usize;
        self.retain_owner(arc_pic);
        ic.pic_ptr.store(next_pic_addr, Ordering::Release);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "next_count <= PIC_ENTRIES (4) always fits in u32"
        )]
        ic.pic_count.store(next_count as u32, Ordering::Release);
    }

    fn replace_or_invalidate_target_addr(
        &self,
        old_fn_ptr: usize,
        replacement: Option<(usize, &Arc<dyn Any + Send + Sync>)>,
    ) {
        if old_fn_ptr == 0 {
            return;
        }
        let has_mega_match = {
            let guard = self
                .megamorphic
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            !guard.is_empty() && guard.values().any(|&f| f == old_fn_ptr)
        };
        for ic in &self.calls {
            let state = ic.state.load(Ordering::Acquire);
            match state {
                CallIc::DIRECT_FAST => {
                    if ic.fn_ptr.load(Ordering::Acquire) != old_fn_ptr {
                        continue;
                    }
                    let _lock = CallIcLockGuard::acquire(ic);
                    if ic.state.load(Ordering::Acquire) == CallIc::DIRECT_FAST
                        && ic.fn_ptr.load(Ordering::Acquire) == old_fn_ptr
                    {
                        if let Some((new_fn_ptr, new_owner)) = replacement {
                            self.retain_owner(Arc::clone(new_owner));
                            ic.fn_ptr.store(new_fn_ptr, Ordering::Release);
                        } else {
                            ic.reset_locked();
                        }
                    }
                }
                CallIc::POLYMORPHIC_FAST => {
                    let pic_addr = ic.pic_ptr.load(Ordering::Acquire);
                    if pic_addr == 0 {
                        continue;
                    }
                    let count = (ic.pic_count.load(Ordering::Acquire) as usize).min(PIC_ENTRIES);
                    // SAFETY: `pic_addr` is an immutable `Arc<CallIcPic>` retained in `owners`.
                    let pic = unsafe { &*(pic_addr as *const CallIcPic) };
                    if !pic.fns.iter().take(count).any(|&f| f == old_fn_ptr) {
                        continue;
                    }
                    let _lock = CallIcLockGuard::acquire(ic);
                    match ic.state.load(Ordering::Acquire) {
                        CallIc::POLYMORPHIC_FAST => {
                            self.update_polymorphic_locked(ic, old_fn_ptr, replacement);
                        }
                        CallIc::MEGAMORPHIC => {
                            self.update_megamorphic_locked(ic, old_fn_ptr, replacement);
                        }
                        _ => {}
                    }
                }
                CallIc::MEGAMORPHIC => {
                    if !has_mega_match {
                        continue;
                    }
                    let _lock = CallIcLockGuard::acquire(ic);
                    if ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC {
                        self.update_megamorphic_locked(ic, old_fn_ptr, replacement);
                    }
                }
                _ => {}
            }
        }
    }

    /// Returns the pinned address of the per-function CHA validity flag (`1` = valid, `0` = invalidated).
    #[must_use]
    pub fn cha_valid_ptr(&self) -> *const AtomicU32 {
        &raw const self.cha_valid
    }

    /// Resets all direct/polymorphic call and `invokedynamic` inline-cache slots back to
    /// `UNRESOLVED` (used after class redefinition or native-method prefix updates).
    ///
    /// Increments [`Self::call_epoch`] before resetting slots so any in-flight resolver refuses
    /// to publish a stale pre-redefinition target.
    pub fn reset_calls(&self) {
        self.cha_valid.store(0, Ordering::SeqCst);
        self.mega_profile_ready.store(0, Ordering::Release);
        self.pic_miss_reopt_ready.store(0, Ordering::Release);
        self.guarded_miss_hits.store(0, Ordering::Release);
        self.t1_invocations.store(0, Ordering::Release);
        self.t1_promote_ready.store(0, Ordering::Release);
        self.call_epoch.fetch_add(1, Ordering::SeqCst);
        self.megamorphic
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        for ic in &self.calls {
            ic.reset();
        }
        for ic in &self.indys {
            ic.reset();
        }
    }

    /// Returns `true` if any populated `CallIc`, `AllocIc`, or `TypeCheckIc` slot in this table
    /// caches a `type_id` matched by `contains_type_id`.
    #[must_use]
    pub fn references_type_ids(&self, contains_type_id: impl Fn(u32) -> bool) -> bool {
        for ic in &self.calls {
            let pic_addr = ic.pic_ptr.load(Ordering::Acquire);
            if pic_addr != 0 {
                let count = ic.pic_len().min(PIC_ENTRIES);
                // SAFETY: `pic_addr` points to an immutable `CallIcPic` retained in `self.owners`
                // for the lifetime of `self`.
                let pic = unsafe { &*(pic_addr as *const CallIcPic) };
                for &tid in pic.tids.iter().take(count) {
                    if tid != 0 && contains_type_id(tid) {
                        return true;
                    }
                }
            }
        }
        {
            let mega = self
                .megamorphic
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for &(_, tid) in mega.keys() {
                if tid != 0 && contains_type_id(tid) {
                    return true;
                }
            }
        }
        for ic in &self.allocs {
            if ic.state.load(Ordering::Acquire) != AllocIc::UNRESOLVED {
                let tid = ic.type_id.load(Ordering::Acquire);
                if tid != 0 && contains_type_id(tid) {
                    return true;
                }
            }
        }
        for ic in &self.type_checks {
            let state = ic.state.load(Ordering::Acquire);
            if state != TypeCheckIc::UNRESOLVED && state != TypeCheckIc::ANY_OBJECT {
                let tid = ic.target_type_id.load(Ordering::Acquire);
                if tid != 0 && contains_type_id(tid) {
                    return true;
                }
            }
        }
        false
    }

    /// Resets all call/indy sites and any allocation or type-check sites matching an unloaded
    /// `type_id` so recycled `TypeTable` IDs can never alias a previously unloaded class.
    pub fn reset_for_unloaded_types(&self, contains_type_id: impl Fn(u32) -> bool) {
        self.reset_calls();
        for ic in &self.allocs {
            let tid = ic.type_id.load(Ordering::Acquire);
            if tid != 0 && contains_type_id(tid) {
                ic.state.store(AllocIc::UNRESOLVED, Ordering::Release);
                ic.type_id.store(0, Ordering::Release);
            }
        }
        for ic in &self.type_checks {
            let tid = ic.target_type_id.load(Ordering::Acquire);
            if tid != 0 && contains_type_id(tid) {
                ic.state.store(TypeCheckIc::UNRESOLVED, Ordering::Release);
                ic.target_type_id.store(0, Ordering::Release);
            }
        }
    }
}

/// Cold `extern "C"` runtime helper symbol names imported by `FastCompiler`.
pub mod symbols {
    pub const SAFEPOINT_POLL: &str = "jit_fast_safepoint_poll";
    pub const SATB_BARRIER: &str = "jit_fast_satb_barrier";
    pub const CARD_MARK_SLOW: &str = "jit_fast_card_mark_slow";
    pub const ALLOC_OBJECT_SLOW: &str = "jit_fast_alloc_object_slow";
    pub const NEWARRAY_SLOW: &str = "jit_fast_newarray_slow";
    pub const ANEWARRAY_SLOW: &str = "jit_fast_anewarray_slow";
    pub const MULTIANEWARRAY_SLOW: &str = "jit_fast_multianewarray_slow";
    pub const GETFIELD_SLOW: &str = "jit_fast_getfield_slow";
    pub const PUTFIELD_SLOW: &str = "jit_fast_putfield_slow";
    pub const GETSTATIC_SLOW: &str = "jit_fast_getstatic_slow";
    pub const PUTSTATIC_SLOW: &str = "jit_fast_putstatic_slow";
    pub const AASTORE_SLOW: &str = "jit_fast_aastore_slow";
    pub const CHECKCAST_SLOW: &str = "jit_fast_checkcast_slow";
    pub const INSTANCEOF_SLOW: &str = "jit_fast_instanceof_slow";
    pub const LDC_SLOW: &str = "jit_fast_ldc_slow";
    pub const INVOKE_SLOW: &str = "jit_fast_invoke_slow";
    pub const INVOKEDYNAMIC_SLOW: &str = "jit_fast_invokedynamic_slow";
    pub const MONITORENTER: &str = "jit_fast_monitorenter";
    pub const MONITORENTER_STATIC: &str = "jit_fast_monitorenter_static";
    pub const MONITOREXIT: &str = "jit_fast_monitorexit";
    pub const THROW_NPE: &str = "jit_fast_throw_npe";
    pub const THROW_AIOOBE: &str = "jit_fast_throw_aioobe";
    pub const THROW_ARITH: &str = "jit_fast_throw_arith";
    pub const THROW_STACK_OVERFLOW: &str = "jit_fast_throw_stack_overflow";
    pub const ATHROW: &str = "jit_fast_athrow";
    pub const EXCEPTION_MATCHES: &str = "jit_fast_exception_matches";
    pub const TAKE_EXCEPTION: &str = "jit_fast_take_exception";
    pub const CALL_SYNC_INTRINSIC: &str = "jit_fast_call_sync_intrinsic";
    pub const DEOPT_TRAP: &str = "jit_fast_deopt_trap";
    pub const FREM: &str = "__ristretto_frem";
    pub const DREM: &str = "__ristretto_drem";
    pub const SIN: &str = "__ristretto_sin";
    pub const COS: &str = "__ristretto_cos";
}

/// Host-side dynamic WebAssembly module compiler backing `ristretto:jit/compiler` on `wasm32`.
///
/// The host compiles and instantiates each emitted `.wasm` module against the shared linear memory,
/// `__indirect_function_table`, and exception tag, installs its exported entry function into a
/// free table slot, and returns that `u32` slot index (= a valid `wasm32` function pointer).
pub trait WasmJitHost: Send + Sync + Debug {
    /// Compiles and instantiates `wasm_bytes`, installing its exported entry function into the
    /// shared `__indirect_function_table` and returning its table slot index (`> 0`).
    ///
    /// # Errors
    /// Returns an error message if compilation or instantiation fails.
    fn compile_module(&self, wasm_bytes: &[u8]) -> Result<u32, String>;

    /// Releases a previously allocated `__indirect_function_table` slot so the host can null and
    /// recycle it once the owning [`FastFunction`] drops.
    fn release_slot(&self, slot: u32);
}

/// RAII guard owning a dynamically installed `__indirect_function_table` slot on `wasm32`.
pub(crate) struct WasmFunctionSlot {
    slot: u32,
    host: Arc<dyn WasmJitHost>,
}

impl Drop for WasmFunctionSlot {
    fn drop(&mut self) {
        self.host.release_slot(self.slot);
    }
}

/// Backing executable code lifetime owner for a [`FastFunction`].
#[derive(Clone)]
pub(crate) enum CodeOwner {
    #[cfg(not(target_family = "wasm"))]
    NativeArena(Arc<SharedJitArena>),
    WasmSlot(Arc<WasmFunctionSlot>),
}

/// Owning handle to a compiled flat-heap fast native or Wasm function.
#[derive(Clone)]
pub struct FastFunction {
    entry_point: usize,
    code_bytes: usize,
    tier: u8,
    arg_kinds: Arc<[FastValueKind]>,
    return_kind: FastValueKind,
    ic_table: Arc<FastIcTable>,
    _code_owner: CodeOwner,
}

impl Debug for FastFunction {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastFunction")
            .field("entry_point", &(self.entry_point as *const ()))
            .field("arg_kinds", &self.arg_kinds)
            .field("return_kind", &self.return_kind)
            .finish_non_exhaustive()
    }
}

impl FastFunction {
    /// Creates a finalized native [`FastFunction`] sharing ownership of its [`SharedJitArena`] and
    /// pinned [`FastIcTable`].
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub(crate) fn new(
        entry_point: *const u8,
        code_bytes: usize,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        ic_table: Arc<FastIcTable>,
        arena: Arc<SharedJitArena>,
    ) -> Self {
        Self {
            entry_point: entry_point as usize,
            code_bytes,
            tier: 1,
            arg_kinds: Arc::from(arg_kinds),
            return_kind,
            ic_table,
            _code_owner: CodeOwner::NativeArena(arena),
        }
    }

    /// Creates a finalized WebAssembly [`FastFunction`] backed by a host-managed
    /// `__indirect_function_table` slot.
    #[must_use]
    pub(crate) fn new_wasm(
        table_slot: u32,
        code_bytes: usize,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        ic_table: Arc<FastIcTable>,
        host: Arc<dyn WasmJitHost>,
    ) -> Self {
        Self {
            entry_point: table_slot as usize,
            code_bytes,
            tier: 1,
            arg_kinds: Arc::from(arg_kinds),
            return_kind,
            ic_table,
            _code_owner: CodeOwner::WasmSlot(Arc::new(WasmFunctionSlot {
                slot: table_slot,
                host,
            })),
        }
    }

    /// Compilation tier of this function (`1` = Tier-1, `2` = Tier-2 profile-guided speculative).
    #[inline]
    #[must_use]
    pub const fn tier(&self) -> u8 {
        self.tier
    }

    /// Marks this function's compilation tier (`1` or `2`).
    #[inline]
    #[must_use]
    pub const fn with_tier(mut self, tier: u8) -> Self {
        self.tier = tier;
        self
    }

    /// Size in bytes of the emitted native machine code for this function.
    #[inline]
    #[must_use]
    pub const fn code_bytes(&self) -> usize {
        self.code_bytes
    }

    /// Raw native function pointer for direct JIT-to-JIT `call_indirect`.
    #[inline]
    #[must_use]
    pub fn entry_point_addr(&self) -> usize {
        self.entry_point
    }

    /// Parameter kinds in Java logical order (including receiver for instance methods).
    #[inline]
    #[must_use]
    pub fn arg_kinds(&self) -> &[FastValueKind] {
        &self.arg_kinds
    }

    /// Return value kind.
    #[inline]
    #[must_use]
    pub const fn return_kind(&self) -> FastValueKind {
        self.return_kind
    }

    /// Pinned inline-cache table backing this function's call/field/alloc/cast sites.
    #[inline]
    #[must_use]
    pub fn ic_table(&self) -> &Arc<FastIcTable> {
        &self.ic_table
    }

    /// Invokes a compiled fast-JIT entry point synchronously with raw 64-bit JVM argument cells.
    ///
    /// # Safety
    /// `addr` must be a live compiled [`FastFunction`] entry point whose signature matches
    /// `args.len()` and argument kinds, `ctx` must be a properly initialized, attached
    /// [`FastJitContext`], and object entries in `args` must be valid live flat `HeapRef`s.
    #[inline]
    pub unsafe fn call_raw_addr(addr: usize, ctx: *mut FastJitContext, args: &[u64]) -> u64 {
        match args {
            [] => {
                // SAFETY: compiled with 0-arg register signature `(ctx) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx) }
            }
            [a0] => {
                // SAFETY: compiled with 1-arg register signature `(ctx, a0) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0) }
            }
            [a0, a1] => {
                // SAFETY: compiled with 2-arg register signature `(ctx, a0, a1) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1) }
            }
            [a0, a1, a2] => {
                // SAFETY: compiled with 3-arg register signature `(ctx, a0, a1, a2) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64, u64, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1, *a2) }
            }
            [a0, a1, a2, a3] => {
                // SAFETY: compiled with 4-arg register signature `(ctx, a0, a1, a2, a3) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64, u64, u64, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1, *a2, *a3) }
            }
            _ => {
                // SAFETY: compiled with wide pointer signature `(ctx, args_ptr) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, *const u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`,
                // and `args` has at least 5 elements matching the wide ABI pointer contract.
                unsafe { f(ctx, args.as_ptr()) }
            }
        }
    }

    /// Invokes this compiled function synchronously with raw 64-bit JVM argument cells.
    ///
    /// # Safety
    /// `ctx` must be a properly initialized, attached [`FastJitContext`] and `args` must match
    /// `self.arg_kinds()` with valid live flat `HeapRef`s for object arguments.
    #[inline]
    pub unsafe fn call_raw(&self, ctx: *mut FastJitContext, args: &[u64]) -> u64 {
        debug_assert_eq!(args.len(), self.arg_kinds.len());
        // SAFETY: `self.entry_point` is alive for `&self` and matches `self.arg_kinds()`.
        unsafe { Self::call_raw_addr(self.entry_point, ctx, args) }
    }

    /// Invokes an OSR-compiled entry point (`FastCompiler::compile_osr`) synchronously with a
    /// pointer to the raw 64-bit JVM local-variable slot buffer.
    ///
    /// # Safety
    /// `self` must have been compiled via [`FastCompiler::compile_osr`](crate::fast::FastCompiler::compile_osr),
    /// `ctx` must be a properly initialized, attached [`FastJitContext`], and `locals_ptr` must
    /// point to a valid buffer matching the `local_kinds` slice passed to `compile_osr`.
    #[inline]
    pub unsafe fn call_osr(&self, ctx: *mut FastJitContext, locals_ptr: *const u64) -> u64 {
        // SAFETY: compiled with OSR signature `(ctx, locals_ptr) -> u64`.
        let f: unsafe extern "C" fn(*mut FastJitContext, *const u64) -> u64 =
            unsafe { std::mem::transmute(self.entry_point) };
        // SAFETY: caller upholds `call_osr`'s safety contract for `ctx` and `locals_ptr`.
        unsafe { f(ctx, locals_ptr) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fast_ic_table_references_and_resets_unloaded_types() {
        let table = FastIcTable::new(1, 0, 0, 1, 1, 0, Vec::new());
        assert!(!table.references_type_ids(|_| true));

        if let Some(call_ic) = table.calls.first() {
            let epoch = table.call_epoch();
            assert!(table.try_populate_call(
                call_ic,
                epoch,
                CallIcTarget::PolymorphicFast {
                    expected_type_id: 42,
                    fn_ptr: 0x1000,
                    owner: Arc::new(()),
                },
            ));
        }
        assert!(table.references_type_ids(|tid| tid == 42));
        assert!(!table.references_type_ids(|tid| tid == 99));

        if let Some(alloc_ic) = table.allocs.first() {
            alloc_ic.state.store(AllocIc::READY, Ordering::Release);
            alloc_ic.type_id.store(43, Ordering::Release);
        }
        assert!(table.references_type_ids(|tid| tid == 43));

        if let Some(tc_ic) = table.type_checks.first() {
            tc_ic
                .state
                .store(TypeCheckIc::EXACT_MATCH_ONLY, Ordering::Release);
            tc_ic.target_type_id.store(44, Ordering::Release);
        }
        assert!(table.references_type_ids(|tid| tid == 44));

        table.reset_for_unloaded_types(|tid| tid == 43 || tid == 44);
        assert!(!table.references_type_ids(|tid| tid == 42 || tid == 43 || tid == 44));
        if let Some(alloc_ic) = table.allocs.first() {
            assert_eq!(alloc_ic.state.load(Ordering::Acquire), AllocIc::UNRESOLVED);
            assert_eq!(alloc_ic.type_id.load(Ordering::Acquire), 0);
        }
        if let Some(tc_ic) = table.type_checks.first() {
            assert_eq!(tc_ic.state.load(Ordering::Acquire), TypeCheckIc::UNRESOLVED);
            assert_eq!(tc_ic.target_type_id.load(Ordering::Acquire), 0);
        }
    }
}
