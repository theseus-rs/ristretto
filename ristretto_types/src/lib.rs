//! # Ristretto Types
//!
//! Shared types and traits for the Ristretto JVM implementation. This crate provides the core
//! error types, parameter handling, and value conversion traits used by the VM and intrinsic
//! method implementations.

#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        clippy::unwrap_in_result,
        reason = "tests use assertions and small fixtures returning Result for concise setup"
    )
)]

mod agent;
pub mod array;
mod assertions;
mod assignable;
mod class_registry;
pub mod display;
mod error;
mod frame;
pub mod handles;
mod instrumentation;
mod intrinsic;
mod java_error;
mod java_object;
pub mod method_resolution;
pub mod metrics;
pub mod module_access;
pub mod monitor;
pub mod native_memory;
mod parameters;
mod resource_manager;
mod rust_value;
pub mod sandbox;
mod string_factory;
#[cfg(test)]
mod test_utils;
mod thread;
mod vm;

pub use agent::{
    JdwpOptions, JdwpTransport, JvmtiAgentKind, JvmtiAgentSpec, JvmtiHookRegistry, JvmtiNotifier,
    NativeAgent,
};
pub use assertions::AssertionConfiguration;
pub use assignable::{Assignable, is_assignable_from_sync};
pub use class_registry::{ClassRegistry, PendingUnload, VmExitState};
pub use display::{
    AudioBridge, ClipboardData, CursorKind, DEFAULT_SYSTEM_COLORS, DesktopAction, DisplayBackend,
    DisplayEvent, FileDialogMode, FileDialogRequest, HeadlessDisplayBackend, JsBridge, JsValue,
    Modifiers, MouseButton, Rect, ScreenInfo, ScreenInsets, SelectedFile, TrayIconConfig,
    WindowConfig, WindowGeometry, WindowId, WindowKind, WindowState,
};
pub use error::{Error, Result};
pub use frame::Frame;
pub use instrumentation::{
    AgentCapabilities, AgentEntry, ClassTransformRequest, InstrumentationManager, JavaAgent,
};
pub use intrinsic::{
    AsyncIntrinsicMethod, FastIntrinsicMethod, IntrinsicMetadata, IntrinsicMethod,
    IntrinsicRegistry, StaticIntrinsicRegistry, SyncIntrinsicMethod, intrinsic_version_bit,
};
pub use java_error::JavaError;
pub use java_object::{JavaObject, build_protection_domain_for_class};
pub use metrics::{ThreadMetrics, VmMetrics, WaitingLockInfo};
pub use module_access::{
    ALL_UNNAMED, AccessCheckResult, DefinedModule, ModuleAccess, package_from_class_name,
};
#[cfg(not(target_family = "wasm"))]
pub use native_memory::NativeBacking;
pub use native_memory::{NativeAccessResult, NativeMemory};
pub use parameters::{CallSiteSignature, Parameters};
pub use resource_manager::{ResourceEntry, ResourceManager};
pub use rust_value::{RustValue, ValueConversion};
pub use sandbox::{SandboxMode, SandboxPolicy};
use std::pin::Pin;
pub use string_factory::StringFactory;
pub use thread::{AccessControlStack, PrivilegedFrameGuard, Thread};
pub use vm::{FIRST_NIO_FD, VM};

/// A boxed future type that is `Send` on non-wasm targets and not `Send` on wasm targets.
#[cfg(not(target_family = "wasm"))]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A boxed future type that is `Send` on non-wasm targets and not `Send` on wasm targets.
#[cfg(target_family = "wasm")]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Spawns a `!Send` cooperative task onto the VM's persistent WASI `LocalSet`, allowing
/// background Java threads to be started even when invoked outside an active
/// `LocalSet::run_until` scope.
#[cfg(target_os = "wasi")]
pub struct WasiLocalSpawner {
    spawn_fn: Box<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>,
}

#[cfg(target_os = "wasi")]
impl WasiLocalSpawner {
    /// Creates a new spawner backed by the given VM local scheduler callback.
    #[must_use]
    pub fn new(spawn_fn: impl Fn(BoxFuture<'static, ()>) + Send + Sync + 'static) -> Self {
        Self {
            spawn_fn: Box::new(spawn_fn),
        }
    }

    /// Spawns `future` onto the VM's persistent `LocalSet`.
    pub fn spawn(&self, future: impl Future<Output = ()> + 'static) {
        (self.spawn_fn)(Box::pin(future));
    }
}

#[cfg(target_os = "wasi")]
impl std::fmt::Debug for WasiLocalSpawner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasiLocalSpawner").finish_non_exhaustive()
    }
}
