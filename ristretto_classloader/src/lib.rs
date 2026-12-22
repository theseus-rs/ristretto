//! # Ristretto `ClassLoader`
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs-ristretto)
//! [![License](https://img.shields.io/crates/l/ristretto_classloader)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! Implementation of a [JVM Class Loader](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html)
//! backed by flat Immix-allocated JVM objects and arrays.
//!
//! ## Features
//!
//! - Load classes from directories, JARs, JMODs, `JImage` files, in-memory buffers, and URLs.
//! - Automatic bootstrap of AWS Corretto LTS runtimes (Java 8, 11, 17, 21, and 25).
//! - Flat packed JVM object and array layouts allocated directly on `ristretto_gc`'s Immix heap.
//! - JPMS module graph configuration and class-loading constraint enforcement.
//!
//! ## Example
//!
//! ```rust,no_run
//! use ristretto_classloader::{JavaStr, Result, runtime};
//!
//! #[tokio::main]
//! async fn main() -> Result<()> {
//!     let (_java_home, java_version, class_loader) = runtime::version_class_loader("21").await?;
//!     let class = class_loader
//!         .load(JavaStr::try_from_str("java.util.HashMap")?)
//!         .await?;
//!     println!("Loaded {} on Java {java_version}", class.name());
//!     Ok(())
//! }
//! ```
//!
//! ## Cargo Features
//!
//! | Feature | Default | Description |
//! |---|---|---|
//! | `tls-rustls-aws-lc-rs` | Yes | HTTPS runtime downloads using `rustls` with `aws-lc-rs`. |
//! | `tls-rustls-ring` | No | HTTPS runtime downloads using `rustls` with the `ring` provider. |
//! | `tls-native-tls` | No | HTTPS runtime downloads using the platform native TLS stack. |
//! | `url` | No | Support loading class path entries from HTTP(S) URLs. |

#![deny(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::indexing_slicing,
        clippy::panic_in_result_fn,
        reason = "unit tests use direct fixture indexing and assertions with Result-returning tests"
    )
)]

mod class;
mod class_loader;
mod class_loader_type;
mod class_path;
mod class_path_entry;
mod error;
mod field;
#[doc(hidden)]
pub mod gc_object;
pub mod jfr;
mod loading_constraints;
mod method;
pub mod module;
mod object;
mod reference;
pub mod runtime;
#[cfg(all(test, not(target_family = "wasm")))]
mod test_jar;
#[cfg(not(target_family = "wasm"))]
mod tls;
mod value;

pub use class::{
    Class, FlatFieldKind, InitializationAction, InitializationState, InstanceLayout,
    JavaReferenceField, MethodResolutionError, POLYMORPHIC_METHODS, ResolvedMethod,
    StaticFieldReadGuard, StaticFieldStorage, StaticFieldWriteGuard, VerificationFailure,
};
pub use class_loader::ClassLoader;
pub use class_loader_type::ClassLoaderType;
pub use class_path::ClassPath;
pub use class_path_entry::{
    CdsPackageIndex, CdsPrebuildSeed, ClassPathEntry, Image, Manifest, Memory, manifest,
};
pub use error::{Error, Result};
pub use field::Field;
pub use gc_object::{
    AtomicPrimitiveElement, BorrowedObject, BorrowedReturn, BorrowedValue, ClassHeapValue,
    FastArrayAccess, FastRefStore, FieldLayoutToken, FlatGuard, FlatObjectArray, FlatObjectView,
    FlatRefArrayWriteGuard, FlatReference, FlatReferenceMut, FlatSliceMut, FlatSliceRef, GcObject,
    GcObjectWeak, InstanceLayoutToken, PinnedGcObject, RawFieldValue, RefArrayLayoutToken,
    StringArrayElement, StringLayoutSpec, TlabHashMapSpec,
};
pub use method::Method;
#[doc(hidden)]
pub use method::fast_code::{
    FastCode, FastLookupSwitch, FastOp, FastOpcode, FastTableSwitch,
    INVALID_TARGET as FAST_INVALID_TARGET,
};
pub use object::Object;
pub use reference::{ObjectArray, Reference};
pub use ristretto_classfile::{BaseType, FieldAccessFlags, FieldType, JavaStr, MethodAccessFlags};
pub use runtime::{
    ALL_LTS_VERSIONS, DEFAULT_JAVA_VERSION, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION,
    JAVA_21_VERSION, JAVA_25_VERSION,
};
pub use value::{ReferenceReadProjection, ReferenceWriteProjection, Value};
