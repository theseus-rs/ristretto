//! Per-VM management state stored in [`ristretto_types::ResourceManager`].

use ristretto_classloader::Value;
use ristretto_gc::sync::{Mutex, RwLock};
use ristretto_types::{Result, VM};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Name of the primary heap memory pool exposed through `MemoryPoolMXBean`.
pub(crate) const HEAP_POOL_NAME: &str = "Ristretto Heap";
/// Name of the non-heap class metadata memory pool exposed through `MemoryPoolMXBean`.
pub(crate) const METASPACE_POOL_NAME: &str = "Ristretto Metaspace";
/// Name of the garbage collector manager exposed through `GarbageCollectorMXBean`.
pub(crate) const GC_MANAGER_NAME: &str = "Ristretto GC";
/// Name of the non-heap memory manager exposed through `MemoryManagerMXBean`.
pub(crate) const METASPACE_MANAGER_NAME: &str = "Ristretto Metaspace Manager";

/// Value stored for a HotSpot-compatible diagnostic VM flag (`com.sun.management.VMOption`).
#[derive(Clone, Debug)]
pub(crate) enum VmFlagValue {
    Bool(bool),
    Long(i64),
    Double(f64),
    String(String),
}

/// Origin enum matching `com.sun.management.VMOption$Origin`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VmFlagOrigin {
    Default,
    VmCreation,
    Management,
}

impl VmFlagOrigin {
    pub(crate) const fn java_enum_name(self) -> &'static str {
        match self {
            Self::Default => "DEFAULT",
            Self::VmCreation => "VM_CREATION",
            Self::Management => "MANAGEMENT",
        }
    }
}

/// Entry in the per-VM diagnostic flag table.
#[derive(Clone, Debug)]
pub(crate) struct VmFlagEntry {
    pub(crate) name: String,
    pub(crate) value: VmFlagValue,
    pub(crate) writeable: bool,
    pub(crate) external: bool,
    pub(crate) origin: VmFlagOrigin,
}

/// Per-memory-pool mutable threshold, peak, and sensor state.
#[derive(Clone, Debug, Default)]
pub(crate) struct PoolRuntimeState {
    pub(crate) usage_threshold: i64,
    pub(crate) collection_threshold: i64,
    pub(crate) peak_used: i64,
    pub(crate) peak_committed: i64,
    pub(crate) usage_sensor: Option<Value>,
    pub(crate) collection_sensor: Option<Value>,
}

/// Registered custom `Perf` counter created via `createLong` or `createByteArray`.
#[derive(Clone, Debug)]
pub(crate) struct PerfCounterEntry {
    pub(crate) name: String,
    pub(crate) variability: u8,
    pub(crate) units: u8,
    pub(crate) is_long: bool,
    pub(crate) max_length: usize,
    /// Java `byte[]` backing the returned `ByteBuffer` so `attach` reads live mutations.
    pub(crate) backing_array: Value,
}

/// Stateful CPU load sampler (keeps `sysinfo::System` and previous process CPU timestamp).
#[derive(Debug)]
pub(crate) struct OsCpuSampler {
    #[cfg(not(target_family = "wasm"))]
    pub(crate) system: Option<sysinfo::System>,
    pub(crate) cpu_initialized: bool,
    pub(crate) last_cpu_refresh: Option<Instant>,
    pub(crate) last_proc_cpu_ns: Option<i64>,
    pub(crate) last_proc_wall: Option<Instant>,
    pub(crate) last_proc_load: f64,
}

impl Default for OsCpuSampler {
    fn default() -> Self {
        Self {
            #[cfg(not(target_family = "wasm"))]
            system: None,
            cpu_initialized: false,
            last_cpu_refresh: None,
            last_proc_cpu_ns: None,
            last_proc_wall: None,
            last_proc_load: -1.0,
        }
    }
}

/// Cohesive per-VM state for all management, diagnostic, and `PerfData` intrinsics.
#[derive(Debug)]
pub(crate) struct ManagementState {
    pub(crate) flags: RwLock<BTreeMap<String, VmFlagEntry>>,
    pub(crate) heap_pool: RwLock<PoolRuntimeState>,
    pub(crate) metaspace_pool: RwLock<PoolRuntimeState>,
    pub(crate) gc_notifications_enabled: AtomicBool,
    pub(crate) dcmd_notifications_enabled: AtomicBool,
    pub(crate) perf_counters: RwLock<Vec<PerfCounterEntry>>,
    pub(crate) os_sampler: Mutex<OsCpuSampler>,
}

