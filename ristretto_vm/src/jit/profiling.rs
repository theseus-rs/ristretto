use super::FastDashMap;
#[cfg(target_family = "wasm")]
use super::FastInvocationEntry;
use super::inliner::VmInlineProvider;
use super::policy::is_jdk_class_name;
use super::{Compiler, FastCacheEntry, OsrCacheKey, RetiredFastEntry, cache_key};
use crate::VM;
use ristretto_classloader::{Class, Method};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReoptActivityState {
    Pending,
    Active,
    IdleExpired,
}

pub(super) fn poll_reopt_activity(
    slot: &portable_atomic::AtomicU64,
    cur_raw: u32,
    min_delta: u32,
    max_polls: u16,
    count_all_polls: bool,
) -> ReoptActivityState {
    let cur = cur_raw.max(1);
    let packed = slot.load(std::sync::atomic::Ordering::Relaxed);
    let prev = u32::try_from(packed & 0xFFFF_FFFF).unwrap_or(0);
    let accum = u32::try_from((packed >> 32) & 0xFFFF).unwrap_or(0);
    let polls = u16::try_from(packed >> 48).unwrap_or(u16::MAX);
    if prev == 0 {
        slot.store(u64::from(cur), std::sync::atomic::Ordering::Relaxed);
        return ReoptActivityState::Pending;
    }
    let delta = cur.wrapping_sub(prev);
    if delta == 0 {
        let next_polls = polls.saturating_add(1);
        if next_polls >= max_polls {
            slot.store(0, std::sync::atomic::Ordering::Relaxed);
            return ReoptActivityState::IdleExpired;
        }
        let next_packed =
            (u64::from(next_polls) << 48) | (u64::from(accum) << 32) | u64::from(prev);
        slot.store(next_packed, std::sync::atomic::Ordering::Relaxed);
        return ReoptActivityState::Pending;
    }
    let new_accum = accum.saturating_add(delta).min(u32::from(u16::MAX));
    if new_accum >= min_delta {
        let next_packed = (u64::from(new_accum) << 32) | u64::from(cur);
        slot.store(next_packed, std::sync::atomic::Ordering::Relaxed);
        return ReoptActivityState::Active;
    }
    let next_polls = if count_all_polls {
        polls.saturating_add(1)
    } else {
        0
    };
    if count_all_polls && next_polls >= max_polls {
        slot.store(0, std::sync::atomic::Ordering::Relaxed);
        return ReoptActivityState::IdleExpired;
    }
    let next_packed = (u64::from(next_polls) << 48) | (u64::from(new_accum) << 32) | u64::from(cur);
    slot.store(next_packed, std::sync::atomic::Ordering::Relaxed);
    ReoptActivityState::Pending
}

pub(super) fn tier2_call_threshold(class_name: &str, batch_enabled: bool, tier: u8) -> u32 {
    tier2_call_threshold_with_stress(
        class_name,
        batch_enabled,
        tier,
        super::policy::jit_stress_xcomp_enabled(),
    )
}

fn tier2_call_threshold_with_stress(
    class_name: &str,
    batch_enabled: bool,
    tier: u8,
    stress_xcomp: bool,
) -> u32 {
    if stress_xcomp {
        return 1;
    }
    if is_jdk_class_name(class_name) {
        if cfg!(target_family = "wasm") {
            65_536
        } else {
            32
        }
    } else if batch_enabled {
        if cfg!(target_family = "wasm") {
            if tier == 1 { 65_536 } else { 2_048 }
        } else {
            8
        }
    } else {
        4
    }
}

pub(super) struct ReadyReopt {
    class: Arc<Class>,
    method: Arc<Method>,
    func: Arc<ristretto_jit::fast::FastFunction>,
    pic_heal_ready: bool,
    t1_ready: bool,
}

