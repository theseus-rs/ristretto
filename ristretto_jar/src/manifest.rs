//! Spec-compliant JAR `META-INF/MANIFEST.MF` reader, writer, and merger.
//!
//! Follows the JAR File Specification:
//! - UTF-8 encoded `Name: value` headers terminated by `\r\n`
//! - Lines wrapped at 72 bytes (70 content bytes + `\r\n`) with single-space continuation lines
//! - `Manifest-Version` emitted first in the main section
//! - Case-insensitive header lookup and merging

use crate::error::{Error, Result};
use indexmap::IndexMap;
use std::fmt::{self, Display, Write};
use std::str::FromStr;

/// Standard archive entry path for the JAR manifest.
pub const MANIFEST_ENTRY_NAME: &str = "META-INF/MANIFEST.MF";

/// Standard archive entry path for the `META-INF/` directory.
pub const META_INF_DIR: &str = "META-INF/";

/// Maximum byte length of a single manifest line including its trailing `\r\n`.
pub const MAX_LINE_BYTES: usize = 72;

/// Maximum content bytes on a manifest line excluding `\r\n` (`72 - 2 = 70`).
const MAX_LINE_CONTENT_BYTES: usize = MAX_LINE_BYTES - 2;

/// Default `Created-By` header written when creating manifests.
pub const DEFAULT_CREATED_BY: &str = concat!("25.0.0 (Ristretto ", env!("CARGO_PKG_VERSION"), ")");

// Well-known main section attribute names.
/// The `Manifest-Version` main attribute.
pub const MANIFEST_VERSION: &str = "Manifest-Version";
/// The `Created-By` main attribute.
pub const CREATED_BY: &str = "Created-By";
/// The `Signature-Version` main attribute.
pub const SIGNATURE_VERSION: &str = "Signature-Version";
/// The `Class-Path` main attribute.
pub const CLASS_PATH: &str = "Class-Path";
/// The `Main-Class` main attribute.
pub const MAIN_CLASS: &str = "Main-Class";
/// The `Extension-Name` main attribute.
pub const EXTENSION_NAME: &str = "Extension-Name";
/// The `Implementation-Title` main attribute.
pub const IMPLEMENTATION_TITLE: &str = "Implementation-Title";
/// The `Implementation-Version` main attribute.
pub const IMPLEMENTATION_VERSION: &str = "Implementation-Version";
/// The `Implementation-Vendor` main attribute.
pub const IMPLEMENTATION_VENDOR: &str = "Implementation-Vendor";
/// The `Specification-Title` main attribute.
pub const SPECIFICATION_TITLE: &str = "Specification-Title";
/// The `Specification-Version` main attribute.
pub const SPECIFICATION_VERSION: &str = "Specification-Version";
/// The `Specification-Vendor` main attribute.
pub const SPECIFICATION_VENDOR: &str = "Specification-Vendor";
/// The `Sealed` main attribute.
pub const SEALED: &str = "Sealed";
/// The `Multi-Release` main attribute.
pub const MULTI_RELEASE: &str = "Multi-Release";
/// The `Automatic-Module-Name` main attribute.
pub const AUTOMATIC_MODULE_NAME: &str = "Automatic-Module-Name";
/// The `Add-Exports` main attribute.
pub const ADD_EXPORTS: &str = "Add-Exports";
/// The `Add-Opens` main attribute.
pub const ADD_OPENS: &str = "Add-Opens";

// Well-known per-entry attribute names.
/// The `Content-Type` per-entry attribute.
pub const CONTENT_TYPE: &str = "Content-Type";
/// The `Java-Bean` per-entry attribute.
pub const JAVA_BEAN: &str = "Java-Bean";
/// The `SHA-256-Digest` per-entry attribute.
pub const SHA_256_DIGEST: &str = "SHA-256-Digest";
/// The `SHA1-Digest` per-entry attribute.
pub const SHA1_DIGEST: &str = "SHA1-Digest";

/// Insertion-ordered map of manifest attribute names to values.
pub type AttributeMap = IndexMap<String, String>;

/// Insertion-ordered map of named manifest sections (`Name: ...`) to their attributes.
pub type SectionMap = IndexMap<String, AttributeMap>;

