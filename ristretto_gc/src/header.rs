//! Uniform 16-byte managed object header and type descriptors for both flat JVM
//! objects/arrays and the Rust `Gc<T>` facade.

use crate::collector::{GarbageCollector, HeapOwner, Trace};
use crate::finalizer::FinalizerFn;
use crate::weak::ReferenceKind;
use portable_atomic::AtomicU64;
use std::any::TypeId;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// Size and alignment of every managed object header (16 bytes).
pub const HEADER_SIZE: usize = 16;
/// Byte offset of `ObjectHeader::mark_word` (8 bytes).
pub const MARK_WORD_OFFSET: usize = 0;
/// Byte offset of `ObjectHeader::type_id` (4 bytes).
pub const TYPE_ID_OFFSET: usize = 8;
/// Byte offset of `ObjectHeader::aux` (4 bytes, array length for arrays).
pub const AUX_OFFSET: usize = 12;
/// Minimum allocation granule (16 bytes).
pub const GRANULE_SIZE: usize = 16;
/// Shift for granule index (`1 << 4 == 16`).
pub const GRANULE_SHIFT: usize = 4;

/// Low 2 bits of `mark_word`: full-cycle mark color (`0` = unmarked, `1` = A, `2` = B).
/// Only flipped on Full cycles so Old objects never suffer stale mark collisions across Young cycles.
pub const FULL_MARK_MASK: u64 = 0b11;
/// Full-cycle color A.
pub const MARK_COLOR_A: u64 = 0b01;
/// Full-cycle color B.
pub const MARK_COLOR_B: u64 = 0b10;
/// Alias for `FULL_MARK_MASK` (retained for compatibility).
pub const MARK_MASK: u64 = FULL_MARK_MASK;
/// Bit 2: object belongs to the old generation.
pub const OLD_BIT: u64 = 1 << 2;
/// Bit 3: object lives in Large Object Space (multi-block arena span or external LOS).
pub const LOS_BIT: u64 = 1 << 3;
/// Bit 4: `0` = flat JVM object/array (`TypeTable`), `1` = Rust `Gc<T>` (`RustTypeTable`).
pub const RUST_KIND_BIT: u64 = 1 << 4;
/// Bit 5: object requires Drop, Finalize, or `HeapOwner` cleanup on sweep.
pub const HAS_DROP_BIT: u64 = 1 << 5;
/// Bit 6: object is a `java.lang.ref.Reference` subclass.
pub const IS_REFERENCE_BIT: u64 = 1 << 6;
/// Bit 7: object has a cold `handle_index` registration to clean up on sweep.
pub const HANDLE_REGISTERED_BIT: u64 = 1 << 7;
/// Bit 8: flat `java.lang.ref.Reference` owner has already been enqueued to `pending_refs`.
pub const REF_ENQUEUED_BIT: u64 = 1 << 8;
/// Bit 9: flat `java.lang.ref.Reference` referent has been cleared.
pub const REF_CLEARED_BIT: u64 = 1 << 9;
/// Bit 9 (when `EXTERNAL_LOS_BIT` is set): external LOS object's card is already dirty.
///
/// Large external allocations are never `java.lang.ref.Reference` subclasses, so this bit is
/// disjoint from `REF_CLEARED_BIT`.
pub const EXTERNAL_LOS_DIRTY_BIT: u64 = 1 << 9;

/// Fixed `TypeTable` ID for `boolean[]` (`[Z`).
pub const TYPE_ID_BOOLEAN_ARRAY: u32 = 1;
/// Fixed `TypeTable` ID for `byte[]` (`[B`).
pub const TYPE_ID_BYTE_ARRAY: u32 = 2;
/// Fixed `TypeTable` ID for `char[]` (`[C`).
pub const TYPE_ID_CHAR_ARRAY: u32 = 3;
/// Fixed `TypeTable` ID for `short[]` (`[S`).
pub const TYPE_ID_SHORT_ARRAY: u32 = 4;
/// Fixed `TypeTable` ID for `int[]` (`[I`).
pub const TYPE_ID_INT_ARRAY: u32 = 5;
/// Fixed `TypeTable` ID for `long[]` (`[J`).
pub const TYPE_ID_LONG_ARRAY: u32 = 6;
/// Fixed `TypeTable` ID for `float[]` (`[F`).
pub const TYPE_ID_FLOAT_ARRAY: u32 = 7;
/// Fixed `TypeTable` ID for `double[]` (`[D`).
pub const TYPE_ID_DOUBLE_ARRAY: u32 = 8;
/// First dynamically assigned `TypeTable` ID (classes and reference arrays).
pub const FIRST_DYNAMIC_TYPE_ID: u32 = 9;
/// Bits 10..12: 2-bit young survival age (`0..=3`).
pub const AGE_SHIFT: u32 = 10;
pub const AGE_MASK: u64 = 0b11 << AGE_SHIFT;
/// Bits 12..14: monitor/lock state (`00` unlocked, `01` thin, `10` inflated, `11` thin+contended).
pub const LOCK_SHIFT: u32 = 12;
pub const LOCK_MASK: u64 = 0b11 << LOCK_SHIFT;
/// Lock state `01`: owned as an uncontended per-thread thin lock in Fast-JIT.
pub const THIN_LOCK_BIT: u64 = 0b01 << LOCK_SHIFT;
/// Lock state `10`: inflated into the VM monitor registry (monotonic; never reverts to thin/unlocked).
pub const INFLATED_LOCK_BIT: u64 = 0b10 << LOCK_SHIFT;
/// Lock state `11`: thin-locked with a contending thread waiting to inflate.
pub const THIN_CONTENDED_BITS: u64 = 0b11 << LOCK_SHIFT;
/// Bit 14: bits 16..63 carry an initialized identity hash or `ObjectId`.
pub const HASH_BIT: u64 = 1 << 14;
/// Bit 15: LOS object allocated outside the contiguous arena via `std::alloc`.
pub const EXTERNAL_LOS_BIT: u64 = 1 << 15;
/// Bits 16..52: 36-bit identity hash / `ObjectId` (up to ~68.7B unique identities).
pub const ID_HASH_SHIFT: u32 = 16;
pub const ID_HASH_BITS: u32 = 36;
pub const ID_HASH_VALUE_MASK: u64 = (1u64 << ID_HASH_BITS) - 1;
pub const ID_HASH_MASK: u64 = ID_HASH_VALUE_MASK << ID_HASH_SHIFT;
/// Bits 52..64: 12-bit biased-lock owner thread ID (`0` = unbiased, `1..=4095` = biased owner),
/// completely disjoint from `HASH_BIT` and `ID_HASH_MASK` so hashed/deflated objects bias freely.
pub const BIAS_OWNER_SHIFT: u32 = 52;
pub const BIAS_OWNER_MAX: u64 = (1u64 << (64 - BIAS_OWNER_SHIFT)) - 1;
pub const BIAS_OWNER_MASK: u64 = BIAS_OWNER_MAX << BIAS_OWNER_SHIFT;
/// Bitmask selecting the biased-lock check bits (`BIAS_OWNER_MASK | LOCK_MASK`).
///
/// An object is biased to a thread with `1 <= bias_id <= BIAS_OWNER_MAX` when
/// `(mark_word & BIAS_CHECK_MASK) == (bias_id << BIAS_OWNER_SHIFT) | THIN_LOCK_BIT`.
pub const BIAS_CHECK_MASK: u64 = BIAS_OWNER_MASK | LOCK_MASK;

/// Mask + color value pair for full-cycle header marking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MarkColor {
    /// Bitmask selecting `FULL_MARK_MASK`.
    pub mask: u64,
    /// Pre-shifted nonzero color bits within `mask`.
    pub bits: u64,
}

impl MarkColor {
    /// Full-cycle color A.
    pub const FULL_A: Self = Self {
        mask: FULL_MARK_MASK,
        bits: MARK_COLOR_A,
    };
    /// Full-cycle color B.
    pub const FULL_B: Self = Self {
        mask: FULL_MARK_MASK,
        bits: MARK_COLOR_B,
    };
}

/// Align a byte size up to the 16-byte allocation granule.
#[inline]
#[must_use]
pub const fn align_granule(size: usize) -> usize {
    (size.saturating_add(GRANULE_SIZE - 1)) & !(GRANULE_SIZE - 1)
}

/// Uniform 16-byte managed object header at the start of every Immix and LOS object.
///
/// The payload begins immediately at `(self as *mut u8).add(HEADER_SIZE)` and is
/// always 16-byte aligned.
#[repr(C, align(16))]
#[derive(Debug)]
pub struct ObjectHeader {
    /// GC mark color, generation, flags, age, lock bits, and 48-bit hash/id/lock payload.
    pub mark_word: AtomicU64,
    /// `klass_id` for flat JVM objects (`RUST_KIND_BIT == 0`) or `rust_type_id` (`RUST_KIND_BIT == 1`).
    pub type_id: u32,
    /// Array element count for flat arrays, or total allocation size in bytes for instances/Rust objects.
    pub aux: u32,
}

const _: () = assert!(size_of::<ObjectHeader>() == HEADER_SIZE);
const _: () = assert!(align_of::<ObjectHeader>() == HEADER_SIZE);

impl ObjectHeader {
    /// Initialize a fresh header in uninitialized memory.
    #[inline]
    pub fn init(&mut self, mark_word: u64, type_id: u32, aux: u32) {
        self.mark_word = AtomicU64::new(mark_word);
        self.type_id = type_id;
        self.aux = aux;
    }

    /// Payload pointer immediately following this 16-byte header.
    #[inline]
    #[must_use]
    pub const fn payload_ptr(header: *mut Self) -> *mut u8 {
        // SAFETY: caller ensures `header` points to a valid allocation with payload following.
        unsafe { header.cast::<u8>().add(HEADER_SIZE) }
    }

