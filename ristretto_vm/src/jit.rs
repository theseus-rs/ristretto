#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(crate) mod cha;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
mod compile;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
mod inliner;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(crate) mod policy;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
mod profiling;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
mod tiered;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(crate) use policy::is_jdk_class_name;

#[cfg(all(
    test,
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
mod folding_tests;
#[cfg(all(
    test,
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris",
                all(target_os = "windows", target_arch = "aarch64")
            ))
        )
    )
))]
mod ic_tests;
#[cfg(all(
    test,
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
mod tests;

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
type FastDashMap<K, V> = dashmap::DashMap<K, V, ahash::RandomState>;

#[cfg(all(
    not(target_family = "wasm"),
    any(
        all(
            target_endian = "little",
            target_pointer_width = "64",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            ),
            not(any(target_os = "dragonfly", target_os = "solaris"))
        ),
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )
))]
fn fast_dash_map<K: Eq + std::hash::Hash, V>() -> FastDashMap<K, V> {
    dashmap::DashMap::with_hasher_and_shard_amount(ahash::RandomState::new(), 16)
}
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
use policy::is_daemon_blocking_method;
#[cfg(all(
    test,
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
use policy::log_fast_jit_outcome;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
use profiling::evict_cache_for_unloaded;
#[cfg(all(
    test,
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
use profiling::{ReoptActivityState, poll_reopt_activity};
use ristretto_classloader::{Class, Method};
use std::sync::Arc;

/// Derives a cache key from the method pointer without allocating a string.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(crate) fn cache_key(method: &Arc<Method>) -> usize {
    Arc::as_ptr(method) as usize
}

/// Cached compilation result tagged with declaring and inlined class pointers for unloading.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
struct FastCacheEntry {
    declaring_class_ptr: usize,
    inlined_class_ptrs: Vec<usize>,
    function: Option<Arc<ristretto_jit::fast::FastFunction>>,
    compiled_recv_gen: u64,
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl FastCacheEntry {
    fn rejected(declaring_class_ptr: usize) -> Self {
        Self {
            declaring_class_ptr,
            inlined_class_ptrs: Vec::new(),
            function: None,
            compiled_recv_gen: 0,
        }
    }
}

/// Retired fast-JIT function along with its method key, declaring class pointer, and inlined class
/// pointers so CHA invalidation and class unloading can reset still-executing retired frames.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
type RetiredFastEntry = (
    usize,
    usize,
    Vec<usize>,
    Arc<ristretto_jit::fast::FastFunction>,
);

/// RAII guard removing an in-flight compilation key from a [`CompactSet`] on scope exit so
/// concurrent threads never launch duplicate Cranelift compilations of the same method or OSR site.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(super) struct InFlightGuard<'a, K: Eq + std::hash::Hash>(&'a CompactSet<K>, K);

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl<K: Eq + std::hash::Hash> Drop for InFlightGuard<'_, K> {
    fn drop(&mut self) {
        self.0.remove(&self.1);
    }
}

/// RAII guard for generation-tagged Tier-1 in-flight compilation entries, ensuring stale-generation
/// compiles cannot clear a newer generation's entry or `Method::JIT_GATE_TIER1_IN_FLIGHT` hint.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(super) struct Tier1InFlightGuard<'a>(
    pub(super) &'a Compiler,
    pub(super) usize,
    pub(super) usize,
    pub(super) &'a Method,
);

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl Drop for Tier1InFlightGuard<'_> {
    fn drop(&mut self) {
        if self.0.tier1_in_flight.remove_if_gen(self.1, self.2, || {
            self.3.clear_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
        }) {
            self.0.bump_fast_cache_epoch();
        }
    }
}

/// RAII token tracking one in-flight compilation attempt in [`cha::ChaRegistry`].
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
struct ChaCompileGuard<'a> {
    cha: &'a parking_lot::RwLock<cha::ChaRegistry>,
    compile_id: u64,
    finished: bool,
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl<'a> ChaCompileGuard<'a> {
    fn begin(cha: &'a parking_lot::RwLock<cha::ChaRegistry>) -> Self {
        let compile_id = cha.write().begin_compile();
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
        self.cha.write().finish_compile(self.compile_id)
    }
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl Drop for ChaCompileGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.cha.write().abort_compile(self.compile_id);
        }
    }
}

/// Bounded set of observed concrete receiver Immix `type_id`s at a virtual/interface call site.
///
/// Marks the site `megamorphic` once more than 8 distinct concrete receiver classes are observed,
/// while retaining up to 24 concrete `type_id`s so hierarchies whose concrete subclasses collapse
/// to `<= 3` inherited methods still emit complete grouped guards without losing earlier receivers.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[derive(Clone, Copy, Debug, Default)]
struct ObservedCallReceivers {
    tids: [u32; 24],
    len: u8,
    megamorphic: bool,
    last_modified_gen: u64,
}

/// Background Tier-2 recompilation job dispatched asynchronously off the mutator thread.
/// Maximum Tier-2+ re-optimization attempts per method before retiring it from the reopt
/// watchlist (keeps native JIT code cache and `retired_fast_functions` strictly bounded while
/// preserving Wasm's higher phase-adaptive re-bundle budget).
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(super) const MAX_TIER2_ATTEMPTS: u8 = if cfg!(target_family = "wasm") { 10 } else { 4 };