pub(super) fn collect_inlined_class_ptrs(
    function: &ristretto_jit::fast::FastFunction,
    inliner: &VmInlineProvider<'_>,
) -> Vec<usize> {
    let mut ptrs: Vec<usize> = Vec::new();
    let mut pinned_classes: Vec<Arc<Class>> = Vec::new();
    let mut pinned_ptrs: Vec<usize> = Vec::new();
    let root_class = inliner.root_class();
    let root_unloadable_non_weak = root_class.is_unloadable() && !root_class.is_weak_hidden();

    let mut push_cls = |cls: &Arc<Class>| {
        let cls_ptr = Arc::as_ptr(cls) as usize;
        if !ptrs.contains(&cls_ptr) {
            ptrs.push(cls_ptr);
        }
        // Any unloadable class referenced by this compiled function's code (inlined methods,
        // embedded constants, or speculative `type_id` guards) that is not kept alive by the root
        // frame's own defining loader (e.g. JEP 371 weak hidden classes, or unloadable classes
        // referenced from a permanent root frame) must have its mirror visited while this frame is
        // live on any thread stack so it cannot unload or recycle its `type_id` mid-execution.
        let kept_alive_by_root_loader = root_unloadable_non_weak
            && !cls.is_weak_hidden()
            && crate::fast_jit::same_class_loader(root_class, cls);
        if cls.is_unloadable()
            && !Arc::ptr_eq(cls, root_class)
            && !kept_alive_by_root_loader
            && !pinned_ptrs.contains(&cls_ptr)
        {
            pinned_ptrs.push(cls_ptr);
            pinned_classes.push(Arc::clone(cls));
        }
    };
    let mut push_owner = |owner_ptr: usize| {
        if let Some(owner) = inliner.by_ptr.get(&owner_ptr) {
            push_cls(&owner.class);
            if let Some(thunk) = &owner.mh_thunk {
                for cls in &thunk.referenced_classes {
                    push_cls(cls);
                }
            }
        }
    };
    let table = function.ic_table();
    for frame in &table.inline_frames {
        push_owner(frame.class_ptr);
    }
    for &owner_ptr in table.bundled_class_ptrs() {
        push_owner(owner_ptr);
    }
    for sub in table.bundled_ic_tables() {
        for frame in &sub.inline_frames {
            push_owner(frame.class_ptr);
        }
    }
    // Also inspect all unloadable classes exposed through `inliner.by_ptr` (speculative `type_id`
    // guards, `resolve_exact_type_id`, `resolve_alloc_info`, `IndySite`, and MH thunk references)
    // so every unloadable dependency is both evicted on unload and kept alive while active on a stack.
    for owner in inliner.by_ptr.values() {
        if owner.class.is_unloadable() {
            push_cls(&owner.class);
        }
        if let Some(thunk) = &owner.mh_thunk {
            for cls in &thunk.referenced_classes {
                if cls.is_unloadable() {
                    push_cls(cls);
                }
            }
        }
    }
    for cls_ptr in inliner.pending_unloadable_class_ptrs() {
        if !ptrs.contains(&cls_ptr) {
            ptrs.push(cls_ptr);
        }
    }
    if !pinned_ptrs.is_empty() {
        let retained: Arc<dyn std::any::Any + Send + Sync> = Arc::new(pinned_classes);
        table.retain_owner(Arc::clone(&retained));
        for sub in table.bundled_ic_tables() {
            sub.retain_owner(Arc::clone(&retained));
        }
        table.set_pinned_frame_class_ptrs(pinned_ptrs.into_boxed_slice());
    }
    ptrs
}

pub(super) fn evict_cache_for_unloaded<K: Clone + Eq + std::hash::Hash>(
    cache: &FastDashMap<K, FastCacheEntry>,
    retired: &mut Vec<RetiredFastEntry>,
    evicted_addrs: &mut Vec<usize>,
    unloaded_class_ptrs: &ahash::AHashSet<usize>,
    unloaded_type_ids: &ahash::AHashSet<u32>,
    method_key_of: impl Fn(&K) -> usize,
) -> Vec<K> {
    let mut evict_drop = Vec::new();
    let mut evict_retire = Vec::new();
    for entry in cache {
        let val = entry.value();
        let belongs_to_unloaded = unloaded_class_ptrs.contains(&val.declaring_class_ptr)
            || val
                .inlined_class_ptrs
                .iter()
                .any(|p| unloaded_class_ptrs.contains(p));
        if belongs_to_unloaded {
            if let Some(func) = &val.function {
                evicted_addrs.push(func.entry_point_addr());
                func.ic_table()
                    .reset_for_unloaded_types(|tid| unloaded_type_ids.contains(&tid));
            }
            evict_drop.push(entry.key().clone());
        } else if let Some(func) = &val.function
            && func
                .ic_table()
                .references_type_ids(|tid| unloaded_type_ids.contains(&tid))
        {
            func.ic_table()
                .reset_for_unloaded_types(|tid| unloaded_type_ids.contains(&tid));
            evict_retire.push((
                entry.key().clone(),
                val.declaring_class_ptr,
                val.inlined_class_ptrs.clone(),
                func.clone(),
            ));
        }
    }
    for key in &evict_drop {
        cache.remove(key);
    }
    for (key, decl_ptr, inlined, func) in evict_retire {
        let mkey = method_key_of(&key);
        cache.remove(&key);
        retired.push((mkey, decl_ptr, inlined, func));
    }
    evict_drop
}

