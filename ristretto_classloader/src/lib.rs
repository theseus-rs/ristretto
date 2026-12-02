//! # Ristretto `ClassLoader`
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs-ristretto)
//! [![License](https://img.shields.io/crates/l/ristretto_classloader)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! Implementation of a [JVM Class Loader](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html)
//! that is used to load Java classes. Classes can be loaded from the file system or from a URL;
//! jar and modules are supported.  A runtime Java class loader can be created from a LTS version of
//! [AWS Corretto](https://github.com/corretto).  The runtime class loader will download and install
//! the requested version of Corretto and create a class loader that can be used to load Java
//! classes.
//!
//! The AWS Corretto runtime is installed in the following directory:
//!
//! - Unix: `$HOME/.ristretto/<version>`
//! - Windows: `%USERPROFILE%\.ristretto\<version>`
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_classloader::{runtime, ClassLoader, JavaStr, Result};
//! use std::sync::Arc;
//!
//! #[tokio::main(flavor = "current_thread")]
//! async fn main() -> Result<()> {
//!     let (_java_home, java_version, class_loader) = runtime::version_class_loader("21").await?;
//!     let class_name = "java.util.HashMap";
//!     println!("Loading {class_name} from Java version {java_version}");
//!     let class = class_loader.load(JavaStr::try_from_str(class_name)?).await?;
//!     println!("{class:?}");
//!     Ok(())
//! }
//! ```
//!
//! ## Feature flags
//!
//! `ristretto_classloader` uses feature flags to address compile time and binary size uses.
//!
//! The following features are available:
//!
//! | Name                       | Description                                    | Default? |
//! |----------------------------|------------------------------------------------|----------|
//! | `tls-native-tls`           | Enables Native TLS support                     | No       |
//! | `tls-rustls-aws-lc-rs`     | Enables Rustls with the AWS-LC crypto provider | No       |
//! | `tls-rustls-ring`          | Enables Rustls with the Ring crypto provider   | Yes      |
//! | `url`                      | Enables URL class path entries on native hosts | No       |

#![deny(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::indexing_slicing,
        clippy::panic_in_result_fn,
        clippy::unreachable,
        reason = "unit tests use direct fixture indexing, assertions with Result-returning tests, and unreachable pattern guards"
    )
)]

mod array_elements;
mod reference_write_guard;
pub use reference_write_guard::ReferenceWriteGuardExt;
mod card_set;
pub use array_elements::ArrayElements;
mod class;
mod class_loader;
mod class_loader_type;
mod class_path;
mod class_path_entry;
mod error;
mod field;
mod loading_constraints;
mod method;
pub mod module;
mod object;
mod reference;
pub mod runtime;
#[cfg(not(target_family = "wasm"))]
mod tls;
mod value;

pub use class::{
    Class, InitializationAction, InitializationState, JavaReferenceField, MethodResolutionError,
    POLYMORPHIC_METHODS, ResolvedMethod,
};
pub use class_loader::ClassLoader;
pub use class_loader_type::ClassLoaderType;
pub use class_path::ClassPath;
pub use class_path_entry::{ClassPathEntry, Manifest, Memory, manifest};
pub use error::{Error, Result};
pub use field::Field;
pub use method::Method;
pub use object::Object;
pub use reference::{ObjectArray, Reference};
pub use ristretto_classfile::{BaseType, FieldAccessFlags, FieldType, JavaStr, MethodAccessFlags};
pub use runtime::{
    ALL_LTS_VERSIONS, DEFAULT_JAVA_VERSION, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION,
    JAVA_21_VERSION, JAVA_25_VERSION,
};
pub use value::{ReferenceReadProjection, ReferenceWriteProjection, Value};