#[cfg(all(
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
struct Tier2Job {
    compiler: std::sync::Weak<Compiler>,
    gc: std::sync::Weak<ristretto_gc::GarbageCollector>,
    string_pool: std::sync::Weak<crate::string_pool::StringPool>,
    method_registry: Arc<crate::intrinsic_methods::MethodRegistry>,
    reg_vm_cache: Arc<crate::reg_vm::RegVmCache>,
    verify_mode: ristretto_classfile::VerifyMode,
    finalization_enabled: bool,
    jvmti: std::sync::Weak<crate::jvmti::JvmtiManager>,
    instrumentation: Option<std::sync::Weak<ristretto_types::InstrumentationManager>>,
    class: Arc<Class>,
    method: Arc<Method>,
    old_fn: Option<Arc<ristretto_jit::fast::FastFunction>>,
    generation: usize,
    mega_triggered: bool,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
struct BgCompileQueue {
    high: std::collections::VecDeque<Tier2Job>,
    low: std::collections::VecDeque<Tier2Job>,
    high_streak: u8,
    closed: bool,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
struct BgCompileChannel {
    queue: std::sync::Mutex<BgCompileQueue>,
    cvar: std::sync::Condvar,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
type Tier2Worker = (Arc<BgCompileChannel>, Vec<std::thread::JoinHandle<()>>);

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
type OsrCacheKey = (usize, usize, Vec<ristretto_jit::fast::FastValueKind>);

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
struct FastInvocationEntry {
    declaring_class_ptr: usize,
    count: std::sync::atomic::AtomicU32,
    jit_slow_hits: std::sync::atomic::AtomicU32,
    threshold: u32,
    #[cfg(target_family = "wasm")]
    start_ms: std::sync::atomic::AtomicU32,
    #[cfg(target_family = "wasm")]
    decay_window_ms: u32,
    #[cfg(target_family = "wasm")]
    is_jdk: bool,
    #[cfg(target_family = "wasm")]
    has_loop: bool,
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
type ReoptCandidateEntry = (
    Arc<Class>,
    Arc<Method>,
    bool,
    portable_atomic::AtomicU64,
    portable_atomic::AtomicU64,
);

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
type OuterLoopCaller = (
    usize,
    Arc<Class>,
    Arc<Method>,
    Arc<ristretto_jit::fast::FastFunction>,
);

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[derive(Clone)]
pub(crate) enum RecordedIndyTarget {
    /// Frozen `ConstantCallSite` targeting `DirectMethodHandle$Constructor` (capturing lambda).
    Construct {
        target_class: Arc<Class>,
        ctor_method: Arc<Method>,
        type_id: u32,
        alloc_size: u32,
    },
    /// Frozen `ConstantCallSite` returning a constant heap singleton (stateless lambda).
    ConstantObject {
        target_class: Arc<Class>,
        type_id: u32,
        object: ristretto_classloader::ClassHeapValue,
        encoded: u64,
    },
    /// Frozen `ConstantCallSite` targeting a direct method or compiled `MethodHandle`/`LambdaForm`
    /// synthetic thunk (inlined directly into Tier-2 callers).
    DirectCall {
        target_owner: Arc<crate::fast_jit::CompiledClassOwner>,
        target_method: Arc<Method>,
        has_receiver_null_check: bool,
    },
}

/// Compact lock-based set avoiding `DashSet`'s per-CPU shard overhead during cold VM startup.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[derive(Debug)]
pub(super) struct CompactSet<T> {
    set: parking_lot::RwLock<ahash::AHashSet<T>>,
    count: std::sync::atomic::AtomicUsize,
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl<T> Default for CompactSet<T> {
    fn default() -> Self {
        Self {
            set: parking_lot::RwLock::new(ahash::AHashSet::default()),
            count: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl<T: Eq + std::hash::Hash> CompactSet<T> {
    fn new() -> Self {
        Self::default()
    }

    pub(super) fn insert(&self, key: T) -> bool {
        let mut guard = self.set.write();
        if guard.insert(key) {
            self.count
                .store(guard.len(), std::sync::atomic::Ordering::Release);
            true
        } else {
            false
        }
    }

    pub(super) fn remove(&self, key: &T) -> bool {
        if self.count.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return false;
        }
        let mut guard = self.set.write();
        if guard.remove(key) {
            self.count
                .store(guard.len(), std::sync::atomic::Ordering::Release);
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn contains(&self, key: &T) -> bool {
        if self.count.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return false;
        }
        self.set.read().contains(key)
    }

    fn retain(&self, f: impl FnMut(&T) -> bool) {
        if self.count.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return;
        }
        let mut guard = self.set.write();
        guard.retain(f);
        self.count
            .store(guard.len(), std::sync::atomic::Ordering::Release);
    }

    fn clear(&self) {
        let mut guard = self.set.write();
        guard.clear();
        self.count.store(0, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
pub(super) type CompactUsizeSet = CompactSet<usize>;

/// Compact lock-based generation-tagged in-flight map so stale-generation background jobs cannot
/// clear a newer generation's in-flight entry or `Method::JIT_GATE_TIER1_IN_FLIGHT` hint bit.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[derive(Debug, Default)]
pub(super) struct CompactGenMap {
    map: parking_lot::RwLock<ahash::AHashMap<usize, usize>>,
    count: std::sync::atomic::AtomicUsize,
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl CompactGenMap {
    fn new() -> Self {
        Self::default()
    }

    pub(super) fn try_insert_for_gen(
        &self,
        key: usize,
        generation: usize,
        on_insert: impl FnOnce(),
    ) -> bool {
        let mut guard = self.map.write();
        if guard.get(&key) == Some(&generation) {
            return false;
        }
        guard.insert(key, generation);
        self.count
            .store(guard.len(), std::sync::atomic::Ordering::Release);
        on_insert();
        true
    }

    pub(super) fn remove_if_gen(
        &self,
        key: usize,
        generation: usize,
        on_remove: impl FnOnce(),
    ) -> bool {
        if self.count.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return false;
        }
        let mut guard = self.map.write();
        if guard.get(&key) == Some(&generation) {
            guard.remove(&key);
            self.count
                .store(guard.len(), std::sync::atomic::Ordering::Release);
            on_remove();
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn contains(&self, key: usize) -> bool {
        if self.count.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return false;
        }
        self.map.read().contains_key(&key)
    }

    fn clear(&self) {
        let mut guard = self.map.write();
        guard.clear();
        self.count.store(0, std::sync::atomic::Ordering::Release);
    }
}

/// Single-lookup state of a method in [`Compiler::fast_cache`].
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FastCacheState {
    Missing,
    Compiled,
    Rejected,
}

/// Mask keeping [`Compiler::fast_cache_epoch`] in 30 bits so `(epoch << 2) | state` fits in `u32`.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
const FAST_CACHE_EPOCH_MASK: u32 = 0x3FFF_FFFF;

/// Thread-safe per-VM flat-heap Cranelift JIT compiler managing tiered compilation, inline caches,
/// Class Hierarchy Analysis (CHA), Tier-2 background specialization, OSR, and per-VM caching.
pub struct Compiler {
    /// Production flat-heap fast-path Cranelift compiler (lazily initialized on first compile).
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    #[expect(clippy::struct_field_names)]
    fast_compiler: std::sync::OnceLock<Option<ristretto_jit::fast::FastCompiler>>,
    /// Per-VM cache of compiled flat-heap fast functions (`None` = rejected/uncompilable).
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    fast_cache: Arc<FastDashMap<usize, FastCacheEntry>>,
    /// Compiled JNI trampoline method keys indexed by declaring `class_ptr` so `RegisterNatives`,
    /// `UnregisterNatives`, and library unload invalidate stale compiled JNI stubs immediately.
    #[cfg(all(
        not(target_family = "wasm"),
        any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        )
    ))]
    jni_trampoline_keys: FastDashMap<usize, Vec<usize>>,
    /// Per-VM cache of OSR-compiled loop-header entries keyed by `(method_ptr, osr_bci, local_kinds)`.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    osr_cache: FastDashMap<OsrCacheKey, FastCacheEntry>,
    /// Registry mapping each live `FastIcTable` address (root or bundled) to `(caller_method_key,
    /// Weak<FastIcTable>)` for O(callers) Tier-2 IC patching and JNI invalidation.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    ic_table_registry:
        FastDashMap<usize, (usize, std::sync::Weak<ristretto_jit::fast::FastIcTable>)>,
    /// Reverse edge index `callee_fn_addr -> [caller FastIcTable ptr]` updated whenever an IC
    /// caches a compiled callee entry point, so `retire_replaced_entry` touches only actual
    /// callers instead of scanning all cached/retired functions.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    callee_ic_callers: FastDashMap<usize, Vec<usize>>,
    /// Retired/replaced entry-point forwarding map (`old_addr -> Option<(new_addr, Weak<FastFunction>)>`)
    /// checked after recording a reverse edge to close any TOCTOU window between concurrent IC
    /// population and `retire_replaced_entry`.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    retired_target_map:
        FastDashMap<usize, Option<(usize, std::sync::Weak<ristretto_jit::fast::FastFunction>)>>,
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    osr_bci_index: FastDashMap<(usize, usize), bool>,
    /// Invocation counters for tiered compilation of hot methods, tagged with declaring class ptr.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    fast_invocations: FastDashMap<usize, FastInvocationEntry>,
    /// Retired `FastFunction`s kept alive after class redefinition/Tier-2 promotion so in-flight
    /// native frames remain valid while their `CallIc` tables have been reset.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    retired_fast_functions: std::sync::Mutex<Vec<RetiredFastEntry>>,
    /// Compilations which span a class redefinition or CHA invalidation cannot publish stale targets.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    generation: std::sync::atomic::AtomicUsize,
    /// Monotonic 30-bit non-zero epoch bumped on every `fast_cache` insertion, eviction, or
    /// background Tier-1 completion so Register-VM call sites avoid per-call `DashMap` lookups.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    fast_cache_epoch: std::sync::atomic::AtomicU32,
    /// Monotonic `false -> true` latch avoiding `fast_cache` `DashMap` probes before any method
    /// is compiled or rejected in this VM. Never reset to `false` on invalidation so concurrent
    /// insertions cannot race with `invalidate_all()`.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    fast_cache_has_entries: std::sync::atomic::AtomicBool,
    /// Non-final classes (`Arc::as_ptr` addresses) assumed finalizer-free when eliding
    /// `java/lang/Object.<init>()V`; cleared and invalidated if a finalizable subclass is linked.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    non_finalizable_assumed_classes: std::sync::Mutex<ahash::AHashSet<usize>>,
    /// Class Hierarchy Analysis (CHA) registry tracking linked subclasses, interface implementors,
    /// and live single-implementation assumptions.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    cha: parking_lot::RwLock<cha::ChaRegistry>,
    /// Accumulated concrete receiver `type_id` profiles per `(method_ptr, bci)` across Tier-1/Tier-2
    /// slow-path calls (retains up to 24 unique IDs; marks `megamorphic` above 8 classes).
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    observed_call_receivers: FastDashMap<(usize, u32), ObservedCallReceivers>,
    /// Monotonic counter incremented whenever `observed_call_receivers` learns a new receiver
    /// `type_id` or transitions a site to megamorphic; used to skip redundant `T2 -> T2`
    /// guard-miss recompilations when zero new receivers were discovered since compilation.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    observed_receivers_gen: portable_atomic::AtomicU64,
    /// Number of Tier-2 compilations attempted per `method_ptr` in the current generation (max 2).
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    tier2_attempts: FastDashMap<usize, u8>,
    /// Methods currently queued or compiling on the background Tier-1 worker thread.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    tier1_in_flight: CompactGenMap,
    /// OSR loop entries currently compiling to avoid duplicate concurrent OSR compilations.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    osr_in_flight: CompactSet<(usize, usize)>,
    /// Methods currently queued or compiling on the background Tier-2 worker thread.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    tier2_in_flight: CompactUsizeSet,
    /// Methods that have entered a Phase-2 unbiased megamorphic re-profile (`T3 -> T2`) so their
    /// next megamorphic promotion compiles final Tier-4 code (`mega_profile_threshold = None`).
    /// Number of phase-shift unbiased re-profiles initiated for a megamorphic method (bounded by
    /// `MAX_MEGA_REPROFILES` so multi-phase workloads adapt across startup, asset-loading, and
    /// steady-state execution before locking into zero-overhead final Tier-4).
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    reprofiled_mega: FastDashMap<usize, u8>,
    /// Cumulative megamorphic receiver frequency profiles `(method_key, bci) -> (type_id -> weight)`
    /// accumulated across direct incremental specializations on `wasm32` so phase-shift expansions
    /// union newly hot receivers with already-specialized ones instead of dropping back to slow T2.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    observed_mega_hits: FastDashMap<(usize, u32), ahash::AHashMap<u32, u64>>,
    /// Looping Tier-2/3 callers eligible to re-bundle once a hot inner loop callee stabilizes at T4.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    loop_caller_methods: FastDashMap<usize, (std::sync::Weak<Class>, std::sync::Weak<Method>)>,
    /// `(caller_key, callee_key)` pairs already re-bundled into a unified outer+inner `.wasm`
    /// compilation unit so each stabilized inner loop triggers at most one outer re-bundle.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    rebundled_caller_pairs: CompactSet<(usize, usize)>,
    /// Inner megamorphic dispatch loops whose final merged receiver profiles have been committed
    /// into `observed_mega_hits` for direct unified outer+inner `.wasm` bundling.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    stabilized_mega_callees: CompactUsizeSet,
    /// Methods whose active IC table has a `MEGAMORPHIC` site or a Tier-2 guard-miss PIC site,
    /// polled on safepoints so loop-free leaf methods also promote without sitting on
    /// `shadow_frame_top` at a safepoint.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    reopt_candidate_methods: FastDashMap<usize, ReoptCandidateEntry>,
    /// Safepoint tick counter throttling `poll_reopt_candidates` watchlist scans.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    reopt_poll_ticks: std::sync::atomic::AtomicU32,
    /// Single-winner guard ensuring at most one native thread scans `reopt_candidate_methods` at a
    /// time so concurrent safepoints never contend on `DashMap` shard locks.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    reopt_poll_active: std::sync::atomic::AtomicBool,
    /// Lazily spawned background Tier-2 compilation channel (zero startup overhead when unused).
    #[cfg(all(
        not(target_family = "wasm"),
        any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        )
    ))]
    tier2_tx: std::sync::Mutex<Option<Tier2Worker>>,
    /// Set during `VM::drop` so background Tier-2 workers stop accepting or publishing jobs.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    shut_down: std::sync::atomic::AtomicBool,
    /// Per-method deoptimization trap counts `(declaring_class_ptr, count)` for
    /// infinite-deopt-loop protection and complete cleanup on class unload.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    deopt_counts: FastDashMap<usize, (usize, u32)>,
    /// Methods whose `ColdThrow` uncommon traps fired repeatedly at runtime; recompiling these
    /// methods disables `ColdThrow` cutting so hot exception-driven control flow stays in JIT.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    cold_throw_hot_methods: CompactUsizeSet,
    /// Frozen `ConstantCallSite` `invokedynamic` resolutions keyed by `(caller_method_key, bci)`
    /// for Tier-2 direct lowering, call-site lambda specialization, and Escape Analysis.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    indy_targets: FastDashMap<(usize, usize), RecordedIndyTarget>,
    /// Class-traced unrooted heap refs (`ClassHeapValue::Unrooted`) retained for compiled IC
    /// tables and `RecordedIndyTarget`s belonging to unloadable classes, keyed by declaring
    /// `Arc::as_ptr(&Class) as usize`. Traced on Young GC and conditionally on Full GC ONLY when
    /// the owning class is reachable, so compiled ICs never self-pin custom `ClassLoader`s.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    unloadable_ic_refs: FastDashMap<usize, Vec<ristretto_classloader::ClassHeapValue>>,
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    unloadable_ic_ref_count: std::sync::atomic::AtomicUsize,
    /// Cached immutable flat-heap layout of initialized bootstrap `java/lang/String`.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    string_layout: std::sync::OnceLock<ristretto_jit::fast::StringLayout>,
    /// Cached immutable flat-heap layout of bootstrap `java/lang/Integer` & `IntegerCache`.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    integer_layout: std::sync::OnceLock<ristretto_jit::fast::IntegerLayout>,
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    reference_referent_offset: std::sync::OnceLock<u32>,
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    memory_session_layout: std::sync::OnceLock<(u32, u32)>,
    /// Whether tiered threshold compilation is enabled (`false` = `-Xbatch`, compile on first call).
    batch_compilation_enabled: bool,
    /// Whether the compiler is in interpreted-only mode (`-Xint`).
    interpreted: bool,
    /// Defers Cranelift compilation while VM bootstrap (`System.initPhase1..3`) is running so cold
    /// startup runs through the zero-compile-latency Stage-3 Register VM.
    bootstrapping: std::sync::atomic::AtomicBool,
    /// Shared VM metrics for recording JIT compilation counts and durations.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    metrics: Arc<ristretto_types::VmMetrics>,
    #[cfg(feature = "execution-profile")]
    pub(crate) execution_recorder: Arc<crate::execution_profile::Recorder>,
}

impl std::fmt::Debug for Compiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Compiler");
        #[cfg(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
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
    #[cfg_attr(
        all(
            not(target_family = "wasm"),
            any(
                all(
                    target_endian = "little",
                    target_pointer_width = "64",
                    any(
                        target_arch = "x86_64",
                        target_arch = "aarch64",
                        target_arch = "riscv64"
                    ),
                    not(any(target_os = "dragonfly", target_os = "solaris"))
                ),
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )
        ),
        expect(
            clippy::unnecessary_wraps,
            reason = "returns None on targets without native JIT support"
        )
    )]
    #[must_use]
    pub fn with_metrics(
        batch_compilation: bool,
        interpreted: bool,
        metrics: Arc<ristretto_types::VmMetrics>,
    ) -> Option<Self> {
        #[cfg(all(
            not(target_family = "wasm"),
            any(
                all(
                    target_endian = "little",
                    target_pointer_width = "64",
                    any(
                        target_arch = "x86_64",
                        target_arch = "aarch64",
                        target_arch = "riscv64"
                    ),
                    not(any(target_os = "dragonfly", target_os = "solaris"))
                ),
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )
        ))]
        {
            Some(Self {
                fast_compiler: std::sync::OnceLock::new(),
                fast_cache: Arc::new(fast_dash_map()),
                jni_trampoline_keys: fast_dash_map(),
                osr_cache: fast_dash_map(),
                ic_table_registry: fast_dash_map(),
                callee_ic_callers: fast_dash_map(),
                retired_target_map: fast_dash_map(),
                osr_bci_index: fast_dash_map(),
                fast_invocations: fast_dash_map(),
                retired_fast_functions: std::sync::Mutex::new(Vec::new()),
                generation: std::sync::atomic::AtomicUsize::new(0),
                fast_cache_epoch: std::sync::atomic::AtomicU32::new(1),
                fast_cache_has_entries: std::sync::atomic::AtomicBool::new(false),
                non_finalizable_assumed_classes: std::sync::Mutex::new(ahash::AHashSet::default()),
                cha: parking_lot::RwLock::new(cha::ChaRegistry::default()),
                observed_call_receivers: fast_dash_map(),
                observed_receivers_gen: portable_atomic::AtomicU64::new(0),
                tier2_attempts: fast_dash_map(),
                tier1_in_flight: CompactGenMap::new(),
                osr_in_flight: CompactSet::new(),
                tier2_in_flight: CompactUsizeSet::new(),
                reprofiled_mega: fast_dash_map(),
                observed_mega_hits: fast_dash_map(),
                loop_caller_methods: fast_dash_map(),
                rebundled_caller_pairs: CompactSet::new(),
                stabilized_mega_callees: CompactUsizeSet::new(),
                reopt_candidate_methods: fast_dash_map(),
                reopt_poll_ticks: std::sync::atomic::AtomicU32::new(0),
                reopt_poll_active: std::sync::atomic::AtomicBool::new(false),
                tier2_tx: std::sync::Mutex::new(None),
                shut_down: std::sync::atomic::AtomicBool::new(false),
                deopt_counts: fast_dash_map(),
                cold_throw_hot_methods: CompactUsizeSet::new(),
                indy_targets: fast_dash_map(),
                unloadable_ic_refs: fast_dash_map(),
                unloadable_ic_ref_count: std::sync::atomic::AtomicUsize::new(0),
                string_layout: std::sync::OnceLock::new(),
                integer_layout: std::sync::OnceLock::new(),
                reference_referent_offset: std::sync::OnceLock::new(),
                memory_session_layout: std::sync::OnceLock::new(),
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
            any(
                all(
                    target_endian = "little",
                    target_pointer_width = "64",
                    any(
                        target_arch = "x86_64",
                        target_arch = "aarch64",
                        target_arch = "riscv64"
                    ),
                    not(any(target_os = "dragonfly", target_os = "solaris"))
                ),
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )
        )))]
        {
            let _ = (batch_compilation, interpreted, metrics);
            None
        }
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

    /// Invalidates all compiled JNI trampolines belonging to `class_ptr` (`RegisterNatives` /
    /// `UnregisterNatives`).
    #[cfg(not(target_family = "wasm"))]
    #[cfg_attr(
        not(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        )),
        expect(
            clippy::unused_self,
            reason = "no JNI trampolines on interpreter-only targets"
        )
    )]
    pub(crate) fn invalidate_jni_trampolines_for_class(&self, class_ptr: usize) {
        #[cfg(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        ))]
        {
            let mut retired = self
                .retired_fast_functions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, keys)) = self.jni_trampoline_keys.remove(&class_ptr) {
                for key in keys {
                    if let Some((_, prev)) = self.fast_cache.remove(&key) {
                        let _ = self.retire_replaced_entry(&mut retired, key, prev, false, None);
                    }
                }
            }
            self.bump_fast_cache_epoch();
        }
        #[cfg(not(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        )))]
        let _ = class_ptr;
    }

    /// Invalidates all compiled JNI trampolines across all classes (on native library unload).
    #[cfg(not(target_family = "wasm"))]
    #[cfg_attr(
        not(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        )),
        expect(
            clippy::unused_self,
            reason = "no JNI trampolines on interpreter-only targets"
        )
    )]
    pub(crate) fn invalidate_all_jni_trampolines(&self) {
        #[cfg(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        ))]
        {
            let class_ptrs: Vec<usize> = self
                .jni_trampoline_keys
                .iter()
                .map(|entry| *entry.key())
                .collect();
            for class_ptr in class_ptrs {
                self.invalidate_jni_trampolines_for_class(class_ptr);
            }
        }
    }

    /// Returns `true` if a stack-interpreter call to `(class, method)` must exit
    /// `run_sync_interpreter` for full async JIT dispatch (`compile_fast`).
    #[inline]
    pub(crate) fn blocks_sync_stack_push(&self, class: &Class, method: &Arc<Method>) -> bool {
        if self.interpreted
            || self
                .bootstrapping
                .load(std::sync::atomic::Ordering::Acquire)
            || method.name() == "<clinit>"
        {
            return false;
        }
        #[cfg(all(
            not(target_family = "wasm"),
            any(
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux"),
                all(
                    target_endian = "little",
                    target_pointer_width = "64",
                    not(any(
                        target_arch = "mips",
                        target_arch = "mips64",
                        target_os = "dragonfly",
                        target_os = "solaris"
                    ))
                )
            )
        ))]
        if self.batch_compilation_enabled {
            if class.is_vector_support() {
                return true;
            }
            if class.is_jdk_class() {
                let flags = method.jit_gate_flags();
                if (flags & Method::JIT_GATE_FAST_COMPILED) != 0 {
                    return self.has_fast_cache_entries()
                        && self
                            .fast_cache
                            .get(&cache_key(method))
                            .is_some_and(|entry| entry.function.is_some());
                }
                if (flags & (Method::JIT_GATE_FAST_REJECTED | Method::JIT_GATE_TIER1_IN_FLIGHT))
                    != 0
                    || class.name().starts_with("jdk/internal/classfile/")
                {
                    return false;
                }
                let count = method.increment_jit_invocations();
                return matches!(count, 64 | 128 | 256);
            }
            return true;
        }
        #[cfg(not(all(
            not(target_family = "wasm"),
            any(
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux"),
                all(
                    target_endian = "little",
                    target_pointer_width = "64",
                    not(any(
                        target_arch = "mips",
                        target_arch = "mips64",
                        target_os = "dragonfly",
                        target_os = "solaris"
                    ))
                )
            )
        )))]
        let _ = (class, method);
        true
    }
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
impl Compiler {
    /// Creates a new WebAssembly JIT compiler backed by `wasm_jit_host`.
    #[cfg(target_family = "wasm")]
    #[must_use]
    pub fn with_metrics_and_wasm_host(
        batch_compilation: bool,
        interpreted: bool,
        metrics: Arc<ristretto_types::VmMetrics>,
        wasm_jit_host: Option<Arc<dyn ristretto_jit::fast::WasmJitHost>>,
    ) -> Option<Self> {
        let host = wasm_jit_host?;
        let fast_compiler = match ristretto_jit::fast::FastCompiler::with_wasm_host(host) {
            Ok(compiler) => compiler,
            Err(error) => {
                tracing::debug!("Wasm JIT compiler not available: {error:?}");
                return None;
            }
        };
        let fast_compiler_cell = std::sync::OnceLock::new();
        let _ = fast_compiler_cell.set(Some(fast_compiler));
        Some(Self {
            fast_compiler: fast_compiler_cell,
            fast_cache: Arc::new(FastDashMap::default()),
            osr_cache: FastDashMap::default(),
            ic_table_registry: FastDashMap::default(),
            callee_ic_callers: FastDashMap::default(),
            retired_target_map: FastDashMap::default(),
            osr_bci_index: FastDashMap::default(),
            fast_invocations: FastDashMap::default(),
            retired_fast_functions: std::sync::Mutex::new(Vec::new()),
            generation: std::sync::atomic::AtomicUsize::new(0),
            fast_cache_epoch: std::sync::atomic::AtomicU32::new(1),
            fast_cache_has_entries: std::sync::atomic::AtomicBool::new(false),
            non_finalizable_assumed_classes: std::sync::Mutex::new(ahash::AHashSet::default()),
            cha: parking_lot::RwLock::new(cha::ChaRegistry::default()),
            observed_call_receivers: FastDashMap::default(),
            observed_receivers_gen: portable_atomic::AtomicU64::new(0),
            tier2_attempts: FastDashMap::default(),
            tier1_in_flight: CompactGenMap::new(),
            osr_in_flight: CompactSet::new(),
            tier2_in_flight: CompactUsizeSet::new(),
            reprofiled_mega: FastDashMap::default(),
            observed_mega_hits: FastDashMap::default(),
            loop_caller_methods: FastDashMap::default(),
            rebundled_caller_pairs: CompactSet::new(),
            stabilized_mega_callees: CompactUsizeSet::new(),
            reopt_candidate_methods: FastDashMap::default(),
            reopt_poll_ticks: std::sync::atomic::AtomicU32::new(0),
            reopt_poll_active: std::sync::atomic::AtomicBool::new(false),
            shut_down: std::sync::atomic::AtomicBool::new(false),
            deopt_counts: FastDashMap::default(),
            cold_throw_hot_methods: CompactUsizeSet::new(),
            indy_targets: FastDashMap::default(),
            unloadable_ic_refs: FastDashMap::default(),
            unloadable_ic_ref_count: std::sync::atomic::AtomicUsize::new(0),
            string_layout: std::sync::OnceLock::new(),
            integer_layout: std::sync::OnceLock::new(),
            reference_referent_offset: std::sync::OnceLock::new(),
            memory_session_layout: std::sync::OnceLock::new(),
            batch_compilation_enabled: batch_compilation,
            interpreted,
            bootstrapping: std::sync::atomic::AtomicBool::new(false),
            metrics,
            #[cfg(feature = "execution-profile")]
            execution_recorder: Arc::new(crate::execution_profile::Recorder::default()),
        })
    }