/// Representation of a JAR `META-INF/MANIFEST.MF` file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Manifest {
    /// Main section attributes (before the first `Name:` section).
    pub attributes: AttributeMap,
    /// Per-entry named sections keyed by the `Name` attribute value.
    pub sections: SectionMap,
}

impl Manifest {
    /// Create an empty manifest.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a default JAR manifest containing `Manifest-Version: 1.0` and `Created-By`.
    #[must_use]
    pub fn default_jar() -> Self {
        let mut manifest = Self::new();
        manifest.set_attribute(MANIFEST_VERSION, "1.0");
        manifest.set_attribute(CREATED_BY, DEFAULT_CREATED_BY);
        manifest
    }

    /// Parse a manifest from UTF-8 bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidManifest`] if `bytes` is not valid UTF-8 or contains malformed
    /// headers.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes)
            .map_err(|error| Error::InvalidManifest(format!("invalid UTF-8: {error}")))?;
        Self::parse(text)
    }

    /// Parse a manifest from text, handling `\r\n`, `\n`, `\r`, continuation lines, and named
    /// sections.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidManifest`] if a non-blank header line is malformed.
    pub fn parse(input: &str) -> Result<Self> {
        let mut attributes = AttributeMap::new();
        let mut sections = SectionMap::new();
        let mut current_section: Option<String> = None;
        let mut pending_key: Option<String> = None;
        let mut pending_value = String::new();
        let mut in_main_section = true;

        for (line_idx, raw_line) in split_manifest_lines(input).enumerate() {
            if let Some(continuation) = raw_line.strip_prefix(' ') {
                if pending_key.is_none() {
                    return Err(Error::InvalidManifest(format!(
                        "line {}: unexpected continuation line",
                        line_idx + 1
                    )));
                }
                pending_value.push_str(continuation);
                continue;
            }

            if let Some(key) = pending_key.take() {
                flush_header(
                    &key,
                    &pending_value,
                    &mut attributes,
                    &mut sections,
                    &mut current_section,
                    &mut in_main_section,
                );
                pending_value.clear();
            }

            if raw_line.is_empty() {
                // Blank line ends the main section or current named section.
                if in_main_section && !attributes.is_empty() {
                    in_main_section = false;
                }
                current_section = None;
                continue;
            }

            let Some((key, value)) = raw_line.split_once(':') else {
                return Err(Error::InvalidManifest(format!(
                    "line {}: invalid header field: {raw_line}",
                    line_idx + 1
                )));
            };
            if !is_valid_header_name(key) {
                return Err(Error::InvalidManifest(format!(
                    "line {}: invalid header name: {key}",
                    line_idx + 1
                )));
            }
            let value = value.strip_prefix(' ').unwrap_or(value);
            pending_key = Some(key.to_string());
            pending_value.push_str(value);
        }

        if let Some(key) = pending_key {
            flush_header(
                &key,
                &pending_value,
                &mut attributes,
                &mut sections,
                &mut current_section,
                &mut in_main_section,
            );
        }

        Ok(Self {
            attributes,
            sections,
        })
    }

    /// Look up a main section attribute value case-insensitively.
    #[must_use]
    pub fn attribute(&self, key: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// Insert or update a main section attribute (matching existing keys case-insensitively).
    pub fn set_attribute(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if let Some((_, existing)) = self
            .attributes
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(&key))
        {
            *existing = value;
        } else {
            self.attributes.insert(key, value);
        }
    }

    /// Remove a main section attribute case-insensitively, returning its previous value if present.
    pub fn remove_attribute(&mut self, key: &str) -> Option<String> {
        let pos = self
            .attributes
            .iter()
            .position(|(k, _)| k.eq_ignore_ascii_case(key))?;
        self.attributes.shift_remove_index(pos).map(|(_, v)| v)
    }

    /// Return a named section's attributes.
    #[must_use]
    pub fn section(&self, name: &str) -> Option<&AttributeMap> {
        self.sections.get(name)
    }

    /// Look up an attribute within a named section (exact section name, case-insensitive key).
    #[must_use]
    pub fn section_attribute(&self, section: &str, key: &str) -> Option<&str> {
        let attrs = self.sections.get(section)?;
        attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// Set an attribute within a named section, creating the section if needed.
    pub fn set_section_attribute(
        &mut self,
        section: impl Into<String>,
        key: impl Into<String>,
        value: impl Into<String>,
    ) {
        let section_map = self.sections.entry(section.into()).or_default();
        let key = key.into();
        let value = value.into();
        if let Some((_, existing)) = section_map
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(&key))
        {
            *existing = value;
        } else {
            section_map.insert(key, value);
        }
    }

    /// Merge another manifest into `self`, overwriting matching main and section attributes while
    /// preserving unrelated existing attributes.
    pub fn merge(&mut self, other: &Self) {
        for (key, value) in &other.attributes {
            self.set_attribute(key.clone(), value.clone());
        }
        for (section_name, attrs) in &other.sections {
            let target = self.sections.entry(section_name.clone()).or_default();
            for (key, value) in attrs {
                if let Some((_, existing)) =
                    target.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key))
                {
                    existing.clone_from(value);
                } else {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    }

    /// Return `true` if `Multi-Release: true` (case-insensitive) is set in the main section.
    #[must_use]
    pub fn is_multi_release(&self) -> bool {
        self.attribute(MULTI_RELEASE)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    }

    /// Return the `Main-Class` main attribute if present.
    #[must_use]
    pub fn main_class(&self) -> Option<&str> {
        self.attribute(MAIN_CLASS)
    }

    /// Return the `Automatic-Module-Name` main attribute if present.
    #[must_use]
    pub fn automatic_module_name(&self) -> Option<&str> {
        self.attribute(AUTOMATIC_MODULE_NAME)
    }

    /// Return whitespace-separated entries from the `Class-Path` main attribute.
    #[must_use]
    pub fn class_path(&self) -> Vec<&str> {
        self.attribute(CLASS_PATH)
            .map_or_default(|value| value.split_whitespace().collect())
    }

    /// Serialize this manifest into spec-compliant JAR `MANIFEST.MF` text using `\r\n` line
    /// endings and 72-byte line wrapping.
    #[must_use]
    pub fn to_manifest_string(&self) -> String {
        let mut out = String::new();
        let _ = write_manifest(&mut out, self);
        out
    }

    /// Serialize this manifest to UTF-8 bytes ready to write to `META-INF/MANIFEST.MF`.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.to_manifest_string().into_bytes()
    }
}

