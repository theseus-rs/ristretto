//! Pinned per-function inline-cache table ([`FastIcTable`]) shared between compiled code and the VM.

use super::inline_cache::CallIcLockGuard;
use super::{
    AastoreIc, AllocIc, CallIc, CallIcMega, CallIcPic, CallIcPopulateGuard, CallIcTarget,
    DeoptSite, DeoptTrapSite, FieldIc, IndyIc, InlineFrameEntry, InvokeSlowSite, LdcIc,
    MH_DISPATCH_ENTRIES, MhDispatchEntry, MhDispatchTable, PIC_ENTRIES, StaticIc, TypeCheckIc,
};
use ahash::{AHashMap, AHashSet};
use portable_atomic::AtomicU64;
use std::any::Any;
use std::fmt::{Debug, Formatter};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Deduplicated owner retention storage (`raw_data_ptr -> strong Arc`) for [`FastIcTable`].
type RetainedOwners = (AHashSet<usize>, Vec<Arc<dyn Any + Send + Sync>>);

/// Pinned inline-cache storage owned by a single [`FastFunction`](super::FastFunction).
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
    /// Deoptimization descriptors indexed by `site_id` passed to [`symbols::DEOPT_TRAP`](super::symbols::DEOPT_TRAP).
    deopt_sites: OnceLock<Box<[DeoptSite]>>,
    /// Number of times a deoptimization trap has fired on this compiled function.
    deopt_count: AtomicU32,
    /// Number of times a non-invalidating `DeoptReason::ColdThrow` trap has fired on this
    /// compiled function (triggers trap-free recompilation on native hosts once hot).
    cold_throw_deopts: AtomicU32,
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
    /// `true` when this Tier-1 function can benefit from Tier-2 promotion (either narrow Tier-1
    /// inline budgets with calls/indys, or wide-budget Tier-1 with speculatable virtual/interface
    /// or `invokedynamic` sites).
    needs_t1_promotion: AtomicBool,
    /// `true` when this native Tier-1 function was compiled with the fast unoptimized Tier-1 ISA
    /// (`opt_level = "none"` / `single_pass` regalloc), guaranteeing promotion to full
    /// `opt_level = "speed"` Tier-2 once hot even for 0-call leaf/loop methods.
    compiled_fast_t1: AtomicBool,
    /// `true` when this compiled function contains any loop (either in the root method or in an
    /// inlined callee), allowing immediate Tier-2 promotion when nested IC/IndyIc sites populate.
    has_loops: AtomicBool,
    /// Monotonically incremented by [`Self::reset_calls`] to fence off stale pre-invalidation
    /// call resolutions from populating [`CallIc`] slots after class redefinition.
    pub(super) call_epoch: AtomicU64,
    /// Synchronous dispatch cache for `CallIc::MEGAMORPHIC` sites mapping
    /// `ic_addr -> (recv_tid -> fn_ptr)`. Cleared on [`Self::reset_calls`] under `call_epoch`
    /// fencing.
    pub(super) megamorphic: RwLock<AHashMap<usize, AHashMap<u32, usize>>>,
    /// Sub-tables for intra-module bundled functions compiled alongside this root function on
    /// `wasm32`, kept pinned and synchronized on invalidation/unloading/target replacement.
    bundled_ic_tables: OnceLock<Box<[Arc<Self>]>>,
    /// Declaring `CompiledClassOwner` pointers for intra-module bundled callees (used by class
    /// unloading to evict the enclosing bundle when any bundled callee's class is unloaded).
    bundled_class_ptrs: OnceLock<Box<[usize]>>,
    /// Method pointers for all intra-module bundled callees compiled alongside this root function.
    bundled_method_ptrs: OnceLock<Box<[usize]>>,
    /// Raw `*const Class` pointers of unloadable classes referenced by this function's compiled
    /// code (inlined methods, embedded constants, or speculative `type_id` guards) that are not
    /// kept alive by the root frame's own defining loader (e.g. JEP 371 weak hidden classes).
    /// Each `Arc<Class>` is retained in `owners` (no strong `GcObject` roots), and stack scanning
    /// visits their mirrors while this IC table is active on any thread stack.
    pinned_frame_class_ptrs: OnceLock<Box<[usize]>>,
    /// Pinned compile-time metadata descriptors passed by pointer to `jit_fast_invoke_slow`.
    #[expect(
        clippy::vec_box,
        reason = "each descriptor must stay at a pinned heap address while the Vec grows"
    )]
    invoke_slow_sites: Mutex<Vec<Box<InvokeSlowSite>>>,
    /// Pinned compile-time metadata descriptors passed by pointer to `jit_fast_deopt_trap`.
    #[expect(
        clippy::vec_box,
        reason = "each descriptor must stay at a pinned heap address while the Vec grows"
    )]
    deopt_trap_sites: Mutex<Vec<Box<DeoptTrapSite>>>,
    /// Strong references retained for raw pointers cached inside this table, deduplicated in O(1)
    /// by raw data pointer address.
    pub(super) owners: Mutex<RetainedOwners>,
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
            cold_throw_deopts: AtomicU32::new(0),
            cha_valid: AtomicU32::new(1),
            mega_profile_ready: AtomicU32::new(0),
            pic_miss_reopt_ready: AtomicU32::new(0),
            guarded_miss_hits: AtomicU32::new(0),
            t1_invocations: AtomicU32::new(0),
            t1_promote_ready: AtomicU32::new(0),
            safepoint_tier2_checked: AtomicU32::new(0),
            needs_t1_promotion: AtomicBool::new(true),
            compiled_fast_t1: AtomicBool::new(false),
            has_loops: AtomicBool::new(false),
            call_epoch: AtomicU64::new(0),
            megamorphic: RwLock::new(AHashMap::default()),
            bundled_ic_tables: OnceLock::new(),
            bundled_class_ptrs: OnceLock::new(),
            bundled_method_ptrs: OnceLock::new(),
            pinned_frame_class_ptrs: OnceLock::new(),
            invoke_slow_sites: Mutex::new(Vec::new()),
            deopt_trap_sites: Mutex::new(Vec::new()),
            owners: Mutex::new((AHashSet::default(), Vec::new())),
        }
    }

    /// Increments and returns the runtime `ColdThrow` uncommon-trap hit count on this function.
    #[inline]
    pub fn record_cold_throw_deopt(&self) -> u32 {
        self.cold_throw_deopts.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Returns the runtime `ColdThrow` uncommon-trap hit count on this function.
    #[inline]
    #[must_use]
    pub fn cold_throw_deopt_count(&self) -> u32 {
        self.cold_throw_deopts.load(Ordering::Relaxed)
    }

    /// Allocates a pinned [`InvokeSlowSite`] descriptor owned by this IC table and returns its
    /// stable raw address for embedding in compiled code.
    #[must_use]
    pub fn alloc_invoke_slow_site(&self, site: InvokeSlowSite) -> usize {
        let boxed = Box::new(site);
        let addr = std::ptr::from_ref(boxed.as_ref()) as usize;
        self.invoke_slow_sites
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(boxed);
        addr
    }

    /// Allocates a pinned pre-populated [`AllocIc`] in [`AllocIc::READY`] state owned by this IC
    /// table and returns its stable raw address (used for compile-time folded `invokedynamic`
    /// constructor allocations and cold CHA-invalidation virtual-object materialization).
    #[must_use]
    pub fn alloc_ready_alloc_ic(&self, type_id: u32, alloc_size: u32) -> usize {
        let ic = Arc::new(AllocIc {
            state: AtomicU32::new(AllocIc::READY),
            type_id: AtomicU32::new(type_id),
            alloc_size: AtomicU32::new(alloc_size),
            extra_flags: AtomicU32::new(0),
        });
        let addr = Arc::as_ptr(&ic) as usize;
        self.retain_owner(ic);
        addr
    }

    /// Allocates a pinned [`DeoptTrapSite`] descriptor owned by this IC table and returns its
    /// stable raw address for embedding in compiled code.
    #[must_use]
    pub fn alloc_deopt_trap_site(&self, site: DeoptTrapSite) -> usize {
        let boxed = Box::new(site);
        let addr = std::ptr::from_ref(boxed.as_ref()) as usize;
        self.deopt_trap_sites
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(boxed);
        addr
    }

    /// Looks up a [`DeoptTrapSite`] by its low-32-bit address (used by host-side `wasm32` tests).
    #[must_use]
    pub fn find_deopt_trap_site_by_addr32(&self, addr32: u32) -> Option<DeoptTrapSite> {
        let guard = self
            .deopt_trap_sites
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.iter().find_map(|b| {
            let a = std::ptr::from_ref(b.as_ref()) as usize;
            ((a as u32) == addr32).then_some(**b)
        })
    }

    /// Publishes sub-tables and declaring class/method pointers for intra-module bundled Wasm
    /// functions compiled alongside this root function once at compile end.
    pub fn set_bundled_ic_tables(
        &self,
        tables: Vec<Arc<Self>>,
        class_ptrs: Vec<usize>,
        method_ptrs: Vec<usize>,
    ) {
        if !tables.is_empty() {
            let _ = self.bundled_ic_tables.set(tables.into_boxed_slice());
        }
        if !class_ptrs.is_empty() {
            let _ = self.bundled_class_ptrs.set(class_ptrs.into_boxed_slice());
        }
        if !method_ptrs.is_empty() {
            let _ = self.bundled_method_ptrs.set(method_ptrs.into_boxed_slice());
        }
    }

    /// Returns the sub-tables of intra-module bundled Wasm callees owned by this root table.
    #[must_use]
    pub fn bundled_ic_tables(&self) -> &[Arc<Self>] {
        self.bundled_ic_tables.get().map_or(&[], Box::as_ref)
    }

    /// Returns the declaring class pointers of intra-module bundled Wasm callees.
    #[must_use]
    pub fn bundled_class_ptrs(&self) -> &[usize] {
        self.bundled_class_ptrs.get().map_or(&[], Box::as_ref)
    }

    /// Returns the method pointers of all intra-module bundled Wasm callees.
    #[must_use]
    pub fn bundled_method_ptrs(&self) -> &[usize] {
        self.bundled_method_ptrs.get().map_or(&[], Box::as_ref)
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
        self.observed_call_receivers_filtered(method_ptr, bci, None)
    }

    /// Returns observed receiver `type_id`s from non-guarded [`CallIc`] slots only (complete
    /// caller-local PIC profiles, excluding partial `guarded_miss` fallback slots).
    #[must_use]
    pub fn observed_non_guarded_call_receivers_for_method(
        &self,
        method_ptr: usize,
        bci: u32,
    ) -> Vec<u32> {
        self.observed_call_receivers_filtered(method_ptr, bci, Some(false))
    }

    /// Returns observed receiver `type_id`s from `guarded_miss` fallback [`CallIc`] slots only.
    #[must_use]
    pub fn observed_guarded_miss_call_receivers_for_method(
        &self,
        method_ptr: usize,
        bci: u32,
    ) -> Vec<u32> {
        self.observed_call_receivers_filtered(method_ptr, bci, Some(true))
    }

    fn observed_call_receivers_filtered(
        &self,
        method_ptr: usize,
        bci: u32,
        want_guarded_miss: Option<bool>,
    ) -> Vec<u32> {
        let mut tids = Vec::new();
        if let Some(locs) = self.call_site_locations.get() {
            for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
                if mptr == method_ptr
                    && site_bci == bci
                    && let Some(ic) = self.calls.get(idx)
                    && want_guarded_miss.is_none_or(|want| ic.is_guarded_miss() == want)
                {
                    for tid in ic.observed_pic_type_ids() {
                        if !tids.contains(&tid) {
                            tids.push(tid);
                        }
                    }
                }
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                for tid in sub.observed_call_receivers_filtered(method_ptr, bci, want_guarded_miss)
                {
                    if !tids.contains(&tid) {
                        tids.push(tid);
                    }
                }
            }
        }
        tids
    }

    /// Returns up to `max_k` observed receiver `type_id`s from non-guarded [`CallIc`] slots only
    /// (both `POLYMORPHIC_FAST` and `MEGAMORPHIC`), excluding partial `guarded_miss` fallback slots.
    #[must_use]
    pub fn observed_all_non_guarded_call_receivers_for_method(
        &self,
        method_ptr: usize,
        bci: u32,
        max_k: usize,
    ) -> Vec<u32> {
        self.observed_all_call_receivers_filtered(method_ptr, bci, max_k, Some(false))
    }

    /// Returns up to `max_k` observed receiver `type_id`s from `guarded_miss` fallback [`CallIc`]
    /// slots only (both `POLYMORPHIC_FAST` and `MEGAMORPHIC`).
    #[must_use]
    pub fn observed_all_guarded_miss_call_receivers_for_method(
        &self,
        method_ptr: usize,
        bci: u32,
        max_k: usize,
    ) -> Vec<u32> {
        self.observed_all_call_receivers_filtered(method_ptr, bci, max_k, Some(true))
    }

    /// Returns up to `max_k` observed concrete receiver `type_id`s at `(method_ptr, bci)` across
    /// root, inlined, and bundled call scopes, reading both `POLYMORPHIC_FAST` and `MEGAMORPHIC`
    /// call ICs so grouped method-monomorphic/bimorphic specialization preserves all observed
    /// subclasses even after a site overflows 4 PIC entries.
    #[must_use]
    pub fn observed_all_call_receivers_for_method(
        &self,
        method_ptr: usize,
        bci: u32,
        max_k: usize,
    ) -> Vec<u32> {
        self.observed_all_call_receivers_filtered(method_ptr, bci, max_k, None)
    }

    fn observed_all_call_receivers_filtered(
        &self,
        method_ptr: usize,
        bci: u32,
        max_k: usize,
        want_guarded_miss: Option<bool>,
    ) -> Vec<u32> {
        let mut tids = Vec::new();
        if max_k == 0 {
            return tids;
        }
        if let Some(locs) = self.call_site_locations.get() {
            for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
                if mptr == method_ptr
                    && site_bci == bci
                    && let Some(ic) = self.calls.get(idx)
                    && want_guarded_miss.is_none_or(|want| ic.is_guarded_miss() == want)
                {
                    for tid in ic.observed_all_type_ids(max_k) {
                        if !tids.contains(&tid) {
                            tids.push(tid);
                            if tids.len() >= max_k {
                                return tids;
                            }
                        }
                    }
                }
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                for tid in sub.observed_all_call_receivers_filtered(
                    method_ptr,
                    bci,
                    max_k,
                    want_guarded_miss,
                ) {
                    if !tids.contains(&tid) {
                        tids.push(tid);
                        if tids.len() >= max_k {
                            return tids;
                        }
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
        if let Some(locs) = self.call_site_locations.get() {
            for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
                if mptr == method_ptr
                    && site_bci == bci
                    && let Some(ic) = self.calls.get(idx)
                    && ic.state_value() == CallIc::MEGAMORPHIC
                {
                    return true;
                }
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                if sub.is_call_site_megamorphic_for_method(method_ptr, bci) {
                    return true;
                }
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
        let mut combined: AHashMap<u32, u32> = AHashMap::default();
        let mut total: u64 = 0;
        let mut accumulate = |table: &Self| {
            let Some(locs) = table.call_site_locations.get() else {
                return;
            };
            for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
                if mptr == method_ptr
                    && site_bci == bci
                    && let Some(ic) = table.calls.get(idx)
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
        };
        accumulate(self);
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                accumulate(sub);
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

    /// Returns `true` if any megamorphic call site in this table (or any bundled intra-module
    /// sub-table) has at least `threshold` hits on its hottest receiver.
    #[must_use]
    pub fn has_hot_megamorphic_profile_above(&self, threshold: u32) -> bool {
        let check = |table: &Self| {
            table
                .calls
                .iter()
                .any(|ic| ic.has_hot_megamorphic_target(threshold))
        };
        if check(self) {
            return true;
        }
        self.bundled_ic_tables
            .get()
            .is_some_and(|subs| subs.iter().any(|sub| check(sub)))
    }

    /// Cost-scaled megamorphic promotion check: requires both the hottest receiver to reach
    /// `threshold` AND total site volume to reach `distinct_receivers * min_total_per_receiver`
    /// so wide, cold dispatch tables (e.g. hundreds of low-frequency decoder handlers) do not
    /// trigger expensive multi-hundred-KB megamorphic bundles during steady-state execution.
    #[must_use]
    pub fn has_hot_megamorphic_profile_cost_scaled(
        &self,
        threshold: u32,
        min_total_per_receiver: u64,
    ) -> bool {
        let check = |table: &Self| {
            table
                .calls
                .iter()
                .any(|ic| ic.has_hot_megamorphic_cost_scaled(threshold, min_total_per_receiver))
        };
        if check(self) {
            return true;
        }
        self.bundled_ic_tables
            .get()
            .is_some_and(|subs| subs.iter().any(|sub| check(sub)))
    }

    /// Returns the pinned address of `Self::mega_profile_ready` for JIT profile triggers.
    #[must_use]
    pub fn mega_profile_ready_ptr(&self) -> *const AtomicU32 {
        &raw const self.mega_profile_ready
    }

    /// Guarded-inline runtime miss threshold before a Tier-2 function re-specializes to include
    /// newly observed receiver subclasses (prevents cold misses from triggering recompiles).
    pub const GUARDED_MISS_REOPT_THRESHOLD: u32 = 65_536;
    /// Tier-1 runtime invocation threshold before promoting a loop-free method to Tier-2 on
    /// native hosts (promotes genuinely hot leaf/per-frame methods to full `opt_level = "speed"`
    /// Tier-2 without flooding background JIT workers on warm parser/layout methods).
    pub const T1_PROMOTE_THRESHOLD: u32 = 256;
    /// Higher Tier-1 promotion threshold on native hosts for larger loop-free methods (`> 80`
    /// instructions) so hot switch-heavy methods promote promptly without compiling cold factories.
    pub const T1_PROMOTE_LARGE_THRESHOLD: u32 = 512;
    /// Tier-1 runtime invocation threshold before promoting a looping method to Tier-2 on native.
    pub const T1_PROMOTE_LOOP_THRESHOLD: u32 = 4;
    /// Native loop-backedge threshold before a looping Tier-1 method triggers background Tier-2.
    pub const T1_PROMOTE_NATIVE_LOOP_BACKEDGE_THRESHOLD: u32 = 8_192;
    /// On `wasm32`, looping Tier-1 methods count both entries and loop backedges toward this
    /// combined threshold so genuinely hot loops promote within their first few calls while
    /// low-iteration UI layout loops and infrequent helper loops stay in Tier-1 without
    /// causing mid-session synchronous compile stalls.
    pub const T1_PROMOTE_LOOP_BACKEDGE_THRESHOLD: u32 = 32_768;

    /// Atomically consumes and returns whether a megamorphic call site in this table (or any
    /// bundled intra-module sub-table) signaled profile readiness.
    #[inline]
    #[must_use]
    pub fn take_mega_profile_ready(&self) -> bool {
        let mut ready = self.mega_profile_ready.load(Ordering::Relaxed) != 0
            && self.mega_profile_ready.swap(0, Ordering::AcqRel) != 0;
        if let Some(subs) = self.bundled_ic_tables.get() {
            for sub in subs {
                if sub.take_mega_profile_ready() {
                    ready = true;
                }
            }
        }
        ready
    }

    /// Returns the pinned address of `Self::pic_miss_reopt_ready` for JIT guard-miss triggers.
    #[must_use]
    pub fn pic_miss_reopt_ready_ptr(&self) -> *const AtomicU32 {
        &raw const self.pic_miss_reopt_ready
    }

    /// Returns the pinned address of `Self::guarded_miss_hits` for JIT guard-miss counting.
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

    /// Returns the pinned address of `Self::t1_invocations` for `wasm32` Tier-1 hotness counting.
    #[must_use]
    pub fn t1_invocations_ptr(&self) -> *const AtomicU32 {
        &raw const self.t1_invocations
    }

    /// Returns the current runtime Tier-1 invocation/backedge count recorded on this table.
    #[inline]
    #[must_use]
    pub fn t1_invocations_count(&self) -> u32 {
        self.t1_invocations.load(Ordering::Relaxed)
    }

    /// Returns the pinned address of `Self::t1_promote_ready` for `wasm32` Tier-1->Tier-2 promotion.
    #[must_use]
    pub fn t1_promote_ready_ptr(&self) -> *const AtomicU32 {
        &raw const self.t1_promote_ready
    }

    /// Records whether this function needs Tier-1->Tier-2 promotion tracking.
    #[inline]
    pub fn set_needs_t1_promotion(&self, needs: bool) {
        self.needs_t1_promotion.store(needs, Ordering::Relaxed);
    }

    /// Returns `true` if this function needs Tier-1->Tier-2 promotion tracking.
    #[inline]
    #[must_use]
    pub fn needs_t1_promotion(&self) -> bool {
        self.needs_t1_promotion.load(Ordering::Relaxed)
    }

    /// Records whether this function was compiled with the fast native Tier-1 ISA (`opt_level = none`).
    #[inline]
    pub fn set_compiled_fast_t1(&self, fast_t1: bool) {
        self.compiled_fast_t1.store(fast_t1, Ordering::Relaxed);
    }

    /// Returns `true` if this function was compiled with the fast native Tier-1 ISA (`opt_level = none`).
    #[inline]
    #[must_use]
    pub fn compiled_fast_t1(&self) -> bool {
        self.compiled_fast_t1.load(Ordering::Relaxed)
    }

    /// Records whether this compiled function (including any inlined callees) contains a loop.
    #[inline]
    pub fn set_has_loops(&self, has_loops: bool) {
        self.has_loops.store(has_loops, Ordering::Relaxed);
    }

    /// Returns `true` if this compiled function (including any inlined callees) contains a loop.
    #[inline]
    #[must_use]
    pub fn has_loops(&self) -> bool {
        self.has_loops.load(Ordering::Relaxed)
    }

    /// Returns `true` if this table has any call/indy IC sites that benefit from Tier-2 deeper
    /// inlining or profile-guided specialization, or was compiled with the fast Tier-1 ISA and
    /// needs promotion to `opt_level = speed` Tier-2 once hot.
    #[inline]
    #[must_use]
    pub fn has_t1_promotion_sites(&self) -> bool {
        self.compiled_fast_t1.load(Ordering::Relaxed)
            || !self.calls.is_empty()
            || !self.indys.is_empty()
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

    /// Atomically consumes and returns whether a Tier-2 guard-miss PIC site in this table (or any
    /// bundled intra-module sub-table) signaled readiness.
    #[inline]
    #[must_use]
    pub fn take_pic_miss_reopt_ready(&self) -> bool {
        let mut ready = self.pic_miss_reopt_ready.load(Ordering::Relaxed) != 0
            && self.pic_miss_reopt_ready.swap(0, Ordering::AcqRel) != 0;
        if let Some(subs) = self.bundled_ic_tables.get() {
            for sub in subs {
                if sub.take_pic_miss_reopt_ready() {
                    ready = true;
                }
            }
        }
        ready
    }

    /// Fast relaxed check for whether a megamorphic profile promotion signal is pending on this
    /// table (or any bundled intra-module sub-table) without consuming it.
    #[inline]
    #[must_use]
    pub fn has_mega_profile_ready(&self) -> bool {
        if self.mega_profile_ready.load(Ordering::Relaxed) != 0 {
            return true;
        }
        self.bundled_ic_tables
            .get()
            .is_some_and(|subs| subs.iter().any(|sub| sub.has_mega_profile_ready()))
    }

    /// Fast relaxed check for whether a Tier-1 promotion signal is pending on this table without
    /// consuming it.
    #[inline]
    #[must_use]
    pub fn has_t1_promote_ready(&self) -> bool {
        self.t1_promote_ready.load(Ordering::Relaxed) != 0
    }

    /// Fast relaxed check for whether a Tier-2 guard-miss re-specialization signal is pending on
    /// this table (or any bundled intra-module sub-table) without consuming it.
    #[inline]
    #[must_use]
    pub fn has_pic_miss_reopt_ready(&self) -> bool {
        if self.pic_miss_reopt_ready.load(Ordering::Relaxed) != 0 {
            return true;
        }
        self.bundled_ic_tables
            .get()
            .is_some_and(|subs| subs.iter().any(|sub| sub.has_pic_miss_reopt_ready()))
    }

    /// Fast relaxed check for whether any tier-up or re-specialization signal is pending on this
    /// table (or any bundled intra-module sub-table), allowing `poll_reopt_candidates` to skip
    /// cold entries in a handful of word loads.
    #[inline]
    #[must_use]
    pub fn has_any_reopt_ready(&self) -> bool {
        if (self.mega_profile_ready.load(Ordering::Relaxed)
            | self.t1_promote_ready.load(Ordering::Relaxed)
            | self.pic_miss_reopt_ready.load(Ordering::Relaxed))
            != 0
        {
            return true;
        }
        self.bundled_ic_tables
            .get()
            .is_some_and(|subs| subs.iter().any(|sub| sub.has_any_reopt_ready()))
    }

    /// Returns `true` if any `CallIc` in this table (or any bundled sub-table) is currently in
    /// `MEGAMORPHIC` state.
    #[must_use]
    pub fn has_megamorphic_sites(&self) -> bool {
        if self
            .calls
            .iter()
            .any(|ic| ic.state_value() == CallIc::MEGAMORPHIC)
        {
            return true;
        }
        self.bundled_ic_tables
            .get()
            .is_some_and(|subs| subs.iter().any(|sub| sub.has_megamorphic_sites()))
    }

    /// Returns `true` if this table contains any speculatively guarded-inline fallback `CallIc`.
    #[must_use]
    pub fn has_guarded_miss_sites(&self) -> bool {
        self.calls.iter().any(CallIc::is_guarded_miss)
    }

    /// Returns `true` if any populated guarded-miss `CallIc` in this table or its bundled
    /// sub-tables has a `(method_ptr, bci)` call site matching `pred`.
    #[must_use]
    pub fn any_guarded_miss_site_matching(&self, mut pred: impl FnMut(usize, u32) -> bool) -> bool {
        let mut check_table = |tbl: &Self| -> bool {
            let Some(locs) = tbl.call_site_locations.get() else {
                return false;
            };
            for (idx, &(_, mptr, bci)) in locs.iter().enumerate() {
                if let Some(ic) = tbl.calls.get(idx)
                    && ic.is_guarded_miss()
                    && matches!(
                        ic.state_value(),
                        CallIc::DIRECT_FAST | CallIc::POLYMORPHIC_FAST | CallIc::MEGAMORPHIC
                    )
                    && pred(mptr, bci)
                {
                    return true;
                }
            }
            false
        };
        if check_table(self) {
            return true;
        }
        if let Some(subs) = self.bundled_ic_tables.get() {
            for sub in subs {
                if check_table(sub) {
                    return true;
                }
            }
        }
        false
    }

    /// Returns `true` if any guarded-inline fallback `CallIc` in this table has been populated
    /// with a runtime target (indicating an unguarded receiver class missed the speculative guard).
    #[must_use]
    pub fn has_populated_guarded_miss(&self) -> bool {
        if self.calls.iter().any(|ic| {
            ic.is_guarded_miss()
                && matches!(
                    ic.state_value(),
                    CallIc::DIRECT_FAST | CallIc::POLYMORPHIC_FAST | CallIc::MEGAMORPHIC
                )
        }) {
            return true;
        }
        self.bundled_ic_tables
            .get()
            .is_some_and(|subs| subs.iter().any(|sub| sub.has_populated_guarded_miss()))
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
            || self.indys.iter().any(|ic| {
                matches!(
                    ic.state_value(),
                    IndyIc::CONSTRUCT_FAST
                        | IndyIc::CONSTANT_VALUE
                        | IndyIc::DIRECT_STATIC_FAST
                        | IndyIc::DIRECT_RECEIVER_FAST
                )
            })
    }

    /// Publishes finalized [`DeoptSite`] descriptors for this function once at compile end.
    pub fn set_deopt_sites(&self, sites: Vec<DeoptSite>) {
        let _ = self.deopt_sites.set(sites.into_boxed_slice());
    }

    /// Looks up a [`DeoptSite`] by index during [`symbols::DEOPT_TRAP`](super::symbols::DEOPT_TRAP).
    #[must_use]
    pub fn deopt_site(&self, site_id: usize) -> Option<&DeoptSite> {
        let sites = self.deopt_sites.get()?;
        sites.get(site_id)
    }

    /// Increments and returns the deoptimization count for this compiled function.
    pub fn record_deopt(&self) -> u32 {
        self.deopt_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Returns the index of `ic` within `self.calls`, if it belongs to this IC table.
    #[inline]
    fn call_ic_index(&self, ic: &CallIc) -> Option<usize> {
        let base = self.calls.as_ptr() as usize;
        let ptr = std::ptr::from_ref(ic) as usize;
        if ptr < base {
            return None;
        }
        let delta = ptr - base;
        let stride = size_of::<CallIc>();
        if !delta.is_multiple_of(stride) {
            return None;
        }
        let idx = delta / stride;
        (idx < self.calls.len()).then_some(idx)
    }

    /// Lock-free lookup of the polymorphic `MethodHandle` / `VarHandle` dispatch table attached
    /// to `ic`.
    #[inline]
    #[must_use]
    pub fn lookup_mh_dispatch(&self, ic: &CallIc) -> Option<&MhDispatchTable> {
        self.call_ic_index(ic)?;
        let ptr = ic.mh_ptr.load(Ordering::Acquire);
        if ptr == 0 {
            return None;
        }
        // SAFETY: `ptr` points to an immutable `Arc<MhDispatchTable>` retained in `self.owners`.
        Some(unsafe { &*(ptr as *const MhDispatchTable) })
    }

    /// Snapshots the current [`MhDispatchTable`] for `ic` if `ic` is still eligible for
    /// [`Self::upsert_mh_dispatch`] (`UNRESOLVED` or `MH_FAST` with
    /// `updates < MhDispatchTable::MAX_UPDATES_PER_SITE`). Returns `None` if `ic` does not belong
    /// to this table, is in an incompatible state, or is already update-saturated.
    #[inline]
    #[must_use]
    pub fn mh_dispatch_snapshot(&self, ic: &CallIc) -> Option<MhDispatchTable> {
        self.call_ic_index(ic)?;
        let state = ic.state.load(Ordering::Acquire);
        if state == CallIc::UNRESOLVED {
            return Some(MhDispatchTable::default());
        }
        if state != CallIc::MH_FAST {
            return None;
        }
        let tbl = self.lookup_mh_dispatch(ic).copied().unwrap_or_default();
        (tbl.updates < MhDispatchTable::MAX_UPDATES_PER_SITE).then_some(tbl)
    }

    /// Atomically inserts or updates a polymorphic `MethodHandle` / `VarHandle` dispatch entry on
    /// `ic` under `call_epoch` fencing (up to [`MH_DISPATCH_ENTRIES`] distinct entries and
    /// [`MhDispatchTable::MAX_UPDATES_PER_SITE`] total updates per site so retained owners stay
    /// strictly bounded).
    pub fn upsert_mh_dispatch(
        &self,
        expected_epoch: u64,
        ic: &CallIc,
        entry: MhDispatchEntry,
        owner: Arc<dyn Any + Send + Sync>,
    ) -> bool {
        let entry = entry.with_inline_flag();
        if entry.key_ptr == 0 {
            return false;
        }
        if self.call_ic_index(ic).is_none() {
            return false;
        }
        let Some(_lock_guard) = self.begin_populate_call(ic, expected_epoch) else {
            return false;
        };
        let state = ic.state.load(Ordering::Acquire);
        if state != CallIc::UNRESOLVED && state != CallIc::MH_FAST {
            return false;
        }
        let cur_ptr = if state == CallIc::MH_FAST {
            ic.mh_ptr.load(Ordering::Acquire)
        } else {
            0
        };
        let mut next = if cur_ptr != 0 {
            // SAFETY: `cur_ptr` points to an immutable `Arc<MhDispatchTable>` retained in `self.owners`.
            unsafe { *(cur_ptr as *const MhDispatchTable) }
        } else {
            MhDispatchTable::default()
        };
        if next.updates >= MhDispatchTable::MAX_UPDATES_PER_SITE {
            return false;
        }
        let mut replaced = false;
        for existing in next.entries.iter_mut().take(next.len) {
            if existing.key_ptr == entry.key_ptr
                && existing.expected_recv_tid == entry.expected_recv_tid
            {
                *existing = entry;
                replaced = true;
                break;
            }
        }
        if !replaced {
            if next.len >= MH_DISPATCH_ENTRIES {
                return false;
            }
            if let Some(dst) = next.entries.get_mut(next.len) {
                *dst = entry;
                next.len += 1;
            }
        }
        next.updates = next.updates.saturating_add(1);
        if self.call_epoch.load(Ordering::SeqCst) != expected_epoch {
            return false;
        }
        self.retain_owner(owner);
        let arc_table = Arc::new(next);
        let next_ptr = Arc::as_ptr(&arc_table) as usize;
        self.retain_owner(arc_table);
        ic.mh_ptr.store(next_ptr, Ordering::Release);
        ic.state.store(CallIc::MH_FAST, Ordering::Release);
        true
    }

    /// Looks up a previously cached fast-JIT entry point for a `CallIc::MEGAMORPHIC` site.
    #[inline]
    #[must_use]
    pub fn lookup_megamorphic(&self, ic_addr: usize, recv_tid: u32) -> Option<usize> {
        let guard = self
            .megamorphic
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&ic_addr)?.get(&recv_tid).copied()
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
        let ic_addr = std::ptr::from_ref(ic) as usize;
        if self.lookup_megamorphic(ic_addr, recv_tid) == Some(fn_ptr) {
            return false;
        }
        let Some(_lock_guard) = self.begin_populate_call(ic, expected_epoch) else {
            return false;
        };
        let items: Vec<(u32, usize)> = {
            let mut guard = self
                .megamorphic
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.call_epoch.load(Ordering::SeqCst) != expected_epoch {
                return false;
            }
            let site_map = guard.entry(ic_addr).or_default();
            if site_map.get(&recv_tid) == Some(&fn_ptr) {
                return false;
            }
            site_map.insert(recv_tid, fn_ptr);
            site_map.iter().map(|(&tid, &f)| (tid, f)).collect()
        };
        self.retain_owner(owner);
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
    /// Deduplicates in O(1) by raw allocation address so repeated recompilation/IC updates cannot
    /// grow `owners` without bound.
    pub fn retain_owner(&self, owner: Arc<dyn Any + Send + Sync>) {
        let new_addr = Arc::as_ptr(&owner).cast::<()>() as usize;
        let mut guard = self
            .owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.0.insert(new_addr) {
            guard.1.push(owner);
        }
    }

    /// Clears all strongly retained owner handles in this table and any bundled intra-module
    /// sub-tables.
    ///
    /// Must only be called during VM teardown once no thread can execute compiled code referencing
    /// this table, breaking `FastFunction -> FastIcTable -> owners -> FastFunction` cycles so
    /// executable arenas and GC-managed constant owners drop cleanly.
    pub fn clear_owners_recursive(&self) {
        let drained = {
            let mut guard = self
                .owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                sub.clear_owners_recursive();
            }
        }
        drop(drained);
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
    ) -> bool {
        if new_fn_ptr == 0 || new_fn_ptr == old_fn_ptr {
            return false;
        }
        self.replace_or_invalidate_target_addr(old_fn_ptr, Some((new_fn_ptr, new_owner)))
    }

    /// Returns `true` if any live `DIRECT_FAST`, `POLYMORPHIC_FAST`, or `MEGAMORPHIC` call IC in
    /// this table (or any bundled intra-module IC table) currently dispatches to `target_addr`.
    #[must_use]
    pub fn references_target_addr(&self, target_addr: usize) -> bool {
        if target_addr == 0 {
            return false;
        }
        for ic in &self.calls {
            match ic.state.load(Ordering::Acquire) {
                CallIc::DIRECT_FAST => {
                    if ic.fn_ptr.load(Ordering::Acquire) == target_addr {
                        return true;
                    }
                }
                CallIc::POLYMORPHIC_FAST => {
                    let pic_addr = ic.pic_ptr.load(Ordering::Acquire);
                    if pic_addr != 0 {
                        let count =
                            (ic.pic_count.load(Ordering::Acquire) as usize).min(PIC_ENTRIES);
                        // SAFETY: `pic_addr` is an immutable `Arc<CallIcPic>` retained in `owners`.
                        let pic = unsafe { &*(pic_addr as *const CallIcPic) };
                        if pic.fns.iter().take(count).any(|&f| f == target_addr) {
                            return true;
                        }
                    }
                }
                CallIc::MEGAMORPHIC => {
                    let ic_addr = std::ptr::from_ref(ic) as usize;
                    let guard = self
                        .megamorphic
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard
                        .get(&ic_addr)
                        .is_some_and(|site| site.values().any(|&f| f == target_addr))
                    {
                        return true;
                    }
                }
                CallIc::MH_FAST => {
                    if let Some(tbl) = self.lookup_mh_dispatch(ic)
                        && tbl
                            .entries
                            .iter()
                            .take(tbl.len)
                            .any(|e| e.fn_ptr == target_addr)
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                if sub.references_target_addr(target_addr) {
                    return true;
                }
            }
        }
        false
    }

    /// Collects all populated megamorphic `(method_ptr, bci, hot_entries)` profiles across this
    /// table and any bundled intra-module IC tables.
    #[must_use]
    #[expect(
        clippy::type_complexity,
        reason = "compact internal snapshot of (method_ptr, bci, [(tid, hits)]) per mega call site"
    )]
    pub fn all_megamorphic_profiles(&self, max_k: usize) -> Vec<(usize, u32, Vec<(u32, u32)>)> {
        let mut out = Vec::new();
        if let Some(locs) = self.call_site_locations.get() {
            for (idx, &(_, mptr, site_bci)) in locs.iter().enumerate() {
                if let Some(ic) = self.calls.get(idx)
                    && ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                {
                    let (entries, total) = ic.hot_megamorphic_targets(max_k);
                    if total > 0 && !entries.is_empty() {
                        out.push((mptr, site_bci, entries));
                    }
                }
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                out.extend(sub.all_megamorphic_profiles(max_k));
            }
        }
        out
    }

    /// Returns the distinct method pointers recorded at root (`scope_id == 0`) call sites across
    /// all bundled intra-module IC tables (even before any runtime misses occur on those sites).
    #[must_use]
    pub fn bundled_root_method_ptrs(&self) -> Vec<usize> {
        let mut out = Vec::new();
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                if let Some(locs) = sub.call_site_locations.get() {
                    for &(scope_id, mptr, _) in locs {
                        if scope_id == 0 && mptr != 0 && !out.contains(&mptr) {
                            out.push(mptr);
                        }
                    }
                }
            }
        }
        out
    }

    fn update_megamorphic_locked(
        &self,
        ic: &CallIc,
        old_fn_ptr: usize,
        replacement: Option<(usize, &Arc<dyn Any + Send + Sync>)>,
    ) -> bool {
        let ic_addr = std::ptr::from_ref(ic) as usize;
        let items: Option<Vec<(u32, usize)>> = {
            let mut guard = self
                .megamorphic
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(site_map) = guard.get_mut(&ic_addr) else {
                return false;
            };
            let mut changed = false;
            if let Some((new_fn_ptr, _)) = replacement {
                for fn_ptr in site_map.values_mut() {
                    if *fn_ptr == old_fn_ptr {
                        *fn_ptr = new_fn_ptr;
                        changed = true;
                    }
                }
            } else {
                site_map.retain(|_, &mut fn_ptr| {
                    if fn_ptr == old_fn_ptr {
                        changed = true;
                        false
                    } else {
                        true
                    }
                });
            }
            let next_items = changed.then(|| site_map.iter().map(|(&tid, &f)| (tid, f)).collect());
            if site_map.is_empty() {
                guard.remove(&ic_addr);
            }
            next_items
        };
        let Some(items) = items else {
            return false;
        };
        if items.is_empty() {
            ic.reset_locked();
            return true;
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
        true
    }

    fn update_polymorphic_locked(
        &self,
        ic: &CallIc,
        old_fn_ptr: usize,
        replacement: Option<(usize, &Arc<dyn Any + Send + Sync>)>,
    ) -> bool {
        let cur_pic_addr = ic.pic_ptr.load(Ordering::Acquire);
        if cur_pic_addr == 0 {
            return false;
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
            return false;
        }
        if next_count == 0 {
            ic.reset_locked();
            return true;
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
        true
    }

    fn update_mh_slot_locked(
        &self,
        ic: &CallIc,
        old_fn_ptr: usize,
        replacement: Option<(usize, &Arc<dyn Any + Send + Sync>)>,
    ) -> bool {
        if self.call_ic_index(ic).is_none() {
            return false;
        }
        let cur_ptr = ic.mh_ptr.load(Ordering::Acquire);
        if cur_ptr == 0 {
            return false;
        }
        // SAFETY: `cur_ptr` points to an immutable `Arc<MhDispatchTable>` in `self.owners`.
        let cur = unsafe { *(cur_ptr as *const MhDispatchTable) };
        let mut next = MhDispatchTable {
            entries: [MhDispatchEntry::default(); MH_DISPATCH_ENTRIES],
            len: 0,
            updates: cur.updates,
        };
        let mut changed = false;
        for mut entry in cur.entries.into_iter().take(cur.len) {
            if entry.fn_ptr == old_fn_ptr {
                changed = true;
                let Some((new_fn_ptr, _)) = replacement else {
                    continue;
                };
                entry.fn_ptr = new_fn_ptr;
            }
            if let Some(dst) = next.entries.get_mut(next.len) {
                *dst = entry.with_inline_flag();
                next.len += 1;
            }
        }
        if !changed {
            return false;
        }
        if next.len == 0 {
            ic.reset_locked();
            return true;
        }
        if let Some((_, new_owner)) = replacement {
            self.retain_owner(Arc::clone(new_owner));
        }
        let arc_table = Arc::new(next);
        let next_ptr = Arc::as_ptr(&arc_table) as usize;
        self.retain_owner(arc_table);
        ic.mh_ptr.store(next_ptr, Ordering::Release);
        true
    }

    #[expect(
        clippy::too_many_lines,
        reason = "dispatches target patching/invalidation across DIRECT, POLYMORPHIC, MEGAMORPHIC, MH_FAST, IndyIc, and bundled sub-tables"
    )]
    fn replace_or_invalidate_target_addr(
        &self,
        old_fn_ptr: usize,
        replacement: Option<(usize, &Arc<dyn Any + Send + Sync>)>,
    ) -> bool {
        if old_fn_ptr == 0 {
            return false;
        }
        let mut any_changed = false;
        for ic in &self.calls {
            let state = ic.state.load(Ordering::Acquire);
            match state {
                CallIc::DIRECT_FAST => {
                    if ic.fn_ptr.load(Ordering::Acquire) != old_fn_ptr
                        && ic.state.load(Ordering::Acquire) == CallIc::DIRECT_FAST
                    {
                        continue;
                    }
                    let _lock = CallIcLockGuard::acquire(ic);
                    match ic.state.load(Ordering::Acquire) {
                        CallIc::DIRECT_FAST if ic.fn_ptr.load(Ordering::Acquire) == old_fn_ptr => {
                            any_changed = true;
                            if let Some((new_fn_ptr, new_owner)) = replacement {
                                self.retain_owner(Arc::clone(new_owner));
                                ic.fn_ptr.store(new_fn_ptr, Ordering::Release);
                            } else {
                                ic.reset_locked();
                            }
                        }
                        CallIc::POLYMORPHIC_FAST => {
                            if self.update_polymorphic_locked(ic, old_fn_ptr, replacement) {
                                any_changed = true;
                            }
                        }
                        CallIc::MEGAMORPHIC
                            if self.update_megamorphic_locked(ic, old_fn_ptr, replacement) =>
                        {
                            any_changed = true;
                        }
                        _ => {}
                    }
                }
                CallIc::POLYMORPHIC_FAST => {
                    let pic_addr = ic.pic_ptr.load(Ordering::Acquire);
                    // Inspect all `PIC_ENTRIES` non-zero slots rather than gating on a separately
                    // loaded `pic_count`, and recheck if `ic` concurrently promoted to megamorphic.
                    let needs_lock = if pic_addr == 0 {
                        ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                    } else {
                        // SAFETY: `pic_addr` is an immutable `Arc<CallIcPic>` retained in `owners`.
                        let pic = unsafe { &*(pic_addr as *const CallIcPic) };
                        pic.fns.contains(&old_fn_ptr)
                            || ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                    };
                    if !needs_lock {
                        continue;
                    }
                    let _lock = CallIcLockGuard::acquire(ic);
                    match ic.state.load(Ordering::Acquire) {
                        CallIc::POLYMORPHIC_FAST => {
                            if self.update_polymorphic_locked(ic, old_fn_ptr, replacement) {
                                any_changed = true;
                            }
                        }
                        CallIc::MEGAMORPHIC
                            if self.update_megamorphic_locked(ic, old_fn_ptr, replacement) =>
                        {
                            any_changed = true;
                        }
                        _ => {}
                    }
                }
                CallIc::MEGAMORPHIC => {
                    let ic_addr = std::ptr::from_ref(ic) as usize;
                    let has_match = {
                        let guard = self
                            .megamorphic
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard
                            .get(&ic_addr)
                            .is_some_and(|site| site.values().any(|&f| f == old_fn_ptr))
                    };
                    if !has_match {
                        continue;
                    }
                    let _lock = CallIcLockGuard::acquire(ic);
                    if ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                        && self.update_megamorphic_locked(ic, old_fn_ptr, replacement)
                    {
                        any_changed = true;
                    }
                }
                CallIc::MH_FAST => {
                    let has_match = self.lookup_mh_dispatch(ic).is_some_and(|tbl| {
                        tbl.entries
                            .iter()
                            .take(tbl.len)
                            .any(|e| e.fn_ptr == old_fn_ptr)
                    });
                    if !has_match {
                        continue;
                    }
                    let _lock = CallIcLockGuard::acquire(ic);
                    if ic.state.load(Ordering::Acquire) == CallIc::MH_FAST
                        && self.update_mh_slot_locked(ic, old_fn_ptr, replacement)
                    {
                        any_changed = true;
                    }
                }
                _ => {}
            }
        }
        for ic in &self.indys {
            if ic.update_or_reset_fn_ptr(old_fn_ptr, replacement.map(|(p, _)| p)) {
                if let Some((_, new_owner)) = replacement {
                    self.retain_owner(Arc::clone(new_owner));
                }
                any_changed = true;
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                if sub.replace_or_invalidate_target_addr(old_fn_ptr, replacement) {
                    any_changed = true;
                }
            }
        }
        any_changed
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
            let _lock = CallIcLockGuard::acquire(ic);
            ic.reset_locked();
        }
        for ic in &self.indys {
            ic.reset();
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                sub.reset_calls();
            }
        }
    }

    /// Returns `true` if any populated `CallIc`, `AllocIc`, or `TypeCheckIc` slot in this table
    /// caches a `type_id` matched by `contains_type_id`.
    #[must_use]
    pub fn references_type_ids(&self, contains_type_id: impl Fn(u32) -> bool) -> bool {
        self.references_type_ids_dyn(&contains_type_id)
    }

    fn references_type_ids_dyn(&self, contains_type_id: &dyn Fn(u32) -> bool) -> bool {
        for ic in &self.calls {
            match ic.state.load(Ordering::Acquire) {
                CallIc::POLYMORPHIC_FAST => {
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
                CallIc::MH_FAST => {
                    if let Some(tbl) = self.lookup_mh_dispatch(ic) {
                        for entry in tbl.entries.iter().take(tbl.len) {
                            if entry.expected_recv_tid != 0
                                && contains_type_id(entry.expected_recv_tid)
                            {
                                return true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        {
            let mega = self
                .megamorphic
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for site in mega.values() {
                for &tid in site.keys() {
                    if tid != 0 && contains_type_id(tid) {
                        return true;
                    }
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
                for slot in ic.pos_tids.iter().chain(ic.neg_tids.iter()) {
                    let cached = slot.load(Ordering::Acquire);
                    if cached != 0 && contains_type_id(cached) {
                        return true;
                    }
                }
            }
        }
        for ic in &self.aastores {
            for slot in [&ic.pair0, &ic.pair1] {
                let packed = slot.load(Ordering::Acquire);
                if packed != 0 {
                    let arr_tid = (packed >> 32) as u32;
                    let val_tid = packed as u32;
                    if (arr_tid != 0 && contains_type_id(arr_tid))
                        || (val_tid != 0 && contains_type_id(val_tid))
                    {
                        return true;
                    }
                }
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                if sub.references_type_ids_dyn(contains_type_id) {
                    return true;
                }
            }
        }
        false
    }

    /// Records raw `*const Class` pointers whose mirrors must be visited while any frame using
    /// this IC table is active on a thread stack (also propagated to bundled sub-tables).
    pub fn set_pinned_frame_class_ptrs(&self, ptrs: Box<[usize]>) {
        if ptrs.is_empty() {
            return;
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                let _ = sub.pinned_frame_class_ptrs.set(ptrs.clone());
            }
        }
        let _ = self.pinned_frame_class_ptrs.set(ptrs);
    }

    /// Returns raw `*const Class` pointers of unloadable classes pinned while this IC table is
    /// active on a thread stack (empty slice on the common path).
    #[inline]
    #[must_use]
    pub fn pinned_frame_class_ptrs(&self) -> &[usize] {
        self.pinned_frame_class_ptrs
            .get()
            .map_or(&[], std::ops::Deref::deref)
    }

    /// Resets all call/indy/ldc sites and any allocation or type-check sites matching an unloaded
    /// `type_id` so recycled `TypeTable` IDs or unloaded class constants can never dangle.
    pub fn reset_for_unloaded_types(&self, contains_type_id: impl Fn(u32) -> bool) {
        self.reset_for_unloaded_types_dyn(&contains_type_id);
    }

    fn reset_for_unloaded_types_dyn(&self, contains_type_id: &dyn Fn(u32) -> bool) {
        self.reset_calls();
        for ic in &self.ldcs {
            ic.value.store(0, Ordering::Release);
        }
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
                for slot in ic.pos_tids.iter().chain(ic.neg_tids.iter()) {
                    slot.store(0, Ordering::Release);
                }
            } else {
                for slot in ic.pos_tids.iter().chain(ic.neg_tids.iter()) {
                    let cached = slot.load(Ordering::Acquire);
                    if cached != 0 && contains_type_id(cached) {
                        slot.store(0, Ordering::Release);
                    }
                }
            }
        }
        for ic in &self.aastores {
            for slot in [&ic.pair0, &ic.pair1] {
                let packed = slot.load(Ordering::Acquire);
                if packed != 0 {
                    let arr_tid = (packed >> 32) as u32;
                    let val_tid = packed as u32;
                    if (arr_tid != 0 && contains_type_id(arr_tid))
                        || (val_tid != 0 && contains_type_id(val_tid))
                    {
                        slot.store(0, Ordering::Release);
                    }
                }
            }
        }
        if let Some(bundled) = self.bundled_ic_tables.get() {
            for sub in bundled {
                sub.reset_for_unloaded_types_dyn(contains_type_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indy_ic_update_or_reset_and_cold_hits_preserve_payload() {
        let table = FastIcTable::new(0, 0, 0, 0, 0, 2, Vec::new());
        let owner1: Arc<dyn Any + Send + Sync> = Arc::new(1u64);
        let owner2: Arc<dyn Any + Send + Sync> = Arc::new(2u64);

        // Slot 0: DIRECT_STATIC_FAST pointing to 0x1000 with payload 0xDEAD_BEEF.
        let ic0 = table.indys.first().expect("indy slot 0");
        ic0.payload.store(0xDEAD_BEEF, Ordering::Release);
        ic0.fn_ptr.store(0x1000, Ordering::Release);
        ic0.state
            .store(IndyIc::DIRECT_STATIC_FAST, Ordering::Release);
        // Incrementing `cold_hits` must never touch `payload`.
        assert_eq!(ic0.cold_hits.fetch_add(1, Ordering::Relaxed), 0);
        assert_eq!(ic0.payload.load(Ordering::Acquire), 0xDEAD_BEEF);

        // Slot 1: DIRECT_RECEIVER_FAST pointing to 0x2000 (unrelated target).
        let ic1 = table.indys.get(1).expect("indy slot 1");
        ic1.fn_ptr.store(0x2000, Ordering::Release);
        ic1.state
            .store(IndyIc::DIRECT_RECEIVER_FAST, Ordering::Release);

        // Replacing 0x1000 -> 0x3000 updates slot 0 and preserves slot 1.
        assert!(table.replace_target_addr(0x1000, 0x3000, &owner2));
        assert_eq!(ic0.state_value(), IndyIc::DIRECT_STATIC_FAST);
        assert_eq!(ic0.fn_ptr.load(Ordering::Acquire), 0x3000);
        assert_eq!(ic1.fn_ptr.load(Ordering::Acquire), 0x2000);

        // Invalidating 0x3000 resets slot 0 to UNRESOLVED and clears fn_ptr & cold_hits,
        // without disturbing slot 1.
        let _ = owner1;
        table.invalidate_target_addr(0x3000);
        assert_eq!(ic0.state_value(), IndyIc::UNRESOLVED);
        assert_eq!(ic0.fn_ptr.load(Ordering::Acquire), 0);
        assert_eq!(ic0.cold_hits.load(Ordering::Acquire), 0);
        assert_eq!(ic1.state_value(), IndyIc::DIRECT_RECEIVER_FAST);
        assert_eq!(ic1.fn_ptr.load(Ordering::Acquire), 0x2000);
    }

    #[test]
    fn mh_dispatch_reset_calls_clears_mh_slots_and_rejects_stale_epoch() {
        let table = FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new());
        let ic = table.calls.first().expect("call slot 0");
        let epoch0 = table.call_epoch();
        let entry_a = MhDispatchEntry {
            key_ptr: 0xAA00,
            fn_ptr: 0x1111,
            ..Default::default()
        };
        let entry_b = MhDispatchEntry {
            key_ptr: 0xBB00,
            fn_ptr: 0x2222,
            ..Default::default()
        };

        assert!(table.upsert_mh_dispatch(epoch0, ic, entry_a, Arc::new(1u8)));
        assert_eq!(ic.state_value(), CallIc::MH_FAST);
        let tbl = table.lookup_mh_dispatch(ic).expect("mh dispatch table");
        assert_eq!(tbl.len, 1);
        assert_eq!(tbl.entries[0].key_ptr, 0xAA00);

        // Resetting calls must clear `mh_slots` and advance `call_epoch`.
        table.reset_calls();
        assert_eq!(ic.state_value(), CallIc::UNRESOLVED);
        assert!(table.lookup_mh_dispatch(ic).is_none());

        // Stale epoch must be rejected.
        assert!(!table.upsert_mh_dispatch(epoch0, ic, entry_b, Arc::new(2u8)));
        assert_eq!(ic.state_value(), CallIc::UNRESOLVED);

        // Fresh epoch must start from an empty table (not cloning pre-reset `entry_a`).
        let epoch1 = table.call_epoch();
        assert!(table.upsert_mh_dispatch(epoch1, ic, entry_b, Arc::new(3u8)));
        let tbl2 = table.lookup_mh_dispatch(ic).expect("fresh mh table");
        assert_eq!(tbl2.len, 1);
        assert_eq!(tbl2.entries[0].key_ptr, 0xBB00);
    }

    #[test]
    fn mh_dispatch_snapshot_and_can_accept_respect_slot_and_update_limits() {
        let table = FastIcTable::new(0, 0, 0, 0, 2, 0, Vec::new());
        let ic0 = table.calls.first().expect("call slot 0");
        let ic1 = table.calls.get(1).expect("call slot 1");
        let epoch = table.call_epoch();

        // Unresolved site accepts any non-zero key.
        let snap0 = table
            .mh_dispatch_snapshot(ic0)
            .expect("unresolved snapshot");
        assert!(snap0.can_accept(0x1000, 0));
        assert!(!snap0.can_accept(0, 0));

        // Fill all MH_DISPATCH_ENTRIES slots.
        for i in 0..MH_DISPATCH_ENTRIES {
            let key = 0x1000 + i * 0x100;
            let entry = MhDispatchEntry {
                key_ptr: key,
                fn_ptr: 0x5000 + i,
                ..Default::default()
            };
            assert!(table.upsert_mh_dispatch(epoch, ic0, entry, Arc::new(i)));
        }
        let full_snap = table.mh_dispatch_snapshot(ic0).expect("full snapshot");
        // Existing keys can still be replaced while under MAX_UPDATES_PER_SITE.
        assert!(full_snap.can_accept(0x1000, 0));
        // A 5th distinct key (or distinct recv_tid for an existing key) is rejected before compile.
        assert!(!full_snap.can_accept(0x9999, 0));
        assert!(!full_snap.can_accept(0x1000, 77));

        // Saturate update budget on ic1 via repeated replacements (like MutableCallSite.setTarget).
        for step in 0..MhDispatchTable::MAX_UPDATES_PER_SITE {
            let snap = table.mh_dispatch_snapshot(ic1).expect("below update limit");
            assert!(snap.can_accept(0x2000, 0));
            let entry = MhDispatchEntry {
                key_ptr: 0x2000,
                fn_ptr: 0x6000 + step as usize,
                ..Default::default()
            };
            assert!(table.upsert_mh_dispatch(epoch, ic1, entry, Arc::new(step)));
        }
        // Once MAX_UPDATES_PER_SITE is reached, snapshot returns None and upsert rejects.
        assert!(table.mh_dispatch_snapshot(ic1).is_none());
        let extra = MhDispatchEntry {
            key_ptr: 0x2000,
            fn_ptr: 0x7777,
            ..Default::default()
        };
        assert!(!table.upsert_mh_dispatch(epoch, ic1, extra, Arc::new(999u32)));
    }

    #[test]
    fn mh_dispatch_references_target_addr_type_ids_and_foreign_ic() {
        let table = FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new());
        let ic = table.calls.first().expect("call slot 0");
        let epoch = table.call_epoch();
        let entry = MhDispatchEntry {
            key_ptr: 0xAA00,
            fn_ptr: 0x1234,
            expected_recv_tid: 777,
            ..Default::default()
        };
        assert!(table.upsert_mh_dispatch(epoch, ic, entry, Arc::new(1u8)));

        assert!(!table.references_target_addr(0));
        assert!(table.references_target_addr(0x1234));
        assert!(!table.references_target_addr(0x9999));

        assert!(table.references_type_ids(|tid| tid == 777));
        assert!(!table.references_type_ids(|tid| tid == 888));

        // Foreign CallIc not owned by `table` returns None / false cleanly.
        let other_table = FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new());
        let foreign_ic = other_table.calls.first().expect("foreign slot 0");
        assert!(table.lookup_mh_dispatch(foreign_ic).is_none());
        assert!(table.mh_dispatch_snapshot(foreign_ic).is_none());
        assert!(!table.upsert_mh_dispatch(epoch, foreign_ic, entry, Arc::new(2u8)));
    }

    #[test]
    fn clear_owners_recursive_breaks_cycles_including_bundled_tables() {
        let root = Arc::new(FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new()));
        let sub = Arc::new(FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new()));
        let sentinel = Arc::new(42u64);
        let weak_root = Arc::downgrade(&root);
        let weak_sub = Arc::downgrade(&sub);
        let weak_sentinel = Arc::downgrade(&sentinel);

        root.set_bundled_ic_tables(vec![Arc::clone(&sub)], vec![0x10], vec![0x20]);
        // Create both a self-cycle on `root` and a cross-cycle from `sub` back to `root`.
        root.retain_owner(root.clone());
        sub.retain_owner(root.clone());
        sub.retain_owner(sentinel.clone());
        drop(sentinel);
        drop(sub);

        assert!(weak_sentinel.strong_count() > 0);
        root.clear_owners_recursive();
        drop(root);

        assert_eq!(weak_root.strong_count(), 0);
        assert_eq!(weak_sub.strong_count(), 0);
        assert_eq!(weak_sentinel.strong_count(), 0);
    }

    #[test]
    fn reset_for_unloaded_types_clears_ldcs_and_pinned_frame_classes_propagate() {
        let root = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            2,
            0,
            0,
            Vec::new(),
        ));
        let sub = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            1,
            0,
            0,
            Vec::new(),
        ));
        root.set_bundled_ic_tables(vec![Arc::clone(&sub)], vec![0x10], vec![0x20]);
        root.set_pinned_frame_class_ptrs(vec![0xABCD, 0xEF01].into_boxed_slice());
        assert_eq!(root.pinned_frame_class_ptrs(), &[0xABCD, 0xEF01]);
        assert_eq!(sub.pinned_frame_class_ptrs(), &[0xABCD, 0xEF01]);

        let ldc0 = root.ldcs.first().expect("root ldc 0");
        let ldc1 = root.ldcs.get(1).expect("root ldc 1");
        let sub_ldc0 = sub.ldcs.first().expect("sub ldc 0");
        ldc0.value.store(0x1111, Ordering::Release);
        ldc1.value.store(0x2222, Ordering::Release);
        sub_ldc0.value.store(0x3333, Ordering::Release);

        root.reset_for_unloaded_types(|_| false);

        assert_eq!(ldc0.value.load(Ordering::Acquire), 0);
        assert_eq!(ldc1.value.load(Ordering::Acquire), 0);
        assert_eq!(sub_ldc0.value.load(Ordering::Acquire), 0);
    }
}