    /// Recover the header pointer from a 16-byte-aligned payload pointer.
    ///
    /// # Safety
    /// `payload` must have been produced by `ObjectHeader::payload_ptr` on a valid header.
    #[inline]
    #[must_use]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "payload pointers are always 16-byte aligned right after ObjectHeader"
    )]
    pub const unsafe fn from_payload_ptr(payload: *const u8) -> *mut Self {
        // SAFETY: caller guarantees `payload` sits `HEADER_SIZE` bytes past an `ObjectHeader`.
        unsafe { payload.sub(HEADER_SIZE).cast_mut().cast::<Self>() }
    }

    /// Atomically publishes the represented class's `TypeTable` ID into `aux` on a live
    /// `java.lang.Class` mirror instance (`FlatObjectKind::Instance`, where `aux` is otherwise
    /// unused by the collector and never read non-atomically).
    ///
    /// # Safety
    /// `header` must point to a live `FlatObjectKind::Instance` `java.lang.Class` mirror.
    #[inline]
    pub unsafe fn set_mirror_target_type_id(header: *mut Self, target_type_id: u32) {
        // SAFETY: `aux` is a 4-byte-aligned `u32` at offset 12, exclusively accessed atomically
        // on `FlatObjectKind::Instance` headers.
        unsafe {
            AtomicU32::from_ptr(&raw mut (*header).aux).store(target_type_id, Ordering::Release);
        }
    }

    /// Atomically reads the represented class's `TypeTable` ID stored in `aux` on a live
    /// `java.lang.Class` mirror instance (`0` if unset, primitive, or primitive array).
    ///
    /// # Safety
    /// `header` must point to a live `FlatObjectKind::Instance` `java.lang.Class` mirror.
    #[inline]
    #[must_use]
    pub unsafe fn mirror_target_type_id(header: *const Self) -> u32 {
        // SAFETY: `aux` is a 4-byte-aligned `u32` at offset 12, exclusively accessed atomically
        // on `FlatObjectKind::Instance` headers.
        unsafe {
            AtomicU32::from_ptr((&raw const (*header).aux).cast_mut()).load(Ordering::Acquire)
        }
    }

    /// Current mark color bits (`0`, `MARK_COLOR_A`, or `MARK_COLOR_B`).
    #[inline]
    #[must_use]
    pub fn mark_color(&self) -> u64 {
        self.mark_word.load(Ordering::Acquire) & MARK_MASK
    }

    /// Returns true if this object is marked with `color`.
    #[inline]
    #[must_use]
    pub fn is_marked(&self, color: MarkColor) -> bool {
        (self.mark_word.load(Ordering::Acquire) & color.mask) == color.bits
    }

    /// Atomically attempts to mark this object with `color`.
    /// Returns `true` if this thread won the transition to `color`.
    #[inline]
    pub fn try_mark(&self, color: MarkColor) -> bool {
        let mut word = self.mark_word.load(Ordering::Relaxed);
        loop {
            if (word & color.mask) == color.bits {
                return false;
            }
            let next = (word & !color.mask) | color.bits;
            match self.mark_word.compare_exchange_weak(
                word,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(observed) => word = observed,
            }
        }
    }

    /// Returns true if the object belongs to the old generation.
    #[inline]
    #[must_use]
    pub fn is_old(&self) -> bool {
        (self.mark_word.load(Ordering::Acquire) & OLD_BIT) != 0
    }

    /// Marks the object as belonging to the old generation.
    #[inline]
    pub fn set_old(&self) {
        self.mark_word.fetch_or(OLD_BIT, Ordering::Release);
    }

    /// Increments the 2-bit young survival age and returns the new age.
    #[inline]
    pub fn bump_age(&self) -> u8 {
        let mut word = self.mark_word.load(Ordering::Relaxed);
        loop {
            let age = ((word & AGE_MASK) >> AGE_SHIFT) as u8;
            let next_age = age.saturating_add(1).min(3);
            let next = (word & !AGE_MASK) | (u64::from(next_age) << AGE_SHIFT);
            match self.mark_word.compare_exchange_weak(
                word,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next_age,
                Err(observed) => word = observed,
            }
        }
    }

    /// Returns true if this header represents a Rust `Gc<T>` allocation.
    #[inline]
    #[must_use]
    pub fn is_rust_gc(&self) -> bool {
        (self.mark_word.load(Ordering::Relaxed) & RUST_KIND_BIT) != 0
    }

    /// Returns true if this object resides in Large Object Space.
    #[inline]
    #[must_use]
    pub fn is_los(&self) -> bool {
        (self.mark_word.load(Ordering::Relaxed) & LOS_BIT) != 0
    }

    /// Returns true if this object lives in an external (non-arena) LOS allocation.
    #[inline]
    #[must_use]
    pub fn is_external_los(&self) -> bool {
        (self.mark_word.load(Ordering::Relaxed) & EXTERNAL_LOS_BIT) != 0
    }

    /// Returns true if this object needs drop/finalization on sweep.
    #[inline]
    #[must_use]
    pub fn has_drop(&self) -> bool {
        (self.mark_word.load(Ordering::Relaxed) & HAS_DROP_BIT) != 0
    }

    /// Returns true if this object has a cold handle-table registration.
    #[inline]
    #[must_use]
    pub fn has_handle_registration(&self) -> bool {
        (self.mark_word.load(Ordering::Relaxed) & HANDLE_REGISTERED_BIT) != 0
    }

    /// Atomically marks the object as having a cold handle-table registration,
    /// returning `true` only on the first `0 -> 1` transition.
    #[inline]
    pub fn try_set_handle_registered(&self) -> bool {
        (self
            .mark_word
            .fetch_or(HANDLE_REGISTERED_BIT, Ordering::AcqRel)
            & HANDLE_REGISTERED_BIT)
            == 0
    }

    /// Returns true if this flat `java.lang.ref.Reference` object has already been enqueued.
    #[inline]
    #[must_use]
    pub fn is_ref_enqueued(&self) -> bool {
        (self.mark_word.load(Ordering::Acquire) & REF_ENQUEUED_BIT) != 0
    }

    /// Atomically marks a flat `java.lang.ref.Reference` object as enqueued,
    /// returning `true` only on the first `0 -> 1` transition.
    #[inline]
    pub fn try_set_ref_enqueued(&self) -> bool {
        (self.mark_word.fetch_or(REF_ENQUEUED_BIT, Ordering::AcqRel) & REF_ENQUEUED_BIT) == 0
    }

    /// Returns true if this object is a flat `java.lang.ref.Reference` subclass.
    #[inline]
    #[must_use]
    pub fn is_reference_object(&self) -> bool {
        (self.mark_word.load(Ordering::Relaxed) & IS_REFERENCE_BIT) != 0
    }

    /// Returns or lazily assigns a unique 36-bit identity stored in `mark_word[16..52]`.
    #[inline]
    pub fn get_or_init_id(&self, allocate_id: impl FnOnce() -> u64) -> u64 {
        let word = self.mark_word.load(Ordering::Acquire);
        if (word & HASH_BIT) != 0 {
            return (word & ID_HASH_MASK) >> ID_HASH_SHIFT;
        }
        let fresh = allocate_id() & ID_HASH_VALUE_MASK;
        let fresh = if fresh == 0 { 1 } else { fresh };
        let mut cur = word;
        loop {
            if (cur & HASH_BIT) != 0 {
                return (cur & ID_HASH_MASK) >> ID_HASH_SHIFT;
            }
            let next = (cur & !ID_HASH_MASK) | HASH_BIT | (fresh << ID_HASH_SHIFT);
            match self.mark_word.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return fresh,
                Err(observed) => cur = observed,
            }
        }
    }

    /// Reads an already-assigned 36-bit identity without allocating one.
    #[inline]
    #[must_use]
    pub fn existing_id(&self) -> Option<u64> {
        let word = self.mark_word.load(Ordering::Acquire);
        ((word & HASH_BIT) != 0).then_some((word & ID_HASH_MASK) >> ID_HASH_SHIFT)
    }

    /// Returns `true` if `mark_word[52..64]` currently holds a non-zero biased-lock owner ID.
    #[inline]
    #[must_use]
    pub fn is_monitor_biased(&self) -> bool {
        (self.mark_word.load(Ordering::Acquire) & BIAS_OWNER_MASK) != 0
    }
}

/// Raw, non-owning, `!Send`/`!Sync` managed object pointer used in JIT registers,
/// interpreter stacks/locals, and flat object reference fields.
///
/// Null is represented by a null pointer (`HeapRef::NULL`).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct HeapRef(pub *mut ObjectHeader);

// SAFETY: `HeapRef` points into the thread-safe `GarbageCollector` Immix/LOS arena.
// Liveness is maintained by stack frame root scanners, `ExecutionContext` handshakes, or
// `GlobalRootSlot` registrations.
unsafe impl Send for HeapRef {}
// SAFETY: concurrent field/element access through `HeapRef` uses JMM atomics.
unsafe impl Sync for HeapRef {}

impl HeapRef {
    /// Null managed reference.
    pub const NULL: Self = Self(std::ptr::null_mut());

    /// Returns true if this reference is null.
    #[inline]
    #[must_use]
    pub fn is_null(self) -> bool {
        self.0.is_null()
    }

    /// Returns the raw header address as a `usize` (`0` for null).
    #[inline]
    #[must_use]
    pub fn addr(self) -> usize {
        self.0 as usize
    }

    /// Constructs a `HeapRef` from a header pointer.
    #[inline]
    #[must_use]
    pub const fn from_header(header: *mut ObjectHeader) -> Self {
        Self(header)
    }

