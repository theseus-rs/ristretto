//! # Intrinsic Methods Module
//!
//! This module contains the registry and lookup functionality for intrinsic method
//! implementations. Built-in implementations live in the `ristretto_intrinsics` crate, while
//! embedders may register additional native-only custom implementations via
//! [`CustomIntrinsic`] and [`ConfigurationBuilder`](crate::ConfigurationBuilder).

/// Custom runtime-registered intrinsic handlers and signature validation
mod custom;
/// Mapping of intrinsic method names to their implementations
mod intrinsics;
/// Registry for storing and retrieving intrinsic method implementations
mod registry;

pub use custom::CustomIntrinsic;
pub(crate) use custom::{
    BoundIntrinsic, validate_custom_intrinsic_signature, validate_custom_return,
};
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
pub(crate) use custom::{SyncCustomHandler, validate_custom_return_kind};
/// Re-export the `MethodRegistry` for use by other modules in the VM
pub use registry::{AsyncIntrinsicMethod, IntrinsicMethod, MethodRegistry, SyncIntrinsicMethod};
