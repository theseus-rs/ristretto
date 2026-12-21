//! Production flat-heap fast-path JIT runtime bridge, inline-cache resolvers, and
//! zero-STW safepoint/allocation helpers for [`ristretto_jit::fast::FastFunction`].

#![expect(
    unsafe_code,
    reason = "audited flat-heap fast JIT FFI runtime helpers and direct invocation"
)]
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_ptr_alignment,
    reason = "FFI ABI between Cranelift native code and Rust runtime helpers uses aligned type-erased pointers and JVM integer widths"
)]

mod alloc;
mod deopt;
mod exceptions;
mod fields;
mod indy;
mod intrinsics;
mod invoke;
mod monitor;

pub(crate) use intrinsics::{SyncIntrinsicDesc, SyncTrampolineIntrinsic};

use crate::Error::InternalError;
use crate::{Result, Thread, VM};
#[cfg(not(target_family = "wasm"))]
use exceptions::FastStackSyncGuard;
#[cfg(target_family = "wasm")]
use exceptions::OwnedFastStackSyncGuard;
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::JavaStr;
use ristretto_classfile::{BaseType, FieldType};
use ristretto_classloader::{Class, FlatFieldKind, GcObject, Value};
use ristretto_gc::{
    ExecutionContext, GarbageCollector, HeapRef, ObjectHeader, ShadowFrame, TYPE_ID_BOOLEAN_ARRAY,
    TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use ristretto_jit::fast::{
    FastFieldKind, FastFunction, FastJitContext, FastShadowFrame, FastValueKind, FlatHeapAbi,
    symbols,
};
use std::future::Future;
use std::mem::offset_of;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::Ordering;
#[cfg(not(target_family = "wasm"))]
use tokio::runtime::Handle;

#[cfg(target_family = "wasm")]
pub(crate) mod wasm_rt {
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Wake, Waker};
    use std::time::Instant;

    #[cfg(target_feature = "atomics")]
    compile_error!(
        "Wasm Fast-JIT cooperative runtime requires single-threaded wasm (without atomics)"
    );

    pub(super) const COOP_BUDGET_REFILL: u32 = 262_144;
    /// Per-thread cooperative JIT execution quantum inside a host turn so CPU-bound background
    /// Java threads yield fairly to peer tasks (e.g. Swing EDT / display timers) before exhausting
    /// the entire host turn budget.
    const COOP_SLICE_QUANTUM: std::time::Duration = std::time::Duration::from_millis(16);
    /// Size of each 16-byte-aligned linear-memory JIT stack buffer (4 MiB = 262144 * 16 bytes),
    /// safely exceeding `MAX_FAST_CALL_DEPTH` (1536) * 2 KiB per depth-cost unit.
    const JIT_STACK_WORDS: usize = 262_144;

    struct WasmGlobal<T>(T);
    // SAFETY: `compile_error!` above guarantees single-threaded wasm32 without atomics.
    unsafe impl<T> Sync for WasmGlobal<T> {}
    impl<T> WasmGlobal<T> {
        const fn new(value: T) -> Self {
            Self(value)
        }
        fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
            f(&self.0)
        }
    }

    static TURN_DEADLINE: WasmGlobal<Cell<Option<Instant>>> = WasmGlobal::new(Cell::new(None));
    static SLICE_STATE: WasmGlobal<Cell<Option<(u64, Instant)>>> = WasmGlobal::new(Cell::new(None));
    static RETURN_TICKS: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
    static NO_DEADLINE_POLLS: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
    static SUPPRESS_COOP_YIELD: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
    static STACK_POOL: WasmGlobal<RefCell<Vec<Vec<u128>>>> =
        WasmGlobal::new(RefCell::new(Vec::new()));

    /// RAII guard suppressing cooperative `CoopYield` safepoints while driving a strictly
    /// synchronous non-blocking helper (such as exception construction or catch-class resolution).
    pub(super) struct SuppressCoopYieldGuard;

    impl SuppressCoopYieldGuard {
        #[inline]
        pub(super) fn enter() -> Self {
            SUPPRESS_COOP_YIELD.with(|c| c.set(c.get().saturating_add(1)));
            Self
        }
    }

    impl Drop for SuppressCoopYieldGuard {
        #[inline]
        fn drop(&mut self) {
            SUPPRESS_COOP_YIELD.with(|c| c.set(c.get().saturating_sub(1)));
        }
    }

    /// Sets (or clears) the cooperative host turn deadline consulted by `jit_fast_safepoint_poll`
    /// and synchronous slow-path helper polling on single-threaded `wasm32`.
    pub fn set_coop_turn_deadline(deadline: Option<Instant>) {
        TURN_DEADLINE.with(|cell| cell.set(deadline));
        SLICE_STATE.with(|cell| cell.set(None));
        RETURN_TICKS.with(|cell| cell.set(0));
        if deadline.is_some() {
            NO_DEADLINE_POLLS.with(|cell| cell.set(0));
        }
    }

    #[inline]
    pub(super) fn begin_thread_slice(thread_id: u64) {
        let Some(turn_deadline) = TURN_DEADLINE.with(Cell::get) else {
            return;
        };
        SLICE_STATE.with(|cell| {
            if !matches!(cell.get(), Some((tid, _)) if tid == thread_id) {
                let slice_end = turn_deadline.min(Instant::now() + COOP_SLICE_QUANTUM);
                cell.set(Some((thread_id, slice_end)));
            }
        });
    }

    #[inline]
    pub(super) fn clear_slice_deadline() {
        SLICE_STATE.with(|cell| cell.set(None));
    }

    #[inline]
    fn effective_deadline() -> Option<Instant> {
        let turn_deadline = TURN_DEADLINE.with(Cell::get)?;
        match SLICE_STATE.with(Cell::get) {
            Some((_, slice_deadline)) => Some(turn_deadline.min(slice_deadline)),
            None => Some(turn_deadline),
        }
    }

    #[inline]
    pub(crate) fn is_coop_yield_suppressed() -> bool {
        SUPPRESS_COOP_YIELD.with(Cell::get) > 0
    }

    #[inline]
    pub(super) fn should_yield_on_return(used_budget: u32) -> bool {
        if SUPPRESS_COOP_YIELD.with(Cell::get) > 0 {
            return false;
        }
        let Some(deadline) = effective_deadline() else {
            return false;
        };
        let next = RETURN_TICKS.with(|cell| {
            let v = cell.get().saturating_add(used_budget.max(256));
            if v >= 65_536 {
                cell.set(0);
            } else {
                cell.set(v);
            }
            v
        });
        next >= 65_536 && Instant::now() >= deadline
    }

    #[inline]
    pub(super) fn coop_turn_expired() -> bool {
        if SUPPRESS_COOP_YIELD.with(Cell::get) > 0 {
            return false;
        }
        effective_deadline().is_some_and(|d| Instant::now() >= d)
    }

    #[inline]
    pub(super) fn should_yield_on_safepoint() -> bool {
        if SUPPRESS_COOP_YIELD.with(Cell::get) > 0 {
            return false;
        }
        if let Some(deadline) = TURN_DEADLINE.with(Cell::get) {
            Instant::now() >= deadline
        } else {
            // Standalone Wasmtime / headless CLI mode without a host turn deadline: yield
            // periodically every ~2M backedges so GC incremental marking and background Java
            // threads (ReferenceHandler/Finalizer) progress cleanly without measurable overhead.
            let polls = NO_DEADLINE_POLLS.with(|c| {
                let next = c.get().wrapping_add(1);
                c.set(next);
                next
            });
            polls.is_multiple_of(16)
        }
    }

    /// RAII handle owning a 16-byte-aligned 4 MiB linear-memory JIT stack buffer recycled across
    /// `execute_fast` / `execute_fast_osr` calls.
    pub(super) struct WasmJitStackGuard {
        buf: Vec<u128>,
    }

    impl WasmJitStackGuard {
        pub(super) fn acquire() -> Self {
            let buf = STACK_POOL
                .with(|pool| pool.borrow_mut().pop())
                .unwrap_or_else(|| vec![0u128; JIT_STACK_WORDS]);
            Self { buf }
        }

        pub(super) fn as_mut_ptr(&mut self) -> *mut u8 {
            self.buf.as_mut_ptr().cast::<u8>()
        }
    }

    impl Drop for WasmJitStackGuard {
        fn drop(&mut self) {
            let buf = std::mem::take(&mut self.buf);
            if !buf.is_empty() {
                STACK_POOL.with(|pool| {
                    let mut p = pool.borrow_mut();
                    if p.len() < 4 {
                        p.push(buf);
                    }
                });
            }
        }
    }

    pub(super) struct RewakeFlag {
        woken: AtomicBool,
    }

    impl RewakeFlag {
        pub(super) fn new() -> Arc<Self> {
            Arc::new(Self {
                woken: AtomicBool::new(false),
            })
        }

        pub(super) fn take(&self) -> bool {
            self.woken.swap(false, Ordering::AcqRel)
        }

        pub(super) fn into_waker(self: &Arc<Self>) -> Waker {
            Waker::from(Arc::clone(self))
        }
    }

    impl Wake for RewakeFlag {
        fn wake(self: Arc<Self>) {
            self.woken.store(true, Ordering::Release);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.woken.store(true, Ordering::Release);
        }
    }
}