impl Compiler {
    /// Records a concrete observed receiver Immix `type_id` at polymorphic call site
    /// `(method_ptr, bci)` for Tier-2 monomorphic/bimorphic/grouped speculative inlining.
    pub(crate) fn record_call_receiver(&self, method_ptr: usize, bci: u32, type_id: u32) {
        if method_ptr == 0 || type_id == 0 || type_id == u32::MAX {
            return;
        }
        let mut entry = self
            .observed_call_receivers
            .entry((method_ptr, bci))
            .or_default();
        let rec = entry.value_mut();
        let len = usize::from(rec.len);
        if rec.tids.get(..len).is_some_and(|s| s.contains(&type_id)) {
            return;
        }
        if let Some(slot) = rec.tids.get_mut(len) {
            *slot = type_id;
            rec.len += 1;
            if rec.len > 8 {
                rec.megamorphic = true;
            }
            rec.last_modified_gen = self
                .observed_receivers_gen
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .wrapping_add(1);
        } else if !rec.megamorphic {
            rec.megamorphic = true;
            rec.last_modified_gen = self
                .observed_receivers_gen
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .wrapping_add(1);
        }
    }

    /// Returns accumulated observed receiver `type_id`s at `(method_ptr, bci)` (empty if none or
    /// megamorphic).
    pub(crate) fn observed_call_receivers(&self, method_ptr: usize, bci: u32) -> Vec<u32> {
        let Some(entry) = self.observed_call_receivers.get(&(method_ptr, bci)) else {
            return Vec::new();
        };
        let rec = *entry.value();
        if rec.megamorphic {
            return Vec::new();
        }
        rec.tids.get(..usize::from(rec.len)).unwrap_or(&[]).to_vec()
    }

    /// Returns up to 24 accumulated observed receiver `type_id`s at `(method_ptr, bci)`, including
    /// sites that crossed the 8-class megamorphic threshold (used for grouped method-monomorphic /
    /// bimorphic specialization).
    pub(crate) fn observed_call_receivers_all(&self, method_ptr: usize, bci: u32) -> Vec<u32> {
        let Some(entry) = self.observed_call_receivers.get(&(method_ptr, bci)) else {
            return Vec::new();
        };
        let rec = *entry.value();
        rec.tids.get(..usize::from(rec.len)).unwrap_or(&[]).to_vec()
    }

    /// Returns `true` if `(method_ptr, bci)` has already been observed as megamorphic (more than 8
    /// distinct concrete receiver classes) so Tier-2 avoids naive polymorphic guarded inlining.
    pub(crate) fn is_call_site_megamorphic(&self, method_ptr: usize, bci: u32) -> bool {
        let Some(entry) = self.observed_call_receivers.get(&(method_ptr, bci)) else {
            return false;
        };
        entry.value().megamorphic
    }

    /// Maximum deoptimization traps before blacklisting a method back to the interpreter.
    pub(super) const MAX_DEOPTS_BEFORE_INTERP: u32 = 4;

    /// Returns `true` if `method_ptr` has reached the deoptimization blacklist threshold.
    #[inline]
    pub(super) fn is_deopt_blacklisted(&self, method_ptr: usize) -> bool {
        self.deopt_counts
            .get(&method_ptr)
            .is_some_and(|entry| entry.value().1 >= Self::MAX_DEOPTS_BEFORE_INTERP)
    }

    /// Handles a Register-VM deoptimization trap for `(class, method)`, evicting/retiring the
    /// deoptimized compiled entry and any OSR entries, redirecting caller `CallIc`s, keeping
    /// `Method::jit_gate_flags()` synchronized, and preventing infinite deopt loops.
    pub(crate) fn on_deopt(&self, class: &Arc<Class>, method: &Arc<Method>) {
        let method_ptr = cache_key(method);
        let declaring_class_ptr = Arc::as_ptr(class) as usize;
        let count = {
            let mut c = self
                .deopt_counts
                .entry(method_ptr)
                .or_insert((declaring_class_ptr, 0));
            c.0 = declaring_class_ptr;
            c.1 = c.1.saturating_add(1);
            c.1
        };
        let blacklisted = count >= Self::MAX_DEOPTS_BEFORE_INTERP;
        let mut retired = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = if blacklisted {
            self.fast_cache_has_entries
                .store(true, std::sync::atomic::Ordering::Release);
            self.reopt_candidate_methods.remove(&method_ptr);
            self.fast_cache
                .insert(method_ptr, FastCacheEntry::rejected(declaring_class_ptr))
        } else {
            self.fast_cache.remove(&method_ptr).map(|(_, v)| v)
        };
        if let Some(old_entry) = removed {
            self.retire_replaced_entry(&mut retired, method_ptr, old_entry, true, None);
        }

        // Evict/retire all OSR entries for `method_ptr` and keep `osr_bci_index` synchronized so
        // deoptimizing OSR loops either recompile (below threshold) or stay in the interpreter
        // (once blacklisted) instead of trapping on every backedge indefinitely.
        let osr_keys: Vec<OsrCacheKey> = self
            .osr_cache
            .iter()
            .filter(|entry| entry.key().0 == method_ptr)
            .map(|entry| entry.key().clone())
            .collect();
        for osr_key in osr_keys {
            let old_osr = if blacklisted {
                self.osr_bci_index.insert((osr_key.0, osr_key.1), false);
                self.osr_cache
                    .insert(osr_key, FastCacheEntry::rejected(declaring_class_ptr))
            } else {
                self.osr_bci_index.remove(&(osr_key.0, osr_key.1));
                self.osr_cache.remove(&osr_key).map(|(_, v)| v)
            };
            if let Some(old_entry) = old_osr {
                self.retire_replaced_entry(&mut retired, method_ptr, old_entry, true, None);
            }
        }
        let osr_bci_keys: Vec<(usize, usize)> = self
            .osr_bci_index
            .iter()
            .filter(|entry| entry.key().0 == method_ptr)
            .map(|entry| *entry.key())
            .collect();
        for bci_key in osr_bci_keys {
            if blacklisted {
                self.osr_bci_index.insert(bci_key, false);
            } else {
                self.osr_bci_index.remove(&bci_key);
            }
        }

        method.clear_jit_gate_flag(Method::JIT_GATE_FAST_COMPILED);
        if blacklisted {
            method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
        }
        self.bump_fast_cache_epoch();
        drop(retired);
    }

