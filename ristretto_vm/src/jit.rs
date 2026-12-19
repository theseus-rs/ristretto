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
pub(crate) mod cha;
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
mod inliner;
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
mod policy;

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
mod folding_tests;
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
    )),
    not(all(target_os = "windows", target_arch = "aarch64"))
))]
mod ic_tests;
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
mod tests;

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
pub(crate) use policy::is_stack_sensitive_method;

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
use inliner::{
    InlineContext, VmInlineProvider, build_sync_inline_provider, preload_inline_provider,
};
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
use policy::{
    can_redefine_classes, is_daemon_blocking_method, is_jdk_class_name, log_fast_jit_outcome,
    log_fast_jit_symbol,
};
use ristretto_classloader::Class;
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
use ristretto_classloader::Method;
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
use tracing::debug;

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

/// Cached compilation result tagged with declaring and inlined class pointers for unloading.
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
struct FastCacheEntry {
    declaring_class_ptr: usize,
    inlined_class_ptrs: Vec<usize>,
    function: Option<Arc<ristretto_jit::fast::FastFunction>>,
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
impl FastCacheEntry {
    fn rejected(declaring_class_ptr: usize) -> Self {
        Self {
            declaring_class_ptr,
            inlined_class_ptrs: Vec::new(),
            function: None,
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
fn collect_inlined_class_ptrs(
    function: &ristretto_jit::fast::FastFunction,
    inliner: &VmInlineProvider<'_>,
) -> Vec<usize> {
    function
        .ic_table()
        .inline_frames
        .iter()
        .filter_map(|frame| inliner.by_ptr.get(&frame.class_ptr))
        .map(|owner| Arc::as_ptr(&owner.class) as usize)
        .collect()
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
fn evict_cache_for_unloaded<K: Clone + Eq + std::hash::Hash>(
    cache: &DashMap<K, FastCacheEntry>,
    retired: &mut Vec<RetiredFastEntry>,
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

/// Retired fast-JIT function along with its method key, declaring class pointer, and inlined class
/// pointers so CHA invalidation and class unloading can reset still-executing retired frames.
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
type RetiredFastEntry = (
    usize,
    usize,
    Vec<usize>,
    Arc<ristretto_jit::fast::FastFunction>,
);

/// RAII token tracking one in-flight compilation attempt in [`cha::ChaRegistry`].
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
struct ChaCompileGuard<'a> {
    cha: &'a std::sync::Mutex<cha::ChaRegistry>,
    compile_id: u64,
    finished: bool,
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
impl<'a> ChaCompileGuard<'a> {
    fn begin(cha: &'a std::sync::Mutex<cha::ChaRegistry>) -> Self {
        let compile_id = cha
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_compile();
        Self {
            cha,
            compile_id,
            finished: false,
        }
    }

    fn id(&self) -> u64 {
        self.compile_id
    }

    fn finish_is_stale(&mut self) -> bool {
        self.finished = true;
        self.cha
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finish_compile(self.compile_id)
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
impl Drop for ChaCompileGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.cha
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .abort_compile(self.compile_id);
        }
    }
}

/// Background Tier-2 recompilation job dispatched asynchronously off the mutator thread.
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
struct Tier2Job {
    compiler: std::sync::Weak<Compiler>,
    gc: std::sync::Weak<ristretto_gc::GarbageCollector>,
    method_registry: Arc<crate::intrinsic_methods::MethodRegistry>,
    reg_vm_cache: Arc<crate::reg_vm::RegVmCache>,
    verify_mode: ristretto_classfile::VerifyMode,
    finalization_enabled: bool,
    jvmti: std::sync::Weak<crate::jvmti::JvmtiManager>,
    class: Arc<Class>,
    method: Arc<Method>,
    old_fn: Arc<ristretto_jit::fast::FastFunction>,
    generation: usize,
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
type OsrCacheKey = (usize, usize, Vec<ristretto_jit::fast::FastValueKind>);

/// Thread-safe per-VM flat-heap Cranelift JIT compiler managing tiered compilation, inline caches,
/// Class Hierarchy Analysis (CHA), Tier-2 background specialization, OSR, and per-VM caching.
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
    fast_cache: Arc<DashMap<usize, FastCacheEntry>>,
    /// Per-VM cache of OSR-compiled loop-header entries keyed by `(method_ptr, osr_bci, local_kinds)`.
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
    osr_cache: DashMap<OsrCacheKey, FastCacheEntry>,
    /// Invocation counters for tiered compilation of hot methods, tagged with declaring class ptr.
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
    fast_invocations: DashMap<usize, (usize, std::sync::atomic::AtomicU32)>,
    /// Retired `FastFunction`s kept alive after class redefinition/Tier-2 promotion so in-flight
    /// native frames remain valid while their `CallIc` tables have been reset.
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
    retired_fast_functions: std::sync::Mutex<Vec<RetiredFastEntry>>,
    /// Compilations which span a class redefinition or CHA invalidation cannot publish stale targets.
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
    /// Non-final classes (`Arc::as_ptr` addresses) assumed finalizer-free when eliding
    /// `java/lang/Object.<init>()V`; cleared and invalidated if a finalizable subclass is linked.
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
    non_finalizable_assumed_classes: std::sync::Mutex<ahash::AHashSet<usize>>,
    /// Class Hierarchy Analysis (CHA) registry tracking linked subclasses, interface implementors,
    /// and live single-implementation assumptions.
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
    cha: std::sync::Mutex<cha::ChaRegistry>,
    /// Accumulated concrete receiver `type_id` profiles per `(method_ptr, bci)` across Tier-1/Tier-2
    /// slow-path calls (up to 4 unique IDs; 5th saturates to megamorphic via `u32::MAX` sentinel).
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
    observed_call_receivers: DashMap<(usize, u32), [u32; 4]>,
    /// Number of Tier-2 compilations attempted per `method_ptr` in the current generation (max 2).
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
    tier2_attempts: DashMap<usize, u8>,
    /// Methods currently queued or compiling on the background Tier-2 worker thread.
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
    tier2_in_flight: dashmap::DashSet<usize>,
    /// Lazily spawned background Tier-2 compilation channel (zero startup overhead when unused).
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
    tier2_tx: std::sync::Mutex<Option<std::sync::mpsc::SyncSender<Tier2Job>>>,
    /// Set during `VM::drop` so background Tier-2 workers stop accepting or publishing jobs.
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
    shut_down: std::sync::atomic::AtomicBool,
    /// Per-method deoptimization trap counts for infinite-deopt-loop protection.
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
    deopt_counts: DashMap<usize, u32>,
    /// Whether tiered threshold compilation is enabled (`false` = `-Xbatch`, compile on first call).
    batch_compilation_enabled: bool,
    /// Whether the compiler is in interpreted-only mode (`-Xint`).
    interpreted: bool,
    /// Defers Cranelift compilation while VM bootstrap (`System.initPhase1..3`) is running so cold
    /// startup runs through the zero-compile-latency Stage-3 Register VM.
    bootstrapping: std::sync::atomic::AtomicBool,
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
                osr_cache: DashMap::new(),
                fast_invocations: DashMap::new(),
                retired_fast_functions: std::sync::Mutex::new(Vec::new()),
                generation: std::sync::atomic::AtomicUsize::new(0),
                non_finalizable_assumed_classes: std::sync::Mutex::new(ahash::AHashSet::default()),
                cha: std::sync::Mutex::new(cha::ChaRegistry::default()),
                observed_call_receivers: DashMap::new(),
                tier2_attempts: DashMap::new(),
                tier2_in_flight: dashmap::DashSet::new(),
                tier2_tx: std::sync::Mutex::new(None),
                shut_down: std::sync::atomic::AtomicBool::new(false),
                deopt_counts: DashMap::new(),
                batch_compilation_enabled: batch_compilation,
                interpreted,
                bootstrapping: std::sync::atomic::AtomicBool::new(false),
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
            for (_, _, _, existing) in retired.iter() {
                existing.ic_table().reset_calls();
            }
            for entry in self.fast_cache.iter() {
                if let Some(func) = &entry.value().function {
                    func.ic_table().reset_calls();
                    retired.push((
                        *entry.key(),
                        entry.value().declaring_class_ptr,
                        entry.value().inlined_class_ptrs.clone(),
                        func.clone(),
                    ));
                }
            }
            for entry in &self.osr_cache {
                if let Some(func) = &entry.value().function {
                    func.ic_table().reset_calls();
                    retired.push((
                        entry.key().0,
                        entry.value().declaring_class_ptr,
                        entry.value().inlined_class_ptrs.clone(),
                        func.clone(),
                    ));
                }
            }
            self.fast_cache.clear();
            self.osr_cache.clear();
            self.fast_invocations.clear();
            self.tier2_attempts.clear();
            self.tier2_in_flight.clear();
            self.non_finalizable_assumed_classes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.cha
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear_assumptions();
            drop(retired);
        }
    }

    /// Evicts compiled functions and resets inline caches referencing unloaded classes or
    /// `TypeTable` IDs before those `type_id`s are recycled.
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
    pub(crate) fn on_classes_unloaded(
        &self,
        unloaded_class_ptrs: &ahash::AHashSet<usize>,
        unloaded_type_ids: &ahash::AHashSet<u32>,
    ) {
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

            retired.retain(|(_, decl_ptr, inlined, func)| {
                let belongs_to_unloaded = unloaded_class_ptrs.contains(decl_ptr)
                    || inlined.iter().any(|p| unloaded_class_ptrs.contains(p));
                if belongs_to_unloaded {
                    func.ic_table()
                        .reset_for_unloaded_types(|tid| unloaded_type_ids.contains(&tid));
                    false
                } else {
                    if func
                        .ic_table()
                        .references_type_ids(|tid| unloaded_type_ids.contains(&tid))
                    {
                        func.ic_table()
                            .reset_for_unloaded_types(|tid| unloaded_type_ids.contains(&tid));
                    }
                    true
                }
            });

            let evict_drop = evict_cache_for_unloaded(
                &self.fast_cache,
                &mut retired,
                unloaded_class_ptrs,
                unloaded_type_ids,
                |&k| k,
            );
            for key in &evict_drop {
                self.tier2_attempts.remove(key);
                self.deopt_counts.remove(key);
            }
            let _ = evict_cache_for_unloaded(
                &self.osr_cache,
                &mut retired,
                unloaded_class_ptrs,
                unloaded_type_ids,
                |k| k.0,
            );
            let dropped_methods: ahash::AHashSet<usize> = evict_drop.into_iter().collect();
            self.observed_call_receivers.retain(|(method_ptr, _), arr| {
                !dropped_methods.contains(method_ptr)
                    && (arr[0] == u32::MAX
                        || !arr.iter().any(|tid| unloaded_type_ids.contains(tid)))
            });
            self.fast_invocations
                .retain(|_, (class_ptr, _)| !unloaded_class_ptrs.contains(class_ptr));
            self.non_finalizable_assumed_classes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|ptr| !unloaded_class_ptrs.contains(ptr));
            self.cha
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .on_classes_unloaded(unloaded_class_ptrs);
            drop(retired);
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
            let _ = (unloaded_class_ptrs, unloaded_type_ids);
        }
    }