#[cfg(target_family = "wasm")]
pub use wasm_rt::set_coop_turn_deadline;

// Compile-time ABI contract checks between `ristretto_gc::ShadowFrame` and `FastShadowFrame`.
// `FastShadowFrame` shares the exact leading 3-field prefix of `ShadowFrame` (`prev`, `count`,
// `slots`) followed by call-frame metadata (`class_ptr`, `method_ptr`, `ic_table_ptr`, `current_bci`,
// `inline_frame_id`).
const _: () = assert!(size_of::<FastShadowFrame>() >= size_of::<ShadowFrame>());
const _: () = assert!(FastShadowFrame::PREV_OFFSET as usize == offset_of!(ShadowFrame, prev));
const _: () = assert!(FastShadowFrame::COUNT_OFFSET as usize == offset_of!(ShadowFrame, count));
const _: () = assert!(FastShadowFrame::SLOTS_OFFSET as usize == offset_of!(ShadowFrame, slots));
const _: () =
    assert!(ristretto_jit::fast::header_bits::LOCK_SHIFT == ristretto_gc::header::LOCK_SHIFT);
const _: () =
    assert!(ristretto_jit::fast::header_bits::LOCK_MASK == ristretto_gc::header::LOCK_MASK);
const _: () =
    assert!(ristretto_jit::fast::header_bits::THIN_LOCK_BIT == ristretto_gc::header::THIN_LOCK_BIT);
const _: () = assert!(
    ristretto_jit::fast::header_bits::INFLATED_LOCK_BIT == ristretto_gc::header::INFLATED_LOCK_BIT
);
const _: () = assert!(
    ristretto_jit::fast::header_bits::THIN_CONTENDED_BITS
        == ristretto_gc::header::THIN_CONTENDED_BITS
);
const _: () = assert!(ristretto_jit::fast::header_bits::HASH_BIT == ristretto_gc::header::HASH_BIT);
const _: () =
    assert!(ristretto_jit::fast::header_bits::ID_HASH_SHIFT == ristretto_gc::header::ID_HASH_SHIFT);

/// Visits `java.lang.Class` mirror headers (and custom `ClassLoader` object headers) for all
/// unloadable classes currently executing in native Fast-JIT or inlined frames starting at
/// `shadow_frame_top`, ensuring active static methods keep their defining class and loader alive
/// during GC marking (JLS §12.7).
pub(crate) fn visit_fast_shadow_frame_class_mirrors(
    shadow_frame_top: *const ShadowFrame,
    visitor: &mut dyn FnMut(*mut ObjectHeader),
) {
    let mut cur = shadow_frame_top.cast::<u8>();
    let cap = (ristretto_jit::fast::MAX_FAST_CALL_DEPTH as usize) + 256;
    let mut visited = 0usize;
    while !cur.is_null() && visited < cap {
        visited += 1;
        // SAFETY: `cur` is a live stack-allocated `FastShadowFrame` on a stopped/handshaking
        // mutator thread.
        let sf = unsafe { &*cur.cast::<FastShadowFrame>() };
        if sf.class_ptr != 0 {
            // SAFETY: `sf.class_ptr` points to a `CompiledClassOwner` retained by `FastIcTable`.
            let owner = unsafe { &*(sf.class_ptr as *const CompiledClassOwner) };
            visit_unloadable_frame_class(&owner.class, visitor);
        }
        if sf.inline_frame_id != 0 && sf.ic_table_ptr != 0 {
            // SAFETY: `sf.ic_table_ptr` points to the active function's pinned `FastIcTable`.
            let ic_table =
                unsafe { &*(sf.ic_table_ptr as *const ristretto_jit::fast::FastIcTable) };
            let mut id = sf.inline_frame_id;
            let mut depth = 0usize;
            while id != 0 && depth < 16 {
                let Some(entry) = ic_table.inline_frames.get((id - 1) as usize) else {
                    break;
                };
                if entry.class_ptr != 0 {
                    // SAFETY: `entry.class_ptr` is retained in `ic_table.owners`.
                    let owner = unsafe { &*(entry.class_ptr as *const CompiledClassOwner) };
                    visit_unloadable_frame_class(&owner.class, visitor);
                }
                id = entry.parent;
                depth += 1;
            }
        }
        cur = sf.prev;
    }
}

#[inline]
fn visit_unloadable_frame_class(class: &Class, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
    if !class.is_unloadable() {
        return;
    }
    let mirror = class.mirror_header_raw();
    if !mirror.is_null() {
        visitor(mirror);
    }
    if !class.is_weak_hidden()
        && let Ok(Some(loader)) = class.class_loader()
    {
        let lhdr = loader.object_header_raw();
        if !lhdr.is_null() {
            visitor(lhdr);
        }
    }
}

/// Returns the flat Immix heap geometry constants for [`ristretto_jit::fast::FastCompiler`].
const _: () = assert!(
    ristretto_jit::fast::header_bits::EXTERNAL_LOS_BIT == ristretto_gc::header::EXTERNAL_LOS_BIT
);

#[must_use]
pub(crate) const fn flat_heap_abi(
    arena_always_contiguous: bool,
    uses_inline_cards: bool,
) -> FlatHeapAbi {
    FlatHeapAbi {
        header_size: ristretto_gc::HEADER_SIZE as u32,
        mark_word_offset: ristretto_gc::header::MARK_WORD_OFFSET as u32,
        type_id_offset: ristretto_gc::header::TYPE_ID_OFFSET as u32,
        aux_offset: ristretto_gc::header::AUX_OFFSET as u32,
        block_mask: ristretto_gc::arena::BLOCK_MASK as u64,
        obj_start_bitmap_offset: ristretto_gc::arena::OBJ_START_BITMAP_OFFSET as u32,
        inline_cards_offset: if uses_inline_cards {
            ristretto_gc::arena::INLINE_CARDS_OFFSET as u32
        } else {
            0
        },
        max_immix_object_size: ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE as u32,
        card_shift: ristretto_gc::arena::CARD_SHIFT as u32,
        card_dirty: ristretto_gc::arena::CARD_DIRTY,
        arena_always_contiguous,
        type_id_boolean_array: TYPE_ID_BOOLEAN_ARRAY,
        type_id_byte_array: TYPE_ID_BYTE_ARRAY,
        type_id_char_array: TYPE_ID_CHAR_ARRAY,
        type_id_short_array: TYPE_ID_SHORT_ARRAY,
        type_id_int_array: TYPE_ID_INT_ARRAY,
        type_id_long_array: TYPE_ID_LONG_ARRAY,
        type_id_float_array: TYPE_ID_FLOAT_ARRAY,
        type_id_double_array: TYPE_ID_DOUBLE_ARRAY,
    }
}

/// Returns the symbol table of cold `extern "C"` runtime helpers for `FastCompiler`.
#[expect(
    clippy::too_many_lines,
    reason = "central FFI symbol registration table for FastCompiler runtime helpers"
)]
#[must_use]
pub(crate) fn fast_helper_symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        (
            symbols::SAFEPOINT_POLL,
            jit_fast_safepoint_poll as *const u8,
        ),
        (symbols::SATB_BARRIER, jit_fast_satb_barrier as *const u8),
        (
            symbols::CARD_MARK_SLOW,
            jit_fast_card_mark_slow as *const u8,
        ),
        (
            symbols::ALLOC_OBJECT_SLOW,
            alloc::jit_fast_alloc_object_slow as *const u8,
        ),
        (
            symbols::NEWARRAY_SLOW,
            alloc::jit_fast_newarray_slow as *const u8,
        ),
        (
            symbols::ANEWARRAY_SLOW,
            alloc::jit_fast_anewarray_slow as *const u8,
        ),
        (
            symbols::MULTIANEWARRAY_SLOW,
            alloc::jit_fast_multianewarray_slow as *const u8,
        ),
        (
            symbols::GETFIELD_SLOW,
            fields::jit_fast_getfield_slow as *const u8,
        ),
        (
            symbols::PUTFIELD_SLOW,
            fields::jit_fast_putfield_slow as *const u8,
        ),
        (
            symbols::GETSTATIC_SLOW,
            fields::jit_fast_getstatic_slow as *const u8,
        ),
        (
            symbols::PUTSTATIC_SLOW,
            fields::jit_fast_putstatic_slow as *const u8,
        ),
        (
            symbols::AASTORE_SLOW,
            fields::jit_fast_aastore_slow as *const u8,
        ),
        (
            symbols::CHECKCAST_SLOW,
            fields::jit_fast_checkcast_slow as *const u8,
        ),
        (
            symbols::INSTANCEOF_SLOW,
            fields::jit_fast_instanceof_slow as *const u8,
        ),
        (symbols::LDC_SLOW, fields::jit_fast_ldc_slow as *const u8),
        (
            symbols::INVOKE_SLOW,
            invoke::jit_fast_invoke_slow as *const u8,
        ),
        (
            symbols::INVOKEDYNAMIC_SLOW,
            indy::jit_fast_invokedynamic_slow as *const u8,
        ),
        (
            symbols::MONITORENTER,
            monitor::jit_fast_monitorenter as *const u8,
        ),
        (
            symbols::MONITORENTER_STATIC,
            monitor::jit_fast_monitorenter_static as *const u8,
        ),
        (
            symbols::MONITOREXIT,
            monitor::jit_fast_monitorexit as *const u8,
        ),
        (
            symbols::THROW_NPE,
            exceptions::jit_fast_throw_npe as *const u8,
        ),
        (
            symbols::THROW_AIOOBE,
            exceptions::jit_fast_throw_aioobe as *const u8,
        ),
        (
            symbols::THROW_ARITH,
            exceptions::jit_fast_throw_arith as *const u8,
        ),
        (
            symbols::THROW_STACK_OVERFLOW,
            exceptions::jit_fast_throw_stack_overflow as *const u8,
        ),
        (symbols::ATHROW, exceptions::jit_fast_athrow as *const u8),
        (
            symbols::EXCEPTION_MATCHES,
            exceptions::jit_fast_exception_matches as *const u8,
        ),
        (
            symbols::TAKE_EXCEPTION,
            exceptions::jit_fast_take_exception as *const u8,
        ),
        (
            symbols::CALL_SYNC_INTRINSIC,
            intrinsics::jit_fast_call_sync_intrinsic as *const u8,
        ),
        (symbols::DEOPT_TRAP, deopt::jit_fast_deopt_trap as *const u8),
    ]
}

