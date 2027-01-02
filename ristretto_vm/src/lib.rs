//! # Ristretto VM
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs-ristretto)
//! [![License](https://img.shields.io/crates/l/ristretto_vm)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! Ristretto VM is a Java Virtual Machine implementation written in pure Rust. It executes Java
//! bytecode by interpreting class files loaded through the Ristretto classloader.
//!
//! ## Features
//!
//! - Bytecode interpretation with no dependencies on existing JVM implementations
//! - Pure Rust implementation for memory safety and performance
//! - Support for Java class loading and execution (Java 8 through 25)
//! - Configurable VM parameters and JPMS module system
//! - Fast-path Cranelift JIT compilation (`x86_64`, `aarch64`, `riscv64`) with inline TLAB
//!   allocation, write barriers, inline caches, and bounded callee inlining
//! - Generational Immix garbage collector with zero-STW concurrent mark-sweep
//!
//! ## Cargo Features
//!
//! - `audio` (default): enables `javax.sound` audio support.
//! - `tls-rustls-aws-lc-rs` (default): TLS backed by `rustls` + `aws-lc-rs`.
//! - `tls-rustls-ring`: TLS backed by `rustls` + `ring`.
//! - `tls-native-tls`: TLS backed by the platform's native TLS stack.
//! - `url`: enables URL-based classpath loading.
//! - `startup-trace`: enables startup phase tracing diagnostics.
//! - `execution-profile`: enables opt-in JIT/interpreter method execution profiling.
//! - `pause-recorder`: cross-platform bounded mutator stall telemetry recorder.
//! - `execution-measurement`: combines `execution-profile` and `pause-recorder` for bounded
//!   measurement windows.
//!
//! ## Runtime requirements
//!
//! The JIT subsystem requires a multi-thread `tokio` runtime (e.g.
//! `#[tokio::main(flavor = "multi_thread")]` or
//! `tokio::runtime::Builder::new_multi_thread()`). This is because JIT-emitted helper
//! functions are invoked from native code and must bridge back into async class loading via
//! `tokio::task::block_in_place`, which is only valid on a multi-thread runtime. If the VM is
//! constructed under a current-thread runtime, the JIT is automatically disabled and a warning
//! is emitted; the VM falls back to the interpreter.
//!
//! ## Examples
//!
//! ```rust,no_run
//! use ristretto_vm::{ClassPath, ConfigurationBuilder, VM};
//!
//! # #[tokio::main]
//! # async fn main() -> ristretto_vm::Result<()> {
//! // Create a VM configuration
//! let configuration = ConfigurationBuilder::new()
//!     .class_path(ClassPath::from(&["/path/to/classes"]))
//!     .main_class("HelloWorld")
//!     .build()?;
//!
//! // Create the VM instance
//! let vm = VM::new(configuration).await?;
//!
//! // Execute main method of HelloWorld
//! let _ = vm.invoke_main(&[] as &[&str]).await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Custom Native Intrinsics
//!
//! Java `native` methods can be bound directly to Rust functions or stateful closures via
//! [`ConfigurationBuilder::add_sync_intrinsic`], [`ConfigurationBuilder::add_async_intrinsic`],
//! or [`ConfigurationBuilder::add_intrinsics`]. Handlers can share typed per-VM state via
//! [`ConfigurationBuilder::add_resource`] and [`VM::resource_manager`].
//!
//! ```rust,no_run
//! use ristretto_vm::{ClassPath, ConfigurationBuilder, Parameters, Result, Thread, VM, Value};
//! use std::sync::Arc;
//!
//! async fn async_double(_thread: Arc<Thread>, mut params: Parameters) -> Result<Option<Value>> {
//!     let x = params.pop_int()?;
//!     Ok(Some(Value::Int(x * 2)))
//! }
//!
//! # #[tokio::main]
//! # async fn main() -> Result<()> {
//! let configuration = ConfigurationBuilder::new()
//!     .class_path(ClassPath::from(&["/path/to/classes"]))
//!     .add_sync_intrinsic("dev/example/Bridge.add(II)I", |_thread, mut params| {
//!         let b = params.pop_int()?;
//!         let a = params.pop_int()?;
//!         Ok(Some(Value::Int(a + b)))
//!     })
//!     .add_async_intrinsic("dev/example/Bridge.doubleAsync(I)I", async_double)
//!     .build()?;
//! let _vm = VM::new(configuration).await?;
//! # Ok(())
//! # }
//! ```
//!
//! Custom intrinsics cannot override non-native Java methods (resulting in
//! [`JavaError::LinkageError`]) and cannot reimplement existing built-in intrinsics active in the
//! VM's Java release (resulting in [`Error::ConfigurationError`]).

