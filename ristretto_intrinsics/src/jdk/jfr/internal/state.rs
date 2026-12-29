//! Shared per-VM Java Flight Recorder (`jdk.jfr.internal.JVM`) runtime state.
//!
//! Stored inside `vm.resource_manager()` via [`JfrState::for_vm`], so zero extra fields are
//! required on `ristretto_vm::VM`.

use crate::jdk::jfr::internal::metadata::MetadataSchema;
use portable_atomic::{AtomicU64, Ordering};
use ristretto_classloader::{Class, Value};
use ristretto_types::Error::InternalError;
use ristretto_types::{Result, VM};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::time::{SystemTime, UNIX_EPOCH};

/// Nanosecond tick frequency reported by `JVM.getTicksFrequency()` and chunk headers.
pub const TICKS_PER_SECOND: i64 = 1_000_000_000;

/// Maximum JFR event size enforced by `EventWriter` (`(1 << 28) - 1`).
pub const MAX_EVENT_SIZE: usize = 268_435_455;

/// Default per-thread native event buffer size (bytes).
pub const DEFAULT_THREAD_BUFFER_SIZE: usize = 8192;

/// First dynamically assigned trace ID for `JVM.getClassId(Class)` / `JVM.getTypeId(Class)`.
/// Strictly greater than `RESERVED_CLASS_ID_LIMIT` (`400` on JDK 8/11, `500` on JDK 17/21/25).
pub const FIRST_CLASS_TRACE_ID: i64 = 501;

/// Per-event native recording configuration set by `JVM.setEnabled`, `setThreshold`, etc.
#[derive(Clone, Debug, Default)]
pub struct EventSettings {
    pub enabled: bool,
    pub stack_trace_enabled: bool,
    pub threshold_ticks: i64,
    pub cutoff_ticks: i64,
    pub throttle_sample_size: i64,
    pub throttle_period_ms: i64,
    pub sampling_period_ms: i64,
    pub miscellaneous: i64,
}

/// Per-thread native event buffer and cached Java `EventWriter` object.
#[derive(Debug)]
pub struct ThreadEventBuffer {
    /// Address of the native byte buffer allocated in `VM::native_memory()`.
    pub buffer_addr: i64,
    /// Capacity of the native byte buffer in bytes.
    pub capacity: usize,
    /// Last position committed by `EventWriter` (JDK 21/25 `JVM.commit(nextPosition)`).
    pub committed_pos: i64,
    /// Last position drained from the native buffer into the global event stream (JDK 8/11/17).
    pub drained_pos: i64,
    /// 8-byte native slot holding `startPosition` updated by JDK 8/11/17 `EventWriter.endEvent`.
    pub start_pos_slot_addr: Option<i64>,
    /// GC-rooted Java `EventWriter` instance cached for `JVM.getEventWriter()`.
    pub writer_object: Value,
    /// Java `Thread.tid` associated with this buffer.
    pub java_tid: i64,
}

/// Constant-pool entry for `jdk.types.ThreadGroup`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThreadGroupEntry {
    pub parent_id: i64,
    pub name: String,
}

/// Constant-pool entry for `java.lang.Thread`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadEntry {
    pub os_name: String,
    pub os_thread_id: i64,
    pub java_name: String,
    pub java_thread_id: i64,
    pub group_id: i64,
    pub is_virtual: bool,
}

/// Constant-pool entry for `jdk.types.ClassLoader`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClassLoaderEntry {
    pub type_class_id: i64,
    pub name_symbol_id: i64,
}

/// Constant-pool entry for `jdk.types.Module`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[expect(
    clippy::struct_field_names,
    reason = "field names explicitly distinguish JFR symbol vs classloader pool IDs"
)]
pub struct ModuleEntry {
    pub name_symbol_id: i64,
    pub version_symbol_id: i64,
    pub location_symbol_id: i64,
    pub class_loader_id: i64,
}

/// Constant-pool entry for `jdk.types.Package`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PackageEntry {
    pub name_symbol_id: i64,
    pub module_id: i64,
    pub exported: bool,
}

/// Constant-pool entry for `java.lang.Class`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassEntry {
    pub class_loader_id: i64,
    pub name_symbol_id: i64,
    pub package_id: i64,
    pub modifiers: i32,
    pub hidden: bool,
}