/// Converts a JVM [`FieldType`] into its corresponding fast-JIT ABI [`FastValueKind`].
#[inline]
#[must_use]
pub(crate) fn field_type_to_fast_kind(ft: &FieldType) -> FastValueKind {
    match ft {
        FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        ) => FastValueKind::Int,
        FieldType::Base(BaseType::Long) => FastValueKind::Long,
        FieldType::Base(BaseType::Float) => FastValueKind::Float,
        FieldType::Base(BaseType::Double) => FastValueKind::Double,
        FieldType::Object(_) | FieldType::Array(_) => FastValueKind::Object,
    }
}

#[cfg(target_family = "wasm")]
#[inline]
async fn refresh_vector_type_ids(_vm: &VM, _gc: &GarbageCollector) {}

/// Lazily populates `FastVectorTypeIds` from already-loaded `jdk.incubator.vector` and
/// `jdk.internal.vm.vector.VectorSupport` classes without triggering premature class loads.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "populates all 18 128-bit Vector/Mask/Species type IDs and payload/species offsets in one pass"
)]
async fn refresh_vector_type_ids(vm: &VM, gc: &GarbageCollector) {
    if !vm.is_vector_support_loaded() {
        return;
    }
    let tids = vm.vector_type_ids();
    // Fast skip when `VectorSupport` has not been loaded yet (most non-vector programs).
    let loader = vm.class_loader().read().await.clone();
    let Some(vs_class) = loader
        .find_loaded(JavaStr::cow_from_str("jdk/internal/vm/vector/VectorSupport").as_ref())
        .await
    else {
        return;
    };

    if tids.assertions_disabled.load(Ordering::Relaxed) == 0
        && let Ok(val) = vs_class.static_value("$assertionsDisabled")
        && let Ok(disabled) = val.as_bool()
        && disabled
    {
        tids.assertions_disabled.store(1, Ordering::Release);
    }

    if tids.payload_offset.load(Ordering::Relaxed) == 0
        && let Some(payload_cls) = loader
            .find_loaded(
                JavaStr::cow_from_str("jdk/internal/vm/vector/VectorSupport$VectorPayload")
                    .as_ref(),
            )
            .await
        && let Ok(slot) = payload_cls.object_field_offset("payload")
        && let Ok((byte_off, _)) = payload_cls.field_byte_offset(slot)
    {
        tids.payload_offset.store(byte_off, Ordering::Release);
    }

    // Single-pass scan over `ClassRegistry` mirrors only if any entry is still 0.
    let any_missing = tids.species_bit_size_offset.load(Ordering::Relaxed) == 0
        || tids.byte128.load(Ordering::Relaxed) == 0
        || tids.short128.load(Ordering::Relaxed) == 0
        || tids.int128.load(Ordering::Relaxed) == 0
        || tids.long128.load(Ordering::Relaxed) == 0
        || tids.float128.load(Ordering::Relaxed) == 0
        || tids.double128.load(Ordering::Relaxed) == 0
        || tids.byte128_mask.load(Ordering::Relaxed) == 0
        || tids.short128_mask.load(Ordering::Relaxed) == 0
        || tids.int128_mask.load(Ordering::Relaxed) == 0
        || tids.long128_mask.load(Ordering::Relaxed) == 0
        || tids.float128_mask.load(Ordering::Relaxed) == 0
        || tids.double128_mask.load(Ordering::Relaxed) == 0
        || tids.byte_species.load(Ordering::Relaxed) == 0
        || tids.short_species.load(Ordering::Relaxed) == 0
        || tids.int_species.load(Ordering::Relaxed) == 0
        || tids.long_species.load(Ordering::Relaxed) == 0
        || tids.float_species.load(Ordering::Relaxed) == 0
        || tids.double_species.load(Ordering::Relaxed) == 0;
    if !any_missing {
        return;
    }

    let mut mirrors: Option<Vec<Arc<Class>>> = None;
    let find_in_mirrors =
        |mirrors: &mut Option<Vec<Arc<Class>>>, name: &str| -> Option<Arc<Class>> {
            let list = mirrors.get_or_insert_with(|| {
                ristretto_types::ClassRegistry::for_vm(vm).map_or_default(|r| r.all_mirrors())
            });
            list.iter().find(|c| c.name() == name).cloned()
        };

    if tids.species_bit_size_offset.load(Ordering::Relaxed) == 0 {
        let species_cls = match loader
            .find_loaded(JavaStr::cow_from_str("jdk/incubator/vector/AbstractSpecies").as_ref())
            .await
        {
            Some(c) => Some(c),
            None => find_in_mirrors(&mut mirrors, "jdk/incubator/vector/AbstractSpecies"),
        };
        if let Some(species_cls) = species_cls
            && let Ok(slot) = species_cls.object_field_offset("vectorBitSize")
            && let Ok((byte_off, _)) = species_cls.field_byte_offset(slot)
        {
            tids.species_bit_size_offset
                .store(byte_off, Ordering::Release);
        }
    }

    let entries: [(&str, &std::sync::atomic::AtomicU32); 18] = [
        ("jdk/incubator/vector/Byte128Vector", &tids.byte128),
        ("jdk/incubator/vector/Short128Vector", &tids.short128),
        ("jdk/incubator/vector/Int128Vector", &tids.int128),
        ("jdk/incubator/vector/Long128Vector", &tids.long128),
        ("jdk/incubator/vector/Float128Vector", &tids.float128),
        ("jdk/incubator/vector/Double128Vector", &tids.double128),
        (
            "jdk/incubator/vector/Byte128Vector$Byte128Mask",
            &tids.byte128_mask,
        ),
        (
            "jdk/incubator/vector/Short128Vector$Short128Mask",
            &tids.short128_mask,
        ),
        (
            "jdk/incubator/vector/Int128Vector$Int128Mask",
            &tids.int128_mask,
        ),
        (
            "jdk/incubator/vector/Long128Vector$Long128Mask",
            &tids.long128_mask,
        ),
        (
            "jdk/incubator/vector/Float128Vector$Float128Mask",
            &tids.float128_mask,
        ),
        (
            "jdk/incubator/vector/Double128Vector$Double128Mask",
            &tids.double128_mask,
        ),
        (
            "jdk/incubator/vector/ByteVector$ByteSpecies",
            &tids.byte_species,
        ),
        (
            "jdk/incubator/vector/ShortVector$ShortSpecies",
            &tids.short_species,
        ),
        (
            "jdk/incubator/vector/IntVector$IntSpecies",
            &tids.int_species,
        ),
        (
            "jdk/incubator/vector/LongVector$LongSpecies",
            &tids.long_species,
        ),
        (
            "jdk/incubator/vector/FloatVector$FloatSpecies",
            &tids.float_species,
        ),
        (
            "jdk/incubator/vector/DoubleVector$DoubleSpecies",
            &tids.double_species,
        ),
    ];
    for (name, slot) in entries {
        if slot.load(Ordering::Relaxed) == 0 {
            let cls = match loader
                .find_loaded(JavaStr::cow_from_str(name).as_ref())
                .await
            {
                Some(c) => Some(c),
                None => find_in_mirrors(&mut mirrors, name),
            };
            if let Some(cls) = cls
                && cls.is_linked()
                && let Ok(tid) = cls.gc_type_id(gc)
            {
                slot.store(tid, Ordering::Release);
            }
        }
    }
}

#[cfg(target_family = "wasm")]
enum CoopResume {
    /// Slow-path bytecode operation completed; push optional result and advance innermost PC past
    /// the completed instruction.
    AdvancePc(Option<Value>),
    /// Entry prologue operation (e.g. `ACC_SYNCHRONIZED` monitor acquisition) completed; resume at
    /// the current PC (`0`) without advancing.
    AtCurrentPc,
}

#[cfg(target_family = "wasm")]
type PendingCoopFuture = std::pin::Pin<Box<dyn Future<Output = Result<CoopResume>> + 'static>>;

/// Host VM context living on the Rust stack across a top-level [`execute_fast`] call.
struct FastVmContext<'a> {
    gc: &'a Arc<GarbageCollector>,
    gc_ctx: &'a ExecutionContext,
    vm: &'a Arc<VM>,
    thread: &'a Arc<Thread>,
    entry_shadow_frame_top: *const u8,
    pending_exception_root: Option<GcObject>,
    pending_host_error: Option<crate::Error>,
    #[cfg(target_family = "wasm")]
    coop_frames: Vec<crate::thread::DeoptFrameInput>,
    #[cfg(target_family = "wasm")]
    pending_coop_future: Option<PendingCoopFuture>,
}

