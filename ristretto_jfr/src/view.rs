//! Predefined and ad-hoc tabular/form views for `jfr view`.

use crate::chunk::{Chunk, Recording};
use crate::error::{Error, Result};
use crate::event::{RecordedEvent, extract_method_parts, format_jvm_class_name};
use crate::format::{
    format_bytes_text, format_duration_text, format_local_time_hms, timespan_to_nanos,
};
use crate::metadata::{ContentType, FieldDescriptor, Metadata, TypeDescriptor};
use crate::value::Value;
use indexmap::IndexMap;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Truncation mode for table cells that exceed available column width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TruncateMode {
    /// Truncate from the start, prefixing with `...`.
    Beginning,
    /// Truncate from the end, suffixing with `...` (default).
    #[default]
    End,
}

/// Logical category grouping shown by `jfr help view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCategory {
    /// Java Virtual Machine views.
    Jvm,
    /// Environment views.
    Environment,
    /// Application views.
    Application,
}

/// Options controlling view layout and verbosity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewOptions {
    /// Maximum view width in characters (`None` uses view default of `100`).
    pub width: Option<usize>,
    /// Cell truncation strategy.
    pub truncate: TruncateMode,
    /// Maximum number of lines per table cell.
    pub cell_height: Option<usize>,
    /// When `true`, displays the underlying query/event description.
    pub verbose: bool,
}

/// Metadata describing a predefined `jfr view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewDefinition {
    /// CLI name (e.g., `"hot-methods"`, `"events-by-count"`, `"jvm-information"`).
    pub name: &'static str,
    /// Human-readable view title.
    pub label: &'static str,
    /// Category (`Jvm`, `Environment`, or `Application`).
    pub category: ViewCategory,
    /// Primary JFR event type(s) queried by this view.
    pub event_types: &'static [&'static str],
    /// Concise query expression shown under `--verbose`.
    pub query: &'static str,
}

