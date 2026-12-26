//! # Ristretto Intrinsics
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs-ristretto)
//! [![License](https://img.shields.io/crates/l/ristretto_intrinsics)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! This crate provides intrinsics methods for the Ristretto VM.

#![deny(unsafe_code)]
// The test VM's recursive Thread and Frame types need more depth for Send and Sync checks.
#![cfg_attr(test, recursion_limit = "256")]
#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        reason = "intrinsic unit tests use assertions in Result-returning tests"
    )
)]
#![cfg_attr(
    all(test, not(target_family = "wasm")),
    expect(
        clippy::expect_used,
        reason = "native intrinsic unit tests use fixture setup expects"
    )
)]

#[cfg(test)]
pub(crate) mod test;

/// Methods from the Apple-specific packages
#[cfg(target_os = "macos")]
pub mod apple;
/// Filesystem helpers with platform-appropriate async backends.
mod async_fs;
mod bounds;
mod registry;
#[doc(hidden)]
pub use registry::signatures_for_os;
pub use registry::{register, static_entries};
/// Methods from the COM-related packages
pub mod com;
/// Bridge for VM-managed native memory and foreign host pointers
pub(crate) mod foreign_memory;
/// Core Java standard library methods
pub mod java;
/// JDK-specific internal methods
pub mod jdk;
/// Host locale detection
mod locale;
/// Shared JMX, management, diagnostic command, and PerfData helpers.
pub(crate) mod management;
/// Dynamic native-library support shared with the VM.
pub mod native_library;
mod net_helpers;
/// Methods from Ristretto clean-room bridge packages (Applets & JNLP)
pub mod org;
/// Methods for handling Java properties
pub mod properties;
/// VM-level sandbox enforcement helpers for Applets and JNLP
pub(crate) mod sandbox;
/// Methods from Sun packages
pub mod sun;

// Re-export specific functions needed by the VM
pub use java::lang::invoke::methodhandle::call_method_handle_target;
pub use java::lang::object::get_monitor_id;
pub use sun::tools::attach::has_active_attach_listener;