#[cfg(target_family = "wasm")]
enum WasmCoopResumePlan {
    /// Pending cooperative operation completed the entire compiled call with no frames left.
    Finished(Result<Option<Value>>),
    /// Reconstructed outer->inner Java frames (with held `ACC_SYNCHRONIZED` monitors attached)
    /// ready to resume in the Register-VM interpreter.
    ResumeFrames {
        frames: Vec<crate::thread::DeoptFrameInput>,
        initial_error: Option<crate::Error>,
    },
}

/// Outcome of an OSR execution invoked from `Thread::run_interpreter`.
pub(crate) enum FastOsrOutcome {
    /// The OSR-compiled method returned normally or threw an exception.
    Completed(Result<Option<Value>>),
    /// Single-threaded `wasm32` cooperative yield: resume reconstructed frames inline inside the
    /// enclosing `run_interpreter` loop so repeated OSR yields maintain O(1) async stack depth.
    #[cfg(target_family = "wasm")]
    CoopResume {
        frames: Vec<crate::thread::DeoptFrameInput>,
        initial_error: Option<crate::Error>,
    },
}

#[cfg(target_family = "wasm")]
async fn prepare_wasm_coop_resume(
    mut coop_frames: Vec<crate::thread::DeoptFrameInput>,
    pending_coop_future: Option<PendingCoopFuture>,
    gc: &Arc<GarbageCollector>,
    thread: &Arc<Thread>,
) -> WasmCoopResumePlan {
    coop_frames.reverse();
    let mut initial_error: Option<crate::Error> = None;
    wasm_rt::clear_slice_deadline();
    if let Some(fut) = pending_coop_future {
        let outcome = fut.await;
        wasm_rt::clear_slice_deadline();
        match outcome {
            Ok(CoopResume::AdvancePc(opt_val)) => {
                if coop_frames.is_empty() {
                    return WasmCoopResumePlan::Finished(Ok(opt_val));
                }
                if let Some(inner) = coop_frames.last_mut() {
                    if let Some(val) = opt_val {
                        inner.stack.push(val);
                    }
                    if let Some(next_bci) = inner.method.next_offset(inner.bci) {
                        inner.bci = next_bci;
                    } else {
                        return WasmCoopResumePlan::Finished(Err(InternalError(format!(
                            "Cannot advance cooperative PC past end of {}.{}{} (bci={})",
                            inner.class.name(),
                            inner.method.name(),
                            inner.method.descriptor(),
                            inner.bci,
                        ))));
                    }
                }
            }
            Ok(CoopResume::AtCurrentPc) => {
                if coop_frames.is_empty() {
                    return WasmCoopResumePlan::Finished(Ok(None));
                }
            }
            Err(err) => {
                if coop_frames.is_empty() {
                    return WasmCoopResumePlan::Finished(Err(err));
                }
                initial_error = Some(err);
            }
        }
    } else {
        gc.step();
        tokio::task::yield_now().await;
        wasm_rt::clear_slice_deadline();
    }

    // Re-attach any held `ACC_SYNCHRONIZED` monitors from `thread.explicit_monitors` onto the
    // reconstructed frames so `run_interpreter` releases them automatically on normal/exception exit.
    for frame in &mut coop_frames {
        if frame
            .method
            .access_flags()
            .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
        {
            let lock_obj = if frame.method.is_static() {
                frame.class.object().ok().flatten().and_then(|v| match v {
                    Value::Object(Some(obj)) => Some(obj),
                    _ => None,
                })
            } else {
                // Prefer the dedicated `u16::MAX` sentinel emitted by `snapshot_deopt_locals`
                // whenever slot 0 was overwritten or unavailable; fall back to slot 0 (`this`).
                let mon = frame
                    .locals
                    .iter()
                    .find_map(|(slot, val)| {
                        if *slot == u16::MAX
                            && let Value::Object(Some(obj)) = val
                        {
                            Some(obj.clone())
                        } else {
                            None
                        }
                    })
                    .or_else(|| {
                        frame.locals.iter().find_map(|(slot, val)| {
                            if *slot == 0
                                && let Value::Object(Some(obj)) = val
                            {
                                Some(obj.clone())
                            } else {
                                None
                            }
                        })
                    });
                frame.locals.retain(|(slot, _)| *slot != u16::MAX);
                mon
            };
            if let Some(obj) = lock_obj {
                frame.sync_monitor = thread.take_explicit_monitor_as_guard(&obj, gc);
            }
        }
    }

    WasmCoopResumePlan::ResumeFrames {
        frames: coop_frames,
        initial_error,
    }
}

#[cfg(target_family = "wasm")]
async fn resume_wasm_coop_yield(
    coop_frames: Vec<crate::thread::DeoptFrameInput>,
    pending_coop_future: Option<PendingCoopFuture>,
    gc: &Arc<GarbageCollector>,
    thread: &Arc<Thread>,
) -> Result<Option<Value>> {
    match prepare_wasm_coop_resume(coop_frames, pending_coop_future, gc, thread).await {
        WasmCoopResumePlan::Finished(res) => res,
        WasmCoopResumePlan::ResumeFrames {
            frames,
            initial_error,
        } => {
            thread
                .execute_deopt_frames_with_error(frames, true, initial_error)
                .await
        }
    }
}