    /// Returns a pointer to the object's inline payload (after the 16-byte header).
    #[inline]
    #[must_use]
    pub const fn payload_ptr(self) -> *mut u8 {
        ObjectHeader::payload_ptr(self.0)
    }
}

impl Default for HeapRef {
    fn default() -> Self {
        Self::NULL
    }
}

/// Kind of flat JVM heap object described by a [`TypeDescriptor`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlatObjectKind {
    /// Regular Java class instance with packed inline fields.
    Instance,
    /// Contiguous inline primitive array (`boolean[]`, `byte[]`, `int[]`, etc.).
    PrimitiveArray {
        /// Element width in bytes (`1`, `2`, `4`, or `8`).
        element_size: u8,
    },
    /// Contiguous inline reference array (`Object[]`, `T[]`).
    ReferenceArray,
}

/// Immutable per-class layout descriptor registered in a collector's [`TypeTable`]
/// so the GC can trace flat JVM instances and arrays without enum dispatch.
#[derive(Clone, Debug)]
pub struct TypeDescriptor {
    /// Flat object shape.
    pub kind: FlatObjectKind,
    /// For `Instance`: total aligned byte size including the 16-byte header.
    /// For arrays: `HEADER_SIZE` (payload size is computed from `aux * elem_size`).
    pub instance_size: u32,
    /// Byte offsets (relative to object header start, `>= HEADER_SIZE`) of every
    /// strong reference field in an `Instance`. Empty for arrays and primitive-only classes.
    pub ref_offsets: Box<[u32]>,
    /// If this class subclasses `java.lang.ref.Reference`, its reachability strength.
    pub reference_kind: Option<ReferenceKind>,
    /// Byte offset (relative to object header start) of `Reference.referent` when
    /// `reference_kind.is_some()`.
    pub referent_offset: u32,
    /// Opaque VM class metadata pointer/token (e.g., pinned `Arc::as_ptr(&class) as usize`) for
    /// 1-instruction lock-free dispatch. Kept alive by `klass_owner`.
    pub klass_token: usize,
    /// Strong type-erased owner (e.g., `Arc<Class>`) keeping `klass_token` valid for the
    /// lifetime of this collector's [`TypeTable`].
    pub klass_owner: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl TypeDescriptor {
    /// Computes the exact aligned allocation size (including header) for an object
    /// with this descriptor and header `aux` word.
    #[inline]
    #[must_use]
    pub fn total_alloc_size(&self, aux: u32) -> usize {
        match self.kind {
            FlatObjectKind::Instance => align_granule(self.instance_size as usize),
            FlatObjectKind::PrimitiveArray { element_size } => {
                let bytes = (aux as usize).saturating_mul(usize::from(element_size));
                align_granule(HEADER_SIZE.saturating_add(bytes))
            }
            FlatObjectKind::ReferenceArray => {
                let bytes = (aux as usize).saturating_mul(size_of::<HeapRef>());
                align_granule(HEADER_SIZE.saturating_add(bytes))
            }
        }
    }

    /// Computes total aligned allocation size from `hdr` without touching `hdr.aux` for
    /// `FlatObjectKind::Instance` (preserving race-freedom for atomic `mirror_target_type_id`).
    #[inline]
    #[must_use]
    pub fn total_alloc_size_from_header(&self, hdr: &ObjectHeader) -> usize {
        match self.kind {
            FlatObjectKind::Instance => align_granule(self.instance_size as usize),
            FlatObjectKind::PrimitiveArray { element_size } => {
                let bytes = (hdr.aux as usize).saturating_mul(usize::from(element_size));
                align_granule(HEADER_SIZE.saturating_add(bytes))
            }
            FlatObjectKind::ReferenceArray => {
                let bytes = (hdr.aux as usize).saturating_mul(size_of::<HeapRef>());
                align_granule(HEADER_SIZE.saturating_add(bytes))
            }
        }
    }
}

/// Minimum observed leaf promotions between Full GCs before enabling pretenuring for a type.
const PRETENURE_PROMOTION_THRESHOLD: u32 = 128;

/// Precompiled GC scanning entry wrapping a [`TypeDescriptor`] with an inline 64-word
/// pointer bitmap (Green Tea style) for zero-indirection SIMD instance scanning and
/// V8-style leaf pretenuring telemetry.
#[derive(Debug)]
pub(crate) struct CompiledTypeEntry {
    pub descriptor: TypeDescriptor,
    /// Bit `k` (`0..64`) is 1 iff byte offset `HEADER_SIZE + k * size_of::<HeapRef>()` holds a
    /// traceable strong reference field (excluding `Reference.referent`), covering up to 64
    /// pointer-sized slots (512 bytes on 64-bit targets, 256 bytes on 32-bit targets).
    pub ref_word_bitmap: u64,
    /// Bit `k` (`0..64`) is 1 iff byte offset `HEADER_SIZE + k * size_of::<HeapRef>()` holds ANY
    /// reference field (INCLUDING `Reference.referent`), used to validate `Unsafe` reference ops
    /// and prevent primitive `Unsafe` writes from overwriting any GC pointer slot.
    pub all_ref_word_bitmap: u64,
    /// `true` iff any traceable strong reference lies outside the inline 64-word bitmap
    /// (`offset >= HEADER_SIZE + 64 * size_of::<HeapRef>()` or not `HeapRef`-aligned).
    pub has_overflow_refs: bool,
    /// `true` iff ANY reference field (including `Reference.referent`) lies outside the 64-word bitmap.
    pub has_any_overflow_refs: bool,
    /// `true` iff instances of this type can never hold traceable strong references.
    pub is_leaf: bool,
    /// Cold counter of young->old promotions observed for this leaf type since the last Full GC.
    promoted_count: AtomicU32,
    /// Advisory pretenuring hint: when `true` on a leaf type, slow-path & LOS allocations may
    /// allocate directly into `GEN_OLD` (`old_recyclable_blocks` / old LOS) with `OLD_BIT` set.
    pretenured: AtomicBool,
    /// `true` iff this type belongs to an unloadable class (custom `ClassLoader` or weak hidden
    /// class) whose `java.lang.Class` mirror must be kept alive by live instances/arrays during
    /// Full GC marking.
    pub is_unloadable: AtomicBool,
    /// Raw `ObjectHeader*` of this class's `java.lang.Class` mirror when `is_unloadable` is set.
    pub mirror_header: AtomicPtr<ObjectHeader>,
    /// Optional secondary mirror header (e.g., an array class's innermost component `Class` mirror)
    /// kept alive by live array instances even before the array's own `Class` mirror is created.
    pub base_mirror_header: AtomicPtr<ObjectHeader>,
    /// Full GC cycle ID in which an instance/array of this type already marked its mirror(s),
    /// deduplicating mirror marking to O(1) per class per cycle.
    pub mirror_marked_cycle_id: AtomicU64,
}

impl CompiledTypeEntry {
    fn from_descriptor(descriptor: TypeDescriptor) -> Self {
        let mut ref_word_bitmap = 0u64;
        let mut all_ref_word_bitmap = 0u64;
        let mut has_overflow_refs = false;
        let mut has_any_overflow_refs = false;
        let is_leaf = match descriptor.kind {
            FlatObjectKind::Instance => {
                const REF_SLOT_SIZE: usize = size_of::<HeapRef>();
                let skip_referent = descriptor.reference_kind.is_some();
                let mut any_ref = false;
                for &off in &descriptor.ref_offsets {
                    let is_referent = skip_referent && off == descriptor.referent_offset;
                    let off_usize = off as usize;
                    let word_bit = off_usize
                        .checked_sub(HEADER_SIZE)
                        .filter(|rel| rel.is_multiple_of(REF_SLOT_SIZE))
                        .map(|rel| rel / REF_SLOT_SIZE)
                        .filter(|&w| w < 64)
                        .map(|w| 1u64 << w);
                    if let Some(bit) = word_bit {
                        all_ref_word_bitmap |= bit;
                    } else {
                        has_any_overflow_refs = true;
                    }
                    if is_referent {
                        continue;
                    }
                    any_ref = true;
                    if let Some(bit) = word_bit {
                        ref_word_bitmap |= bit;
                    } else {
                        has_overflow_refs = true;
                    }
                }
                !any_ref
            }
            FlatObjectKind::PrimitiveArray { .. } => true,
            FlatObjectKind::ReferenceArray => false,
        };
        Self {
            descriptor,
            ref_word_bitmap,
            all_ref_word_bitmap,
            has_overflow_refs,
            has_any_overflow_refs,
            is_leaf,
            promoted_count: AtomicU32::new(0),
            pretenured: AtomicBool::new(false),
            is_unloadable: AtomicBool::new(false),
            mirror_header: AtomicPtr::new(std::ptr::null_mut()),
            base_mirror_header: AtomicPtr::new(std::ptr::null_mut()),
            mirror_marked_cycle_id: AtomicU64::new(0),
        }
    }

    /// Validates that `byte_offset` is a reference field offset inside a `FlatObjectKind::Instance`.
    /// Returns `Some(is_referent)` if valid (`is_referent == true` iff this field is
    /// `java.lang.ref.Reference.referent`), or `None` if not a valid instance reference slot.
    #[inline]
    #[must_use]
    pub fn instance_ref_field_check(&self, byte_offset: usize) -> Option<bool> {
        if self.descriptor.kind != FlatObjectKind::Instance || byte_offset < HEADER_SIZE {
            return None;
        }
        let is_referent = self.descriptor.reference_kind.is_some()
            && byte_offset == self.descriptor.referent_offset as usize;
        let rel = byte_offset - HEADER_SIZE;
        let slot_size = size_of::<HeapRef>();
        if rel.is_multiple_of(slot_size) {
            let word_idx = rel / slot_size;
            if word_idx < 64 && (self.all_ref_word_bitmap & (1u64 << word_idx)) != 0 {
                return Some(is_referent);
            }
        }
        if self.has_any_overflow_refs
            && let Ok(off_u32) = u32::try_from(byte_offset)
            && self.descriptor.ref_offsets.contains(&off_u32)
        {
            return Some(is_referent);
        }
        None
    }