/// Declarative catalog of predefined `OpenJDK` `jfr view` definitions across all 3 categories.
const PREDEFINED_VIEWS: &[ViewDefinition] = &[
    // --- Java virtual machine views ---
    ViewDefinition {
        name: "blocked-by-system-gc",
        label: "Threads Blocked by System.gc()",
        category: ViewCategory::Jvm,
        event_types: &["jdk.SystemGC"],
        query: "SELECT startTime, duration, eventThread, invokedConcurrent FROM jdk.SystemGC",
    },
    ViewDefinition {
        name: "class-modifications",
        label: "Class Modifications",
        category: ViewCategory::Jvm,
        event_types: &["jdk.RedefineClasses", "jdk.RetransformClasses"],
        query: "SELECT startTime, duration, classCount FROM jdk.RedefineClasses, jdk.RetransformClasses",
    },
    ViewDefinition {
        name: "compiler-configuration",
        label: "Compiler Configuration",
        category: ViewCategory::Jvm,
        event_types: &["jdk.CompilerConfiguration"],
        query: "SELECT threadCount, tieredCompilation, dynamicCompilerThreadCount FROM jdk.CompilerConfiguration",
    },
    ViewDefinition {
        name: "compiler-phases",
        label: "Compiler Phases",
        category: ViewCategory::Jvm,
        event_types: &["jdk.CompilerPhase"],
        query: "SELECT phase, AVG(duration), MAX(duration), COUNT(*) FROM jdk.CompilerPhase GROUP BY phase",
    },
    ViewDefinition {
        name: "compiler-statistics",
        label: "Compiler Statistics",
        category: ViewCategory::Jvm,
        event_types: &["jdk.CompilerStatistics"],
        query: "SELECT startTime, compileCount, bailoutCount, invalidatedCount, peakTimeSpent FROM jdk.CompilerStatistics",
    },
    ViewDefinition {
        name: "deoptimizations-by-reason",
        label: "Deoptimizations by Reason",
        category: ViewCategory::Jvm,
        event_types: &["jdk.Deoptimization"],
        query: "SELECT reason, COUNT(*) FROM jdk.Deoptimization GROUP BY reason ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "deoptimizations-by-site",
        label: "Deoptimizations by Site",
        category: ViewCategory::Jvm,
        event_types: &["jdk.Deoptimization"],
        query: "SELECT method, lineNumber, reason, COUNT(*) FROM jdk.Deoptimization GROUP BY method, reason",
    },
    ViewDefinition {
        name: "gc",
        label: "Garbage Collections",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GarbageCollection"],
        query: "SELECT startTime, gcId, name, cause, duration, longestPause FROM jdk.GarbageCollection",
    },
    ViewDefinition {
        name: "gc-concurrent-phases",
        label: "GC Concurrent Phases",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCPhaseConcurrent", "jdk.GCPhaseConcurrentLevel1"],
        query: "SELECT name, COUNT(*), AVG(duration), MAX(duration) FROM jdk.GCPhaseConcurrent GROUP BY name",
    },
    ViewDefinition {
        name: "gc-configuration",
        label: "GC Configuration",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCConfiguration"],
        query: "SELECT youngCollector, oldCollector, parallelGCThreads, concurrentGCThreads FROM jdk.GCConfiguration",
    },
    ViewDefinition {
        name: "gc-cpu-time",
        label: "GC CPU Time",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCCPUTime"],
        query: "SELECT startTime, gcId, userTime, systemTime, realTime FROM jdk.GCCPUTime",
    },
    ViewDefinition {
        name: "gc-parallel-phases",
        label: "GC Parallel Phases",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCPhaseParallel"],
        query: "SELECT name, COUNT(*), AVG(duration), MAX(duration) FROM jdk.GCPhaseParallel GROUP BY name",
    },
    ViewDefinition {
        name: "gc-pause-phases",
        label: "GC Pause Phases",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCPhasePause", "jdk.GCPhasePauseLevel1"],
        query: "SELECT name, COUNT(*), AVG(duration), MAX(duration) FROM jdk.GCPhasePause GROUP BY name",
    },
    ViewDefinition {
        name: "gc-pauses",
        label: "GC Pauses",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCPhasePause"],
        query: "SELECT startTime, gcId, name, duration FROM jdk.GCPhasePause ORDER BY duration DESC",
    },
    ViewDefinition {
        name: "gc-references",
        label: "GC References",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCReferenceStatistics"],
        query: "SELECT type, MAX(count) FROM jdk.GCReferenceStatistics GROUP BY type",
    },
    ViewDefinition {
        name: "heap-configuration",
        label: "Heap Configuration",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCHeapConfiguration"],
        query: "SELECT minSize, initialSize, maxSize, usesCompressedOops, compressedOopsMode FROM jdk.GCHeapConfiguration",
    },
    ViewDefinition {
        name: "jvm-information",
        label: "JVM Information",
        category: ViewCategory::Jvm,
        event_types: &["jdk.JVMInformation"],
        query: "SELECT pid, jvmStartTime, jvmName, jvmVersion, jvmArguments, javaArguments FROM jdk.JVMInformation",
    },
    ViewDefinition {
        name: "longest-compilations",
        label: "Longest Compilations",
        category: ViewCategory::Jvm,
        event_types: &["jdk.Compilation"],
        query: "SELECT startTime, method, compilerLevel, duration, codeSize FROM jdk.Compilation ORDER BY duration DESC",
    },
    ViewDefinition {
        name: "native-memory-committed",
        label: "Native Memory Committed",
        category: ViewCategory::Jvm,
        event_types: &["jdk.NativeMemoryUsage"],
        query: "SELECT type, LAST(committed) FROM jdk.NativeMemoryUsage GROUP BY type ORDER BY committed DESC",
    },
    ViewDefinition {
        name: "native-memory-reserved",
        label: "Native Memory Reserved",
        category: ViewCategory::Jvm,
        event_types: &["jdk.NativeMemoryUsage"],
        query: "SELECT type, LAST(reserved) FROM jdk.NativeMemoryUsage GROUP BY type ORDER BY reserved DESC",
    },
    ViewDefinition {
        name: "safepoints",
        label: "Safepoints",
        category: ViewCategory::Jvm,
        event_types: &["jdk.SafepointBegin"],
        query: "SELECT startTime, safepointId, duration, totalThreadCount FROM jdk.SafepointBegin ORDER BY duration DESC",
    },
    ViewDefinition {
        name: "tlabs",
        label: "TLAB Configuration",
        category: ViewCategory::Jvm,
        event_types: &["jdk.GCTLABConfiguration"],
        query: "SELECT usesTLABs, minTLABSize, tlabRefillWasteLimit FROM jdk.GCTLABConfiguration",
    },
    ViewDefinition {
        name: "vm-operations",
        label: "VM Operations",
        category: ViewCategory::Jvm,
        event_types: &["jdk.ExecuteVMOperation"],
        query: "SELECT operation, COUNT(*), MAX(duration), SUM(duration) FROM jdk.ExecuteVMOperation GROUP BY operation",
    },
    // --- Environment views ---
    ViewDefinition {
        name: "active-recordings",
        label: "Active Recordings",
        category: ViewCategory::Environment,
        event_types: &["jdk.ActiveRecording"],
        query: "SELECT id, name, destination, maxAge, maxSize, recordingStart FROM jdk.ActiveRecording",
    },
    ViewDefinition {
        name: "active-settings",
        label: "Active Settings",
        category: ViewCategory::Environment,
        event_types: &["jdk.ActiveSetting"],
        query: "SELECT id, name, value FROM jdk.ActiveSetting",
    },
    ViewDefinition {
        name: "container-configuration",
        label: "Container Configuration",
        category: ViewCategory::Environment,
        event_types: &["jdk.ContainerConfiguration"],
        query: "SELECT * FROM jdk.ContainerConfiguration",
    },
    ViewDefinition {
        name: "container-cpu-throttling",
        label: "Container CPU Throttling",
        category: ViewCategory::Environment,
        event_types: &["jdk.ContainerCPUThrottling"],
        query: "SELECT startTime, cpuElapsedSlices, cpuThrottledSlices, cpuThrottledTime FROM jdk.ContainerCPUThrottling",
    },
    ViewDefinition {
        name: "container-cpu-usage",
        label: "Container CPU Usage",
        category: ViewCategory::Environment,
        event_types: &["jdk.ContainerCPUUsage"],
        query: "SELECT startTime, cpuTime, cpuUserTime, cpuSystemTime FROM jdk.ContainerCPUUsage",
    },
    ViewDefinition {
        name: "container-io-usage",
        label: "Container IO Usage",
        category: ViewCategory::Environment,
        event_types: &["jdk.ContainerIOUsage"],
        query: "SELECT startTime, serviceRequests, dataServiced FROM jdk.ContainerIOUsage",
    },
    ViewDefinition {
        name: "container-memory-usage",
        label: "Container Memory Usage",
        category: ViewCategory::Environment,
        event_types: &["jdk.ContainerMemoryUsage"],
        query: "SELECT startTime, memoryFailCount, memoryUsage, swapMemoryUsage FROM jdk.ContainerMemoryUsage",
    },
    ViewDefinition {
        name: "cpu-load",
        label: "CPU Load",
        category: ViewCategory::Environment,
        event_types: &["jdk.CPULoad"],
        query: "SELECT startTime, jvmUser, jvmSystem, machineTotal FROM jdk.CPULoad",
    },
    ViewDefinition {
        name: "cpu-load-samples",
        label: "CPU Load Samples",
        category: ViewCategory::Environment,
        event_types: &["jdk.CPULoad"],
        query: "SELECT startTime, jvmUser, jvmSystem, machineTotal FROM jdk.CPULoad",
    },
    ViewDefinition {
        name: "cpu-tsc",
        label: "CPU Time Stamp Counter",
        category: ViewCategory::Environment,
        event_types: &["jdk.CPUTimeStampCounter"],
        query: "SELECT fastTimeEnabled, fastTimeAutoEnabled, osFrequency, fastTimeFrequency FROM jdk.CPUTimeStampCounter",
    },
    ViewDefinition {
        name: "environment-variables",
        label: "Environment Variables",
        category: ViewCategory::Environment,
        event_types: &["jdk.InitialEnvironmentVariable"],
        query: "SELECT key, value FROM jdk.InitialEnvironmentVariable ORDER BY key",
    },
    ViewDefinition {
        name: "events-by-count",
        label: "Event Types by Count",
        category: ViewCategory::Environment,
        event_types: &[],
        query: "SELECT eventType.label, COUNT(startTime) FROM * GROUP BY eventType ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "events-by-name",
        label: "Event Types by Name",
        category: ViewCategory::Environment,
        event_types: &[],
        query: "SELECT eventType.label, COUNT(startTime) FROM * GROUP BY eventType ORDER BY eventType.label ASC",
    },
    ViewDefinition {
        name: "jvm-flags",
        label: "JVM Flags",
        category: ViewCategory::Environment,
        event_types: &[
            "jdk.BooleanFlag",
            "jdk.IntFlag",
            "jdk.UnsignedIntFlag",
            "jdk.LongFlag",
            "jdk.UnsignedLongFlag",
            "jdk.DoubleFlag",
            "jdk.StringFlag",
        ],
        query: "SELECT name, value, origin FROM jdk.*Flag ORDER BY name",
    },
    ViewDefinition {
        name: "native-library-failures",
        label: "Native Library Load Failures",
        category: ViewCategory::Environment,
        event_types: &["jdk.NativeLibraryLoad"],
        query: "SELECT startTime, name, success, errorMessage FROM jdk.NativeLibraryLoad WHERE success = false",
    },
    ViewDefinition {
        name: "network-utilization",
        label: "Network Utilization",
        category: ViewCategory::Environment,
        event_types: &["jdk.NetworkUtilization"],
        query: "SELECT networkInterface, AVG(readRate), AVG(writeRate) FROM jdk.NetworkUtilization GROUP BY networkInterface",
    },
    ViewDefinition {
        name: "recording",
        label: "Recording",
        category: ViewCategory::Environment,
        event_types: &[],
        query: "SELECT startTime, endTime, duration, chunkCount, eventCount FROM recording",
    },
    ViewDefinition {
        name: "system-information",
        label: "System Information",
        category: ViewCategory::Environment,
        event_types: &[
            "jdk.OSInformation",
            "jdk.CPUInformation",
            "jdk.PhysicalMemory",
            "jdk.VirtualizationInformation",
        ],
        query: "SELECT osVersion, cpu, cores, hwThreads, totalSize FROM jdk.OSInformation, jdk.CPUInformation, jdk.PhysicalMemory",
    },
    ViewDefinition {
        name: "system-processes",
        label: "System Processes",
        category: ViewCategory::Environment,
        event_types: &["jdk.SystemProcess"],
        query: "SELECT pid, commandLine FROM jdk.SystemProcess",
    },
    ViewDefinition {
        name: "system-properties",
        label: "System Properties",
        category: ViewCategory::Environment,
        event_types: &["jdk.InitialSystemProperty"],
        query: "SELECT key, value FROM jdk.InitialSystemProperty ORDER BY key",
    },
    // --- Application views ---
    ViewDefinition {
        name: "allocation-by-class",
        label: "Allocation by Class",
        category: ViewCategory::Application,
        event_types: &[
            "jdk.ObjectAllocationSample",
            "jdk.ObjectAllocationInNewTLAB",
            "jdk.ObjectAllocationOutsideTLAB",
        ],
        query: "SELECT objectClass, SUM(weight) FROM jdk.ObjectAllocationSample GROUP BY objectClass ORDER BY SUM(weight) DESC",
    },
    ViewDefinition {
        name: "allocation-by-site",
        label: "Allocation by Site",
        category: ViewCategory::Application,
        event_types: &[
            "jdk.ObjectAllocationSample",
            "jdk.ObjectAllocationInNewTLAB",
            "jdk.ObjectAllocationOutsideTLAB",
        ],
        query: "SELECT stackTrace.topFrame, SUM(weight) FROM jdk.ObjectAllocationSample GROUP BY stackTrace.topFrame ORDER BY SUM(weight) DESC",
    },
    ViewDefinition {
        name: "allocation-by-thread",
        label: "Allocation by Thread",
        category: ViewCategory::Application,
        event_types: &[
            "jdk.ObjectAllocationSample",
            "jdk.ObjectAllocationInNewTLAB",
            "jdk.ObjectAllocationOutsideTLAB",
        ],
        query: "SELECT eventThread, SUM(weight) FROM jdk.ObjectAllocationSample GROUP BY eventThread ORDER BY SUM(weight) DESC",
    },
    ViewDefinition {
        name: "class-loaders",
        label: "Class Loaders",
        category: ViewCategory::Application,
        event_types: &["jdk.ClassLoaderStatistics"],
        query: "SELECT classLoader, LAST(classCount), LAST(chunkSize) FROM jdk.ClassLoaderStatistics GROUP BY classLoader",
    },
    ViewDefinition {
        name: "contention-by-address",
        label: "Contention by Address",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaMonitorEnter"],
        query: "SELECT address, monitorClass, COUNT(*), SUM(duration) FROM jdk.JavaMonitorEnter GROUP BY address ORDER BY SUM(duration) DESC",
    },
    ViewDefinition {
        name: "contention-by-class",
        label: "Contention by Class",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaMonitorEnter"],
        query: "SELECT monitorClass, COUNT(*), SUM(duration), MAX(duration) FROM jdk.JavaMonitorEnter GROUP BY monitorClass ORDER BY SUM(duration) DESC",
    },
    ViewDefinition {
        name: "contention-by-site",
        label: "Contention by Site",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaMonitorEnter"],
        query: "SELECT stackTrace.topFrame, COUNT(*), SUM(duration) FROM jdk.JavaMonitorEnter GROUP BY stackTrace.topFrame ORDER BY SUM(duration) DESC",
    },
    ViewDefinition {
        name: "contention-by-thread",
        label: "Contention by Thread",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaMonitorEnter"],
        query: "SELECT eventThread, COUNT(*), SUM(duration) FROM jdk.JavaMonitorEnter GROUP BY eventThread ORDER BY SUM(duration) DESC",
    },
    ViewDefinition {
        name: "cpu-time-hot-methods",
        label: "CPU Time Hot Methods",
        category: ViewCategory::Application,
        event_types: &["jdk.CPUTimeSample"],
        query: "SELECT stackTrace.topFrame, COUNT(*) FROM jdk.CPUTimeSample GROUP BY stackTrace.topFrame ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "cpu-time-statistics",
        label: "CPU Time Statistics",
        category: ViewCategory::Application,
        event_types: &["jdk.CPUTimeSample", "jdk.CPUTimeSamplesLost"],
        query: "SELECT eventType.label, COUNT(*) FROM jdk.CPUTimeSample, jdk.CPUTimeSamplesLost GROUP BY eventType",
    },
    ViewDefinition {
        name: "deprecated-methods-for-removal",
        label: "Deprecated Methods for Removal",
        category: ViewCategory::Application,
        event_types: &["jdk.DeprecatedInvocation"],
        query: "SELECT method, COUNT(*) FROM jdk.DeprecatedInvocation WHERE forRemoval = true GROUP BY method",
    },
    ViewDefinition {
        name: "exception-by-message",
        label: "Exceptions by Message",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
        query: "SELECT thrownClass, message, COUNT(*) FROM jdk.JavaExceptionThrow GROUP BY thrownClass, message ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "exception-by-site",
        label: "Exceptions by Site",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
        query: "SELECT stackTrace.topFrame, COUNT(*) FROM jdk.JavaExceptionThrow GROUP BY stackTrace.topFrame ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "exception-by-type",
        label: "Exceptions by Type",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
        query: "SELECT thrownClass, COUNT(*) FROM jdk.JavaExceptionThrow GROUP BY thrownClass ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "exception-count",
        label: "Exception Count",
        category: ViewCategory::Application,
        event_types: &["jdk.ExceptionStatistics", "jdk.JavaExceptionThrow"],
        query: "SELECT startTime, throwables FROM jdk.ExceptionStatistics",
    },
    ViewDefinition {
        name: "file-reads-by-path",
        label: "File Reads by Path",
        category: ViewCategory::Application,
        event_types: &["jdk.FileRead"],
        query: "SELECT path, COUNT(*), SUM(bytesRead), SUM(duration) FROM jdk.FileRead GROUP BY path ORDER BY SUM(bytesRead) DESC",
    },
    ViewDefinition {
        name: "file-writes-by-path",
        label: "File Writes by Path",
        category: ViewCategory::Application,
        event_types: &["jdk.FileWrite"],
        query: "SELECT path, COUNT(*), SUM(bytesWritten), SUM(duration) FROM jdk.FileWrite GROUP BY path ORDER BY SUM(bytesWritten) DESC",
    },
    ViewDefinition {
        name: "finalizers",
        label: "Finalizers",
        category: ViewCategory::Application,
        event_types: &["jdk.FinalizerStatistics"],
        query: "SELECT finalizedClass, MAX(objects), SUM(totalFinalizersRun) FROM jdk.FinalizerStatistics GROUP BY finalizedClass",
    },
    ViewDefinition {
        name: "hot-methods",
        label: "Java Methods that Execute the Most",
        category: ViewCategory::Application,
        event_types: &["jdk.ExecutionSample"],
        query: "SELECT stackTrace.topFrame, COUNT(*) FROM jdk.ExecutionSample GROUP BY stackTrace.topFrame ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "latencies-by-type",
        label: "Latencies by Type",
        category: ViewCategory::Application,
        event_types: &[],
        query: "SELECT eventType.label, COUNT(*), AVG(duration), MAX(duration) FROM * WHERE duration > 0 GROUP BY eventType",
    },
    ViewDefinition {
        name: "longest-class-loading",
        label: "Longest Class Loading",
        category: ViewCategory::Application,
        event_types: &["jdk.ClassLoad"],
        query: "SELECT startTime, loadedClass, duration FROM jdk.ClassLoad ORDER BY duration DESC",
    },
    ViewDefinition {
        name: "memory-leaks-by-class",
        label: "Memory Leaks by Class",
        category: ViewCategory::Application,
        event_types: &["jdk.OldObjectSample"],
        query: "SELECT object.type, COUNT(*) FROM jdk.OldObjectSample GROUP BY object.type ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "memory-leaks-by-site",
        label: "Memory Leaks by Site",
        category: ViewCategory::Application,
        event_types: &["jdk.OldObjectSample"],
        query: "SELECT stackTrace.topFrame, COUNT(*) FROM jdk.OldObjectSample GROUP BY stackTrace.topFrame ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "method-calls",
        label: "Method Calls",
        category: ViewCategory::Application,
        event_types: &["jdk.MethodTrace"],
        query: "SELECT method, COUNT(*), AVG(duration), MAX(duration) FROM jdk.MethodTrace GROUP BY method",
    },
    ViewDefinition {
        name: "method-timing",
        label: "Method Timing",
        category: ViewCategory::Application,
        event_types: &["jdk.MethodTiming"],
        query: "SELECT method, invocations, minimum, average, maximum FROM jdk.MethodTiming",
    },
    ViewDefinition {
        name: "modules",
        label: "Modules",
        category: ViewCategory::Application,
        event_types: &["jdk.ModuleRequire"],
        query: "SELECT source, requiredModule FROM jdk.ModuleRequire",
    },
    ViewDefinition {
        name: "monitor-inflation",
        label: "Monitor Inflation",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaMonitorInflate"],
        query: "SELECT monitorClass, cause, COUNT(*) FROM jdk.JavaMonitorInflate GROUP BY monitorClass, cause ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "native-methods",
        label: "Native Methods",
        category: ViewCategory::Application,
        event_types: &["jdk.NativeMethodSample"],
        query: "SELECT stackTrace.topFrame, COUNT(*) FROM jdk.NativeMethodSample GROUP BY stackTrace.topFrame ORDER BY COUNT(*) DESC",
    },
    ViewDefinition {
        name: "object-statistics",
        label: "Object Statistics",
        category: ViewCategory::Application,
        event_types: &["jdk.ObjectCount", "jdk.ObjectCountAfterGC"],
        query: "SELECT objectClass, LAST(count), LAST(totalSize) FROM jdk.ObjectCount GROUP BY objectClass ORDER BY totalSize DESC",
    },
    ViewDefinition {
        name: "pinned-threads",
        label: "Pinned Virtual Threads",
        category: ViewCategory::Application,
        event_types: &["jdk.VirtualThreadPinned"],
        query: "SELECT startTime, duration, eventThread, stackTrace.topFrame FROM jdk.VirtualThreadPinned ORDER BY duration DESC",
    },
    ViewDefinition {
        name: "socket-reads-by-host",
        label: "Socket Reads by Host",
        category: ViewCategory::Application,
        event_types: &["jdk.SocketRead"],
        query: "SELECT host, COUNT(*), SUM(bytesRead), SUM(duration) FROM jdk.SocketRead GROUP BY host ORDER BY SUM(bytesRead) DESC",
    },
    ViewDefinition {
        name: "socket-writes-by-host",
        label: "Socket Writes by Host",
        category: ViewCategory::Application,
        event_types: &["jdk.SocketWrite"],
        query: "SELECT host, COUNT(*), SUM(bytesWritten), SUM(duration) FROM jdk.SocketWrite GROUP BY host ORDER BY SUM(bytesWritten) DESC",
    },
    ViewDefinition {
        name: "thread-allocation",
        label: "Thread Allocation",
        category: ViewCategory::Application,
        event_types: &["jdk.ThreadAllocationStatistics"],
        query: "SELECT thread, MAX(allocated) FROM jdk.ThreadAllocationStatistics GROUP BY thread ORDER BY MAX(allocated) DESC",
    },
    ViewDefinition {
        name: "thread-count",
        label: "Thread Count",
        category: ViewCategory::Application,
        event_types: &["jdk.JavaThreadStatistics"],
        query: "SELECT startTime, activeCount, daemonCount, peakCount, accumulatedCount FROM jdk.JavaThreadStatistics",
    },
    ViewDefinition {
        name: "thread-cpu-load",
        label: "Thread CPU Load",
        category: ViewCategory::Application,
        event_types: &["jdk.ThreadCPULoad"],
        query: "SELECT eventThread, AVG(user), AVG(system) FROM jdk.ThreadCPULoad GROUP BY eventThread",
    },
    ViewDefinition {
        name: "thread-start",
        label: "Thread Start",
        category: ViewCategory::Application,
        event_types: &["jdk.ThreadStart"],
        query: "SELECT startTime, thread, parentThread FROM jdk.ThreadStart",
    },
];

