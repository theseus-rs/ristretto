//! # Ristretto `JImage`
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs/ristretto)
//! [![License](https://img.shields.io/crates/l/ristretto_jimage)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! `JImage` is the file format introduced in Java 9 to store Java runtime modules and resources
//! (`$JAVA_HOME/lib/modules`). This crate provides an `OpenJDK`-compatible `JImage` reader,
//! writer, ZIP resource compressor/decompressor, inspection/extraction/verification library API,
//! and `jimage` command-line utility.
//!
//! # Examples
//!
//! Reading from an existing `JImage`:
//!
//! ```rust,no_run
//! use ristretto_jimage::Image;
//! use std::path::PathBuf;
//!
//! fn main() -> ristretto_jimage::Result<()> {
//!     // Typically found at $JAVA_HOME/lib/modules
//!     let path = PathBuf::from("/path/to/java/lib/modules");
//!     let image = Image::from_file(&path)?;
//!     let resource_name = "/java.base/java/lang/Object.class";
//!     let resource = image.get_resource(resource_name)?;
//!     assert_eq!(resource_name, resource.full_name());
//!     Ok(())
//! }
//! ```
//!
//! Writing a new `OpenJDK`-compatible `JImage` with optional ZIP compression:
//!
//! ```rust
//! use ristretto_jimage::{Compression, Endian, Image, ImageWriter};
//!
//! fn main() -> ristretto_jimage::Result<()> {
//!     let mut writer = ImageWriter::new()
//!         .endian(Endian::Little)
//!         .compression(Compression::ZIP_DEFAULT);
//!     writer.add_resource("/demo.mod/hello/World.txt", b"hello".to_vec())?;
//!     let bytes = writer.to_bytes()?;
//!
//!     let image = Image::from_bytes(bytes)?;
//!     let resource = image.get_resource("/demo.mod/hello/World.txt")?;
//!     assert_eq!(resource.data(), b"hello");
//!     Ok(())
//! }
//! ```

#![cfg_attr(
    test,
    expect(
        clippy::indexing_slicing,
        clippy::panic_in_result_fn,
        reason = "unit tests use direct fixture indexing and assertions with Result-returning tests"
    )
)]

mod attribute;
mod byte_source;
#[cfg(feature = "cli")]
pub mod cli;
mod compression;
mod error;
#[cfg(feature = "cli")]
mod filter;
mod header;
mod image;
mod index;
mod operations;
mod resource;
#[cfg(test)]
mod test_utils;
mod writer;

pub use compression::Compression;
pub use error::{Error, Result};
#[cfg(feature = "cli")]
pub use filter::IncludeFilter;
pub use image::{Endian, Image, ImageIterator};
pub use operations::{
    EntryInfo, ExtractReport, ImageInfo, ListOptions, format_list, is_tree_info_resource,
};
#[cfg(feature = "cli")]
pub use operations::{VerifyFailure, VerifyReport};
pub use resource::Resource;
pub use writer::{ImageBuilder, ImageWriter, ResourceEntry};