    /// Returns `true` if the byte range `[byte_offset, byte_offset + width)` overlaps any
    /// reference field slot inside this `FlatObjectKind::Instance`.
    #[inline]
    #[must_use]
    pub fn overlaps_ref_slot(&self, byte_offset: usize, width: usize) -> bool {
        if width == 0
            || self.descriptor.kind != FlatObjectKind::Instance
            || (self.all_ref_word_bitmap == 0 && !self.has_any_overflow_refs)
        {
            return false;
        }
        let end = byte_offset.saturating_add(width);
        let slot_size = size_of::<HeapRef>();
        if let Some(rel_start) = byte_offset.checked_sub(HEADER_SIZE)
            && let Some(rel_last) = end.saturating_sub(1).checked_sub(HEADER_SIZE)
        {
            let w0 = rel_start / slot_size;
            let w1 = rel_last / slot_size;
            if w1 < 64 {
                for w in w0..=w1 {
                    if (self.all_ref_word_bitmap & (1u64 << w)) != 0 {
                        return true;
                    }
                }
                if !self.has_any_overflow_refs {
                    return false;
                }
            }
        }
        self.descriptor.ref_offsets.iter().any(|&ref_off| {
            let rs = ref_off as usize;
            let re = rs.saturating_add(slot_size);
            byte_offset < re && end > rs
        })
    }

    /// Records a young->old promotion for a leaf object of this type (cold sweep path only).
    #[inline]
    pub fn record_promotion(&self) {
        if self.is_leaf {
            self.promoted_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Returns `true` if this leaf type is currently advised for direct old-generation allocation.
    #[inline]
    #[must_use]
    pub fn is_pretenured(&self) -> bool {
        self.is_leaf && self.pretenured.load(Ordering::Relaxed)
    }

    /// Updates this entry's pretenuring hint on a Full GC boundary from observed old mortality.
    fn update_pretenuring(&self, old_mortality_ppm: u64) {
        if !self.is_leaf {
            return;
        }
        let promos = self.promoted_count.swap(0, Ordering::Relaxed);
        if old_mortality_ppm > 400_000 {
            if self.pretenured.load(Ordering::Relaxed) {
                self.pretenured.store(false, Ordering::Release);
            }
        } else if promos >= PRETENURE_PROMOTION_THRESHOLD && old_mortality_ppm <= 250_000 {
            self.pretenured.store(true, Ordering::Release);
        } else if promos > 0 {
            // Preserve half-decayed promotion momentum across consecutive Full GCs.
            self.promoted_count.fetch_add(promos / 2, Ordering::Relaxed);
        }
    }
}

const TYPE_PAGE_SIZE: usize = 256;
const TYPE_DIR_SIZE: usize = 256;
const MAX_TYPE_DIRS: usize = 256;
const MAX_TYPE_IDS: usize = MAX_TYPE_DIRS * TYPE_DIR_SIZE * TYPE_PAGE_SIZE;

struct TypePage {
    entries: [AtomicPtr<CompiledTypeEntry>; TYPE_PAGE_SIZE],
}

impl TypePage {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            entries: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        })
    }
}

struct TypePageDir {
    pages: [AtomicPtr<TypePage>; TYPE_DIR_SIZE],
}

impl TypePageDir {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            pages: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        })
    }
}

/// Number of lock-free flat `type_id` fast-table slots cached directly in [`TypeTable`]
/// for inline JIT `Object.getClass()`, object-instance `Unsafe`, and Cohen display subtype checks.
#[cfg(miri)]
pub const FAST_CLASS_MIRROR_SLOTS: usize = 256;
/// Number of lock-free flat `type_id` fast-table slots cached directly in [`TypeTable`]
/// for inline JIT `Object.getClass()`, object-instance `Unsafe`, and Cohen display subtype checks.
///
/// Reduced on 32-bit `mips` (PS2) to save ~1.4 MiB of upfront table RAM while still covering
/// all JPC + JDK classes inline.
#[cfg(all(not(miri), target_arch = "mips"))]
pub const FAST_CLASS_MIRROR_SLOTS: usize = 4096;
/// Number of lock-free flat `type_id` fast-table slots cached directly in [`TypeTable`]
/// for inline JIT `Object.getClass()`, object-instance `Unsafe`, and Cohen display subtype checks.
#[cfg(all(not(miri), not(target_arch = "mips")))]
pub const FAST_CLASS_MIRROR_SLOTS: usize = 32768;

/// Number of primary superclass display entries per `type_id` (depths `0..=7`, `0` = `Object`)
/// stored in [`TypeTable`] for O(1) inline JIT `checkcast`/`instanceof`.
pub const FAST_PRIMARY_DISPLAY_DEPTH: usize = 8;

/// Compact 16-byte `#[repr(C)]` per-`type_id` metadata table entry read directly by Cranelift JIT
/// for inline object-instance `Unsafe` bounds checking and GC reference-slot protection.
#[repr(C)]
#[derive(Debug, Default)]
pub struct FastInstanceMeta {
    /// Total aligned byte size (`>= HEADER_SIZE`) for `FlatObjectKind::Instance`; `0` for arrays
    /// and unregistered `type_id`s.
    pub instance_size: AtomicU32,
    /// Bit 0 (`1`): instance has reference fields beyond the 64-word `all_ref_word_bitmap`.
    /// Bit 1 (`2`): class subclasses `java.lang.ref.Reference` (has a `referent` field).
    /// Bit 2 (`4`): `type_id` is a `FlatObjectKind::ReferenceArray`.
    pub flags: AtomicU32,
    /// Bit `k` (`0..64`) is 1 iff `HEADER_SIZE + k * size_of::<HeapRef>()` holds any reference
    /// field (including `Reference.referent`).
    pub all_ref_word_bitmap: AtomicU64,
}

impl FastInstanceMeta {
    pub const FLAG_OVERFLOW_REFS: u32 = 1 << 0;
    pub const FLAG_HAS_REFERENT: u32 = 1 << 1;
    pub const FLAG_REF_ARRAY: u32 = 1 << 2;
}

const _: () = assert!(size_of::<FastInstanceMeta>() == 16);
const _: () = assert!(std::mem::offset_of!(FastInstanceMeta, instance_size) == 0);
const _: () = assert!(std::mem::offset_of!(FastInstanceMeta, flags) == 4);
const _: () = assert!(std::mem::offset_of!(FastInstanceMeta, all_ref_word_bitmap) == 8);

/// Lock-free-read per-collector table mapping `klass_id: u32` -> [`TypeDescriptor`], with safe
/// post-sweep slot recycling for unloaded classes.
///
/// Uses a two-level radix directory of 256-entry atomic pointer pages (up to 16,777,216 active types)
/// so GC marking, sweeping, and JIT/VM lookups take zero locks. Unloaded class slots are recycled
/// via `free_ids` strictly after Full GC sweep guarantees no live heap object references them.
pub struct TypeTable {
    dirs: [AtomicPtr<TypePageDir>; MAX_TYPE_DIRS],
    next_id: AtomicU32,
    free_ids: std::sync::Mutex<Vec<u32>>,
    active_dynamic: AtomicU32,
    fast_class_mirrors: Box<[AtomicPtr<ObjectHeader>]>,
    fast_instance_meta: Box<[FastInstanceMeta]>,
    fast_primary_displays: Box<[[AtomicU32; FAST_PRIMARY_DISPLAY_DEPTH]]>,
}

// SAFETY: `TypeDescriptor`, `TypePage`, and `TypePageDir` allocations are immutable once published and freed in `Drop`.
unsafe impl Send for TypeTable {}
// SAFETY: all slot, page, and directory accesses are atomic.
unsafe impl Sync for TypeTable {}

impl std::fmt::Debug for TypeTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypeTable")
            .field(
                "registered",
                &self.next_id.load(Ordering::Relaxed).saturating_sub(1),
            )
            .finish_non_exhaustive()
    }
}