/// Constant-pool entry for `jdk.types.Method`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MethodEntry {
    pub type_class_id: i64,
    pub name_symbol_id: i64,
    pub descriptor_symbol_id: i64,
    pub modifiers: i32,
    pub hidden: bool,
}

/// Single frame inside a `jdk.types.StackTrace` constant-pool entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StackFrameEntry {
    pub method_id: i64,
    pub line_number: i32,
    pub bytecode_index: i32,
    pub frame_type_id: i64,
}

/// Constant-pool entry for `jdk.types.StackTrace`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StackTraceEntry {
    pub truncated: bool,
    pub frames: Vec<StackFrameEntry>,
}

/// JDK 25 method trace filter rule recorded via `JVM.setMethodTraceFilters`.
#[derive(Clone, Debug)]
pub struct MethodTraceFilter {
    pub class_name: String,
    pub method_name: String,
    pub annotation_name: String,
    pub modification: i32,
}

/// All constant pools serialized into JFR Checkpoint (`id=1`) events.
#[derive(Debug)]
pub struct ConstantPools {
    pub strings: BTreeMap<i64, String>,
    pub symbols: BTreeMap<i64, String>,
    symbol_to_id: HashMap<String, i64>,
    next_symbol_id: i64,

    pub thread_groups: BTreeMap<i64, ThreadGroupEntry>,
    thread_group_to_id: HashMap<ThreadGroupEntry, i64>,
    next_thread_group_id: i64,

    pub threads: BTreeMap<i64, ThreadEntry>,

    pub class_loaders: BTreeMap<i64, ClassLoaderEntry>,
    class_loader_to_id: HashMap<ClassLoaderEntry, i64>,
    next_class_loader_id: i64,

    pub modules: BTreeMap<i64, ModuleEntry>,
    module_to_id: HashMap<ModuleEntry, i64>,
    next_module_id: i64,

    pub packages: BTreeMap<i64, PackageEntry>,
    package_to_id: HashMap<PackageEntry, i64>,
    next_package_id: i64,

    pub classes: BTreeMap<i64, ClassEntry>,

    pub methods: BTreeMap<i64, MethodEntry>,
    method_to_id: HashMap<MethodEntry, i64>,
    next_method_id: i64,

    pub frame_types: BTreeMap<i64, &'static str>,

    pub stack_traces: BTreeMap<i64, StackTraceEntry>,
    stack_trace_to_id: HashMap<StackTraceEntry, i64>,
    next_stack_trace_id: i64,
}

impl Default for ConstantPools {
    fn default() -> Self {
        let mut frame_types = BTreeMap::new();
        frame_types.insert(1, "Interpreted");
        frame_types.insert(2, "JIT compiled");
        frame_types.insert(3, "Inlined");
        frame_types.insert(4, "Native");

        Self {
            strings: BTreeMap::new(),
            symbols: BTreeMap::new(),
            symbol_to_id: HashMap::new(),
            next_symbol_id: 1,
            thread_groups: BTreeMap::new(),
            thread_group_to_id: HashMap::new(),
            next_thread_group_id: 1,
            threads: BTreeMap::new(),
            class_loaders: BTreeMap::new(),
            class_loader_to_id: HashMap::new(),
            next_class_loader_id: 1,
            modules: BTreeMap::new(),
            module_to_id: HashMap::new(),
            next_module_id: 1,
            packages: BTreeMap::new(),
            package_to_id: HashMap::new(),
            next_package_id: 1,
            classes: BTreeMap::new(),
            methods: BTreeMap::new(),
            method_to_id: HashMap::new(),
            next_method_id: 1,
            frame_types,
            stack_traces: BTreeMap::new(),
            stack_trace_to_id: HashMap::new(),
            next_stack_trace_id: 1,
        }
    }
}

impl ConstantPools {
    /// Interns a symbol string in `jdk.types.Symbol` and returns its positive ID.
    pub fn intern_symbol(&mut self, value: &str) -> i64 {
        if let Some(&id) = self.symbol_to_id.get(value) {
            return id;
        }
        let id = self.next_symbol_id;
        self.next_symbol_id += 1;
        let owned = value.to_string();
        self.symbol_to_id.insert(owned.clone(), id);
        self.symbols.insert(id, owned);
        id
    }