/// Executes a flat-heap compiled [`FastFunction`] directly on the attached mutator thread.
#[expect(
    clippy::too_many_lines,
    reason = "single top-level entry marshalling ABI registers, TLAB sync, and exception unwind"
)]
pub(crate) async fn execute_fast(
    function: &Arc<FastFunction>,
    parameters: &[Value],
    gc: &Arc<GarbageCollector>,
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
) -> Result<Option<Value>> {
    let Some(gc_ctx) = thread.gc_context() else {
        return Err(InternalError(
            "fast JIT execution requires an attached ExecutionContext".to_owned(),
        ));
    };

    let arg_kinds = function.arg_kinds();
    if parameters.len() != arg_kinds.len() {
        return Err(InternalError(format!(
            "fast JIT argument count mismatch: expected {}, got {}",
            arg_kinds.len(),
            parameters.len()
        )));
    }
    let mut stack_args = [0u64; 16];
    let mut heap_args: Vec<u64> = Vec::new();
    let raw_args: &[u64] = if arg_kinds.len() <= stack_args.len() {
        for (slot, (val, &kind)) in stack_args.iter_mut().zip(parameters.iter().zip(arg_kinds)) {
            *slot = encode_value(val, kind)?;
        }
        stack_args.get(..arg_kinds.len()).unwrap_or(&[])
    } else {
        heap_args.reserve_exact(parameters.len());
        for (val, &kind) in parameters.iter().zip(arg_kinds) {
            heap_args.push(encode_value(val, kind)?);
        }
        &heap_args
    };

    // Resolve `Object[]` type_id once per VM so `aastore` into `Object[]` is a 1-instruction check.
    let object_array_type_id = match vm.cached_object_array_type_id() {
        0 => {
            if let Ok(obj_arr_class) = thread.class("[Ljava/lang/Object;").await
                && let Ok(tid) = obj_arr_class.gc_type_id(gc)
            {
                vm.set_cached_object_array_type_id(tid);
                tid
            } else {
                0
            }
        }
        tid => tid,
    };

    refresh_vector_type_ids(vm, gc).await;
    let vector_tids = std::ptr::from_ref(vm.vector_type_ids());

    let (arena_base, arena_end) = gc.arena_address_range();
    let arena_len = arena_end.saturating_sub(arena_base);
    let card_table_bias = gc.arena_card_table_bias();
    let satb_active = gc.satb_active_flag_ptr().cast::<u8>();
    let safepoint_flag = gc_ctx.safepoint_flag_ptr().cast::<u8>();

    let (cursor, limit, alloc_mark_word) = gc_ctx.jit_tlab_sync_in();
    let prev_shadow_frame_top = gc_ctx.shadow_frame_top();
    let mut vm_ctx = FastVmContext {
        gc,
        gc_ctx,
        vm,
        thread,
        entry_shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception_root: None,
        pending_host_error: None,
        #[cfg(target_family = "wasm")]
        coop_frames: Vec::new(),
        #[cfg(target_family = "wasm")]
        pending_coop_future: None,
    };
    #[cfg(target_family = "wasm")]
    wasm_rt::begin_thread_slice(thread.id());
    #[cfg(target_family = "wasm")]
    let mut wasm_stack = wasm_rt::WasmJitStackGuard::acquire();
    #[cfg(target_family = "wasm")]
    let initial_jit_stack_ptr = wasm_stack.as_mut_ptr();
    #[cfg(not(target_family = "wasm"))]
    let initial_jit_stack_ptr = std::ptr::null_mut();
    #[cfg(target_family = "wasm")]
    let initial_coop_budget = wasm_rt::COOP_BUDGET_REFILL;
    #[cfg(not(target_family = "wasm"))]
    let initial_coop_budget = 0;

    let mut jit_ctx = FastJitContext {
        tlab_cursor: cursor,
        tlab_limit: limit,
        tlab_span_start: cursor,
        alloc_mark_word,
        local_alloc_objects: 0,
        safepoint_flag,
        satb_active,
        card_table_bias,
        arena_base,
        arena_len,
        shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception: 0,
        vm_ctx: (&raw mut vm_ctx).cast::<u8>(),
        object_array_type_id,
        call_depth: 0,
        vector_tids,
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
        jit_stack_ptr: initial_jit_stack_ptr,
        coop_budget: initial_coop_budget,
        coop_yield_pending: 0,
    };

    let entry_monitor_checkpoint = thread.explicit_monitors_checkpoint();

    // Keep TLAB flushed and restore any enclosing outer `ShadowFrame` chain on exit even if unwinding occurs.
    let raw_ret = {
        struct SyncOutGuard<'a, 'b> {
            jit_ctx: &'a mut FastJitContext,
            gc_ctx: &'b ExecutionContext,
            prev_shadow_frame_top: *const ShadowFrame,
        }
        impl Drop for SyncOutGuard<'_, '_> {
            fn drop(&mut self) {
                if self.jit_ctx.thin_lock_obj != 0 {
                    // SAFETY: `vm_ctx` lives on `execute_fast`'s stack until after `SyncOutGuard` drops.
                    let vm_ctx = unsafe { &*self.jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    monitor::inflate_current_thread_thin_lock(self.jit_ctx, vm_ctx);
                }
                self.gc_ctx.jit_tlab_sync_out(
                    self.jit_ctx.tlab_cursor,
                    self.jit_ctx.tlab_span_start,
                    self.jit_ctx.local_alloc_objects,
                    self.prev_shadow_frame_top,
                );
            }
        }
        let guard = SyncOutGuard {
            jit_ctx: &mut jit_ctx,
            gc_ctx,
            prev_shadow_frame_top,
        };
        let ctx_ptr: *mut FastJitContext = guard.jit_ctx;
        with_fast_jit_stack(|| {
            // SAFETY: `ctx_ptr` is initialized, `parameters` keep all object args rooted across
            // the call, and `guard` flushes TLAB state back into `gc_ctx` on return.
            unsafe { function.call_raw(ctx_ptr, raw_args) }
        })
    };
    #[cfg(target_family = "wasm")]
    drop(wasm_stack);

    // Wrap any returned HeapRef BEFORE dropping `parameters` or checking further!
    let return_val = if jit_ctx.pending_exception == 0 {
        decode_return_value(gc, function.return_kind(), raw_ret)
    } else {
        None
    };

    if jit_ctx.pending_exception != 0 {
        #[cfg(target_family = "wasm")]
        if jit_ctx.pending_exception == FastJitContext::COOP_YIELD_SENTINEL {
            let coop_frames = std::mem::take(&mut vm_ctx.coop_frames);
            let pending_fut = vm_ctx.pending_coop_future.take();
            return resume_wasm_coop_yield(coop_frames, pending_fut, gc, thread).await;
        }
        if let Some(host_err) = vm_ctx.pending_host_error.take() {
            // Host errors (`System.exit`, runtime shutdown, caught FFI panics) skip Java `finally`
            // blocks; release any explicit monitors acquired inside this JIT invocation.
            thread.cancel_explicit_monitors_since(entry_monitor_checkpoint);
            return Err(host_err);
        }
        if let Some(exc_obj) = vm_ctx.pending_exception_root.take() {
            return Err(crate::Error::Throwable(Value::Object(Some(exc_obj))));
        }
        let ptr_addr = jit_ctx.pending_exception as usize;
        let ptr = ptr_addr as *mut ObjectHeader;
        if ptr_addr >= align_of::<ObjectHeader>()
            && ptr_addr.is_multiple_of(align_of::<ObjectHeader>())
            && let Some(exc_obj) = GcObject::from_heap_ref_rooted(gc, HeapRef(ptr))
        {
            return Err(crate::Error::Throwable(Value::Object(Some(exc_obj))));
        }
        return Err(InternalError(
            "fast JIT threw an unrooted exception".to_owned(),
        ));
    }

    #[cfg(target_family = "wasm")]
    if wasm_rt::should_yield_on_return(initial_coop_budget.saturating_sub(jit_ctx.coop_budget)) {
        wasm_rt::clear_slice_deadline();
        tokio::task::yield_now().await;
        wasm_rt::clear_slice_deadline();
    }

    Ok(return_val)
}

/// Executes an OSR-compiled [`FastFunction`] (`FastCompiler::compile_osr`) starting directly at
/// a hot loop header using the thread's live JVM local variable buffer (`raw_locals`), keeping
/// all live managed references rooted via `rooted_refs`.
#[cfg_attr(
    target_family = "wasm",
    expect(dead_code, reason = "used by native OSR unit tests")
)]
pub(crate) async fn execute_fast_osr(
    function: &Arc<FastFunction>,
    raw_locals: &[u64],
    rooted_refs: &[GcObject],
    gc: &Arc<GarbageCollector>,
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
) -> Result<Option<Value>> {
    match execute_fast_osr_outcome(function, raw_locals, rooted_refs, gc, vm, thread).await {
        FastOsrOutcome::Completed(res) => res,
        #[cfg(target_family = "wasm")]
        FastOsrOutcome::CoopResume {
            frames,
            initial_error,
        } => {
            thread
                .execute_deopt_frames_with_error(frames, true, initial_error)
                .await
        }
    }
}

