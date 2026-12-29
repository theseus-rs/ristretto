//! Typed intrinsic registration and duplicate validation.

use crate::{BoxFuture, Error, Parameters, Result};
use ahash::AHashMap;
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21, JAVA_25, Version};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Value};
use std::sync::Arc;

/// Calling convention for a synchronous intrinsic.
pub type SyncIntrinsicMethod<T> = fn(Arc<T>, Parameters) -> Result<Option<Value>>;
/// Zero-allocation, borrowed-reference fast-path probe for a [`IntrinsicMethod::SyncFast`] or
/// [`IntrinsicMethod::AsyncFast`] intrinsic.
///
/// Receives `&Arc<T>` and caller-rooted `&[BorrowedValue<'_>]` (zero `Arc<Thread>` clone, zero
/// `Arc<GarbageCollector>` clone, zero `GlobalRoots` registration/removal).
///
/// Returns:
/// - `Ok(Some(ret))`: handled synchronously with return value `ret`.
/// - `Ok(None)`: cold path needed; caller falls back to the owning `fallback` / `async_fallback`.
/// - `Err(error)`: failed synchronously with `error`.
pub type FastIntrinsicMethod<T> =
    fn(&Arc<T>, &[BorrowedValue<'_>]) -> Result<Option<BorrowedReturn>>;
/// Calling convention for a suspending intrinsic.
pub type AsyncIntrinsicMethod<T> =
    fn(Arc<T>, Parameters) -> BoxFuture<'static, Result<Option<Value>>>;

/// An intrinsic specialized for a particular VM thread implementation.
#[derive(Debug)]
pub enum IntrinsicMethod<T> {
    /// Executes without allocating a future.
    Sync(SyncIntrinsicMethod<T>),
    /// Synchronous intrinsic with a zero-refcount borrowed fast path and an owning sync fallback.
    SyncFast {
        /// Borrowed-reference fast path.
        try_fast: FastIntrinsicMethod<T>,
        /// Owning synchronous fallback invoked when `try_fast` returns `Ok(None)`.
        fallback: SyncIntrinsicMethod<T>,
    },
    /// Async intrinsic with a non-suspending borrowed fast path and an async fallback (e.g.,
    /// `Object.getClass()` when the `Class` mirror is already materialized).
    AsyncFast {
        /// Borrowed-reference synchronous fast path.
        try_fast: FastIntrinsicMethod<T>,
        /// Async fallback invoked when `try_fast` returns `Ok(None)`.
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

/// Zero-allocation, compile-time sorted static registry of compiler-confirmed intrinsics.
///
/// Stores a `&'static` slice sorted lexicographically by Java signature in `.rodata` (plus an
/// optional tiny static override slice for optional telemetry hooks), eliminating startup heap
/// allocation and hash-table population while preserving O(log N) lookup.
#[derive(Debug)]
pub struct StaticIntrinsicRegistry<T: 'static> {
    entries: &'static [(&'static str, IntrinsicMethod<T>)],
    overrides: &'static [(&'static str, IntrinsicMethod<T>)],
}

