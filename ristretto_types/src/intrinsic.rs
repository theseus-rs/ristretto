//! Typed intrinsic registration and duplicate validation.

use crate::{BoxFuture, Error, Parameters, Result};
use ahash::AHashMap;
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21, JAVA_25, Version};
use ristretto_classloader::Value;
use std::sync::Arc;

/// Calling convention for a synchronous intrinsic.
pub type SyncIntrinsicMethod<T> = fn(Arc<T>, Parameters) -> Result<Option<Value>>;
/// Non-suspending fast-path probe for a [`IntrinsicMethod::FastSync`] intrinsic.
///
/// Returns:
/// - `Ok(Some(value))`: handled synchronously with return value `value` (`None` for `void`).
/// - `Ok(None)`: cold path needed; caller must invoke `async_fallback` with the original `Parameters`.
/// - `Err(error)`: failed synchronously with `error`.
pub type TrySyncIntrinsicMethod<T> = fn(&Arc<T>, &Parameters) -> Result<Option<Option<Value>>>;
/// Calling convention for a suspending intrinsic.
pub type AsyncIntrinsicMethod<T> =
    fn(Arc<T>, Parameters) -> BoxFuture<'static, Result<Option<Value>>>;

/// An intrinsic specialized for a particular VM thread implementation.
#[derive(Debug)]
pub enum IntrinsicMethod<T> {
    /// Executes without allocating a future.
    Sync(SyncIntrinsicMethod<T>),
    /// Attempts a non-suspending synchronous fast path and falls back to `async_fallback` only
    /// when `try_sync` returns `Ok(None)` (e.g., cold lazy class mirror materialization).
    FastSync {
        /// Synchronous fast-path attempt.
        try_sync: TrySyncIntrinsicMethod<T>,
        /// Async fallback invoked when `try_sync` returns `Ok(None)`.
        async_fallback: AsyncIntrinsicMethod<T>,
    },
    /// Boxes the future at the registry boundary.
    Async(AsyncIntrinsicMethod<T>),
}

impl<T> Copy for IntrinsicMethod<T> {}
impl<T> Clone for IntrinsicMethod<T> {
    fn clone(&self) -> Self {
        *self
    }
}

/// Registration information for a single intrinsic declaration.
#[derive(Debug)]
pub struct IntrinsicMetadata {
    /// Fully qualified Java signature.
    pub signature: &'static str,
    /// Rust implementation path, for diagnostics.
    pub implementation: &'static str,
    /// Source file relative to the intrinsics crate.
    pub source: &'static str,
    /// Supported release bits: Java 8, 11, 17, 21, and 25, respectively.
    pub versions: u8,
}

impl IntrinsicMetadata {
    /// Whether this declaration applies to the supported release selected by the VM.
    #[must_use]
    pub fn supports(&self, version: &Version) -> bool {
        self.versions & intrinsic_version_bit(version) != 0
    }
}

/// Select the same supported release family as the VM runtime.
#[must_use]
pub fn intrinsic_version_bit(version: &Version) -> u8 {
    match version.major() {
        major if major >= JAVA_25.major() => 16,
        major if major >= JAVA_21.major() => 8,
        major if major >= JAVA_17.major() => 4,
        major if major >= JAVA_11.major() => 2,
        _ => 1,
    }
}

/// A checked registry containing only compiler-enabled entries for one Java release.
#[derive(Debug)]
pub struct IntrinsicRegistry<T> {
    version: Version,
    methods: AHashMap<&'static str, IntrinsicMethod<T>>,
    metadata: AHashMap<&'static str, &'static IntrinsicMetadata>,
}

impl<T> IntrinsicRegistry<T> {
    /// Create an empty registry for a supported release family.
    #[must_use]
    pub fn new(version: &Version) -> Self {
        Self {
            version: *version,
            methods: AHashMap::default(),
            metadata: AHashMap::default(),
        }
    }

    /// Register a compiler-enabled implementation if it supports this release.
    ///
    /// # Errors
    /// Rejects a second active implementation for the same signature without replacing the first.
    pub fn register(
        &mut self,
        metadata: &'static IntrinsicMetadata,
        method: IntrinsicMethod<T>,
    ) -> Result<()> {
        if !metadata.supports(&self.version) {
            return Ok(());
        }
        if let Some(previous) = self.metadata.get(metadata.signature) {
            return Err(Error::InternalError(
                [
                    "Duplicate intrinsic ",
                    metadata.signature,
                    ": ",
                    previous.implementation,
                    " (",
                    previous.source,
                    ") and ",
                    metadata.implementation,
                    " (",
                    metadata.source,
                    ")",
                ]
                .concat(),
            ));
        }
        self.methods.insert(metadata.signature, method);
        self.metadata.insert(metadata.signature, metadata);
        Ok(())
    }

    /// Compiler-confirmed implementations for the selected release.
    #[must_use]
    pub fn methods(&self) -> &AHashMap<&'static str, IntrinsicMethod<T>> {
        &self.methods
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::JAVA_21;

    #[test]
    fn duplicate_registration_keeps_the_original() -> Result<()> {
        static META: IntrinsicMetadata = IntrinsicMetadata {
            signature: "pkg/Example.run()V",
            implementation: "run",
            source: "test.rs",
            versions: 31,
        };
        let mut registry = IntrinsicRegistry::<()>::new(&JAVA_21);
        registry.register(&META, IntrinsicMethod::Sync(|_, _| Ok(None)))?;
        assert!(
            registry
                .register(
                    &META,
                    IntrinsicMethod::Sync(|_, _| Err(Error::InternalError("replaced".into())))
                )
                .is_err()
        );
        let method = registry
            .methods()
            .get(META.signature)
            .expect("registered method");
        if let IntrinsicMethod::Sync(function) = method {
            assert_eq!(function(Arc::new(()), Parameters::default())?, None);
        } else {
            panic!("sync method");
        }
        assert_eq!(registry.methods().len(), 1);
        Ok(())
    }
}
