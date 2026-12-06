//! `#[repr(C)]` ABI contract shared between Cranelift-generated fast flat-heap code
//! and the Ristretto VM runtime (`ristretto_vm`).

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "small #[repr(C)] struct field offsets always fit in i32/u32"
)]

use crate::fast::arena::SharedJitArena;
use std::any::Any;
use std::fmt::{Debug, Formatter};
use std::mem::offset_of;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum native call depth for fast JIT-to-JIT calls before throwing `StackOverflowError`.
pub const MAX_FAST_CALL_DEPTH: u32 = 512;

/// Maximum logical parameter count (including receiver) passed directly in CPU registers.
pub const MAX_REG_ARGS: usize = 4;

/// Discriminant for JVM value representations carried across the fast native ABI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
}

impl FastJitContext {
    /// Sentinel value stored in [`Self::pending_exception`] when a non-Java host error (such as
    /// `System.exit` or runtime shutdown) must unwind straight out of JIT frames without being
    /// intercepted by Java `catch` or `finally` (`catch_type == 0`) handlers.
    pub const HOST_ERROR_SENTINEL: u64 = 1;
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

/// Inline cache slot for `checkcast` and `instanceof`.
///
/// `state`:
/// - `0` = unresolved
/// - `1` = concrete class / reference array (`header.type_id == target_type_id` guarantees match)
/// - `2` = `java/lang/Object` (matches every non-null reference)
/// - `3` = primitive array (`header.type_id == target_type_id` is exact iff)
/// - `4` = final non-array class (`header.type_id == target_type_id` is exact iff)
#[repr(C)]
#[derive(Debug, Default)]
pub struct TypeCheckIc {
    pub state: AtomicU32,
    pub target_type_id: AtomicU32,
}

impl TypeCheckIc {
    pub const UNRESOLVED: u32 = 0;
    pub const EXACT_MATCH_ONLY: u32 = 1;
    pub const ANY_OBJECT: u32 = 2;
    pub const EXACT_IFF_PRIM_ARRAY: u32 = 3;
    pub const EXACT_IFF_FINAL: u32 = 4;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const TARGET_TYPE_ID_OFFSET: i32 = offset_of!(Self, target_type_id) as i32;
}

/// Inline cache slot for `invokestatic`, `invokespecial`, `invokevirtual`, `invokeinterface`.
///
/// `state`:
/// - `0` = unresolved
/// - `1` = direct static/special `FastFunction` target (`fn_ptr`)
/// - `2` = monomorphic virtual/interface `FastFunction` guarded by `expected_type_id`
/// - `3` = `java/lang/Object.<init>()V` no-op
/// - `4` = slow VM dispatch fallback
/// - `5` = populating (claimed via CAS by one thread while publishing target fields)
/// - `6` = inlined (embedded bytecode fast path valid until invalidated)
/// - `7` = populating invalidated (slot was invalidated while a writer held `POPULATING`;
///   the writer still owns exclusive write access and will restore `UNRESOLVED` instead of
///   publishing its stale target)
#[repr(C)]
#[derive(Debug, Default)]
pub struct CallIc {
    pub state: AtomicU32,
    pub expected_type_id: AtomicU32,
    pub fn_ptr: AtomicUsize,
}

impl CallIc {
    pub const UNRESOLVED: u32 = 0;
    pub const DIRECT_FAST: u32 = 1;
    pub const MONOMORPHIC_FAST: u32 = 2;
    pub const NOOP_INIT: u32 = 3;
    pub const SLOW_ONLY: u32 = 4;
    pub const POPULATING: u32 = 5;
    /// The compiled caller can enter the embedded bytecode until its call sites are invalidated.
    pub const INLINED: u32 = 6;
    /// Set by [`FastIcTable::reset_calls`] when invalidating a slot currently in [`Self::POPULATING`].
    pub const POPULATING_INVALIDATED: u32 = 7;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const EXPECTED_TYPE_ID_OFFSET: i32 = offset_of!(Self, expected_type_id) as i32;
    pub const FN_PTR_OFFSET: i32 = offset_of!(Self, fn_ptr) as i32;
}

/// Target state committed to a [`CallIc`] slot via [`FastIcTable::try_populate_call`] or
/// [`CallIcPopulateGuard::commit`].
pub enum CallIcTarget {
    /// Static or special direct fast-JIT call target.
    DirectFast {
        fn_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
    },
    /// Monomorphic virtual or interface fast-JIT call guarded by `expected_type_id`.
    MonomorphicFast {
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
            Self::MonomorphicFast {
                expected_type_id,
                fn_ptr,
                ..
            } => f
                .debug_struct("MonomorphicFast")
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
/// Guarantees that the slot is never left wedged in [`CallIc::POPULATING`] on panic or early
/// return, and that [`Self::commit`] refuses to publish a stale target if
/// [`FastIcTable::reset_calls`] invalidated the slot concurrently.
#[derive(Debug)]
pub struct CallIcPopulateGuard<'a> {
    table: &'a FastIcTable,
    ic: &'a CallIc,
    committed: bool,
}

impl CallIcPopulateGuard<'_> {
    /// Writes target metadata and atomically transitions the slot from [`CallIc::POPULATING`]
    /// to the resolved state.
    ///
    /// Returns `true` if the target was published, or `false` if a concurrent
    /// [`FastIcTable::reset_calls`] invalidated the slot (in which case the slot is restored to
    /// [`CallIc::UNRESOLVED`]).
    #[must_use]
    pub fn commit(mut self, target: CallIcTarget) -> bool {
        let next_state = match target {
            CallIcTarget::DirectFast { fn_ptr, owner } => {
                self.table.retain_owner(owner);
                self.ic.fn_ptr.store(fn_ptr, Ordering::Relaxed);
                CallIc::DIRECT_FAST
            }
            CallIcTarget::MonomorphicFast {
                expected_type_id,
                fn_ptr,
                owner,
            } => {
                self.table.retain_owner(owner);
                self.ic
                    .expected_type_id
                    .store(expected_type_id, Ordering::Relaxed);
                self.ic.fn_ptr.store(fn_ptr, Ordering::Relaxed);
                CallIc::MONOMORPHIC_FAST
            }
            CallIcTarget::NoopInit => CallIc::NOOP_INIT,
            CallIcTarget::SlowOnly => CallIc::SLOW_ONLY,
        };
        let committed = self
            .ic
            .state
            .compare_exchange(
                CallIc::POPULATING,
                next_state,
                Ordering::SeqCst,
                Ordering::Acquire,
            )
            .is_ok();
        if committed {
            self.committed = true;
        }
        // If `compare_exchange` failed, `reset_calls()` transitioned `POPULATING` to
        // `POPULATING_INVALIDATED`; dropping `self` with `committed == false` restores
        // `CallIc::UNRESOLVED`.
        committed
    }
}

impl Drop for CallIcPopulateGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.ic.state.store(CallIc::UNRESOLVED, Ordering::Release);
        }
    }
}