impl<T: 'static> Copy for StaticIntrinsicRegistry<T> {}
impl<T: 'static> Clone for StaticIntrinsicRegistry<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: 'static> StaticIntrinsicRegistry<T> {
    /// Construct a static registry backed by a compile-time sorted slice.
    #[must_use]
    pub const fn new(entries: &'static [(&'static str, IntrinsicMethod<T>)]) -> Self {
        Self {
            entries,
            overrides: &[],
        }
    }

    /// Construct a static registry with an additional small override slice checked first.
    #[must_use]
    pub const fn with_overrides(
        entries: &'static [(&'static str, IntrinsicMethod<T>)],
        overrides: &'static [(&'static str, IntrinsicMethod<T>)],
    ) -> Self {
        Self { entries, overrides }
    }

    /// Look up an intrinsic implementation by fully qualified signature without allocating.
    #[inline]
    #[must_use]
    pub fn get(&self, signature: &str) -> Option<&'static IntrinsicMethod<T>> {
        for (key, method) in self.overrides {
            if *key == signature {
                return Some(method);
            }
        }
        let idx = self
            .entries
            .binary_search_by_key(&signature, |&(k, _)| k)
            .ok()?;
        self.entries.get(idx).map(|(_, method)| method)
    }

    /// Returns the total number of registered intrinsic entries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len() + self.overrides.len()
    }

    /// Returns `true` if the registry contains no entries.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.overrides.is_empty()
    }

    /// Returns the underlying compile-time sorted entries slice.
    #[must_use]
    pub const fn entries(&self) -> &'static [(&'static str, IntrinsicMethod<T>)] {
        self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::JAVA_21;

    #[expect(clippy::unnecessary_wraps)]
    fn sync_none(_thread: Arc<()>, _params: Parameters) -> Result<Option<Value>> {
        Ok(None)
    }

    #[expect(clippy::unnecessary_wraps)]
    fn sync_one(_thread: Arc<()>, _params: Parameters) -> Result<Option<Value>> {
        Ok(Some(Value::Int(1)))
    }

    #[expect(clippy::unnecessary_wraps)]
    fn sync_nine(_thread: Arc<()>, _params: Parameters) -> Result<Option<Value>> {
        Ok(Some(Value::Int(9)))
    }

    #[test]
    fn duplicate_registration_keeps_the_original() -> Result<()> {
        static META: IntrinsicMetadata = IntrinsicMetadata {
            signature: "pkg/Example.run()V",
            implementation: "run",
            source: "test.rs",
            versions: 31,
        };
        let mut registry = IntrinsicRegistry::<()>::new(&JAVA_21);
        registry.register(&META, IntrinsicMethod::Sync(sync_none))?;
        assert!(
            registry
                .register(&META, IntrinsicMethod::Sync(sync_one))
                .is_err()
        );
        let method = registry
            .methods()
            .get(META.signature)
            .expect("registered method");
        assert!(matches!(method, IntrinsicMethod::Sync(_)));
        if let IntrinsicMethod::Sync(function) = method {
            assert_eq!(function(Arc::new(()), Parameters::default())?, None);
        }
        assert_eq!(registry.methods().len(), 1);
        Ok(())
    }

    #[test]
    fn test_version_bits_filtering_clone_and_static_registry() -> Result<()> {
        use ristretto_classfile::JAVA_8;

        static ONLY_JAVA_8: IntrinsicMetadata = IntrinsicMetadata {
            signature: "pkg/Legacy.run()V",
            implementation: "legacy",
            source: "legacy.rs",
            versions: 1,
        };
        static ENTRIES: &[(&str, IntrinsicMethod<()>)] = &[
            ("a/A.m()V", IntrinsicMethod::Sync(sync_none)),
            ("b/B.m()V", IntrinsicMethod::Sync(sync_one)),
        ];
        static OVERRIDES: &[(&str, IntrinsicMethod<()>)] =
            &[("a/A.m()V", IntrinsicMethod::Sync(sync_nine))];

        assert_eq!(intrinsic_version_bit(&JAVA_8), 1);
        assert_eq!(intrinsic_version_bit(&JAVA_11), 2);
        assert_eq!(intrinsic_version_bit(&JAVA_17), 4);
        assert_eq!(intrinsic_version_bit(&JAVA_21), 8);
        assert_eq!(intrinsic_version_bit(&JAVA_25), 16);

        let mut registry = IntrinsicRegistry::<()>::new(&JAVA_25);
        registry.register(&ONLY_JAVA_8, IntrinsicMethod::Sync(sync_none))?;
        assert!(registry.methods().is_empty());

        let sync_method: IntrinsicMethod<()> = IntrinsicMethod::Sync(sync_none);
        #[expect(clippy::clone_on_copy, reason = "explicitly tests Clone impl")]
        let cloned_method = sync_method.clone();
        assert!(matches!(cloned_method, IntrinsicMethod::Sync(_)));

        let empty = StaticIntrinsicRegistry::<()>::new(&[]);
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(empty.get("missing").is_none());

        let static_reg = StaticIntrinsicRegistry::new(ENTRIES);
        #[expect(clippy::clone_on_copy, reason = "explicitly tests Clone impl")]
        let static_clone = static_reg.clone();
        assert!(!static_clone.is_empty());
        assert_eq!(static_clone.len(), 2);
        assert_eq!(static_clone.entries().len(), 2);
        if let Some(IntrinsicMethod::Sync(func)) = static_clone.get("b/B.m()V") {
            assert_eq!(
                func(Arc::new(()), Parameters::default())?,
                Some(Value::Int(1))
            );
        }
        assert!(static_clone.get("c/C.m()V").is_none());

        let with_ov = StaticIntrinsicRegistry::with_overrides(ENTRIES, OVERRIDES);
        assert_eq!(with_ov.len(), 3);
        let overridden = with_ov.get("a/A.m()V").expect("override hit");
        assert!(matches!(overridden, IntrinsicMethod::Sync(_)));
        if let IntrinsicMethod::Sync(func) = overridden {
            assert_eq!(
                func(Arc::new(()), Parameters::default())?,
                Some(Value::Int(9))
            );
        }
        assert!(with_ov.get("b/B.m()V").is_some());
        assert!(with_ov.get("z/Z.m()V").is_none());
        Ok(())
    }
}
