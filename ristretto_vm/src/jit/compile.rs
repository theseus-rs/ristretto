#[cfg(not(target_family = "wasm"))]
use super::inliner::preload_mh_thunk_provider;
use super::inliner::{VmInlineProvider, preload_inline_provider};
#[cfg(not(target_family = "wasm"))]
use super::policy::can_redefine_classes;
use super::policy::{
    is_daemon_blocking_method, is_jdk_class_name, is_stack_sensitive_method,
    jit_stress_xcomp_enabled, log_fast_jit_outcome, log_fast_jit_symbol,
};
use super::profiling::{collect_inlined_class_ptrs, tier2_call_threshold};
use super::{
    ChaCompileGuard, Compiler, FastCacheEntry, FastInvocationEntry, InFlightGuard,
    Tier1InFlightGuard, cache_key,
};
use crate::{Thread, VM};
use ristretto_classloader::{Class, Method};
use std::sync::Arc;

// On MIPS32 Linux (`target_arch = "mips"`), `psm 0.1.32` links `mips_eabi.s` whose
// `rust_psm_on_stack` lacks the 16-byte O32 outgoing argument home area, and MIPS32 workers run
// with a 2 MiB stack (matching `Mips32Le`'s lighter non-ISLE lowering), so stay on the caller
// stack instead of calling `stacker::maybe_grow`.
#[cfg(all(not(target_family = "wasm"), not(target_arch = "mips")))]
#[inline]
pub(super) fn with_compile_stack<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(2 * 1024 * 1024, 4 * 1024 * 1024, f)
}

#[cfg(any(target_family = "wasm", target_arch = "mips"))]
#[inline]
pub(super) fn with_compile_stack<R>(f: impl FnOnce() -> R) -> R {
    f()
}

fn sync_intrinsic_flags(class_name: &str, method_name: &str) -> (bool, bool, bool, bool) {
    let is_unsafe = matches!(class_name, "jdk/internal/misc/Unsafe" | "sun/misc/Unsafe");
    let may_touch_monitors = (class_name == "java/lang/Object"
        && matches!(method_name, "wait" | "notify" | "notifyAll"))
        || (class_name == "java/lang/Thread" && method_name == "holdsLock")
        || (is_unsafe
            && matches!(
                method_name,
                "monitorEnter" | "monitorExit" | "tryMonitorEnter" | "park"
            ))
        || class_name.starts_with("java/lang/management/")
        || class_name.starts_with("sun/management/");
    let is_identity_hash = (class_name == "java/lang/Object" && method_name == "hashCode")
        || (class_name == "java/lang/System" && method_name == "identityHashCode");
    let pure_no_gc = is_identity_hash
        || (class_name == "java/lang/Object"
            && matches!(method_name, "<init>" | "getClass" | "notify" | "notifyAll"))
        || (class_name == "java/lang/Thread"
            && matches!(
                method_name,
                "currentThread" | "currentCarrierThread" | "scopedValueCache"
            ))
        || (class_name == "java/lang/Class"
            && matches!(
                method_name,
                "isArray"
                    | "isInterface"
                    | "isPrimitive"
                    | "isHidden"
                    | "isInstance"
                    | "isAssignableFrom"
                    | "getSuperclass"
                    | "getModifiers"
                    | "getEnclosingMethod0"
            ))
        || (is_unsafe
            && (method_name.starts_with("get")
                || method_name.starts_with("put")
                || method_name.starts_with("compareAnd")
                || matches!(
                    method_name,
                    "loadFence"
                        | "storeFence"
                        | "fullFence"
                        | "unpark"
                        | "addressSize"
                        | "addressSize0"
                        | "pageSize"
                        | "arrayBaseOffset"
                        | "arrayBaseOffset0"
                        | "copyMemory"
                        | "copyMemory0"
                        | "setMemory"
                        | "setMemory0"
                )))
        || (class_name == "java/lang/ref/Reference" && matches!(method_name, "get0" | "refersTo0"))
        || (class_name == "java/lang/System"
            && matches!(method_name, "currentTimeMillis" | "nanoTime"))
        || (class_name == "sun/security/provider/MD5"
            && matches!(method_name, "implCompress" | "implCompress0"))
        || (class_name == "jdk/internal/util/ArraysSupport" && method_name == "vectorizedMismatch")
        || (class_name == "java/lang/reflect/Array" && method_name == "getLength")
        || matches!(
            class_name,
            "java/lang/Math" | "java/lang/StrictMath" | "java/lang/Float" | "java/lang/Double"
        );
    let needs_stack_sync = class_name == "java/lang/Throwable" && method_name == "fillInStackTrace";
    (
        may_touch_monitors,
        is_identity_hash,
        pure_no_gc,
        needs_stack_sync,
    )
}