    /// Returns the currently compiled tier (`1..=4`) of `method`, if cached.
    #[must_use]
    pub(crate) fn compiled_tier(&self, method: &Arc<Method>) -> Option<u8> {
        let key = cache_key(method);
        self.fast_cache
            .get(&key)?
            .function
            .as_ref()
            .map(|f| f.tier())
    }

    /// Merges newly observed megamorphic receiver hit counts into the cumulative site profile and
    /// returns the top `max_k` receivers meeting the `1 / share_denom` share floor.
    pub(crate) fn merge_and_select_mega_targets(
        &self,
        method_key: usize,
        bci: u32,
        fresh_entries: &[(u32, u32)],
        max_k: usize,
        share_denom: u64,
    ) -> Vec<u32> {
        self.merge_mega_profile(method_key, bci, fresh_entries, share_denom);
        self.select_cached_mega_targets(method_key, bci, max_k, share_denom)
    }

    /// Merges fresh megamorphic receiver counts into `observed_mega_hits` without compiling.
    ///
    /// Filters ultra-cold noise per phase before insertion and normalizes existing Phase-1
    /// receiver weights up to the fresh Phase-2 miss volume (`1:1`) before adding so
    /// already-specialized hot receivers (which bypassed the fallback miss counter) keep their
    /// proportional share and are never evicted by subsequent phase merges.
    pub(crate) fn merge_mega_profile(
        &self,
        method_key: usize,
        bci: u32,
        fresh_entries: &[(u32, u32)],
        share_denom: u64,
    ) {
        let fresh_total: u64 = fresh_entries
            .iter()
            .filter(|&&(tid, hits)| tid != 0 && hits != 0)
            .map(|&(_, hits)| u64::from(hits))
            .sum();
        if fresh_total == 0 {
            return;
        }
        let mut entry = self
            .observed_mega_hits
            .entry((method_key, bci))
            .or_default();
        let existing_total: u64 = entry.values().copied().sum();
        let is_miss_merge = existing_total > 0;
        if is_miss_merge && fresh_total > existing_total {
            let fresh_u128 = u128::from(fresh_total);
            let existing_u128 = u128::from(existing_total);
            let max_w = u128::from(u64::MAX / 4);
            for w in entry.values_mut() {
                let scaled = (u128::from(*w) * fresh_u128 / existing_u128).min(max_w);
                *w = u64::try_from(scaled).unwrap_or(u64::MAX / 4).max(1);
            }
        }
        for &(tid, hits) in fresh_entries {
            if tid == 0 || hits == 0 {
                continue;
            }
            let hits_u64 = u64::from(hits);
            if hits_u64.saturating_mul(share_denom) < fresh_total
                && !(is_miss_merge && hits >= 4_096)
            {
                continue;
            }
            let slot = entry.entry(tid).or_insert(0);
            *slot = slot.saturating_add(hits_u64);
        }
    }

    /// Returns `true` if `method_key` has already stabilized its merged megamorphic profile for
    /// unified outer+inner `.wasm` bundling.
    pub(crate) fn is_stabilized_mega_callee(&self, method_key: usize) -> bool {
        self.stabilized_mega_callees.contains(&method_key)
    }