/// Call-kind discriminant passed to `jit_fast_invoke_slow`.
pub const FAST_INVOKE_STATIC: u32 = 0;
pub const FAST_INVOKE_SPECIAL: u32 = 1;
pub const FAST_INVOKE_VIRTUAL: u32 = 2;
pub const FAST_INVOKE_INTERFACE: u32 = 3;

/// Pinned inline-cache storage owned by a single [`FastFunction`].
pub struct FastIcTable {
    pub allocs: Box<[AllocIc]>,
    pub fields: Box<[FieldIc]>,
    pub statics: Box<[StaticIc]>,
    pub type_checks: Box<[TypeCheckIc]>,
    pub calls: Box<[CallIc]>,
    pub inline_frames: Box<[InlineFrameEntry]>,
    /// Monotonically incremented by [`Self::reset_calls`] to fence off stale pre-invalidation
    /// call resolutions from populating [`CallIc`] slots after class redefinition.
    call_epoch: AtomicU64,
    owners: Mutex<Vec<Arc<dyn Any + Send + Sync>>>,
}

impl Debug for FastIcTable {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastIcTable")
            .field("allocs", &self.allocs.len())
            .field("fields", &self.fields.len())
            .field("statics", &self.statics.len())
            .field("type_checks", &self.type_checks.len())
            .field("calls", &self.calls.len())
            .field("inline_frames", &self.inline_frames.len())
            .finish_non_exhaustive()
    }
}

