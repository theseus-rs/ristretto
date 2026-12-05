//! JVM Tool Interface (JVMTI) runtime engine and native agent loader.
//!
//! Provides both an ergonomic in-process Rust JVMTI API ([`JvmtiEnv`]) and a C-ABI `JavaVM` /
//! `jvmtiEnv` bridge for loading native `-agentpath` and `-agentlib` agents on non-WASM targets.

mod capabilities;
mod env;
mod error;
mod events;
mod manager;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod native_abi;

pub use capabilities::JvmtiCapabilities;
pub(crate) use env::class_signature;
pub use env::{
    JVMTI_CLASS_STATUS_ARRAY, JVMTI_CLASS_STATUS_ERROR, JVMTI_CLASS_STATUS_INITIALIZED,
    JVMTI_CLASS_STATUS_PREPARED, JVMTI_CLASS_STATUS_PRIMITIVE, JVMTI_CLASS_STATUS_VERIFIED,
    JVMTI_THREAD_STATE_ALIVE, JVMTI_THREAD_STATE_BLOCKED_ON_MONITOR_ENTER,
    JVMTI_THREAD_STATE_INTERRUPTED, JVMTI_THREAD_STATE_RUNNABLE, JVMTI_THREAD_STATE_SUSPENDED,
    JVMTI_THREAD_STATE_TERMINATED, JVMTI_THREAD_STATE_WAITING,
    JVMTI_THREAD_STATE_WAITING_INDEFINITELY, JVMTI_THREAD_STATE_WAITING_WITH_TIMEOUT,
    JVMTI_VERSION_1_2, JVMTI_VERSION_21, JvmtiEnv, JvmtiFrameInfo, JvmtiLocalVariableEntry,
    JvmtiThreadInfo,
};
#[cfg(not(target_family = "wasm"))]
pub(crate) use env::{collect_loaded_classes, extract_generic_signature};
pub use error::{JvmtiError, JvmtiResult};
pub use events::{
    BreakpointKey, FieldWatchKey, JvmtiCallback, JvmtiEvent, JvmtiEventCallbacks, JvmtiEventData,
    JvmtiLocation, JvmtiPhase, StepDepth, StepSize, StepState,
};
pub use manager::JvmtiManager;
#[cfg(not(target_family = "wasm"))]
pub(crate) use manager::SuspendedInvokeRequest;
pub(crate) use manager::{
    PendingThreadAction, SuspendedInvokeError, ThreadDebugState, any_field_watches_active,
};