    /// Returns `true` if `observed_mega_hits` already contains accumulated receiver profiles for
    /// `(method_key, bci)`.
    #[must_use]
    pub(crate) fn has_cached_mega_targets(&self, method_key: usize, bci: u32) -> bool {
        self.observed_mega_hits
            .get(&(method_key, bci))
            .is_some_and(|m| !m.is_empty())
    }

    /// Returns the top `max_k` cached megamorphic receivers for `(method_key, bci)` without
    /// mutating the cumulative profile (used when bundling a stabilized Tier-4 inner loop callee
    /// inside an outer loop caller's `.wasm` compilation unit).
    #[must_use]
    pub(crate) fn select_cached_mega_targets(
        &self,
        method_key: usize,
        bci: u32,
        max_k: usize,
        _share_denom: u64,
    ) -> Vec<u32> {
        let Some(entry) = self.observed_mega_hits.get(&(method_key, bci)) else {
            return Vec::new();
        };
        let mut ranked: Vec<(u32, u64)> = entry.iter().map(|(&t, &w)| (t, w)).collect();
        drop(entry);
        ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().take(max_k).map(|(tid, _)| tid).collect()
    }

    /// Returns `true` if `method_key` is still eligible for Tier-2+ re-optimization (i.e. has not
    /// exhausted `tier2_attempts` and is not already at final Tier-5), preventing suppressed
    /// bundled inner frames from consuming `mega_profile_ready` flags meant for their enclosing
    /// unified outer bundle.
    #[must_use]
    pub(crate) fn is_method_reopt_eligible(&self, method_key: usize) -> bool {
        if self
            .tier2_attempts
            .get(&method_key)
            .is_some_and(|a| *a >= super::MAX_TIER2_ATTEMPTS)
        {
            return false;
        }
        let max_tier: u8 = 5;
        self.fast_cache
            .get(&method_key)
            .and_then(|e| e.function.as_ref().map(|f| f.tier()))
            .is_none_or(|tier| tier < max_tier)
    }

    /// Registers `method` on the bounded safepoint re-optimization watchlist so loop-free leaf
    /// methods with `MEGAMORPHIC` sites or Tier-2 guard misses still promote on safepoints.
    pub(crate) fn register_reopt_candidate(&self, class: &Arc<Class>, method: &Arc<Method>) {
        let key = cache_key(method);
        if !self.reopt_candidate_methods.contains_key(&key) {
            let has_loop = ristretto_jit::fast::FastCompiler::has_loop(method.definition());
            self.reopt_candidate_methods.insert(
                key,
                (
                    class.clone(),
                    method.clone(),
                    has_loop,
                    portable_atomic::AtomicU64::new(0),
                    portable_atomic::AtomicU64::new(0),
                ),
            );
        }
    }