/// Returns all predefined `OpenJDK` `jfr view` definitions.
#[must_use]
pub fn available_views() -> &'static [ViewDefinition] {
    PREDEFINED_VIEWS
}

/// Renders a predefined view, special keyword (`types`, `all-views`, `all-events`), or
/// arbitrary event type table for `recording`.
///
/// # Errors
/// Returns [`Error::UnknownView`] if `view_name` matches neither a predefined view nor any event
/// type declared in `recording`.
pub fn render_view(
    recording: &Recording,
    view_name: &str,
    options: &ViewOptions,
) -> Result<String> {
    let all_events = collect_events_with_chunk(recording)?;
    let width = options.width.unwrap_or(100).max(20);

    match view_name {
        "types" => return Ok(render_types_view(recording, &all_events, width)),
        "all-views" => return Ok(render_all_views(recording, &all_events, options, width)),
        "all-events" => return Ok(render_all_events(recording, &all_events, options, width)),
        _ => {}
    }

    if let Some(def) = PREDEFINED_VIEWS.iter().find(|v| v.name == view_name) {
        return Ok(render_predefined_view(
            def,
            recording,
            &all_events,
            options,
            width,
        ));
    }

    // Match arbitrary event type (qualified or simple name).
    if let Some((chunk, td)) = find_event_type_in_recording(recording, view_name) {
        return Ok(render_event_type_table(
            td,
            &chunk.metadata,
            &all_events,
            options,
            width,
        ));
    }

    Err(Error::UnknownView(view_name.to_string()))
}