impl Drop for TypeTable {
    fn drop(&mut self) {
        for dir_slot in &mut self.dirs {
            let dir_ptr = *dir_slot.get_mut();
            if !dir_ptr.is_null() {
                // SAFETY: `dir_ptr` was allocated via `Box::into_raw(TypePageDir::new_boxed())`.
                let mut dir = unsafe { Box::from_raw(dir_ptr) };
                for page_slot in &mut dir.pages {
                    let page_ptr = *page_slot.get_mut();
                    if !page_ptr.is_null() {
                        // SAFETY: `page_ptr` was allocated via `Box::into_raw(TypePage::new_boxed())`.
                        let mut page = unsafe { Box::from_raw(page_ptr) };
                        for entry_slot in &mut page.entries {
                            let desc_ptr = *entry_slot.get_mut();
                            if !desc_ptr.is_null() {
                                // SAFETY: `desc_ptr` was allocated via `Box::into_raw(Box::new(descriptor))`.
                                unsafe {
                                    drop(Box::from_raw(desc_ptr));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

impl Default for TypeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeTable {
    /// Creates a lock-free type descriptor table pre-populated with fixed primitive array IDs (`1..=8`).
    #[must_use]
    pub fn new() -> Self {
        let table = Self {
            dirs: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
            next_id: AtomicU32::new(FIRST_DYNAMIC_TYPE_ID),
            free_ids: std::sync::Mutex::new(Vec::new()),
            active_dynamic: AtomicU32::new(0),
            fast_class_mirrors: std::iter::repeat_with(|| AtomicPtr::new(std::ptr::null_mut()))
                .take(FAST_CLASS_MIRROR_SLOTS)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            fast_instance_meta: std::iter::repeat_with(FastInstanceMeta::default)
                .take(FAST_CLASS_MIRROR_SLOTS)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            fast_primary_displays: std::iter::repeat_with(|| {
                std::array::from_fn(|_| AtomicU32::new(0))
            })
            .take(FAST_CLASS_MIRROR_SLOTS)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        };
        let primitives: [(u32, u8); 8] = [
            (TYPE_ID_BOOLEAN_ARRAY, 1),
            (TYPE_ID_BYTE_ARRAY, 1),
            (TYPE_ID_CHAR_ARRAY, 2),
            (TYPE_ID_SHORT_ARRAY, 2),
            (TYPE_ID_INT_ARRAY, 4),
            (TYPE_ID_LONG_ARRAY, 8),
            (TYPE_ID_FLOAT_ARRAY, 4),
            (TYPE_ID_DOUBLE_ARRAY, 8),
        ];
        if let Some(page) = table.ensure_page(0, 0) {
            for (id, element_size) in primitives {
                let desc = TypeDescriptor {
                    kind: FlatObjectKind::PrimitiveArray { element_size },
                    instance_size: u32::try_from(HEADER_SIZE).unwrap_or(16),
                    ref_offsets: Box::new([]),
                    reference_kind: None,
                    referent_offset: 0,
                    klass_token: 0,
                    klass_owner: None,
                };
                if let Some(slot) = page.entries.get(id as usize) {
                    slot.store(
                        Box::into_raw(Box::new(CompiledTypeEntry::from_descriptor(desc))),
                        Ordering::Release,
                    );
                }
            }
        }
        table
    }

    fn ensure_dir(&self, dir_idx: usize) -> Option<&TypePageDir> {
        let slot = self.dirs.get(dir_idx)?;
        let mut ptr = slot.load(Ordering::Acquire);
        if ptr.is_null() {
            let fresh = Box::into_raw(TypePageDir::new_boxed());
            match slot.compare_exchange(
                std::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => ptr = fresh,
                Err(existing) => {
                    // SAFETY: `fresh` was never published.
                    unsafe {
                        drop(Box::from_raw(fresh));
                    }
                    ptr = existing;
                }
            }
        }
        // SAFETY: `ptr` lives until `TypeTable::drop`.
        Some(unsafe { &*ptr })
    }

    fn ensure_page(&self, dir_idx: usize, page_idx: usize) -> Option<&TypePage> {
        let dir = self.ensure_dir(dir_idx)?;
        let slot = dir.pages.get(page_idx)?;
        let mut ptr = slot.load(Ordering::Acquire);
        if ptr.is_null() {
            let fresh = Box::into_raw(TypePage::new_boxed());
            match slot.compare_exchange(
                std::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => ptr = fresh,
                Err(existing) => {
                    // SAFETY: `fresh` was never published.
                    unsafe {
                        drop(Box::from_raw(fresh));
                    }
                    ptr = existing;
                }
            }
        }
        // SAFETY: `ptr` lives until `TypeTable::drop`.
        Some(unsafe { &*ptr })
    }

    /// Registers a new flat JVM type descriptor and returns its nonzero `u32` ID, reusing a
    /// previously recycled slot from unloaded classes when available.
    ///
    /// # Panics
    /// Panics if the table capacity (`16,777,216` concurrently active types) is exceeded.
    pub fn register(&self, descriptor: TypeDescriptor) -> u32 {
        let recycled = self
            .free_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop();
        let id = recycled.unwrap_or_else(|| self.next_id.fetch_add(1, Ordering::Relaxed));
        let index = id as usize;
        assert!(
            index < MAX_TYPE_IDS,
            "TypeTable capacity exceeded (max {MAX_TYPE_IDS} types)"
        );
        let page_total = index / TYPE_PAGE_SIZE;
        let dir_idx = page_total / TYPE_DIR_SIZE;
        let page_idx = page_total % TYPE_DIR_SIZE;
        let slot_idx = index % TYPE_PAGE_SIZE;
        #[expect(
            clippy::expect_used,
            reason = "index < MAX_TYPE_IDS guarantees dir_idx, page_idx, and slot_idx are in bounds"
        )]
        let page = self
            .ensure_page(dir_idx, page_idx)
            .expect("TypeTable directory/page index verified within bounds");
        #[expect(
            clippy::expect_used,
            reason = "index < MAX_TYPE_IDS guarantees slot_idx is in bounds"
        )]
        let slot = page
            .entries
            .get(slot_idx)
            .expect("TypeTable slot index verified within bounds");
        let compiled = CompiledTypeEntry::from_descriptor(descriptor);
        let (meta_size, meta_flags, meta_bitmap) = match compiled.descriptor.kind {
            FlatObjectKind::Instance => {
                let mut flags = 0u32;
                if compiled.has_any_overflow_refs {
                    flags |= FastInstanceMeta::FLAG_OVERFLOW_REFS;
                }
                if compiled.descriptor.reference_kind.is_some() {
                    flags |= FastInstanceMeta::FLAG_HAS_REFERENT;
                }
                (
                    compiled.descriptor.instance_size,
                    flags,
                    compiled.all_ref_word_bitmap,
                )
            }
            FlatObjectKind::ReferenceArray => (0, FastInstanceMeta::FLAG_REF_ARRAY, 0),
            FlatObjectKind::PrimitiveArray { .. } => (0, 0, 0),
        };
        let raw = Box::into_raw(Box::new(compiled));
        if let Some(mirror_slot) = self.fast_class_mirrors.get(index) {
            mirror_slot.store(std::ptr::null_mut(), Ordering::Release);
        }
        if let Some(meta_slot) = self.fast_instance_meta.get(index) {
            meta_slot.flags.store(meta_flags, Ordering::Relaxed);
            meta_slot
                .all_ref_word_bitmap
                .store(meta_bitmap, Ordering::Relaxed);
            meta_slot.instance_size.store(meta_size, Ordering::Release);
        }
        slot.store(raw, Ordering::Release);
        self.active_dynamic.fetch_add(1, Ordering::Relaxed);
        id
    }

    /// Returns the pinned raw pointer to the flat `FAST_CLASS_MIRROR_SLOTS`-entry
    /// `type_id -> *mut ObjectHeader` cache for inline JIT `Object.getClass()` dispatch.
    #[inline]
    #[must_use]
    pub fn fast_class_mirrors_ptr(&self) -> *const usize {
        self.fast_class_mirrors.as_ptr().cast::<usize>()
    }

    /// Returns the pinned raw pointer to the flat `FAST_CLASS_MIRROR_SLOTS`-entry
    /// [`FastInstanceMeta`] array for inline JIT object-instance `Unsafe` bounds and ref checks.
    #[inline]
    #[must_use]
    pub fn fast_instance_meta_ptr(&self) -> *const FastInstanceMeta {
        self.fast_instance_meta.as_ptr()
    }

    /// Returns the pinned raw pointer to the flat `FAST_CLASS_MIRROR_SLOTS`-entry
    /// `[u32; FAST_PRIMARY_DISPLAY_DEPTH]` Cohen display array for O(1) inline JIT subtype checks.
    #[inline]
    #[must_use]
    pub fn fast_primary_displays_ptr(&self) -> *const u32 {
        self.fast_primary_displays.as_ptr().cast::<u32>()
    }

    /// Publishes the primary superclass `type_id` display (`[Object_tid, ..., self_tid, 0, ...]`)
    /// for `id` in the flat JIT fast table (ignored if `id >= FAST_CLASS_MIRROR_SLOTS`).
    #[inline]
    pub fn set_primary_display(&self, id: u32, display: &[u32; FAST_PRIMARY_DISPLAY_DEPTH]) {
        if let Some(row) = self.fast_primary_displays.get(id as usize) {
            for (slot, &tid) in row.iter().zip(display.iter()) {
                slot.store(tid, Ordering::Release);
            }
        }
    }

    /// Publishes or clears the cached `java.lang.Class` mirror header for `id` in the flat
    /// `Object.getClass()` fast table (ignored if `id >= FAST_CLASS_MIRROR_SLOTS`).
    #[inline]
    pub fn set_fast_class_mirror(&self, id: u32, mirror: *mut ObjectHeader) {
        if let Some(slot) = self.fast_class_mirrors.get(id as usize) {
            slot.store(mirror, Ordering::Release);
        }
    }

    /// Associates unloadable class mirror headers with `id` so live instances/arrays keep their
    /// defining `Class` mirror (and optional innermost component mirror) reachable during Full GC.
    ///
    /// Passing a null pointer leaves the corresponding header unset or clears it.
    pub fn set_unloadable_mirrors(
        &self,
        id: u32,
        mirror: *mut ObjectHeader,
        base_mirror: *mut ObjectHeader,
    ) {
        if let Some(entry) = self.get_compiled(id) {
            if !mirror.is_null() {
                entry.mirror_header.store(mirror, Ordering::Release);
            }
            if !base_mirror.is_null() {
                entry
                    .base_mirror_header
                    .store(base_mirror, Ordering::Release);
            }
            entry.is_unloadable.store(true, Ordering::Release);
        }
    }

    /// Unregisters a dynamically assigned `TypeTable` ID (`>= FIRST_DYNAMIC_TYPE_ID`), dropping
    /// its descriptor and returning the slot to the recycle free-list.
    ///
    /// Callers must only invoke this strictly after Full GC sweep has verified that zero live
    /// heap objects, stack frames, or inline caches still reference `id`.
    ///
    /// Returns `true` if `id` was registered and reclaimed.
    pub fn unregister(&self, id: u32) -> bool {
        if id < FIRST_DYNAMIC_TYPE_ID {
            return false;
        }
        let index = id as usize;
        if index >= MAX_TYPE_IDS {
            return false;
        }
        let page_total = index / TYPE_PAGE_SIZE;
        let dir_idx = page_total / TYPE_DIR_SIZE;
        let page_idx = page_total % TYPE_DIR_SIZE;
        let slot_idx = index % TYPE_PAGE_SIZE;
        let Some(dir_slot) = self.dirs.get(dir_idx) else {
            return false;
        };
        let dir_ptr = dir_slot.load(Ordering::Acquire);
        if dir_ptr.is_null() {
            return false;
        }
        // SAFETY: published `TypePageDir` lives until `TypeTable::drop`.
        let dir = unsafe { &*dir_ptr };
        let Some(page_slot) = dir.pages.get(page_idx) else {
            return false;
        };
        let page_ptr = page_slot.load(Ordering::Acquire);
        if page_ptr.is_null() {
            return false;
        }
        // SAFETY: published `TypePage` lives until `TypeTable::drop`.
        let page = unsafe { &*page_ptr };
        let Some(entry_slot) = page.entries.get(slot_idx) else {
            return false;
        };
        let old_ptr = entry_slot.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if old_ptr.is_null() {
            return false;
        }
        if let Some(mirror_slot) = self.fast_class_mirrors.get(index) {
            mirror_slot.store(std::ptr::null_mut(), Ordering::Release);
        }
        if let Some(meta_slot) = self.fast_instance_meta.get(index) {
            meta_slot.instance_size.store(0, Ordering::Release);
            meta_slot.flags.store(0, Ordering::Release);
            meta_slot.all_ref_word_bitmap.store(0, Ordering::Relaxed);
        }
        if let Some(disp_row) = self.fast_primary_displays.get(index) {
            for slot in disp_row {
                slot.store(0, Ordering::Release);
            }
        }
        // SAFETY: caller guarantees zero live references to `id` remain after Full GC sweep;
        // `old_ptr` was allocated via `Box::into_raw` in `register`.
        unsafe {
            drop(Box::from_raw(old_ptr));
        }
        self.active_dynamic.fetch_sub(1, Ordering::Relaxed);
        self.free_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(id);
        true
    }

    /// Number of currently active dynamically registered types (`>= FIRST_DYNAMIC_TYPE_ID`).
    #[must_use]
    pub fn active_dynamic_types(&self) -> u32 {
        self.active_dynamic.load(Ordering::Relaxed)
    }

    /// Number of recycled `TypeTable` IDs currently waiting on the free-list.
    #[must_use]
    pub fn free_id_count(&self) -> usize {
        self.free_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Highest monotonic `TypeTable` ID allocated so far (next fresh ID if free-list is empty).
    #[must_use]
    pub fn high_water_type_id(&self) -> u32 {
        self.next_id.load(Ordering::Relaxed)
    }

    /// Lock-free O(1) lookup returning the precompiled GC entry (including inline 64-word
    /// instance pointer bitmap and leaf flag).
    #[inline]
    #[must_use]
    pub(crate) fn get_compiled(&self, id: u32) -> Option<&CompiledTypeEntry> {
        let index = id as usize;
        let page_total = index / TYPE_PAGE_SIZE;
        let dir_idx = page_total / TYPE_DIR_SIZE;
        let page_idx = page_total % TYPE_DIR_SIZE;
        let slot_idx = index % TYPE_PAGE_SIZE;
        let dir_ptr = self.dirs.get(dir_idx)?.load(Ordering::Acquire);
        if dir_ptr.is_null() {
            return None;
        }
        // SAFETY: published `TypePageDir` lives until `TypeTable::drop`.
        let dir = unsafe { &*dir_ptr };
        let page_ptr = dir.pages.get(page_idx)?.load(Ordering::Acquire);
        if page_ptr.is_null() {
            return None;
        }
        // SAFETY: published `TypePage` lives until `TypeTable::drop`.
        let page = unsafe { &*page_ptr };
        let desc_ptr = page.entries.get(slot_idx)?.load(Ordering::Acquire);
        if desc_ptr.is_null() {
            return None;
        }
        // SAFETY: published `CompiledTypeEntry` is immutable and lives until `TypeTable::drop`.
        Some(unsafe { &*desc_ptr })
    }

    /// Lock-free O(1) lookup returning a direct reference to the registered [`TypeDescriptor`].
    #[inline]
    #[must_use]
    pub fn get(&self, id: u32) -> Option<&TypeDescriptor> {
        self.get_compiled(id).map(|entry| &entry.descriptor)
    }

    /// Lock-free O(1) check returning `Some(is_referent)` when `id` is a `FlatObjectKind::Instance`
    /// and `byte_offset` points to a valid reference field slot.
    #[inline]
    #[must_use]
    pub fn instance_ref_field_check(&self, id: u32, byte_offset: usize) -> Option<bool> {
        self.get_compiled(id)?.instance_ref_field_check(byte_offset)
    }

    /// Lock-free O(1) check returning `Some(instance_size)` when `id` is a `FlatObjectKind::Instance`
    /// and `[byte_offset, byte_offset + width)` lies within its payload (and does not overlap any
    /// reference slot when `reject_ref_overlap` is `true`).
    #[inline]
    #[must_use]
    pub fn instance_primitive_payload_size(
        &self,
        id: u32,
        byte_offset: usize,
        width: usize,
        reject_ref_overlap: bool,
    ) -> Option<usize> {
        let entry = self.get_compiled(id)?;
        if entry.descriptor.kind != FlatObjectKind::Instance {
            return None;
        }
        let inst_size = entry.descriptor.instance_size as usize;
        if byte_offset < HEADER_SIZE || byte_offset.checked_add(width).is_none_or(|e| e > inst_size)
        {
            return None;
        }
        if reject_ref_overlap && entry.overlaps_ref_slot(byte_offset, width) {
            return None;
        }
        Some(inst_size)
    }

    /// Invokes `f` with the registered descriptor for `id`, if present (lock-free).
    #[inline]
    pub fn with_descriptor<R>(&self, id: u32, f: impl FnOnce(&TypeDescriptor) -> R) -> Option<R> {
        self.get(id).map(f)
    }

    /// Returns `true` if `id` is a registered leaf type advised for pretenured old-gen allocation.
    #[inline]
    #[must_use]
    pub fn is_leaf_pretenured(&self, id: u32) -> bool {
        self.get_compiled(id)
            .is_some_and(CompiledTypeEntry::is_pretenured)
    }

    /// Updates pretenuring hints across all registered leaf types at a Full GC boundary.
    pub(crate) fn update_pretenuring(&self, old_mortality_ppm: u64) {
        let count = self.next_id.load(Ordering::Acquire);
        for id in 1..count {
            if let Some(entry) = self.get_compiled(id) {
                entry.update_pretenuring(old_mortality_ppm);
            }
        }
    }
}

/// Static vtable descriptor for a Rust `Gc<T>` facade type.
#[derive(Clone, Copy)]
pub(crate) struct RustTypeDescriptor {
    pub type_id: TypeId,
    pub total_size: usize,
    pub payload_size: usize,
    pub align: usize,
    pub needs_drop: bool,
    pub may_contain_refs: bool,
    pub trace_fn: unsafe fn(*const u8, &GarbageCollector),
    pub trace_step_fn:
        unsafe fn(*const u8, &GarbageCollector, usize, usize) -> crate::TraceProgress,
    pub drop_fn: unsafe fn(*mut u8),
    pub finalize_fn: Option<FinalizerFn>,
    pub heap_owner_fn: unsafe fn(*const u8) -> Option<Arc<dyn HeapOwner>>,
    pub external_size_fn: unsafe fn(*const u8) -> usize,
}

impl std::fmt::Debug for RustTypeDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RustTypeDescriptor")
            .field("type_id", &self.type_id)
            .field("total_size", &self.total_size)
            .field("payload_size", &self.payload_size)
            .field("align", &self.align)
            .field("needs_drop", &self.needs_drop)
            .field("has_finalizer", &self.finalize_fn.is_some())
            .finish_non_exhaustive()
    }
}

unsafe fn rust_trace<T: Trace>(payload: *const u8, collector: &GarbageCollector) {
    // SAFETY: `payload` points to a live initialized `T`.
    unsafe {
        (&*payload.cast::<T>()).trace(collector);
    }
}

unsafe fn rust_trace_step<T: Trace>(
    payload: *const u8,
    collector: &GarbageCollector,
    offset: usize,
    budget: usize,
) -> crate::TraceProgress {
    // SAFETY: `payload` points to a live initialized `T`.
    unsafe { (&*payload.cast::<T>()).trace_step(collector, offset, budget) }
}

unsafe fn rust_drop<T>(payload: *mut u8) {
    // SAFETY: `payload` points to an initialized `T` being swept once.
    unsafe {
        std::ptr::drop_in_place(payload.cast::<T>());
    }
}

unsafe fn rust_heap_owner<T: Trace>(payload: *const u8) -> Option<Arc<dyn HeapOwner>> {
    // SAFETY: `payload` points to a live initialized `T`.
    unsafe { (&*payload.cast::<T>()).heap_owner() }
}

unsafe fn rust_external_size<T: Trace>(payload: *const u8) -> usize {
    // SAFETY: `payload` points to a live initialized `T`.
    unsafe { (&*payload.cast::<T>()).external_size() }
}

const RUST_TYPE_PAGE_SIZE: usize = 256;
const RUST_TYPE_DIR_SIZE: usize = 256;
const MAX_RUST_TYPE_DIRS: usize = 64;
const MAX_RUST_TYPE_IDS: usize = MAX_RUST_TYPE_DIRS * RUST_TYPE_DIR_SIZE * RUST_TYPE_PAGE_SIZE;

struct RustTypePage {
    entries: [AtomicPtr<RustTypeDescriptor>; RUST_TYPE_PAGE_SIZE],
}

impl RustTypePage {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            entries: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        })
    }
}

struct RustTypePageDir {
    pages: [AtomicPtr<RustTypePage>; RUST_TYPE_DIR_SIZE],
}

impl RustTypePageDir {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            pages: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        })
    }
}