impl FromStr for Manifest {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl Display for Manifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_manifest(f, self)
    }
}

/// Split manifest text on `\r\n`, `\n`, or bare `\r` without dropping empty separator lines.
fn split_manifest_lines(input: &str) -> impl Iterator<Item = &str> {
    let mut rest = input;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let bytes = rest.as_bytes();
        let mut idx = 0usize;
        while let Some(&b) = bytes.get(idx) {
            if b == b'\r' || b == b'\n' {
                let line = rest.get(..idx).unwrap_or("");
                let advance = if b == b'\r' && bytes.get(idx + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                rest = rest.get(idx + advance..).unwrap_or("");
                return Some(line);
            }
            idx += 1;
        }
        let line = rest;
        rest = "";
        Some(line)
    })
}

/// Validate a JAR manifest header name per JAR File Specification (`[A-Za-z0-9][A-Za-z0-9_-]*`,
/// max 70 bytes).
pub(crate) fn is_valid_header_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_LINE_CONTENT_BYTES {
        return false;
    }
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn flush_header(
    key: &str,
    value: &str,
    attributes: &mut AttributeMap,
    sections: &mut SectionMap,
    current_section: &mut Option<String>,
    in_main_section: &mut bool,
) {
    if key.eq_ignore_ascii_case("Name") {
        let name = value.to_string();
        sections.entry(name.clone()).or_default();
        *current_section = Some(name);
        *in_main_section = false;
    } else if let Some(section) = current_section.as_deref() {
        if let Some(section_map) = sections.get_mut(section) {
            if let Some((_, existing)) = section_map
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
            {
                existing.clear();
                existing.push_str(value);
            } else {
                section_map.insert(key.to_string(), value.to_string());
            }
        }
    } else if *in_main_section {
        if let Some((_, existing)) = attributes
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            existing.clear();
            existing.push_str(value);
        } else {
            attributes.insert(key.to_string(), value.to_string());
        }
    }
}

