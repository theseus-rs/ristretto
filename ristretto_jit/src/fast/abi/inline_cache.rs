//! Per-site inline caches and deoptimization metadata for compiled fast-JIT functions.

use super::{FastIcTable, FastValueKind};
use ahash::AHashMap;
use portable_atomic::AtomicU64;
use std::any::Any;
use std::fmt::{Debug, Formatter};
use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Metadata for a single inlined callee frame inside a [`FastFunction`](super::FastFunction).
///
/// An `inline_frame_id` of `0` in [`FastShadowFrame`](super::FastShadowFrame) refers to the outer compiled method itself;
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
/// Number of inline negative concrete `type_id` cache slots per [`TypeCheckIc`] (`instanceof`).
pub const TYPE_CHECK_NEG_CACHE_LEN: usize = 4;

/// Inline cache slot for `checkcast` and `instanceof`.
///
/// `state`:
/// - `0` = unresolved
/// - `1` = concrete non-final class / reference array (`header.type_id == target_type_id`, `pos_tids`, or `neg_tids`)
/// - `2` = `java/lang/Object` (matches every non-null reference)
/// - `3` = primitive array (`header.type_id == target_type_id` is exact iff)
/// - `4` = final non-array class (`header.type_id == target_type_id` is exact iff)
/// - `5` = interface or abstract class (`pos_tids`/`neg_tids` cache proven concrete `type_id`s)
#[repr(C)]
#[derive(Debug, Default)]
pub struct TypeCheckIc {
    pub state: AtomicU32,
    pub target_type_id: AtomicU32,
    pub pos_tids: [AtomicU32; TYPE_CHECK_CACHE_LEN],
    pub neg_tids: [AtomicU32; TYPE_CHECK_NEG_CACHE_LEN],
    /// Resolved target `Class` raw pointer (`0` = unresolved), retained in `FastIcTable::owners`
    /// so polymorphic `checkcast`/`instanceof` misses check assignability synchronously without
    /// entering the async slow-path bridge.
    pub target_class_ptr: AtomicUsize,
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

