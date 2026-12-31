//! `#[repr(C)]` ABI contract shared between Cranelift-generated fast flat-heap code
//! and the Ristretto VM runtime (`ristretto_vm`).

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "small #[repr(C)] struct field offsets always fit in i32/u32"
)]

mod ic_table;
mod inline_cache;
#[cfg(test)]
mod tests;

pub use ic_table::FastIcTable;
pub use inline_cache::{
    AastoreIc, AllocIc, CallIc, CallIcMega, CallIcMegaEntry, CallIcPic, CallIcPopulateGuard,
    CallIcTarget, DeoptFrameDesc, DeoptReason, DeoptSite, DeoptTrapSite, FAST_INVOKE_INTERFACE,
    FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC, FAST_INVOKE_VIRTUAL, FieldIc, IndyIc,
    InlineFrameEntry, InvokeSlowSite, LdcIc, MH_DISPATCH_ENTRIES, MhDispatchEntry, MhDispatchTable,
    PIC_ENTRIES, StaticIc, TYPE_CHECK_CACHE_LEN, TYPE_CHECK_NEG_CACHE_LEN, TypeCheckIc,
};

#[cfg(not(target_family = "wasm"))]
use crate::fast::arena::SharedJitArena;
use std::fmt::{Debug, Formatter};
use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

/// Maximum native call depth for fast JIT-to-JIT calls before throwing `StackOverflowError`.
///
/// Sized above 1,000 frames so deep recursive compiler passes (such as Scala 3's
/// `Scopes$MutableScope.enterAllInHash`, which recurses up to 1,000 entries before switching to
/// a heap list) complete natively while still throwing `StackOverflowError` well before
/// exhausting native or browser WebAssembly call stacks.
pub const MAX_FAST_CALL_DEPTH: u32 = 1536;

/// Maximum logical parameter count (including receiver) passed directly in CPU registers.
pub const MAX_REG_ARGS: usize = 6;

/// Number of flat `type_id` slots cached in [`FastJitContext::class_mirrors`],
/// [`FastJitContext::instance_meta`], and [`FastJitContext::primary_displays`]
/// (must match `ristretto_gc::FAST_CLASS_MIRROR_SLOTS`).
#[cfg(miri)]
pub const FAST_CLASS_MIRROR_SLOTS: usize = 256;
/// Compact 4096-entry flat fast table on 32-bit MIPS (matches `ristretto_gc::FAST_CLASS_MIRROR_SLOTS`).
#[cfg(all(not(miri), target_arch = "mips"))]
pub const FAST_CLASS_MIRROR_SLOTS: usize = 4096;
/// Number of flat `type_id` slots cached in [`FastJitContext::class_mirrors`],
/// [`FastJitContext::instance_meta`], and [`FastJitContext::primary_displays`]
/// (must match `ristretto_gc::FAST_CLASS_MIRROR_SLOTS`).
#[cfg(all(not(miri), not(target_arch = "mips")))]
pub const FAST_CLASS_MIRROR_SLOTS: usize = 32768;

/// Number of primary superclass display entries per `type_id` (`[u32; 8]` = 32 bytes/row,
/// must match `ristretto_gc::FAST_PRIMARY_DISPLAY_DEPTH`).
pub const FAST_PRIMARY_DISPLAY_DEPTH: usize = 8;

/// Granularity bit-shift of `NativeMemory`'s lock-free managed-memory occupancy bitmap (`2 MiB`).
/// Verified at compile time against `ristretto_types::native_memory::MANAGED_OCCUPANCY_SHIFT`.
pub const MANAGED_OCCUPANCY_SHIFT: u32 = 21;
/// Byte size of one managed-memory occupancy bucket (`2 MiB`).
pub const MANAGED_OCCUPANCY_BUCKET_BYTES: usize = 1 << MANAGED_OCCUPANCY_SHIFT;
/// Number of 2 MiB buckets in `NativeMemory`'s pinned occupancy bitmap (`4096` bits = `512` B).
pub const MANAGED_OCCUPANCY_BITS: usize = 4096;

