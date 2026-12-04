//! # Ristretto `jlink`
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Latest version](https://img.shields.io/crates/v/ristretto_jlink.svg)](https://crates.io/crates/ristretto_jlink)
//! [![License](https://img.shields.io/crates/l/ristretto_jlink)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! Pure-Rust, Java compliant `jlink` custom runtime image linker library and CLI
//! (`#![forbid(unsafe_code)]`).
//!
//! `ristretto_jlink` discovers JPMS modules from `.jmod` archives, modular `.jar` files, and
//! exploded module directories, resolves transitive module graphs and service bindings, applies an
//! extensible `OpenJDK`-compatible plugin pipeline (debug attribute stripping, `JImage` ZIP
//! compression, section filtering, glob/regex exclusions, BCP-47 locale filtering, VM option
//! embedding, and `VersionProps` vendor metadata patching), and writes complete runtime images
//! bootable by both `OpenJDK` `HotSpot` and `ristretto_vm`.
//!
//! # Library Usage
//!
//! ```rust,no_run
//! use ristretto_jimage::Compression;
//! use ristretto_jlink::{ImageLinker, JlinkBuilder};
//!
//! let options = JlinkBuilder::new()
//!     .module_path("/path/to/jdk/jmods")
//!     .add_modules(["java.base", "java.logging"])
//!     .strip_debug(true)
//!     .compression(Compression::ZIP_DEFAULT)
//!     .no_header_files(true)
//!     .no_man_pages(true)
//!     .output("./custom-jre")
//!     .build()?;
//!
//! let report = ImageLinker::new(options).link()?;
//! println!(
//!     "Linked {} modules ({} resources) into {}",
//!     report.modules.len(),
//!     report.jimage_resources,
//!     report.output_dir.display(),
//! );
//! # Ok::<(), ristretto_jlink::Error>(())
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        reason = "unit tests use assertions inside Result-returning test functions"
    )
)]

mod classfile_transform;
#[cfg(feature = "cli")]
pub mod cli;
mod error;
mod launcher;
mod linker;
mod options;
mod pattern;
mod plugin;
mod release;
mod resolver;
mod source;
#[cfg(test)]
mod tests;

pub use classfile_transform::{patch_version_props, strip_debug_attributes};
pub use error::{Error, Result};
pub use launcher::{
    ResolvedLauncher, format_unix_launcher, format_windows_launcher, write_launcher_script,
};
pub use linker::{ImageLinker, LinkReport};
pub use options::{
    CompressionSpec, JlinkBuilder, JlinkOptions, LauncherSpec, PluginOptions, parse_endian,
};
pub use pattern::{PatternList, PatternMatcher};
pub use plugin::{
    AddOptionsPlugin, CompressPlugin, DedupLegalNoticesPlugin, ExcludeFilesPlugin,
    ExcludeJmodSectionPlugin, ExcludeResourcesPlugin, IncludeLocalesPlugin, Plugin, PluginCategory,
    PluginInfo, ResourceKey, ResourceKind, ResourcePool, ResourcePoolEntry, StripDebugPlugin,
    StripNativeCommandsPlugin, VendorInfoPlugin, builtin_plugins, format_plugin_list,
};
pub use release::generate_release_file;
pub use resolver::{
    ALL_MODULE_PATH, ModuleGraph, ServiceBinding, SuggestedProvider, suggest_providers,
};
pub use ristretto_jimage::{Compression, Endian};
pub use source::{ModuleDiscovery, ModuleSource, ModuleSourceKind, discover_modules};