    /// Registers a compiled function's `FastIcTable` (and any bundled sub-tables) in the
    /// reverse-edge registry so O(callers) IC patching can reach it directly by table pointer.
    pub(crate) fn register_function_ic_tables(
        &self,
        caller_method_key: usize,
        func: &Arc<ristretto_jit::fast::FastFunction>,
    ) {
        fn register_recursive(
            registry: &FastDashMap<
                usize,
                (usize, std::sync::Weak<ristretto_jit::fast::FastIcTable>),
            >,
            caller_key: usize,
            table: &Arc<ristretto_jit::fast::FastIcTable>,
        ) {
            registry.insert(
                Arc::as_ptr(table) as usize,
                (caller_key, Arc::downgrade(table)),
            );
            for sub in table.bundled_ic_tables() {
                register_recursive(registry, caller_key, sub);
            }
        }
        register_recursive(&self.ic_table_registry, caller_method_key, func.ic_table());
    }

    /// Records a reverse edge `callee_addr -> ic_table` after `ic_table` caches `callee_addr`.
    /// Immediately applies any concurrent replacement/invalidation recorded in `retired_target_map`
    /// so no concurrent `retire_replaced_entry` can be missed.
    pub(crate) fn record_ic_callee_edge(
        &self,
        callee_addr: usize,
        ic_table: &ristretto_jit::fast::FastIcTable,
    ) {
        if callee_addr == 0 {
            return;
        }
        let table_ptr = std::ptr::from_ref(ic_table) as usize;
        {
            let mut callers = self.callee_ic_callers.entry(callee_addr).or_default();
            if !callers.contains(&table_ptr) {
                callers.push(table_ptr);
            }
        }
        if let Some(entry) = self.retired_target_map.get(&callee_addr) {
            match entry.value() {
                Some((new_addr, weak_fn)) => {
                    if let Some(new_fn) = weak_fn.upgrade() {
                        let new_owner: Arc<dyn std::any::Any + Send + Sync> = new_fn;
                        if ic_table.replace_target_addr(callee_addr, *new_addr, &new_owner) {
                            let mut callers = self.callee_ic_callers.entry(*new_addr).or_default();
                            if !callers.contains(&table_ptr) {
                                callers.push(table_ptr);
                            }
                        }
                    } else {
                        ic_table.invalidate_target_addr(callee_addr);
                    }
                }
                None => {
                    ic_table.invalidate_target_addr(callee_addr);
                }
            }
        }
    }