    /// Returns `true` when `invokespecial java/lang/Object.<init>()V` executed by `caller_class`
    /// can be elided because neither `caller_class` nor any currently linked subclass overrides
    /// `finalize()V` (or finalization is disabled).
    ///
    /// For non-final classes, records `caller_class` in `non_finalizable_assumed_classes` before
    /// re-checking `has_finalizable_subclass` (`SeqCst` Dekker ordering with
    /// [`Self::on_finalizable_class_linked`]) so linking any future finalizable subclass
    /// invalidates compiled code before any instance of that subclass can be constructed.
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
    pub(crate) fn can_elide_object_init(&self, vm: &VM, caller_class: &Arc<Class>) -> bool {
        self.can_elide_object_init_with_flag(
            ristretto_types::VM::finalization_enabled(vm),
            caller_class,
        )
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
    pub(crate) fn can_elide_object_init_with_flag(
        &self,
        finalization_enabled: bool,
        caller_class: &Arc<Class>,
    ) -> bool {
        if !finalization_enabled {
            return true;
        }
        if caller_class.name() == "java/lang/Object" {
            return false;
        }
        if !caller_class
            .resolve_method("finalize", "()V")
            .is_ok_and(|resolved| resolved.declaring_class.name() == "java/lang/Object")
        {
            return false;
        }
        if caller_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::FINAL)
        {
            return true;
        }
        if caller_class.has_finalizable_subclass() {
            return false;
        }
        {
            let mut assumed = self
                .non_finalizable_assumed_classes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assumed.insert(Arc::as_ptr(caller_class) as usize);
        }
        // Re-check after recording the assumption so a concurrent `on_finalizable_class_linked`
        // either observes our entry or our check observes `mark_finalizable_subclass()`.
        !caller_class.has_finalizable_subclass()
    }