    /// Interns a thread group entry and returns its positive ID.
    pub fn intern_thread_group(&mut self, parent_id: i64, name: String) -> i64 {
        let entry = ThreadGroupEntry { parent_id, name };
        if let Some(&id) = self.thread_group_to_id.get(&entry) {
            return id;
        }
        let id = self.next_thread_group_id;
        self.next_thread_group_id += 1;
        self.thread_group_to_id.insert(entry.clone(), id);
        self.thread_groups.insert(id, entry);
        id
    }

    /// Interns a class loader entry and returns its positive ID.
    pub fn intern_class_loader(&mut self, type_class_id: i64, name: &str) -> i64 {
        let name_symbol_id = if name.is_empty() {
            0
        } else {
            self.intern_symbol(name)
        };
        let entry = ClassLoaderEntry {
            type_class_id,
            name_symbol_id,
        };
        if let Some(&id) = self.class_loader_to_id.get(&entry) {
            return id;
        }
        let id = self.next_class_loader_id;
        self.next_class_loader_id += 1;
        self.class_loader_to_id.insert(entry.clone(), id);
        self.class_loaders.insert(id, entry);
        id
    }

    /// Interns a module entry and returns its positive ID.
    pub fn intern_module(
        &mut self,
        name: &str,
        version: Option<&str>,
        location: Option<&str>,
        class_loader_id: i64,
    ) -> i64 {
        let name_symbol_id = self.intern_symbol(name);
        let version_symbol_id = version.map_or(0, |v| self.intern_symbol(v));
        let location_symbol_id = location.map_or(0, |l| self.intern_symbol(l));
        let entry = ModuleEntry {
            name_symbol_id,
            version_symbol_id,
            location_symbol_id,
            class_loader_id,
        };
        if let Some(&id) = self.module_to_id.get(&entry) {
            return id;
        }
        let id = self.next_module_id;
        self.next_module_id += 1;
        self.module_to_id.insert(entry.clone(), id);
        self.modules.insert(id, entry);
        id
    }

    /// Interns a package entry and returns its positive ID.
    pub fn intern_package(&mut self, name: &str, module_id: i64, exported: bool) -> i64 {
        let name_symbol_id = self.intern_symbol(name);
        let entry = PackageEntry {
            name_symbol_id,
            module_id,
            exported,
        };
        if let Some(&id) = self.package_to_id.get(&entry) {
            return id;
        }
        let id = self.next_package_id;
        self.next_package_id += 1;
        self.package_to_id.insert(entry.clone(), id);
        self.packages.insert(id, entry);
        id
    }

    /// Interns a method entry and returns its positive ID.
    pub fn intern_method(
        &mut self,
        type_class_id: i64,
        name: &str,
        descriptor: &str,
        modifiers: i32,
        hidden: bool,
    ) -> i64 {
        let name_symbol_id = self.intern_symbol(name);
        let descriptor_symbol_id = self.intern_symbol(descriptor);
        let entry = MethodEntry {
            type_class_id,
            name_symbol_id,
            descriptor_symbol_id,
            modifiers,
            hidden,
        };
        if let Some(&id) = self.method_to_id.get(&entry) {
            return id;
        }
        let id = self.next_method_id;
        self.next_method_id += 1;
        self.method_to_id.insert(entry.clone(), id);
        self.methods.insert(id, entry);
        id
    }

    /// Interns a stack trace entry and returns its positive ID.
    pub fn intern_stack_trace(&mut self, entry: StackTraceEntry) -> i64 {
        if let Some(&id) = self.stack_trace_to_id.get(&entry) {
            return id;
        }
        let id = self.next_stack_trace_id;
        self.next_stack_trace_id += 1;
        self.stack_trace_to_id.insert(entry.clone(), id);
        self.stack_traces.insert(id, entry);
        id
    }
}

