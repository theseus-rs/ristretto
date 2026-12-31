use super::compile::with_compile_stack;
use super::inliner::{InlineContext, MegaReoptMode, build_sync_inline_provider};
use super::policy::{can_redefine_classes, is_jdk_class_name, log_fast_jit_symbol};
#[cfg(not(target_family = "wasm"))]
use super::policy::{is_daemon_blocking_method, is_stack_sensitive_method, log_fast_jit_outcome};
use super::profiling::collect_inlined_class_ptrs;
use super::{
    ChaCompileGuard, Compiler, FastCacheEntry, InFlightGuard, OsrCacheKey, OuterLoopCaller,
    RetiredFastEntry, cache_key,
};
#[cfg(not(target_family = "wasm"))]
use super::{Tier1InFlightGuard, Tier2Job};
use crate::VM;
use ristretto_classloader::{Class, Method};
use std::sync::Arc;

impl Compiler {
    /// Returns `true` if `method_ptr` has been marked as having hot throw/catch paths that should
    /// be compiled inline without `DeoptReason::ColdThrow` uncommon traps.
    #[inline]
    pub(crate) fn is_cold_throw_hot(&self, method_ptr: usize) -> bool {
        self.cold_throw_hot_methods.contains(&method_ptr)
    }

    /// Marks `root_method` (and any inlined inner methods in the deoptimizing stack) as having hot
    /// throw/catch paths and enqueues a high-priority background recompilation without `ColdThrow`
    /// uncommon traps.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn on_hot_cold_throw(
        &self,
        vm: &VM,
        root_class: &Arc<Class>,
        root_method: &Arc<Method>,
        inner_methods: &[Arc<Method>],
    ) {
        let key = cache_key(root_method);
        self.cold_throw_hot_methods.insert(key);
        for inner in inner_methods {
            self.cold_throw_hot_methods.insert(cache_key(inner));
        }
        if self.interpreted
            || self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || !root_class.is_linked()
            || can_redefine_classes(vm)
        {
            return;
        }
        let Some(old_fn) = self.fast_cache.get(&key).and_then(|e| e.function.clone()) else {
            return;
        };
        let Some(compiler_arc) = vm.compiler_arc() else {
            return;
        };
        if !self.tier2_in_flight.insert(key) {
            return;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let job = Tier2Job {
            compiler: Arc::downgrade(compiler_arc),
            gc: Arc::downgrade(vm.garbage_collector()),
            string_pool: Arc::downgrade(vm.string_pool_arc()),
            method_registry: Arc::clone(vm.method_registry_arc()),
            reg_vm_cache: Arc::clone(vm.reg_vm_cache_arc()),
            verify_mode: vm.configuration().verify_mode(),
            finalization_enabled: ristretto_types::VM::finalization_enabled(vm),
            jvmti: Arc::downgrade(vm.jvmti_manager()),
            instrumentation: ristretto_types::InstrumentationManager::for_vm(vm)
                .ok()
                .map(|m| Arc::downgrade(&m)),
            class: root_class.clone(),
            method: root_method.clone(),
            old_fn: Some(old_fn),
            generation,
            mega_triggered: false,
        };
        let _ = self.enqueue_bg_compile_job_with_prio(job, key, true);
    }

    /// Enqueues a background Tier-2 profile-guided recompilation for `method` when called from a
    /// populated `CallIc` slow path (ensuring methods reached via direct JIT-to-JIT calls also
    /// promote to Tier-2).
    pub(crate) fn maybe_enqueue_tier2_from_ic(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) {
        if self.interpreted || !class.is_linked() {
            return;
        }
        let key = cache_key(method);
        let Some(old_fn) = self.fast_cache.get(&key).and_then(|e| e.function.clone()) else {
            return;
        };
        self.maybe_enqueue_tier2(vm, class, method, &old_fn);
    }

    pub(crate) fn maybe_enqueue_tier2_t1_hot(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) {
        if self.interpreted
            || !class.is_linked()
            || (cfg!(target_family = "wasm") && is_jdk_class_name(class.name()))
        {
            return;
        }
        let key = cache_key(method);
        let Some(old_fn) = self.fast_cache.get(&key).and_then(|e| e.function.clone()) else {
            return;
        };
        self.maybe_enqueue_tier2_inner(vm, class, method, &old_fn, false, true);
    }

    /// Lazily spawns the background Tier-2 worker thread (once per VM) and enqueues `method` for
    /// profile-guided speculative recompilation if it has populated PIC sites and remaining
    /// Tier-2 specialization budget (`<= 2` attempts per generation).
    pub(crate) fn maybe_enqueue_tier2(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
        old_fn: &Arc<ristretto_jit::fast::FastFunction>,
    ) {
        self.maybe_enqueue_tier2_inner(vm, class, method, old_fn, false, false);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "tier-2 eligibility checks, wasm synchronous fallback, and native background worker dispatch"
    )]
    pub(super) fn maybe_enqueue_tier2_inner(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
        old_fn: &Arc<ristretto_jit::fast::FastFunction>,
        pic_miss_reopt: bool,
        t1_hot_promote: bool,
    ) {
        // Skip Tier-2+ recompilation on cold startup bytecode generators (`jdk/internal/classfile`)
        // and cap recompiles on huge methods to avoid wasting 100-160 ms compiling 400+ KiB blocks.
        if class.name().starts_with("jdk/internal/classfile/") {
            return;
        }
        let max_tier2_attempts = if method.code().len() > 800 {
            super::MAX_TIER2_ATTEMPTS.min(2)
        } else {
            super::MAX_TIER2_ATTEMPTS
        };
        let key = cache_key(method);
        let attempts_so_far = self.tier2_attempts.get(&key).map_or(0, |a| *a);
        if attempts_so_far >= max_tier2_attempts {
            return;
        }
        let method_has_loop = ristretto_jit::fast::FastCompiler::has_loop(method.definition());
        let is_reprofile = old_fn.tier() == 2 && self.reprofiled_mega.contains_key(&key);
        let has_hot_mega = match old_fn.tier() {
            5.. => false,
            4 if cfg!(target_family = "wasm") => {
                old_fn.ic_table().has_hot_megamorphic_profile_above(
                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_WASM_PHASE_SHIFT_THRESHOLD,
                )
            }
            3 => old_fn.ic_table().has_hot_megamorphic_profile_above(
                if cfg!(target_family = "wasm") {
                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_WASM_EXPAND_THRESHOLD
                } else {
                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_RESPECIALIZE_THRESHOLD
                },
            ),
            2 if is_reprofile => old_fn.ic_table().has_hot_megamorphic_profile_above(
                ristretto_jit::fast::CallIcMega::MEGA_PROFILE_REPROFILE_THRESHOLD,
            ),
            _ if cfg!(target_family = "wasm") && !method_has_loop => {
                // Skip compiling a redundant loop-free megamorphic wrapper when all of its
                // megamorphic sites are inlined from an inner callee already stabilized at T4+.
                let profiles = old_fn.ic_table().all_megamorphic_profiles(1);
                let redundant_wrapper = !profiles.is_empty()
                    && profiles.iter().all(|(mptr, _, _)| {
                        *mptr != key && self.stabilized_mega_callees.contains(mptr)
                    });
                !redundant_wrapper
                    && old_fn.ic_table().has_hot_megamorphic_profile_cost_scaled(
                        ristretto_jit::fast::CallIcMega::MEGA_PROFILE_LOOPFREE_WASM_THRESHOLD,
                        32_000,
                    )
            }
            _ if cfg!(target_family = "wasm") => {
                old_fn.ic_table().has_hot_megamorphic_profile_cost_scaled(
                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_WASM_THRESHOLD,
                    12_000,
                )
            }
            _ => old_fn.ic_table().has_hot_megamorphic_profile(),
        };
        let max_pic_heal_attempts: u8 = if cfg!(target_family = "wasm") && !method_has_loop {
            2
        } else {
            3
        };
        let has_new_t2_pic = pic_miss_reopt
            && (old_fn.tier() == 1 || old_fn.tier() == 2)
            && !is_reprofile
            && attempts_so_far < max_pic_heal_attempts
            && old_fn.ic_table().has_populated_guarded_miss();
        let eligible = match old_fn.tier() {
            0 | 1 => {
                old_fn.ic_table().has_populated_pic_sites()
                    || has_hot_mega
                    || has_new_t2_pic
                    || (t1_hot_promote
                        && old_fn.ic_table().needs_t1_promotion()
                        && old_fn.ic_table().has_t1_promotion_sites())
            }
            2 => has_hot_mega || has_new_t2_pic,
            3 => has_hot_mega,
            4 if cfg!(target_family = "wasm") => has_hot_mega,
            _ => false,
        };
        if self.interpreted
            || self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || !eligible
            || !class.is_linked()
            || can_redefine_classes(vm)
        {
            return;
        }
        #[cfg(not(target_family = "wasm"))]
        let Some(compiler_arc) = vm.compiler_arc() else {
            return;
        };
        if !self.tier2_in_flight.insert(key) {
            return;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        #[cfg(target_family = "wasm")]
        {
            let ctx = InlineContext {
                compiler: Some(self),
                gc: vm.garbage_collector(),
                string_pool: Some(vm.string_pool()),
                method_registry: vm.method_registry_arc(),
                reg_vm_cache: vm.reg_vm_cache_arc(),
                verify_mode: vm.configuration().verify_mode(),
                finalization_enabled: ristretto_types::VM::finalization_enabled(vm),
                can_redefine_classes: can_redefine_classes(vm),
            };
            let mega_triggered = !pic_miss_reopt && !t1_hot_promote;
            self.compile_tier2_sync(ctx, class, method, old_fn, generation, mega_triggered);
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let mega_triggered = !pic_miss_reopt && !t1_hot_promote;
            let job = Tier2Job {
                compiler: Arc::downgrade(compiler_arc),
                gc: Arc::downgrade(vm.garbage_collector()),
                string_pool: Arc::downgrade(vm.string_pool_arc()),
                method_registry: Arc::clone(vm.method_registry_arc()),
                reg_vm_cache: Arc::clone(vm.reg_vm_cache_arc()),
                verify_mode: vm.configuration().verify_mode(),
                finalization_enabled: ristretto_types::VM::finalization_enabled(vm),
                jvmti: Arc::downgrade(vm.jvmti_manager()),
                instrumentation: ristretto_types::InstrumentationManager::for_vm(vm)
                    .ok()
                    .map(|m| Arc::downgrade(&m)),
                class: class.clone(),
                method: method.clone(),
                old_fn: Some(old_fn.clone()),
                generation,
                mega_triggered,
            };
            let _ = self.enqueue_bg_compile_job(job, key);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn enqueue_bg_compile_job(&self, job: Tier2Job, key: usize) -> bool {
        // Keep user methods and loop-bearing JDK Tier-2 promotions ahead of large loop-free JDK
        // classfile/reflection helpers so background workers never starve hot benchmark methods.
        let is_high_prio = !is_jdk_class_name(job.class.name())
            || (job.old_fn.is_some()
                && ristretto_jit::fast::FastCompiler::has_loop(job.method.definition()));
        self.enqueue_bg_compile_job_with_prio(job, key, is_high_prio)
    }

    #[cfg(not(target_family = "wasm"))]
    fn bg_worker_next_job(channel: &super::BgCompileChannel) -> Option<Tier2Job> {
        let mut q = channel
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let next = if !q.high.is_empty() && (q.low.is_empty() || q.high_streak < 3) {
                q.high_streak = q.high_streak.saturating_add(1);
                q.high.pop_front()
            } else if let Some(low_job) = q.low.pop_front() {
                q.high_streak = 0;
                Some(low_job)
            } else {
                q.high_streak = 0;
                q.high.pop_front()
            };
            if let Some(job) = next {
                return Some(job);
            }
            if q.closed {
                return None;
            }
            q = channel
                .cvar
                .wait(q)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn bg_worker_loop(worker_channel: &super::BgCompileChannel) {
        while let Some(job) = Self::bg_worker_next_job(worker_channel) {
            let (Some(compiler), Some(gc), Some(jvmti)) = (
                job.compiler.upgrade(),
                job.gc.upgrade(),
                job.jvmti.upgrade(),
            ) else {
                continue;
            };
            let key = cache_key(&job.method);
            let can_redefine = jvmti.is_active()
                || job
                    .instrumentation
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .is_some_and(|mgr| {
                        mgr.agents().iter().any(|agent| {
                            let caps = agent.capabilities();
                            caps.can_redefine_classes || caps.can_retransform_classes
                        })
                    });
            if compiler
                .shut_down
                .load(std::sync::atomic::Ordering::Acquire)
                || can_redefine
            {
                if job.old_fn.is_some() {
                    compiler.tier2_in_flight.remove(&key);
                } else if compiler
                    .tier1_in_flight
                    .remove_if_gen(key, job.generation, || {
                        job.method
                            .clear_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
                    })
                {
                    compiler.bump_fast_cache_epoch();
                }
                continue;
            }
            let string_pool = job.string_pool.upgrade();
            let ctx = InlineContext {
                compiler: Some(&compiler),
                gc: &gc,
                string_pool: string_pool.as_deref(),
                method_registry: &job.method_registry,
                reg_vm_cache: &job.reg_vm_cache,
                verify_mode: job.verify_mode,
                finalization_enabled: job.finalization_enabled,
                can_redefine_classes: can_redefine,
            };
            if let Some(old_fn) = job.old_fn {
                compiler.compile_tier2_sync(
                    ctx,
                    &job.class,
                    &job.method,
                    &old_fn,
                    job.generation,
                    job.mega_triggered,
                );
            } else {
                compiler.compile_tier1_sync(ctx, &job.class, &job.method, job.generation);
            }
        }
    }

    #[cfg(not(target_family = "wasm"))]
    pub(super) fn bg_worker_config() -> (usize, usize) {
        if cfg!(all(target_arch = "mips", target_endian = "little")) {
            // Single JIT worker with a lean 2 MiB stack keeps peak RSS bounded on 128 MiB / 32 MiB
            // PlayStation 2 Linux without starving the single-core R5900 mutator.
            (1, 2 * 1024 * 1024)
        } else if cfg!(all(target_arch = "powerpc64", target_endian = "big")) {
            // Keep one PPE SMT thread dedicated to the mutator and avoid parallel Cranelift peak RSS
            // on 256 MiB PlayStation 3 Linux.
            (1, 4 * 1024 * 1024)
        } else {
            let workers =
                (std::thread::available_parallelism().map_or(2, usize::from) / 2).clamp(2, 6);
            (workers, 8 * 1024 * 1024)
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn enqueue_bg_compile_job_with_prio(
        &self,
        job: Tier2Job,
        key: usize,
        is_high_prio: bool,
    ) -> bool {
        const MAX_HIGH_QUEUE: usize = 4096;
        const MAX_LOW_QUEUE: usize = 2048;
        let is_tier2 = job.old_fn.is_some();
        let job_generation = job.generation;
        let method_for_fail = (!is_tier2).then(|| Arc::clone(&job.method));
        let clear_in_flight = |method_for_fail: Option<Arc<Method>>| {
            if is_tier2 {
                self.tier2_in_flight.remove(&key);
            } else if self.tier1_in_flight.remove_if_gen(key, job_generation, || {
                if let Some(m) = method_for_fail {
                    m.clear_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
                }
            }) {
                self.bump_fast_cache_epoch();
            }
        };
        let channel = {
            let mut slot = self
                .tier2_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.shut_down.load(std::sync::atomic::Ordering::Acquire) {
                clear_in_flight(method_for_fail);
                return false;
            }
            if slot.is_none() {
                let channel = Arc::new(super::BgCompileChannel {
                    queue: std::sync::Mutex::new(super::BgCompileQueue {
                        high: std::collections::VecDeque::with_capacity(64),
                        low: std::collections::VecDeque::with_capacity(64),
                        high_streak: 0,
                        closed: false,
                    }),
                    cvar: std::sync::Condvar::new(),
                });
                let (num_workers, worker_stack_size) = Self::bg_worker_config();
                let mut handles = Vec::with_capacity(num_workers);
                for worker_idx in 0..num_workers {
                    let worker_channel = Arc::clone(&channel);
                    if let Ok(handle) = std::thread::Builder::new()
                        .name(format!("ristretto-jit-t2-{worker_idx}"))
                        .stack_size(worker_stack_size)
                        .spawn(move || Self::bg_worker_loop(&worker_channel))
                    {
                        handles.push(handle);
                    }
                }
                if !handles.is_empty() {
                    *slot = Some((channel, handles));
                }
            }
            slot.as_ref().map(|(ch, _)| Arc::clone(ch))
        };
        let Some(channel) = channel else {
            clear_in_flight(method_for_fail);
            return false;
        };
        let pushed = {
            let mut q = channel
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if q.closed {
                false
            } else if is_high_prio {
                if q.high.len() < MAX_HIGH_QUEUE {
                    if is_tier2 {
                        q.high.push_front(job);
                    } else {
                        q.high.push_back(job);
                    }
                    true
                } else {
                    false
                }
            } else if q.low.len() < MAX_LOW_QUEUE {
                if is_tier2 {
                    q.low.push_front(job);
                } else {
                    q.low.push_back(job);
                }
                true
            } else {
                false
            }
        };
        if pushed {
            channel.cvar.notify_one();
            true
        } else {
            clear_in_flight(method_for_fail);
            false
        }
    }

    /// Enqueues a warm non-eager Tier-1 method onto the native background JIT compiler thread so
    /// cold startup and interactive threads never stall on synchronous Cranelift compilation when
    /// a method crosses its tiered invocation threshold.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn enqueue_tier1(&self, vm: &VM, class: &Arc<Class>, method: &Arc<Method>) -> bool {
        let cname = class.name();
        let high_prio = !is_jdk_class_name(cname)
            || cname.starts_with("java/nio/")
            || ristretto_jit::fast::FastCompiler::has_loop(method.definition());
        self.enqueue_tier1_background_prio(vm, class, method, high_prio)
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn enqueue_tier1_background(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) {
        let _ = self.enqueue_tier1(vm, class, method);
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn enqueue_tier1_background_prio(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
        high_prio: bool,
    ) -> bool {
        if self.interpreted
            || self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || !class.is_linked()
            || method.name() == "<clinit>"
            || class.name().starts_with("jdk/internal/classfile/")
            || is_daemon_blocking_method(class, method)
            || can_redefine_classes(vm)
        {
            return false;
        }
        if !class.is_verified_ok() && crate::thread::Thread::should_verify_class(vm, class) {
            return false;
        }
        let Some(compiler_arc) = vm.compiler_arc() else {
            return false;
        };
        let key = cache_key(method);
        if self.is_deopt_blacklisted(key) {
            return false;
        }
        if self.has_fast_cache_entries() && self.fast_cache.contains_key(&key) {
            return false;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        if !self
            .tier1_in_flight
            .try_insert_for_gen(key, generation, || {
                method.set_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
            })
        {
            return true;
        }
        let job = Tier2Job {
            compiler: Arc::downgrade(compiler_arc),
            gc: Arc::downgrade(vm.garbage_collector()),
            string_pool: Arc::downgrade(vm.string_pool_arc()),
            method_registry: Arc::clone(vm.method_registry_arc()),
            reg_vm_cache: Arc::clone(vm.reg_vm_cache_arc()),
            verify_mode: vm.configuration().verify_mode(),
            finalization_enabled: ristretto_types::VM::finalization_enabled(vm),
            jvmti: Arc::downgrade(vm.jvmti_manager()),
            instrumentation: ristretto_types::InstrumentationManager::for_vm(vm)
                .ok()
                .map(|m| Arc::downgrade(&m)),
            class: class.clone(),
            method: method.clone(),
            old_fn: None,
            generation,
            mega_triggered: false,
        };
        self.enqueue_bg_compile_job_with_prio(job, key, high_prio)
    }

    /// Compiles a Tier-1 method on the native background compiler thread and publishes it into
    /// `fast_cache` without blocking any Java mutator thread.
    #[cfg(not(target_family = "wasm"))]
    #[expect(
        clippy::too_many_lines,
        reason = "synchronous background Tier-1 compilation, metric recording, and synchronized cache publication"
    )]
    fn compile_tier1_sync(
        &self,
        ctx: InlineContext<'_>,
        class: &Arc<Class>,
        method: &Arc<Method>,
        generation: usize,
    ) {
        let key = cache_key(method);
        let guard = Tier1InFlightGuard(self, key, generation, method);
        if self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || self.is_deopt_blacklisted(key)
            || self.fast_cache.contains_key(&key)
        {
            return;
        }
        let declaring_class_ptr = Arc::as_ptr(class) as usize;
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
            self.publish_fast_rejection(key, declaring_class_ptr, method, generation, false);
            return;
        }
        let Some(fast_compiler) = self.fast_compiler() else {
            return;
        };
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
            mh_thunk: None,
        });
        let mut cha_guard = ChaCompileGuard::begin(&self.cha);
        self.ensure_core_layouts(ctx.gc);
        let inliner = build_sync_inline_provider(
            ctx,
            self,
            &root_owner,
            method,
            None,
            cha_guard.id(),
            MegaReoptMode::Normal,
        );
        let class_ptr = Arc::as_ptr(&root_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let arena = ctx.gc.arena();
        let heap =
            crate::fast_jit::flat_heap_abi(arena.is_always_contiguous(), arena.uses_inline_cards());
        let compile_started = ristretto_types::metrics::monotonic_now();
        #[cfg(feature = "execution-profile")]
        self.execution_recorder.starting(class, method);
        #[cfg(feature = "execution-profile")]
        let started = std::time::Instant::now();
        let (compiled, inlined_class_ptrs) = match with_compile_stack(|| {
            fast_compiler.compile_with_inliner(
                &class_file,
                method.definition(),
                class_ptr,
                method_ptr,
                heap,
                &symbols,
                &inliner,
            )
        }) {
            Ok(function) => {
                let elapsed_ns = compile_started.map_or(0, |s| {
                    u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
                });
                self.metrics
                    .record_compile(elapsed_ns, method.code().len() as u64, true);
                let inlined_ptrs = collect_inlined_class_ptrs(&function, &inliner);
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
                    "T1-bg",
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
        let publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || self.is_deopt_blacklisted(key)
            || cha_guard.finish_is_stale()
        {
            return;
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
        drop(guard);
        if let Some(func) = &published
            && func.tier() == 1
            && func.ic_table().has_t1_promotion_sites()
            && (method.name() != "<init>" || func.ic_table().has_loops())
        {
            self.register_reopt_candidate(class, method);
        }
        drop(publication);
        drop(committed_pinned);
    }

    pub(super) fn retire_replaced_entry(
        &self,
        retired: &mut Vec<RetiredFastEntry>,
        method_key: usize,
        prev_entry: FastCacheEntry,
        reset_self_calls: bool,
        replacement: Option<&Arc<ristretto_jit::fast::FastFunction>>,
    ) -> Vec<usize> {
        let mut patched_callers: Vec<usize> = Vec::new();
        let Some(prev_fn) = prev_entry.function else {
            return patched_callers;
        };
        let old_addr = prev_fn.entry_point_addr();
        if reset_self_calls {
            prev_fn.ic_table().reset_calls();
        }
        // Publish into `retired_target_map` BEFORE draining `callee_ic_callers` so any concurrent
        // `record_ic_callee_edge` either lands in `callee_ic_callers` before our remove or sees
        // our entry in `retired_target_map` and self-patches.
        self.retired_target_map.insert(
            old_addr,
            replacement.map(|new_fn| (new_fn.entry_point_addr(), Arc::downgrade(new_fn))),
        );
        if let Some((_, caller_tables)) = self.callee_ic_callers.remove(&old_addr) {
            if let Some(new_fn) = replacement {
                let new_addr = new_fn.entry_point_addr();
                let cloned_fn = Arc::clone(new_fn);
                let new_owner: Arc<dyn std::any::Any + Send + Sync> = cloned_fn;
                let mut moved_tables: Vec<usize> = Vec::new();
                for table_ptr in caller_tables {
                    let entry = self
                        .ic_table_registry
                        .get(&table_ptr)
                        .map(|e| (e.value().0, e.value().1.upgrade()));
                    match entry {
                        Some((caller_key, Some(table))) => {
                            if table.replace_target_addr(old_addr, new_addr, &new_owner) {
                                moved_tables.push(table_ptr);
                                if caller_key != 0 && !patched_callers.contains(&caller_key) {
                                    patched_callers.push(caller_key);
                                }
                            }
                        }
                        Some((_, None)) => {
                            self.ic_table_registry.remove(&table_ptr);
                        }
                        None => {}
                    }
                }
                if !moved_tables.is_empty() {
                    let mut dst = self.callee_ic_callers.entry(new_addr).or_default();
                    for table_ptr in moved_tables {
                        if !dst.contains(&table_ptr) {
                            dst.push(table_ptr);
                        }
                    }
                }
            } else {
                for table_ptr in caller_tables {
                    let entry = self
                        .ic_table_registry
                        .get(&table_ptr)
                        .map(|e| e.value().1.upgrade());
                    match entry {
                        Some(Some(table)) => {
                            table.invalidate_target_addr(old_addr);
                        }
                        Some(None) => {
                            self.ic_table_registry.remove(&table_ptr);
                        }
                        None => {}
                    }
                }
            }
        }
        retired.push((
            method_key,
            prev_entry.declaring_class_ptr,
            prev_entry.inlined_class_ptrs,
            prev_fn,
        ));
        patched_callers
    }

    /// Executes a synchronous background Tier-2 compilation using accumulated PIC + Register-VM
    /// receiver profiles and atomically swaps the optimized function into `fast_cache`,
    /// redirecting callers' `CallIc` entries to the new Tier-2 entry point.
    #[expect(
        clippy::too_many_lines,
        reason = "synchronous Tier-2 compilation, publication, and caller IC patching pipeline"
    )]
    fn compile_tier2_sync(
        &self,
        ctx: InlineContext<'_>,
        class: &Arc<Class>,
        method: &Arc<Method>,
        old_fn: &Arc<ristretto_jit::fast::FastFunction>,
        generation: usize,
        mega_triggered: bool,
    ) {
        const MAX_TIER2_ATTEMPTS: u8 = super::MAX_TIER2_ATTEMPTS;
        const MAX_MEGA_REPROFILES: u8 = 1;
        let key = cache_key(method);
        let guard = InFlightGuard(&self.tier2_in_flight, key);

        if self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
        {
            return;
        }
        let still_matches_old_initial = self
            .fast_cache
            .get(&key)
            .and_then(|entry| entry.function.clone())
            .is_some_and(|cur| Arc::ptr_eq(&cur, old_fn));
        if !still_matches_old_initial {
            return;
        }
        let attempt_num = {
            let mut attempts = self.tier2_attempts.entry(key).or_insert(0);
            if *attempts >= MAX_TIER2_ATTEMPTS {
                return;
            }
            *attempts += 1;
            *attempts
        };
        let mega_mode = if matches!(old_fn.tier(), 4 | 5) && cfg!(target_family = "wasm") {
            // Phase-adaptive Tier-4 -> Tier-5 -> Tier-6 re-bundle:
            // `build_sync_inline_provider` reads the accumulated miss counts directly from
            // `old_fn`'s bundled IC tables and merges them via `merge_and_select_mega_targets`
            // into the settled module.
            MegaReoptMode::Final
        } else if old_fn.tier() == 3 {
            let mut reprofs = self.reprofiled_mega.entry(key).or_insert(0);
            *reprofs = reprofs.saturating_add(1);
            if cfg!(target_family = "wasm") {
                if *reprofs >= MAX_MEGA_REPROFILES {
                    MegaReoptMode::Final
                } else {
                    MegaReoptMode::Normal
                }
            } else {
                MegaReoptMode::Reprofile
            }
        } else if old_fn.tier() == 2 {
            let reprofs = self.reprofiled_mega.get(&key).map_or(0, |r| *r);
            if reprofs >= MAX_MEGA_REPROFILES {
                MegaReoptMode::Final
            } else {
                MegaReoptMode::Normal
            }
        } else {
            MegaReoptMode::Normal
        };
        // On `wasm32`, when a hot inner megamorphic dispatch loop reaches final Tier-4 and is
        // directly called by an already-hot outer looping caller, commit the inner loop's merged
        // receiver profile and compile the unified outer+inner `.wasm` module directly instead of
        // wasting ~1.5s compiling a standalone inner Tier-4 module that will never be called again.
        if cfg!(target_family = "wasm")
            && old_fn.tier() == 3
            && mega_mode == MegaReoptMode::Final
            && ristretto_jit::fast::FastCompiler::has_loop(method.definition())
        {
            let profiles = old_fn.ic_table().all_megamorphic_profiles(384);
            if !profiles.is_empty() {
                for (mptr, site_bci, entries) in &profiles {
                    self.merge_mega_profile(*mptr, *site_bci, entries, 4_000);
                }
                let inner_addr = old_fn.entry_point_addr();
                let mut outer_callers: Vec<OuterLoopCaller> = Vec::new();
                for entry in &self.loop_caller_methods {
                    let caller_key = *entry.key();
                    if caller_key == key {
                        continue;
                    }
                    let (Some(caller_cls), Some(caller_m)) =
                        (entry.value().0.upgrade(), entry.value().1.upgrade())
                    else {
                        continue;
                    };
                    let Some(caller_old_fn) = self
                        .fast_cache
                        .get(&caller_key)
                        .and_then(|e| e.function.clone())
                    else {
                        continue;
                    };
                    if caller_old_fn.tier() >= 2
                        && caller_old_fn.ic_table().references_target_addr(inner_addr)
                    {
                        outer_callers.push((caller_key, caller_cls, caller_m, caller_old_fn));
                    }
                }
                if !outer_callers.is_empty() {
                    self.stabilized_mega_callees.insert(key);
                    self.reopt_candidate_methods.remove(&key);
                    self.tier2_attempts.insert(key, MAX_TIER2_ATTEMPTS);
                    let mut rebundled_any = false;
                    for (caller_key, caller_cls, caller_m, caller_old_fn) in outer_callers {
                        if !self.rebundled_caller_pairs.insert((caller_key, key))
                            || !self.tier2_in_flight.insert(caller_key)
                        {
                            continue;
                        }
                        self.tier2_attempts.remove(&caller_key);
                        let gen_now = self.generation.load(std::sync::atomic::Ordering::Acquire);
                        self.compile_tier2_sync(
                            ctx,
                            &caller_cls,
                            &caller_m,
                            &caller_old_fn,
                            gen_now,
                            false,
                        );
                        rebundled_any = true;
                    }
                    if rebundled_any {
                        return;
                    }
                }
            }
        }
        let mut cha_guard = ChaCompileGuard::begin(&self.cha);

        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
            mh_thunk: None,
        });
        let pre_compile_recv_gen = self
            .observed_receivers_gen
            .load(std::sync::atomic::Ordering::Relaxed);
        self.ensure_core_layouts(ctx.gc);
        let inliner = build_sync_inline_provider(
            ctx,
            self,
            &root_owner,
            method,
            Some(old_fn),
            cha_guard.id(),
            mega_mode,
        );
        if old_fn.tier() == 2
            && mega_triggered
            && !ristretto_jit::fast::InlineProvider::is_mega_specialized(&inliner)
            && !ristretto_jit::fast::InlineProvider::has_bundled_mega_callee(&inliner)
        {
            // Already compiled at Tier-2 and the megamorphic promotion trigger declined
            // specialization: skip redundant recompilation and retire from the watchlist so
            // neither Wasm frames nor native JIT arenas waste work/memory.
            self.tier2_attempts.insert(key, MAX_TIER2_ATTEMPTS);
            self.reopt_candidate_methods.remove(&key);
            return;
        }
        let class_ptr = Arc::as_ptr(&root_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let arena = ctx.gc.arena();
        let heap =
            crate::fast_jit::flat_heap_abi(arena.is_always_contiguous(), arena.uses_inline_cards());
        let compile_started = ristretto_types::metrics::monotonic_now();
        let Some(fast_compiler) = self.fast_compiler() else {
            return;
        };
        let compiled = with_compile_stack(|| {
            fast_compiler.compile_with_inliner(
                &class_file,
                method.definition(),
                class_ptr,
                method_ptr,
                heap,
                &symbols,
                &inliner,
            )
        });
        let Ok(function) = compiled else {
            #[cfg(not(target_family = "wasm"))]
            if let Err(err) = compiled {
                log_fast_jit_outcome(class, method, Some(&err));
            }
            self.tier2_attempts.insert(key, MAX_TIER2_ATTEMPTS);
            self.reopt_candidate_methods.remove(&key);
            return;
        };
        let function = if cfg!(target_family = "wasm") && old_fn.tier() >= 4 {
            function.with_tier(old_fn.tier().saturating_add(1))
        } else {
            function
        };
        let elapsed_ns = compile_started.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        #[cfg(target_family = "wasm")]
        crate::fast_jit::wasm_rt::note_wasm_compile_elapsed(elapsed_ns);
        self.metrics
            .record_compile(elapsed_ns, method.code().len() as u64, true);
        let inlined_class_ptrs = collect_inlined_class_ptrs(&function, &inliner);
        function
            .ic_table()
            .retain_owner(Arc::new((root_owner, method.clone())));
        let tag = match function.tier() {
            8.. => "T8",
            7 => "T7",
            6 => "T6",
            5 => "T5",
            4 => "T4",
            3 => "T3",
            _ => "T2",
        };
        log_fast_jit_symbol(
            tag,
            class,
            method,
            function.entry_point_addr(),
            function.code_bytes(),
        );
        if old_fn.tier() == 2
            && function.tier() == 2
            && !self.reprofiled_mega.contains_key(&key)
            && old_fn.ic_table().cold_throw_deopt_count() == 0
            && function.code_bytes().abs_diff(old_fn.code_bytes()) <= 16
        {
            // Guard-miss healing or declined megamorphic bundling produced a functionally
            // identical Tier-2 body; stop re-compiling and evict from the reopt watchlist.
            self.tier2_attempts.insert(key, MAX_TIER2_ATTEMPTS);
            self.reopt_candidate_methods.remove(&key);
            return;
        }
        let tier2_fn = Arc::new(function);

        let mut retired = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let still_matches_old = self
            .fast_cache
            .get(&key)
            .and_then(|entry| entry.function.clone())
            .is_some_and(|cur| Arc::ptr_eq(&cur, old_fn));
        if self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || cha_guard.finish_is_stale()
            || !still_matches_old
        {
            return;
        }
        let committed_pinned = inliner.commit_pending_unloadable_ic_refs(self);
        self.register_function_ic_tables(key, &tier2_fn);
        self.fast_cache_has_entries
            .store(true, std::sync::atomic::Ordering::Release);
        let prev = self.fast_cache.insert(
            key,
            FastCacheEntry {
                declaring_class_ptr: Arc::as_ptr(class) as usize,
                inlined_class_ptrs,
                function: Some(Arc::clone(&tier2_fn)),
                compiled_recv_gen: pre_compile_recv_gen,
            },
        );
        method.clear_jit_gate_flag(Method::JIT_GATE_FAST_REJECTED);
        method.set_jit_gate_flag(Method::JIT_GATE_FAST_COMPILED);
        self.bump_fast_cache_epoch();
        drop(guard);
        let patched_callers = if let Some(prev_entry) = prev {
            self.retire_replaced_entry(&mut retired, key, prev_entry, false, Some(&tier2_fn))
        } else {
            Vec::new()
        };
        // Evict any stale OSR entries for this method so subsequent cooperative-yield resumes
        // don't stay pinned to pre-Tier-2/Tier-4 OSR code.
        let stale_osr_keys: Vec<OsrCacheKey> = self
            .osr_cache
            .iter()
            .filter(|entry| entry.key().0 == key)
            .map(|entry| entry.key().clone())
            .collect();
        for osr_key in stale_osr_keys {
            self.osr_bci_index.remove(&(osr_key.0, osr_key.1));
            if let Some((_, stale_entry)) = self.osr_cache.remove(&osr_key)
                && let Some(stale_fn) = stale_entry.function
            {
                retired.push((
                    osr_key.0,
                    stale_entry.declaring_class_ptr,
                    stale_entry.inlined_class_ptrs,
                    stale_fn,
                ));
            }
        }
        drop(retired);
        drop(committed_pinned);
        if tier2_fn.tier() >= 5 {
            self.reopt_candidate_methods.remove(&key);
        } else if tier2_fn.tier() == 2 && !self.reprofiled_mega.contains_key(&key) {
            let max_pic_heal_attempts: u8 = if cfg!(target_family = "wasm")
                && !ristretto_jit::fast::FastCompiler::has_loop(method.definition())
            {
                2
            } else {
                3
            };
            if (attempt_num >= max_pic_heal_attempts
                || !tier2_fn.ic_table().has_guarded_miss_sites())
                && !tier2_fn.ic_table().has_megamorphic_sites()
            {
                self.reopt_candidate_methods.remove(&key);
            }
        }
        if cfg!(target_family = "wasm")
            && tier2_fn.tier() >= 3
            && !tier2_fn.ic_table().bundled_ic_tables().is_empty()
        {
            // Callees already compiled as intra-module bundled functions inside this hot
            // Tier-3+ dispatch unit do not need redundant standalone Tier-1->Tier-2 promotions
            // later; clear any pending Tier-1 flags and drop them from the reopt watchlist
            // unless their standalone copy still carries active guarded-miss sites.
            for &sub_mptr in tier2_fn.ic_table().bundled_method_ptrs() {
                if sub_mptr != key {
                    let keep_for_guarded_miss = self.fast_cache.get(&sub_mptr).is_some_and(|c| {
                        c.function.as_ref().is_some_and(|sub_fn| {
                            let _ = sub_fn.ic_table().take_t1_promote_ready();
                            sub_fn.tier() == 1 && sub_fn.ic_table().has_guarded_miss_sites()
                        })
                    });
                    if !keep_for_guarded_miss {
                        self.reopt_candidate_methods.remove(&sub_mptr);
                    }
                }
            }
        }
        if cfg!(target_family = "wasm")
            && ristretto_jit::fast::FastCompiler::has_loop(method.definition())
        {
            if tier2_fn.tier() >= 2 && tier2_fn.tier() < 4 {
                self.loop_caller_methods
                    .entry(key)
                    .or_insert_with(|| (Arc::downgrade(class), Arc::downgrade(method)));
            } else if tier2_fn.tier() >= 4 {
                self.stabilized_mega_callees.insert(key);
                if tier2_fn.tier() == 4 {
                    // Keep Tier-4 unified bundles on the reopt watchlist so phase transitions
                    // (e.g. startup -> steady-state) can promote once to final settled Tier-5.
                    self.register_reopt_candidate(class, method);
                }
                // If this Tier-4+ unified bundle already embeds megamorphic inner callees inside
                // its bundled sub-tables (e.g. outer `PC.executeProtected` bundling inner
                // `InterpretedProtectedModeBlock.execute`), suppress redundant standalone T3->T4
                // recompilations of those inner callees.
                if !tier2_fn.ic_table().bundled_ic_tables().is_empty() {
                    for sub_mptr in tier2_fn.ic_table().bundled_root_method_ptrs() {
                        if sub_mptr != key && self.stabilized_mega_callees.contains(&sub_mptr) {
                            self.reopt_candidate_methods.remove(&sub_mptr);
                            self.tier2_attempts.insert(sub_mptr, MAX_TIER2_ATTEMPTS);
                        }
                    }
                    for (sub_mptr, _, _) in tier2_fn.ic_table().all_megamorphic_profiles(1) {
                        if sub_mptr != key {
                            self.stabilized_mega_callees.insert(sub_mptr);
                            self.reopt_candidate_methods.remove(&sub_mptr);
                            self.tier2_attempts.insert(sub_mptr, MAX_TIER2_ATTEMPTS);
                        }
                    }
                }
                // This hot inner dispatch loop just stabilized at final Tier-4: re-bundle any
                // looping caller whose `CallIc` targeted it ONCE so the outer loop and inner loop
                // share a single `.wasm` compilation unit (direct `call $1`).
                for caller_key in patched_callers {
                    if caller_key == key || !self.rebundled_caller_pairs.insert((caller_key, key)) {
                        continue;
                    }
                    let caller_pair = self
                        .loop_caller_methods
                        .get(&caller_key)
                        .and_then(|e| Some((e.value().0.upgrade()?, e.value().1.upgrade()?)));
                    let Some((caller_cls, caller_m)) = caller_pair else {
                        continue;
                    };
                    let caller_old = self
                        .fast_cache
                        .get(&caller_key)
                        .and_then(|e| e.function.clone());
                    let Some(caller_old_fn) = caller_old else {
                        continue;
                    };
                    if caller_old_fn.tier() < 2
                        || caller_old_fn.tier() >= 4
                        || !self.tier2_in_flight.insert(caller_key)
                    {
                        continue;
                    }
                    // Allow one unified outer+inner bundle compile even if earlier guard-miss
                    // healing exhausted `tier2_attempts` before the inner loop reached Tier-4.
                    self.tier2_attempts.remove(&caller_key);
                    let gen_now = self.generation.load(std::sync::atomic::Ordering::Acquire);
                    self.compile_tier2_sync(
                        ctx,
                        &caller_cls,
                        &caller_m,
                        &caller_old_fn,
                        gen_now,
                        false,
                    );
                }
            }
        }
    }
}