#![deny(unsafe_code)]
// Resolving Send for the nested invokedynamic futures requires additional trait solver depth.
#![recursion_limit = "256"]
#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        reason = "unit tests use assertions in Result-returning async tests"
    )
)]

mod call_site_cache;
pub mod cds;
mod configuration;
#[cfg(all(feature = "execution-measurement", target_has_atomic = "64"))]
pub mod execution_measurement;
#[cfg(feature = "execution-profile")]
pub mod execution_profile;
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
mod fast_jit;
mod field_ref_cache;
mod flat_fast;
mod frame;
mod instruction;
mod intrinsic_methods;
#[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
mod measurement;

pub use intrinsic_methods::{
    AsyncIntrinsicMethod, CustomIntrinsic, IntrinsicMethod, MethodRegistry, SyncIntrinsicMethod,
};
mod java_object;
pub mod jdwp;
mod jit;
pub mod jni;
pub mod jvmti;
mod local_scheduler;
mod local_variables;
mod method_ref_cache;
mod module_system;
pub mod monitor;
mod native_stack;
mod operand_stack;
mod reference_cache;
mod reg_vm;
mod rust_value;
pub mod startup_trace;
mod string_pool;
#[cfg(test)]
pub(crate) mod test;
mod thread;
mod vm;

pub use cds::{CdsArchiveStats, ShareMode, validate_cds_archive_bytes};
pub use configuration::{
    AssertionConfiguration, Configuration, ConfigurationBuilder, JavaAgent, JdwpOptions,
    JdwpTransport, JvmtiAgentKind, JvmtiAgentSpec, MainModule, ModuleExport, ModuleOpens,
    ModulePatch, ModuleRead, NativeAgent, VerifyMode, parse_memory_size,
};
#[cfg(target_family = "wasm")]
pub use fast_jit::set_coop_turn_deadline;
pub(crate) use frame::Frame;
pub use java_object::JavaObject;
pub(crate) use local_variables::LocalVariables;
pub use module_system::{ALL_UNNAMED, AccessCheckResult, DefinedModule, ModuleSystem};
pub(crate) use operand_stack::OperandStack;
pub use ristretto_classloader::{
    Class, ClassLoader, ClassPath, ClassPathEntry, DEFAULT_JAVA_VERSION, Memory, Object, Reference,
    Value,
};
#[cfg(all(feature = "gui-core", not(target_family = "wasm")))]
pub use ristretto_gui::run_with_gui;
#[cfg(feature = "gui-core")]
pub use ristretto_gui::{
    HostBridgeDisplayBackend, VirtualDisplayBackend, detect_headful_environment,
};
#[cfg(all(feature = "gui-native", not(target_family = "wasm")))]
pub use ristretto_gui::{NativeDisplayBackend, NativeGuiHandle};
#[cfg(target_family = "wasm")]
pub use ristretto_jit::fast::WasmJitHost;
pub use ristretto_types::{
    AudioBridge, BoxFuture, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
    Error, FileDialogMode, FileDialogRequest, HeadlessDisplayBackend, JavaError, JsBridge, JsValue,
    Modifiers, MouseButton, Parameters, Rect, ResourceManager, Result, RustValue, SandboxMode,
    SandboxPolicy, ScreenInfo, ScreenInsets, SelectedFile, TrayIconConfig, ValueConversion,
    WindowConfig, WindowGeometry, WindowId, WindowKind, WindowState,
};
pub use thread::Thread;
pub use vm::VM;

/// Bounds glibc per-thread malloc arenas on Linux GNU targets when `MALLOC_ARENA_MAX` is unset.
///
/// Prevents multi-threaded JVM workloads (Tokio, JIT, GC, and native libraries) from retaining
/// dozens of 64 MiB per-thread native heap arenas.
#[cfg_attr(
    all(target_os = "linux", target_env = "gnu", not(miri)),
    expect(
        unsafe_code,
        reason = "calls glibc mallopt(M_ARENA_MAX, 4) during startup before spawning worker threads"
    )
)]
pub fn tune_native_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu", not(miri)))]
    {
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            // SAFETY: `mallopt(M_ARENA_MAX, 4)` is a standard glibc process-wide tuning call safe
            // to invoke during startup before spawning worker threads.
            unsafe {
                let _ = libc::mallopt(libc::M_ARENA_MAX, 4);
            }
        }
    }
}