impl Compiler {
    /// Compiles and caches an On-Stack Replacement (OSR) loop-header entry point for `(method,
    /// osr_bci, local_kinds)` so hot interpreted loops promote directly into native Cranelift code.
    #[expect(
        clippy::too_many_lines,
        reason = "compiles, validates, deduplicates, registers IC tables, and publishes an OSR loop entry atomically"
    )]
    pub(crate) async fn compile_osr(
        &self,
        vm: &VM,
        thread: &Thread,
        class: &Arc<Class>,
        method: &Arc<Method>,
        osr_bci: usize,
        local_kinds: &[ristretto_jit::fast::FastValueKind],
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if self.interpreted
            || self
                .bootstrapping
                .load(std::sync::atomic::Ordering::Acquire)
            || method.is_native()
            || method.is_abstract()
            || method
                .access_flags()
                .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
            || is_daemon_blocking_method(class, method)
            || is_stack_sensitive_method(class, method)
            || class.name().starts_with("jdk/internal/classfile/")
        {
            return None;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let declaring_class_ptr = Arc::as_ptr(class) as usize;
        let method_key = cache_key(method);
        let osr_key = (method_key, osr_bci, local_kinds.to_vec());
        if let Some(entry) = self.osr_cache.get(&osr_key) {
            return entry.function.clone();
        }
        if self.is_deopt_blacklisted(method_key) {
            self.osr_bci_index.insert((method_key, osr_bci), false);
            self.osr_cache
                .entry(osr_key)
                .or_insert_with(|| FastCacheEntry::rejected(declaring_class_ptr));
            return None;
        }
        let osr_flight_key = (method_key, osr_bci);
        if !self.osr_in_flight.insert(osr_flight_key) {
            return self.osr_cache.get(&osr_key)?.function.clone();
        }
        let osr_guard = InFlightGuard(&self.osr_in_flight, osr_flight_key);
        if let Some(entry) = self.osr_cache.get(&osr_key) {
            return entry.function.clone();
        }
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        if !ristretto_jit::fast::FastCompiler::can_compile(&class_file, method.definition()) {
            self.osr_bci_index.insert((method_key, osr_bci), false);
            self.osr_cache
                .insert(osr_key, FastCacheEntry::rejected(declaring_class_ptr));
            return None;
        }
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
            mh_thunk: None,
        });
        let mut cha_guard = ChaCompileGuard::begin(&self.cha);
        self.ensure_core_layouts(vm.garbage_collector());
        let inliner =
            preload_inline_provider(vm, thread, &root_owner, method, cha_guard.id(), true).await;
        let class_ptr = Arc::as_ptr(&root_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let arena = vm.garbage_collector().arena();
        let heap =
            crate::fast_jit::flat_heap_abi(arena.is_always_contiguous(), arena.uses_inline_cards());
        let fast_compiler = self.fast_compiler()?;
        let compile = || {
            with_compile_stack(|| {
                fast_compiler.compile_osr(
                    &class_file,
                    method.definition(),
                    class_ptr,
                    method_ptr,
                    osr_bci,
                    local_kinds,
                    heap,
                    &symbols,
                    &inliner,
                )
            })
        };
        let (compiled, inlined_class_ptrs) = match if let Some(gc_ctx) = thread.gc_context() {
            gc_ctx.detach_while(compile)
        } else {
            compile()
        } {
            Ok(function) => {
                let inlined_ptrs = collect_inlined_class_ptrs(&function, &inliner);
                function
                    .ic_table()
                    .retain_owner(Arc::new((root_owner, method.clone())));
                (Some(Arc::new(function)), inlined_ptrs)
            }
            Err(_) => (None, Vec::new()),
        };
        let publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || cha_guard.finish_is_stale()
            || self.is_deopt_blacklisted(method_key)
        {
            return None;
        }
        let ok = compiled.is_some();
        self.osr_bci_index.insert((method_key, osr_bci), ok);
        let mut inserted = false;
        let published = self
            .osr_cache
            .entry(osr_key)
            .or_insert_with(|| {
                inserted = true;
                FastCacheEntry {
                    declaring_class_ptr,
                    inlined_class_ptrs,
                    function: compiled,
                    compiled_recv_gen: 0,
                }
            })
            .function
            .clone();
        let committed_pinned = if inserted && ok {
            inliner.commit_pending_unloadable_ic_refs(self)
        } else {
            Vec::new()
        };
        if let Some(func) = &published {
            self.register_function_ic_tables(0, func);
        }
        drop(publication);
        drop(committed_pinned);
        drop(osr_guard);
        published
    }

    /// Returns cached OSR status for `(method, osr_bci)`:
    /// - `Some(true)`: at least one compiled OSR entry exists for this loop header
    /// - `Some(false)`: OSR compilation was attempted and failed/rejected
    /// - `None`: OSR has not been attempted for this loop header yet
    #[inline]
    pub(crate) fn osr_bci_status(&self, method: &Arc<Method>, osr_bci: usize) -> Option<bool> {
        self.osr_bci_index
            .get(&(cache_key(method), osr_bci))
            .map(|entry| *entry.value())
    }

    /// Tiered lookup / compilation for the production flat-heap fast JIT tier.
    ///
    /// When tiered batch compilation is enabled, compiles immediately for entry points
    /// (`main`/`run`), application methods with loops, or once a method reaches the hot invocation
    /// threshold (`16` calls), avoiding cold JDK bootstrap compilation overhead. When batch
    /// compilation is disabled (`-Xbatch`), compiles eligible methods synchronously on first call.
    #[expect(
        clippy::too_many_lines,
        reason = "fast-JIT cache lookup, tier promotion trigger, CHA registration, and synchronous compilation"
    )]
    pub(crate) async fn compile_fast(
        &self,
        vm: &VM,
        thread: &Thread,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if self.interpreted
            || self
                .bootstrapping
                .load(std::sync::atomic::Ordering::Acquire)
            || method.is_native()
            || method.is_abstract()
            || method.name() == "<clinit>"
            || is_daemon_blocking_method(class, method)
            || class.name().starts_with("jdk/internal/classfile/")
        {
            return None;
        }
        let key = cache_key(method);
        let declaring_class_ptr = Arc::as_ptr(class) as usize;
        if (method.jit_gate_flags()
            & (Method::JIT_GATE_FAST_COMPILED | Method::JIT_GATE_FAST_REJECTED))
            != 0
            && self.has_fast_cache_entries()
            && let Some(entry) = self.fast_cache.get(&key)
        {
            let cached = entry.function.clone();
            drop(entry);
            if let Some(func) = &cached {
                let tier = func.tier();
                if tier <= 2
                    && !self.tier2_in_flight.contains(&key)
                    && self
                        .tier2_attempts
                        .get(&key)
                        .is_none_or(|a| *a < super::MAX_TIER2_ATTEMPTS)
                {
                    let ic_tbl = func.ic_table();
                    let has_hot_mega_for_promote = if cfg!(target_family = "wasm") {
                        if ic_tbl.has_megamorphic_sites() {
                            let has_loop =
                                ristretto_jit::fast::FastCompiler::has_loop(method.definition());
                            let (threshold, min_per_recv) = if has_loop {
                                (
                                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_WASM_THRESHOLD,
                                    12_000,
                                )
                            } else {
                                (
                                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_LOOPFREE_WASM_THRESHOLD,
                                    32_000,
                                )
                            };
                            ic_tbl.has_hot_megamorphic_profile_cost_scaled(threshold, min_per_recv)
                        } else {
                            false
                        }
                    } else {
                        ic_tbl.has_mega_profile_ready() && ic_tbl.has_hot_megamorphic_profile()
                    };
                    let wants_promote = (tier == 1
                        && if cfg!(target_family = "wasm") {
                            has_hot_mega_for_promote
                        } else {
                            ic_tbl.has_populated_pic_sites() || has_hot_mega_for_promote
                        })
                        || (tier == 2 && has_hot_mega_for_promote);
                    if wants_promote {
                        let count = if let Some(inv_entry) = self.fast_invocations.get(&key) {
                            inv_entry
                                .count
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        } else {
                            self.fast_invocations
                                .entry(key)
                                .or_insert_with(|| FastInvocationEntry {
                                    declaring_class_ptr,
                                    count: std::sync::atomic::AtomicU32::new(0),
                                    jit_slow_hits: std::sync::atomic::AtomicU32::new(0),
                                    threshold: 0,
                                    #[cfg(target_family = "wasm")]
                                    start_ms: std::sync::atomic::AtomicU32::new(0),
                                    #[cfg(target_family = "wasm")]
                                    decay_window_ms: 0,
                                    #[cfg(target_family = "wasm")]
                                    is_jdk: false,
                                    #[cfg(target_family = "wasm")]
                                    has_loop: false,
                                })
                                .count
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        };
                        let threshold = tier2_call_threshold(
                            class.name(),
                            self.batch_compilation_enabled,
                            tier,
                        );
                        if count + 1 >= threshold {
                            self.maybe_enqueue_tier2(vm, class, method, func);
                        }
                    }
                }
            }
            return cached;
        }
        let method_name = method.name();
        let is_jdk = class.is_jdk_class();

        // In default tiered mode on native hosts, check invocation thresholds BEFORE scanning
        // bytecode/annotations and compile Tier-1 asynchronously on the background worker thread
        // so cold startup never stalls on synchronous Cranelift compilation (while hot loops still
        // promote immediately via OSR and warm methods compile in the background).
        #[cfg(not(target_family = "wasm"))]
        if self.batch_compilation_enabled && !class.is_vector_support() && !can_redefine_classes(vm)
        {
            if (method.jit_gate_flags() & Method::JIT_GATE_TIER1_IN_FLIGHT) != 0
                && self.tier1_in_flight.contains(key)
            {
                return None;
            }
            let next_count = method.increment_jit_invocations();
            let should_enqueue = if is_jdk {
                if next_count < 64 {
                    false
                } else if ristretto_jit::fast::FastCompiler::has_loop(method.definition()) {
                    let len = method.code().len();
                    if len <= 80 {
                        true
                    } else if len <= 200 {
                        next_count >= 128
                    } else {
                        next_count >= 256
                    }
                } else {
                    next_count >= 256
                }
            } else {
                // Warm user methods compile on repeated invocation; loop-bearing user methods
                // enqueue early so benchmark/server hot loops transition cleanly from OSR to
                // Tier-1/Tier-2 without flooding background workers with cold parser/setup helpers.
                let code_len = method.code().len();
                let min_calls = if code_len > 400 {
                    192
                } else if code_len > 200 {
                    64
                } else {
                    32
                };
                let loop_min_calls = if code_len > 400 { 4 } else { 2 };
                next_count >= min_calls
                    || (next_count >= loop_min_calls
                        && ristretto_jit::fast::FastCompiler::has_loop(method.definition()))
            };
            if should_enqueue {
                let _ = self.enqueue_tier1(vm, class, method);
            }
            return None;
        }

        if self.has_fast_cache_entries()
            && let Some(entry) = self.fast_cache.get(&key)
        {
            return entry.function.clone();
        }
        // Fast path for warm interpreted methods that already passed `can_compile` on their first
        // call: a read-locked counter increment avoids cloning `ClassFile`, re-parsing method
        // descriptors, and scanning bytecode twice on every interpreted call.
        if let Some(inv_entry) = self.fast_invocations.get(&key)
            && inv_entry.threshold > 0
        {
            #[cfg(target_family = "wasm")]
            let (threshold, decay_window_ms) = Self::effective_wasm_threshold_and_decay(&inv_entry);
            #[cfg(not(target_family = "wasm"))]
            let threshold = inv_entry.threshold;
            let count = inv_entry
                .count
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if count + 1 < threshold {
                #[cfg(target_family = "wasm")]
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
                return None;
            }
            #[cfg(target_family = "wasm")]
            let (is_jdk, has_loop) = (inv_entry.is_jdk, inv_entry.has_loop);
            #[cfg(target_family = "wasm")]
            if (is_jdk || !has_loop)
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
                    return None;
                }
            }
            drop(inv_entry);
            #[cfg(not(target_family = "wasm"))]
            if self.batch_compilation_enabled
                && !jit_stress_xcomp_enabled()
                && !can_redefine_classes(vm)
            {
                let _ = self.enqueue_tier1(vm, class, method);
                return None;
            }
            return self.compile_fast_eager(vm, thread, class, method).await;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        if is_daemon_blocking_method(class, method)
            || is_stack_sensitive_method(class, method)
            || !ristretto_jit::fast::FastCompiler::can_compile(&class_file, method.definition())
        {
            #[cfg(feature = "execution-profile")]
            self.execution_recorder.rejected(class, method);
            self.publish_fast_rejection(key, declaring_class_ptr, method, generation, true);
            return None;
        }
        // Never eagerly compile JDK bootstrap or daemon-thread methods on first call (even under
        // `-Xbatch`), so cold bootstrap stays fast and Tokio shutdown/halt can cancel idle daemon
        // tasks cleanly instead of trapping them inside `block_in_place`.
        let has_loop = ristretto_jit::fast::FastCompiler::has_loop(method.definition());
        let stress_xcomp = jit_stress_xcomp_enabled();
        let eager = class.is_vector_support()
            || (stress_xcomp && method_name != "<clinit>")
            || (!is_jdk
                && method_name != "<clinit>"
                && (!self.batch_compilation_enabled
                    || (has_loop && !cfg!(target_family = "wasm"))));
        if !eager {
            let code_len = method.code().len();
            let threshold = if cfg!(target_family = "wasm") {
                if is_jdk {
                    96
                } else if has_loop {
                    4
                } else if method_name == "<init>" || code_len > 256 {
                    512
                } else {
                    64
                }
            } else if is_jdk {
                if has_loop { 32 } else { 128 }
            } else {
                16
            };
            #[cfg(target_family = "wasm")]
            let decay_window_ms: u32 = if is_jdk {
                5_500
            } else if method_name == "<init>" || code_len > 256 {
                12_000
            } else {
                2_100
            };
            let mut inv_entry = self.fast_invocations.entry(key).or_insert_with(|| {
                #[cfg(target_family = "wasm")]
                let start_ms = ristretto_gc::clock::monotonic_time_ns().map_or(0, |ns| {
                    u32::try_from((ns / 1_000_000) & u64::from(u32::MAX)).unwrap_or(0)
                });
                FastInvocationEntry {
                    declaring_class_ptr,
                    count: std::sync::atomic::AtomicU32::new(0),
                    jit_slow_hits: std::sync::atomic::AtomicU32::new(0),
                    threshold,
                    #[cfg(target_family = "wasm")]
                    start_ms: std::sync::atomic::AtomicU32::new(start_ms),
                    #[cfg(target_family = "wasm")]
                    decay_window_ms,
                    #[cfg(target_family = "wasm")]
                    is_jdk,
                    #[cfg(target_family = "wasm")]
                    has_loop,
                }
            });
            if inv_entry.threshold == 0 {
                inv_entry.threshold = threshold;
                #[cfg(target_family = "wasm")]
                {
                    inv_entry.decay_window_ms = decay_window_ms;
                    inv_entry.is_jdk = is_jdk;
                    inv_entry.has_loop = has_loop;
                    let start_ms = ristretto_gc::clock::monotonic_time_ns().map_or(0, |ns| {
                        u32::try_from((ns / 1_000_000) & u64::from(u32::MAX)).unwrap_or(0)
                    });
                    inv_entry
                        .start_ms
                        .store(start_ms, std::sync::atomic::Ordering::Relaxed);
                }
            }
            #[cfg(target_family = "wasm")]
            let (eff_threshold, eff_decay_window_ms) =
                Self::effective_wasm_threshold_and_decay(&inv_entry);
            #[cfg(not(target_family = "wasm"))]
            let eff_threshold = inv_entry.threshold;
            let count = inv_entry
                .count
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if count + 1 < eff_threshold {
                #[cfg(target_family = "wasm")]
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
                    if now_ms.wrapping_sub(start_ms) > eff_decay_window_ms {
                        inv_entry
                            .count
                            .store(0, std::sync::atomic::Ordering::Relaxed);
                        inv_entry
                            .start_ms
                            .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                return None;
            }
            // HotSpot-style Tier-1 counter decay on single-threaded `wasm32`: methods that
            // trickle past `threshold` slowly decay their counter instead of stalling
            // steady-state interactive frames.
            #[cfg(target_family = "wasm")]
            if (is_jdk || !has_loop)
                && self.batch_compilation_enabled
                && let Some(now_ns) = ristretto_gc::clock::monotonic_time_ns()
            {
                let now_ms = u32::try_from((now_ns / 1_000_000) & u64::from(u32::MAX)).unwrap_or(0);
                let start_ms = inv_entry
                    .start_ms
                    .load(std::sync::atomic::Ordering::Relaxed);
                if now_ms.wrapping_sub(start_ms) > eff_decay_window_ms {
                    inv_entry
                        .count
                        .store(0, std::sync::atomic::Ordering::Relaxed);
                    inv_entry
                        .start_ms
                        .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                    return None;
                }
            }
            drop(inv_entry);
            #[cfg(not(target_family = "wasm"))]
            if self.batch_compilation_enabled && !can_redefine_classes(vm) {
                let _ = self.enqueue_tier1(vm, class, method);
                return None;
            }
        }
        self.compile_fast_eager(vm, thread, class, method).await
    }

    /// Synchronously compiles `method` via the flat-heap fast JIT compiler with bytecode inlining
    /// of eligible hot callees (used by `CallIc`, `-Xbatch`, and hot/loop triggers).
    fn compile_fast_detached(
        &self,
        thread: &Thread,
        class_file: &ristretto_classfile::ClassFile<'_>,
        method_def: &ristretto_classfile::Method,
        class_ptr: usize,
        method_ptr: usize,
        inliner: &VmInlineProvider<'_>,
    ) -> ristretto_jit::Result<ristretto_jit::fast::FastFunction> {
        let symbols = crate::fast_jit::fast_helper_symbols();
        let arena = inliner.ctx.gc.arena();
        let heap =
            crate::fast_jit::flat_heap_abi(arena.is_always_contiguous(), arena.uses_inline_cards());
        // Detach this mutator thread's GC safepoint state while Cranelift compiles bytecode into
        // native code so concurrent GC handshakes never spin-wait on JIT compilation. Compilation
        // only reads immutable class/method metadata and never accesses GC heap objects.
        let Some(fast_compiler) = self.fast_compiler() else {
            return Err(ristretto_jit::Error::UnsupportedTargetISA(
                "JIT compiler unavailable",
            ));
        };
        let compile = || {
            with_compile_stack(|| {
                fast_compiler.compile_with_inliner(
                    class_file, method_def, class_ptr, method_ptr, heap, &symbols, inliner,
                )
            })
        };
        if let Some(gc_ctx) = thread.gc_context() {
            gc_ctx.detach_while(compile)
        } else {
            compile()
        }
    }

    /// Publishes a negative (rejected) `fast_cache` entry serialized under
    /// `retired_fast_functions` with a `generation` check matching positive compilation
    /// publication, preventing stale pre-invalidation rejections from persisting after
    /// `invalidate_all()` or `on_classes_unloaded()`.
    pub(super) fn publish_fast_rejection(
        &self,
        key: usize,
        declaring_class_ptr: usize,
        method: &Method,
        generation: usize,
        bump_epoch: bool,
    ) {
        let _publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
        {
            return;
        }
        self.fast_cache_has_entries
            .store(true, std::sync::atomic::Ordering::Release);
        let has_compiled = self
            .fast_cache
            .entry(key)
            .or_insert(FastCacheEntry {
                declaring_class_ptr,
                inlined_class_ptrs: Vec::new(),
                function: None,
                compiled_recv_gen: 0,
            })
            .function
            .is_some();
        if !has_compiled {
            method.clear_jit_gate_flag(Method::JIT_GATE_FAST_COMPILED);
            method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
        }
        if bump_epoch {
            self.bump_fast_cache_epoch();
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "eager fast-JIT compilation with inline dependency tracking and synchronized publication"
    )]
    pub(crate) async fn compile_fast_eager(
        &self,
        vm: &VM,
        thread: &Thread,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if self.interpreted || method.is_native() || method.is_abstract() {
            return None;
        }
        if is_daemon_blocking_method(class, method) {
            return None;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let key = cache_key(method);
        let declaring_class_ptr = Arc::as_ptr(class) as usize;
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.function.clone();
        }
        if !self
            .tier1_in_flight
            .try_insert_for_gen(key, generation, || {
                method.set_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
            })
        {
            return self.fast_cache.get(&key)?.function.clone();
        }
        let in_flight_guard = Tier1InFlightGuard(self, key, generation, method);
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.function.clone();
        }
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        if is_daemon_blocking_method(class, method)
            || is_stack_sensitive_method(class, method)
            || !ristretto_jit::fast::FastCompiler::can_compile(&class_file, method.definition())
        {
            #[cfg(feature = "execution-profile")]
            self.execution_recorder.rejected(class, method);
            self.publish_fast_rejection(key, declaring_class_ptr, method, generation, true);
            return None;
        }
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
            mh_thunk: None,
        });
        let mut cha_guard = ChaCompileGuard::begin(&self.cha);
        self.ensure_core_layouts(vm.garbage_collector());
        let inliner =
            preload_inline_provider(vm, thread, &root_owner, method, cha_guard.id(), false).await;
        let class_ptr = Arc::as_ptr(&root_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let compile_started = ristretto_types::metrics::monotonic_now();
        #[cfg(feature = "execution-profile")]
        self.execution_recorder.starting(class, method);
        #[cfg(feature = "execution-profile")]
        let started = std::time::Instant::now();
        let (compiled, inlined_class_ptrs) = match self.compile_fast_detached(
            thread,
            &class_file,
            method.definition(),
            class_ptr,
            method_ptr,
            &inliner,
        ) {
            Ok(function) => {
                let elapsed_ns = compile_started.map_or(0, |s| {
                    u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
                });
                #[cfg(target_family = "wasm")]
                crate::fast_jit::wasm_rt::note_wasm_compile_elapsed(elapsed_ns);
                self.metrics
                    .record_compile(elapsed_ns, method.code().len() as u64, true);
                let inlined_ptrs = collect_inlined_class_ptrs(&function, &inliner);
                // Keep `CompiledClassOwner` (class + exact ClassFile) and `method` alive for as long
                // as the compiled code exists so `FastShadowFrame` raw pointers remain valid.
                function
                    .ic_table()
                    .retain_owner(Arc::new((root_owner, method.clone())));
                #[cfg(feature = "execution-profile")]
                self.execution_recorder.finished(
                    class,
                    method,
                    Ok(function.code_bytes()),
                    started.elapsed(),
                );
                log_fast_jit_symbol(
                    "T1",
                    class,
                    method,
                    function.entry_point_addr(),
                    function.code_bytes(),
                );
                log_fast_jit_outcome(class, method, None);
                (Some(Arc::new(function)), inlined_ptrs)
            }
            Err(error) => {
                let elapsed_ns = compile_started.map_or(0, |s| {
                    u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
                });
                self.metrics.record_compile(elapsed_ns, 0, false);
                #[cfg(feature = "execution-profile")]
                self.execution_recorder.finished(
                    class,
                    method,
                    Err(error.to_string()),
                    started.elapsed(),
                );
                log_fast_jit_outcome(class, method, Some(&error));
                (None, Vec::new())
            }
        };
        // Publish under the same lock as invalidation. Concurrent compilations of the
        // same method must share one cached function so every active IC remains reachable.
        let publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || cha_guard.finish_is_stale()
            || self.is_deopt_blacklisted(key)
        {
            return None;
        }
        self.fast_cache_has_entries
            .store(true, std::sync::atomic::Ordering::Release);
        let ok = compiled.is_some();
        let mut inserted = false;
        let published = self
            .fast_cache
            .entry(key)
            .or_insert_with(|| {
                inserted = true;
                FastCacheEntry {
                    declaring_class_ptr,
                    inlined_class_ptrs,
                    function: compiled,
                    compiled_recv_gen: 0,
                }
            })
            .function
            .clone();
        let committed_pinned = if inserted && ok {
            inliner.commit_pending_unloadable_ic_refs(self)
        } else {
            Vec::new()
        };
        if let Some(func) = &published {
            self.register_function_ic_tables(key, func);
            method.clear_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
            method.set_jit_gate_flag(Method::JIT_GATE_FAST_COMPILED);
        } else {
            method.clear_jit_gate_flag(Method::JIT_GATE_FAST_COMPILED);
            method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
        }
        self.bump_fast_cache_epoch();
        drop(in_flight_guard);
        if let Some(func) = &published
            && func.tier() == 1
            && func.ic_table().has_t1_promotion_sites()
            && (method.name() != "<init>" || func.ic_table().has_loops())
            && (!cfg!(target_family = "wasm")
                || (!is_jdk_class_name(class.name())
                    && (method.code().len() <= 640
                        || ristretto_jit::fast::FastCompiler::has_loop(method.definition()))))
        {
            self.register_reopt_candidate(class, method);
        }
        drop(publication);
        drop(committed_pinned);
        #[cfg(target_family = "wasm")]
        if published.is_some()
            && !crate::fast_jit::wasm_rt::is_coop_yield_suppressed()
            && crate::fast_jit::wasm_rt::coop_turn_expired()
        {
            crate::fast_jit::wasm_rt::coop_yield_fair(thread.id()).await;
        }
        published
    }

    /// Records a call across the expensive Fast-JIT -> interpreter FFI boundary.
    ///
    /// At `16` slow-path hits, schedules the callee on the high-priority background queue so it
    /// compiles off-thread ahead of cold bootstrap jobs with zero mutator stall; if it is still
    /// uncompiled by `512` hits (`128` for non-JDK methods in tiered batch mode, `32` otherwise),
    /// returns `true` so the caller compiles it synchronously and immediately populates
    /// `CallIc::DIRECT_FAST`.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn record_jit_slow_call_and_should_compile_eager(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> bool {
        if self.interpreted
            || self
                .bootstrapping
                .load(std::sync::atomic::Ordering::Acquire)
            || method.is_native()
            || method.is_abstract()
            || (method.jit_gate_flags() & Method::JIT_GATE_FAST_REJECTED) != 0
            || is_daemon_blocking_method(class, method)
            || is_stack_sensitive_method(class, method)
        {
            return false;
        }
        let key = cache_key(method);
        if self.fast_cache.contains_key(&key) || self.tier1_in_flight.contains(key) {
            return false;
        }
        let hits = if let Some(inv_entry) = self.fast_invocations.get(&key) {
            inv_entry
                .jit_slow_hits
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1
        } else {
            let declaring_class_ptr = Arc::as_ptr(class) as usize;
            let inv_entry =
                self.fast_invocations
                    .entry(key)
                    .or_insert_with(|| FastInvocationEntry {
                        declaring_class_ptr,
                        count: std::sync::atomic::AtomicU32::new(0),
                        jit_slow_hits: std::sync::atomic::AtomicU32::new(0),
                        threshold: 0,
                    });
            inv_entry
                .jit_slow_hits
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1
        };
        let is_jdk = is_jdk_class_name(class.name());
        let bg_threshold = if is_jdk { 32 } else { 16 };
        let eager_threshold = if is_jdk {
            512
        } else if self.batch_compilation_enabled {
            128
        } else {
            32
        };
        if self.batch_compilation_enabled
            && (hits == bg_threshold
                || (hits > bg_threshold && hits < eager_threshold && hits.is_multiple_of(64)))
        {
            self.enqueue_tier1_background_prio(vm, class, method, true);
            return false;
        }
        hits >= eager_threshold && !self.tier1_in_flight.contains(key)
    }

    /// Compiles an ephemeral synthetic `MethodHandle`/`LambdaForm` thunk immediately into a
    /// standalone [`ristretto_jit::fast::FastFunction`] with inline preloading of its pre-resolved
    /// targets.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::unused_async,
            clippy::unused_async_trait_impl,
            reason = "async signature shared with native implementation"
        )
    )]
    pub(crate) async fn compile_mh_thunk(
        &self,
        vm: &VM,
        thread: &Thread,
        owner: &Arc<crate::fast_jit::CompiledClassOwner>,
        method: &Arc<Method>,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        // On `wasm32`, synthetic `MhThunk.invoke` frames cannot be resumed by the Register VM
        // after a cooperative yield; keep synthetic thunks on the standard MH path on `wasm32`.
        #[cfg(target_family = "wasm")]
        {
            let _ = (vm, thread, owner);
            method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
            None
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if self.interpreted || self.shut_down.load(std::sync::atomic::Ordering::Acquire) {
                method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
                return None;
            }
            if !ristretto_jit::fast::FastCompiler::can_compile(
                &owner.class_file,
                method.definition(),
            ) {
                method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
                return None;
            }
            let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
            let mut cha_guard = ChaCompileGuard::begin(&self.cha);
            self.ensure_core_layouts(vm.garbage_collector());
            let inliner = preload_mh_thunk_provider(vm, self, owner, method, cha_guard.id()).await;
            let class_ptr = Arc::as_ptr(owner) as usize;
            let method_ptr = Arc::as_ptr(method) as usize;
            let Ok(function) = self.compile_fast_detached(
                thread,
                &owner.class_file,
                method.definition(),
                class_ptr,
                method_ptr,
                &inliner,
            ) else {
                method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
                return None;
            };
            let mut inlined_class_ptrs = collect_inlined_class_ptrs(&function, &inliner);
            if let Some(thunk) = &owner.mh_thunk {
                for cls in &thunk.referenced_classes {
                    let cls_ptr = Arc::as_ptr(cls) as usize;
                    if !inlined_class_ptrs.contains(&cls_ptr) {
                        inlined_class_ptrs.push(cls_ptr);
                    }
                }
            }
            let mut retired = self
                .retired_fast_functions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.shut_down.load(std::sync::atomic::Ordering::Acquire) {
                method.set_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
                return None;
            }
            if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
                || cha_guard.finish_is_stale()
            {
                return None;
            }
            let committed_pinned = inliner.commit_pending_unloadable_ic_refs(self);
            function
                .ic_table()
                .retain_owner(Arc::new((owner.clone(), method.clone())));
            let compiled = Arc::new(function);
            self.register_function_ic_tables(0, &compiled);
            // Register the compiled thunk so `invalidate_all`, `invalidate_cha_dependents`, and
            // `on_classes_unloaded` sweep its ICs and evict caller `IndyIc`/`CallIc::MH_FAST`
            // entries pointing at it.
            retired.push((
                cache_key(method),
                Arc::as_ptr(&owner.class) as usize,
                inlined_class_ptrs,
                Arc::clone(&compiled),
            ));
            drop(retired);
            drop(committed_pinned);
            Some(compiled)
        }
    }

    fn resolve_trampoline_intrinsic(
        thread: &Thread,
        intrinsic: crate::intrinsic_methods::BoundIntrinsic,
    ) -> Option<crate::fast_jit::SyncTrampolineIntrinsic> {
        match intrinsic {
            crate::intrinsic_methods::BoundIntrinsic::Builtin(
                crate::intrinsic_methods::IntrinsicMethod::Async(_),
            )
            | crate::intrinsic_methods::BoundIntrinsic::CustomAsync(_) => None,
            crate::intrinsic_methods::BoundIntrinsic::Builtin(builtin) => {
                Some(crate::fast_jit::SyncTrampolineIntrinsic::Builtin(builtin))
            }
            crate::intrinsic_methods::BoundIntrinsic::CustomSync(id) => {
                let handler = thread
                    .vm()
                    .ok()?
                    .method_registry()
                    .resolve_custom_sync(id)
                    .ok()?;
                Some(crate::fast_jit::SyncTrampolineIntrinsic::CustomSync(
                    handler,
                ))
            }
        }
    }

    /// Compiles and caches a lightweight fast-JIT trampoline for any synchronous (`Sync`,
    /// `SyncFast`, or `AsyncFast`) VM intrinsic method so JIT callers can dispatch directly
    /// through `CallIc` / `IndyIc`. Custom callbacks still mirror Java frames for stack inspection.
    ///
    /// Returns `None` if interpreted mode is active, the intrinsic is purely async, the method is
    /// `ACC_SYNCHRONIZED` (requires VM monitor acquisition), the method is stack-sensitive, or a
    /// custom return value requires asynchronous reference type resolution.
    #[expect(
        clippy::too_many_lines,
        reason = "deduplicates, builds sync intrinsic descriptor, detaches around Cranelift compile, and publishes atomically"
    )]
    pub(crate) fn compile_sync_intrinsic(
        &self,
        thread: &Thread,
        class: &Arc<Class>,
        method: &Arc<Method>,
        intrinsic: crate::intrinsic_methods::BoundIntrinsic,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if self.interpreted
            || method
                .access_flags()
                .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
            || is_stack_sensitive_method(class, method)
            || is_daemon_blocking_method(class, method)
        {
            return None;
        }
        let trampoline_intrinsic = Self::resolve_trampoline_intrinsic(thread, intrinsic)?;
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let key = cache_key(method);
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.function.clone();
        }
        if !self
            .tier1_in_flight
            .try_insert_for_gen(key, generation, || {
                method.set_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
            })
        {
            return self.fast_cache.get(&key)?.function.clone();
        }
        let in_flight_guard = Tier1InFlightGuard(self, key, generation, method);
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.function.clone();
        }
        let method_descriptor = ristretto_classfile::JavaStr::cow_from_str(method.descriptor());
        let (param_types, ret_type) =
            ristretto_classfile::FieldType::parse_method_descriptor(&method_descriptor).ok()?;
        let mut arg_kinds =
            Vec::with_capacity(param_types.len() + usize::from(!method.is_static()));
        if !method.is_static() {
            arg_kinds.push(ristretto_jit::fast::FastValueKind::Object);
        }
        for ft in &param_types {
            arg_kinds.push(crate::fast_jit::field_type_to_fast_kind(ft));
        }
        let return_kind = ret_type.as_ref().map_or(
            ristretto_jit::fast::FastValueKind::Void,
            crate::fast_jit::field_type_to_fast_kind,
        );
        let custom = matches!(
            trampoline_intrinsic,
            crate::fast_jit::SyncTrampolineIntrinsic::CustomSync(_)
        );
        // Reference assignability can require class loading, so use normal VM dispatch.
        if custom && return_kind == ristretto_jit::fast::FastValueKind::Object {
            return None;
        }
        let cname = class.name();
        let mname = method.name();
        let (
            builtin_may_touch_monitors,
            builtin_is_identity_hash,
            builtin_pure_no_gc,
            builtin_needs_stack_sync,
        ) = sync_intrinsic_flags(cname, mname);
        let may_touch_monitors = custom || builtin_may_touch_monitors;
        let is_identity_hash = !custom && builtin_is_identity_hash;
        let pure_no_gc = !custom && builtin_pure_no_gc;
        let needs_stack_sync = !custom && builtin_needs_stack_sync;
        let trampoline_desc = Arc::new(crate::fast_jit::SyncIntrinsicDesc {
            intrinsic: trampoline_intrinsic,
            arg_kinds: arg_kinds.clone().into_boxed_slice(),
            ret_type,
            may_touch_monitors,
            pure_no_gc,
            needs_stack_sync,
            #[cfg(target_family = "wasm")]
            debug_name: format!("{cname}.{mname}"),
        });
        let trampoline_ptr = Arc::as_ptr(&trampoline_desc) as usize;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let fast_compiler = self.fast_compiler()?;
        let compile = || {
            with_compile_stack(|| {
                if is_identity_hash {
                    fast_compiler.compile_identity_hash_trampoline(
                        arg_kinds,
                        return_kind,
                        trampoline_ptr,
                        trampoline_desc as Arc<dyn std::any::Any + Send + Sync>,
                        &symbols,
                    )
                } else {
                    fast_compiler.compile_sync_intrinsic_trampoline(
                        arg_kinds,
                        return_kind,
                        trampoline_ptr,
                        trampoline_desc as Arc<dyn std::any::Any + Send + Sync>,
                        &symbols,
                    )
                }
            })
        };
        let function = if let Some(gc_ctx) = thread.gc_context() {
            gc_ctx.detach_while(compile)
        } else {
            compile()
        }
        .ok()?;
        let compiled = Some(Arc::new(function));
        let _publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation {
            return None;
        }
        self.fast_cache_has_entries
            .store(true, std::sync::atomic::Ordering::Release);
        let published = self
            .fast_cache
            .entry(key)
            .or_insert_with(|| FastCacheEntry {
                declaring_class_ptr: Arc::as_ptr(class) as usize,
                inlined_class_ptrs: Vec::new(),
                function: compiled,
                compiled_recv_gen: 0,
            })
            .function
            .clone();
        if let Some(func) = &published {
            self.register_function_ic_tables(key, func);
            method.clear_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
            method.set_jit_gate_flag(Method::JIT_GATE_FAST_COMPILED);
        }
        self.bump_fast_cache_epoch();
        drop(in_flight_guard);
        published
    }

    /// Compiles a Fast-JIT trampoline for a native JNI method:
    /// - Static primitive-only methods (when `-Xcheck:jni` is disabled) lower to a direct native
    ///   C-ABI Cranelift stub (`jit_fast_jni_enter` -> direct `call_indirect` to the C function ->
    ///   `jit_fast_jni_exit`) with zero `Parameters` allocation and zero Tokio `block_on`.
    /// - All other native JNI methods (instance methods, object/array arguments or returns, or
    ///   `-Xcheck:jni`) coalesce onto `CALL_SYNC_INTRINSIC` (`SyncTrampolineIntrinsic::JniSync`),
    ///   invoking `invoke_jni_resolved_sync` synchronously without Tokio `block_on`.
    #[cfg(not(target_family = "wasm"))]
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "mirrors caller-resolved JNI dispatch metadata, lowers direct C-ABI or sync JNI trampoline, and tracks class invalidation keys"
    )]
    pub(crate) fn compile_jni_trampoline(
        &self,
        vm: &Arc<VM>,
        thread: &Arc<Thread>,
        class: &Arc<Class>,
        method: &Arc<Method>,
        native_fn_ptr: usize,
        static_class_mirror: Option<ristretto_classloader::Value>,
        jni_epoch: u64,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if self.interpreted
            || method
                .access_flags()
                .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
            || is_stack_sensitive_method(class, method)
            || is_daemon_blocking_method(class, method)
        {
            return None;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let key = cache_key(method);
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.function.clone();
        }
        if !self
            .tier1_in_flight
            .try_insert_for_gen(key, generation, || {
                method.set_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
            })
        {
            return self.fast_cache.get(&key)?.function.clone();
        }
        let in_flight_guard = Tier1InFlightGuard(self, key, generation, method);
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.function.clone();
        }
        let method_descriptor = ristretto_classfile::JavaStr::cow_from_str(method.descriptor());
        let (param_types, ret_type) =
            ristretto_classfile::FieldType::parse_method_descriptor(&method_descriptor).ok()?;

        let to_jni_prim = |ft: &ristretto_classfile::FieldType| match ft {
            ristretto_classfile::FieldType::Base(base) => Some(match base {
                ristretto_classfile::BaseType::Boolean => {
                    ristretto_jit::fast::JniPrimitiveKind::Boolean
                }
                ristretto_classfile::BaseType::Byte => ristretto_jit::fast::JniPrimitiveKind::Byte,
                ristretto_classfile::BaseType::Char => ristretto_jit::fast::JniPrimitiveKind::Char,
                ristretto_classfile::BaseType::Short => {
                    ristretto_jit::fast::JniPrimitiveKind::Short
                }
                ristretto_classfile::BaseType::Int => ristretto_jit::fast::JniPrimitiveKind::Int,
                ristretto_classfile::BaseType::Long => ristretto_jit::fast::JniPrimitiveKind::Long,
                ristretto_classfile::BaseType::Float => {
                    ristretto_jit::fast::JniPrimitiveKind::Float
                }
                ristretto_classfile::BaseType::Double => {
                    ristretto_jit::fast::JniPrimitiveKind::Double
                }
            }),
            ristretto_classfile::FieldType::Object(_)
            | ristretto_classfile::FieldType::Array(_) => None,
        };

        let direct_prim_params: Option<Vec<ristretto_jit::fast::JniPrimitiveKind>> =
            if method.is_static() && !vm.jni_runtime().check_jni {
                param_types.iter().map(to_jni_prim).collect()
            } else {
                None
            };
        let direct_prim_ret: Option<Option<ristretto_jit::fast::JniPrimitiveKind>> = match &ret_type
        {
            None => Some(None),
            Some(rt) => to_jni_prim(rt).map(Some),
        };

        let fast_compiler = self.fast_compiler()?;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let mips_fp_declined =
            |params: &[ristretto_jit::fast::JniPrimitiveKind],
             ret: Option<ristretto_jit::fast::JniPrimitiveKind>| {
                cfg!(all(
                    target_arch = "mips",
                    target_endian = "little",
                    target_os = "linux"
                )) && (params.iter().any(|k| {
                    matches!(
                        k,
                        ristretto_jit::fast::JniPrimitiveKind::Float
                            | ristretto_jit::fast::JniPrimitiveKind::Double
                    )
                }) || matches!(
                    ret,
                    Some(
                        ristretto_jit::fast::JniPrimitiveKind::Float
                            | ristretto_jit::fast::JniPrimitiveKind::Double
                    )
                ))
            };
        let direct_compiled = if let (
            Some(jni_params),
            Some(jni_ret),
            Some(ristretto_classloader::Value::Object(Some(mirror_obj))),
        ) = (
            direct_prim_params,
            direct_prim_ret,
            static_class_mirror.clone(),
        ) && !mips_fp_declined(&jni_params, jni_ret)
        {
            let jni_runtime = Arc::clone(vm.jni_runtime());
            let jclass_handle = jni_runtime.global_refs.add(mirror_obj);
            if jclass_handle.is_null() {
                return None;
            }
            let pinned_ref =
                crate::fast_jit::jni_bridge::PinnedJniClassRef::new(jni_runtime, jclass_handle);
            let jclass_addr = pinned_ref.handle_addr();
            let meta = Arc::new(crate::fast_jit::jni_bridge::JniDirectMeta {
                class: Arc::clone(class),
                method: Arc::clone(method),
                _jclass_ref: pinned_ref,
            });
            let meta_ptr = Arc::as_ptr(&meta) as usize;
            let class_addr = Arc::as_ptr(class) as usize;
            let method_addr = Arc::as_ptr(method) as usize;
            let env_layout = crate::fast_jit::jni_bridge::jni_direct_env_layout();
            let enter_ptr = crate::fast_jit::jni_bridge::jit_fast_jni_enter as *const () as usize;
            let exit_ptr = crate::fast_jit::jni_bridge::jit_fast_jni_exit as *const () as usize;
            let inline_exit_slow_ptr =
                crate::fast_jit::jni_bridge::jit_fast_jni_inline_exit_slow as *const () as usize;
            let compile = || {
                with_compile_stack(|| {
                    fast_compiler.compile_jni_direct_trampoline(
                        &jni_params,
                        jni_ret,
                        native_fn_ptr,
                        jclass_addr,
                        class_addr,
                        method_addr,
                        meta_ptr,
                        env_layout,
                        enter_ptr,
                        exit_ptr,
                        inline_exit_slow_ptr,
                        meta as Arc<dyn std::any::Any + Send + Sync>,
                        &symbols,
                    )
                })
            };
            if let Some(gc_ctx) = thread.gc_context() {
                gc_ctx.detach_while(compile)
            } else {
                compile()
            }
            .ok()
        } else {
            None
        };
        let compiled_fn = if let Some(direct) = direct_compiled {
            direct
        } else {
            let mut arg_kinds =
                Vec::with_capacity(param_types.len() + usize::from(!method.is_static()));
            if !method.is_static() {
                arg_kinds.push(ristretto_jit::fast::FastValueKind::Object);
            }
            for ft in &param_types {
                arg_kinds.push(crate::fast_jit::field_type_to_fast_kind(ft));
            }
            let return_kind = ret_type.as_ref().map_or(
                ristretto_jit::fast::FastValueKind::Void,
                crate::fast_jit::field_type_to_fast_kind,
            );
            let trampoline_desc = Arc::new(crate::fast_jit::SyncIntrinsicDesc {
                intrinsic: crate::fast_jit::SyncTrampolineIntrinsic::JniSync {
                    class: Arc::clone(class),
                    method: Arc::clone(method),
                    native_fn_ptr,
                    static_class_mirror,
                },
                arg_kinds: arg_kinds.clone().into_boxed_slice(),
                ret_type,
                may_touch_monitors: true,
                pure_no_gc: false,
                needs_stack_sync: false,
            });
            let trampoline_ptr = Arc::as_ptr(&trampoline_desc) as usize;
            let compile = || {
                with_compile_stack(|| {
                    fast_compiler.compile_sync_intrinsic_trampoline(
                        arg_kinds,
                        return_kind,
                        trampoline_ptr,
                        trampoline_desc as Arc<dyn std::any::Any + Send + Sync>,
                        &symbols,
                    )
                })
            };
            if let Some(gc_ctx) = thread.gc_context() {
                gc_ctx.detach_while(compile)
            } else {
                compile()
            }
            .ok()?
        };

        let compiled = Some(Arc::new(compiled_fn));
        let class_ptr = Arc::as_ptr(class) as usize;
        let _publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || vm.jni_runtime().native_cache_epoch() != jni_epoch
        {
            return None;
        }
        self.fast_cache_has_entries
            .store(true, std::sync::atomic::Ordering::Release);
        let result = self
            .fast_cache
            .entry(key)
            .or_insert_with(|| FastCacheEntry {
                declaring_class_ptr: class_ptr,
                inlined_class_ptrs: Vec::new(),
                function: compiled,
                compiled_recv_gen: 0,
            })
            .function
            .clone();
        if let Some(func) = &result {
            self.register_function_ic_tables(key, func);
            method.clear_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
            method.set_jit_gate_flag(Method::JIT_GATE_FAST_COMPILED);
        }
        self.bump_fast_cache_epoch();
        self.jni_trampoline_keys
            .entry(class_ptr)
            .or_default()
            .push(key);
        drop(in_flight_guard);
        result
    }
}