struct GlobalRustTypes {
    by_key: RwLock<HashMap<(TypeId, bool), u32>>,
    dirs: [AtomicPtr<RustTypePageDir>; MAX_RUST_TYPE_DIRS],
    next_id: AtomicU32,
}

// SAFETY: process-lifetime `RustTypeDescriptor`, `RustTypePage`, and `RustTypePageDir` entries are immutable once published.
unsafe impl Send for GlobalRustTypes {}
// SAFETY: all lookup fields are atomic; rare registrations synchronize via `by_key` write lock.
unsafe impl Sync for GlobalRustTypes {}

static RUST_TYPES: OnceLock<GlobalRustTypes> = OnceLock::new();

fn rust_types() -> &'static GlobalRustTypes {
    RUST_TYPES.get_or_init(|| GlobalRustTypes {
        by_key: RwLock::new(HashMap::new()),
        dirs: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        next_id: AtomicU32::new(1),
    })
}

/// Returns (registering once per process) the compact `u32` ID for Rust `Gc<T>`.
///
/// # Panics
/// Panics if the process-wide Rust type table capacity (`4,194,304` types) is exceeded.
pub(crate) fn rust_type_id<T: Trace + 'static>(finalize_fn: Option<FinalizerFn>) -> u32 {
    let table = rust_types();
    let key = (TypeId::of::<T>(), finalize_fn.is_some());
    {
        let guard = table
            .by_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(&id) = guard.get(&key) {
            return id;
        }
    }
    let mut guard = table
        .by_key
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&id) = guard.get(&key) {
        return id;
    }
    let payload_size = size_of::<T>().max(1);
    let align = align_of::<T>().max(HEADER_SIZE);
    let total_size = align_granule(HEADER_SIZE.saturating_add(payload_size));
    let descriptor = RustTypeDescriptor {
        type_id: TypeId::of::<T>(),
        total_size,
        payload_size: size_of::<T>(),
        align,
        needs_drop: std::mem::needs_drop::<T>() || finalize_fn.is_some(),
        may_contain_refs: T::may_contain_gc_references(),
        trace_fn: rust_trace::<T>,
        trace_step_fn: rust_trace_step::<T>,
        drop_fn: rust_drop::<T>,
        finalize_fn,
        heap_owner_fn: rust_heap_owner::<T>,
        external_size_fn: rust_external_size::<T>,
    };
    let id = table.next_id.fetch_add(1, Ordering::Relaxed);
    let index = id.saturating_sub(1) as usize;
    assert!(
        index < MAX_RUST_TYPE_IDS,
        "GlobalRustTypes capacity exceeded (max {MAX_RUST_TYPE_IDS} types)"
    );
    let page_total = index / RUST_TYPE_PAGE_SIZE;
    let dir_idx = page_total / RUST_TYPE_DIR_SIZE;
    let page_idx = page_total % RUST_TYPE_DIR_SIZE;
    let slot_idx = index % RUST_TYPE_PAGE_SIZE;
    #[expect(
        clippy::expect_used,
        reason = "index < MAX_RUST_TYPE_IDS guarantees dir_idx is in bounds"
    )]
    let dir_slot = table
        .dirs
        .get(dir_idx)
        .expect("GlobalRustTypes directory index verified within bounds");
    let mut dir_ptr = dir_slot.load(Ordering::Acquire);
    if dir_ptr.is_null() {
        let fresh = Box::into_raw(RustTypePageDir::new_boxed());
        dir_slot.store(fresh, Ordering::Release);
        dir_ptr = fresh;
    }
    // SAFETY: process-lifetime `RustTypePageDir` initialized under `by_key` write lock.
    let dir = unsafe { &*dir_ptr };
    #[expect(
        clippy::expect_used,
        reason = "index < MAX_RUST_TYPE_IDS guarantees page_idx is in bounds"
    )]
    let page_slot = dir
        .pages
        .get(page_idx)
        .expect("GlobalRustTypes page index verified within bounds");
    let mut page_ptr = page_slot.load(Ordering::Acquire);
    if page_ptr.is_null() {
        let fresh = Box::into_raw(RustTypePage::new_boxed());
        page_slot.store(fresh, Ordering::Release);
        page_ptr = fresh;
    }
    // SAFETY: process-lifetime `RustTypePage` initialized under `by_key` write lock.
    let page = unsafe { &*page_ptr };
    #[expect(
        clippy::expect_used,
        reason = "index < MAX_RUST_TYPE_IDS guarantees slot_idx is in bounds"
    )]
    let entry_slot = page
        .entries
        .get(slot_idx)
        .expect("GlobalRustTypes slot index verified within bounds");
    entry_slot.store(Box::into_raw(Box::new(descriptor)), Ordering::Release);
    guard.insert(key, id);
    id
}