struct EventRef<'a> {
    chunk: &'a Chunk,
    event: RecordedEvent,
}

fn collect_events_with_chunk(recording: &Recording) -> Result<Vec<EventRef<'_>>> {
    let mut out = Vec::new();
    for chunk in recording.chunks() {
        for event in chunk.events()? {
            out.push(EventRef { chunk, event });
        }
    }
    Ok(out)
}

fn find_event_type_in_recording<'a>(
    recording: &'a Recording,
    name: &str,
) -> Option<(&'a Chunk, &'a TypeDescriptor)> {
    for chunk in recording.chunks().iter().rev() {
        for td in chunk.metadata.event_types() {
            if td.name == name || td.simple_name() == name {
                return Some((chunk, td));
            }
        }
    }
    None
}

fn render_types_view(recording: &Recording, events: &[EventRef<'_>], width: usize) -> String {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for chunk in recording.chunks() {
        for td in chunk.metadata.event_types() {
            counts.entry(td.simple_name().to_string()).or_insert(0);
        }
    }
    for ev in events {
        let simple = ev
            .event
            .type_name
            .rsplit_once('.')
            .map_or(ev.event.type_name.as_str(), |(_, s)| s);
        *counts.entry(simple.to_string()).or_insert(0) += 1;
    }

    let items: Vec<String> = counts
        .into_iter()
        .map(|(name, cnt)| {
            if cnt > 0 {
                format!("{name} ({cnt})")
            } else {
                name
            }
        })
        .collect();

    let mut out = String::from("Event Types (number of events):\n\n");
    if items.is_empty() {
        out.push_str("  (none)\n");
        return out;
    }

    let col_width = items.iter().map(String::len).max().unwrap_or(20) + 2;
    let cols = (width / col_width).clamp(1, 3);
    let rows = items.len().div_ceil(cols);
    for r in 0..rows {
        out.push(' ');
        for c in 0..cols {
            let idx = c * rows + r;
            if let Some(item) = items.get(idx) {
                let _ = write!(out, "{item:<col_width$}");
            }
        }
        out.push('\n');
    }
    out
}

