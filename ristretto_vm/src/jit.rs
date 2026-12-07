#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
use crate::{Thread, VM};
#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
use dashmap::DashMap;
#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
use ristretto_classloader::{Class, Method};
use std::sync::Arc;
#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
use tracing::{debug, info};

/// Derives a cache key from the method pointer without allocating a string.
#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
pub(crate) fn cache_key(method: &Arc<Method>) -> usize {
    Arc::as_ptr(method) as usize
}

/// Thread-safe per-VM flat-heap Cranelift JIT compiler managing tiered compilation, inline caches,
/// and per-VM compiled-function caching.
pub struct Compiler {
    /// Production flat-heap fast-path Cranelift compiler.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    #[expect(clippy::struct_field_names)]
    fast_compiler: ristretto_jit::fast::FastCompiler,
    /// Per-VM cache of compiled flat-heap fast functions (`None` = rejected/uncompilable).
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    fast_cache: Arc<DashMap<usize, Option<Arc<ristretto_jit::fast::FastFunction>>>>,
    /// Invocation counters for tiered compilation of hot methods.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    fast_invocations: DashMap<usize, std::sync::atomic::AtomicU32>,
    /// Retired `FastFunction`s kept alive after class redefinition so in-flight native frames
    /// remain valid while their `CallIc` tables have been reset.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    retired_fast_functions: std::sync::Mutex<Vec<Arc<ristretto_jit::fast::FastFunction>>>,
    /// Compilations which span a class redefinition cannot publish their old inline targets.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    generation: std::sync::atomic::AtomicUsize,
    /// Whether tiered threshold compilation is enabled (`false` = `-Xbatch`, compile on first call).
    batch_compilation_enabled: bool,
    /// Whether the compiler is in interpreted-only mode (`-Xint`).
    interpreted: bool,
    /// Shared VM metrics for recording JIT compilation counts and durations.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    metrics: Arc<ristretto_types::VmMetrics>,
    #[cfg(feature = "execution-profile")]
    pub(crate) execution_recorder: Arc<crate::execution_profile::Recorder>,
}

impl std::fmt::Debug for Compiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Compiler");
        #[cfg(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        ))]
        s.field("fast_cache_size", &self.fast_cache.len());
        s.field("batch_compilation_enabled", &self.batch_compilation_enabled)
            .field("interpreted", &self.interpreted)
            .finish_non_exhaustive()
    }
}

impl Compiler {
    /// Creates a new JIT compiler for the VM.
    ///
    /// Returns `None` on targets without native Cranelift JIT support.
    #[must_use]
    pub fn new(batch_compilation: bool, interpreted: bool) -> Option<Self> {
        Self::with_metrics(
            batch_compilation,
            interpreted,
            Arc::new(ristretto_types::VmMetrics::new()),
        )
    }

    /// Creates a new JIT compiler for the VM reporting telemetry into `metrics`.
    #[must_use]
    pub fn with_metrics(
        batch_compilation: bool,
        interpreted: bool,
        metrics: Arc<ristretto_types::VmMetrics>,
    ) -> Option<Self> {
        #[cfg(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        ))]
        {
            let fast_compiler = match ristretto_jit::fast::FastCompiler::new() {
                Ok(compiler) => compiler,
                Err(error) => {
                    debug!("JIT compiler not available: {error:?}");
                    return None;
                }
            };
            Some(Self {
                fast_compiler,
                fast_cache: Arc::new(DashMap::new()),
                fast_invocations: DashMap::new(),
                retired_fast_functions: std::sync::Mutex::new(Vec::new()),
                generation: std::sync::atomic::AtomicUsize::new(0),
                batch_compilation_enabled: batch_compilation,
                interpreted,
                metrics,
                #[cfg(feature = "execution-profile")]
                execution_recorder: Arc::new(crate::execution_profile::Recorder::default()),
            })
        }
        #[cfg(not(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )))]
        {
            let _ = (batch_compilation, interpreted, metrics);
            None
        }
    }