/// Lock-free O(1) fetch of the `RustTypeDescriptor` for a previously registered `rust_type_id`.
#[inline]
#[must_use]
pub(crate) fn rust_type_descriptor(id: u32) -> Option<RustTypeDescriptor> {
    let table = RUST_TYPES.get()?;
    let index = id.checked_sub(1)? as usize;
    let page_total = index / RUST_TYPE_PAGE_SIZE;
    let dir_idx = page_total / RUST_TYPE_DIR_SIZE;
    let page_idx = page_total % RUST_TYPE_DIR_SIZE;
    let slot_idx = index % RUST_TYPE_PAGE_SIZE;
    let dir_ptr = table.dirs.get(dir_idx)?.load(Ordering::Acquire);
    if dir_ptr.is_null() {
        return None;
    }
    // SAFETY: published process-lifetime `RustTypePageDir`.
    let dir = unsafe { &*dir_ptr };
    let page_ptr = dir.pages.get(page_idx)?.load(Ordering::Acquire);
    if page_ptr.is_null() {
        return None;
    }
    // SAFETY: published process-lifetime `RustTypePage`.
    let page = unsafe { &*page_ptr };
    let desc_ptr = page.entries.get(slot_idx)?.load(Ordering::Acquire);
    if desc_ptr.is_null() {
        return None;
    }
    // SAFETY: published immutable process-lifetime `RustTypeDescriptor`.
    Some(unsafe { *desc_ptr })
}