fn render_all_views(
    recording: &Recording,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut out = String::new();
    for def in PREDEFINED_VIEWS {
        let has_data = def.event_types.is_empty()
            || events
                .iter()
                .any(|e| def.event_types.contains(&e.event.type_name.as_str()));
        if !has_data {
            continue;
        }
        let section = render_predefined_view(def, recording, events, options, width);
        if !section.trim().is_empty() {
            out.push_str(&section);
            out.push('\n');
        }
    }
    out
}

fn render_all_events(
    recording: &Recording,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut seen: BTreeMap<String, (&Chunk, &TypeDescriptor)> = BTreeMap::new();
    for ev in events {
        if !seen.contains_key(&ev.event.type_name)
            && let Some(td) = ev.chunk.metadata.get_by_id(ev.event.type_id)
        {
            seen.insert(ev.event.type_name.clone(), (ev.chunk, td));
        }
    }
    let mut out = String::new();
    for (chunk, td) in seen.into_values() {
        let _ = recording;
        out.push_str(&render_event_type_table(
            td,
            &chunk.metadata,
            events,
            options,
            width,
        ));
        out.push('\n');
    }
    out
}

#[expect(
    clippy::too_many_lines,
    reason = "dispatches all predefined OpenJDK jfr view names"
)]
fn render_predefined_view(
    def: &ViewDefinition,
    recording: &Recording,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut prefix = String::new();
    if options.verbose {
        let _ = writeln!(prefix, "Query: {}\n", def.query);
    }

    let body = match def.name {
        "jvm-information" => render_jvm_information(events, width),
        "recording" => render_recording_form(recording, events, width),
        "system-information" => render_system_information(events, width),
        "gc-configuration" => render_single_event_form(def.label, "jdk.GCConfiguration", events),
        "heap-configuration" => {
            render_single_event_form(def.label, "jdk.GCHeapConfiguration", events)
        }
        "compiler-configuration" => {
            render_single_event_form(def.label, "jdk.CompilerConfiguration", events)
        }
        "tlabs" => render_single_event_form(def.label, "jdk.GCTLABConfiguration", events),
        "cpu-tsc" => render_single_event_form(def.label, "jdk.CPUTimeStampCounter", events),
        "events-by-count" => render_events_by_count(events, true, options, width),
        "events-by-name" => render_events_by_count(events, false, options, width),
        "hot-methods" => {
            render_top_frame_counts(def.label, &["jdk.ExecutionSample"], events, options, width)
        }
        "cpu-time-hot-methods" => {
            render_top_frame_counts(def.label, &["jdk.CPUTimeSample"], events, options, width)
        }
        "native-methods" => render_top_frame_counts(
            def.label,
            &["jdk.NativeMethodSample"],
            events,
            options,
            width,
        ),
        "allocation-by-class" => {
            render_allocation_group(def.label, AllocGroupBy::Class, events, options, width)
        }
        "allocation-by-site" => {
            render_allocation_group(def.label, AllocGroupBy::Site, events, options, width)
        }
        "allocation-by-thread" => {
            render_allocation_group(def.label, AllocGroupBy::Thread, events, options, width)
        }
        "thread-allocation" => render_thread_allocation(def.label, events, options, width),
        "system-properties" => render_kv_table(
            def.label,
            "jdk.InitialSystemProperty",
            events,
            options,
            width,
        ),
        "environment-variables" => render_kv_table(
            def.label,
            "jdk.InitialEnvironmentVariable",
            events,
            options,
            width,
        ),
        "jvm-flags" => render_jvm_flags(def.label, events, options, width),
        "deoptimizations-by-reason" => render_grouped_count(
            def.label,
            "Reason",
            &["jdk.Deoptimization"],
            |e| field_display_str(&e.event, "reason"),
            events,
            options,
            width,
        ),
        "deoptimizations-by-site" => render_grouped_count(
            def.label,
            "Method",
            &["jdk.Deoptimization"],
            |e| {
                e.event
                    .get("method")
                    .and_then(Value::as_struct)
                    .map_or_else(
                        || "N/A".to_string(),
                        |m| {
                            let (c, n, _) = extract_method_parts(m);
                            format!("{c}.{n}")
                        },
                    )
            },
            events,
            options,
            width,
        ),
        "exception-by-type" => render_grouped_count(
            def.label,
            "Exception Class",
            &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
            |e| class_field_name(&e.event, "thrownClass"),
            events,
            options,
            width,
        ),
        "exception-by-message" => render_grouped_count(
            def.label,
            "Message",
            &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
            |e| {
                let cls = class_field_name(&e.event, "thrownClass");
                let msg = e.event.get_str("message").unwrap_or("");
                if msg.is_empty() {
                    cls
                } else {
                    format!("{cls}: {msg}")
                }
            },
            events,
            options,
            width,
        ),
        "exception-by-site" => render_top_frame_counts(
            def.label,
            &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
            events,
            options,
            width,
        ),
        "contention-by-class" => render_duration_group(
            def.label,
            "Monitor Class",
            &["jdk.JavaMonitorEnter"],
            |e| class_field_name(&e.event, "monitorClass"),
            events,
            options,
            width,
        ),
        "contention-by-site" => render_duration_group(
            def.label,
            "Method",
            &["jdk.JavaMonitorEnter"],
            |e| top_frame_label(&e.event),
            events,
            options,
            width,
        ),
        "contention-by-thread" => render_duration_group(
            def.label,
            "Thread",
            &["jdk.JavaMonitorEnter"],
            |e| e.event.event_thread_name().unwrap_or("N/A").to_string(),
            events,
            options,
            width,
        ),
        "file-reads-by-path" => render_io_group(
            def.label,
            "Path",
            "jdk.FileRead",
            "path",
            "bytesRead",
            events,
            options,
            width,
        ),
        "file-writes-by-path" => render_io_group(
            def.label,
            "Path",
            "jdk.FileWrite",
            "path",
            "bytesWritten",
            events,
            options,
            width,
        ),
        "socket-reads-by-host" => render_io_group(
            def.label,
            "Host",
            "jdk.SocketRead",
            "host",
            "bytesRead",
            events,
            options,
            width,
        ),
        "socket-writes-by-host" => render_io_group(
            def.label,
            "Host",
            "jdk.SocketWrite",
            "host",
            "bytesWritten",
            events,
            options,
            width,
        ),
        "latencies-by-type" => render_latencies_by_type(def.label, events, options, width),
        "memory-leaks-by-site" => {
            render_top_frame_counts(def.label, &["jdk.OldObjectSample"], events, options, width)
        }
        _ => render_generic_event_list(def, events, options, width),
    };

    format!("{prefix}{body}")
}