/// Active chunk file and event buffer state.
#[derive(Debug, Default)]
pub struct ChunkState {
    /// Current disk output file path (None when recording in memory or idle).
    pub output_path: Option<String>,
    /// Open disk file handle for the current chunk.
    #[cfg(not(target_family = "wasm"))]
    pub file: Option<std::fs::File>,
    /// Current total byte size written to the active chunk file (`>= 68` once header written).
    pub file_size: u64,
    /// Offset of the latest Checkpoint (`id=1`) written in the active chunk (`0` if none yet).
    pub last_cp_offset: u64,
    /// Offset of the latest Metadata (`id=0`) written in the active chunk (`0` if none yet).
    pub last_metadata_offset: u64,
    /// Streaming generation counter (`1..=127`) stored in header byte 64 while chunk is open.
    pub file_state_gen: u8,
    /// Pending committed event bytes awaiting flush to disk (or held in memory when `toDisk=false`).
    pub pending_events: Vec<u8>,
}

/// Monotonic per-process JFR VM sequence counter so multiple embedded VMs inside the same OS
/// process receive distinct repository directory suffixes under JDK 25's `Files.createDirectories`.
static NEXT_JFR_VM_SEQ: AtomicU64 = AtomicU64::new(0);

/// Inner mutable JFR state protected by a `Mutex`.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JFR state mirrors independent native JVM boolean flags (created, recording, final_chunk, etc.)"
)]
pub struct JfrInner {
    pub pid_string: String,
    pub created: bool,
    pub recording: bool,
    pub final_chunk: bool,
    pub compressed_integers: bool,
    pub force_instrumentation: bool,
    pub sample_threads: bool,
    pub epoch: u8,
    pub epoch_address: Option<i64>,

    #[cfg(not(target_family = "wasm"))]
    pub start_instant: Instant,
    pub chunk_start_nanos: i64,
    pub chunk_start_ticks: i64,

    pub stack_depth: i32,
    pub global_buffer_count: i64,
    pub global_buffer_size: i64,
    pub memory_size: i64,
    pub thread_buffer_size: usize,
    pub file_notification_delta: i64,
    pub repository_location: Option<String>,
    pub dump_path: String,
    pub cpu_period_nanos: i64,
    pub cpu_rate: f64,

    pub event_settings: HashMap<i64, EventSettings>,
    pub named_type_ids: HashMap<String, i64>,
    pub next_named_type_id: i64,
    pub class_ids: HashMap<usize, (i64, Weak<Class>)>,
    pub next_class_id: i64,
    pub tracked_event_classes: HashMap<usize, Weak<Class>>,
    pub unloaded_event_class_count: i64,

    pub pools: ConstantPools,
    pub thread_buffers: HashMap<u64, ThreadEventBuffer>,
    pub excluded_threads: HashSet<i64>,

    pub stack_filters: HashMap<i64, Vec<(String, String)>>,
    pub next_stack_filter_id: i64,
    pub method_trace_filters: Vec<MethodTraceFilter>,
    pub stale_method_tracer_ids: Vec<i64>,

    pub metadata_bytes: Option<Vec<u8>>,
    pub metadata_schema: MetadataSchema,
    pub metadata_id: i64,
    pub metadata_dirty: bool,

    pub chunk: ChunkState,
}