/// Executes an OSR-compiled [`FastFunction`], returning cooperative-yield frames to the enclosing
/// `run_interpreter` loop on `wasm32` so repeated OSR re-entries stay O(1) in async stack depth.
#[expect(
    clippy::too_many_lines,
    reason = "top-level OSR entry marshalling TLAB sync, rooted locals, and exception unwind"
)]
pub(crate) async fn execute_fast_osr_outcome(
    function: &Arc<FastFunction>,
    raw_locals: &[u64],
    rooted_refs: &[GcObject],
    gc: &Arc<GarbageCollector>,
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
) -> FastOsrOutcome {
    let Some(gc_ctx) = thread.gc_context() else {
        return FastOsrOutcome::Completed(Err(InternalError(
            "fast JIT OSR execution requires an attached ExecutionContext".to_owned(),
        )));
    };

    let object_array_type_id = match vm.cached_object_array_type_id() {
        0 => {
            if let Ok(obj_arr_class) = thread.class("[Ljava/lang/Object;").await
                && let Ok(tid) = obj_arr_class.gc_type_id(gc)
            {
                vm.set_cached_object_array_type_id(tid);
                tid
            } else {
                0
            }
        }
        tid => tid,
    };

    refresh_vector_type_ids(vm, gc).await;
    let vector_tids = std::ptr::from_ref(vm.vector_type_ids());

    let (arena_base, arena_end) = gc.arena_address_range();
    let arena_len = arena_end.saturating_sub(arena_base);
    let card_table_bias = gc.arena_card_table_bias();
    let satb_active = gc.satb_active_flag_ptr().cast::<u8>();
    let safepoint_flag = gc_ctx.safepoint_flag_ptr().cast::<u8>();

    let (cursor, limit, alloc_mark_word) = gc_ctx.jit_tlab_sync_in();
    let prev_shadow_frame_top = gc_ctx.shadow_frame_top();
    let mut vm_ctx = FastVmContext {
        gc,
        gc_ctx,
        vm,
        thread,
        entry_shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception_root: None,
        pending_host_error: None,
        #[cfg(target_family = "wasm")]
        coop_frames: Vec::new(),
        #[cfg(target_family = "wasm")]
        pending_coop_future: None,
    };
    #[cfg(target_family = "wasm")]
    wasm_rt::begin_thread_slice(thread.id());
    #[cfg(target_family = "wasm")]
    let mut wasm_stack = wasm_rt::WasmJitStackGuard::acquire();
    #[cfg(target_family = "wasm")]
    let initial_jit_stack_ptr = wasm_stack.as_mut_ptr();
    #[cfg(not(target_family = "wasm"))]
    let initial_jit_stack_ptr = std::ptr::null_mut();
    #[cfg(target_family = "wasm")]
    let initial_coop_budget = wasm_rt::COOP_BUDGET_REFILL;
    #[cfg(not(target_family = "wasm"))]
    let initial_coop_budget = 0;

    let mut jit_ctx = FastJitContext {
        tlab_cursor: cursor,
        tlab_limit: limit,
        tlab_span_start: cursor,
        alloc_mark_word,
        local_alloc_objects: 0,
        safepoint_flag,
        satb_active,
        card_table_bias,
        arena_base,
        arena_len,
        shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception: 0,
        vm_ctx: (&raw mut vm_ctx).cast::<u8>(),
        object_array_type_id,
        call_depth: 0,
        vector_tids,
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
        jit_stack_ptr: initial_jit_stack_ptr,
        coop_budget: initial_coop_budget,
        coop_yield_pending: 0,
    };

    let entry_monitor_checkpoint = thread.explicit_monitors_checkpoint();

    let raw_ret = {
        struct SyncOutGuard<'a, 'b> {
            jit_ctx: &'a mut FastJitContext,
            gc_ctx: &'b ExecutionContext,
            prev_shadow_frame_top: *const ShadowFrame,
        }
        impl Drop for SyncOutGuard<'_, '_> {
            fn drop(&mut self) {
                if self.jit_ctx.thin_lock_obj != 0 {
                    // SAFETY: `vm_ctx` lives on `execute_fast_osr`'s stack until after `SyncOutGuard` drops.
                    let vm_ctx = unsafe { &*self.jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    monitor::inflate_current_thread_thin_lock(self.jit_ctx, vm_ctx);
                }
                self.gc_ctx.jit_tlab_sync_out(
                    self.jit_ctx.tlab_cursor,
                    self.jit_ctx.tlab_span_start,
                    self.jit_ctx.local_alloc_objects,
                    self.prev_shadow_frame_top,
                );
            }
        }
        let guard = SyncOutGuard {
            jit_ctx: &mut jit_ctx,
            gc_ctx,
            prev_shadow_frame_top,
        };
        let ctx_ptr: *mut FastJitContext = guard.jit_ctx;
        let locals_ptr = raw_locals.as_ptr();
        with_fast_jit_stack(|| {
            // SAFETY: `ctx_ptr` is initialized, `rooted_refs` keep all live object locals rooted
            // across entry, and `guard` flushes TLAB state back into `gc_ctx` on return.
            unsafe { function.call_osr(ctx_ptr, locals_ptr) }
        })
    };
    #[cfg(target_family = "wasm")]
    drop(wasm_stack);
    let _ = rooted_refs;

    let return_val = if jit_ctx.pending_exception == 0 {
        decode_return_value(gc, function.return_kind(), raw_ret)
    } else {
        None
    };

    if jit_ctx.pending_exception != 0 {
        #[cfg(target_family = "wasm")]
        if jit_ctx.pending_exception == FastJitContext::COOP_YIELD_SENTINEL {
            let coop_frames = std::mem::take(&mut vm_ctx.coop_frames);
            let pending_fut = vm_ctx.pending_coop_future.take();
            return match prepare_wasm_coop_resume(coop_frames, pending_fut, gc, thread).await {
                WasmCoopResumePlan::Finished(res) => FastOsrOutcome::Completed(res),
                WasmCoopResumePlan::ResumeFrames {
                    frames,
                    initial_error,
                } => FastOsrOutcome::CoopResume {
                    frames,
                    initial_error,
                },
            };
        }
        if let Some(host_err) = vm_ctx.pending_host_error.take() {
            thread.cancel_explicit_monitors_since(entry_monitor_checkpoint);
            return FastOsrOutcome::Completed(Err(host_err));
        }
        if let Some(exc_obj) = vm_ctx.pending_exception_root.take() {
            return FastOsrOutcome::Completed(Err(crate::Error::Throwable(Value::Object(Some(
                exc_obj,
            )))));
        }
        let ptr_addr = jit_ctx.pending_exception as usize;
        let ptr = ptr_addr as *mut ObjectHeader;
        if ptr_addr >= align_of::<ObjectHeader>()
            && ptr_addr.is_multiple_of(align_of::<ObjectHeader>())
            && let Some(exc_obj) = GcObject::from_heap_ref_rooted(gc, HeapRef(ptr))
        {
            return FastOsrOutcome::Completed(Err(crate::Error::Throwable(Value::Object(Some(
                exc_obj,
            )))));
        }
        return FastOsrOutcome::Completed(Err(InternalError(
            "fast JIT OSR threw an unrooted exception".to_owned(),
        )));
    }

    FastOsrOutcome::Completed(Ok(return_val))
}

fn encode_value(val: &Value, kind: FastValueKind) -> Result<u64> {
    match (kind, val) {
        (FastValueKind::Int, Value::Int(v)) => Ok(i64::from(*v) as u64),
        (FastValueKind::Long, Value::Long(v)) => Ok(*v as u64),
        (FastValueKind::Float, Value::Float(v)) => Ok(u64::from(v.to_bits())),
        (FastValueKind::Double, Value::Double(v)) => Ok(v.to_bits()),
        (FastValueKind::Object, Value::Object(None)) => Ok(0),
        (FastValueKind::Object, Value::Object(Some(obj))) => Ok(obj.header_ptr() as usize as u64),
        _ => Err(InternalError(format!(
            "fast JIT argument type mismatch: expected {kind:?}, got {val:?}"
        ))),
    }
}

fn decode_return_value(gc: &Arc<GarbageCollector>, kind: FastValueKind, raw: u64) -> Option<Value> {
    match kind {
        FastValueKind::Void => None,
        FastValueKind::Int => Some(Value::Int(raw as i32)),
        FastValueKind::Long => Some(Value::Long(raw as i64)),
        FastValueKind::Float => Some(Value::Float(f32::from_bits(raw as u32))),
        FastValueKind::Double => Some(Value::Double(f64::from_bits(raw))),
        FastValueKind::Object => {
            let ptr = raw as usize as *mut ObjectHeader;
            Some(Value::Object(GcObject::from_heap_ref_rooted(
                gc,
                HeapRef(ptr),
            )))
        }
    }
}

fn encode_opt_value(val: Option<Value>, kind: Option<&FieldType>) -> u64 {
    match (kind, val) {
        (Some(FieldType::Base(BaseType::Long)), Some(Value::Long(v))) => v as u64,
        (Some(FieldType::Base(BaseType::Double)), Some(Value::Double(v))) => v.to_bits(),
        (Some(FieldType::Base(BaseType::Float)), Some(Value::Float(v))) => u64::from(v.to_bits()),
        (Some(FieldType::Base(_)), Some(Value::Int(v))) => i64::from(v) as u64,
        (Some(FieldType::Object(_) | FieldType::Array(_)), Some(Value::Object(Some(obj)))) => {
            obj.header_ptr() as usize as u64
        }
        _ => 0,
    }
}

#[inline]
unsafe fn ctx_and_vm<'a>(
    ctx: *mut FastJitContext,
) -> (&'a mut FastJitContext, &'a mut FastVmContext<'a>) {
    // SAFETY: JIT passes a valid pinned `*mut FastJitContext` whose `vm_ctx` points to the live
    // `FastVmContext` on the stack of `execute_fast`.
    let jit_ctx = unsafe { &mut *ctx };
    // SAFETY: `vm_ctx` is initialized in `execute_fast` and outlives all native helpers.
    let vm_ctx = unsafe { &mut *jit_ctx.vm_ctx.cast::<FastVmContext<'a>>() };
    (jit_ctx, vm_ctx)
}

#[inline]
fn tlab_sync_out(jit_ctx: &mut FastJitContext, vm_ctx: &FastVmContext<'_>) {
    vm_ctx.gc_ctx.jit_tlab_sync_out(
        jit_ctx.tlab_cursor,
        jit_ctx.tlab_span_start,
        jit_ctx.local_alloc_objects,
        jit_ctx.shadow_frame_top.cast(),
    );
    jit_ctx.tlab_span_start = jit_ctx.tlab_cursor;
    jit_ctx.local_alloc_objects = 0;
}

#[inline]
fn tlab_sync_in(jit_ctx: &mut FastJitContext, vm_ctx: &FastVmContext<'_>) {
    let (cur, lim, mw) = vm_ctx.gc_ctx.jit_tlab_sync_in();
    jit_ctx.tlab_cursor = cur;
    jit_ctx.tlab_limit = lim;
    jit_ctx.tlab_span_start = cur;
    jit_ctx.alloc_mark_word = mw;
    jit_ctx.local_alloc_objects = 0;
}

/// Minimum remaining native stack required before entering or re-entering compiled fast-JIT code
/// or bridging into async slow-path resolution/compilation from an active JIT frame.
///
/// Sized above the maximum bounded direct-JIT recursion footprint (`MAX_FAST_CALL_DEPTH = 1536`
/// with frame-weighted depth costs) so Windows' 1 MiB main-thread and 2 MiB worker-thread stacks
/// transparently grow to a fresh 6 MiB fiber segment rather than hitting `STATUS_STACK_OVERFLOW`.
#[cfg(not(target_family = "wasm"))]
const FAST_JIT_RED_ZONE: usize = 3 * 1024 * 1024 + 512 * 1024;
#[cfg(not(target_family = "wasm"))]
const FAST_JIT_STACK_BYTES: usize = 6 * 1024 * 1024;

#[cfg(not(target_family = "wasm"))]
#[inline]
pub(super) fn with_fast_jit_stack<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(FAST_JIT_RED_ZONE, FAST_JIT_STACK_BYTES, f)
}

#[cfg(target_family = "wasm")]
#[inline]
pub(super) fn with_fast_jit_stack<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Runs an async VM slow-path future synchronously on non-wasm targets.
#[cfg(not(target_family = "wasm"))]
fn run_async_gc_safe<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
) -> Result<T>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
{
    run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false)
}

/// Runs an async VM slow-path future synchronously on `wasm32` (for non-blocking helpers such as
/// exception construction or catch-type resolution).
#[cfg(target_family = "wasm")]
fn run_async_gc_safe<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
) -> Result<T>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
{
    // Drive synchronously with unconstrained polling + immediate re-wakes (these internal
    // helpers never wait on user sleeps or contended monitors).
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, true) {
        WasmPollSync::Ready(res) => res,
        WasmPollSync::Pending(_) => Err(InternalError(
            "synchronous fast JIT helper unexpectedly suspended on wasm32".to_owned(),
        )),
    }
}