    /// Notifies the JIT compiler that a class declaring a `finalize()V` override was just linked.
    ///
    /// If any superclass was previously assumed finalizer-free for `Object.<init>()V` elision,
    /// invalidates compiled functions and resets inline caches before any subclass instance can
    /// be constructed.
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
    pub(crate) fn on_finalizable_class_linked(&self, class: &Arc<Class>) {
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
            let needs_invalidation = {
                let assumed = self
                    .non_finalizable_assumed_classes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if assumed.is_empty() {
                    false
                } else {
                    let mut hit = false;
                    let mut ancestor = class.parent().ok().flatten();
                    while let Some(super_cls) = ancestor {
                        if assumed.contains(&(Arc::as_ptr(&super_cls) as usize)) {
                            hit = true;
                            break;
                        }
                        ancestor = super_cls.parent().ok().flatten();
                    }
                    hit
                }
            };
            if needs_invalidation {
                self.invalidate_all();
            }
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
            let _ = class;
        }
    }

    /// Records a newly linked class in the Class Hierarchy Analysis (CHA) registry and invalidates
    /// compiled code + inline caches if any ancestor class or interface was currently assumed to
    /// have a unique CHA implementation.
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
    pub(crate) fn on_class_linked(&self, class: &Arc<Class>) {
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
            let affected = self
                .cha
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_linked(class);
            if !affected.is_empty() {
                self.invalidate_cha_dependents(&affected);
            }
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
            let _ = class;
        }
    }

    /// Evicts and resets `CallIc`s ONLY for compiled methods that depended on a newly invalidated
    /// CHA superclass/interface (zero collateral invalidation of unrelated compiled methods!).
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
    fn invalidate_cha_dependents(&self, method_keys: &[usize]) {
        let affected_set: ahash::AHashSet<usize> = method_keys.iter().copied().collect();
        let mut retired = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut evicted_addrs: Vec<usize> = Vec::new();
        for (mkey, _, _, func) in retired.iter() {
            if affected_set.contains(mkey) {
                evicted_addrs.push(func.entry_point_addr());
                func.ic_table().reset_calls();
            }
        }
        for &key in method_keys {
            self.tier2_attempts.remove(&key);
            if let Some((_, entry)) = self.fast_cache.remove(&key)
                && let Some(func) = entry.function
            {
                evicted_addrs.push(func.entry_point_addr());
                func.ic_table().reset_calls();
                retired.push((
                    key,
                    entry.declaring_class_ptr,
                    entry.inlined_class_ptrs,
                    func,
                ));
            }
        }
        let mut evicted_osr_keys = Vec::new();
        for entry in &self.osr_cache {
            if affected_set.contains(&entry.key().0) {
                if let Some(func) = &entry.value().function {
                    func.ic_table().reset_calls();
                    retired.push((
                        entry.key().0,
                        entry.value().declaring_class_ptr,
                        entry.value().inlined_class_ptrs.clone(),
                        func.clone(),
                    ));
                }
                evicted_osr_keys.push(entry.key().clone());
            }
        }
        for k in evicted_osr_keys {
            self.osr_cache.remove(&k);
        }
        for old_addr in evicted_addrs {
            for (_, _, _, existing) in retired.iter() {
                existing.ic_table().invalidate_target_addr(old_addr);
            }
            for entry in self.fast_cache.iter() {
                if let Some(func) = &entry.value().function {
                    func.ic_table().invalidate_target_addr(old_addr);
                }
            }
        }
        drop(retired);
    }

    /// Queries the VM's CHA registry for a linked class matching `name` and `predicate`.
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
    pub(crate) fn find_linked_class(
        &self,
        name: &str,
        predicate: impl Fn(&Class) -> bool,
    ) -> Option<Arc<Class>> {
        let cha = self
            .cha
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cha.find_linked_class(name, predicate)
    }

    /// Queries CHA for a unique concrete `invokevirtual` target across `base` and all linked
    /// subclasses, registering `dependent_method_key` (and `compile_id`) atomically under the CHA lock.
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
    pub(crate) fn cha_single_virtual_target(
        &self,
        base: &Arc<Class>,
        resolved: &ristretto_classloader::ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
    ) -> Option<ristretto_classloader::ResolvedMethod> {
        self.cha
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .single_virtual_target(base, resolved, dependent_method_key, compile_id)
    }

    /// Queries CHA for a unique concrete public `invokeinterface` target across all linked
    /// implementors of `iface`, registering `dependent_method_key` (and `compile_id`) atomically
    /// under the CHA lock.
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
    pub(crate) fn cha_single_interface_target(
        &self,
        iface: &Arc<Class>,
        resolved: &ristretto_classloader::ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
    ) -> Option<ristretto_classloader::ResolvedMethod> {
        self.cha
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .single_interface_target(iface, resolved, dependent_method_key, compile_id)
    }

    /// Records a concrete observed receiver Immix `type_id` at polymorphic call site
    /// `(method_ptr, bci)` for Tier-2 monomorphic/bimorphic speculative inlining.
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
    pub(crate) fn record_call_receiver(&self, method_ptr: usize, bci: u32, type_id: u32) {
        if method_ptr == 0 || type_id == 0 || type_id == u32::MAX {
            return;
        }
        let mut entry = self
            .observed_call_receivers
            .entry((method_ptr, bci))
            .or_insert([0; 4]);
        let arr = entry.value_mut();
        if arr[0] == u32::MAX {
            return;
        }
        for slot in arr.iter_mut() {
            if *slot == type_id {
                return;
            }
            if *slot == 0 {
                *slot = type_id;
                return;
            }
        }
        // More than 4 distinct concrete receiver classes observed -> mark megamorphic.
        arr[0] = u32::MAX;
    }

    /// Returns accumulated observed receiver `type_id`s at `(method_ptr, bci)` (empty if none or
    /// megamorphic).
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
    pub(crate) fn observed_call_receivers(&self, method_ptr: usize, bci: u32) -> Vec<u32> {
        let Some(entry) = self.observed_call_receivers.get(&(method_ptr, bci)) else {
            return Vec::new();
        };
        let arr = *entry.value();
        if arr[0] == u32::MAX {
            return Vec::new();
        }
        arr.into_iter().filter(|&tid| tid != 0).collect()
    }

    /// Returns `true` if `(method_ptr, bci)` has already been observed as megamorphic (more than 3
    /// distinct concrete receiver classes) so Tier-2 avoids speculative guarded inlining.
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
    pub(crate) fn is_call_site_megamorphic(&self, method_ptr: usize, bci: u32) -> bool {
        let Some(entry) = self.observed_call_receivers.get(&(method_ptr, bci)) else {
            return false;
        };
        let arr = *entry.value();
        arr[0] == u32::MAX
    }

    /// Handles a Register-VM deoptimization trap for `method_ptr`, evicting the deoptimized
    /// compiled function, redirecting caller `CallIc`s, and preventing infinite deopt loops.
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
    pub(crate) fn on_deopt(&self, method_ptr: usize) {
        const MAX_DEOPTS_BEFORE_INTERP: u32 = 4;
        let count = {
            let mut c = self.deopt_counts.entry(method_ptr).or_insert(0);
            *c = c.saturating_add(1);
            *c
        };
        let mut retired = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = if count >= MAX_DEOPTS_BEFORE_INTERP {
            let declaring_class_ptr = self
                .fast_cache
                .get(&method_ptr)
                .map_or(0, |e| e.declaring_class_ptr);
            self.fast_cache.insert(
                method_ptr,
                FastCacheEntry {
                    declaring_class_ptr,
                    inlined_class_ptrs: Vec::new(),
                    function: None,
                },
            )
        } else {
            self.fast_cache.remove(&method_ptr).map(|(_, v)| v)
        };
        if let Some(old_entry) = removed {
            self.retire_replaced_entry(&mut retired, method_ptr, old_entry, true, None);
        }
        drop(retired);
    }

    /// Enqueues a background Tier-2 profile-guided recompilation for `method` when called from a
    /// populated `CallIc` slow path (ensuring methods reached via direct JIT-to-JIT calls also
    /// promote to Tier-2).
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

    /// Lazily spawns the background Tier-2 worker thread (once per VM) and enqueues `method` for
    /// profile-guided speculative recompilation if it has populated PIC sites and remaining
    /// Tier-2 specialization budget (`<= 2` attempts per generation).
    /// Signals VM teardown so background Tier-2 workers discard pending jobs and exit cleanly
    /// without retaining an `Arc<VM>`.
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
        expect(clippy::unused_self, reason = "no-op on targets without native JIT")
    )]
    pub(crate) fn shutdown(&self) {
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
            self.shut_down
                .store(true, std::sync::atomic::Ordering::Release);
            self.generation
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            let mut slot = self
                .tier2_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            drop(slot.take());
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
    pub(crate) fn maybe_enqueue_tier2(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
        old_fn: &Arc<ristretto_jit::fast::FastFunction>,
    ) {
        const MAX_TIER2_ATTEMPTS: u8 = 2;
        if self.interpreted
            || self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || old_fn.tier() >= 2
            || !class.is_linked()
            || can_redefine_classes(vm)
            || !old_fn.ic_table().has_populated_pic_sites()
        {
            return;
        }
        let Some(compiler_arc) = vm.compiler_arc() else {
            return;
        };
        let key = cache_key(method);
        if self
            .tier2_attempts
            .get(&key)
            .is_some_and(|a| *a >= MAX_TIER2_ATTEMPTS)
        {
            return;
        }
        if !self.tier2_in_flight.insert(key) {
            return;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let job = Tier2Job {
            compiler: Arc::downgrade(compiler_arc),
            gc: Arc::downgrade(vm.garbage_collector()),
            method_registry: Arc::clone(vm.method_registry_arc()),
            reg_vm_cache: Arc::clone(vm.reg_vm_cache_arc()),
            verify_mode: vm.configuration().verify_mode(),
            finalization_enabled: ristretto_types::VM::finalization_enabled(vm),
            jvmti: Arc::downgrade(vm.jvmti_manager()),
            class: class.clone(),
            method: method.clone(),
            old_fn: old_fn.clone(),
            generation,
        };
        let tx = {
            let mut slot = self
                .tier2_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.shut_down.load(std::sync::atomic::Ordering::Acquire) {
                self.tier2_in_flight.remove(&key);
                return;
            }
            if slot.is_none() {
                let (tx, rx) = std::sync::mpsc::sync_channel::<Tier2Job>(512);
                let _ = std::thread::Builder::new()
                    .name("ristretto-jit-t2".to_owned())
                    .stack_size(8 * 1024 * 1024)
                    .spawn(move || {
                        while let Ok(job) = rx.recv() {
                            let (Some(compiler), Some(gc), Some(jvmti)) = (
                                job.compiler.upgrade(),
                                job.gc.upgrade(),
                                job.jvmti.upgrade(),
                            ) else {
                                continue;
                            };
                            if compiler
                                .shut_down
                                .load(std::sync::atomic::Ordering::Acquire)
                                || jvmti.is_active()
                            {
                                continue;
                            }
                            let ctx = InlineContext {
                                compiler: Some(&compiler),
                                gc: &gc,
                                method_registry: &job.method_registry,
                                reg_vm_cache: &job.reg_vm_cache,
                                verify_mode: job.verify_mode,
                                finalization_enabled: job.finalization_enabled,
                                can_redefine_classes: jvmti.is_active(),
                            };
                            compiler.compile_tier2_sync(
                                ctx,
                                &job.class,
                                &job.method,
                                &job.old_fn,
                                job.generation,
                            );
                        }
                    });
                *slot = Some(tx);
            }
            slot.clone()
        };
        if tx.is_none_or(|sender| sender.try_send(job).is_err()) {
            self.tier2_in_flight.remove(&key);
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
    fn retire_replaced_entry(
        &self,
        retired: &mut Vec<RetiredFastEntry>,
        method_key: usize,
        prev_entry: FastCacheEntry,
        reset_self_calls: bool,
        replacement: Option<&Arc<ristretto_jit::fast::FastFunction>>,
    ) {
        let Some(prev_fn) = prev_entry.function else {
            return;
        };
        let old_addr = prev_fn.entry_point_addr();
        if reset_self_calls {
            prev_fn.ic_table().reset_calls();
        }
        if let Some(new_fn) = replacement {
            let new_addr = new_fn.entry_point_addr();
            let cloned_fn = Arc::clone(new_fn);
            let new_owner: Arc<dyn std::any::Any + Send + Sync> = cloned_fn;
            for (_, _, _, existing) in retired.iter() {
                existing
                    .ic_table()
                    .replace_target_addr(old_addr, new_addr, &new_owner);
            }
            for entry in self.fast_cache.iter() {
                if let Some(func) = &entry.value().function {
                    func.ic_table()
                        .replace_target_addr(old_addr, new_addr, &new_owner);
                }
            }
        } else {
            for (_, _, _, existing) in retired.iter() {
                existing.ic_table().invalidate_target_addr(old_addr);
            }
            for entry in self.fast_cache.iter() {
                if let Some(func) = &entry.value().function {
                    func.ic_table().invalidate_target_addr(old_addr);
                }
            }
        }
        retired.push((
            method_key,
            prev_entry.declaring_class_ptr,
            prev_entry.inlined_class_ptrs,
            prev_fn,
        ));
    }

    /// Executes a synchronous background Tier-2 compilation using accumulated PIC + Register-VM
    /// receiver profiles and atomically swaps the optimized function into `fast_cache`,
    /// redirecting callers' `CallIc` entries to the new Tier-2 entry point.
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
        reason = "synchronous Tier-2 compilation, publication, and caller IC patching pipeline"
    )]
    fn compile_tier2_sync(
        &self,
        ctx: InlineContext<'_>,
        class: &Arc<Class>,
        method: &Arc<Method>,
        old_fn: &Arc<ristretto_jit::fast::FastFunction>,
        generation: usize,
    ) {
        struct InFlightGuard<'a>(&'a dashmap::DashSet<usize>, usize);
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.remove(&self.1);
            }
        }
        let key = cache_key(method);
        let _guard = InFlightGuard(&self.tier2_in_flight, key);

        if self.shut_down.load(std::sync::atomic::Ordering::Acquire)
            || self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
        {
            return;
        }
        {
            let mut attempts = self.tier2_attempts.entry(key).or_insert(0);
            if *attempts >= 2 {
                return;
            }
            *attempts += 1;
        }
        let mut cha_guard = ChaCompileGuard::begin(&self.cha);

        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
        });
        let inliner = build_sync_inline_provider(
            ctx,
            self,
            &root_owner,
            method,
            Some(old_fn),
            cha_guard.id(),
        );
        let class_ptr = Arc::as_ptr(&root_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let heap = crate::fast_jit::flat_heap_abi(ctx.gc.arena().is_always_contiguous());
        let compile_started = ristretto_types::metrics::monotonic_now();
        let compiled = stacker::maybe_grow(2 * 1024 * 1024, 4 * 1024 * 1024, || {
            self.fast_compiler.compile_with_inliner(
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
            return;
        };
        let elapsed_ns = compile_started.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        self.metrics
            .record_compile(elapsed_ns, method.code().len() as u64, true);
        let inlined_class_ptrs = collect_inlined_class_ptrs(&function, &inliner);
        function
            .ic_table()
            .retain_owner(Arc::new((root_owner, method.clone())));
        log_fast_jit_symbol(
            "T2",
            class,
            method,
            function.entry_point_addr(),
            function.code_bytes(),
        );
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
        let prev = self.fast_cache.insert(
            key,
            FastCacheEntry {
                declaring_class_ptr: Arc::as_ptr(class) as usize,
                inlined_class_ptrs,
                function: Some(Arc::clone(&tier2_fn)),
            },
        );
        if let Some(prev_entry) = prev {
            self.retire_replaced_entry(&mut retired, key, prev_entry, false, Some(&tier2_fn));
        }
        drop(retired);
    }

    /// Compiles and caches an On-Stack Replacement (OSR) loop-header entry point for `(method,
    /// osr_bci, local_kinds)` so hot interpreted loops promote directly into native Cranelift code.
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
        {
            return None;
        }
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        let declaring_class_ptr = Arc::as_ptr(class) as usize;
        let osr_key = (cache_key(method), osr_bci, local_kinds.to_vec());
        if let Some(entry) = self.osr_cache.get(&osr_key) {
            return entry.function.clone();
        }
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        if !ristretto_jit::fast::FastCompiler::can_compile(&class_file, method.definition()) {
            self.osr_cache
                .insert(osr_key, FastCacheEntry::rejected(declaring_class_ptr));
            return None;
        }
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
        });
        let mut cha_guard = ChaCompileGuard::begin(&self.cha);
        let inliner =
            preload_inline_provider(vm, thread, &root_owner, method, cha_guard.id()).await;
        let class_ptr = Arc::as_ptr(&root_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let heap =
            crate::fast_jit::flat_heap_abi(vm.garbage_collector().arena().is_always_contiguous());
        let compile = || {
            stacker::maybe_grow(2 * 1024 * 1024, 4 * 1024 * 1024, || {
                self.fast_compiler.compile_osr(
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
        let _publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || cha_guard.finish_is_stale()
        {
            return None;
        }
        self.osr_cache
            .entry(osr_key)
            .or_insert(FastCacheEntry {
                declaring_class_ptr,
                inlined_class_ptrs,
                function: compiled,
            })
            .function
            .clone()
    }

    /// Enables or disables VM bootstrap deferral mode.
    ///
    /// While `active` is `true` (during `VM::initialize()`), JIT compilation is deferred so
    /// one-shot JDK bootstrap methods run directly on the Stage-3 Register VM without paying
    /// Cranelift compilation latency before `main()` starts.
    pub(crate) fn set_bootstrapping(&self, active: bool) {
        self.bootstrapping
            .store(active, std::sync::atomic::Ordering::Release);
    }

    /// Returns whether VM bootstrap deferral mode is active.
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
    #[inline]
    #[must_use]
    pub(crate) fn is_bootstrapping(&self) -> bool {
        self.bootstrapping
            .load(std::sync::atomic::Ordering::Acquire)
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
        entry.function.clone()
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
            .is_some_and(|entry| entry.function.is_none())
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
            || self
                .bootstrapping
                .load(std::sync::atomic::Ordering::Acquire)
            || method.is_native()
            || method.is_abstract()
            || is_daemon_blocking_method(class, method)
        {
            return None;
        }
        let key = cache_key(method);
        let declaring_class_ptr = Arc::as_ptr(class) as usize;
        if let Some(entry) = self.fast_cache.get(&key) {
            let cached = entry.function.clone();
            drop(entry);
            if let Some(func) = &cached
                && func.tier() == 1
                && func.ic_table().has_populated_pic_sites()
            {
                let count = self
                    .fast_invocations
                    .entry(key)
                    .or_insert_with(|| (declaring_class_ptr, std::sync::atomic::AtomicU32::new(0)))
                    .1
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let threshold = if is_jdk_class_name(class.name()) {
                    32
                } else {
                    4
                };
                if count + 1 >= threshold {
                    self.maybe_enqueue_tier2(vm, class, method, func);
                }
            }
            return cached;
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
            self.fast_cache.insert(
                key,
                FastCacheEntry {
                    declaring_class_ptr,
                    inlined_class_ptrs: Vec::new(),
                    function: None,
                },
            );
            return None;
        }
        let name = class.name();
        let method_name = method.name();
        let is_jdk = is_jdk_class_name(name);
        // Never eagerly compile JDK bootstrap or daemon-thread methods on first call (even under
        // `-Xbatch`), so cold bootstrap stays fast and Tokio shutdown/halt can cancel idle daemon
        // tasks cleanly instead of trapping them inside `block_in_place`.
        // Eagerly compile `VectorSupport` intrinsics so 128-bit Cranelift SIMD kicks in immediately.
        let has_loop = ristretto_jit::fast::FastCompiler::has_loop(method.definition());
        let eager = name == "jdk/internal/vm/vector/VectorSupport"
            || (!is_jdk
                && method_name != "<clinit>"
                && (!self.batch_compilation_enabled || has_loop));
        if !eager {
            let threshold = if is_jdk {
                if has_loop { 32 } else { 128 }
            } else {
                16
            };
            let count = self
                .fast_invocations
                .entry(key)
                .or_insert_with(|| (declaring_class_ptr, std::sync::atomic::AtomicU32::new(0)))
                .1
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if count + 1 < threshold {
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
        let heap = crate::fast_jit::flat_heap_abi(inliner.ctx.gc.arena().is_always_contiguous());
        // Detach this mutator thread's GC safepoint state while Cranelift compiles bytecode into
        // native code so concurrent GC handshakes never spin-wait on JIT compilation. Compilation
        // only reads immutable class/method metadata and never accesses GC heap objects.
        let compile = || {
            stacker::maybe_grow(2 * 1024 * 1024, 4 * 1024 * 1024, || {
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
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        if is_stack_sensitive_method(class, method)
            || !ristretto_jit::fast::FastCompiler::can_compile(&class_file, method.definition())
        {
            #[cfg(feature = "execution-profile")]
            self.execution_recorder.rejected(class, method);
            self.fast_cache.insert(
                key,
                FastCacheEntry {
                    declaring_class_ptr,
                    inlined_class_ptrs: Vec::new(),
                    function: None,
                },
            );
            return None;
        }
        let root_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class: class.clone(),
            class_file: class_file.clone(),
        });
        let mut cha_guard = ChaCompileGuard::begin(&self.cha);
        let inliner =
            preload_inline_provider(vm, thread, &root_owner, method, cha_guard.id()).await;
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
                self.metrics
                    .record_compile(elapsed_ns, method.code().len() as u64, true);
                let inlined_ptrs: Vec<usize> = function
                    .ic_table()
                    .inline_frames
                    .iter()
                    .filter_map(|frame| inliner.by_ptr.get(&frame.class_ptr))
                    .map(|owner| Arc::as_ptr(&owner.class) as usize)
                    .collect();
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
        let _publication = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation
            || cha_guard.finish_is_stale()
        {
            return None;
        }
        self.fast_cache
            .entry(key)
            .or_insert(FastCacheEntry {
                declaring_class_ptr,
                inlined_class_ptrs,
                function: compiled,
            })
            .function
            .clone()
    }

    /// Compiles and caches a lightweight fast-JIT trampoline for any synchronous (`Sync`,
    /// `SyncFast`, or `AsyncFast`) VM intrinsic method so JIT callers can dispatch directly
    /// through `CallIc` / `IndyIc` without entering `run_async_gc_safe` or `FastStackSyncGuard`.
    ///
    /// Returns `None` if interpreted mode is active, the intrinsic is purely async, the method is
    /// `ACC_SYNCHRONIZED` (requires VM monitor acquisition), or the method is stack-sensitive.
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
    pub(crate) fn compile_sync_intrinsic(
        &self,
        thread: &Thread,
        class: &Arc<Class>,
        method: &Arc<Method>,
        intrinsic: crate::intrinsic_methods::IntrinsicMethod,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if self.interpreted
            || method
                .access_flags()
                .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
            || matches!(
                intrinsic,
                crate::intrinsic_methods::IntrinsicMethod::Async(_)
            )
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
        let cname = class.name();
        let mname = method.name();
        let may_touch_monitors = cname == "java/lang/Object"
            || (cname == "java/lang/Thread" && mname == "holdsLock")
            || matches!(cname, "jdk/internal/misc/Unsafe" | "sun/misc/Unsafe")
            || cname.starts_with("java/lang/management/")
            || cname.starts_with("sun/management/");
        let trampoline_desc = Arc::new(crate::fast_jit::SyncIntrinsicDesc {
            intrinsic,
            arg_kinds: arg_kinds.clone().into_boxed_slice(),
            ret_type,
            may_touch_monitors,
        });
        let trampoline_ptr = Arc::as_ptr(&trampoline_desc) as usize;
        let symbols = crate::fast_jit::fast_helper_symbols();
        let compile = || {
            stacker::maybe_grow(2 * 1024 * 1024, 4 * 1024 * 1024, || {
                self.fast_compiler.compile_sync_intrinsic_trampoline(
                    arg_kinds,
                    return_kind,
                    trampoline_ptr,
                    trampoline_desc as Arc<dyn std::any::Any + Send + Sync>,
                    &symbols,
                )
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
        self.fast_cache
            .entry(key)
            .or_insert_with(|| FastCacheEntry {
                declaring_class_ptr: Arc::as_ptr(class) as usize,
                inlined_class_ptrs: Vec::new(),
                function: compiled,
            })
            .function
            .clone()
    }
}