impl Default for JfrInner {
    fn default() -> Self {
        let mut named_type_ids = HashMap::new();
        // Reserved IDs in 300..499 avoid colliding with metadata.bin event IDs (2..239) on JDK 17+
        // while remaining below RESERVED_CLASS_ID_LIMIT (500).
        named_type_ids.insert("boolean".to_string(), 304);
        named_type_ids.insert("char".to_string(), 305);
        named_type_ids.insert("float".to_string(), 306);
        named_type_ids.insert("double".to_string(), 307);
        named_type_ids.insert("byte".to_string(), 308);
        named_type_ids.insert("short".to_string(), 309);
        named_type_ids.insert("int".to_string(), 310);
        named_type_ids.insert("long".to_string(), 311);
        named_type_ids.insert("java.lang.Class".to_string(), 320);
        named_type_ids.insert("java.lang.String".to_string(), 321);
        named_type_ids.insert("java.lang.Thread".to_string(), 322);
        named_type_ids.insert("jdk.types.StackTrace".to_string(), 323);

        let seq = NEXT_JFR_VM_SEQ.fetch_add(1, Ordering::Relaxed);
        #[cfg(not(target_family = "wasm"))]
        let base_pid = std::process::id();
        #[cfg(target_family = "wasm")]
        let base_pid = 1u32;
        let pid_string = if seq == 0 {
            base_pid.to_string()
        } else {
            format!("{base_pid}_{seq}")
        };

        Self {
            pid_string,
            created: false,
            recording: false,
            final_chunk: false,
            compressed_integers: true,
            force_instrumentation: false,
            sample_threads: true,
            epoch: 0,
            epoch_address: None,
            #[cfg(not(target_family = "wasm"))]
            start_instant: Instant::now(),
            chunk_start_nanos: epoch_nanos_now(),
            chunk_start_ticks: 1,
            stack_depth: 64,
            global_buffer_count: 20,
            global_buffer_size: 524_288,
            memory_size: 10_485_760,
            thread_buffer_size: DEFAULT_THREAD_BUFFER_SIZE,
            file_notification_delta: 0,
            repository_location: None,
            dump_path: ".".to_string(),
            cpu_period_nanos: 0,
            cpu_rate: 0.0,
            event_settings: HashMap::new(),
            named_type_ids,
            next_named_type_id: 330,
            class_ids: HashMap::new(),
            next_class_id: FIRST_CLASS_TRACE_ID,
            tracked_event_classes: HashMap::new(),
            unloaded_event_class_count: 0,
            pools: ConstantPools::default(),
            thread_buffers: HashMap::new(),
            excluded_threads: HashSet::new(),
            stack_filters: HashMap::new(),
            next_stack_filter_id: 1,
            method_trace_filters: Vec::new(),
            stale_method_tracer_ids: Vec::new(),
            metadata_bytes: None,
            metadata_schema: MetadataSchema::default(),
            metadata_id: 0,
            metadata_dirty: false,
            chunk: ChunkState::default(),
        }
    }
}

impl JfrInner {
    /// Returns monotonic nanosecond ticks since JFR state initialization (always `>= 1`).
    #[must_use]
    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::unused_self,
            reason = "native targets measure elapsed time from self.start_instant"
        )
    )]
    pub fn counter_time(&self) -> i64 {
        #[cfg(not(target_family = "wasm"))]
        {
            let nanos = self.start_instant.elapsed().as_nanos();
            i64::try_from(nanos).unwrap_or(i64::MAX).max(1)
        }
        #[cfg(target_family = "wasm")]
        {
            epoch_nanos_now().max(1)
        }
    }

    /// Advances `chunk_start_nanos` strictly monotonically so `RepositoryChunk` start/end times
    /// never invert even within the same clock tick.
    pub fn advance_chunk_start_timestamps(&mut self) {
        let now_nanos = epoch_nanos_now();
        self.chunk_start_nanos = now_nanos.max(self.chunk_start_nanos.saturating_add(1));
        let now_ticks = self.counter_time();
        self.chunk_start_ticks = now_ticks.max(self.chunk_start_ticks.saturating_add(1));
    }

    /// Resolves or allocates a reserved type ID (`300..499`) for `JVM.getTypeId(String)`.
    pub fn get_or_assign_named_type_id(&mut self, name: &str) -> i64 {
        if let Some(&id) = self.named_type_ids.get(name) {
            return id;
        }
        let id = self.next_named_type_id;
        self.next_named_type_id += 1;
        self.named_type_ids.insert(name.to_string(), id);
        id
    }

    /// Resolves or assigns a stable trace ID (`>= 501`) for `class` and registers its metadata
    /// (class loader, module, package, symbol, modifiers, hidden flag) in the constant pools.
    pub fn get_or_assign_class_id(&mut self, class: &Arc<Class>) -> i64 {
        let key = Arc::as_ptr(class) as usize;
        if let Some((id, weak)) = self.class_ids.get(&key)
            && weak.upgrade().is_some_and(|c| Arc::ptr_eq(&c, class))
        {
            return *id;
        }

        let id = self.next_class_id;
        self.next_class_id += 1;
        self.class_ids.insert(key, (id, Arc::downgrade(class)));

        let name_str = class.name();
        let name_symbol_id = self.pools.intern_symbol(name_str);

        let class_loader_name = class
            .class_loader()
            .ok()
            .flatten()
            .map_or_else(|| "bootstrap".to_string(), |cl| cl.name().to_string());
        let class_loader_id = self.pools.intern_class_loader(0, &class_loader_name);

        let module_id = class.module_name().ok().flatten().map_or(0, |m| {
            self.pools.intern_module(&m, None, None, class_loader_id)
        });

        let pkg_name = name_str.rsplit_once('/').map_or("", |(pkg, _)| pkg);
        let package_id = if pkg_name.is_empty() {
            0
        } else {
            self.pools.intern_package(pkg_name, module_id, true)
        };

        let modifiers = i32::from(class.class_file().access_flags.bits());
        let hidden = class.is_hidden();

        self.pools.classes.insert(
            id,
            ClassEntry {
                class_loader_id,
                name_symbol_id,
                package_id,
                modifiers,
                hidden,
            },
        );
        id
    }

    /// Prunes unloaded event classes from `tracked_event_classes`, incrementing
    /// `unloaded_event_class_count` for each expired weak reference.
    pub fn prune_unloaded_event_classes(&mut self) {
        let before = self.tracked_event_classes.len();
        self.tracked_event_classes
            .retain(|_, weak| weak.strong_count() > 0);
        let removed = before.saturating_sub(self.tracked_event_classes.len());
        self.unloaded_event_class_count = self
            .unloaded_event_class_count
            .saturating_add(i64::try_from(removed).unwrap_or(0));
    }

    /// Records a loaded concrete event class for `getAllEventClasses` / `getUnloadedEventClassCount`.
    pub fn track_event_class(&mut self, class: &Arc<Class>) {
        let key = Arc::as_ptr(class) as usize;
        self.tracked_event_classes
            .entry(key)
            .or_insert_with(|| Arc::downgrade(class));
    }
}