/// Runs an async slow-path future with `wasm32` cooperative suspension support: on native targets,
/// runs synchronously via `block_in_place` + `Handle::block_on`.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
fn run_async_gc_safe_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    _map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
    M: FnOnce(T) -> Option<Value>,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false))
}

/// Variant of [`run_async_gc_safe_coop`] for synchronized method entry prologues where the
/// resumed frame must begin execution at BCI `0` rather than advancing past instruction `0`.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
fn run_async_gc_safe_coop_prologue<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false))
}

/// Variant of [`run_async_gc_safe_coop`] for synchronized method entry prologues where the
/// resumed frame must begin execution at BCI `0` rather than advancing past instruction `0`.
#[cfg(target_family = "wasm")]
fn run_async_gc_safe_coop_prologue<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let _ = pinned.await?;
                Ok(CoopResume::AtCurrentPc)
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

/// Runs an async slow-path future with `wasm32` cooperative suspension support: if the future
/// cannot complete synchronously, stashes it into `vm_ctx.pending_coop_future` mapped through
/// `map_on_coop` to produce the JVM operand-stack value on resume, sets `COOP_YIELD_SENTINEL`,
/// and returns `None`.
#[cfg(target_family = "wasm")]
fn run_async_gc_safe_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
    M: FnOnce(T) -> Option<Value> + 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let res = pinned.await?;
                Ok(CoopResume::AdvancePc(map_on_coop(res)))
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

/// Variant of [`run_async_gc_safe_coop`] for deoptimization traps (`exclude_top_frame = true`).
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
fn run_async_gc_safe_deopt_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    _map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
    M: FnOnce(T) -> Option<Value>,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, true))
}

/// Variant of [`run_async_gc_safe_coop`] for deoptimization traps (`exclude_top_frame = true`).
#[cfg(target_family = "wasm")]
fn run_async_gc_safe_deopt_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
    M: FnOnce(T) -> Option<Value> + 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, true, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let res = pinned.await?;
                Ok(CoopResume::AdvancePc(map_on_coop(res)))
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

/// Variant of [`run_async_gc_safe_coop`] whose cooperative completion runs an async finisher
/// (used by `invoke_slow` / `invokedynamic_slow` / `alloc_slow` when `<clinit>` or BSM suspends).
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
fn run_async_gc_safe_coop_then<F, T, M, MF>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    _finish_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
    M: FnOnce(T) -> MF,
    MF: Future<Output = Result<Option<Value>>>,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false))
}

/// Variant of [`run_async_gc_safe_coop`] whose cooperative completion runs an async finisher
/// (used by `invoke_slow` / `invokedynamic_slow` / `alloc_slow` when `<clinit>` or BSM suspends).
#[cfg(target_family = "wasm")]
fn run_async_gc_safe_coop_then<F, T, M, MF>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    finish_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
    M: FnOnce(T) -> MF + 'static,
    MF: Future<Output = Result<Option<Value>>> + 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let out = pinned.await?;
                Ok(CoopResume::AdvancePc(finish_on_coop(out).await?))
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

#[cfg(target_family = "wasm")]
enum WasmPollSync<T> {
    Ready(Result<T>),
    Pending(std::pin::Pin<Box<dyn Future<Output = Result<T>> + 'static>>),
}

#[cfg(target_family = "wasm")]
fn poll_wasm_future_sync<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
    exclude_top_frame: bool,
    ignore_deadline: bool,
) -> WasmPollSync<T>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
{
    use std::task::{Context, Poll};

    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
    let exit_state = vm_ctx.vm.cached_exit_state().cloned();
    let thread_id = vm_ctx.thread.id();
    if let Some(state) = &exit_state
        && state.is_shutting_down_for(thread_id)
    {
        return WasmPollSync::Ready(Err(crate::Error::Exit(state.exit_code().unwrap_or(0))));
    }

    let stack_sync = OwnedFastStackSyncGuard::enter(jit_ctx, vm_ctx, exclude_top_frame);
    tlab_sync_out(jit_ctx, vm_ctx);

    // Wrap the entire `async move` block (including `tokio::select!`) in `coop::unconstrained` so
    // `tokio::select!`'s own cooperative budget check never returns spurious `Poll::Pending` when
    // the enclosing Tokio task entered Fast-JIT with an exhausted coop budget.
    let mut wrapped: std::pin::Pin<Box<dyn Future<Output = Result<T>> + 'static>> =
        Box::pin(tokio::task::coop::unconstrained(async move {
            let _sync = stack_sync;
            if let Some(state) = exit_state {
                tokio::select! {
                    biased;
                    () = state.notified_shutdown_for(thread_id) => {
                        Err(crate::Error::Exit(state.exit_code().unwrap_or(0)))
                    }
                    res = future => res,
                }
            } else {
                future.await
            }
        }));

    let suppress = ignore_deadline || wasm_rt::is_coop_yield_suppressed();
    let _suppress_coop = ignore_deadline.then(wasm_rt::SuppressCoopYieldGuard::enter);
    let flag = wasm_rt::RewakeFlag::new();
    let waker = flag.into_waker();
    let mut cx = Context::from_waker(&waker);
    let max_rewakes: usize = if suppress { 1024 } else { 32 };
    let mut deferred_polls: usize = 0;
    let mut outcome: Option<Result<T>> = None;
    for attempt in 0..=max_rewakes {
        let _ = flag.take();
        match wrapped.as_mut().poll(&mut cx) {
            Poll::Ready(res) => {
                outcome = Some(res);
                break;
            }
            Poll::Pending => {
                let rewake = flag.take();
                if rewake {
                    deferred_polls = 0;
                } else if suppress && deferred_polls < 32 {
                    // Tokio's `yield_now()` defers its waker on the runtime context rather than
                    // invoking `wake_by_ref()` synchronously; step cooperative GC and re-poll so
                    // strictly synchronous helpers (`convert_error_to_throwable`, class loading,
                    // GC allocation recovery) complete without spurious suspension.
                    deferred_polls += 1;
                    vm_ctx.gc.step();
                } else {
                    break;
                }
                if attempt == max_rewakes || (!suppress && wasm_rt::coop_turn_expired()) {
                    break;
                }
            }
        }
    }
    tlab_sync_in(jit_ctx, vm_ctx);
    match outcome {
        Some(res) => WasmPollSync::Ready(res),
        None => WasmPollSync::Pending(wrapped),
    }
}

#[cfg(not(target_family = "wasm"))]
fn run_async_gc_safe_inner<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
    exclude_top_frame: bool,
) -> Result<T>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
{
    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
    let exit_state = vm_ctx.vm.cached_exit_state().cloned();
    let thread_id = vm_ctx.thread.id();
    if let Some(state) = &exit_state
        && state.is_shutting_down_for(thread_id)
    {
        return Err(crate::Error::Exit(state.exit_code().unwrap_or(0)));
    }
    let _stack_sync = if exclude_top_frame {
        FastStackSyncGuard::enter_excluding_top(jit_ctx, vm_ctx)
    } else {
        FastStackSyncGuard::enter(jit_ctx, vm_ctx)
    };
    tlab_sync_out(jit_ctx, vm_ctx);
    let gc_ctx = vm_ctx.gc_ctx;
    let out = gc_ctx.detach_while(|| {
        tokio::task::block_in_place(|| {
            with_fast_jit_stack(|| {
                Handle::current().block_on(gc_ctx.scope(async move {
                    if let Some(state) = exit_state {
                        tokio::select! {
                            biased;
                            () = state.notified_shutdown_for(thread_id) => {
                                Err(crate::Error::Exit(state.exit_code().unwrap_or(0)))
                            }
                            res = future => res,
                        }
                    } else {
                        future.await
                    }
                }))
            })
        })
    });
    tlab_sync_in(jit_ctx, vm_ctx);
    out
}

/// Retains both the declaring `Class` and the exact `ClassFile` version compiled into a
/// `FastFunction` (or an inlined callee) so slow-path constant-pool resolution stays EMCP-safe
/// even if the class is concurrently redefined while an older compiled frame is on stack.
#[derive(Debug)]
pub(crate) struct CompiledClassOwner {
    pub(crate) class: Arc<Class>,
    pub(crate) class_file: Arc<ristretto_classfile::ClassFile<'static>>,
}

/// Reconstructs a cloned `Arc<CompiledClassOwner>` from a pinned `class_ptr` retained in `FastIcTable`.
#[inline]
unsafe fn arc_owner_from_ptr(class_ptr: *const u8) -> Arc<CompiledClassOwner> {
    let raw = class_ptr.cast::<CompiledClassOwner>();
    // SAFETY: `class_ptr` came from `Arc::as_ptr(&owner)` and is kept alive by `FastIcTable`.
    unsafe {
        Arc::increment_strong_count(raw);
        Arc::from_raw(raw)
    }
}

/// Reconstructs a cloned `Arc<Method>` from a pinned `method_ptr` retained in `FastIcTable`.
#[inline]
unsafe fn arc_method_from_ptr(method_ptr: usize) -> Arc<ristretto_classloader::Method> {
    let raw = method_ptr as *const ristretto_classloader::Method;
    // SAFETY: `method_ptr` came from `Arc::as_ptr(&method)` and is kept alive by `FastIcTable`.
    unsafe {
        Arc::increment_strong_count(raw);
        Arc::from_raw(raw)
    }
}