/// Number of lock-free managed-memory region slots in `FastNativeRegionTable`
/// (verified at compile time against `ristretto_types::native_memory::FAST_NATIVE_REGION_SLOTS`).
pub const FAST_NATIVE_REGION_SLOTS: usize = 128;
/// Writable flag bit (bit 63) in `FastNativeRegionSlot::len_and_flags`.
pub const FAST_NATIVE_REGION_WRITABLE_BIT: u64 = 1u64 << 63;
/// Byte-length mask in `FastNativeRegionSlot::len_and_flags`.
pub const FAST_NATIVE_REGION_LEN_MASK: u64 = !FAST_NATIVE_REGION_WRITABLE_BIT;
/// Byte offset of `FastNativeRegionTable::slots` from the table base pointer.
pub const FAST_NATIVE_REGION_SLOTS_OFFSET: i32 = 16;
/// Byte stride of a single `FastNativeRegionSlot` (`base: u64`, `len_and_flags: u64`).
pub const FAST_NATIVE_REGION_SLOT_SIZE: i32 = 16;

/// `ObjectHeader::mark_word` bit positions shared with `ristretto_gc::header` and verified at
/// compile time in `ristretto_vm`.
pub mod header_bits {
    /// Bit 2: object belongs to the old generation (`ristretto_gc::header::OLD_BIT`).
    pub const OLD_BIT: u64 = 1 << 2;
    /// Bit 3: object lives in Large Object Space (arena LOS or external LOS).
    pub const LOS_BIT: u64 = 1 << 3;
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
    /// Bit shift of the 36-bit `ObjectId` stored in `mark_word[16..52]`.
    pub const ID_HASH_SHIFT: u32 = 16;
    /// Bitmask selecting `mark_word[16..52]`.
    pub const ID_HASH_MASK: u64 = ((1u64 << 36) - 1) << ID_HASH_SHIFT;
    /// Bit shift of the 12-bit biased-lock owner thread ID stored in `mark_word[52..64]`.
    pub const BIAS_OWNER_SHIFT: u32 = 52;
    /// Bitmask selecting `mark_word[52..64]`.
    pub const BIAS_OWNER_MASK: u64 = ((1u64 << (64 - BIAS_OWNER_SHIFT)) - 1) << BIAS_OWNER_SHIFT;
    /// Bitmask selecting `BIAS_OWNER_MASK | LOCK_MASK` for biased-lock fast checks.
    pub const BIAS_CHECK_MASK: u64 = BIAS_OWNER_MASK | LOCK_MASK;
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

/// Primitive C-ABI argument/return classification for direct compiled JNI native stubs.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum JniPrimitiveKind {
    Boolean = 0,
    Byte = 1,
    Char = 2,
    Short = 3,
    Int = 4,
    Long = 5,
    Float = 6,
    Double = 7,
}

impl JniPrimitiveKind {
    /// Corresponding Fast-JIT ABI value kind.
    #[inline]
    #[must_use]
    pub const fn fast_value_kind(self) -> FastValueKind {
        match self {
            Self::Boolean | Self::Byte | Self::Char | Self::Short | Self::Int => FastValueKind::Int,
            Self::Long => FastValueKind::Long,
            Self::Float => FastValueKind::Float,
            Self::Double => FastValueKind::Double,
        }
    }
}

/// Reserved stack-slot byte size passed to `jit_fast_jni_enter` / `jit_fast_jni_exit` by direct
/// compiled JNI stubs (verified at compile time in `ristretto_vm`).
pub const JNI_DIRECT_STATE_SIZE: u32 = 160;