    /// Returns the lazily initialized [`ristretto_jit::fast::FastCompiler`] instance, avoiding
    /// Cranelift host ISA probing during cold VM startup when no method is compiled.
    pub(super) fn fast_compiler(&self) -> Option<&ristretto_jit::fast::FastCompiler> {
        #[cfg(not(target_family = "wasm"))]
        {
            self.fast_compiler
                .get_or_init(|| match ristretto_jit::fast::FastCompiler::new() {
                    Ok(compiler) => Some(compiler),
                    Err(error) => {
                        tracing::debug!("JIT compiler not available: {error:?}");
                        None
                    }
                })
                .as_ref()
        }
        #[cfg(target_family = "wasm")]
        {
            self.fast_compiler.get().and_then(Option::as_ref)
        }
    }

    /// Lazily resolves and caches immutable flat-heap layouts for bootstrap `java/lang/String`
    /// and `java/lang/Integer` (`IntegerCache`) once per VM lifetime (lock-free once cached).
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(super) fn ensure_core_layouts(&self, gc: &ristretto_gc::GarbageCollector) {
        if self.string_layout.get().is_none()
            && let Some(layout) = inliner::resolve_bootstrap_string_layout(&self.cha, gc)
        {
            let _ = self.string_layout.set(layout);
        }
        if self.integer_layout.get().is_none()
            && let Some(layout) = inliner::resolve_bootstrap_integer_layout(&self.cha, gc)
        {
            let _ = self.integer_layout.set(layout);
        }
        if self.reference_referent_offset.get().is_none()
            && let Some(off) = inliner::resolve_bootstrap_reference_referent_offset(&self.cha)
        {
            let _ = self.reference_referent_offset.set(off);
        }
        if self.memory_session_layout.get().is_none()
            && let Some(layout) = inliner::resolve_bootstrap_memory_session_layout(&self.cha)
        {
            let _ = self.memory_session_layout.set(layout);
        }
    }

