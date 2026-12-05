//! `JMOD` container magic constants, sections, and entry metadata.

use crate::error::{Error, Result};
use std::fmt;
use std::str::FromStr;

/// Four-byte `JMOD` file magic header (`JM` followed by major version `1` and minor version `0`).
pub const JMOD_MAGIC: [u8; 4] = [b'J', b'M', 1, 0];

/// Supported `JMOD` container major version (`1`).
pub const JMOD_MAJOR_VERSION: u8 = 1;

/// Supported `JMOD` container minor version (`0`).
pub const JMOD_MINOR_VERSION: u8 = 0;

/// Byte length of the `JMOD` file header preceding the embedded `ZIP` archive.
pub const JMOD_HEADER_LEN: usize = 4;

/// Top-level sections inside a `JMOD` archive.
///
/// Every entry in a `JMOD` archive resides under one of the seven standard section directories:
/// `classes/`, `conf/`, `include/`, `legal/`, `lib/`, `bin/`, or `man/`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum JmodSection {
    /// Compiled `.class` files and module resources (`classes/`).
    Classes,
    /// User-editable configuration files (`conf/`).
    Conf,
    /// C/C++ native header files (`include/`).
    Include,
    /// Legal notices and license files (`legal/`).
    Legal,
    /// Manual pages (`man/`).
    Man,
    /// Native launcher executables and commands (`bin/`).
    Bin,
    /// Native shared libraries (`lib/`).
    Lib,
}

impl JmodSection {
    /// All seven `JMOD` sections in the canonical `OpenJDK` `jmod create` emission order.
    pub const ALL: [Self; 7] = [
        Self::Classes,
        Self::Conf,
        Self::Include,
        Self::Legal,
        Self::Man,
        Self::Bin,
        Self::Lib,
    ];

    /// Return the directory prefix name for this section (without trailing slash).
    #[must_use]
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Classes => "classes",
            Self::Conf => "conf",
            Self::Include => "include",
            Self::Legal => "legal",
            Self::Man => "man",
            Self::Bin => "bin",
            Self::Lib => "lib",
        }
    }

    /// Parse a section from its directory prefix name (for example, `"classes"` or `"bin"`).
    #[must_use]
    pub fn from_dir_name(name: &str) -> Option<Self> {
        match name {
            "classes" => Some(Self::Classes),
            "conf" => Some(Self::Conf),
            "include" => Some(Self::Include),
            "legal" => Some(Self::Legal),
            "man" => Some(Self::Man),
            "bin" => Some(Self::Bin),
            "lib" => Some(Self::Lib),
            _ => None,
        }
    }

    /// Split a full archive entry name (such as `"classes/module-info.class"`) into its
    /// [`JmodSection`] and section-relative path (`"module-info.class"`).
    #[must_use]
    pub fn parse_entry_name(full_name: &str) -> Option<(Self, &str)> {
        let (prefix, rest) = full_name.split_once('/')?;
        let section = Self::from_dir_name(prefix)?;
        Some((section, rest))
    }

    /// Format a full archive entry name for a relative path inside this section.
    #[must_use]
    pub fn entry_path(self, relative_name: &str) -> String {
        let trimmed = relative_name.trim_start_matches('/');
        format!("{}/{trimmed}", self.dir_name())
    }
}

impl fmt::Display for JmodSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.dir_name())
    }
}

impl FromStr for JmodSection {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::from_dir_name(s).ok_or_else(|| Error::InvalidSection(s.to_string()))
    }
}

/// Metadata describing a single entry inside a `JMOD` archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JmodEntry {
    /// Section that owns this entry.
    pub section: JmodSection,
    /// Relative path inside `section` (for example, `"java/util/logging/Logger.class"`).
    pub name: String,
    /// Full entry path inside the `JMOD` archive (for example, `"classes/java/util/logging/Logger.class"`).
    pub full_name: String,
    /// Uncompressed size in bytes.
    pub size: u64,
    /// Compressed size in bytes inside the embedded `ZIP` stream.
    pub compressed_size: u64,
    /// Whether this entry represents a directory.
    pub is_dir: bool,
    /// Optional POSIX file permission mode stored in the `ZIP` external attributes.
    pub unix_mode: Option<u32>,
}

impl JmodEntry {
    /// Return the [`JmodSection`] containing this entry.
    #[must_use]
    pub const fn section(&self) -> JmodSection {
        self.section
    }

    /// Return the path of this entry relative to its section directory.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Return the full entry path inside the `JMOD` archive (including the section prefix).
    #[must_use]
    pub fn full_name(&self) -> &str {
        &self.full_name
    }

    /// Return the uncompressed size of this entry in bytes.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Return the compressed size of this entry in bytes.
    #[must_use]
    pub const fn compressed_size(&self) -> u64 {
        self.compressed_size
    }

    /// Return `true` if this entry represents a directory.
    #[must_use]
    pub const fn is_dir(&self) -> bool {
        self.is_dir
    }

    /// Return the optional POSIX permission mode stored in the `ZIP` header.
    #[must_use]
    pub const fn unix_mode(&self) -> Option<u32> {
        self.unix_mode
    }
}

/// Validate a relative entry path for safety against path traversal (`zip-slip`).
///
/// Rejects empty paths, leading/trailing slashes (for file entries), backslashes, NUL bytes,
/// `.` / `..` components, and Windows drive prefixes.
///
/// # Errors
///
/// Returns [`Error::InvalidEntryPath`] if `path` contains unsafe or malformed path components.
pub(crate) fn validate_relative_path(path: &str, allow_trailing_slash: bool) -> Result<()> {
    if path.is_empty() || path.contains('\0') || path.contains('\\') {
        return Err(Error::InvalidEntryPath(path.to_string()));
    }
    if path.starts_with('/') {
        return Err(Error::InvalidEntryPath(path.to_string()));
    }
    let normalized = if allow_trailing_slash {
        path.trim_end_matches('/')
    } else {
        if path.ends_with('/') {
            return Err(Error::InvalidEntryPath(path.to_string()));
        }
        path
    };
    if normalized.is_empty() {
        if allow_trailing_slash {
            return Ok(());
        }
        return Err(Error::InvalidEntryPath(path.to_string()));
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || segment.contains(':') {
            return Err(Error::InvalidEntryPath(path.to_string()));
        }
    }
    Ok(())
}