    /// Byte offset of `neg_tids[slot]`.
    #[inline]
    #[must_use]
    pub const fn neg_tid_offset(slot: usize) -> i32 {
        (offset_of!(Self, neg_tids) + slot * size_of::<AtomicU32>()) as i32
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

    /// Records a verified negative concrete `type_id` into the first free `neg_tids` slot so
    /// polymorphic `instanceof` checks that evaluate to `false` stay completely inline.
    #[inline]
    pub fn record_negative_tid(&self, tid: u32) {
        if tid == 0 {
            return;
        }
        for slot in &self.neg_tids {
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

/// Number of cached dispatch entries per polymorphic `MethodHandle` call site in [`MhDispatchTable`].
pub const MH_DISPATCH_ENTRIES: usize = 4;

/// Single cached synchronous dispatch entry for a polymorphic `MethodHandle` or `VarHandle` call
/// site (`invokeExact`, `invokeBasic`, `invoke`, `linkTo*`, or `VarHandle` access modes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MhDispatchEntry {
    /// Primary lookup key (`MethodHandle` / `VarHandle` raw header pointer, or `MemberName` raw
    /// header pointer for `linkTo*`). `0` = empty slot.
    pub key_ptr: usize,
    /// Compiled `FastFunction` entry point (`0` when [`Self::FLAG_IS_CONSTANT`] is set).
    pub fn_ptr: usize,
    /// Encoded constant return value when [`Self::FLAG_IS_CONSTANT`] is set.
    pub constant_bits: u64,
    /// Optional `CallSite` object header pointer for `MutableCallSite`/`VolatileCallSite`
    /// `dynamicInvoker()` handles (`0` when unused).
    pub call_site_ptr: usize,
    /// Expected `CallSite.target` header pointer when `call_site_ptr != 0`.
    pub expected_target_ptr: usize,
    /// Flat byte offset of `CallSite.target` when `call_site_ptr != 0`.
    pub target_field_offset: u32,
    /// Expected receiver `type_id` for `linkToVirtual`/`linkToInterface` (`0` = unchecked).
    pub expected_recv_tid: u32,
    /// Dispatch flags (`FLAG_*`).
    pub flags: u32,
}

impl MhDispatchEntry {
    /// Lookup key is the trailing argument (`MemberName` for `linkTo*`); drop last arg on dispatch.
    pub const FLAG_KEY_IS_LAST: u32 = 1 << 0;
    /// Drop the leading receiver argument (`MethodHandle` for `invokeExact`/`invokeBasic`/`invoke`).
    pub const FLAG_DROP_FIRST: u32 = 1 << 1;
    /// Fall back to slow path if forwarded argument 0 is null (to throw `NullPointerException`).
    pub const FLAG_NULL_CHECK_ARG0: u32 = 1 << 2;
    /// Return `constant_bits` directly without invoking `fn_ptr`.
    pub const FLAG_IS_CONSTANT: u32 = 1 << 3;
    /// Entry 0 is eligible for zero-FFI inline Cranelift dispatch (`fn_ptr != 0`, no mutable
    /// `call_site_ptr` guard, no `expected_recv_tid` check, not `FLAG_KEY_IS_LAST`/`FLAG_IS_CONSTANT`).
    pub const FLAG_INLINE_DIRECT: u32 = 1 << 4;

    pub const KEY_PTR_OFFSET: i32 = offset_of!(Self, key_ptr) as i32;
    pub const FN_PTR_OFFSET: i32 = offset_of!(Self, fn_ptr) as i32;
    pub const FLAGS_OFFSET: i32 = offset_of!(Self, flags) as i32;

    /// Computes and sets or clears [`Self::FLAG_INLINE_DIRECT`] based on this entry's fields.
    #[inline]
    #[must_use]
    pub const fn with_inline_flag(mut self) -> Self {
        let eligible = self.fn_ptr != 0
            && self.call_site_ptr == 0
            && self.expected_recv_tid == 0
            && (self.flags & (Self::FLAG_KEY_IS_LAST | Self::FLAG_IS_CONSTANT)) == 0;
        if eligible {
            self.flags |= Self::FLAG_INLINE_DIRECT;
        } else {
            self.flags &= !Self::FLAG_INLINE_DIRECT;
        }
        self
    }
}

/// Immutable per-site polymorphic `MethodHandle` / `VarHandle` dispatch table published into
/// [`CallIc::mh_ptr`] and retained in `FastIcTable::owners`.
///
/// `entries` is placed first (`offset 0`) so Cranelift inline monomorphic checks read
/// `entries[0]` directly at fixed [`MhDispatchEntry`] offsets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MhDispatchTable {
    pub entries: [MhDispatchEntry; MH_DISPATCH_ENTRIES],
    pub len: usize,
    pub updates: u32,
}

impl MhDispatchTable {
    /// Maximum number of `upsert_mh_dispatch` updates allowed per polymorphic `MethodHandle`
    /// call site so retained owners stay strictly bounded.
    pub const MAX_UPDATES_PER_SITE: u32 = 32;

    /// Returns `true` if inserting or replacing `(key_ptr, expected_recv_tid)` is permitted
    /// without exceeding [`MH_DISPATCH_ENTRIES`] or [`Self::MAX_UPDATES_PER_SITE`].
    #[inline]
    #[must_use]
    pub fn can_accept(&self, key_ptr: usize, expected_recv_tid: u32) -> bool {
        if key_ptr == 0 || self.updates >= Self::MAX_UPDATES_PER_SITE {
            return false;
        }
        self.len < MH_DISPATCH_ENTRIES
            || self
                .entries
                .iter()
                .take(self.len)
                .any(|e| e.key_ptr == key_ptr && e.expected_recv_tid == expected_recv_tid)
    }
}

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

/// Immutable single-allocation megamorphic dispatch table for [`CallIc::MEGAMORPHIC`] virtual and
/// interface sites.
///
/// Combines an optional dense `type_id`-indexed `fn_ptr` array with a power-of-two open-addressed
/// hash table.
///
/// Layout of the contiguous `entries` buffer (`table_addr()` stored in [`CallIc::mega_ptr`]):
/// - `entries[0]` (`+0..+16`): `tid = mask`, `hit_count = len`, `fn_ptr = hash_entries_offset`.
/// - `entries[1]` (`+16..+32`): `tid = dense_min_tid`, `hit_count = dense_len`, `fn_ptr = 0`.
/// - `entries[2..2+dense_chunks]` (`+32..`): dense `[usize; dense_len]` function pointer table
///   when `max_tid - min_tid < MAX_DENSE_SPAN` (`dense_len == 0` disables dense lookup).
/// - `entries[2+dense_chunks..2+dense_chunks+cap]` (`+hash_entries_offset..`): `cap` (power of
///   two) open-addressed [`CallIcMegaEntry`] slots (with per-receiver `hit_count` counters).
///
/// Final specialized (Tier-4) call sites dispatch directly through `[mega_ptr + 32 + ((tid -
/// min_tid) << ref_shift)]` with 1 dependent memory load and zero hashing/collision probing;
/// profiling tiers (Tier-1..3a) and sparse tables probe the open-addressed hash section.
#[derive(Debug)]
pub struct CallIcMega {
    entries: Box<[CallIcMegaEntry]>,
}

impl CallIcMega {
    /// Byte offset of `mask: u32` inside the contiguous `entries` buffer (`entries[0].tid`).
    pub const MASK_OFFSET: i32 = CallIcMegaEntry::TID_OFFSET;
    /// Byte offset of `hash_entries_offset: usize` inside the header (`entries[0].fn_ptr`).
    pub const HASH_OFFSET_OFFSET: i32 = CallIcMegaEntry::FN_PTR_OFFSET;
    /// Byte offset of `dense_min_tid: u32` inside the header (`entries[1].tid`).
    pub const DENSE_MIN_TID_OFFSET: i32 =
        CallIcMegaEntry::SIZE as i32 + CallIcMegaEntry::TID_OFFSET;
    /// Byte offset of `dense_len: u32` inside the header (`entries[1].hit_count`).
    pub const DENSE_LEN_OFFSET: i32 =
        CallIcMegaEntry::SIZE as i32 + CallIcMegaEntry::HIT_COUNT_OFFSET;
    /// Byte offset of the dense `[usize; dense_len]` table from `table_addr()` (`entries[2]`).
    pub const DENSE_PTRS_OFFSET: i32 = (CallIcMegaEntry::SIZE * 2) as i32;
    /// Maximum `max_tid - min_tid` span eligible for a dense `type_id`-indexed dispatch slice.
    pub const MAX_DENSE_SPAN: u32 = 4096;
    /// Per-receiver hit count at which an unspecialized megamorphic site signals readiness for
    /// Top-K frequency-weighted partial megamorphic inlining on native background threads.
    pub const MEGA_PROFILE_PROMOTE_THRESHOLD: u32 = 16_384;
    /// Higher initial megamorphic promotion threshold on `wasm32` (where multi-function bundle
    /// compilation runs synchronously on the mutator thread) so medium-frequency decoders/parsers
    /// do not pay 1-2s synchronous bundle stalls that exceed their total runtime cost.
    pub const MEGA_PROFILE_PROMOTE_WASM_THRESHOLD: u32 = 262_144;
    /// Higher megamorphic promotion threshold on `wasm32` for loop-free methods so cold I/O or
    /// dispatch wrappers do not pay synchronous multi-callee Wasm bundling stalls in steady state.
    pub const MEGA_PROFILE_LOOPFREE_WASM_THRESHOLD: u32 = 524_288;
    /// Per-receiver miss count on a Tier-3 partial-megamorphic fallback site that signals a
    /// workload phase shift (triggering an unbiased re-profile and final Tier-4 compile).
    pub const MEGA_PROFILE_RESPECIALIZE_THRESHOLD: u32 = 800_000;
    /// Per-receiver miss count on a `wasm32` Tier-3 partial-megamorphic fallback site that
    /// triggers direct incremental union-merge expansion (`T3 -> T4`) without dropping back
    /// to slow unspecialized Tier-2.
    pub const MEGA_PROFILE_WASM_EXPAND_THRESHOLD: u32 = 850_000;
    /// Per-receiver miss count on a `wasm32` unified Tier-4 bundle fallback site that triggers
    /// the phase-adaptive re-bundle (`T4 -> T5`) before locking `mega_profile_threshold = None`
    /// (dense `type_id` dispatch with zero profiling counters).
    pub const MEGA_PROFILE_WASM_PHASE_SHIFT_THRESHOLD: u32 = 1_600_000;
    /// Per-receiver hit count collected during an unbiased Phase-2 re-profile before promoting to
    /// final Tier-4 specialization.
    pub const MEGA_PROFILE_REPROFILE_THRESHOLD: u32 = 350_000;

    /// Computes the unmasked 2-cycle bucket hash for `tid` (mirrored in Cranelift IR in
    /// `compiler::calls`). Dense sequential Immix `type_id`s distribute collision-free.
    #[inline]
    #[must_use]
    pub const fn hash_tid(tid: u32) -> u32 {
        tid ^ (tid >> 8)
    }

    /// Returns the raw base pointer of the contiguous `[header, dense..., hash...]` allocation
    /// stored in [`CallIc::mega_ptr`].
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
        // SAFETY: `entries[0]` is always the header with `tid = mask` and `fn_ptr = hash_offset`.
        let (mask, hash_offset) = unsafe { ((*base).tid as usize, (*base).fn_ptr) };
        let cap = mask.saturating_add(1);
        let hash_base = (table_addr + hash_offset) as *const CallIcMegaEntry;
        for i in 0..cap {
            // SAFETY: `hash_base` points to the `cap` open-addressed hash slots in `entries`.
            let slot = unsafe { &*hash_base.add(i) };
            if slot.tid != 0 {
                let hits = slot.hit_count.load(Ordering::Relaxed);
                if hits != 0 {
                    counts.insert(slot.tid, hits);
                }
            }
        }
        counts
    }

    /// Zero-allocation check whether any active receiver slot in a live contiguous `CallIcMega`
    /// buffer has reached at least `threshold` hits.
    ///
    /// # Safety
    /// `table_addr` must be zero or a live pointer returned by [`Self::table_addr`] whose owning
    /// `Arc<CallIcMega>` is still alive (e.g. retained in `FastIcTable::owners`).
    #[must_use]
    pub unsafe fn has_hit_at_least(table_addr: usize, threshold: u32) -> bool {
        if table_addr == 0 {
            return false;
        }
        let base = table_addr as *const CallIcMegaEntry;
        // SAFETY: `entries[0]` is always the header with `tid = mask` and `fn_ptr = hash_offset`.
        let (mask, hash_offset) = unsafe { ((*base).tid as usize, (*base).fn_ptr) };
        let cap = mask.saturating_add(1);
        let hash_base = (table_addr + hash_offset) as *const CallIcMegaEntry;
        for i in 0..cap {
            // SAFETY: `hash_base` points to the `cap` open-addressed hash slots in `entries`.
            let slot = unsafe { &*hash_base.add(i) };
            if slot.tid != 0 && slot.hit_count.load(Ordering::Relaxed) >= threshold {
                return true;
            }
        }
        false
    }

    /// Zero-allocation cost-scaled hotness check for a live contiguous `CallIcMega` buffer:
    /// returns `true` iff at least one receiver reached `threshold` hits and total volume meets
    /// `min(distinct_active_receivers, 256) * min_total_per_receiver`.
    ///
    /// # Safety
    /// `table_addr` must be zero or a live pointer returned by [`Self::table_addr`] whose owning
    /// `Arc<CallIcMega>` is still alive (e.g. retained in `FastIcTable::owners`).
    #[must_use]
    pub unsafe fn cost_scaled_hot(
        table_addr: usize,
        threshold: u32,
        min_total_per_receiver: u64,
    ) -> bool {
        if table_addr == 0 {
            return false;
        }
        let base = table_addr as *const CallIcMegaEntry;
        // SAFETY: `entries[0]` is always the header with `tid = mask` and `fn_ptr = hash_offset`.
        let (mask, hash_offset) = unsafe { ((*base).tid as usize, (*base).fn_ptr) };
        let cap = mask.saturating_add(1);
        let hash_base = (table_addr + hash_offset) as *const CallIcMegaEntry;
        let mut max_hits = 0u32;
        let mut total = 0u64;
        let mut active_receivers = 0usize;
        for i in 0..cap {
            // SAFETY: `hash_base` points to the `cap` open-addressed hash slots in `entries`.
            let slot = unsafe { &*hash_base.add(i) };
            if slot.tid != 0 {
                let hits = slot.hit_count.load(Ordering::Relaxed);
                if hits != 0 {
                    active_receivers = active_receivers.saturating_add(1);
                    if hits > max_hits {
                        max_hits = hits;
                    }
                    total = total.saturating_add(u64::from(hits));
                }
            }
        }
        if max_hits < threshold {
            return false;
        }
        let required_total = u64::from(threshold)
            .max((active_receivers.min(256) as u64).saturating_mul(min_total_per_receiver));
        total >= required_total
    }

    /// Snapshots up to `max_k` distinct non-zero receiver `type_id`s from a live contiguous
    /// `CallIcMega` buffer regardless of hit counts (used when a megamorphic site's receivers
    /// collapse to a small set of inherited methods).
    ///
    /// # Safety
    /// `table_addr` must be zero or a live pointer returned by [`Self::table_addr`] whose owning
    /// `Arc<CallIcMega>` is still alive (e.g. retained in `FastIcTable::owners`).
    #[must_use]
    pub unsafe fn snapshot_tids(table_addr: usize, max_k: usize) -> Vec<u32> {
        let mut tids = Vec::new();
        if table_addr == 0 || max_k == 0 {
            return tids;
        }
        let base = table_addr as *const CallIcMegaEntry;
        // SAFETY: `entries[0]` is always the header with `tid = mask` and `fn_ptr = hash_offset`.
        let (mask, hash_offset) = unsafe { ((*base).tid as usize, (*base).fn_ptr) };
        let cap = mask.saturating_add(1);
        let hash_base = (table_addr + hash_offset) as *const CallIcMegaEntry;
        for i in 0..cap {
            // SAFETY: `hash_base` points to the `cap` open-addressed hash slots in `entries`.
            let slot = unsafe { &*hash_base.add(i) };
            if slot.tid != 0 {
                tids.push(slot.tid);
                if tids.len() >= max_k {
                    break;
                }
            }
        }
        tids
    }

    /// Builds an immutable single-allocation megamorphic dispatch table (optional dense slice +
    /// open-addressed hash table with load factor <= 25%) from `(tid, fn_ptr)` pairs.
    ///
    /// Guarantees at least one empty (`tid == 0`) sentinel slot so inline linear probing always
    /// terminates without bounds checks.
    #[must_use]
    pub fn build(items: &[(u32, usize)]) -> Arc<Self> {
        Self::build_with_hits(items, &AHashMap::default())
    }

    /// Builds a megamorphic dispatch table while preserving existing per-receiver hit counts from
    /// `prev_hits` across table growth or target replacement.
    #[must_use]
    pub fn build_with_hits(items: &[(u32, usize)], prev_hits: &AHashMap<u32, u32>) -> Arc<Self> {
        let mut valid_count = 0usize;
        let mut min_tid = u32::MAX;
        let mut max_tid = 0u32;
        for &(tid, fn_ptr) in items {
            if tid != 0 && fn_ptr != 0 {
                valid_count += 1;
                min_tid = min_tid.min(tid);
                max_tid = max_tid.max(tid);
            }
        }
        let (dense_min_tid, dense_len) =
            if valid_count > 0 && max_tid.saturating_sub(min_tid) < Self::MAX_DENSE_SPAN {
                (min_tid, (max_tid - min_tid) + 1)
            } else {
                (0u32, 0u32)
            };
        let dense_chunks = (dense_len as usize)
            .saturating_mul(size_of::<usize>())
            .div_ceil(CallIcMegaEntry::SIZE);
        let hash_entry_start = 2 + dense_chunks;
        let hash_entries_offset = hash_entry_start * CallIcMegaEntry::SIZE;

        let cap = valid_count
            .saturating_mul(4)
            .checked_next_power_of_two()
            .unwrap_or(16)
            .max(16);
        let mask = cap - 1;
        let max_entries = u32::try_from(cap - 1).unwrap_or(u32::MAX);
        let mut table: Box<[CallIcMegaEntry]> = std::iter::repeat_with(CallIcMegaEntry::default)
            .take(hash_entry_start + cap)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        if dense_len > 0 {
            // SAFETY: `table` has `2 + dense_chunks` entries before the hash slots, `CallIcMegaEntry`
            // is 16 bytes with alignment >= align_of::<usize>(), and `dense_chunks * 16 >= dense_len *
            // size_of::<usize>()`. All elements are initialized to 0 (`CallIcMegaEntry::default()`).
            let dense_ptr = unsafe { table.as_mut_ptr().add(2).cast::<usize>() };
            for &(tid, fn_ptr) in items {
                if tid == 0 || fn_ptr == 0 {
                    continue;
                }
                let dense_idx = (tid - dense_min_tid) as usize;
                debug_assert!(dense_idx < dense_len as usize);
                // SAFETY: `dense_idx < dense_len` is within the `dense_chunks` region of `table`.
                unsafe {
                    *dense_ptr.add(dense_idx) = fn_ptr;
                }
            }
        }
        let mut count = 0u32;
        for &(tid, fn_ptr) in items {
            if tid == 0 || fn_ptr == 0 {
                continue;
            }
            let hits = prev_hits.get(&tid).copied().unwrap_or(0);
            let mut idx = (Self::hash_tid(tid) as usize) & mask;
            for _ in 0..cap {
                if let Some(slot) = table.get_mut(hash_entry_start + idx) {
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
        if let Some(header0) = table.get_mut(0) {
            header0.tid = mask as u32;
            header0.hit_count.store(count, Ordering::Relaxed);
            header0.fn_ptr = hash_entries_offset;
        }
        if let Some(header1) = table.get_mut(1) {
            header1.tid = dense_min_tid;
            header1.hit_count.store(dense_len, Ordering::Relaxed);
            header1.fn_ptr = 0;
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
    /// `MH_FAST` immutable [`MhDispatchTable`] pointer (`0` when empty or reset), read directly
    /// by Cranelift inline monomorphic checks and `jit_fast_invoke_slow`.
    pub mh_ptr: AtomicUsize,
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
    /// Polymorphic `MethodHandle` / `VarHandle` fast-dispatch site backed by a lock-free
    /// [`MhDispatchTable`] stored in [`Self::mh_ptr`].
    pub const MH_FAST: u32 = 7;
    /// Flag bit indicating this `CallIc` is the fallback miss site of a speculatively guarded
    /// virtual/interface inline (as opposed to an ordinary uninlined call site).
    pub const FLAG_GUARDED_MISS: u32 = 1 << 0;

    pub const STATE_OFFSET: i32 = offset_of!(Self, state) as i32;
    pub const PIC_COUNT_OFFSET: i32 = offset_of!(Self, pic_count) as i32;
    pub const LOCK_OFFSET: i32 = offset_of!(Self, lock) as i32;
    pub const FN_PTR_OFFSET: i32 = offset_of!(Self, fn_ptr) as i32;
    pub const PIC_PTR_OFFSET: i32 = offset_of!(Self, pic_ptr) as i32;
    pub const MEGA_PTR_OFFSET: i32 = offset_of!(Self, mega_ptr) as i32;
    pub const MH_PTR_OFFSET: i32 = offset_of!(Self, mh_ptr) as i32;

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

    /// Returns up to `max_k` observed concrete receiver `type_id`s from either a `POLYMORPHIC_FAST`
    /// PIC or a `MEGAMORPHIC` table (regardless of per-entry hit counts).
    #[must_use]
    pub fn observed_all_type_ids(&self, max_k: usize) -> Vec<u32> {
        match self.state.load(Ordering::Acquire) {
            Self::POLYMORPHIC_FAST => {
                let mut tids = self.observed_pic_type_ids();
                tids.truncate(max_k);
                tids
            }
            Self::MEGAMORPHIC => {
                let mega_addr = self.mega_ptr.load(Ordering::Acquire);
                if mega_addr == 0 {
                    Vec::new()
                } else {
                    // SAFETY: `mega_addr` points to an `Arc<CallIcMega>` retained in `FastIcTable::owners`.
                    unsafe { CallIcMega::snapshot_tids(mega_addr, max_k) }
                }
            }
            _ => Vec::new(),
        }
    }

    /// Zero-allocation check whether this megamorphic call site has any receiver with at least
    /// `threshold` hits.
    #[must_use]
    pub fn has_hot_megamorphic_target(&self, threshold: u32) -> bool {
        if self.state.load(Ordering::Acquire) != Self::MEGAMORPHIC {
            return false;
        }
        let mega_addr = self.mega_ptr.load(Ordering::Acquire);
        if mega_addr == 0 {
            return false;
        }
        // SAFETY: `mega_addr` points to an `Arc<CallIcMega>` retained in `FastIcTable::owners`.
        unsafe { CallIcMega::has_hit_at_least(mega_addr, threshold) }
    }

    /// Zero-allocation cost-scaled hotness check for this megamorphic call site.
    #[must_use]
    pub fn has_hot_megamorphic_cost_scaled(
        &self,
        threshold: u32,
        min_total_per_receiver: u64,
    ) -> bool {
        if self.state.load(Ordering::Acquire) != Self::MEGAMORPHIC {
            return false;
        }
        let mega_addr = self.mega_ptr.load(Ordering::Acquire);
        if mega_addr == 0 {
            return false;
        }
        // SAFETY: `mega_addr` points to an `Arc<CallIcMega>` retained in `FastIcTable::owners`.
        unsafe { CallIcMega::cost_scaled_hot(mega_addr, threshold, min_total_per_receiver) }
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

    pub(super) fn reset_locked(&self) {
        self.fn_ptr.store(0, Ordering::Release);
        self.mega_ptr.store(0, Ordering::Release);
        self.pic_ptr.store(0, Ordering::Release);
        self.mh_ptr.store(0, Ordering::Release);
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

pub(super) struct CallIcLockGuard<'a>(&'a CallIc);

impl<'a> CallIcLockGuard<'a> {
    #[inline]
    pub(super) fn acquire(ic: &'a CallIc) -> Self {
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
    /// Cold slow-path hit counter used to defer compilation of one-shot synthetic MH thunks
    /// without touching `payload` (which concurrently stores `CONSTANT_VALUE` / `CONSTRUCT_FAST`).
    pub cold_hits: AtomicU32,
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
        self.fn_ptr.store(0, Ordering::Release);
        self.cold_hits.store(0, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.lock.store(0, Ordering::Release);
    }

    /// Patches or invalidates `fn_ptr` under the IC lock + seqlock epoch if this slot caches
    /// `old_fn_ptr` in a direct/constructor fast state. Returns `true` if the slot matched.
    pub fn update_or_reset_fn_ptr(&self, old_fn_ptr: usize, new_fn_ptr: Option<usize>) -> bool {
        let pre_state = self.state.load(Ordering::Acquire);
        if !matches!(
            pre_state,
            Self::DIRECT_STATIC_FAST | Self::DIRECT_RECEIVER_FAST | Self::CONSTRUCT_FAST
        ) || self.fn_ptr.load(Ordering::Acquire) != old_fn_ptr
        {
            return false;
        }
        while self
            .lock
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        let state = self.state.load(Ordering::Acquire);
        let changed = matches!(
            state,
            Self::DIRECT_STATIC_FAST | Self::DIRECT_RECEIVER_FAST | Self::CONSTRUCT_FAST
        ) && self.fn_ptr.load(Ordering::Acquire) == old_fn_ptr;
        if changed {
            self.epoch.fetch_add(1, Ordering::SeqCst);
            if let Some(replacement) = new_fn_ptr {
                self.fn_ptr.store(replacement, Ordering::Release);
            } else {
                self.state.store(Self::UNRESOLVED, Ordering::Release);
                self.fn_ptr.store(0, Ordering::Release);
                self.cold_hits.store(0, Ordering::Release);
            }
            self.epoch.fetch_add(1, Ordering::SeqCst);
        }
        self.lock.store(0, Ordering::Release);
        changed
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
    pub(super) table: &'a FastIcTable,
    pub(super) ic: &'a CallIc,
    pub(super) expected_epoch: u64,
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
                    let items: Vec<(u32, usize)> = {
                        let mut guard = self
                            .table
                            .megamorphic
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let site_map = guard.entry(ic_addr).or_default();
                        for (&tid, &f) in pic.tids.iter().zip(pic.fns.iter()) {
                            if tid != 0 && f != 0 {
                                site_map.insert(tid, f);
                            }
                        }
                        site_map.insert(expected_type_id, fn_ptr);
                        site_map.iter().map(|(&tid, &f)| (tid, f)).collect()
                    };
                    let mega = CallIcMega::build(&items);
                    let mega_addr = mega.table_addr();
                    self.table.retain_owner(mega);
                    self.ic.mega_ptr.store(mega_addr, Ordering::Release);
                    self.ic.state.store(CallIc::MEGAMORPHIC, Ordering::Release);
                    // Clear `pic_ptr` after publishing `mega_ptr` so lock-free JIT dispatch
                    // testing `fn_ptr` / `pic_ptr` / `mega_ptr` transitions cleanly to mega.
                    self.ic.pic_ptr.store(0, Ordering::Release);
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

/// Pinned compile-time metadata for a single `jit_fast_deopt_trap` call site.
///
/// Storing `site_id`, `nvals`, and `ic_table_ptr` out-of-line shrinks every deopt call site from
/// 5 arguments to 3 register arguments `(ctx, desc_ptr, vals_ptr)` matching `jit_fast_invoke_slow`,
/// eliminating stack-argument spills and Cranelift loop-preheader constant hoisting of cold
/// `site_id`/`nvals` immediates.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DeoptTrapSite {
    pub site_id: i32,
    pub nvals: i32,
    pub ic_table_ptr: usize,
}

/// Pinned compile-time metadata for a single `jit_fast_invoke_slow` call site.
///
/// Storing the 6 invariant site arguments (`bci`, `kind_code`, `cp_idx`, `nargs`, `class_ptr`,
/// `ic_ptr`, `ic_table_ptr`) out-of-line shrinks every slow-invoke call site from 9 arguments to
/// 3 register arguments `(ctx, site_ptr, args_ptr)` on both x86-64 and `wasm32`, eliminating
/// stack-argument spills and Cranelift loop-preheader constant hoisting of cold `bci`/`cp_idx`
/// immediates.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct InvokeSlowSite {
    pub bci: i32,
    pub kind_code: i32,
    pub cp_idx: i32,
    pub nargs: i32,
    pub class_ptr: usize,
    pub ic_ptr: usize,
    pub ic_table_ptr: usize,
}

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
/// [`FastFunction`](super::FastFunction).
#[derive(Clone, Debug)]
pub struct DeoptSite {
    pub frames: Box<[DeoptFrameDesc]>,
    pub reason: DeoptReason,
}
