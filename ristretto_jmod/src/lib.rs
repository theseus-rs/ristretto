//! Java compliant `jmod` archive library and CLI.
//!
//! `ristretto_jmod` reads, inspects, creates, extracts, and hashes `OpenJDK` `.jmod` module
//! archives in pure Rust (`#![forbid(unsafe_code)]`).
//!
//! # Container Format
//!
//! A `JMOD` file consists of a 4-byte magic header ([`JMOD_MAGIC`] = `b"JM\x01\x00"`, version
//! `1.0`) immediately followed by a self-contained `ZIP` archive containing entries under the
//! seven standard [`JmodSection`] prefixes (`classes/`, `conf/`, `include/`, `legal/`, `man/`,
//! `bin/`, and `lib/`).
//!
//! # Library Usage
//!
//! ```rust,no_run
//! use ristretto_jmod::{JmodArchive, JmodSection};
//!
//! let mut archive = JmodArchive::open("java.logging.jmod")?;
//! let description = archive.module_description()?;
//! println!("{}", description.describe());
//!
//! for entry in archive.section_entries(JmodSection::Classes)? {
//!     println!("{}", entry.full_name());
//! }
//! # Ok::<(), ristretto_jmod::Error>(())
//! ```

#![forbid(unsafe_code)]

mod archive;
mod builder;
#[cfg(feature = "cli")]
pub mod cli;
mod error;
mod exclude;
mod hash;
mod module_info;
mod section;

pub use archive::{JmodArchive, check_magic, validate_magic};
pub use builder::{
    CompressionLevel, CreateOptions, CreateReport, EntryTimestamp, JmodBuilder, create_jmod,
};
pub use error::{Error, Result};
pub use exclude::ExcludePattern;
pub use hash::{
    HASH_ALGORITHM, HashOptions, HashResult, compute_jmod_hash, compute_modular_jar_hash,
    hash_modules,
};
pub use module_info::{
    DO_NOT_RESOLVE_BY_DEFAULT, DescribeOutput, ModuleDescription, ModuleExports, ModuleHashes,
    ModuleInfoPatch, ModuleOpens, ModuleProvides, ModuleRequires, ModuleResolution,
    WARN_DEPRECATED, WARN_DEPRECATED_FOR_REMOVAL, WARN_INCUBATING, WarnIfResolved,
    patch_module_info, validate_module_version,
};
pub use section::{
    JMOD_HEADER_LEN, JMOD_MAGIC, JMOD_MAJOR_VERSION, JMOD_MINOR_VERSION, JmodEntry, JmodSection,
};
