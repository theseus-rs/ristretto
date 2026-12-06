//! Configuration module for the Ristretto Virtual Machine.
//!
//! This module provides all configuration-related types for the VM, including:
//!
//! - [`Configuration`]; The main configuration struct
//! - [`ConfigurationBuilder`]; Builder for creating configurations
//! - JPMS module configuration types:
//!   - [`MainModule`]; Main module specification (--module or -m)
//!   - [`ModuleRead`]; Read edge between modules (--add-reads)
//!   - [`ModuleExport`]; Export directive (--add-exports)
//!   - [`ModuleOpens`]; Opens directive for reflection (--add-opens)
//!   - [`ModulePatch`]; Module patch (--patch-module)
//!
//! # Example
//!
//! ```text
//! use ristretto_vm::{ConfigurationBuilder, MainModule, ModuleRead, ModuleExport};
//! use ristretto_classloader::ClassPath;
//! use std::path::PathBuf;
//!
//! let config = ConfigurationBuilder::new()
//!     .class_path(ClassPath::from(&["."]))
//!     .main_class("com.example.Main")
//!     .java_version("21")
//!     .module_path(vec![PathBuf::from("/mods")])
//!     .main_module(MainModule::new("my.module"))
//!     .add_read(ModuleRead::new("my.module", "java.sql"))
//!     .add_export(ModuleExport::new("java.base", "java.lang", "ALL-UNNAMED"))
//!     .build()
//!     .unwrap();
//! ```

mod builder;
#[expect(clippy::module_inception)]
mod configuration;
mod main_module;
mod module_export;
mod module_opens;
mod module_patch;
mod module_read;

pub(crate) const JAVA_STACK_SLOT_SIZE: usize = size_of::<ristretto_classloader::Value>();
pub(crate) const DEFAULT_MAX_JAVA_STACK_SIZE: usize = 65_536 * JAVA_STACK_SLOT_SIZE;

pub use builder::ConfigurationBuilder;
pub use configuration::{
    AssertionConfiguration, Configuration, JavaAgent, JdwpOptions, JdwpTransport, JvmtiAgentKind,
    JvmtiAgentSpec, NativeAgent, VerifyMode,
};
pub use main_module::MainModule;
pub use module_export::ModuleExport;
pub use module_opens::ModuleOpens;
pub use module_patch::ModulePatch;
pub use module_read::ModuleRead;

/// Parses a standard JVM byte-size quantity (plain bytes or suffixed with `k`/`K`, `m`/`M`,
/// `g`/`G`, or `t`/`T`).
///
/// # Errors
/// Returns an error if `value` is empty, negative, uses an unrecognized suffix, or overflows
/// `usize`.
pub fn parse_memory_size(value: &str) -> crate::Result<usize> {
    if value.is_empty() {
        return Err(crate::Error::InternalError(
            "Invalid memory size: value cannot be empty".to_string(),
        ));
    }
    let (digits, multiplier): (&str, u64) = if let Some(prefix) = value.strip_suffix(['k', 'K']) {
        (prefix, 1024)
    } else if let Some(prefix) = value.strip_suffix(['m', 'M']) {
        (prefix, 1024 * 1024)
    } else if let Some(prefix) = value.strip_suffix(['g', 'G']) {
        (prefix, 1024 * 1024 * 1024)
    } else if let Some(prefix) = value.strip_suffix(['t', 'T']) {
        (prefix, 1024 * 1024 * 1024 * 1024)
    } else {
        (value, 1)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(crate::Error::InternalError(format!(
            "Invalid memory size: '{value}'"
        )));
    }
    let count = digits
        .parse::<u64>()
        .map_err(|_| crate::Error::InternalError(format!("Memory size overflow: '{value}'")))?;
    let bytes = count
        .checked_mul(multiplier)
        .ok_or_else(|| crate::Error::InternalError(format!("Memory size overflow: '{value}'")))?;
    usize::try_from(bytes).map_err(|_| {
        crate::Error::InternalError(format!("Memory size exceeds addressable range: '{value}'"))
    })
}

#[cfg(test)]
mod tests {
    use super::parse_memory_size;

    #[test]
    fn parse_memory_size_valid_suffixes() {
        assert_eq!(parse_memory_size("0").unwrap(), 0);
        assert_eq!(parse_memory_size("4096").unwrap(), 4096);
        assert_eq!(parse_memory_size("64k").unwrap(), 64 * 1024);
        assert_eq!(parse_memory_size("64K").unwrap(), 64 * 1024);
        assert_eq!(parse_memory_size("16m").unwrap(), 16 * 1024 * 1024);
        assert_eq!(parse_memory_size("16M").unwrap(), 16 * 1024 * 1024);
        assert_eq!(parse_memory_size("1g").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_memory_size("1G").unwrap(), 1024 * 1024 * 1024);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(
                parse_memory_size("2t").unwrap(),
                2usize * 1024 * 1024 * 1024 * 1024
            );
            assert_eq!(
                parse_memory_size("2T").unwrap(),
                2usize * 1024 * 1024 * 1024 * 1024
            );
        }
    }

    #[test]
    fn parse_memory_size_rejects_invalid() {
        for invalid in ["", "k", "m", "-16m", "+16m", "16mb", "16x", "abc", "16 m"] {
            assert!(
                parse_memory_size(invalid).is_err(),
                "expected '{invalid}' to be rejected"
            );
        }
        assert!(parse_memory_size("99999999999999999999999t").is_err());
    }
}