fn guard_ffi<R: Default>(
    ctx: *mut FastJitContext,
    name: &'static str,
    f: impl FnOnce() -> R + std::panic::UnwindSafe,
) -> R {
    if let Ok(v) = std::panic::catch_unwind(f) {
        v
    } else {
        tracing::error!("panic caught at fast JIT FFI boundary: {name}");
        if !ctx.is_null() {
            // Force immediate unwind out of native code so loops never spin on a panicked runtime.
            // SAFETY: `ctx` is non-null and points to the live `FastJitContext` from `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
            vm_ctx.pending_exception_root = None;
            vm_ctx.pending_host_error = Some(InternalError(format!(
                "panic caught at fast JIT FFI boundary: {name}"
            )));
        }
        R::default()
    }
}

// ---------------------------------------------------------------------------
// Core Runtime `extern "C"` Helpers
// ---------------------------------------------------------------------------

/// Temporarily roots the current thread's active thin-locked monitor object (if any) across
/// synchronous GC safepoint polls or slow-path allocations so unstructured `monitorenter` blocks
/// that overwrite their Java local never allow the locked object to be collected.
#[inline]
pub(super) fn root_thin_lock(
    jit_ctx: &FastJitContext,
    gc: &Arc<GarbageCollector>,
) -> Option<GcObject> {
    (jit_ctx.thin_lock_obj != 0).then(|| {
        GcObject::from_live_header_rooted(gc, jit_ctx.thin_lock_obj as usize as *mut ObjectHeader)
    })
}

extern "C" fn jit_fast_safepoint_poll(ctx: *mut FastJitContext) {
    guard_ffi(
        ctx,
        "jit_fast_safepoint_poll",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            #[cfg(target_family = "wasm")]
            {
                jit_ctx.coop_budget = wasm_rt::COOP_BUDGET_REFILL;
                if wasm_rt::should_yield_on_safepoint() {
                    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
                    tlab_sync_out(jit_ctx, vm_ctx);
                    tlab_sync_in(jit_ctx, vm_ctx);
                    jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
                    return;
                }
            }
            let _thin_lock_root = root_thin_lock(jit_ctx, vm_ctx.gc);
            let (cur, lim, mw) = vm_ctx.gc_ctx.jit_poll_safepoint(
                jit_ctx.tlab_cursor,
                jit_ctx.tlab_span_start,
                jit_ctx.local_alloc_objects,
                jit_ctx.shadow_frame_top.cast(),
            );
            jit_ctx.tlab_cursor = cur;
            jit_ctx.tlab_limit = lim;
            jit_ctx.tlab_span_start = cur;
            jit_ctx.alloc_mark_word = mw;
            jit_ctx.local_alloc_objects = 0;

            // Inspect up to 8 active JIT frames on the stack for megamorphic profile readiness
            // (and safepoint-sampled Tier-2 promotion on wasm32), plus any registered loop-free
            // leaf re-optimization candidates. Bounded and lock-free unless a trigger fired.
            if let Some(compiler) = vm_ctx.vm.compiler() {
                let mut cur_sf = jit_ctx.shadow_frame_top;
                let mut depth = 0usize;
                let mut promoted_on_wasm = false;
                while !cur_sf.is_null() && cur_sf != vm_ctx.entry_shadow_frame_top && depth < 8 {
                    // SAFETY: every node between `shadow_frame_top` and `entry_shadow_frame_top`
                    // is a live stack-allocated `FastShadowFrame` on this thread's JIT stack.
                    let sf = unsafe { &*cur_sf.cast::<FastShadowFrame>() };
                    if sf.class_ptr != 0 && sf.method_ptr != 0 && sf.ic_table_ptr != 0 {
                        // SAFETY: `ic_table_ptr` points to the active function's `FastIcTable`.
                        let ic_table = unsafe {
                            &*(sf.ic_table_ptr as *const ristretto_jit::fast::FastIcTable)
                        };
                        let mega_ready = ic_table.take_mega_profile_ready();
                        let wasm_pic_ready = cfg!(target_family = "wasm")
                            && ic_table.has_populated_pic_sites()
                            && ic_table.try_claim_safepoint_tier2_check();
                        if mega_ready || wasm_pic_ready {
                            // SAFETY: `class_ptr` and `method_ptr` are retained in `ic_table.owners`.
                            let owner = unsafe { arc_owner_from_ptr(sf.class_ptr as *const u8) };
                            // SAFETY: retained in `ic_table.owners`.
                            let method = unsafe { arc_method_from_ptr(sf.method_ptr) };
                            compiler.maybe_enqueue_tier2_from_ic(vm_ctx.vm, &owner.class, &method);
                            // On single-threaded wasm32 Tier-2 compiles synchronously; limit to
                            // one promotion per safepoint poll to keep turn latency bounded.
                            if cfg!(target_family = "wasm") {
                                promoted_on_wasm = true;
                                break;
                            }
                        }
                    }
                    cur_sf = sf.prev;
                    depth += 1;
                }
                if !promoted_on_wasm {
                    compiler.poll_reopt_candidates(vm_ctx.vm);
                }
            }
        }),
    );
}

extern "C" fn jit_fast_satb_barrier(ctx: *mut FastJitContext, old_ref: i64) {
    guard_ffi(
        ctx,
        "jit_fast_satb_barrier",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (_, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let ptr = old_ref as usize as *mut ObjectHeader;
            vm_ctx.gc.record_satb_old_ref(ptr);
        }),
    );
}

extern "C" fn jit_fast_card_mark_slow(ctx: *mut FastJitContext, owner: i64, slot_addr: i64) {
    guard_ffi(
        ctx,
        "jit_fast_card_mark_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (_, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let owner_ptr = owner as usize as *mut ObjectHeader;
            // SAFETY: `owner_ptr` is a live flat heap object header passed by the attached mutator.
            unsafe {
                vm_ctx
                    .gc
                    .mark_slot_card_dirty(owner_ptr, slot_addr as usize);
            }
        }),
    );
}

pub(crate) fn flat_kind_to_fast(kind: FlatFieldKind) -> FastFieldKind {
    match kind {
        FlatFieldKind::Boolean => FastFieldKind::Boolean,
        FlatFieldKind::Byte => FastFieldKind::Byte,
        FlatFieldKind::Char => FastFieldKind::Char,
        FlatFieldKind::Short => FastFieldKind::Short,
        FlatFieldKind::Int => FastFieldKind::Int,
        FlatFieldKind::Long => FastFieldKind::Long,
        FlatFieldKind::Float => FastFieldKind::Float,
        FlatFieldKind::Double => FastFieldKind::Double,
        FlatFieldKind::Reference => FastFieldKind::Reference,
    }
}

fn decode_field_bits(gc: &Arc<GarbageCollector>, ft: &FieldType, bits: i64) -> Value {
    match ft {
        FieldType::Base(BaseType::Long) => Value::Long(bits),
        FieldType::Base(BaseType::Double) => Value::Double(f64::from_bits(bits as u64)),
        FieldType::Base(BaseType::Float) => Value::Float(f32::from_bits(bits as u32)),
        FieldType::Base(_) => Value::Int(bits as i32),
        FieldType::Object(_) | FieldType::Array(_) => Value::Object(
            GcObject::from_heap_ref_rooted(gc, HeapRef(bits as usize as *mut ObjectHeader)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_classloader::{ClassLoader, ClassPath};
    use ristretto_jit::fast::InlineFrameEntry;

    #[tokio::test]
    async fn test_visit_fast_jit_shadow_frames_visits_unloadable_owners_and_inlines() -> Result<()>
    {
        let gc = GarbageCollector::new();
        let custom_loader = ClassLoader::new_custom("jit_unload", ClassPath::new(Vec::new()));
        let loader_obj = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        custom_loader.set_object(Some(loader_obj)).await;

        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("JitUnloadable")?;
        let cf = ClassFile {
            constant_pool: pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            ..Default::default()
        };
        let class = Class::from(Some(Arc::downgrade(&custom_loader)), cf.clone())?;
        let mirror = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        class.set_object(Some(mirror))?;

        let owner = Arc::new(CompiledClassOwner {
            class: Arc::clone(&class),
            class_file: Arc::new(cf),
        });
        let owner_ptr = Arc::as_ptr(&owner) as usize;

        // Include one valid inline frame (id=1 -> parent=99 which exercises the out-of-range break).
        let ic_table = Arc::new(ristretto_jit::fast::FastIcTable::new(
            0,
            0,
            0,
            0,
            0,
            0,
            vec![InlineFrameEntry {
                parent: 99,
                caller_bci: 0,
                class_ptr: owner_ptr,
                method_ptr: 0,
            }],
        ));
        let shadow = FastShadowFrame {
            prev: std::ptr::null(),
            count: 0,
            slots: std::ptr::null_mut(),
            class_ptr: owner_ptr,
            method_ptr: 0,
            ic_table_ptr: Arc::as_ptr(&ic_table) as usize,
            current_bci: 0,
            inline_frame_id: 1,
        };

        let mut visited = Vec::new();
        visit_fast_shadow_frame_class_mirrors(
            std::ptr::from_ref(&shadow).cast::<ShadowFrame>(),
            &mut |hdr| {
                visited.push(hdr);
            },
        );
        // Visits both mirror and loader header from outer frame AND inline frame.
        assert!(visited.len() >= 4);
        Ok(())
    }
}
