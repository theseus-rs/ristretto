//! Configurations used by the owner-binding regressions.
use ristretto_gc::{Configuration, GarbageCollector};
use std::sync::Arc;

pub fn collectors() -> impl Iterator<Item = Arc<GarbageCollector>> {
    std::iter::once(GarbageCollector::with_config(
        Configuration::builder()
            .diagnostics(true)
            .allocation_threshold(usize::MAX)
            .build(),
    ))
}