impl ManagementState {
    /// Creates a new `ManagementState` seeded with default HotSpot-compatible VM options.
    #[expect(
        clippy::too_many_lines,
        reason = "seeds default HotSpot-compatible VM flags"
    )]
    pub(crate) fn new(
        max_heap_bytes: usize,
        initial_heap_bytes: usize,
        max_metaspace_bytes: usize,
        verbose_gc: bool,
    ) -> Self {
        let mut flags = BTreeMap::new();
        let max_heap_val = if max_heap_bytes == usize::MAX {
            // Report a sensible finite fallback if unbounded
            256 * 1024 * 1024
        } else {
            i64::try_from(max_heap_bytes).unwrap_or(i64::MAX)
        };
        let mut insert = |name: &str, value: VmFlagValue, writeable: bool, origin: VmFlagOrigin| {
            flags.insert(
                name.to_string(),
                VmFlagEntry {
                    name: name.to_string(),
                    value,
                    writeable,
                    external: true,
                    origin,
                },
            );
        };
        insert(
            "MaxHeapSize",
            VmFlagValue::Long(max_heap_val),
            false,
            if max_heap_bytes == usize::MAX {
                VmFlagOrigin::Default
            } else {
                VmFlagOrigin::VmCreation
            },
        );
        insert(
            "InitialHeapSize",
            VmFlagValue::Long(i64::try_from(initial_heap_bytes).unwrap_or(i64::MAX)),
            false,
            if initial_heap_bytes == 0 {
                VmFlagOrigin::Default
            } else {
                VmFlagOrigin::VmCreation
            },
        );
        insert(
            "MaxMetaspaceSize",
            VmFlagValue::Long(if max_metaspace_bytes == usize::MAX {
                i64::MAX
            } else {
                i64::try_from(max_metaspace_bytes).unwrap_or(i64::MAX)
            }),
            false,
            if max_metaspace_bytes == usize::MAX {
                VmFlagOrigin::Default
            } else {
                VmFlagOrigin::VmCreation
            },
        );
        insert(
            "HeapDumpOnOutOfMemoryError",
            VmFlagValue::Bool(false),
            true,
            VmFlagOrigin::Default,
        );
        insert(
            "HeapDumpPath",
            VmFlagValue::String(String::new()),
            true,
            VmFlagOrigin::Default,
        );
        insert(
            "PrintGC",
            VmFlagValue::Bool(verbose_gc),
            true,
            VmFlagOrigin::Default,
        );
        insert(
            "PrintGCDetails",
            VmFlagValue::Bool(false),
            true,
            VmFlagOrigin::Default,
        );
        insert(
            "PrintClassHistogram",
            VmFlagValue::Bool(false),
            true,
            VmFlagOrigin::Default,
        );
        insert(
            "ThreadStackSize",
            VmFlagValue::Long(1024),
            false,
            VmFlagOrigin::Default,
        );
        insert(
            "UseCompressedOops",
            VmFlagValue::Bool(false),
            false,
            VmFlagOrigin::Default,
        );
        insert(
            "ManagementServer",
            VmFlagValue::Bool(false),
            false,
            VmFlagOrigin::Default,
        );

        Self {
            flags: RwLock::new(flags),
            heap_pool: RwLock::new(PoolRuntimeState::default()),
            metaspace_pool: RwLock::new(PoolRuntimeState::default()),
            gc_notifications_enabled: AtomicBool::new(false),
            dcmd_notifications_enabled: AtomicBool::new(false),
            perf_counters: RwLock::new(Vec::new()),
            os_sampler: Mutex::new(OsCpuSampler::default()),
        }
    }

    /// Returns or initializes the `ManagementState` attached to `vm`.
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        let gc = vm.garbage_collector();
        let max_heap = gc.max_heap_bytes();
        let initial_heap = gc.initial_heap_bytes();
        let max_metaspace = vm.max_metaspace_bytes();
        let verbose_gc = gc.verbose();
        vm.resource_manager()
            .get_or_init(|| Self::new(max_heap, initial_heap, max_metaspace, verbose_gc))
    }

    /// Synchronizes the `PrintGC` VM flag whenever `MemoryMXBean.setVerbose` is called.
    pub(crate) fn sync_verbose_gc(&self, enabled: bool) {
        if let Some(entry) = self.flags.write().get_mut("PrintGC") {
            entry.value = VmFlagValue::Bool(enabled);
            entry.origin = VmFlagOrigin::Management;
        }
    }

    /// Returns whether the GC notification toggle is enabled.
    pub(crate) fn gc_notifications_enabled(&self) -> bool {
        self.gc_notifications_enabled.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vm_flag_origin_and_management_state_variants() {
        assert_eq!(VmFlagOrigin::Default.java_enum_name(), "DEFAULT");
        assert_eq!(VmFlagOrigin::VmCreation.java_enum_name(), "VM_CREATION");
        assert_eq!(VmFlagOrigin::Management.java_enum_name(), "MANAGEMENT");

        let bounded =
            ManagementState::new(64 * 1024 * 1024, 16 * 1024 * 1024, 32 * 1024 * 1024, true);
        assert!(!bounded.gc_notifications_enabled());
        bounded
            .gc_notifications_enabled
            .store(true, Ordering::Relaxed);
        assert!(bounded.gc_notifications_enabled());

        {
            let flags = bounded.flags.read();
            assert_eq!(
                flags.get("MaxHeapSize").map(|f| f.origin),
                Some(VmFlagOrigin::VmCreation)
            );
            assert_eq!(
                flags.get("InitialHeapSize").map(|f| f.origin),
                Some(VmFlagOrigin::VmCreation)
            );
            assert_eq!(
                flags.get("MaxMetaspaceSize").map(|f| f.origin),
                Some(VmFlagOrigin::VmCreation)
            );
        }

        bounded.sync_verbose_gc(false);
        assert_eq!(
            bounded.flags.read().get("PrintGC").map(|f| f.origin),
            Some(VmFlagOrigin::Management)
        );

        let unbounded = ManagementState::new(usize::MAX, 0, usize::MAX, false);
        assert_eq!(
            unbounded.flags.read().get("MaxHeapSize").map(|f| f.origin),
            Some(VmFlagOrigin::Default)
        );
    }
}