// SAFETY: All IC slots use atomics and `owners` is protected by a `Mutex`.
unsafe impl Send for FastIcTable {}
// SAFETY: All IC slots use atomics and `owners` is protected by a `Mutex`.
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
            calls: std::iter::repeat_with(CallIc::default)
                .take(call_count)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            inline_frames: inline_frames.into_boxed_slice(),
            call_epoch: AtomicU64::new(0),
            owners: Mutex::new(Vec::new()),
        }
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

    /// Claims exclusive writer access to `ic` if it is currently [`CallIc::UNRESOLVED`] and no
    /// call-site invalidation occurred since `expected_epoch` was captured.
    #[must_use]
    pub fn begin_populate_call<'a>(
        &'a self,
        ic: &'a CallIc,
        expected_epoch: u64,
    ) -> Option<CallIcPopulateGuard<'a>> {
        if self.call_epoch.load(Ordering::SeqCst) != expected_epoch {
            return None;
        }
        ic.state
            .compare_exchange(
                CallIc::UNRESOLVED,
                CallIc::POPULATING,
                Ordering::SeqCst,
                Ordering::Acquire,
            )
            .ok()?;
        let guard = CallIcPopulateGuard {
            table: self,
            ic,
            committed: false,
        };
        if self.call_epoch.load(Ordering::SeqCst) != expected_epoch {
            return None;
        }
        Some(guard)
    }

    /// Atomically populates `ic` with `target` if the slot is [`CallIc::UNRESOLVED`] and no
    /// [`Self::reset_calls`] invalidation occurred since `expected_epoch` was captured.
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

    /// Resets all direct call inline-cache slots back to [`CallIc::UNRESOLVED`] (used after
    /// class redefinition or native-method prefix updates).
    ///
    /// Increments [`Self::call_epoch`] before scanning slots and transitions any slot currently
    /// in [`CallIc::POPULATING`] to [`CallIc::POPULATING_INVALIDATED`] so an in-flight resolver
    /// cannot publish a stale pre-redefinition target after this method returns.
    pub fn reset_calls(&self) {
        self.call_epoch.fetch_add(1, Ordering::SeqCst);
        for ic in &self.calls {
            let mut cur = ic.state.load(Ordering::Acquire);
            loop {
                let target = match cur {
                    CallIc::UNRESOLVED | CallIc::POPULATING_INVALIDATED => break,
                    CallIc::POPULATING => CallIc::POPULATING_INVALIDATED,
                    _ => CallIc::UNRESOLVED,
                };
                match ic.state.compare_exchange_weak(
                    cur,
                    target,
                    Ordering::SeqCst,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => cur = actual,
                }
            }
            // An active caller may already have read DIRECT_FAST. Keep its target alive
            // and callable until a resolver publishes the next target for this slot.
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
    pub const THROW_NPE: &str = "jit_fast_throw_npe";
    pub const THROW_AIOOBE: &str = "jit_fast_throw_aioobe";
    pub const THROW_ARITH: &str = "jit_fast_throw_arith";
    pub const THROW_STACK_OVERFLOW: &str = "jit_fast_throw_stack_overflow";
    pub const ATHROW: &str = "jit_fast_athrow";
    pub const EXCEPTION_MATCHES: &str = "jit_fast_exception_matches";
    pub const TAKE_EXCEPTION: &str = "jit_fast_take_exception";
    pub const NANO_TIME: &str = "jit_fast_nano_time";
    pub const FREM: &str = "__ristretto_frem";
    pub const DREM: &str = "__ristretto_drem";
}

/// Owning handle to a compiled flat-heap fast native function.
#[derive(Clone)]
pub struct FastFunction {
    entry_point: usize,
    code_bytes: usize,
    arg_kinds: Arc<[FastValueKind]>,
    return_kind: FastValueKind,
    ic_table: Arc<FastIcTable>,
    _arena: Arc<SharedJitArena>,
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
    /// Creates a finalized [`FastFunction`] sharing ownership of its [`SharedJitArena`] and pinned
    /// [`FastIcTable`].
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
            arg_kinds: Arc::from(arg_kinds),
            return_kind,
            ic_table,
            _arena: arena,
        }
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

    /// Invokes this compiled function synchronously with raw 64-bit JVM argument cells.
    ///
    /// # Safety
    /// `ctx` must be a properly initialized, attached [`FastJitContext`] and `args` must match
    /// `self.arg_kinds()` with valid live flat `HeapRef`s for object arguments.
    #[inline]
    pub unsafe fn call_raw(&self, ctx: *mut FastJitContext, args: &[u64]) -> u64 {
        debug_assert_eq!(args.len(), self.arg_kinds.len());
        let addr = self.entry_point;
        match args {
            [] => {
                // SAFETY: compiled with 0-arg register signature `(ctx) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx) }
            }
            [a0] => {
                // SAFETY: compiled with 1-arg register signature `(ctx, a0) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0) }
            }
            [a0, a1] => {
                // SAFETY: compiled with 2-arg register signature `(ctx, a0, a1) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1) }
            }
            [a0, a1, a2] => {
                // SAFETY: compiled with 3-arg register signature `(ctx, a0, a1, a2) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64, u64, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1, *a2) }
            }
            [a0, a1, a2, a3] => {
                // SAFETY: compiled with 4-arg register signature `(ctx, a0, a1, a2, a3) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, u64, u64, u64, u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw`'s safety contract for `ctx` and `args`.
                unsafe { f(ctx, *a0, *a1, *a2, *a3) }
            }
            _ => {
                // SAFETY: compiled with wide pointer signature `(ctx, args_ptr) -> u64`.
                let f: unsafe extern "C" fn(*mut FastJitContext, *const u64) -> u64 =
                    unsafe { std::mem::transmute(addr) };
                // SAFETY: caller upholds `call_raw`'s safety contract for `ctx` and `args`,
                // and `args` has at least 5 elements matching the wide ABI pointer contract.
                unsafe { f(ctx, args.as_ptr()) }
            }
        }
    }
}