/// Shared JFR runtime manager stored in `vm.resource_manager()`.
#[derive(Debug, Default)]
pub struct JfrState {
    inner: Mutex<JfrInner>,
}

impl JfrState {
    /// Retrieves or lazily initializes the VM's [`JfrState`].
    ///
    /// # Errors
    /// Returns an error if the VM's resource manager fails.
    pub fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Acquires the inner JFR state lock.
    ///
    /// # Errors
    /// Returns an error if the mutex is poisoned.
    pub fn lock(&self) -> Result<MutexGuard<'_, JfrInner>> {
        self.inner
            .lock()
            .map_err(|e| InternalError(format!("JFR state lock poisoned: {e}")))
    }
}

/// Returns wall-clock nanoseconds since Unix epoch.
#[must_use]
pub fn epoch_nanos_now() -> i64 {
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_nanos()).ok())
            .unwrap_or(0)
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_constant_pools_deduplication_and_empty_loader() {
        let mut pools = ConstantPools::default();
        let cl_empty1 = pools.intern_class_loader(0, "");
        let cl_empty2 = pools.intern_class_loader(0, "");
        assert_eq!(cl_empty1, cl_empty2);
        assert_eq!(
            pools
                .class_loaders
                .get(&cl_empty1)
                .map(|c| c.name_symbol_id),
            Some(0)
        );

        let cl_named = pools.intern_class_loader(1, "app");
        assert_eq!(cl_named, pools.intern_class_loader(1, "app"));
        let grp = pools.intern_thread_group(0, "main".to_string());
        assert_eq!(grp, pools.intern_thread_group(0, "main".to_string()));
        let m = pools.intern_module("java.base", Some("21"), None, cl_empty1);
        assert_eq!(
            m,
            pools.intern_module("java.base", Some("21"), None, cl_empty1)
        );
        let p = pools.intern_package("java/lang", m, true);
        assert_eq!(p, pools.intern_package("java/lang", m, true));
        let meth = pools.intern_method(501, "run", "()V", 1, false);
        assert_eq!(meth, pools.intern_method(501, "run", "()V", 1, false));
        let trace = StackTraceEntry {
            truncated: false,
            frames: vec![StackFrameEntry {
                method_id: meth,
                line_number: 1,
                bytecode_index: 0,
                frame_type_id: 1,
            }],
        };
        let t1 = pools.intern_stack_trace(trace.clone());
        let t2 = pools.intern_stack_trace(trace);
        assert_eq!(t1, t2);
    }
}
