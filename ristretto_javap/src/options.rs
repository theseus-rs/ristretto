//! Disassembly options and class metadata types.

use sha2::{Digest, Sha256};
use std::time::SystemTime;

/// Member visibility threshold matching `OpenJDK` `javap` access filters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub enum Visibility {
    /// Show only `public` classes and members (`-public`).
    Public,
    /// Show `protected` and `public` classes and members (`-protected`).
    Protected,
    /// Show package-private, `protected`, and `public` classes and members (`-package`, default).
    #[default]
    Package,
    /// Show all classes and members including `private` (`-p`, `-private`).
    Private,
}

/// Configuration controlling `javap` disassembly output.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the independent boolean flags of the OpenJDK javap CLI"
)]
pub struct Options {
    /// Visibility filter for fields and methods.
    pub visibility: Visibility,
    /// Verbose mode (`-v`, `-verbose`): prints stack size, locals, args, constant pool, and all
    /// attributes. Implies disassembly, line/local tables, descriptors, and system info.
    pub verbose: bool,
    /// Disassemble bytecode instructions (`-c`).
    pub show_disassembled: bool,
    /// Print `LineNumberTable` and `LocalVariableTable` attributes when disassembling (`-l`).
    pub show_line_and_local_variable_tables: bool,
    /// Print internal JVM type descriptors (`-s`).
    pub show_descriptors: bool,
    /// Print classfile path, last modified date, size, and SHA-256 checksum (`-sysinfo`).
    pub show_sysinfo: bool,
    /// Print static final constant values inline (`-constants`).
    pub show_constants: bool,
    /// Run classfile verification and report diagnostics (`-verify`).
    pub verify: bool,
}

impl Options {
    /// Create default options matching plain `javap`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create verbose options matching `javap -v`.
    #[must_use]
    pub fn verbose() -> Self {
        Self {
            verbose: true,
            show_disassembled: true,
            show_line_and_local_variable_tables: true,
            show_descriptors: true,
            show_sysinfo: true,
            ..Self::default()
        }
    }

    /// Create bytecode disassembly options matching `javap -c`.
    #[must_use]
    pub fn disassemble() -> Self {
        Self {
            show_disassembled: true,
            ..Self::default()
        }
    }

    /// Set the member visibility threshold.
    #[must_use]
    pub fn with_visibility(mut self, visibility: Visibility) -> Self {
        self.visibility = visibility;
        self
    }

    /// Enable or disable verbose output (`-v`).
    #[must_use]
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Enable or disable bytecode disassembly (`-c`).
    #[must_use]
    pub fn with_disassembled(mut self, show_disassembled: bool) -> Self {
        self.show_disassembled = show_disassembled;
        self
    }

    /// Enable or disable line number and local variable tables (`-l`).
    #[must_use]
    pub fn with_line_and_local_variable_tables(mut self, show: bool) -> Self {
        self.show_line_and_local_variable_tables = show;
        self
    }

    /// Enable or disable internal type descriptors (`-s`).
    #[must_use]
    pub fn with_descriptors(mut self, show_descriptors: bool) -> Self {
        self.show_descriptors = show_descriptors;
        self
    }

    /// Enable or disable system info header (`-sysinfo`).
    #[must_use]
    pub fn with_sysinfo(mut self, show_sysinfo: bool) -> Self {
        self.show_sysinfo = show_sysinfo;
        self
    }

    /// Enable or disable inline static final constants (`-constants`).
    #[must_use]
    pub fn with_constants(mut self, show_constants: bool) -> Self {
        self.show_constants = show_constants;
        self
    }

    /// Enable or disable classfile verification (`-verify`).
    #[must_use]
    pub fn with_verify(mut self, verify: bool) -> Self {
        self.verify = verify;
        self
    }

    /// Returns whether bytecode disassembly should be printed.
    #[must_use]
    pub(crate) const fn effective_disassembled(&self) -> bool {
        self.verbose || self.show_disassembled
    }

    /// Returns whether internal descriptors should be printed.
    #[must_use]
    pub(crate) const fn effective_descriptors(&self) -> bool {
        self.verbose || self.show_descriptors
    }

    /// Returns whether line number and local variable tables should be printed.
    #[must_use]
    pub(crate) const fn effective_line_and_local_tables(&self) -> bool {
        self.verbose || (self.show_disassembled && self.show_line_and_local_variable_tables)
    }

    /// Returns whether the system info header should be printed.
    #[must_use]
    pub(crate) const fn effective_sysinfo(&self) -> bool {
        self.verbose || self.show_sysinfo
    }
}

/// Optional container/filesystem metadata printed by `-sysinfo` and `-v`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClassMetadata {
    /// Classfile source location (filesystem path, `jar:file:...`, or `jrt:/...`).
    pub source: Option<String>,
    /// Last modification timestamp, if known.
    pub last_modified: Option<SystemTime>,
    /// Size of the raw `.class` payload in bytes.
    pub size: Option<usize>,
    /// Lowercase hexadecimal SHA-256 checksum of the raw `.class` payload.
    pub sha256: Option<String>,
}

impl ClassMetadata {
    /// Compute size and SHA-256 digest metadata from raw `.class` bytes.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            source: None,
            last_modified: None,
            size: Some(bytes.len()),
            sha256: Some(compute_sha256(bytes)),
        }
    }

    /// Attach a source path or URI (e.g., `/path/to/Main.class`).
    #[must_use]
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Attach a last-modified timestamp.
    #[must_use]
    pub fn with_last_modified(mut self, last_modified: SystemTime) -> Self {
        self.last_modified = Some(last_modified);
        self
    }
}

/// Compute the lowercase hexadecimal SHA-256 digest of `bytes`.
pub(crate) fn compute_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