/// Fast check that a header's Rust type matches `T`.
#[inline]
#[must_use]
pub(crate) fn rust_type_matches<T: 'static>(id: u32) -> bool {
    rust_type_descriptor(id).is_some_and(|desc| desc.type_id == TypeId::of::<T>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_cycle_colors_preserve_survival_age_identity_and_generation() {
        let header = ObjectHeader {
            mark_word: AtomicU64::new(IS_REFERENCE_BIT),
            type_id: FIRST_DYNAMIC_TYPE_ID,
            aux: 0,
        };
        assert_eq!(header.mark_color(), 0);
        assert_eq!(header.get_or_init_id(|| 47), 47);
        for (color, age) in [
            (MarkColor::FULL_A, 1),
            (MarkColor::FULL_B, 2),
            (MarkColor::FULL_A, 3),
            (MarkColor::FULL_B, 3),
        ] {
            assert!(!header.is_marked(color));
            assert!(header.try_mark(color));
            assert!(!header.try_mark(color));
            assert_eq!(header.bump_age(), age);
            assert_eq!(header.mark_color(), color.bits);
            assert_eq!(header.existing_id(), Some(47));
            assert!(header.is_reference_object());
        }
        header.set_old();
        assert!(header.try_mark(MarkColor::FULL_A));
        assert!(header.is_old());
        assert_eq!(header.bump_age(), 3);
    }

    #[test]
    fn type_table_registers_past_legacy_65k_cap() {
        let table = TypeTable::new();
        let target_count = 66_000usize;
        let mut last_id = 0;
        for i in 0..target_count {
            last_id = table.register(TypeDescriptor {
                kind: FlatObjectKind::Instance,
                instance_size: 16,
                ref_offsets: Box::new([]),
                reference_kind: None,
                referent_offset: 0,
                klass_token: i + 1,
                klass_owner: None,
            });
        }
        assert!(last_id > 65_536);
        let desc = table.get(last_id).expect("descriptor beyond 65k cap");
        assert_eq!(desc.klass_token, target_count);
    }

    #[test]
    fn compiled_type_entry_uses_heap_ref_slot_stride() {
        let slot = size_of::<HeapRef>();
        let off0 = u32::try_from(HEADER_SIZE).expect("header fits u32");
        let off1 = u32::try_from(HEADER_SIZE + slot).expect("slot 1 fits u32");
        let off3 = u32::try_from(HEADER_SIZE + 3 * slot).expect("slot 3 fits u32");
        let entry = CompiledTypeEntry::from_descriptor(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: u32::try_from(HEADER_SIZE + 4 * slot).expect("size fits u32"),
            ref_offsets: Box::new([off0, off1, off3]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 1,
            klass_owner: None,
        });
        assert!(!entry.is_leaf);
        assert!(!entry.has_overflow_refs);
        assert_eq!(
            entry.ref_word_bitmap,
            (1u64 << 0) | (1u64 << 1) | (1u64 << 3)
        );

        let overflow_off = u32::try_from(HEADER_SIZE + 64 * slot).expect("slot 64 fits u32");
        let overflow_entry = CompiledTypeEntry::from_descriptor(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: u32::try_from(HEADER_SIZE + 65 * slot).expect("size fits u32"),
            ref_offsets: Box::new([off0, overflow_off]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 2,
            klass_owner: None,
        });
        assert!(!overflow_entry.is_leaf);
        assert!(overflow_entry.has_overflow_refs);
        assert_eq!(overflow_entry.ref_word_bitmap, 1u64 << 0);
    }

    #[test]
    fn type_table_recycles_unregistered_slots() {
        let table = TypeTable::new();
        let initial_high_water = table.high_water_type_id();
        let batch_size = 32usize;
        let batch_size_u32 = u32::try_from(batch_size).expect("batch fits u32");
        let rounds = 300usize;

        for round in 0..rounds {
            let mut ids = Vec::with_capacity(batch_size);
            for slot in 0..batch_size {
                let token = round * batch_size + slot + 1;
                let id = table.register(TypeDescriptor {
                    kind: FlatObjectKind::Instance,
                    instance_size: 24,
                    ref_offsets: Box::new([]),
                    reference_kind: None,
                    referent_offset: 0,
                    klass_token: token,
                    klass_owner: None,
                });
                let desc = table.get(id).expect("registered descriptor");
                assert_eq!(desc.klass_token, token);
                ids.push(id);
            }
            assert_eq!(table.active_dynamic_types(), batch_size_u32);
            for id in ids {
                table.unregister(id);
                assert!(table.get(id).is_none());
            }
            assert_eq!(table.active_dynamic_types(), 0);
        }

        assert!(
            table.high_water_type_id() <= initial_high_water + batch_size_u32,
            "TypeTable high-water mark grew unboundedly: {} vs initial {}",
            table.high_water_type_id(),
            initial_high_water
        );
        assert_eq!(table.free_id_count(), batch_size);
    }

    #[test]
    fn type_table_unregister_edge_cases_and_unloadable_mirrors() {
        let table = TypeTable::new();
        // Static ID (< FIRST_DYNAMIC_TYPE_ID), out-of-range ID, unallocated dir/page/slot.
        assert!(!table.unregister(0));
        assert!(!table.unregister(u32::try_from(MAX_TYPE_IDS).expect("max fits u32")));
        assert!(!table.unregister(u32::try_from(MAX_TYPE_IDS - 1).expect("max-1 fits u32")));
        assert!(!table.unregister(FIRST_DYNAMIC_TYPE_ID + 10));

        let id = table.register(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: 24,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 77,
            klass_owner: None,
        });
        table.set_unloadable_mirrors(id, std::ptr::null_mut(), std::ptr::null_mut());
        assert!(table.unregister(id));
        // Double unregister returns false on already-cleared slot.
        assert!(!table.unregister(id));
    }

    #[test]
    fn get_or_init_id_never_produces_zero_on_36bit_wrap() {
        let hdr = ObjectHeader {
            mark_word: AtomicU64::new(0),
            type_id: 1,
            aux: 0,
        };
        // Value whose low 36 bits wrap to zero (`1 << ID_HASH_BITS`) must map to 1, never 0.
        let assigned = hdr.get_or_init_id(|| 1u64 << ID_HASH_BITS);
        assert_eq!(assigned, 1);
        assert_ne!(hdr.mark_word.load(Ordering::Acquire) & HASH_BIT, 0);
        // Subsequent call observes the cached ID without invoking the generator again.
        assert_eq!(hdr.get_or_init_id(|| 999), 1);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises HeapRef, TypeTable overflow refs, and Rust descriptors in one test"
    )]
    fn heap_ref_type_table_overflow_refs_and_rust_descriptors() {
        // HeapRef::default and addr
        let href = HeapRef::default();
        assert_eq!(href.addr(), 0);
        assert!(href.is_null());

        // TypeDescriptor::total_alloc_size for PrimitiveArray & ReferenceArray
        let prim_desc = TypeDescriptor {
            kind: FlatObjectKind::PrimitiveArray { element_size: 4 },
            instance_size: 0,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 1,
            klass_owner: None,
        };
        assert_eq!(
            prim_desc.total_alloc_size(5),
            align_granule(HEADER_SIZE + 20)
        );
        let ref_arr_desc = TypeDescriptor {
            kind: FlatObjectKind::ReferenceArray,
            instance_size: 0,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 2,
            klass_owner: None,
        };
        assert_eq!(
            ref_arr_desc.total_alloc_size(3),
            align_granule(HEADER_SIZE + 3 * size_of::<HeapRef>())
        );

        // TypeTable Default, Debug, with_descriptor, unallocated dir/page lookups
        let table = TypeTable::default();
        assert!(format!("{table:?}").contains("TypeTable"));
        assert!(
            table
                .get(u32::try_from(MAX_TYPE_IDS - 1).expect("u32"))
                .is_none()
        );
        assert!(table.get(50_000).is_none());

        // Register an instance with an overflow reference slot beyond word 64 (> 512 bytes past header).
        let overflow_off = HEADER_SIZE + 70 * size_of::<HeapRef>();
        let overflow_off_u32 = u32::try_from(overflow_off).expect("u32");
        let inst_size = u32::try_from(overflow_off + size_of::<HeapRef>() + 8).expect("u32");
        let id = table.register(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: inst_size,
            ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("u32"), overflow_off_u32]),
            reference_kind: Some(ReferenceKind::Weak),
            referent_offset: overflow_off_u32,
            klass_token: 99,
            klass_owner: None,
        });
        assert_eq!(table.with_descriptor(id, |d| d.klass_token), Some(99));
        // Direct bitmap slot + overflow slot check.
        assert_eq!(table.instance_ref_field_check(id, HEADER_SIZE), Some(false));
        assert_eq!(table.instance_ref_field_check(id, overflow_off), Some(true));
        // instance_primitive_payload_size checks: non-instance, OOB, overlapping inline ref, overlapping overflow ref, valid.
        assert!(
            table
                .instance_primitive_payload_size(TYPE_ID_INT_ARRAY, HEADER_SIZE, 4, true)
                .is_none()
        );
        assert!(
            table
                .instance_primitive_payload_size(id, 0, 4, true)
                .is_none()
        );
        assert!(
            table
                .instance_primitive_payload_size(id, HEADER_SIZE, 4, true)
                .is_none()
        );
        assert!(
            table
                .instance_primitive_payload_size(id, overflow_off, 4, true)
                .is_none()
        );
        assert_eq!(
            table.instance_primitive_payload_size(id, overflow_off + size_of::<HeapRef>(), 4, true),
            Some(inst_size as usize)
        );
        // Non-overlapping primitive inside bitmap range (no overflow check needed).
        let small_id = table.register(TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: 48,
            ref_offsets: Box::new([u32::try_from(HEADER_SIZE).expect("u32")]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 100,
            klass_owner: None,
        });
        assert_eq!(
            table.instance_primitive_payload_size(
                small_id,
                HEADER_SIZE + size_of::<HeapRef>(),
                4,
                true
            ),
            Some(48)
        );

        // RustTypeDescriptor Debug, rust_heap_owner, rust_external_size, missing dir/page/slot lookups.
        let rtid = rust_type_id::<String>(None);
        // Second call hits fast-path cache in rust_type_id.
        assert_eq!(rust_type_id::<String>(None), rtid);
        let rdesc = rust_type_descriptor(rtid).expect("registered rust type");
        assert!(format!("{rdesc:?}").contains("RustTypeDescriptor"));
        let sample = String::from("abc");
        // SAFETY: `sample` is a live `String` matching `rdesc`.
        unsafe {
            let ptr = std::ptr::from_ref(&sample).cast::<u8>();
            assert!((rdesc.heap_owner_fn)(ptr).is_none());
            assert_eq!((rdesc.external_size_fn)(ptr), sample.capacity());
        }
        assert!(rust_type_descriptor(u32::MAX - 1).is_none());
        assert!(rust_type_descriptor(50_000).is_none());
        assert!(rust_type_descriptor(rtid + 500).is_none());

        // Exercise TypeTable::unregister across all guards + recycle + fast tables + unloadable mirrors.
        assert!(!table.unregister(0));
        assert!(!table.unregister(TYPE_ID_INT_ARRAY));
        assert!(!table.unregister(u32::try_from(MAX_TYPE_IDS).expect("u32")));
        assert!(!table.unregister(u32::try_from(TYPE_PAGE_SIZE * TYPE_DIR_SIZE + 5).expect("u32")));
        assert!(!table.unregister(u32::try_from(TYPE_PAGE_SIZE * 5 + 1).expect("u32")));
        assert!(!table.unregister(small_id + 50));

        assert!(!table.fast_class_mirrors_ptr().is_null());
        assert!(!table.fast_instance_meta_ptr().is_null());
        assert!(!table.fast_primary_displays_ptr().is_null());
        let mut fake_mirror = ObjectHeader {
            mark_word: AtomicU64::new(0),
            type_id: 0,
            aux: 0,
        };
        let mirror_ptr = &raw mut fake_mirror;
        table.set_fast_class_mirror(small_id, mirror_ptr);
        table.set_primary_display(small_id, &[1, small_id, 0, 0, 0, 0, 0, 0]);
        table.set_unloadable_mirrors(small_id, mirror_ptr, mirror_ptr);
        table.set_unloadable_mirrors(small_id, std::ptr::null_mut(), std::ptr::null_mut());
        assert!(table.unregister(small_id));
        assert!(!table.unregister(small_id));
        // Re-register recycles `small_id`!
        let recycled_id = table.register(TypeDescriptor {
            kind: FlatObjectKind::PrimitiveArray { element_size: 2 },
            instance_size: 16,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 101,
            klass_owner: None,
        });
        assert_eq!(recycled_id, small_id);
        let rarr_id = table.register(TypeDescriptor {
            kind: FlatObjectKind::ReferenceArray,
            instance_size: 0,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 102,
            klass_owner: None,
        });
        assert!(table.unregister(rarr_id));
    }
}