/// Byte offsets inside `ristretto_vm`'s `#[repr(C)] JniEnvBox` used by inline direct C-ABI JNI
/// stubs to perform lock-free zero-FFI enter/exit on the uncontended fast path.
#[derive(Clone, Copy, Debug)]
pub struct JniDirectEnvLayout {
    pub native_call_depth_offset: i32,
    pub active_native_class_offset: i32,
    pub active_native_method_offset: i32,
    pub has_pending_exception_offset: i32,
    pub has_local_refs_offset: i32,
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
    pub mark_bitmap_offset: u32,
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
    /// Pre-shifted native biased-lock match pattern `((bias_id << 52) | THIN_LOCK_BIT)` for this
    /// thread (`0` disables biasing, e.g. on single-threaded `wasm32` or raw unit tests).
    pub bias_mark_pattern: u64,
    /// Pinned pointer to `TypeTable`'s flat `FAST_CLASS_MIRROR_SLOTS`-entry
    /// `type_id -> *mut ObjectHeader` mirror cache for inline `Object.getClass()` dispatch
    /// (null in standalone JIT unit tests without a VM).
    pub class_mirrors: *const usize,
    /// Pinned pointer to `NativeMemory`'s 64-word (`4096`-bit) lock-free managed-memory occupancy
    /// bitmap when foreign host memory access is enabled, or null when disabled / on `wasm32`.
    pub native_mem_occupancy: *const u64,
    /// Pinned per-thread `*mut JniEnvBox` cached across direct C-ABI JNI calls within a single
    /// `execute_fast` invocation (`null` until the first direct JNI call pins it).
    pub cached_jni_env: *mut u8,
    /// Pointer to `MutatorSlot::state` (`AtomicU32`) for inline direct-JNI GC detach/reattach.
    pub gc_slot_state: *mut u32,
    /// Pointer to `MutatorSlot::shadow_frame_top` (`AtomicPtr<ShadowFrame>`) for inline shadow
    /// frame publication before direct-JNI calls.
    pub gc_slot_shadow_frame_top: *mut *mut u8,
    /// Pointer to `MutatorSlot::tlab_epoch` (`AtomicU64`) for inline verification that no GC scan
    /// or upcall mutated the TLAB during a direct-JNI call.
    pub gc_slot_tlab_epoch: *const u64,
    /// Pinned pointer to `TypeTable`'s flat `FAST_CLASS_MIRROR_SLOTS`-entry 16-byte
    /// `FastInstanceMeta` table (`instance_size: u32`, `flags: u32`, `all_ref_word_bitmap: u64`)
    /// for inline object-instance `Unsafe` bounds and reference-slot protection.
    pub instance_meta: *const u8,
    /// Pinned pointer to `TypeTable`'s flat `FAST_CLASS_MIRROR_SLOTS`-entry
    /// `[u32; FAST_PRIMARY_DISPLAY_DEPTH]` Cohen primary superclass display table for O(1) inline
    /// `checkcast` / `instanceof` checks (32 bytes per `type_id`).
    pub primary_displays: *const u32,
    /// Pinned pointer to `NativeMemory`'s lock-free `FastNativeRegionTable` for direct hardware
    /// access to VM-managed off-heap buffers and OS `mmap` views (null on `wasm32` / unit tests).
    pub native_mem_regions: *const u8,
    /// Direct C-ABI fast-copy helper (`jit_fast_copy_memory`) for lock-free `Unsafe.copyMemory`
    /// and `ScopedMemoryAccess.copyMemory` (null on `wasm32` / unit tests).
    pub copy_memory_fast: *const u8,
    /// Thread-local MRU slot index cached inside `native_mem_regions` to avoid scanning on hit.
    pub native_mem_last_slot: u64,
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
    pub const TLAB_SPAN_START_OFFSET: i32 = offset_of!(Self, tlab_span_start) as i32;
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
    pub const BIAS_MARK_PATTERN_OFFSET: i32 = offset_of!(Self, bias_mark_pattern) as i32;
    pub const CLASS_MIRRORS_OFFSET: i32 = offset_of!(Self, class_mirrors) as i32;
    pub const NATIVE_MEM_OCCUPANCY_OFFSET: i32 = offset_of!(Self, native_mem_occupancy) as i32;
    pub const CACHED_JNI_ENV_OFFSET: i32 = offset_of!(Self, cached_jni_env) as i32;
    pub const GC_SLOT_STATE_OFFSET: i32 = offset_of!(Self, gc_slot_state) as i32;
    pub const GC_SLOT_SHADOW_FRAME_TOP_OFFSET: i32 =
        offset_of!(Self, gc_slot_shadow_frame_top) as i32;
    pub const GC_SLOT_TLAB_EPOCH_OFFSET: i32 = offset_of!(Self, gc_slot_tlab_epoch) as i32;
    pub const INSTANCE_META_OFFSET: i32 = offset_of!(Self, instance_meta) as i32;
    pub const PRIMARY_DISPLAYS_OFFSET: i32 = offset_of!(Self, primary_displays) as i32;
    pub const NATIVE_MEM_REGIONS_OFFSET: i32 = offset_of!(Self, native_mem_regions) as i32;
    pub const COPY_MEMORY_FAST_OFFSET: i32 = offset_of!(Self, copy_memory_fast) as i32;
    pub const NATIVE_MEM_LAST_SLOT_OFFSET: i32 = offset_of!(Self, native_mem_last_slot) as i32;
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
    pub slots: *mut usize,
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
    pub ctx_tlab_span_start: i32,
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
    pub ctx_bias_mark_pattern: i32,
    pub ctx_class_mirrors: i32,
    pub ctx_native_mem_occupancy: i32,
    pub ctx_cached_jni_env: i32,
    pub ctx_gc_slot_state: i32,
    pub ctx_gc_slot_shadow_frame_top: i32,
    pub ctx_gc_slot_tlab_epoch: i32,
    pub ctx_instance_meta: i32,
    pub ctx_primary_displays: i32,
    pub ctx_native_mem_regions: i32,
    pub ctx_copy_memory_fast: i32,
    pub ctx_native_mem_last_slot: i32,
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
    // CallIc / CallIcPic / MhDispatchEntry / IndyIc / StaticIc pointer-width-dependent offsets
    pub call_ic_fn_ptr: i32,
    pub call_ic_pic_ptr: i32,
    pub call_ic_mega_ptr: i32,
    pub call_ic_mh_ptr: i32,
    pub call_ic_pic_fns: i32,
    pub mh_entry_key_ptr: i32,
    pub mh_entry_fn_ptr: i32,
    pub mh_entry_flags: i32,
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
        ctx_tlab_span_start: 16,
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
        ctx_bias_mark_pattern: 240,
        ctx_class_mirrors: 248,
        ctx_native_mem_occupancy: 256,
        ctx_cached_jni_env: 264,
        ctx_gc_slot_state: 272,
        ctx_gc_slot_shadow_frame_top: 280,
        ctx_gc_slot_tlab_epoch: 288,
        ctx_instance_meta: 296,
        ctx_primary_displays: 304,
        ctx_native_mem_regions: 312,
        ctx_copy_memory_fast: 320,
        ctx_native_mem_last_slot: 328,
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
        call_ic_mh_ptr: 40,
        call_ic_pic_fns: 16,
        mh_entry_key_ptr: 0,
        mh_entry_fn_ptr: 8,
        mh_entry_flags: 48,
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
        ctx_tlab_span_start: 8,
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
        ctx_bias_mark_pattern: 200,
        ctx_class_mirrors: 208,
        ctx_native_mem_occupancy: 212,
        ctx_cached_jni_env: 216,
        ctx_gc_slot_state: 220,
        ctx_gc_slot_shadow_frame_top: 224,
        ctx_gc_slot_tlab_epoch: 228,
        ctx_instance_meta: 232,
        ctx_primary_displays: 236,
        ctx_native_mem_regions: 240,
        ctx_copy_memory_fast: 244,
        ctx_native_mem_last_slot: 248,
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
        call_ic_mh_ptr: 28,
        call_ic_pic_fns: 16,
        mh_entry_key_ptr: 0,
        mh_entry_fn_ptr: 4,
        mh_entry_flags: 32,
        indy_ic_fn_ptr: 16,
        indy_ic_payload: 24,
        static_ic_cell_ptr: 8,
    };

    /// Exact 32-bit native ABI layout (MIPS32 O32 LE — same 32-bit struct offsets as [`Self::WASM32`]
    /// with full multi-threaded native safepoints, fences, and atomics).
    pub const NATIVE32: Self = Self {
        is_wasm32: false,
        ..Self::WASM32
    };

    /// Returns `true` when target pointers are 32 bits wide (`WASM32` or `NATIVE32`).
    #[inline]
    #[must_use]
    pub const fn is_32bit(self) -> bool {
        self.ptr_bytes == 4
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
    assert!(a.ctx_tlab_span_start == FastJitContext::TLAB_SPAN_START_OFFSET);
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
    assert!(a.ctx_bias_mark_pattern == FastJitContext::BIAS_MARK_PATTERN_OFFSET);
    assert!(a.ctx_class_mirrors == FastJitContext::CLASS_MIRRORS_OFFSET);
    assert!(a.ctx_native_mem_occupancy == FastJitContext::NATIVE_MEM_OCCUPANCY_OFFSET);
    assert!(a.ctx_cached_jni_env == FastJitContext::CACHED_JNI_ENV_OFFSET);
    assert!(a.ctx_gc_slot_state == FastJitContext::GC_SLOT_STATE_OFFSET);
    assert!(a.ctx_gc_slot_shadow_frame_top == FastJitContext::GC_SLOT_SHADOW_FRAME_TOP_OFFSET);
    assert!(a.ctx_gc_slot_tlab_epoch == FastJitContext::GC_SLOT_TLAB_EPOCH_OFFSET);
    assert!(a.ctx_instance_meta == FastJitContext::INSTANCE_META_OFFSET);
    assert!(a.ctx_primary_displays == FastJitContext::PRIMARY_DISPLAYS_OFFSET);
    assert!(a.ctx_native_mem_regions == FastJitContext::NATIVE_MEM_REGIONS_OFFSET);
    assert!(a.ctx_copy_memory_fast == FastJitContext::COPY_MEMORY_FAST_OFFSET);
    assert!(a.ctx_native_mem_last_slot == FastJitContext::NATIVE_MEM_LAST_SLOT_OFFSET);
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
    assert!(a.call_ic_mh_ptr == CallIc::MH_PTR_OFFSET);
    assert!(a.call_ic_pic_fns == CallIcPic::FNS_OFFSET);
    assert!(a.mh_entry_key_ptr == MhDispatchEntry::KEY_PTR_OFFSET);
    assert!(a.mh_entry_fn_ptr == MhDispatchEntry::FN_PTR_OFFSET);
    assert!(a.mh_entry_flags == MhDispatchEntry::FLAGS_OFFSET);
    assert!(offset_of!(MhDispatchTable, entries) == 0);
    assert!(a.indy_ic_fn_ptr == IndyIc::FN_PTR_OFFSET);
    assert!(a.indy_ic_payload == IndyIc::PAYLOAD_OFFSET);
    assert!(a.static_ic_cell_ptr == StaticIc::CELL_PTR_OFFSET);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    let a = AbiLayout::WASM32;
    assert!(a.ctx_tlab_cursor == FastJitContext::TLAB_CURSOR_OFFSET);
    assert!(a.ctx_tlab_limit == FastJitContext::TLAB_LIMIT_OFFSET);
    assert!(a.ctx_tlab_span_start == FastJitContext::TLAB_SPAN_START_OFFSET);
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
    assert!(a.ctx_bias_mark_pattern == FastJitContext::BIAS_MARK_PATTERN_OFFSET);
    assert!(a.ctx_class_mirrors == FastJitContext::CLASS_MIRRORS_OFFSET);
    assert!(a.ctx_native_mem_occupancy == FastJitContext::NATIVE_MEM_OCCUPANCY_OFFSET);
    assert!(a.ctx_cached_jni_env == FastJitContext::CACHED_JNI_ENV_OFFSET);
    assert!(a.ctx_gc_slot_state == FastJitContext::GC_SLOT_STATE_OFFSET);
    assert!(a.ctx_gc_slot_shadow_frame_top == FastJitContext::GC_SLOT_SHADOW_FRAME_TOP_OFFSET);
    assert!(a.ctx_gc_slot_tlab_epoch == FastJitContext::GC_SLOT_TLAB_EPOCH_OFFSET);
    assert!(a.ctx_instance_meta == FastJitContext::INSTANCE_META_OFFSET);
    assert!(a.ctx_primary_displays == FastJitContext::PRIMARY_DISPLAYS_OFFSET);
    assert!(a.ctx_native_mem_regions == FastJitContext::NATIVE_MEM_REGIONS_OFFSET);
    assert!(a.ctx_copy_memory_fast == FastJitContext::COPY_MEMORY_FAST_OFFSET);
    assert!(a.ctx_native_mem_last_slot == FastJitContext::NATIVE_MEM_LAST_SLOT_OFFSET);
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
    assert!(a.call_ic_mh_ptr == CallIc::MH_PTR_OFFSET);
    assert!(a.call_ic_pic_fns == CallIcPic::FNS_OFFSET);
    assert!(a.mh_entry_key_ptr == MhDispatchEntry::KEY_PTR_OFFSET);
    assert!(a.mh_entry_fn_ptr == MhDispatchEntry::FN_PTR_OFFSET);
    assert!(a.mh_entry_flags == MhDispatchEntry::FLAGS_OFFSET);
    assert!(offset_of!(MhDispatchTable, entries) == 0);
    assert!(a.indy_ic_fn_ptr == IndyIc::FN_PTR_OFFSET);
    assert!(a.indy_ic_payload == IndyIc::PAYLOAD_OFFSET);
    assert!(a.static_ic_cell_ptr == StaticIc::CELL_PTR_OFFSET);
};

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
            [a0, a1, a2, a3, a4] => {
                // SAFETY: compiled with 5-arg register signature `(ctx, a0..a4) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64, u64, u64, u64, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1, *a2, *a3, *a4) }
            }
            [a0, a1, a2, a3, a4, a5] => {
                // SAFETY: compiled with 6-arg register signature `(ctx, a0..a5) -> u64`.
                let f: unsafe extern "C" fn(
                    *mut FastJitContext,
                    u64,
                    u64,
                    u64,
                    u64,
                    u64,
                    u64,
                ) -> u64 = unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1, *a2, *a3, *a4, *a5) }
            }
            _ => {
                // SAFETY: compiled with wide pointer signature `(ctx, args_ptr) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, *const u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw_addr`'s safety contract for `ctx` and `args`,
                // and `args` has at least `MAX_REG_ARGS + 1` elements matching the wide ABI.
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