fn write_manifest(out: &mut impl Write, manifest: &Manifest) -> fmt::Result {
    if manifest.attributes.is_empty() && manifest.sections.is_empty() {
        return Ok(());
    }

    // Per JAR File Specification, Manifest-Version MUST appear first in the main section.
    let version = manifest.attribute(MANIFEST_VERSION).unwrap_or("1.0");
    write_wrapped_line(out, MANIFEST_VERSION, version)?;

    for (key, value) in &manifest.attributes {
        if key.eq_ignore_ascii_case(MANIFEST_VERSION) {
            continue;
        }
        write_wrapped_line(out, key, value)?;
    }
    out.write_str("\r\n")?;

    for (section, attrs) in &manifest.sections {
        write_wrapped_line(out, "Name", section)?;
        for (key, value) in attrs {
            write_wrapped_line(out, key, value)?;
        }
        out.write_str("\r\n")?;
    }

    Ok(())
}

/// Write a manifest header wrapped so every line is at most 72 bytes including `\r\n`.
fn write_wrapped_line(out: &mut impl Write, key: &str, value: &str) -> fmt::Result {
    let prefix_len = key.len() + 2; // "<key>: "
    if prefix_len + value.len() <= MAX_LINE_CONTENT_BYTES {
        out.write_str(key)?;
        out.write_str(": ")?;
        out.write_str(value)?;
        return out.write_str("\r\n");
    }

    let first_budget = MAX_LINE_CONTENT_BYTES.saturating_sub(prefix_len);
    let first_split = find_utf8_split(value.as_bytes(), first_budget);
    let (first, mut rest) = value.split_at_checked(first_split).unwrap_or((value, ""));
    out.write_str(key)?;
    out.write_str(": ")?;
    out.write_str(first)?;
    out.write_str("\r\n")?;

    let cont_budget = MAX_LINE_CONTENT_BYTES - 1; // 1 byte for leading space
    while !rest.is_empty() {
        let mut split = find_utf8_split(rest.as_bytes(), cont_budget);
        if split == 0 {
            // Guarantee forward progress even for a character larger than cont_budget (impossible
            // for UTF-8 since max char is 4 bytes < 69, but defensive).
            split = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        let (chunk, remaining) = rest.split_at_checked(split).unwrap_or((rest, ""));
        out.write_char(' ')?;
        out.write_str(chunk)?;
        out.write_str("\r\n")?;
        rest = remaining;
    }

    Ok(())
}

/// Return the largest byte index `<= max_pos` that lies on a UTF-8 character boundary.
fn find_utf8_split(bytes: &[u8], max_pos: usize) -> usize {
    if max_pos >= bytes.len() {
        return bytes.len();
    }
    let mut pos = max_pos;
    while pos > 0 && bytes.get(pos).copied().is_some_and(is_utf8_continuation) {
        pos -= 1;
    }
    pos
}

const fn is_utf8_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit tests assert expected manifest behavior"
)]
mod tests {
    use super::*;
    use indoc::indoc;

    #[test]
    fn test_default_manifest_and_roundtrip() -> Result<()> {
        let manifest = Manifest::default_jar();
        let text = manifest.to_manifest_string();
        assert!(text.starts_with("Manifest-Version: 1.0\r\n"));
        assert!(text.ends_with("\r\n\r\n"));
        let reparsed = Manifest::parse(&text)?;
        assert_eq!(reparsed.attribute(MANIFEST_VERSION), Some("1.0"));
        assert_eq!(reparsed.attribute(CREATED_BY), Some(DEFAULT_CREATED_BY));
        Ok(())
    }

