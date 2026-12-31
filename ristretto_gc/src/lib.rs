//! # Ristretto GC
//!
//! Generational Immix concurrent mark-region garbage collector for the Ristretto JVM.
//!
//! Features:
//! - Zero global stop-the-world (STW) pauses via asynchronous thread-local handshakes
//! - 4-instruction TLAB bump-pointer allocation into 64 KiB Immix blocks & 256-byte lines
//! - Flat 16-byte [`ObjectHeader`] shared by flat JVM objects/arrays and the Rust [`Gc<T>`] facade
//! - Zero read barrier, 2-instruction flat card-table write barrier (Native) / inline block cards (Wasm32 & Miri),
//!   and guarded SATB pre-write barrier
//! - Same single collector across Native JVM (background workers), `WASIp3`, and Browser Wasm (cooperative `step`)

#![allow(unsafe_code)]
#![cfg_attr(
    all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        not(miri)
    ),
    feature(asm_experimental_arch)
)]

#[doc(hidden)]
pub mod arena;
#[doc(hidden)]
pub mod cell;
#[doc(hidden)]
pub mod clock;
mod collector;
mod config;
mod diagnostics;
mod error;
mod finalizer;
mod gc;
#[doc(hidden)]
pub mod handles;
#[doc(hidden)]
pub mod handshake;
#[doc(hidden)]
pub mod header;
mod histogram;
mod identity;
mod pacing;
#[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
pub mod pause_recorder;
mod root_guard;
mod simd;
#[doc(hidden)]
pub mod sync;
#[doc(hidden)]
pub mod tlab;
mod trace_owner;
mod weak;

pub use collector::{
    ClassUnloadingHook, CollectionKind, GarbageCollector, HeapOwner, HeapVerificationReport,
    SchedulingStatistics, Trace, TraceProgress,
};
pub use config::{Configuration, ConfigurationBuilder, GcRecord, Statistics};
pub use diagnostics::{
    CYCLE_SUMMARY_RING_CAPACITY, CycleSummary, CycleTriggerReason, Diagnostics, TimingStatistics,
};
pub use error::{Error, Result};
pub use finalizer::Finalize;
pub use gc::Gc;
pub use handles::{
    GlobalRootSlot, HandleScope, HandleStorage, RootStatistics, ScopedHandle, ShadowFrame,
};
pub use header::{
    FAST_CLASS_MIRROR_SLOTS, FAST_PRIMARY_DISPLAY_DEPTH, FIRST_DYNAMIC_TYPE_ID, FastInstanceMeta,
    FlatObjectKind, HEADER_SIZE, HeapRef, IS_REFERENCE_BIT, ObjectHeader, TYPE_ID_BOOLEAN_ARRAY,
    TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY, TypeDescriptor, TypeTable,
    align_granule,
};
pub use histogram::LatencyHistogramSnapshot;
pub use identity::ObjectId;
pub use root_guard::GcRootGuard;
pub use tlab::{ExecutionContext, RawDetachState, Tlab};
pub use trace_owner::TraceOwner;
pub use weak::{FlatWeak, GcWeak, ReferenceKind};
