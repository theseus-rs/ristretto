//! Java compliant `javap` class file disassembler library.
//!
//! `ristretto_javap` formats Java `.class` files parsed by [`ristretto_classfile`] into `OpenJDK`
//! `javap`-compliant disassembly text. It supports every standard JVMS constant pool entry,
//! bytecode instruction, generic signature, annotation, type annotation, stack map frame, record,
//! sealed class, and module attribute, as well as all `javap` visibility and detail modes (`-v`,
//! `-c`, `-l`, `-s`, `-sysinfo`, `-constants`, `-public`, `-protected`, `-package`, `-p`, and
//! `-verify`).
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_javap::{Options, Visibility, format_bytes};
//!
//! let bytes = std::fs::read("HelloWorld.class")?;
//! let options = Options::verbose().with_visibility(Visibility::Private);
//! let output = format_bytes(&bytes, &options)?;
//! println!("{output}");
//! # Ok::<(), ristretto_javap::Error>(())
//! ```

#![forbid(unsafe_code)]

mod annotation_writer;
mod attribute_writer;
mod class_writer;
pub mod cli;
mod code_writer;
mod constant_writer;
mod error;
mod options;
mod signature;
mod writer;

pub use error::{Error, Result};
pub use options::{ClassMetadata, Options, Visibility};

use ristretto_classfile::ClassFile;
use std::fmt::Write;

/// Stateful `javap` formatter configured with [`Options`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Disassembler {
    options: Options,
}

impl Disassembler {
    /// Create a new disassembler with the given [`Options`].
    #[must_use]
    pub fn new(options: Options) -> Self {
        Self { options }
    }

    /// Return a reference to the configured [`Options`].
    #[must_use]
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Disassemble a parsed [`ClassFile`] into a [`String`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Verification`] if [`Options::verify`] is enabled and verification fails.
    pub fn disassemble_class_file(
        &self,
        class_file: &ClassFile<'_>,
        metadata: Option<&ClassMetadata>,
    ) -> Result<String> {
        let mut output = String::new();
        self.write_class_file(&mut output, class_file, metadata)?;
        Ok(output)
    }

    /// Write disassembly of a parsed [`ClassFile`] into `writer`.
    ///
    /// When [`Options::verify`] is enabled, class verification is run after formatting; if
    /// verification fails, the diagnostic is appended to `writer` and [`Error::Verification`] is
    /// returned.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Fmt`] on formatting failure or [`Error::Verification`] if verification is
    /// enabled and fails.
    pub fn write_class_file<W: Write>(
        &self,
        mut writer: W,
        class_file: &ClassFile<'_>,
        metadata: Option<&ClassMetadata>,
    ) -> Result<()> {
        class_writer::write_class_file(&mut writer, class_file, metadata, &self.options)?;
        if self.options.verify
            && let Err(error) = class_file.verify()
        {
            let message = error.to_string();
            writeln!(writer)?;
            writeln!(writer, "{message}")?;
            return Err(Error::Verification(message));
        }
        Ok(())
    }

    /// Parse and disassemble raw `.class` bytes into a [`String`].
    ///
    /// When `-sysinfo` or `-v` is enabled, any missing `size` or `sha256` fields on `metadata`
    /// (or both when `metadata` is `None`) are computed automatically from `bytes` while
    /// preserving all caller-provided fields.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ClassFile`] if `bytes` is not a valid class file, or
    /// [`Error::Verification`] if [`Options::verify`] is enabled and verification fails.
    pub fn disassemble_bytes(
        &self,
        bytes: &[u8],
        metadata: Option<&ClassMetadata>,
    ) -> Result<String> {
        let mut output = String::new();
        self.write_bytes(&mut output, bytes, metadata)?;
        Ok(output)
    }

    /// Parse raw `.class` bytes and write disassembly into `writer`.
    ///
    /// When `-sysinfo` or `-v` is enabled, any missing `size` or `sha256` fields on `metadata`
    /// (or both when `metadata` is `None`) are computed automatically from `bytes` while
    /// preserving all caller-provided fields.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ClassFile`] if `bytes` is not a valid class file, [`Error::Fmt`] on
    /// formatting failure, or [`Error::Verification`] if [`Options::verify`] is enabled and fails.
    pub fn write_bytes<W: Write>(
        &self,
        writer: W,
        bytes: &[u8],
        metadata: Option<&ClassMetadata>,
    ) -> Result<()> {
        let class_file = ClassFile::from_slice(bytes)?;
        let computed;
        let effective_metadata = if !self.options.effective_sysinfo() {
            metadata
        } else if let Some(meta) = metadata {
            if meta.size.is_none() || meta.sha256.is_none() {
                let mut merged = meta.clone();
                if merged.size.is_none() {
                    merged.size = Some(bytes.len());
                }
                if merged.sha256.is_none() {
                    merged.sha256 = Some(options::compute_sha256(bytes));
                }
                computed = merged;
                Some(&computed)
            } else {
                Some(meta)
            }
        } else {
            computed = ClassMetadata::from_bytes(bytes);
            Some(&computed)
        };
        self.write_class_file(writer, &class_file, effective_metadata)
    }
}

/// Format a parsed [`ClassFile`] with the provided [`Options`].
///
/// # Errors
///
/// Returns [`Error::Verification`] if [`Options::verify`] is enabled and verification fails.
pub fn format_class_file(class_file: &ClassFile<'_>, options: &Options) -> Result<String> {
    Disassembler::new(options.clone()).disassemble_class_file(class_file, None)
}

/// Format a parsed [`ClassFile`] with explicit [`ClassMetadata`] and [`Options`].
///
/// # Errors
///
/// Returns [`Error::Verification`] if [`Options::verify`] is enabled and verification fails.
pub fn format_class_file_with_metadata(
    class_file: &ClassFile<'_>,
    metadata: Option<&ClassMetadata>,
    options: &Options,
) -> Result<String> {
    Disassembler::new(options.clone()).disassemble_class_file(class_file, metadata)
}

/// Parse and format raw `.class` bytes with the provided [`Options`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if `bytes` cannot be parsed, or [`Error::Verification`] if
/// [`Options::verify`] is enabled and verification fails.
pub fn format_bytes(bytes: &[u8], options: &Options) -> Result<String> {
    Disassembler::new(options.clone()).disassemble_bytes(bytes, None)
}

/// Parse and format raw `.class` bytes with explicit [`ClassMetadata`] and [`Options`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if `bytes` cannot be parsed, or [`Error::Verification`] if
/// [`Options::verify`] is enabled and verification fails.
pub fn format_bytes_with_metadata(
    bytes: &[u8],
    metadata: Option<&ClassMetadata>,
    options: &Options,
) -> Result<String> {
    Disassembler::new(options.clone()).disassemble_bytes(bytes, metadata)
}