    #[test]
    fn test_72_byte_wrapping_and_utf8_boundaries() -> Result<()> {
        let mut manifest = Manifest::default_jar();
        // Mix ASCII and multi-byte UTF-8 characters (3-byte and 4-byte).
        let long_value = format!("{}☕😀{}", "a".repeat(55), "β".repeat(60));
        manifest.set_attribute("Long-Header", long_value.clone());
        let serialized = manifest.to_manifest_string();

        for raw_line in serialized.split("\r\n") {
            assert!(
                raw_line.len() + 2 <= MAX_LINE_BYTES,
                "line exceeds {MAX_LINE_BYTES} bytes including CRLF: {} bytes: {raw_line:?}",
                raw_line.len() + 2
            );
        }

        let reparsed = Manifest::parse(&serialized)?;
        assert_eq!(reparsed.attribute("Long-Header"), Some(long_value.as_str()));
        Ok(())
    }

    #[test]
    fn test_merge_manifest_case_insensitive_and_sections() -> Result<()> {
        let mut base = Manifest::parse(indoc! {"
            Manifest-Version: 1.0
            Created-By: base
            Implementation-Title: Original

            Name: a.class
            Sealed: false
        "})?;
        let overlay = Manifest::parse(indoc! {"
            implementation-title: Updated
            Main-Class: com.example.App

            Name: a.class
            sealed: true
            Java-Bean: true

            Name: b.class
            Content-Type: application/java
        "})?;

        base.merge(&overlay);
        assert_eq!(base.attribute(IMPLEMENTATION_TITLE), Some("Updated"));
        assert_eq!(base.attribute(CREATED_BY), Some("base"));
        assert_eq!(base.main_class(), Some("com.example.App"));
        assert_eq!(base.section_attribute("a.class", SEALED), Some("true"));
        assert_eq!(base.section_attribute("a.class", JAVA_BEAN), Some("true"));
        assert_eq!(
            base.section_attribute("b.class", CONTENT_TYPE),
            Some("application/java")
        );
        Ok(())
    }

    #[test]
    fn test_invalid_manifest_rejected() {
        assert!(Manifest::parse(" leading continuation without header\n").is_err());
        assert!(Manifest::parse("NoColonHere\n").is_err());
        assert!(Manifest::parse("Bad Header!: value\n").is_err());
        assert!(Manifest::parse(": empty-key\n").is_err());
        assert!(Manifest::parse("-LeadingDash: value\n").is_err());
        let too_long_key = format!("{}: value\n", "A".repeat(MAX_LINE_CONTENT_BYTES + 1));
        assert!(Manifest::parse(&too_long_key).is_err());
        assert!(Manifest::from_bytes(&[0xFF, 0xFE]).is_err());
    }

    #[test]
    fn test_manifest_accessors_removal_display_from_str_and_edge_cases() -> Result<()> {
        // Empty manifest serializes to empty string.
        assert_eq!(Manifest::new().to_manifest_string(), "");
        assert_eq!(format!("{}", Manifest::new()), "");

        // Parse without trailing newline, duplicate main/section keys (case-insensitive),
        // bare CR endings, and orphan header after blank line without Name:.
        let raw = "Manifest-Version: 1.0\rMain-Class: first.Main\rmain-class: second.Main\r\rOrphan-Header: ignored\r\rName: entry.class\rSealed: false\rsealed: true";
        let mut parsed: Manifest = raw.parse()?;
        assert_eq!(parsed.main_class(), Some("second.Main"));
        assert_eq!(parsed.attribute("Orphan-Header"), None);
        assert_eq!(
            parsed.section_attribute("entry.class", SEALED),
            Some("true")
        );
        assert!(parsed.section("entry.class").is_some());
        assert!(parsed.section("missing.class").is_none());

        // Overwrite existing section attribute case-insensitively.
        parsed.set_section_attribute("entry.class", "SEALED", "false");
        assert_eq!(
            parsed.section_attribute("entry.class", SEALED),
            Some("false")
        );

        // Remove attribute case-insensitively (present and absent).
        assert_eq!(
            parsed.remove_attribute("MAIN-CLASS"),
            Some("second.Main".to_string())
        );
        assert_eq!(parsed.remove_attribute("MAIN-CLASS"), None);
        assert_eq!(parsed.main_class(), None);

        // Display impl matches to_manifest_string.
        assert_eq!(format!("{parsed}"), parsed.to_manifest_string());
        Ok(())
    }
}