    /// Records a frozen `ConstantCallSite` constructor target (capturing lambda) for `(method_key, bci)`.
    pub(crate) fn record_indy_construct(
        &self,
        method_key: usize,
        bci: usize,
        target_class: Arc<Class>,
        ctor_method: Arc<Method>,
        type_id: u32,
        alloc_size: u32,
    ) {
        self.indy_targets
            .entry((method_key, bci))
            .or_insert(RecordedIndyTarget::Construct {
                target_class,
                ctor_method,
                type_id,
                alloc_size,
            });
    }

    /// Registers an already-pinned `ClassHeapValue::Unrooted` reference owned by unloadable class
    /// `class_ptr` (`Arc::as_ptr(&Class) as usize`), deduplicated by raw header pointer.
    ///
    /// Does not acquire `reference_processing_lock` (safe to call while holding
    /// `retired_fast_functions`), shades `live_obj` under SATB after publishing, and returns
    /// `live_obj` so the caller can drop it after releasing publication locks.
    pub(crate) fn register_unloadable_ic_chv_pinned(
        &self,
        class_ptr: usize,
        chv: ristretto_classloader::ClassHeapValue,
        live_obj: ristretto_classloader::GcObject,
    ) -> ristretto_classloader::GcObject {
        let hdr = live_obj.header_ptr();
        if class_ptr != 0 && !hdr.is_null() {
            let unrooted = match chv {
                ristretto_classloader::ClassHeapValue::Unrooted { .. } => chv,
                ristretto_classloader::ClassHeapValue::Strong(_) => {
                    ristretto_classloader::ClassHeapValue::unrooted(
                        ristretto_classloader::Value::Object(Some(live_obj.clone())),
                    )
                }
            };
            let mut entry = self.unloadable_ic_refs.entry(class_ptr).or_default();
            if !entry.iter().any(|existing| existing.raw_header() == hdr) {
                entry.push(unrooted);
                self.unloadable_ic_ref_count
                    .fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            drop(entry);
            if let Some(gc) = live_obj.collector().upgrade() {
                gc.shade_flat_header(hdr);
            }
        }
        live_obj
    }

    /// Registers a `ClassHeapValue::Unrooted` reference owned by unloadable class `class_ptr`
    /// (`Arc::as_ptr(&Class) as usize`), deduplicated by raw header pointer.
    ///
    /// Upgrades `chv` under `reference_processing_lock` first to verify liveness, pin across
    /// insertion, and shade under SATB/resurrection so an already-traced unloadable class in an
    /// active Full GC cycle cannot miss the newly registered object.
    ///
    /// Returns `true` if registered (or already present), or `false` if `class_ptr` is zero or the
    /// target object has already been cleared by GC.
    pub(crate) fn register_unloadable_ic_chv(
        &self,
        class_ptr: usize,
        chv: ristretto_classloader::ClassHeapValue,
    ) -> bool {
        if class_ptr == 0 {
            return false;
        }
        let Some(ristretto_classloader::Value::Object(Some(live_obj))) = chv.to_value() else {
            return false;
        };
        if live_obj.header_ptr().is_null() {
            return false;
        }
        let live_obj = self.register_unloadable_ic_chv_pinned(class_ptr, chv, live_obj);
        drop(live_obj);
        true
    }

    /// Registers a heap object owned by unloadable class `class_ptr` (`Arc::as_ptr(&Class) as
    /// usize`) as an unrooted class-traced GC reference (never a global root).
    pub(crate) fn register_unloadable_ic_ref(
        &self,
        class_ptr: usize,
        value: ristretto_classloader::Value,
    ) -> bool {
        if class_ptr == 0 {
            return false;
        }
        let ristretto_classloader::Value::Object(Some(live_obj)) = value else {
            return false;
        };
        if live_obj.header_ptr().is_null() {
            return false;
        }
        let chv = ristretto_classloader::ClassHeapValue::unrooted(
            ristretto_classloader::Value::Object(Some(live_obj.clone())),
        );
        let live_obj = self.register_unloadable_ic_chv_pinned(class_ptr, chv, live_obj);
        drop(live_obj);
        true
    }

    /// Traces all unrooted JIT IC heap references during Young GC (O(1) when empty).
    pub(crate) fn trace_caches_for_young(
        &self,
        visit: &mut dyn FnMut(*mut ristretto_gc::ObjectHeader),
    ) {
        if self
            .unloadable_ic_ref_count
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
        {
            return;
        }
        for entry in &self.unloadable_ic_refs {
            for chv in entry.value() {
                let hdr = chv.raw_header();
                if !hdr.is_null() {
                    visit(hdr);
                }
            }
        }
    }

    /// Traces unrooted JIT IC heap references owned by reachable unloadable class `class_ptr`
    /// during Full GC marking (O(1) when empty).
    pub(crate) fn trace_caches_for_class(
        &self,
        class_ptr: usize,
        visit: &mut dyn FnMut(*mut ristretto_gc::ObjectHeader),
    ) {
        if self
            .unloadable_ic_ref_count
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
        {
            return;
        }
        if let Some(entry) = self.unloadable_ic_refs.get(&class_ptr) {
            for chv in entry.value() {
                let hdr = chv.raw_header();
                if !hdr.is_null() {
                    visit(hdr);
                }
            }
        }
    }

    /// Records a frozen `ConstantCallSite` constant object singleton (stateless lambda) for `(method_key, bci)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "carries indy call-site key, class/type metadata, singleton value, and unrooted owner class"
    )]
    pub(crate) fn record_indy_constant_object(
        &self,
        method_key: usize,
        bci: usize,
        target_class: Arc<Class>,
        type_id: u32,
        object: ristretto_classloader::GcObject,
        encoded: u64,
        unrooted: bool,
        owner_class_ptr: usize,
    ) {
        let chv = ristretto_classloader::ClassHeapValue::from_value(
            unrooted,
            ristretto_classloader::Value::Object(Some(object)),
        );
        if unrooted && !self.register_unloadable_ic_chv(owner_class_ptr, chv.clone()) {
            return;
        }
        self.indy_targets
            .entry((method_key, bci))
            .or_insert(RecordedIndyTarget::ConstantObject {
                target_class,
                type_id,
                object: chv,
                encoded,
            });
    }

    /// Records a frozen `ConstantCallSite` direct method or compiled `MethodHandle`/`LambdaForm`
    /// thunk for `(method_key, bci)` so Tier-2 can inline it directly into callers.
    pub(crate) fn record_indy_direct_call(
        &self,
        method_key: usize,
        bci: usize,
        target_owner: Arc<crate::fast_jit::CompiledClassOwner>,
        target_method: Arc<Method>,
        has_receiver_null_check: bool,
    ) {
        self.indy_targets
            .entry((method_key, bci))
            .or_insert(RecordedIndyTarget::DirectCall {
                target_owner,
                target_method,
                has_receiver_null_check,
            });
    }

    /// Looks up a previously resolved frozen `ConstantCallSite` target for `(method_key, bci)`.
    pub(super) fn lookup_indy_target(
        &self,
        method_key: usize,
        bci: usize,
    ) -> Option<RecordedIndyTarget> {
        self.indy_targets
            .get(&(method_key, bci))
            .map(|r| r.value().clone())
    }

    /// Evicts all compiled functions and resets every `CallIc` table so class redefinition,
    /// class retransformation, or native-method prefix updates take effect immediately even for
    /// callers that were previously compiled or statically inlined.
    pub(crate) fn invalidate_all(&self) {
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
        self.callee_ic_callers.clear();
        self.retired_target_map.clear();
        self.osr_bci_index.clear();
        self.fast_invocations.clear();
        self.tier2_attempts.clear();
        self.tier1_in_flight.clear();
        self.osr_in_flight.clear();
        self.tier2_in_flight.clear();
        self.reprofiled_mega.clear();
        self.observed_mega_hits.clear();
        self.loop_caller_methods.clear();
        self.rebundled_caller_pairs.clear();
        self.stabilized_mega_callees.clear();
        self.reopt_candidate_methods.clear();
        self.indy_targets.clear();
        self.bump_fast_cache_epoch();
        self.non_finalizable_assumed_classes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.cha.write().clear_assumptions();
        drop(retired);
    }

    /// Evicts compiled functions and resets inline caches referencing unloaded classes or
    /// `TypeTable` IDs before those `type_id`s are recycled.
    #[expect(
        clippy::too_many_lines,
        reason = "evicts compiled functions, OSR entries, profiles, indy_targets, mh_thunk_cache, and CHA tables for unloaded classes"
    )]
    pub(crate) fn on_classes_unloaded(
        &self,
        unloaded_class_ptrs: &ahash::AHashSet<usize>,
        unloaded_type_ids: &ahash::AHashSet<u32>,
    ) {
        let mut retired = self
            .retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);

        let mut dropped_methods: ahash::AHashSet<usize> = ahash::AHashSet::default();
        let mut evicted_addrs: Vec<usize> = Vec::new();

        retired.retain(|(mkey, decl_ptr, inlined, func)| {
            let belongs_to_unloaded = unloaded_class_ptrs.contains(decl_ptr)
                || inlined.iter().any(|p| unloaded_class_ptrs.contains(p));
            if belongs_to_unloaded {
                dropped_methods.insert(*mkey);
                evicted_addrs.push(func.entry_point_addr());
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
            &mut evicted_addrs,
            unloaded_class_ptrs,
            unloaded_type_ids,
            |&k| k,
        );
        if !evict_drop.is_empty() {
            self.bump_fast_cache_epoch();
        }
        for key in evict_drop {
            dropped_methods.insert(key);
            self.tier2_attempts.remove(&key);
            self.reprofiled_mega.remove(&key);
            self.reopt_candidate_methods.remove(&key);
        }
        let evicted_osr = evict_cache_for_unloaded(
            &self.osr_cache,
            &mut retired,
            &mut evicted_addrs,
            unloaded_class_ptrs,
            unloaded_type_ids,
            |k| k.0,
        );
        for (method_ptr, osr_bci, _) in evicted_osr {
            dropped_methods.insert(method_ptr);
            self.osr_bci_index.remove(&(method_ptr, osr_bci));
        }
        for &old_addr in &evicted_addrs {
            self.retired_target_map.insert(old_addr, None);
        }
        self.fast_invocations.retain(|method_ptr, entry| {
            let keep = !unloaded_class_ptrs.contains(&entry.declaring_class_ptr);
            if !keep {
                dropped_methods.insert(*method_ptr);
            }
            keep
        });
        self.loop_caller_methods.retain(|method_ptr, (cls_w, _)| {
            let keep = !dropped_methods.contains(method_ptr)
                && cls_w
                    .upgrade()
                    .is_some_and(|c| !unloaded_class_ptrs.contains(&(Arc::as_ptr(&c) as usize)));
            if !keep {
                dropped_methods.insert(*method_ptr);
            }
            keep
        });
        self.observed_call_receivers.retain(|(method_ptr, _), rec| {
            !dropped_methods.contains(method_ptr)
                && !rec
                    .tids
                    .get(..usize::from(rec.len))
                    .unwrap_or(&[])
                    .iter()
                    .any(|tid| unloaded_type_ids.contains(tid))
        });
        self.observed_mega_hits.retain(|(method_ptr, _), hits| {
            if dropped_methods.contains(method_ptr) {
                return false;
            }
            hits.retain(|tid, _| !unloaded_type_ids.contains(tid));
            !hits.is_empty()
        });
        self.rebundled_caller_pairs
            .retain(|&(caller_key, callee_key)| {
                !dropped_methods.contains(&caller_key) && !dropped_methods.contains(&callee_key)
            });
        self.stabilized_mega_callees
            .retain(|method_ptr| !dropped_methods.contains(method_ptr));
        self.deopt_counts.retain(|method_ptr, (decl_ptr, _)| {
            !unloaded_class_ptrs.contains(decl_ptr) && !dropped_methods.contains(method_ptr)
        });
        self.cold_throw_hot_methods
            .retain(|method_ptr| !dropped_methods.contains(method_ptr));
        self.indy_targets.retain(|(method_ptr, _), target| {
            if dropped_methods.contains(method_ptr) {
                return false;
            }
            match target {
                RecordedIndyTarget::Construct {
                    target_class,
                    type_id,
                    ..
                }
                | RecordedIndyTarget::ConstantObject {
                    target_class,
                    type_id,
                    ..
                } => {
                    !unloaded_class_ptrs.contains(&(Arc::as_ptr(target_class) as usize))
                        && !unloaded_type_ids.contains(type_id)
                }
                RecordedIndyTarget::DirectCall { target_owner, .. } => {
                    if unloaded_class_ptrs.contains(&(Arc::as_ptr(&target_owner.class) as usize)) {
                        return false;
                    }
                    if let Some(thunk) = &target_owner.mh_thunk {
                        !thunk
                            .referenced_classes
                            .iter()
                            .any(|c| unloaded_class_ptrs.contains(&(Arc::as_ptr(c) as usize)))
                    } else {
                        true
                    }
                }
            }
        });
        self.non_finalizable_assumed_classes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|ptr| !unloaded_class_ptrs.contains(ptr));
        if self
            .unloadable_ic_ref_count
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
        {
            let mut removed = 0usize;
            for &class_ptr in unloaded_class_ptrs {
                if let Some((_, vec)) = self.unloadable_ic_refs.remove(&class_ptr) {
                    removed += vec.len();
                }
            }
            if removed > 0 {
                self.unloadable_ic_ref_count
                    .fetch_sub(removed, std::sync::atomic::Ordering::Release);
            }
        }
        self.cha
            .write()
            .on_classes_unloaded(unloaded_class_ptrs, &dropped_methods);
        drop(retired);
        self.invalidate_evicted_target_addrs(&evicted_addrs);
    }

    /// Invalidates all live inline-cache sites pointing at any evicted entry point in
    /// `evicted_addrs` via the reverse caller index `callee_ic_callers` (plus a bounded scan of
    /// `osr_cache`), eliminating O(|evicted| × |all compiled functions|) scans across `fast_cache`
    /// and `retired_fast_functions`.
    fn invalidate_evicted_target_addrs(&self, evicted_addrs: &[usize]) {
        if evicted_addrs.is_empty() {
            return;
        }
        let mut unique_addrs = ahash::AHashSet::with_capacity(evicted_addrs.len());
        for &old_addr in evicted_addrs {
            if old_addr == 0 || !unique_addrs.insert(old_addr) {
                continue;
            }
            self.retired_target_map.insert(old_addr, None);
            if let Some((_, caller_tables)) = self.callee_ic_callers.remove(&old_addr) {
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
        if !self.osr_cache.is_empty() {
            for entry in &self.osr_cache {
                if let Some(func) = &entry.value().function {
                    let table = func.ic_table();
                    for &old_addr in &unique_addrs {
                        table.invalidate_target_addr(old_addr);
                    }
                }
            }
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
    pub(crate) fn can_elide_object_init(&self, vm: &crate::VM, caller_class: &Arc<Class>) -> bool {
        self.can_elide_object_init_with_flag(
            ristretto_types::VM::finalization_enabled(vm),
            caller_class,
        )
    }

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
        let has_finalizer = caller_class.has_finalizer_fast().unwrap_or_else(|| {
            caller_class
                .instance_layout()
                .map_or(true, |layout| layout.has_finalizer)
        });
        if has_finalizer {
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
    pub(crate) fn on_finalizable_class_linked(&self, class: &Arc<Class>) {
        if self.interpreted {
            return;
        }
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

    /// Records a newly linked class in the Class Hierarchy Analysis (CHA) registry and invalidates
    /// compiled code + inline caches if any ancestor class or interface was currently assumed to
    /// have a unique CHA implementation.
    pub(crate) fn on_class_linked(&self, class: &Arc<Class>) -> bool {
        if self.interpreted {
            return false;
        }
        let affected = self.cha.write().record_linked(class);
        if !affected.is_empty() {
            self.invalidate_cha_dependents(&affected);
            return true;
        }
        false
    }

    /// Evicts and resets `CallIc`s ONLY for compiled methods that depended on a newly invalidated
    /// CHA superclass/interface (zero collateral invalidation of unrelated compiled methods!).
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
        let mut evicted_fast = false;
        for &key in method_keys {
            self.tier2_attempts.remove(&key);
            self.reprofiled_mega.remove(&key);
            self.reopt_candidate_methods.remove(&key);
            self.fast_invocations.remove(&key);
            if let Some((_, entry)) = self.fast_cache.remove(&key) {
                evicted_fast = true;
                if let Some(func) = entry.function {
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
        }
        if evicted_fast {
            self.bump_fast_cache_epoch();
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
            self.osr_bci_index.remove(&(k.0, k.1));
            self.osr_cache.remove(&k);
        }
        for &old_addr in &evicted_addrs {
            self.retired_target_map.insert(old_addr, None);
        }
        drop(retired);
        self.invalidate_evicted_target_addrs(&evicted_addrs);
    }

    /// Queries the VM's CHA registry for a linked class matching `name` and `predicate`.
    pub(crate) fn find_linked_class(
        &self,
        name: &str,
        predicate: impl Fn(&Class) -> bool,
    ) -> Option<Arc<Class>> {
        self.cha.read().find_linked_class(name, predicate)
    }

    /// Queries CHA for a unique concrete `invokevirtual` target across `base` and all linked
    /// subclasses, registering `dependent_method_key` (and `compile_id`) atomically under the CHA lock.
    pub(crate) fn cha_single_virtual_target(
        &self,
        base: &Arc<Class>,
        resolved: &ristretto_classloader::ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
    ) -> Option<ristretto_classloader::ResolvedMethod> {
        cha::query_single_target(
            &self.cha,
            base,
            resolved,
            dependent_method_key,
            compile_id,
            false,
        )
    }

    /// Queries CHA for a unique concrete public `invokeinterface` target across all linked
    /// implementors of `iface`, registering `dependent_method_key` (and `compile_id`) atomically
    /// under the CHA lock.
    pub(crate) fn cha_single_interface_target(
        &self,
        iface: &Arc<Class>,
        resolved: &ristretto_classloader::ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
    ) -> Option<ristretto_classloader::ResolvedMethod> {
        cha::query_single_target(
            &self.cha,
            iface,
            resolved,
            dependent_method_key,
            compile_id,
            true,
        )
    }

    /// Queries CHA for a dominant concrete `invokevirtual` target across `base` and all linked
    /// subclasses, returning `(dominant_method, excluded_subclasses)` and atomically recording a
    /// method-precise CHA dependency on `base` expecting `dominant_method` when `accept` returns
    /// `true`.
    pub(crate) fn cha_dominant_virtual_target(
        &self,
        base: &Arc<Class>,
        resolved: &ristretto_classloader::ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
        accept: impl Fn(&ristretto_classloader::ResolvedMethod, usize) -> bool,
    ) -> Option<(ristretto_classloader::ResolvedMethod, Vec<Arc<Class>>)> {
        cha::query_dominant_target(
            &self.cha,
            base,
            resolved,
            dependent_method_key,
            compile_id,
            false,
            accept,
        )
    }

    /// Queries CHA for a dominant concrete public `invokeinterface` target across all linked
    /// implementors of `iface`, returning `(dominant_method, excluded_implementors)` and
    /// atomically recording a method-precise CHA dependency on `iface` expecting `dominant_method`
    /// when `accept` returns `true`.
    pub(crate) fn cha_dominant_interface_target(
        &self,
        iface: &Arc<Class>,
        resolved: &ristretto_classloader::ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
        accept: impl Fn(&ristretto_classloader::ResolvedMethod, usize) -> bool,
    ) -> Option<(ristretto_classloader::ResolvedMethod, Vec<Arc<Class>>)> {
        cha::query_dominant_target(
            &self.cha,
            iface,
            resolved,
            dependent_method_key,
            compile_id,
            true,
            accept,
        )
    }

    /// Signals VM teardown so background Tier-2 workers discard pending jobs and exit cleanly
    /// without retaining an `Arc<VM>`.
    pub(crate) fn shutdown(&self) {
        self.shut_down
            .store(true, std::sync::atomic::Ordering::Release);
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        #[cfg(not(target_family = "wasm"))]
        {
            let worker = {
                let mut slot = self
                    .tier2_tx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.take()
            };
            if let Some((channel, handles)) = worker {
                {
                    let mut q = channel
                        .queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    q.closed = true;
                    q.high.clear();
                    q.low.clear();
                }
                channel.cvar.notify_all();
                let current = std::thread::current().id();
                for handle in handles {
                    if handle.thread().id() != current {
                        let _ = handle.join();
                    }
                }
            }
        }
    }

    /// Releases compiled function caches and cyclic `FastIcTable::owners` references during
    /// `VM::drop` once all background workers have joined and no thread can execute JIT code.
    pub(crate) fn release_for_drop(&self) {
        self.fast_cache.clear();
        #[cfg(not(target_family = "wasm"))]
        self.jni_trampoline_keys.clear();
        self.osr_cache.clear();
        self.ic_table_registry.clear();
        self.callee_ic_callers.clear();
        self.retired_target_map.clear();
        self.osr_bci_index.clear();
        self.indy_targets.clear();
        self.unloadable_ic_refs.clear();
        self.unloadable_ic_ref_count
            .store(0, std::sync::atomic::Ordering::Release);
        self.retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        if let Some(Some(fast_compiler)) = self.fast_compiler.get() {
            fast_compiler.release_all_ic_owners();
        }
    }

    /// Advances the 30-bit non-zero `fast_cache` epoch so Register-VM call sites refresh their
    /// cached compilation state.
    #[inline]
    pub(super) fn bump_fast_cache_epoch(&self) {
        let next = self
            .fast_cache_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Release)
            .wrapping_add(1);
        if (next & FAST_CACHE_EPOCH_MASK) == 0 {
            self.fast_cache_epoch
                .fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    /// Returns the current non-zero 30-bit `fast_cache` mutation epoch.
    #[inline]
    #[must_use]
    pub(crate) fn fast_cache_epoch(&self) -> u32 {
        let raw = self
            .fast_cache_epoch
            .load(std::sync::atomic::Ordering::Acquire)
            & FAST_CACHE_EPOCH_MASK;
        if raw == 0 { 1 } else { raw }
    }

    /// Returns `true` if any entry has ever been inserted into `fast_cache` (monotonic latch).
    #[inline]
    #[must_use]
    pub(crate) fn has_fast_cache_entries(&self) -> bool {
        self.fast_cache_has_entries
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Returns `true` if `method` already has a compiled `FastFunction` in `fast_cache`.
    #[inline]
    #[must_use]
    pub(crate) fn is_fast_compiled_entry(&self, method: &Arc<Method>) -> bool {
        self.has_fast_cache_entries()
            && self
                .fast_cache
                .get(&cache_key(method))
                .is_some_and(|entry| entry.function.is_some())
    }

    /// Returns `true` if `method` is currently queued or compiling on the background Tier-1 thread.
    #[inline]
    pub(crate) fn is_tier1_in_flight(&self, method: &Arc<Method>) -> bool {
        self.tier1_in_flight.contains(cache_key(method))
    }

    /// Returns the cached compiled fast-JIT function for `method`, if it has already been compiled.
    pub(crate) fn lookup_fast_compiled(
        &self,
        method: &Arc<Method>,
    ) -> Option<Arc<ristretto_jit::fast::FastFunction>> {
        if !self.has_fast_cache_entries() {
            return None;
        }
        let key = cache_key(method);
        let entry = self.fast_cache.get(&key)?;
        entry.function.clone()
    }

    /// Returns `true` if `method` is permanently ineligible for fast JIT compilation (interpreted
    /// mode, native/abstract, daemon-blocking, or already cached as rejected).
    pub(crate) fn is_fast_rejected(&self, class: &Class, method: &Arc<Method>) -> bool {
        if self.interpreted
            || method.is_native()
            || method.is_abstract()
            || is_daemon_blocking_method(class, method)
        {
            return true;
        }
        if !self.has_fast_cache_entries() {
            return false;
        }
        let key = cache_key(method);
        self.fast_cache
            .get(&key)
            .is_some_and(|entry| entry.function.is_none())
    }

    /// Performs a single `fast_cache` probe without cloning `Arc<FastFunction>`.
    #[inline]
    pub(crate) fn fast_cache_state(&self, class: &Class, method: &Arc<Method>) -> FastCacheState {
        if self.interpreted
            || method.is_native()
            || method.is_abstract()
            || is_daemon_blocking_method(class, method)
        {
            return FastCacheState::Rejected;
        }
        if !self.has_fast_cache_entries() {
            return FastCacheState::Missing;
        }
        let key = cache_key(method);
        match self.fast_cache.get(&key) {
            Some(entry) if entry.function.is_some() => FastCacheState::Compiled,
            Some(_) => FastCacheState::Rejected,
            None => FastCacheState::Missing,
        }
    }

    #[cfg(test)]
    pub(crate) fn retired_fast_functions_len(&self) -> usize {
        self.retired_fast_functions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
)))]
#[expect(
    clippy::unused_self,
    reason = "no-op on targets without FastCompiler JIT"
)]
impl Compiler {
    /// Evicts all compiled functions and resets every `CallIc` table.
    pub(crate) fn invalidate_all(&self) {}

    /// Evicts compiled functions and resets inline caches referencing unloaded classes.
    pub(crate) fn on_classes_unloaded(
        &self,
        unloaded_class_ptrs: &ahash::AHashSet<usize>,
        unloaded_type_ids: &ahash::AHashSet<u32>,
    ) {
        let _ = (unloaded_class_ptrs, unloaded_type_ids);
    }

    /// Notifies the JIT compiler that a class declaring a `finalize()V` override was just linked.
    pub(crate) fn on_finalizable_class_linked(&self, class: &Arc<Class>) {
        let _ = class;
    }

    /// Records a newly linked class in the Class Hierarchy Analysis (CHA) registry.
    pub(crate) fn on_class_linked(&self, class: &Arc<Class>) -> bool {
        let _ = class;
        false
    }

    /// Signals VM teardown so background Tier-2 workers discard pending jobs and exit cleanly.
    pub(crate) fn shutdown(&self) {}

    /// Releases compiled function caches and cyclic IC owners during `VM::drop`.
    pub(crate) fn release_for_drop(&self) {}

    /// Traces unrooted JIT IC heap references during Young GC (no-op without `FastCompiler`).
    pub(crate) fn trace_caches_for_young(
        &self,
        _visit: &mut dyn FnMut(*mut ristretto_gc::ObjectHeader),
    ) {
    }

    /// Traces unrooted JIT IC heap references for a reachable class during Full GC (no-op).
    pub(crate) fn trace_caches_for_class(
        &self,
        _class_ptr: usize,
        _visit: &mut dyn FnMut(*mut ristretto_gc::ObjectHeader),
    ) {
    }

    #[cfg(test)]
    pub(crate) fn retired_fast_functions_len(&self) -> usize {
        0
    }
}