    fn has_new_guarded_miss_receiver(
        &self,
        func: &ristretto_jit::fast::FastFunction,
        compiled_recv_gen: u64,
    ) -> bool {
        func.tier() < 2
            || func.ic_table().any_guarded_miss_site_matching(|mptr, bci| {
                self.observed_call_receivers
                    .get(&(mptr, bci))
                    .is_some_and(|e| e.last_modified_gen > compiled_recv_gen)
            })
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "evaluates Wasm active-hotness recency gates for Tier-1 and PIC-miss reopt"
    )]
    pub(super) fn poll_wasm_reopt_entry(
        &self,
        key: usize,
        class: &Arc<Class>,
        method: &Arc<Method>,
        has_loop: bool,
        t1_last_inv: &portable_atomic::AtomicU64,
        pic_last_miss: &portable_atomic::AtomicU64,
        func: Arc<ristretto_jit::fast::FastFunction>,
        compiled_recv_gen: u64,
        attempts: u8,
        max_pic_heal_attempts: u8,
        is_reprof: bool,
        stale_keys: &mut Vec<usize>,
        ready: &mut Vec<ReadyReopt>,
        wasm_fallback: &mut Option<(usize, ReadyReopt)>,
    ) -> bool {
        let tier = func.tier();
        // On single-threaded `wasm32`, strictly prioritize hot megamorphic bundle
        // promotions ahead of Tier-1/PIC-heal leaf promotions so core dispatch loops
        // never starve behind leaf backlog entries, and compile at most 1 method per tick.
        if func.ic_table().has_mega_profile_ready() && func.ic_table().take_mega_profile_ready() {
            ready.push(ReadyReopt {
                class: class.clone(),
                method: method.clone(),
                func,
                pic_heal_ready: false,
                t1_ready: false,
            });
            return true;
        }
        let t1_pending = tier == 1 && func.ic_table().has_t1_promote_ready();
        let mut t1_active = false;
        let interactive_wasm = {
            #[cfg(target_family = "wasm")]
            {
                crate::fast_jit::wasm_rt::has_active_coop_deadline()
            }
            #[cfg(not(target_family = "wasm"))]
            {
                false
            }
        };
        let large_loop_free_interactive = interactive_wasm && !has_loop && method.code().len() > 96;
        let max_idle_polls: u16 = if has_loop { 24 } else { 1 };
        if t1_pending {
            // Active-hotness recency gate (analogous to HotSpot counter decay): verify
            // a Tier-1 candidate is still executing actively across polls before paying a
            // synchronous Tier-2 Wasm compile. Accumulate deltas across polls and allow
            // periodic (e.g. 30-83 Hz timer/UI) threads to span idle intervals without
            // premature eviction; truly idle phase-1 methods clear their ready bit while
            // staying cheaply watchlisted (`has_any_reopt_ready == false`) for phase 2.
            let cur_inv = func.ic_table().t1_invocations_count();
            if large_loop_free_interactive {
                let _ = func.ic_table().take_t1_promote_ready();
                t1_last_inv.store(0, std::sync::atomic::Ordering::Relaxed);
                if !func.ic_table().has_megamorphic_sites()
                    && !func.ic_table().has_guarded_miss_sites()
                {
                    stale_keys.push(key);
                }
            } else {
                let min_delta = if has_loop {
                    if interactive_wasm { 2_048 } else { 16 }
                } else if interactive_wasm {
                    1_024
                } else {
                    256
                };
                let max_polls = if interactive_wasm && !has_loop {
                    2
                } else {
                    max_idle_polls
                };
                match poll_reopt_activity(
                    t1_last_inv,
                    cur_inv,
                    min_delta,
                    max_polls,
                    interactive_wasm,
                ) {
                    ReoptActivityState::Active => {
                        t1_active = true;
                    }
                    ReoptActivityState::IdleExpired => {
                        let _ = func.ic_table().take_t1_promote_ready();
                        if !func.ic_table().has_megamorphic_sites()
                            && !func.ic_table().has_guarded_miss_sites()
                        {
                            stale_keys.push(key);
                        }
                    }
                    ReoptActivityState::Pending => {}
                }
            }
        }
        let pic_pending = (tier == 1 || tier == 2)
            && attempts < max_pic_heal_attempts
            && !is_reprof
            && func.ic_table().has_pic_miss_reopt_ready();
        let mut pic_active = false;
        if pic_pending {
            // Active-hotness recency gate for guard-miss healing: verify guarded misses
            // are actively accumulating in the current workload phase and at least one
            // guarded-miss call site observed a newly arriving concrete receiver class.
            let mut cur_miss = func.ic_table().guarded_miss_hits_count();
            for sub in func.ic_table().bundled_ic_tables() {
                cur_miss = cur_miss.wrapping_add(sub.guarded_miss_hits_count());
            }
            if large_loop_free_interactive {
                let _ = func.ic_table().take_pic_miss_reopt_ready();
                pic_last_miss.store(0, std::sync::atomic::Ordering::Relaxed);
                if !func.ic_table().has_megamorphic_sites() && !t1_pending {
                    stale_keys.push(key);
                }
            } else {
                let min_pic_delta = if interactive_wasm && !has_loop {
                    1_024
                } else if interactive_wasm {
                    2_048
                } else {
                    256
                };
                let max_polls = if interactive_wasm && !has_loop {
                    2
                } else {
                    max_idle_polls
                };
                match poll_reopt_activity(
                    pic_last_miss,
                    cur_miss,
                    min_pic_delta,
                    max_polls,
                    interactive_wasm,
                ) {
                    ReoptActivityState::Active => {
                        if self.has_new_guarded_miss_receiver(&func, compiled_recv_gen) {
                            pic_active = true;
                        } else {
                            let _ = func.ic_table().take_pic_miss_reopt_ready();
                            pic_last_miss.store(0, std::sync::atomic::Ordering::Relaxed);
                            if !func.ic_table().has_megamorphic_sites() && !t1_pending {
                                stale_keys.push(key);
                            }
                        }
                    }
                    ReoptActivityState::IdleExpired => {
                        let _ = func.ic_table().take_pic_miss_reopt_ready();
                        if !func.ic_table().has_megamorphic_sites() && !t1_pending {
                            stale_keys.push(key);
                        }
                    }
                    ReoptActivityState::Pending => {}
                }
            }
        }
        let cooldown_active = {
            #[cfg(target_family = "wasm")]
            {
                crate::fast_jit::wasm_rt::wasm_compile_cooldown_active()
            }
            #[cfg(not(target_family = "wasm"))]
            {
                false
            }
        };
        if wasm_fallback.is_none() && !cooldown_active {
            let promote_via_t1 = t1_active && !pic_active;
            if promote_via_t1 || pic_active {
                *wasm_fallback = Some((
                    key,
                    ReadyReopt {
                        class: class.clone(),
                        method: method.clone(),
                        func,
                        pic_heal_ready: pic_active,
                        t1_ready: promote_via_t1,
                    },
                ));
            }
        }
        false
    }

    /// Polls registered megamorphic / Tier-2 guard-miss candidates during a safepoint so loop-free
    /// leaf methods promote without sitting on `shadow_frame_top` at a safepoint.
    #[expect(
        clippy::too_many_lines,
        reason = "scans reopt watchlist, applies Wasm/native promotion gates, and drains stale entries"
    )]
    pub(crate) fn poll_reopt_candidates(&self, vm: &VM) -> bool {
        struct PollActiveGuard<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for PollActiveGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        if self.reopt_candidate_methods.is_empty()
            || self.interpreted
            || self.shut_down.load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        let poll_mask: u32 = 15;
        if (self
            .reopt_poll_ticks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            & poll_mask)
            != 0
        {
            return false;
        }
        if self
            .reopt_poll_active
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::Acquire,
                std::sync::atomic::Ordering::Relaxed,
            )
            .is_err()
        {
            return false;
        }
        let _poll_guard = PollActiveGuard(&self.reopt_poll_active);
        let mut stale_keys: Vec<usize> = Vec::new();
        let mut ready: Vec<ReadyReopt> = Vec::new();
        let mut wasm_fallback: Option<(usize, ReadyReopt)> = None;
        for entry in &self.reopt_candidate_methods {
            let key = *entry.key();
            let attempts = self.tier2_attempts.get(&key).map_or(0, |a| *a);
            if attempts >= super::MAX_TIER2_ATTEMPTS {
                stale_keys.push(key);
                continue;
            }
            let (class, method, has_loop, t1_last_inv, pic_last_miss) = entry.value();
            let max_pic_heal_attempts: u8 = if cfg!(target_family = "wasm") && !*has_loop {
                2
            } else {
                3
            };
            let (func, compiled_recv_gen) = {
                let Some(cached) = self.fast_cache.get(&key) else {
                    stale_keys.push(key);
                    continue;
                };
                let Some(func_ref) = cached.function.as_ref() else {
                    stale_keys.push(key);
                    continue;
                };
                let tier = func_ref.tier();
                if tier >= 5 || (tier == 4 && !cfg!(target_family = "wasm")) {
                    stale_keys.push(key);
                    continue;
                }
                let is_reprof = tier == 2 && self.reprofiled_mega.contains_key(&key);
                if tier == 2
                    && attempts >= max_pic_heal_attempts
                    && !is_reprof
                    && !func_ref.ic_table().has_megamorphic_sites()
                {
                    stale_keys.push(key);
                    continue;
                }
                if !func_ref.ic_table().has_any_reopt_ready() {
                    continue;
                }
                (Arc::clone(func_ref), cached.compiled_recv_gen)
            };
            let tier = func.tier();
            let is_reprof = tier == 2 && self.reprofiled_mega.contains_key(&key);
            if cfg!(target_family = "wasm") {
                if self.poll_wasm_reopt_entry(
                    key,
                    class,
                    method,
                    *has_loop,
                    t1_last_inv,
                    pic_last_miss,
                    func,
                    compiled_recv_gen,
                    attempts,
                    max_pic_heal_attempts,
                    is_reprof,
                    &mut stale_keys,
                    &mut ready,
                    &mut wasm_fallback,
                ) {
                    break;
                }
                continue;
            }
            let mega_ready = func.ic_table().take_mega_profile_ready();
            let t1_ready = !mega_ready && tier == 1 && func.ic_table().take_t1_promote_ready();
            let pic_heal_ready = !mega_ready
                && !t1_ready
                && (tier == 1 || tier == 2)
                && attempts < max_pic_heal_attempts
                && !is_reprof
                && func.ic_table().take_pic_miss_reopt_ready();
            if mega_ready || t1_ready || pic_heal_ready {
                ready.push(ReadyReopt {
                    class: class.clone(),
                    method: method.clone(),
                    func: func.clone(),
                    pic_heal_ready,
                    t1_ready,
                });
                if (t1_ready || pic_heal_ready) && !func.ic_table().has_megamorphic_sites() {
                    stale_keys.push(key);
                }
            }
        }
        if cfg!(target_family = "wasm")
            && ready.is_empty()
            && let Some((key, item)) = wasm_fallback
        {
            let consumed = if item.t1_ready {
                item.func.ic_table().take_t1_promote_ready()
            } else {
                item.func.ic_table().take_pic_miss_reopt_ready()
            };
            if consumed {
                let retire_now = !item.func.ic_table().has_megamorphic_sites()
                    && (item.t1_ready
                        || !ristretto_jit::fast::FastCompiler::has_loop(item.method.definition()));
                if retire_now {
                    stale_keys.push(key);
                } else if let Some(e) = self.reopt_candidate_methods.get(&key) {
                    e.value().3.store(0, std::sync::atomic::Ordering::Relaxed);
                    e.value().4.store(0, std::sync::atomic::Ordering::Relaxed);
                }
                ready.push(item);
            }
        }
        for key in stale_keys {
            self.reopt_candidate_methods.remove(&key);
        }
        let compiled_any = !ready.is_empty();
        for item in ready {
            self.maybe_enqueue_tier2_inner(
                vm,
                &item.class,
                &item.method,
                &item.func,
                item.pic_heal_ready,
                item.t1_ready,
            );
        }
        compiled_any
    }

    /// Advances the Tier-1 invocation counter (and HotSpot-style decay on `wasm32`) in place for a
    /// warm method called from the register interpreter. Returns `true` if the method is still
    /// below its compilation threshold, decayed, or in compile cooldown so the register interpreter
    /// can execute it inline without bailing out to `Thread::execute`; returns `false` on the first
    /// warm call (to populate `FastInvocationEntry`) or on the exact call that triggers Tier-1
    /// compilation.
    #[cfg(target_family = "wasm")]
    #[inline]
    pub(super) fn effective_wasm_threshold_and_decay(
        inv_entry: &FastInvocationEntry,
    ) -> (u32, u32) {
        if inv_entry.is_jdk && crate::fast_jit::wasm_rt::has_active_peer_threads() {
            (6, 5_500)
        } else {
            (inv_entry.threshold, inv_entry.decay_window_ms)
        }
    }

    #[inline]
    pub(crate) fn should_stay_in_reg_vm_on_warm_call(&self, method: &Arc<Method>) -> bool {
        let key = cache_key(method);
        let Some(inv_entry) = self.fast_invocations.get(&key) else {
            return false;
        };
        if inv_entry.threshold == 0 {
            return false;
        }
        #[cfg(target_family = "wasm")]
        let (threshold, decay_window_ms) = Self::effective_wasm_threshold_and_decay(&inv_entry);
        #[cfg(not(target_family = "wasm"))]
        let threshold = inv_entry.threshold;
        let count = inv_entry
            .count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(target_family = "wasm"))]
        {
            count + 1 < threshold
        }
        #[cfg(target_family = "wasm")]
        {
            if count + 1 < threshold {
                if (count & 3) == 3
                    && (inv_entry.is_jdk || !inv_entry.has_loop)
                    && self.batch_compilation_enabled
                    && let Some(now_ns) = ristretto_gc::clock::monotonic_time_ns()
                {
                    let now_ms =
                        u32::try_from((now_ns / 1_000_000) & u64::from(u32::MAX)).unwrap_or(0);
                    let start_ms = inv_entry
                        .start_ms
                        .load(std::sync::atomic::Ordering::Relaxed);
                    if now_ms.wrapping_sub(start_ms) > decay_window_ms {
                        inv_entry
                            .count
                            .store(0, std::sync::atomic::Ordering::Relaxed);
                        inv_entry
                            .start_ms
                            .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                return true;
            }
            if (inv_entry.is_jdk || !inv_entry.has_loop)
                && self.batch_compilation_enabled
                && let Some(now_ns) = ristretto_gc::clock::monotonic_time_ns()
            {
                let now_ms = u32::try_from((now_ns / 1_000_000) & u64::from(u32::MAX)).unwrap_or(0);
                let start_ms = inv_entry
                    .start_ms
                    .load(std::sync::atomic::Ordering::Relaxed);
                if now_ms.wrapping_sub(start_ms) > decay_window_ms {
                    inv_entry
                        .count
                        .store(0, std::sync::atomic::Ordering::Relaxed);
                    inv_entry
                        .start_ms
                        .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                    return true;
                }
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier2_call_threshold_respects_stress_override_and_defaults() {
        assert_eq!(
            tier2_call_threshold_with_stress("java/lang/String", true, 1, true),
            1
        );
        assert_eq!(
            tier2_call_threshold_with_stress("app/Main", false, 2, true),
            1
        );
        assert_eq!(
            tier2_call_threshold_with_stress("app/Main", false, 1, false),
            4
        );
        assert!(tier2_call_threshold_with_stress("app/Main", true, 1, false) >= 8);
        assert!(tier2_call_threshold_with_stress("java/lang/String", true, 1, false) >= 32);
        assert!(tier2_call_threshold("app/Main", false, 1) >= 1);
    }
}
