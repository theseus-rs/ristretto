//! Java compliant `jar` archive library and CLI.
//!
//! `ristretto_jar` provides pure-Rust, WebAssembly-compatible (`wasm32-wasip3` when compiled with
//! `default-features = false`) creation, inspection, extraction, updating, indexing, validation,
//! and JPMS module description/hashing for Java Archive (`.jar`) files.
//!
//! # Examples
//!
//! ```rust
//! use ristretto_jar::{JarBuilder, list_jar_bytes, validate_jar_bytes};
//!
//! let jar_bytes = JarBuilder::new()
//!     .main_class("com.example.Hello")
//!     .add_bytes("hello.txt", b"Hello from JAR!")
//!     .finish_bytes()?;
//!
//! let entries = list_jar_bytes(&jar_bytes)?;
//! assert!(entries.iter().any(|e| e.name == "META-INF/MANIFEST.MF"));
//! assert!(entries.iter().any(|e| e.name == "hello.txt"));
//!
//! let report = validate_jar_bytes(&jar_bytes)?;
//! assert!(report.is_valid());
//! # Ok::<(), ristretto_jar::Error>(())
//! ```

#![forbid(unsafe_code)]

mod archive;
#[cfg(feature = "cli")]
pub mod cli;
mod error;
mod index;
mod manifest;
mod module;
mod timestamp;
mod validate;

pub use archive::{
    ArchiveEvent, Compression, ExtractOptions, HashModulesConfig, JarBuilder, JarEntry,
    UpdateOptions, create_jar, create_jar_bytes, extract_jar, extract_jar_bytes, list_jar,
    list_jar_bytes, list_jar_reader, safe_extract_path, update_jar, update_jar_bytes,
    validate_release_version,
};
pub use error::{Error, Result};
pub use index::{
    INDEX_ENTRY_NAME, generate_index, generate_index_bytes, insert_index_into_jar_bytes,
};
pub use manifest::{
    ADD_EXPORTS, ADD_OPENS, AUTOMATIC_MODULE_NAME, AttributeMap, CLASS_PATH, CONTENT_TYPE,
    CREATED_BY, DEFAULT_CREATED_BY, EXTENSION_NAME, IMPLEMENTATION_TITLE, IMPLEMENTATION_VENDOR,
    IMPLEMENTATION_VERSION, JAVA_BEAN, MAIN_CLASS, MANIFEST_ENTRY_NAME, MANIFEST_VERSION,
    MAX_LINE_BYTES, META_INF_DIR, MULTI_RELEASE, Manifest, SEALED, SHA_256_DIGEST, SHA1_DIGEST,
    SIGNATURE_VERSION, SPECIFICATION_TITLE, SPECIFICATION_VENDOR, SPECIFICATION_VERSION,
    SectionMap,
};
pub use module::{
    MODULE_INFO_ENTRY_NAME, ModuleDescription, ModuleExport, ModuleHashes, ModuleInfoUpdates,
    ModuleOpen, ModuleProvide, ModuleRequire, ModuleResolutionFlags, WarnIfResolved,
    compute_archive_module_hash, compute_archive_module_hash_bytes, compute_module_hashes,
    derive_automatic_module_identity, describe_module, describe_module_bytes, is_valid_module_name,
    module_name_from_bytes, parse_module_info_description, update_module_info_bytes,
};
pub use timestamp::{JarTimestamp, format_zip_datetime_verbose};
pub use validate::{
    ValidationIssue, ValidationReport, ValidationSeverity, is_valid_jar_entry_name, validate_jar,
    validate_jar_bytes,
};