fn render_jvm_information(events: &[EventRef<'_>], width: usize) -> String {
    let Some(ev) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.JVMInformation")
    else {
        return empty_view_message("JVM Information");
    };
    let start_str = ev.event.get_i64("jvmStartTime").map_or_else(
        || "N/A".to_string(),
        |ms| format_local_time_hms(ms.saturating_mul(1_000_000), &ev.chunk.metadata.region),
    );
    let pid_str = ev
        .event
        .get_i64("pid")
        .map_or_else(|| "N/A".to_string(), format_grouped_int);

    let fields = [
        ("PID", pid_str),
        ("VM Start", start_str),
        ("Name", opt_str(&ev.event, "jvmName")),
        ("Version", opt_str(&ev.event, "jvmVersion")),
        ("VM Arguments", opt_str(&ev.event, "jvmArguments")),
        ("Program Arguments", opt_str(&ev.event, "javaArguments")),
    ];
    format_form_view("JVM Information", &fields, width)
}

fn render_recording_form(recording: &Recording, events: &[EventRef<'_>], width: usize) -> String {
    let chunks = recording.chunks();
    let Some(first) = chunks.first() else {
        return empty_view_message("Recording");
    };
    let min_start = chunks
        .iter()
        .map(|c| c.header.start_nanos)
        .min()
        .unwrap_or(0);
    let total_dur: i64 = chunks.iter().map(|c| c.header.duration_nanos.max(0)).sum();
    let total_bytes: u64 = chunks.iter().map(|c| c.raw_bytes().len() as u64).sum();

    let fields = [
        (
            "Start",
            format_local_time_hms(min_start, &first.metadata.region),
        ),
        ("Duration", format_duration_text(total_dur, false)),
        ("Chunks", chunks.len().to_string()),
        (
            "Events",
            format_grouped_int(i64::try_from(events.len()).unwrap_or(i64::MAX)),
        ),
        (
            "File Size",
            format_bytes_text(i64::try_from(total_bytes).unwrap_or(i64::MAX), false),
        ),
    ];
    format_form_view("Recording", &fields, width)
}

fn render_system_information(events: &[EventRef<'_>], width: usize) -> String {
    let mut fields = Vec::new();
    if let Some(os) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.OSInformation")
    {
        fields.push(("OS Version", opt_str(&os.event, "osVersion")));
    }
    if let Some(cpu) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.CPUInformation")
    {
        fields.push(("CPU", opt_str(&cpu.event, "cpu")));
        fields.push(("Cores", field_display_str(&cpu.event, "cores")));
        fields.push((
            "Hardware Threads",
            field_display_str(&cpu.event, "hwThreads"),
        ));
    }
    if let Some(mem) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.PhysicalMemory")
        && let Some(total) = mem.event.get_i64("totalSize")
    {
        fields.push(("Total Memory", format_bytes_text(total, false)));
    }
    if let Some(virt) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.VirtualizationInformation")
    {
        fields.push(("Virtualization", opt_str(&virt.event, "name")));
    }
    if fields.is_empty() {
        return empty_view_message("System Information");
    }
    format_form_view("System Information", &fields, width)
}

fn render_single_event_form(title: &str, event_type: &str, events: &[EventRef<'_>]) -> String {
    let Some(ev) = events.iter().find(|e| e.event.type_name == event_type) else {
        return empty_view_message(title);
    };
    let td = ev.chunk.metadata.get_by_id(ev.event.type_id);
    let mut fields = Vec::new();
    for (k, v) in &ev.event.fields {
        if k == "startTime" {
            continue;
        }
        let fd = td.and_then(|d| d.field(k));
        let label = fd
            .and_then(|f| f.label(&ev.chunk.metadata))
            .unwrap_or(k.as_str());
        fields.push((label, format_cell_value(v, fd, ev.chunk)));
    }
    format_form_view(title, &fields, 100)
}

fn render_events_by_count(
    events: &[EventRef<'_>],
    sort_by_count: bool,
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut counts: IndexMap<String, u64> = IndexMap::new();
    for ev in events {
        let label = ev
            .chunk
            .metadata
            .get_by_id(ev.event.type_id)
            .and_then(|td| td.label(&ev.chunk.metadata))
            .unwrap_or(&ev.event.type_name)
            .to_string();
        *counts.entry(label).or_insert(0) += 1;
    }

    let mut rows: Vec<(String, u64)> = counts.into_iter().collect();
    if sort_by_count {
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    } else {
        rows.sort_by(|a, b| a.0.cmp(&b.0));
    }

    let title = if sort_by_count {
        "Event Types by Count"
    } else {
        "Event Types by Name"
    };
    let table_rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|(label, count)| vec![label, count.to_string()])
        .collect();
    format_table(
        title,
        &["Event Type", "Count"],
        &[false, true],
        &table_rows,
        width,
        options.truncate,
    )
}

fn render_top_frame_counts(
    title: &str,
    event_types: &[&str],
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut total = 0u64;
    for ev in events {
        if !event_types.contains(&ev.event.type_name.as_str()) {
            continue;
        }
        *counts.entry(top_frame_label(&ev.event)).or_insert(0) += 1;
        total += 1;
    }
    if total == 0 {
        return empty_view_message(title);
    }

    let mut sorted: Vec<(String, u64)> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    #[expect(clippy::cast_precision_loss)]
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .take(25)
        .map(|(method, count)| {
            let pct = (count as f64) * 100.0 / (total as f64);
            vec![method, count.to_string(), format!("{pct:.2}%")]
        })
        .collect();
    format_table(
        title,
        &["Method", "Samples", "Percent"],
        &[false, true, true],
        &rows,
        width,
        options.truncate,
    )
}

#[derive(Clone, Copy)]
enum AllocGroupBy {
    Class,
    Site,
    Thread,
}

fn render_allocation_group(
    title: &str,
    group_by: AllocGroupBy,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut sums: BTreeMap<String, i64> = BTreeMap::new();
    let mut total: i64 = 0;

    for ev in events {
        let bytes = match ev.event.type_name.as_str() {
            "jdk.ObjectAllocationSample" => ev.event.get_i64("weight").unwrap_or(0),
            "jdk.ObjectAllocationInNewTLAB" => ev
                .event
                .get_i64("tlabSize")
                .or_else(|| ev.event.get_i64("allocationSize"))
                .unwrap_or(0),
            "jdk.ObjectAllocationOutsideTLAB" => ev.event.get_i64("allocationSize").unwrap_or(0),
            _ => continue,
        };
        let key = match group_by {
            AllocGroupBy::Class => class_field_name(&ev.event, "objectClass"),
            AllocGroupBy::Site => top_frame_label(&ev.event),
            AllocGroupBy::Thread => ev.event.event_thread_name().unwrap_or("N/A").to_string(),
        };
        *sums.entry(key).or_insert(0) += bytes;
        total = total.saturating_add(bytes);
    }

    if sums.is_empty() {
        return empty_view_message(title);
    }

    let mut sorted: Vec<(String, i64)> = sums.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let key_header = match group_by {
        AllocGroupBy::Class => "Object Type",
        AllocGroupBy::Site => "Method",
        AllocGroupBy::Thread => "Thread",
    };

    #[expect(clippy::cast_precision_loss)]
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .take(25)
        .map(|(key, bytes)| {
            let pct = if total > 0 {
                (bytes as f64) * 100.0 / (total as f64)
            } else {
                0.0
            };
            vec![key, format_bytes_text(bytes, false), format!("{pct:.2}%")]
        })
        .collect();
    format_table(
        title,
        &[key_header, "Allocated", "Percent"],
        &[false, true, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_thread_allocation(
    title: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut max_by_thread: BTreeMap<String, i64> = BTreeMap::new();
    for ev in events {
        if ev.event.type_name != "jdk.ThreadAllocationStatistics" {
            continue;
        }
        let thread = ev.event.event_thread_name().unwrap_or("N/A").to_string();
        let allocated = ev.event.get_i64("allocated").unwrap_or(0);
        let entry = max_by_thread.entry(thread).or_insert(0);
        *entry = (*entry).max(allocated);
    }
    if max_by_thread.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, i64)> = max_by_thread.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(t, b)| vec![t, format_bytes_text(b, false)])
        .collect();
    format_table(
        title,
        &["Thread", "Allocated"],
        &[false, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_kv_table(
    title: &str,
    event_type: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut rows: Vec<Vec<String>> = events
        .iter()
        .filter(|e| e.event.type_name == event_type)
        .map(|e| {
            vec![
                e.event.get_str("key").unwrap_or("").to_string(),
                e.event.get_str("value").unwrap_or("").to_string(),
            ]
        })
        .collect();
    if rows.is_empty() {
        return empty_view_message(title);
    }
    rows.sort_by(|a, b| a.first().cmp(&b.first()));
    format_table(
        title,
        &["Key", "Value"],
        &[false, false],
        &rows,
        width,
        options.truncate,
    )
}

fn render_jvm_flags(
    title: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let flag_types = [
        "jdk.BooleanFlag",
        "jdk.IntFlag",
        "jdk.UnsignedIntFlag",
        "jdk.LongFlag",
        "jdk.UnsignedLongFlag",
        "jdk.DoubleFlag",
        "jdk.StringFlag",
    ];
    let mut rows: Vec<Vec<String>> = events
        .iter()
        .filter(|e| flag_types.contains(&e.event.type_name.as_str()))
        .map(|e| {
            vec![
                field_display_str(&e.event, "name"),
                field_display_str(&e.event, "value"),
                field_display_str(&e.event, "origin"),
            ]
        })
        .collect();
    if rows.is_empty() {
        return empty_view_message(title);
    }
    rows.sort_by(|a, b| a.first().cmp(&b.first()));
    format_table(
        title,
        &["Name", "Value", "Origin"],
        &[false, false, false],
        &rows,
        width,
        options.truncate,
    )
}

fn render_grouped_count<F>(
    title: &str,
    key_header: &str,
    event_types: &[&str],
    key_fn: F,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String
where
    F: Fn(&EventRef<'_>) -> String,
{
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for ev in events {
        if !event_types.contains(&ev.event.type_name.as_str()) {
            continue;
        }
        *counts.entry(key_fn(ev)).or_insert(0) += 1;
    }
    if counts.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, u64)> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(k, c)| vec![k, c.to_string()])
        .collect();
    format_table(
        title,
        &[key_header, "Count"],
        &[false, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_duration_group<F>(
    title: &str,
    key_header: &str,
    event_types: &[&str],
    key_fn: F,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String
where
    F: Fn(&EventRef<'_>) -> String,
{
    let mut agg: BTreeMap<String, (u64, i64, i64)> = BTreeMap::new();
    for ev in events {
        if !event_types.contains(&ev.event.type_name.as_str()) {
            continue;
        }
        let dur = ev.event.duration_nanos.unwrap_or(0);
        let entry = agg.entry(key_fn(ev)).or_insert((0, 0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(dur);
        entry.2 = entry.2.max(dur);
    }
    if agg.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, (u64, i64, i64))> = agg.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.1));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(k, (cnt, sum, max))| {
            vec![
                k,
                cnt.to_string(),
                format_duration_text(sum, false),
                format_duration_text(max, false),
            ]
        })
        .collect();
    format_table(
        title,
        &[key_header, "Count", "Total", "Max"],
        &[false, true, true, true],
        &rows,
        width,
        options.truncate,
    )
}

#[expect(clippy::too_many_arguments)]
fn render_io_group(
    title: &str,
    key_header: &str,
    event_type: &str,
    key_field: &str,
    bytes_field: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut agg: BTreeMap<String, (u64, i64, i64)> = BTreeMap::new();
    for ev in events {
        if ev.event.type_name != event_type {
            continue;
        }
        let key = ev.event.get_str(key_field).unwrap_or("N/A").to_string();
        let bytes = ev.event.get_i64(bytes_field).unwrap_or(0);
        let dur = ev.event.duration_nanos.unwrap_or(0);
        let entry = agg.entry(key).or_insert((0, 0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(bytes);
        entry.2 = entry.2.saturating_add(dur);
    }
    if agg.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, (u64, i64, i64))> = agg.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.1));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(k, (cnt, bytes, dur))| {
            vec![
                k,
                cnt.to_string(),
                format_bytes_text(bytes, false),
                format_duration_text(dur, false),
            ]
        })
        .collect();
    format_table(
        title,
        &[key_header, "Count", "Bytes", "Total Time"],
        &[false, true, true, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_latencies_by_type(
    title: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut agg: BTreeMap<String, (u64, i64, i64)> = BTreeMap::new();
    for ev in events {
        let Some(dur) = ev.event.duration_nanos.filter(|&d| d > 0) else {
            continue;
        };
        let label = ev
            .chunk
            .metadata
            .get_by_id(ev.event.type_id)
            .and_then(|td| td.label(&ev.chunk.metadata))
            .unwrap_or(&ev.event.type_name)
            .to_string();
        let entry = agg.entry(label).or_insert((0, 0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(dur);
        entry.2 = entry.2.max(dur);
    }
    if agg.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, (u64, i64, i64))> = agg.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.2));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(label, (cnt, sum, max))| {
            let avg = sum / i64::try_from(cnt.max(1)).unwrap_or(1);
            vec![
                label,
                cnt.to_string(),
                format_duration_text(avg, false),
                format_duration_text(max, false),
            ]
        })
        .collect();
    format_table(
        title,
        &["Event Type", "Count", "Average", "Longest"],
        &[false, true, true, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_generic_event_list(
    def: &ViewDefinition,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let matching: Vec<&EventRef<'_>> = events
        .iter()
        .filter(|e| def.event_types.contains(&e.event.type_name.as_str()))
        .collect();
    let Some(first) = matching.first() else {
        return empty_view_message(def.label);
    };
    let Some(td) = first.chunk.metadata.get_by_id(first.event.type_id) else {
        return empty_view_message(def.label);
    };
    render_event_slice_table(
        def.label,
        td,
        &first.chunk.metadata,
        &matching,
        options,
        width,
    )
}

fn render_event_type_table(
    td: &TypeDescriptor,
    metadata: &Metadata,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let matching: Vec<&EventRef<'_>> = events
        .iter()
        .filter(|e| e.event.type_name == td.name)
        .collect();
    let title = td.label(metadata).unwrap_or(&td.name);
    if matching.is_empty() {
        return empty_view_message(title);
    }
    render_event_slice_table(title, td, metadata, &matching, options, width)
}

fn render_event_slice_table(
    title: &str,
    td: &TypeDescriptor,
    metadata: &Metadata,
    matching: &[&EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut columns: Vec<(&FieldDescriptor, String, bool)> = Vec::new();
    for field in &td.fields {
        if field.name == "stackTrace" {
            continue;
        }
        let header = if field.name == "startTime" {
            "Time".to_string()
        } else {
            field.label(metadata).unwrap_or(&field.name).to_string()
        };
        let right_align = is_numeric_field(field, metadata);
        columns.push((field, header, right_align));
        if columns.len() >= 8 {
            break;
        }
    }

    let headers: Vec<&str> = columns.iter().map(|(_, h, _)| h.as_str()).collect();
    let aligns: Vec<bool> = columns.iter().map(|(_, _, a)| *a).collect();
    let rows: Vec<Vec<String>> = matching
        .iter()
        .map(|ev| {
            columns
                .iter()
                .map(|(fd, _, _)| {
                    if fd.name == "startTime" {
                        ev.event.start_time_nanos.map_or_else(
                            || "N/A".to_string(),
                            |ns| format_local_time_hms(ns, &ev.chunk.metadata.region),
                        )
                    } else if let Some(val) = ev.event.get(&fd.name) {
                        format_cell_value(val, Some(fd), ev.chunk)
                    } else {
                        String::new()
                    }
                })
                .collect()
        })
        .collect();

    format_table(title, &headers, &aligns, &rows, width, options.truncate)
}

fn format_cell_value(value: &Value, fd: Option<&FieldDescriptor>, chunk: &Chunk) -> String {
    if value.is_null() {
        return "N/A".to_string();
    }
    if let Some(field) = fd
        && let Some(ct) = field.content_type(&chunk.metadata)
    {
        match ct {
            ContentType::TimestampTicks => {
                if let Some(t) = value.as_i64() {
                    return format_local_time_hms(
                        chunk.header.ticks_to_epoch_nanos(t),
                        &chunk.metadata.region,
                    );
                }
            }
            ContentType::TimestampMillis => {
                if let Some(ms) = value.as_i64() {
                    return format_local_time_hms(
                        ms.saturating_mul(1_000_000),
                        &chunk.metadata.region,
                    );
                }
            }
            ContentType::TimespanTicks
            | ContentType::TimespanNanos
            | ContentType::TimespanMicros
            | ContentType::TimespanMillis
            | ContentType::TimespanSeconds => {
                if let Some(r) = value.as_i64() {
                    return format_duration_text(timespan_to_nanos(r, ct, &chunk.header), false);
                }
            }
            ContentType::DataAmountBytes => {
                if let Some(b) = value.as_i64() {
                    return format_bytes_text(b, false);
                }
            }
            ContentType::Percentage => {
                if let Some(p) = value.as_f64() {
                    return format!("{:.2}%", p * 100.0);
                }
            }
            ContentType::Frequency => {
                if let Some(hz) = value.as_i64() {
                    return format!("{hz} Hz");
                }
            }
            ContentType::MemoryAddress => {
                if let Some(addr) = value.as_i64() {
                    return format!("0x{:016X}", addr.cast_unsigned());
                }
            }
            ContentType::DataAmountBits => {
                if let Some(b) = value.as_i64() {
                    return format!("{b} bits");
                }
            }
        }
    }

    match value {
        Value::Null => "N/A".to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Byte(v) => v.to_string(),
        Value::Char(v) => {
            char::from_u32(u32::from(*v)).map_or_else(|| format!("\\u{v:04x}"), |c| c.to_string())
        }
        Value::Short(v) => v.to_string(),
        Value::Int(v) => v.to_string(),
        Value::Long(v) => v.to_string(),
        Value::Float(v) => format!("{v:.2}"),
        Value::Double(v) => format!("{v:.2}"),
        Value::String(s) => s.replace('\n', " "),
        Value::Struct(sv) => match sv.type_name.as_str() {
            "java.lang.Thread" => sv
                .get_str("javaName")
                .or_else(|| sv.get_str("osName"))
                .unwrap_or("N/A")
                .to_string(),
            "java.lang.Class" => sv
                .get_str("name")
                .map_or_else(|| "N/A".to_string(), format_jvm_class_name),
            "jdk.types.Method" => {
                let (c, n, _) = extract_method_parts(sv);
                format!("{c}.{n}")
            }
            _ => sv
                .fields
                .values()
                .find_map(Value::as_str)
                .unwrap_or(&sv.type_name)
                .to_string(),
        },
        Value::Array(items) => format!("[{} items]", items.len()),
    }
}

fn is_numeric_field(field: &FieldDescriptor, metadata: &Metadata) -> bool {
    if field.name == "startTime" {
        return false;
    }
    matches!(
        metadata.type_name(field.type_id),
        Some("byte" | "short" | "int" | "long" | "float" | "double")
    )
}

fn format_form_view(title: &str, fields: &[(&str, String)], width: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(out, "{title}");
    let _ = writeln!(out, "{}", "-".repeat(title.len()));
    for (label, value) in fields {
        let _ = writeln!(out);
        let prefix = format!("{label}: ");
        let avail = width.saturating_sub(prefix.len()).max(16);
        let lines = wrap_text(value, avail);
        for (idx, line) in lines.iter().enumerate() {
            if idx == 0 {
                let _ = writeln!(out, "{prefix}{line}");
            } else {
                let _ = writeln!(out, "{}{line}", " ".repeat(prefix.len()));
            }
        }
    }
    out
}

fn format_table(
    title: &str,
    headers: &[&str],
    right_align: &[bool],
    rows: &[Vec<String>],
    max_width: usize,
    truncate: TruncateMode,
) -> String {
    let col_count = headers.len();
    if col_count == 0 {
        return empty_view_message(title);
    }

    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row.iter()) {
            *w = (*w).max(cell.chars().count());
        }
    }

    // Shrink widest columns if total exceeds `max_width`.
    let gaps = col_count.saturating_sub(1);
    while widths.iter().sum::<usize>() + gaps > max_width {
        let Some((idx, &max_col)) = widths.iter().enumerate().max_by_key(|&(_, w)| *w) else {
            break;
        };
        if max_col <= 6 {
            break;
        }
        if let Some(slot) = widths.get_mut(idx) {
            *slot -= 1;
        }
    }

    let total_width = (widths.iter().sum::<usize>() + gaps).max(title.len());
    let title_pad = total_width.saturating_sub(title.len()) / 2;

    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(out, "{}{title}", " ".repeat(title_pad));
    let _ = writeln!(out);

    // Header row
    for (i, (header, &w)) in headers.iter().zip(widths.iter()).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let text = truncate_cell(header, w, truncate);
        if *right_align.get(i).unwrap_or(&false) {
            let _ = write!(out, "{text:>w$}");
        } else {
            let _ = write!(out, "{text:<w$}");
        }
    }
    out.push('\n');

    // Separator row
    for (i, &w) in widths.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&"-".repeat(w));
    }
    out.push('\n');

    // Data rows
    for row in rows {
        for (i, &w) in widths.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let raw = row.get(i).map_or("", String::as_str);
            let text = truncate_cell(raw, w, truncate);
            if *right_align.get(i).unwrap_or(&false) {
                let _ = write!(out, "{text:>w$}");
            } else {
                let _ = write!(out, "{text:<w$}");
            }
        }
        out.push('\n');
    }

    out
}

fn truncate_cell(text: &str, max_chars: usize, mode: TruncateMode) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return chars.iter().take(max_chars).collect();
    }
    let keep = max_chars - 3;
    match mode {
        TruncateMode::End => {
            let head: String = chars.iter().take(keep).collect();
            format!("{head}...")
        }
        TruncateMode::Beginning => {
            let skip = chars.len().saturating_sub(keep);
            let tail: String = chars.iter().skip(skip).collect();
            format!("...{tail}")
        }
    }
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lines = Vec::new();
    for chunk in chars.chunks(width.max(1)) {
        lines.push(chunk.iter().collect());
    }
    lines
}

fn empty_view_message(title: &str) -> String {
    format!(
        "\n{title}\n{}\n\nNo events found.\n",
        "-".repeat(title.len())
    )
}

fn opt_str(event: &RecordedEvent, field: &str) -> String {
    event
        .get_str(field)
        .filter(|s| !s.is_empty())
        .map_or_else(|| "N/A".to_string(), ToString::to_string)
}

fn field_display_str(event: &RecordedEvent, field: &str) -> String {
    match event.get(field) {
        None | Some(Value::Null) => "N/A".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Boolean(b)) => b.to_string(),
        Some(v) => v
            .as_i64()
            .map_or_else(|| "N/A".to_string(), |n| n.to_string()),
    }
}

fn class_field_name(event: &RecordedEvent, field: &str) -> String {
    event
        .get(field)
        .and_then(Value::as_struct)
        .and_then(|sv| sv.get_str("name"))
        .map_or_else(|| "N/A".to_string(), format_jvm_class_name)
}

fn top_frame_label(event: &RecordedEvent) -> String {
    event
        .stack_trace()
        .and_then(|st| st.frames.into_iter().next())
        .map_or_else(|| "N/A".to_string(), |f| f.format_method())
}

fn format_grouped_int(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if neg {
        out.push('-');
    }
    out.chars().rev().collect()
}
