//! Compiler-confirmed compile-time static registries shared by VMs selecting the same release.
use crate::Thread;
use ristretto_classfile::Version;
use ristretto_types::StaticIntrinsicRegistry;

#[must_use]
pub(crate) fn static_registry(version: Version) -> StaticIntrinsicRegistry<Thread> {
    let entries = ristretto_intrinsics::static_entries::<Thread>(&version);
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    let overrides = crate::measurement::ENTRIES;
    #[cfg(not(all(feature = "pause-recorder", target_has_atomic = "64")))]
    let overrides = &[];
    StaticIntrinsicRegistry::with_overrides(entries, overrides)
}
