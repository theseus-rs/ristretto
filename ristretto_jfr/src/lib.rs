//! # Ristretto JFR
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Benchmarks](https://img.shields.io/badge/%F0%9F%93%88_Benchmarks-blue)](https://theseus-rs.github.io/ristretto/benchmarks/)
//! [![License](https://img.shields.io/crates/l/ristretto_jfr)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! Pure-Rust Java Flight Recorder (JFR) v2 binary recording library and OpenJDK-compatible `jfr`
//! command-line tool.
//!
//! ## Capabilities
//!
//! - **Binary JFR v2 Parser**: Decodes 68-byte chunk headers, multi-chunk recordings, LEB128 and
//!   uncompressed records, full `MetadataDescriptor` schemas (types, fields, annotations, settings,
//!   and locale regions), backward-linked Checkpoint constant pools, and typed [`RecordedEvent`]s.
//! - **Formatting & Inspection**: Pretty text (with `--exact` and `--stack-depth`), JSON, XML,
//!   Java-style `metadata` output, recording `summary`, and predefined tabular/form `view`s.
//! - **Recording Manipulation**: Binary-preserving `scrub` (re-linking checkpoints and chunk
//!   headers), `disassemble` (by chunk count or byte size), and `assemble` (chronological chunk
//!   recombination).
//! - **`.jfc` Configuration Editor**: Parses, merges, evaluates `<control>`/`<selection>`/
//!   `<condition>` rules, modifies `[+]event#setting=value` entries, and writes valid JFR 2.0 XML
//!   configuration files.
//!
//! ## Example
//!
//! ```rust
//! use ristretto_jfr::{Configuration, built_in_default_jfc};
//!
//! let mut config = built_in_default_jfc();
//! let _ = config.set_option("gc", "high")?;
//! let _ = config.set_event_setting("com.example.Custom", "enabled", "true", true)?;
//! let xml = config.to_xml();
//! let reparsed = Configuration::parse_xml(&xml)?;
//! assert_eq!(reparsed.events["com.example.Custom"].settings["enabled"].value, "true");
//! # Ok::<(), ristretto_jfr::Error>(())
//! ```

#![forbid(unsafe_code)]

pub mod chunk;
#[cfg(feature = "cli")]
pub mod cli;
pub mod constant_pool;
pub mod error;
pub mod event;
pub mod filter;
pub mod format;
pub mod jfc;
pub mod leb128;
pub mod metadata;
pub mod operations;
pub mod view;

pub use chunk::{
    CHUNK_HEADER_SIZE, CHUNK_MAGIC, Chunk, ChunkHeader, FEATURE_COMPRESSED_INTEGERS,
    FEATURE_FINAL_CHUNK, FILE_STATE_COMPLETE, RawRecord, Recording,
};
pub use constant_pool::{ConstantPools, PoolKey};
pub use error::{Error, Result};
pub use event::{RecordedEvent, StackFrame, StackTrace};
pub use filter::{EventFilter, FilterAction, FilterRule, FilterTarget, ScrubFilter, matches_glob};
pub use format::{
    EventTypeSummary, OutputFormat, PrintOptions, Summary, format_event, format_events,
    format_summary,
};
pub use jfc::{
    ConditionExpr, Configuration, ControlElement, EventConfig, SelectionOption, SettingValue,
    built_in_default_jfc, built_in_profile_jfc,
};
pub use metadata::{
    Annotation, ContentType, FieldDescriptor, Metadata, Region, SettingDescriptor, TypeDescriptor,
    format_metadata,
};
pub use operations::{
    AssembleResult, DisassembleOptions, DisassembleResult, DisassembledFile, ScrubResult, assemble,
    default_scrub_output_path, disassemble, parse_byte_size, scrub, scrub_bytes, summarize,
};
pub use value::{StructValue, Value};
pub use view::{
    TruncateMode, ViewCategory, ViewDefinition, ViewOptions, available_views, render_view,
};

pub mod value;