    /// Evicts all compiled functions and resets every `CallIc` table so class redefinition,
    /// class retransformation, or native-method prefix updates take effect immediately even for
    /// callers that were previously compiled or statically inlined.
    #[cfg_attr(
        not(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )),
        expect(
            clippy::unused_self,
            reason = "no-op on targets without FastCompiler JIT"
        )
    )]
    pub(crate) fn invalidate_all(&self) {
        #[cfg(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        ))]
        {
            let mut retired = self
                .retired_fast_functions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.generation
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            for existing in retired.iter() {
                existing.ic_table().reset_calls();
            }
            for entry in self.fast_cache.iter() {
                if let Some(func) = entry.value() {
                    func.ic_table().reset_calls();
                    retired.push(func.clone());
                }
            }
            self.fast_cache.clear();
            self.fast_invocations.clear();
            drop(retired);
        }
    }

    /// Returns whether the compiler is in interpreted-only mode.
    #[must_use]
    pub fn is_interpreted(&self) -> bool {
        self.interpreted
    }

    /// Returns whether tiered threshold compilation is enabled (`false` = synchronous on first call).
    #[cfg(test)]
    #[must_use]
    pub fn is_batch_compilation_enabled(&self) -> bool {
        self.batch_compilation_enabled
    }

    /// Returns the cached compiled fast-JIT function for `method`, if it has already been compiled.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn lookup_fast_compiled(
        &self,
        method: &Arc<Method>,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        let key = cache_key(method);
        let entry = self.fast_cache.get(&key)?;
        entry.clone()
    }

    /// Returns `true` if `method` is permanently ineligible for fast JIT compilation (interpreted
    /// mode, native/abstract, daemon-blocking, or already cached as rejected).
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn is_fast_rejected(&self, class: &Class, method: &Arc<Method>) -> bool {
        if self.interpreted
            || method.is_native()
            || method.is_abstract()
            || is_daemon_blocking_method(class, method)
        {
            return true;
        }
        let key = cache_key(method);
        self.fast_cache
            .get(&key)
            .is_some_and(|entry| entry.is_none())
    }

    /// Tiered lookup / compilation for the production flat-heap fast JIT tier.
    ///
    /// When tiered batch compilation is enabled, compiles immediately for entry points
    /// (`main`/`run`), application methods with loops, or once a method reaches the hot invocation
    /// threshold (`16` calls), avoiding cold JDK bootstrap compilation overhead. When batch
    /// compilation is disabled (`-Xbatch`), compiles eligible methods synchronously on first call.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) async fn compile_fast(
        &self,
        vm: &VM,
        thread: &Thread,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if self.interpreted
            || method.is_native()
            || method.is_abstract()
            || is_daemon_blocking_method(class, method)
        {
            return None;
        }
        let key = cache_key(method);
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.clone();
        }
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        if is_stack_sensitive_method(class, method)
            || !ristretto_jit::fast::FastCompiler::can_compile(&class_file, method.definition())
        {
            #[cfg(feature = "execution-profile")]
            self.execution_recorder.rejected(class, method);
            self.fast_cache.insert(key, None);
            return None;
        }
        let name = class.name();
        let method_name = method.name();
        let is_jdk = is_jdk_class_name(name);
        // Never eagerly compile JDK bootstrap or daemon-thread methods on first call (even under
        // `-Xbatch`), so cold bootstrap stays fast and Tokio shutdown/halt can cancel idle daemon
        // tasks cleanly instead of trapping them inside `block_in_place`.
        // Eagerly compile `VectorSupport` intrinsics so 128-bit Cranelift SIMD kicks in immediately.
        let eager = name == "jdk/internal/vm/vector/VectorSupport"
            || (!is_jdk
                && method_name != "<clinit>"
                && (!self.batch_compilation_enabled
                    || matches!(method_name, "main" | "run")
                    || ristretto_jit::fast::FastCompiler::has_loop(method.definition())));
        if !eager {
            let count = self
                .fast_invocations
                .entry(key)
                .or_insert_with(|| std::sync::atomic::AtomicU32::new(0))
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if count < 15 {
                return None;
            }
        }
        self.compile_fast_eager(vm, thread, class, method).await
    }

    /// Synchronously compiles `method` via the flat-heap fast JIT compiler with bytecode inlining
    /// of eligible hot callees (used by `CallIc`, `-Xbatch`, and hot/loop triggers).
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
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
        let heap = crate::fast_jit::flat_heap_abi(
            inliner
                .vm
                .garbage_collector()
                .arena()
                .is_always_contiguous(),
        );
        // Detach this mutator thread's GC safepoint state while Cranelift compiles bytecode into
        // native code so concurrent GC handshakes never spin-wait on JIT compilation. Compilation
        // only reads immutable class/method metadata and never accesses GC heap objects.
        let compile = || {
            stacker::maybe_grow(512 * 1024, 2 * 1024 * 1024, || {
                self.fast_compiler.compile_with_inliner(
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

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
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
        if let Some(entry) = self.fast_cache.get(&key) {
            return entry.clone();
        }
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        if is_stack_sensitive_method(class, method)
            || !ristretto_jit::fast::FastCompiler::can_compile(&class_file, method.definition())
        {
            #[cfg(feature = "execution-profile")]
            self.execution_recorder.rejected(class, method);
            self.fast_cache.insert(key, None);
            return None;
        }
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
        });
        let inliner = preload_inline_provider(vm, thread, &root_owner, method).await;
        let class_ptr = Arc::as_ptr(&root_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let compile_started = ristretto_types::metrics::monotonic_now();
        #[cfg(feature = "execution-profile")]
        self.execution_recorder.starting(class, method);
        #[cfg(feature = "execution-profile")]
        let started = std::time::Instant::now();
        let compiled = match self.compile_fast_detached(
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
                self.metrics
                    .record_compile(elapsed_ns, method.code().len() as u64, true);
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
                log_fast_jit_outcome(class, method, None);
                Some(Arc::new(function))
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
                None
            }
        };
        // Publish under the same lock as invalidation. Concurrent compilations of the
        // same method must share one cached function so every active IC remains reachable.
        let _publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation {
            return None;
        }
        self.fast_cache.entry(key).or_insert(compiled).clone()
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn log_fast_jit_outcome(class: &Class, method: &Method, error: Option<&dyn std::fmt::Display>) {
    let trace = std::env::var_os("RISTRETTO_FAST_JIT_TRACE").is_some();
    match error {
        None => {
            if trace {
                #[expect(clippy::print_stderr, reason = "opt-in diagnostic trace")]
                {
                    eprintln!(
                        "[fast-jit OK] {}.{}{}",
                        class.name(),
                        method.name(),
                        method.descriptor()
                    );
                }
            }
            info!(
                "fast-JIT compiled {}.{}{}",
                class.name(),
                method.name(),
                method.descriptor()
            );
        }
        Some(error) => {
            if trace {
                #[expect(clippy::print_stderr, reason = "opt-in diagnostic trace")]
                {
                    eprintln!(
                        "[fast-jit ERR] {}.{}{}: {error}",
                        class.name(),
                        method.name(),
                        method.descriptor()
                    );
                }
            }
            debug!(
                "fast-JIT skipped {}.{}{}: {error}",
                class.name(),
                method.name(),
                method.descriptor()
            );
        }
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn is_jdk_class_name(name: &str) -> bool {
    name.starts_with("java/")
        || name.starts_with("javax/")
        || name.starts_with("jdk/")
        || name.starts_with("sun/")
        || name.starts_with("com/sun/")
        || name.starts_with("org/w3c/")
        || name.starts_with("org/xml/")
        || name.starts_with("org/ietf/")
        || name.starts_with("org/jcp/")
}

/// Returns `true` if `method` is a thread entrypoint, JDK daemon loop, or blocking wait/park
/// wrapper that must remain on the async interpreter so Tokio task cancellation (`VM::drop`,
/// `Shutdown.halt0`, and runtime teardown) is never blocked inside synchronous `block_in_place`
/// calls holding a strong `Arc<VM>`.
#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn is_daemon_blocking_method(class: &Class, method: &Method) -> bool {
    let cname = class.name();
    let mname = method.name();
    (cname == "java/lang/ref/Reference"
        && matches!(
            mname,
            "processPendingReferences" | "waitForReferenceProcessing" | "tryHandlePending"
        ))
        || cname.starts_with("java/lang/ref/Reference$")
        || cname == "java/lang/ref/Finalizer"
        || cname.starts_with("java/lang/ref/Finalizer$")
        || cname == "java/lang/ref/ReferenceQueue"
        || cname.starts_with("java/lang/ref/ReferenceQueue$")
        || cname == "java/lang/ref/NativeReferenceQueue"
        || cname.starts_with("java/lang/ref/NativeReferenceQueue$")
        || cname.starts_with("jdk/internal/ref/CleanerImpl")
        || (cname == "java/lang/Object" && matches!(mname, "wait" | "wait0"))
        || (cname == "java/lang/Thread" && matches!(mname, "run" | "sleep" | "join"))
        || (cname == "java/util/concurrent/locks/LockSupport"
            && matches!(mname, "park" | "parkNanos" | "parkUntil"))
        || (cname == "java/util/concurrent/ForkJoinWorkerThread" && mname == "run")
        || (cname == "java/util/concurrent/ThreadPoolExecutor" && mname == "runWorker")
        || (cname == "java/util/TimerThread" && matches!(mname, "run" | "mainLoop"))
}

/// Returns `true` if `method` is `@CallerSensitive` or part of stack-walking / reflection /
/// `AccessController` machinery whose frames must remain visible on `Thread`'s Java call stack
/// (so it must execute via normal VM dispatch rather than direct fast-JIT calls or inlining).
#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
pub(crate) fn is_stack_sensitive_method(class: &Class, method: &Method) -> bool {
    let cname = class.name();
    if cname.starts_with("jdk/internal/reflect/")
        || cname.starts_with("sun/reflect/")
        || cname == "java/security/AccessController"
        || cname == "java/lang/SecurityManager"
        || cname.starts_with("java/lang/StackWalker")
        || cname.starts_with("java/lang/StackStreamFactory")
        || cname.starts_with("jdk/internal/vm/Continuation")
        || cname.starts_with("java/lang/VirtualThread")
        || cname.starts_with("java/lang/ScopedValue")
        || cname.starts_with("jdk/internal/misc/CarrierThread")
        || cname.starts_with("java/util/concurrent/ForkJoinPool")
        || cname.starts_with("java/util/concurrent/ForkJoinWorkerThread")
        || (cname == "java/lang/Thread" && method.name() == "runWith")
    {
        return true;
    }
    let class_file = method
        .class_file()
        .cloned()
        .unwrap_or_else(|| class.current_class_file());
    let cp = &class_file.constant_pool;
    for attr in &method.definition().attributes {
        let (ristretto_classfile::attributes::Attribute::RuntimeVisibleAnnotations {
            annotations,
            ..
        }
        | ristretto_classfile::attributes::Attribute::RuntimeInvisibleAnnotations {
            annotations,
            ..
        }) = attr
        else {
            continue;
        };
        for ann in annotations {
            if let Ok(ann_type) = cp.try_get_utf8(ann.type_index)
                && (ann_type == "Ljdk/internal/reflect/CallerSensitive;"
                    || ann_type == "Lsun/reflect/CallerSensitive;")
            {
                return true;
            }
        }
    }
    false
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
struct VmInlineProvider<'a> {
    vm: &'a VM,
    allow_inlining: bool,
    /// Pointer to the root `CompiledClassOwner` when compiling `<clinit>`, allowing the class
    /// initializer to fold writes to its own `static final` primitive fields while `BeingInitialized`.
    root_is_clinit_ptr: Option<usize>,
    by_ptr: ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn can_redefine_classes(vm: &VM) -> bool {
    vm.is_debug_active()
        || ristretto_types::InstrumentationManager::for_vm(vm).is_ok_and(|manager| {
            manager.agents().iter().any(|agent| {
                let caps = agent.capabilities();
                caps.can_redefine_classes || caps.can_retransform_classes
            })
        })
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn register_inline_owner(
    owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    let ptr = Arc::as_ptr(owner) as usize;
    by_ptr.insert(ptr, owner.clone());
    by_name
        .entry(owner.class.name().to_owned())
        .or_insert_with(|| owner.clone());
    let mut current = owner.class.parent().ok().flatten();
    while let Some(cur) = current {
        if by_name.contains_key(cur.name()) {
            break;
        }
        let cur_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class_file: cur.current_class_file(),
            class: cur.clone(),
        });
        let cur_ptr = Arc::as_ptr(&cur_owner) as usize;
        by_name.insert(cur.name().to_owned(), cur_owner.clone());
        by_ptr.insert(cur_ptr, cur_owner);
        current = cur.parent().ok().flatten();
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn same_class_loader(a: &Class, b: &Class) -> bool {
    match (a.class_loader(), b.class_loader()) {
        (Ok(None), Ok(None)) => true,
        (Ok(Some(la)), Ok(Some(lb))) => Arc::ptr_eq(&la, &lb),
        _ => false,
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn register_inline_class(
    class: &Arc<Class>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    if by_name.contains_key(class.name()) {
        return;
    }
    let owner = Arc::new(crate::fast_jit::CompiledClassOwner {
        class_file: class.current_class_file(),
        class: class.clone(),
    });
    register_inline_owner(&owner, by_ptr, by_name);
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
#[expect(
    clippy::too_many_lines,
    reason = "inline provider preloads bounded bytecode call graphs with security and loader guards"
)]
async fn preload_inline_provider<'a>(
    vm: &'a VM,
    thread: &Thread,
    root_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    root_method: &Arc<Method>,
) -> VmInlineProvider<'a> {
    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    register_inline_owner(root_owner, &mut by_ptr, &mut by_name);

    // Avoid triggering extra class loads when compiling JDK library methods, when a
    // SecurityManager is active, or when the owning class was defined by a custom Java
    // ClassLoader (speculative compile-time loading runs before the callee frame is pushed and
    // would observe the caller's AccessControlContext or premature loadClass side effects).
    let allow_speculative_preload = !is_jdk_class_name(root_owner.class.name())
        && thread.active_security_manager().await.is_none()
        && root_owner
            .class
            .class_loader()
            .ok()
            .flatten()
            .is_some_and(|loader| loader.loader_type().is_some());
    if allow_speculative_preload {
        let mut visited_methods = ahash::AHashSet::default();
        visited_methods.insert(cache_key(root_method));
        let mut worklist = vec![(root_owner.clone(), root_method.clone(), 0usize)];

        while let Some((cur_owner, cur_method, depth)) = worklist.pop() {
            if depth > 2 {
                continue;
            }
            let Some(instructions) = cur_method.definition().attributes.iter().find_map(|attr| {
                if let ristretto_classfile::attributes::Attribute::Code { code, .. } = attr {
                    Some(code)
                } else {
                    None
                }
            }) else {
                continue;
            };
            let cp = &cur_owner.class_file.constant_pool;
            for ins in instructions {
                let (class_index, method_nat) = match ins {
                    ristretto_classfile::attributes::Instruction::Invokestatic(i)
                    | ristretto_classfile::attributes::Instruction::Invokespecial(i)
                    | ristretto_classfile::attributes::Instruction::Invokevirtual(i) => {
                        if let Some(ristretto_classfile::Constant::MethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index))
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Getfield(i)
                    | ristretto_classfile::attributes::Instruction::Putfield(i)
                    | ristretto_classfile::attributes::Instruction::Getstatic(i)
                    | ristretto_classfile::attributes::Instruction::Putstatic(i) => {
                        if let Some(ristretto_classfile::Constant::FieldRef {
                            class_index, ..
                        }) = cp.get(*i)
                        {
                            (*class_index, None)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::New(i) => (*i, None),
                    _ => continue,
                };
                let Ok(target_class_name) = cp.try_get_class(class_index) else {
                    continue;
                };
                let target_str = target_class_name.to_str_lossy();
                if target_str.starts_with('[') || is_jdk_class_name(&target_str) {
                    continue;
                }
                let target_class = if let Some(existing) = by_name.get(target_str.as_ref()) {
                    existing.class.clone()
                } else if let Ok(loaded) = thread
                    .load_referenced_class(&cur_owner.class, target_class_name)
                    .await
                    && same_class_loader(&root_owner.class, &loaded)
                {
                    register_inline_class(&loaded, &mut by_ptr, &mut by_name);
                    loaded
                } else {
                    continue;
                };
                if depth < 2
                    && let Some(name_and_type_index) = method_nat
                    && let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(name_and_type_index)
                    && let (Ok(mname), Ok(mdesc)) =
                        (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
                    && let Ok(resolved) =
                        target_class.resolve_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                    && same_class_loader(&root_owner.class, &resolved.declaring_class)
                    && visited_methods.insert(cache_key(&resolved.method))
                {
                    register_inline_class(&resolved.declaring_class, &mut by_ptr, &mut by_name);
                    if let Some(decl_owner) = by_name.get(resolved.declaring_class.name()).cloned()
                    {
                        worklist.push((decl_owner, resolved.method, depth + 1));
                    }
                }
            }
        }
    }

    VmInlineProvider {
        vm,
        allow_inlining: !can_redefine_classes(vm),
        root_is_clinit_ptr: (root_method.name() == "<clinit>")
            .then_some(Arc::as_ptr(root_owner) as usize),
        by_ptr,
        by_name,
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
fn class_package(class: &Class) -> &str {
    let name = class.name();
    match name.rfind('/') {
        Some(idx) => name.get(..idx).unwrap_or(""),
        None => "",
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
impl ristretto_jit::fast::InlineProvider for VmInlineProvider<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "JVMS method resolution, access validation, and dispatch gating kept inline together"
    )]
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
        f: &mut ristretto_jit::fast::InlineCalleeCallback<'_>,
    ) -> bool {
        if !self.allow_inlining || invoke_kind == ristretto_jit::fast::FAST_INVOKE_INTERFACE {
            return false;
        }
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return false;
        };
        let caller_class = &caller_owner.class;
        let cp = &caller_owner.class_file.constant_pool;
        let Some(ristretto_classfile::Constant::MethodRef {
            class_index,
            name_and_type_index,
        }) = cp.get(cp_index)
        else {
            return false;
        };
        let Ok(target_class_name) = cp.try_get_class(*class_index) else {
            return false;
        };
        let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(*name_and_type_index) else {
            return false;
        };
        let (Ok(method_name), Ok(descriptor)) =
            (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
        else {
            return false;
        };
        let target_name_str = target_class_name.to_str_lossy();
        let Some(referenced_owner) = self.by_name.get(target_name_str.as_ref()) else {
            return false;
        };
        let referenced_class = &referenced_owner.class;
        if referenced_class.is_interface()
            || referenced_class.is_array()
            || !same_class_loader(caller_class, referenced_class)
        {
            return false;
        }
        let same_package = class_package(caller_class) == class_package(referenced_class);
        if !referenced_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC)
            && !same_package
        {
            return false;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = referenced_class.module_name().ok().flatten();
        if caller_mod.is_some() && target_mod.is_some() && caller_mod != target_mod {
            return false;
        }

        let method_name_str = method_name.to_str_lossy();
        let descriptor_str = descriptor.to_str_lossy();
        let Ok(resolved) = referenced_class.resolve_method(&method_name_str, &descriptor_str)
        else {
            return false;
        };

        let target = match invoke_kind {
            ristretto_jit::fast::FAST_INVOKE_STATIC => {
                if !resolved.method.is_static() {
                    return false;
                }
                if !Arc::ptr_eq(&resolved.declaring_class, caller_class)
                    && !matches!(resolved.declaring_class.is_initialized(), Ok(true))
                {
                    return false;
                }
                resolved
            }
            ristretto_jit::fast::FAST_INVOKE_SPECIAL => {
                if resolved.method.is_static() {
                    return false;
                }
                let Ok(selected) = referenced_class.select_special_method(caller_class, &resolved)
                else {
                    return false;
                };
                selected
            }
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL => {
                if resolved.method.is_static() {
                    return false;
                }
                let class_is_final = referenced_class
                    .class_file()
                    .access_flags
                    .contains(ristretto_classfile::ClassAccessFlags::FINAL);
                let method_is_final = resolved
                    .method
                    .access_flags()
                    .contains(ristretto_classfile::MethodAccessFlags::FINAL);
                if !(class_is_final || method_is_final || resolved.method.is_private()) {
                    return false;
                }
                resolved
            }
            _ => return false,
        };

        let declaring = &target.declaring_class;
        if !same_class_loader(caller_class, declaring) {
            return false;
        }
        let method = &target.method;
        if method.is_native()
            || method.is_abstract()
            || (!declaring.is_verified() && Thread::should_verify_class(self.vm, declaring))
            || is_stack_sensitive_method(declaring, method)
            || is_daemon_blocking_method(declaring, method)
            || method
                .access_flags()
                .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
            || method.code().iter().any(|ins| {
                matches!(
                    ins,
                    ristretto_classfile::attributes::Instruction::Monitorenter
                        | ristretto_classfile::attributes::Instruction::Monitorexit
                )
            })
        {
            return false;
        }
        let decl_same_pkg = class_package(caller_class) == class_package(declaring);
        let accessible = if method.is_private() {
            Arc::ptr_eq(caller_class, declaring)
        } else if method.is_public() {
            true
        } else {
            decl_same_pkg
        };
        if !accessible {
            return false;
        }
        if self
            .vm
            .method_registry()
            .method(declaring.name(), method.name(), method.descriptor())
            .is_some()
        {
            return false;
        }

        let Some(declaring_owner) = self.by_name.get(declaring.name()) else {
            return false;
        };
        let declaring_ptr = Arc::as_ptr(declaring_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let owner: Option<Arc<dyn std::any::Any + Send + Sync>> =
            Some(Arc::new((declaring_owner.clone(), method.clone())));
        f(
            &declaring_owner.class_file,
            method.definition(),
            declaring_ptr,
            method_ptr,
            owner,
        );
        true
    }

    fn is_object_init_noop(&self, caller_class_ptr: usize) -> bool {
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return false;
        };
        let caller_class = &caller_owner.class;
        if !caller_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::FINAL)
        {
            return false;
        }
        caller_class
            .resolve_method("finalize", "()V")
            .is_ok_and(|resolved| resolved.declaring_class.name() == "java/lang/Object")
    }

    fn resolve_instance_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ristretto_jit::fast::ResolvedInstanceField> {
        let (declaring_class, field) = self.resolve_accessible_field(caller_class_ptr, cp_index)?;
        let flags = field.access_flags();
        if flags.contains(ristretto_classfile::FieldAccessFlags::STATIC) {
            return None;
        }
        let layout = declaring_class.instance_layout().ok()?;
        let slot = declaring_class.field_storage_slot(&field).ok()?;
        let (byte_offset, _) = declaring_class.field_byte_offset(slot).ok()?;
        if layout.referent_byte_offset == Some(byte_offset) {
            return None;
        }
        let in_arena = declaring_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::FINAL)
            && (layout.instance_size as usize) <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE;
        let declaring_ptr = self.owner_ptr_for_class(caller_class_ptr, &declaring_class);
        Some(ristretto_jit::fast::ResolvedInstanceField {
            byte_offset,
            is_volatile: flags.contains(ristretto_classfile::FieldAccessFlags::VOLATILE),
            is_final: flags.contains(ristretto_classfile::FieldAccessFlags::FINAL),
            in_arena,
            declaring_class_ptr: declaring_ptr,
            owner: Some(declaring_class),
        })
    }

    fn resolve_static_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ristretto_jit::fast::ResolvedStaticField> {
        let (declaring_class, field) = self.resolve_accessible_field(caller_class_ptr, cp_index)?;
        let flags = field.access_flags();
        if !flags.contains(ristretto_classfile::FieldAccessFlags::STATIC) {
            return None;
        }
        let compiling_own_clinit = self.root_is_clinit_ptr == Some(caller_class_ptr)
            && self
                .by_ptr
                .get(&caller_class_ptr)
                .is_some_and(|caller_owner| Arc::ptr_eq(&caller_owner.class, &declaring_class));
        let init_ok = matches!(declaring_class.is_initialized(), Ok(true))
            || (compiling_own_clinit
                && !matches!(
                    declaring_class.initialization_state(),
                    Ok(ristretto_classloader::InitializationState::Failed { .. })
                ));
        if !init_ok {
            return None;
        }
        let slot = declaring_class.field_storage_slot(&field).ok()?;
        let storage = declaring_class.static_storage(slot).ok()?;
        let cell_ptr = storage.raw_cell_ptr() as usize;
        let declaring_ptr = self.owner_ptr_for_class(caller_class_ptr, &declaring_class);
        let owner: Arc<dyn std::any::Any + Send + Sync> = Arc::new((storage, declaring_class));
        Some(ristretto_jit::fast::ResolvedStaticField {
            cell_ptr,
            is_volatile: flags.contains(ristretto_classfile::FieldAccessFlags::VOLATILE),
            is_final: flags.contains(ristretto_classfile::FieldAccessFlags::FINAL),
            declaring_class_ptr: declaring_ptr,
            owner: Some(owner),
        })
    }

    fn resolve_alloc_size(&self, caller_class_ptr: usize, cp_index: u16) -> Option<u32> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let target_class_name = caller_owner
            .class_file
            .constant_pool
            .try_get_class(cp_index)
            .ok()?;
        let target = &self
            .by_name
            .get(target_class_name.to_str_lossy().as_ref())?
            .class;
        if !target.is_linked()
            || target.is_interface()
            || target.is_array()
            || target
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::ABSTRACT)
        {
            return None;
        }
        let layout = target.instance_layout().ok()?;
        if layout.reference_kind.is_some()
            || (layout.instance_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
        {
            return None;
        }
        Some(layout.instance_size)
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
impl VmInlineProvider<'_> {
    /// Returns the `*const CompiledClassOwner` pointer identity corresponding to `declaring_class`
    /// so `FastCompiler`'s `emit.declaring_class_ptr == resolved.declaring_class_ptr` check
    /// compares matching pointer domains (`*const CompiledClassOwner` vs `*const CompiledClassOwner`).
    fn owner_ptr_for_class(&self, caller_class_ptr: usize, declaring_class: &Arc<Class>) -> usize {
        if let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr)
            && Arc::ptr_eq(&caller_owner.class, declaring_class)
        {
            return caller_class_ptr;
        }
        self.by_name
            .get(declaring_class.name())
            .filter(|owner| Arc::ptr_eq(&owner.class, declaring_class))
            .map_or(0, |owner| Arc::as_ptr(owner) as usize)
    }

    fn resolve_accessible_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<(Arc<Class>, Arc<ristretto_classloader::Field>)> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let caller_class = &caller_owner.class;
        let cp = &caller_owner.class_file.constant_pool;
        let (class_index, nat_index) = cp.try_get_field_ref(cp_index).ok()?;
        let target_class_name = cp.try_get_class(*class_index).ok()?;
        let (name_idx, desc_idx) = cp.try_get_name_and_type(*nat_index).ok()?;
        let name = cp.try_get_utf8(*name_idx).ok()?.to_str_lossy();
        let descriptor = cp.try_get_utf8(*desc_idx).ok()?.to_str_lossy();
        let field_type = ristretto_classfile::FieldType::parse(&descriptor).ok()?;
        let referenced_class = &self
            .by_name
            .get(target_class_name.to_str_lossy().as_ref())?
            .class;
        if referenced_class.is_array() {
            return None;
        }
        let same_pkg = caller_class.same_runtime_package(referenced_class).ok()?;
        if !referenced_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC)
            && !same_pkg
        {
            return None;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = referenced_class.module_name().ok().flatten();
        if caller_mod.is_some() && target_mod.is_some() && caller_mod != target_mod {
            return None;
        }
        let (declaring_class, field) = referenced_class
            .resolve_field(&name, Some(&field_type))
            .ok()??;
        if !declaring_class.is_linked() {
            return None;
        }
        let flags = field.access_flags();
        let accessible = Arc::ptr_eq(caller_class, &declaring_class)
            || flags.contains(ristretto_classfile::FieldAccessFlags::PUBLIC)
            || (!flags.contains(ristretto_classfile::FieldAccessFlags::PRIVATE)
                && caller_class
                    .same_runtime_package(&declaring_class)
                    .unwrap_or(false));
        if !accessible {
            return None;
        }
        Some((declaring_class, field))
    }
}

#[cfg(all(
    test,
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mixed_width_duplication_executes_through_fast_jit() -> crate::Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{ClassFile, ConstantPool, MethodAccessFlags};
        use ristretto_classloader::Value;

        let (vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("MixedWidthDuplication")?;
        let name_index = pool.add_utf8("run")?;
        let descriptor_index = pool.add_utf8("()I")?;
        let code_name = pool.add_utf8("Code")?;
        let class = Class::from(
            None,
            ClassFile {
                constant_pool: pool,
                this_class,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index,
                    descriptor_index,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 6,
                        max_locals: 0,
                        code: vec![
                            Instruction::Lconst_1,
                            Instruction::Iconst_2,
                            Instruction::Iconst_3,
                            Instruction::Dup2_x2,
                            Instruction::Isub,
                            Instruction::I2l,
                            Instruction::Lsub,
                            Instruction::L2i,
                            Instruction::Isub,
                            Instruction::Isub,
                            Instruction::Ireturn,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                }],
                ..Default::default()
            },
        )?;
        let method = class.try_get_method("run", "()I")?;
        assert!(ristretto_jit::fast::FastCompiler::can_compile(
            class.class_file(),
            method.definition()
        ));
        assert_eq!(
            thread.execute(&class, &method, &[] as &[Value]).await?,
            Some(Value::Int(1))
        );
        #[cfg(feature = "execution-profile")]
        {
            let profile = vm.execution_profile();
            let method = profile
                .methods
                .iter()
                .find(|m| m.class == "MixedWidthDuplication")
                .expect("method record");
            assert_eq!(method.compiled_entries, 1);
            assert_eq!(method.interpreter_entries, 0);
        }
        let _ = vm;
        Ok(())
    }

    fn build_final_instance_folding_class() -> crate::Result<Arc<Class>> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{
            BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags,
            FieldType, MethodAccessFlags,
        };

        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("FinalInstanceFolding")?;
        let object_class = pool.add_class("java/lang/Object")?;
        let object_init_ref = pool.add_method_ref(object_class, "<init>", "()V")?;
        let field_name = pool.add_utf8("value")?;
        let field_desc = pool.add_utf8("I")?;
        let field_ref = pool.add_field_ref(this_class, "value", "I")?;
        let code_name = pool.add_utf8("Code")?;
        let init_name = pool.add_utf8("<init>")?;
        let init_desc = pool.add_utf8("(I)V")?;
        let read_name = pool.add_utf8("read")?;
        let read_desc = pool.add_utf8("()I")?;
        let bad_name = pool.add_utf8("illegalWrite")?;
        let bad_desc = pool.add_utf8("(I)V")?;

        Ok(Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_25,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
                constant_pool: pool,
                this_class,
                super_class: object_class,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::FINAL,
                    name_index: field_name,
                    descriptor_index: field_desc,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: vec![],
                }],
                methods: vec![
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: init_name,
                        descriptor_index: init_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 2,
                            max_locals: 2,
                            code: vec![
                                Instruction::Aload_0,
                                Instruction::Invokespecial(object_init_ref),
                                Instruction::Aload_0,
                                Instruction::Iload_1,
                                Instruction::Putfield(field_ref),
                                Instruction::Return,
                            ],
                            exception_table: vec![],
                            attributes: vec![],
                        }],
                    },
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: read_name,
                        descriptor_index: read_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 1,
                            max_locals: 1,
                            code: vec![
                                Instruction::Aload_0,
                                Instruction::Getfield(field_ref),
                                Instruction::Ireturn,
                            ],
                            exception_table: vec![],
                            attributes: vec![],
                        }],
                    },
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: bad_name,
                        descriptor_index: bad_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 2,
                            max_locals: 2,
                            code: vec![
                                Instruction::Aload_0,
                                Instruction::Iload_1,
                                Instruction::Putfield(field_ref),
                                Instruction::Return,
                            ],
                            exception_table: vec![],
                            attributes: vec![],
                        }],
                    },
                ],
                ..Default::default()
            },
        )?)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn final_instance_field_folds_in_init_and_rejects_outside_init() -> crate::Result<()> {
        use ristretto_classloader::{GcObject, Value};
        use ristretto_jit::fast::FieldIc;
        use std::sync::atomic::Ordering;

        let (vm, thread) = crate::test::thread().await?;
        let class = build_final_instance_folding_class()?;
        thread.register_class(class.clone()).await?;
        let class = thread
            .load_referenced_class(&class, class.java_name())
            .await?;

        let init_method = class.try_get_method("<init>", "(I)V")?;
        let read_method = class.try_get_method("read", "()I")?;
        let bad_method = class.try_get_method("illegalWrite", "(I)V")?;

        let compiler = vm.compiler().expect("JIT compiler enabled");
        let init_fn = compiler
            .compile_fast_eager(&vm, &thread, &class, &init_method)
            .await
            .expect("<init> must compile with fast JIT");

        let instance = Value::Object(Some(GcObject::try_new_instance(
            vm.garbage_collector(),
            &class,
        )?));
        thread
            .execute(&class, &init_method, &[instance.clone(), Value::Int(42)])
            .await?;

        // Compile-time folding skips `FieldIc` lookup / `putfield_slow`, so all precounted
        // field IC slots remain `UNRESOLVED` after `<init>` executes.
        assert_eq!(init_fn.ic_table().fields.len(), 1);
        assert_eq!(
            init_fn
                .ic_table()
                .fields
                .first()
                .map(|ic| ic.state.load(Ordering::Acquire)),
            Some(FieldIc::UNRESOLVED)
        );

        assert_eq!(
            thread
                .execute(&class, &read_method, std::slice::from_ref(&instance))
                .await?,
            Some(Value::Int(42))
        );

        // Non-`<init>` writes to a `final` field must NOT fold and must throw `IllegalAccessError`.
        let err = thread
            .execute(&class, &bad_method, &[instance, Value::Int(99)])
            .await
            .expect_err("non-<init> putfield on final field must throw IllegalAccessError");
        assert!(
            err.to_string().contains("IllegalAccessError"),
            "expected IllegalAccessError, got: {err:?}"
        );
        Ok(())
    }

    fn build_final_static_folding_class() -> crate::Result<Arc<Class>> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{
            BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags,
            FieldType, MethodAccessFlags,
        };

        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("FinalStaticFolding")?;
        let object_class = pool.add_class("java/lang/Object")?;
        let field_name = pool.add_utf8("ANSWER")?;
        let field_desc = pool.add_utf8("I")?;
        let field_ref = pool.add_field_ref(this_class, "ANSWER", "I")?;
        let code_name = pool.add_utf8("Code")?;
        let clinit_name = pool.add_utf8("<clinit>")?;
        let clinit_desc = pool.add_utf8("()V")?;
        let read_name = pool.add_utf8("read")?;
        let read_desc = pool.add_utf8("()I")?;
        let bad_name = pool.add_utf8("illegalWrite")?;
        let bad_desc = pool.add_utf8("(I)V")?;

        Ok(Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_25,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
                constant_pool: pool,
                this_class,
                super_class: object_class,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PUBLIC
                        | FieldAccessFlags::STATIC
                        | FieldAccessFlags::FINAL,
                    name_index: field_name,
                    descriptor_index: field_desc,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: vec![],
                }],
                methods: vec![
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::STATIC,
                        name_index: clinit_name,
                        descriptor_index: clinit_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 1,
                            max_locals: 0,
                            code: vec![
                                Instruction::Bipush(77),
                                Instruction::Putstatic(field_ref),
                                Instruction::Return,
                            ],
                            exception_table: vec![],
                            attributes: vec![],
                        }],
                    },
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                        name_index: read_name,
                        descriptor_index: read_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 1,
                            max_locals: 0,
                            code: vec![Instruction::Getstatic(field_ref), Instruction::Ireturn],
                            exception_table: vec![],
                            attributes: vec![],
                        }],
                    },
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                        name_index: bad_name,
                        descriptor_index: bad_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 1,
                            max_locals: 1,
                            code: vec![
                                Instruction::Iload_0,
                                Instruction::Putstatic(field_ref),
                                Instruction::Return,
                            ],
                            exception_table: vec![],
                            attributes: vec![],
                        }],
                    },
                ],
                ..Default::default()
            },
        )?)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn static_final_field_folds_in_clinit_and_rejects_outside_clinit() -> crate::Result<()> {
        use ristretto_classloader::Value;
        use ristretto_jit::fast::StaticIc;
        use std::sync::atomic::Ordering;

        let (vm, thread) = crate::test::thread().await?;
        let class = build_final_static_folding_class()?;
        thread.register_class(class.clone()).await?;
        let class = thread
            .load_referenced_class(&class, class.java_name())
            .await?;

        let clinit_method = class.try_get_method("<clinit>", "()V")?;
        let read_method = class.try_get_method("read", "()I")?;
        let bad_method = class.try_get_method("illegalWrite", "(I)V")?;

        thread.initialize_class(&class).await?;

        let compiler = vm.compiler().expect("JIT compiler enabled");
        let clinit_fn = compiler
            .compile_fast_eager(&vm, &thread, &class, &clinit_method)
            .await
            .expect("<clinit> must compile with fast JIT");

        // `<clinit>` folded its own `static final` primitive `putstatic` at compile time, so the
        // precounted `StaticIc` slot was never populated via `putstatic_slow`.
        assert_eq!(clinit_fn.ic_table().statics.len(), 1);
        assert_eq!(
            clinit_fn
                .ic_table()
                .statics
                .first()
                .map(|ic| ic.state.load(Ordering::Acquire)),
            Some(StaticIc::UNRESOLVED)
        );

        assert_eq!(
            thread
                .execute(&class, &read_method, &[] as &[Value])
                .await?,
            Some(Value::Int(77))
        );

        // Non-`<clinit>` writes to a `static final` field must NOT fold and must throw `IllegalAccessError`.
        let err = thread
            .execute(&class, &bad_method, &[Value::Int(88)])
            .await
            .expect_err(
                "non-<clinit> putstatic on static final field must throw IllegalAccessError",
            );
        assert!(
            err.to_string().contains("IllegalAccessError"),
            "expected IllegalAccessError, got: {err:?}"
        );
        Ok(())
    }

    fn build_gc_detach_compile_class() -> crate::Result<Arc<Class>> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};

        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("GcDetachCompileTarget")?;
        let object_class = pool.add_class("java/lang/Object")?;
        let code_name = pool.add_utf8("Code")?;
        let desc_index = pool.add_utf8("(I)I")?;

        let mut methods = Vec::with_capacity(32);
        for idx in 0..32i16 {
            let name_index = pool.add_utf8(format!("compute_{idx}"))?;
            let mut code = vec![
                Instruction::Iconst_0,
                Instruction::Istore_1,
                Instruction::Iload_0,
            ];
            for step in 0..40i16 {
                code.push(Instruction::Sipush(idx + step));
                code.push(Instruction::Ixor);
                code.push(Instruction::Iconst_1);
                code.push(Instruction::Iadd);
            }
            code.push(Instruction::Istore_1);
            code.push(Instruction::Iload_1);
            code.push(Instruction::Ireturn);

            methods.push(ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index,
                descriptor_index: desc_index,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 4,
                    max_locals: 2,
                    code,
                    exception_table: vec![],
                    attributes: vec![],
                }],
            });
        }

        Ok(Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                super_class: object_class,
                methods,
                ..Default::default()
            },
        )?)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gc_handshake_completes_while_attached_thread_compiles_methods() -> crate::Result<()> {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        let (vm, thread) = crate::test::thread().await?;
        let class = build_gc_detach_compile_class()?;
        thread.register_class(class.clone()).await?;
        let class = thread
            .load_referenced_class(&class, class.java_name())
            .await?;

        let gc = vm.garbage_collector().clone();
        let gc_ctx = thread.gc_context().expect("thread has GC context");
        let compiler = vm.compiler().expect("JIT compiler enabled");

        let started = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let collections_during_compile = Arc::new(AtomicUsize::new(0));
        let max_collect_ms = Arc::new(AtomicUsize::new(0));

        let gc_thread = {
            let started = Arc::clone(&started);
            let finished = Arc::clone(&finished);
            let collections_during_compile = Arc::clone(&collections_during_compile);
            let max_collect_ms = Arc::clone(&max_collect_ms);
            std::thread::spawn(move || {
                while !started.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                while !finished.load(Ordering::Acquire) {
                    let t0 = Instant::now();
                    gc.collect();
                    let elapsed_ms =
                        usize::try_from(t0.elapsed().as_millis()).unwrap_or(usize::MAX);
                    max_collect_ms.fetch_max(elapsed_ms, Ordering::Relaxed);
                    collections_during_compile.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };

        // Run compilation while this thread is attached (`gc_ctx.scope`), with zero manual
        // safepoint polls between compilations. `compile_fast_eager` detaches around Cranelift
        // so concurrent GC handshakes complete promptly without stalling.
        gc_ctx
            .scope(async {
                started.store(true, Ordering::Release);
                for idx in 0..32 {
                    let method = class.try_get_method(format!("compute_{idx}"), "(I)I")?;
                    let function = compiler
                        .compile_fast_eager(&vm, &thread, &class, &method)
                        .await;
                    assert!(function.is_some(), "compute_{idx} must compile");
                }
                finished.store(true, Ordering::Release);
                Ok::<(), crate::Error>(())
            })
            .await?;

        gc_thread.join().expect("GC thread panicked");
        assert!(
            collections_during_compile.load(Ordering::Relaxed) >= 1,
            "at least one GC collection should complete during compilation"
        );
        assert!(
            max_collect_ms.load(Ordering::Relaxed) < 2000,
            "GC handshake stalled during JIT compilation (max={}ms)",
            max_collect_ms.load(Ordering::Relaxed)
        );
        Ok(())
    }

    #[test]
    fn test_compiler_new() {
        let compiler = Compiler::new(false, false);
        assert!(compiler.is_some());
        let compiler = compiler.unwrap();
        assert!(!compiler.is_interpreted());
        assert!(!compiler.is_batch_compilation_enabled());
    }

    #[test]
    fn test_compiler_interpreted_mode() {
        let compiler = Compiler::new(false, true).unwrap();
        assert!(compiler.is_interpreted());
        assert!(!compiler.is_batch_compilation_enabled());
    }

    #[test]
    fn test_compiler_batch_compilation_mode() {
        let compiler = Compiler::new(true, false).unwrap();
        assert!(!compiler.is_interpreted());
        assert!(compiler.is_batch_compilation_enabled());
    }

    #[test]
    fn test_compiler_debug() {
        let compiler = Compiler::new(true, false).unwrap();
        let debug_str = format!("{compiler:?}");
        assert!(debug_str.contains("Compiler"));
        assert!(debug_str.contains("batch_compilation_enabled"));
    }

    #[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
    #[expect(
        clippy::too_many_lines,
        reason = "white-box test builds class hierarchy and inspects CallIc transitions across 2/4/5 types and invalidation"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pic_states_and_invalidation_under_live_vm() -> crate::Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
        use ristretto_classloader::{Object, Value};
        use ristretto_jit::fast::CallIc;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // Base class with non-final virtual method `val()I`.
        let make_class = |name: &str, super_name: &str, ret_val: i8| -> crate::Result<Arc<Class>> {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class(name)?;
            let super_class = pool.add_class(super_name)?;
            let code_name = pool.add_utf8("Code")?;
            let val_name = pool.add_utf8("val")?;
            let val_desc = pool.add_utf8("()I")?;
            let method = ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: val_name,
                descriptor_index: val_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![Instruction::Bipush(ret_val), Instruction::Ireturn],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            };
            let class = Class::from(
                None,
                ClassFile {
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    constant_pool: pool,
                    this_class,
                    super_class,
                    methods: vec![method],
                    ..Default::default()
                },
            )?;
            Ok(class)
        };

        let base = make_class("PicWhiteboxBase", "java/lang/Object", 0)?;
        thread.register_class(base.clone()).await?;
        let mut subs = Vec::new();
        for i in 1..=5i8 {
            let sub = make_class(&format!("PicWhiteboxSub{i}"), "PicWhiteboxBase", i * 10)?;
            sub.set_parent(Some(base.clone()))?;
            thread.register_class(sub.clone()).await?;
            subs.push(sub);
        }

        // Caller class: `static int call(PicWhiteboxBase b) { return b.val(); }`
        let mut cpool = ConstantPool::default();
        let this_class = cpool.add_class("PicWhiteboxCaller")?;
        let super_class = cpool.add_class("java/lang/Object")?;
        let base_cp = cpool.add_class("PicWhiteboxBase")?;
        let val_ref = cpool.add_method_ref(base_cp, "val", "()I")?;
        let code_name = cpool.add_utf8("Code")?;
        let call_name = cpool.add_utf8("call")?;
        let call_desc = cpool.add_utf8("(LPicWhiteboxBase;)I")?;
        let caller = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cpool,
                this_class,
                super_class,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: call_name,
                    descriptor_index: call_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokevirtual(val_ref),
                            Instruction::Ireturn,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                }],
                ..Default::default()
            },
        )?;
        thread.register_class(caller.clone()).await?;
        let call_method = caller.try_get_method("call", "(LPicWhiteboxBase;)I")?;

        let objs: Vec<Value> = subs
            .iter()
            .map(|c| Value::from_object(gc, Object::new(c.clone()).expect("object")))
            .collect();

        // Warm call into FastFunction cache & populate bimorphic PIC (2 types).
        assert_eq!(
            thread
                .execute(
                    &caller,
                    &call_method,
                    std::slice::from_ref(objs.first().expect("obj 0")),
                )
                .await?,
            Some(Value::Int(10))
        );
        assert_eq!(
            thread
                .execute(
                    &caller,
                    &call_method,
                    std::slice::from_ref(objs.get(1).expect("obj 1")),
                )
                .await?,
            Some(Value::Int(20))
        );
        let compiler = vm.compiler().expect("JIT compiler enabled");
        let fast_fn = compiler
            .fast_cache
            .get(&cache_key(&call_method))
            .and_then(|e| e.clone())
            .expect("caller compiled to FastFunction");
        let call_ic = fast_fn.ic_table().calls.first().expect("call IC slot 0");
        assert_eq!(call_ic.state_value(), CallIc::POLYMORPHIC_FAST);
        assert_eq!(call_ic.pic_len(), 2);

        // Populate 3rd and 4th receiver types -> still POLYMORPHIC_FAST with 4 entries.
        assert_eq!(
            thread
                .execute(
                    &caller,
                    &call_method,
                    std::slice::from_ref(objs.get(2).expect("obj 2")),
                )
                .await?,
            Some(Value::Int(30))
        );
        assert_eq!(
            thread
                .execute(
                    &caller,
                    &call_method,
                    std::slice::from_ref(objs.get(3).expect("obj 3")),
                )
                .await?,
            Some(Value::Int(40))
        );
        assert_eq!(call_ic.state_value(), CallIc::POLYMORPHIC_FAST);
        assert_eq!(call_ic.pic_len(), 4);

        // 5th distinct receiver type transitions CallIc to MEGAMORPHIC.
        assert_eq!(
            thread
                .execute(
                    &caller,
                    &call_method,
                    std::slice::from_ref(objs.get(4).expect("obj 4")),
                )
                .await?,
            Some(Value::Int(50))
        );
        assert_eq!(call_ic.state_value(), CallIc::MEGAMORPHIC);

        // Class redefinition invalidation resets CallIc slots on retired FastFunctions.
        vm.invalidate_method_caches();
        assert_eq!(call_ic.state_value(), CallIc::UNRESOLVED);
        assert_eq!(call_ic.pic_len(), 0);
        Ok(())
    }

    #[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
    #[expect(
        clippy::too_many_lines,
        reason = "white-box test builds synthetic synchronized/monitorexit edge-case bytecode methods"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn synchronized_bytecode_edge_cases_under_jit() -> crate::Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
        use ristretto_classloader::{Object, Value};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SyncEdgeCases")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let code_name = pool.add_utf8("Code")?;

        // 1. `synchronized void overwriteThis()` overwrites local 0 (`this = null`) before return.
        let m1 = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            name_index: pool.add_utf8("overwriteThis")?,
            descriptor_index: pool.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Aconst_null,
                    Instruction::Astore_0,
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        };

        // 2. `static void unbalancedExit(Object o)` calls monitorexit without holding the lock.
        let m2 = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("unbalancedExit")?,
            descriptor_index: pool.add_utf8("(Ljava/lang/Object;)V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Monitorexit,
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        };

        // 3. `synchronized void prematureExit()` manually unlocks `this` before method exit.
        let m3 = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            name_index: pool.add_utf8("prematureExit")?,
            descriptor_index: pool.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Monitorexit,
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        };

        let class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: pool,
                this_class,
                super_class,
                methods: vec![m1, m2, m3],
                ..Default::default()
            },
        )?;
        thread.register_class(class.clone()).await?;

        let obj = Value::from_object(gc, Object::new(class.clone())?);
        let Value::Object(Some(obj_ref)) = &obj else {
            panic!("expected object");
        };
        let monitor_id = ristretto_intrinsics::get_monitor_id(obj_ref).expect("monitor id");
        let monitor = ristretto_types::VM::monitor_registry(&*vm).monitor(monitor_id);

        // Case 1: overwriting local 0 must still unlock the original `this` receiver.
        let overwrite_this = class.try_get_method("overwriteThis", "()V")?;
        assert_eq!(
            thread
                .execute(&class, &overwrite_this, std::slice::from_ref(&obj))
                .await?,
            None
        );
        assert!(
            !monitor.is_owned_by(thread.id()),
            "monitor must be released even after local 0 is overwritten with null"
        );

        // Case 2: unbalanced monitorexit throws IllegalMonitorStateException.
        let unbalanced_exit = class.try_get_method("unbalancedExit", "(Ljava/lang/Object;)V")?;
        let err = thread
            .execute(&class, &unbalanced_exit, std::slice::from_ref(&obj))
            .await
            .unwrap_err();
        let crate::Error::Throwable(exc) = err else {
            panic!("expected Java Throwable, got {err:?}");
        };
        assert_eq!(
            exc.as_object_ref()?.class().name(),
            "java/lang/IllegalMonitorStateException"
        );

        // Case 3: premature manual monitorexit inside ACC_SYNCHRONIZED method throws
        // IllegalMonitorStateException on method exit (proving single monitor acquisition).
        let premature_exit = class.try_get_method("prematureExit", "()V")?;
        let err = thread
            .execute(&class, &premature_exit, std::slice::from_ref(&obj))
            .await
            .unwrap_err();
        let crate::Error::Throwable(exc) = err else {
            panic!("expected Java Throwable, got {err:?}");
        };
        assert_eq!(
            exc.as_object_ref()?.class().name(),
            "java/lang/IllegalMonitorStateException"
        );
        assert!(!monitor.is_owned_by(thread.id()));
        Ok(())
    }

    #[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
    #[expect(
        clippy::too_many_lines,
        reason = "white-box test builds synthetic invokedynamic bootstrap class covering ConstantCallSite, MutableCallSite, and error replay"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn invokedynamic_direct_constant_mutable_callsite_and_error_replay() -> crate::Result<()>
    {
        use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags, ReferenceKind,
        };
        use ristretto_classloader::Value;
        use ristretto_jit::fast::IndyIc;

        let (vm, thread) = crate::test::thread().await?;

        // Build a synthetic class with 3 invokedynamic call sites:
        // 1. ConstantCallSite targeting static method `addOne(I)I` -> IndyIc::DIRECT_STATIC_FAST
        // 2. MutableCallSite switching from `addOne` to `addTen` via `setTarget` -> IndyIc::SLOW_ONLY
        // 3. Broken bootstrap throwing RuntimeException -> BootstrapMethodError cached & replayed!
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IndyWhitebox")?;
        let super_class = pool.add_class("java/lang/Object")?;
        let code_name = pool.add_utf8("Code")?;
        let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;

        let lookup_cls = pool.add_class("java/lang/invoke/MethodHandles$Lookup")?;
        let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
        let mcs_cls = pool.add_class("java/lang/invoke/MutableCallSite")?;
        let re_cls = pool.add_class("java/lang/RuntimeException")?;
        let find_static = pool.add_method_ref(
            lookup_cls,
            "findStatic",
            "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
        )?;
        let ccs_init =
            pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
        let mcs_init =
            pool.add_method_ref(mcs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
        let mcs_set_target =
            pool.add_method_ref(mcs_cls, "setTarget", "(Ljava/lang/invoke/MethodHandle;)V")?;
        let re_init = pool.add_method_ref(re_cls, "<init>", "(Ljava/lang/String;)V")?;
        let mcs_field = pool.add_field_ref(
            this_class,
            "MUTABLE_CS",
            "Ljava/lang/invoke/MutableCallSite;",
        )?;
        let bsm_count_field = pool.add_field_ref(this_class, "FAIL_COUNT", "I")?;
        let add_one_str = pool.add_string("addOne")?;
        let add_ten_str = pool.add_string("addTen")?;
        let fail_msg_str = pool.add_string("bsm-fail")?;
        let method_handles_cls = pool.add_class("java/lang/invoke/MethodHandles")?;
        let mhs_lookup = pool.add_method_ref(
            method_handles_cls,
            "lookup",
            "()Ljava/lang/invoke/MethodHandles$Lookup;",
        )?;
        let mt_cls = pool.add_class("java/lang/invoke/MethodType")?;
        let mt_method_type = pool.add_method_ref(
            mt_cls,
            "methodType",
            "(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        let int_cls = pool.add_class("java/lang/Integer")?;
        let int_type_field = pool.add_field_ref(int_cls, "TYPE", "Ljava/lang/Class;")?;
        let str_cls = pool.add_class("java/lang/String")?;
        let const_str_val = pool.add_string("constant-singleton")?;
        let mhs_constant = pool.add_method_ref(
            method_handles_cls,
            "constant",
            "(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
        )?;

        let bsm_const_ref = pool.add_method_ref(
            this_class,
            "bsmConst",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_const_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_const_ref)?;

        let bsm_mut_ref = pool.add_method_ref(
            this_class,
            "bsmMutable",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_mut_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mut_ref)?;

        let bsm_fail_ref = pool.add_method_ref(
            this_class,
            "bsmFail",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_fail_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_fail_ref)?;

        let bsm_val_ref = pool.add_method_ref(
            this_class,
            "bsmConstVal",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_val_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_val_ref)?;

        let indy_const = pool.add_invoke_dynamic(0, "addOne", "(I)I")?;
        let indy_mut = pool.add_invoke_dynamic(1, "mutOp", "(I)I")?;
        let indy_fail = pool.add_invoke_dynamic(2, "failOp", "()V")?;
        let indy_val = pool.add_invoke_dynamic(3, "getSingleton", "()Ljava/lang/String;")?;

        let fields = vec![
            ristretto_classfile::Field {
                access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC
                    | ristretto_classfile::FieldAccessFlags::STATIC,
                name_index: pool.add_utf8("MUTABLE_CS")?,
                descriptor_index: pool.add_utf8("Ljava/lang/invoke/MutableCallSite;")?,
                field_type: ristretto_classfile::FieldType::Object(
                    "java/lang/invoke/MutableCallSite".into(),
                ),
                attributes: vec![],
            },
            ristretto_classfile::Field {
                access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC
                    | ristretto_classfile::FieldAccessFlags::STATIC,
                name_index: pool.add_utf8("FAIL_COUNT")?,
                descriptor_index: pool.add_utf8("I")?,
                field_type: ristretto_classfile::FieldType::Base(
                    ristretto_classfile::BaseType::Int,
                ),
                attributes: vec![],
            },
        ];

        let methods = vec![
            // static int addOne(int x) { return x + 1; }
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("addOne")?,
                descriptor_index: pool.add_utf8("(I)I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 1,
                    code: vec![
                        Instruction::Iload_0,
                        Instruction::Iconst_1,
                        Instruction::Iadd,
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static int addTen(int x) { return x + 10; }
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("addTen")?,
                descriptor_index: pool.add_utf8("(I)I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 1,
                    code: vec![
                        Instruction::Iload_0,
                        Instruction::Bipush(10),
                        Instruction::Iadd,
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static CallSite bsmConst(Lookup, String, MethodType)
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("bsmConst")?,
                descriptor_index: pool.add_utf8(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                )?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 6,
                    max_locals: 3,
                    code: vec![
                        Instruction::New(ccs_cls),
                        Instruction::Dup,
                        Instruction::Aload_0,
                        Instruction::Ldc_w(this_class),
                        Instruction::Ldc_w(add_one_str),
                        Instruction::Aload_2,
                        Instruction::Invokevirtual(find_static),
                        Instruction::Invokespecial(ccs_init),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static CallSite bsmMutable(Lookup, String, MethodType)
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("bsmMutable")?,
                descriptor_index: pool.add_utf8(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                )?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 6,
                    max_locals: 4,
                    code: vec![
                        Instruction::New(mcs_cls),
                        Instruction::Dup,
                        Instruction::Aload_0,
                        Instruction::Ldc_w(this_class),
                        Instruction::Ldc_w(add_one_str),
                        Instruction::Aload_2,
                        Instruction::Invokevirtual(find_static),
                        Instruction::Invokespecial(mcs_init),
                        Instruction::Dup,
                        Instruction::Putstatic(mcs_field),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static void switchMutableToAddTen()
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("switchMutableToAddTen")?,
                descriptor_index: pool.add_utf8("()V")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 6,
                    max_locals: 0,
                    code: vec![
                        Instruction::Getstatic(mcs_field),
                        Instruction::Invokestatic(mhs_lookup),
                        Instruction::Ldc_w(this_class),
                        Instruction::Ldc_w(add_ten_str),
                        Instruction::Getstatic(int_type_field),
                        Instruction::Getstatic(int_type_field),
                        Instruction::Invokestatic(mt_method_type),
                        Instruction::Invokevirtual(find_static),
                        Instruction::Invokevirtual(mcs_set_target),
                        Instruction::Return,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static CallSite bsmFail(Lookup, String, MethodType)
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("bsmFail")?,
                descriptor_index: pool.add_utf8(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                )?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 3,
                    max_locals: 3,
                    code: vec![
                        Instruction::Getstatic(bsm_count_field),
                        Instruction::Iconst_1,
                        Instruction::Iadd,
                        Instruction::Putstatic(bsm_count_field),
                        Instruction::New(re_cls),
                        Instruction::Dup,
                        Instruction::Ldc_w(fail_msg_str),
                        Instruction::Invokespecial(re_init),
                        Instruction::Athrow,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static int callConst(int x) { invokedynamic indy_const }
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("callConst")?,
                descriptor_index: pool.add_utf8("(I)I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Iload_0,
                        Instruction::Invokedynamic(indy_const),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static int callMut(int x) { invokedynamic indy_mut }
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("callMut")?,
                descriptor_index: pool.add_utf8("(I)I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Iload_0,
                        Instruction::Invokedynamic(indy_mut),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static void callFail() { invokedynamic indy_fail }
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("callFail")?,
                descriptor_index: pool.add_utf8("()V")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 0,
                    max_locals: 0,
                    code: vec![Instruction::Invokedynamic(indy_fail), Instruction::Return],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static CallSite bsmConstVal(Lookup, String, MethodType)
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("bsmConstVal")?,
                descriptor_index: pool.add_utf8(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                )?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 4,
                    max_locals: 3,
                    code: vec![
                        Instruction::New(ccs_cls),
                        Instruction::Dup,
                        Instruction::Ldc_w(str_cls),
                        Instruction::Ldc_w(const_str_val),
                        Instruction::Invokestatic(mhs_constant),
                        Instruction::Invokespecial(ccs_init),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            // static String callConstVal() { invokedynamic indy_val }
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("callConstVal")?,
                descriptor_index: pool.add_utf8("()Ljava/lang/String;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![Instruction::Invokedynamic(indy_val), Instruction::Areturn],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
        ];

        let class = Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: pool,
                this_class,
                super_class,
                fields,
                methods,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr_name,
                    methods: vec![
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_const_mh,
                            arguments: vec![],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_mut_mh,
                            arguments: vec![],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_fail_mh,
                            arguments: vec![],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_val_mh,
                            arguments: vec![],
                        },
                    ],
                }],
                ..Default::default()
            },
        )?;
        thread.register_class(class.clone()).await?;

        // 1. ConstantCallSite direct static MH -> caches IndyIc::DIRECT_STATIC_FAST.
        let call_const = class.try_get_method("callConst", "(I)I")?;
        assert_eq!(
            thread
                .execute(&class, &call_const, &[Value::Int(41)])
                .await?,
            Some(Value::Int(42))
        );
        let compiler = vm.compiler().expect("JIT compiler enabled");
        let const_fn = compiler
            .fast_cache
            .get(&cache_key(&call_const))
            .and_then(|e| e.clone())
            .expect("callConst compiled");
        assert_eq!(
            const_fn
                .ic_table()
                .indys
                .first()
                .expect("indy IC")
                .state_value(),
            IndyIc::DIRECT_STATIC_FAST
        );
        // Second call hits native DIRECT_STATIC_FAST fast path!
        assert_eq!(
            thread
                .execute(&class, &call_const, &[Value::Int(99)])
                .await?,
            Some(Value::Int(100))
        );

        // 2. MutableCallSite -> IndyIc::SLOW_ONLY; setTarget() takes effect immediately!
        let call_mut = class.try_get_method("callMut", "(I)I")?;
        let switch_mut = class.try_get_method("switchMutableToAddTen", "()V")?;
        assert_eq!(
            thread.execute(&class, &call_mut, &[Value::Int(5)]).await?,
            Some(Value::Int(6))
        );
        let mut_fn = compiler
            .fast_cache
            .get(&cache_key(&call_mut))
            .and_then(|e| e.clone())
            .expect("callMut compiled");
        assert_eq!(
            mut_fn
                .ic_table()
                .indys
                .first()
                .expect("indy IC")
                .state_value(),
            IndyIc::SLOW_ONLY
        );
        thread.execute(&class, &switch_mut, &[] as &[Value]).await?;
        assert_eq!(
            thread.execute(&class, &call_mut, &[Value::Int(5)]).await?,
            Some(Value::Int(15))
        );

        // 3. BootstrapMethodError caching & replay without re-running bootstrap method!
        let call_fail = class.try_get_method("callFail", "()V")?;
        for _ in 0..3 {
            let err = thread
                .execute(&class, &call_fail, &[] as &[Value])
                .await
                .unwrap_err();
            let crate::Error::Throwable(exc) = err else {
                panic!("expected BootstrapMethodError, got {err:?}");
            };
            assert_eq!(
                exc.as_object_ref()?.class().name(),
                "java/lang/BootstrapMethodError"
            );
        }
        assert_eq!(
            class.static_value("FAIL_COUNT")?.as_i32()?,
            1,
            "bootstrap method must only execute once; subsequent calls must replay cached LinkageError"
        );

        // 4. ConstantCallSite wrapping MethodHandles.constant (same pattern as zero-capture
        // LambdaMetafactory singletons) -> caches IndyIc::CONSTANT_VALUE!
        let call_const_val = class.try_get_method("callConstVal", "()Ljava/lang/String;")?;
        let first = thread
            .execute(&class, &call_const_val, &[] as &[Value])
            .await?
            .expect("string result");
        assert_eq!(first.as_string()?, "constant-singleton");
        let val_fn = compiler
            .fast_cache
            .get(&cache_key(&call_const_val))
            .and_then(|e| e.clone())
            .expect("callConstVal compiled");
        assert_eq!(
            val_fn
                .ic_table()
                .indys
                .first()
                .expect("indy IC")
                .state_value(),
            IndyIc::CONSTANT_VALUE
        );
        let second = thread
            .execute(&class, &call_const_val, &[] as &[Value])
            .await?
            .expect("string result");
        assert_eq!(second.as_string()?, "constant-singleton");
        Ok(())
    }
}
