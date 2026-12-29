//! Java release version parsing and validation matching `java.lang.Runtime.Version` (JEP 322).

use crate::error::{Error, Result};
use std::fmt;

/// Minimum `--release` feature version supported by `OpenJDK` 25 `jnativescan`.
pub const MIN_RELEASE: u16 = 8;

/// Maximum `--release` feature version supported by `OpenJDK` 25 `jnativescan`.
pub const MAX_RELEASE: u16 = 25;

/// Default `--release` feature version when `--release` is omitted.
pub const DEFAULT_RELEASE: u16 = 25;

/// Parsed Java runtime version (`--release <Version>`), matching `java.lang.Runtime.Version`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseVersion {
    /// Original version string.
    raw: String,
    /// Leading feature release counter (e.g., `25` for `"25.0.3"`).
    feature: u32,
}

impl ReleaseVersion {
    /// Parse a JEP 322 version string according to `java.lang.Runtime.Version.parse`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidRelease`] if `input` does not conform to the `Runtime.Version`
    /// syntax.
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() {
            return Err(Error::InvalidRelease {
                value: String::new(),
                reason: "For input string: \"\"".to_string(),
            });
        }

        let invalid = || Error::InvalidRelease {
            value: input.to_string(),
            reason: format!("Invalid version string: '{input}'"),
        };

        // Split off the `$VNUM` prefix (digits and dots) from any `-pre` / `+build` / `-opt` tail.
        let vnum_end = input.find(['-', '+']).unwrap_or(input.len());
        let vnum_part = input.get(..vnum_end).ok_or_else(invalid)?;
        let tail = input.get(vnum_end..).ok_or_else(invalid)?;

        let feature = parse_vnum(vnum_part).ok_or_else(invalid)?;

        if !tail.is_empty() {
            validate_tail(input, tail)?;
        }

        Ok(Self {
            raw: input.to_string(),
            feature,
        })
    }

    /// Parse `input` and validate that its feature version is supported (`8..=25`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidRelease`] on syntax errors or [`Error::UnsupportedRelease`] if the
    /// feature version is outside `8..=25`.
    pub fn parse_supported(input: &str) -> Result<Self> {
        let version = Self::parse(input)?;
        let _ = version.validated_release()?;
        Ok(version)
    }

    /// Return the parsed feature (major) release number.
    #[must_use]
    pub const fn feature(&self) -> u32 {
        self.feature
    }

    /// Return the original version string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Validate that this version's feature number is within `MIN_RELEASE..=MAX_RELEASE` and
    /// return it as a `u16`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedRelease`] if the feature number is outside `8..=25`.
    pub fn validated_release(&self) -> Result<u16> {
        validate_release_number(self.feature)
    }
}

impl fmt::Display for ReleaseVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Validate that a feature release number is within `MIN_RELEASE..=MAX_RELEASE`.
///
/// # Errors
///
/// Returns [`Error::UnsupportedRelease`] if `release` is outside `8..=25`.
pub fn validate_release_number(release: u32) -> Result<u16> {
    if let Ok(r) = u16::try_from(release)
        && (MIN_RELEASE..=MAX_RELEASE).contains(&r)
    {
        return Ok(r);
    }
    Err(Error::UnsupportedRelease(release))
}

/// Parse `$VNUM`: `[1-9][0-9]*(.(0|[1-9][0-9]*))*` with no trailing `.0` elements.
fn parse_vnum(vnum: &str) -> Option<u32> {
    if vnum.is_empty() {
        return None;
    }
    let mut feature: Option<u32> = None;
    let mut last_value: u32 = 0;
    let mut count: usize = 0;

    for segment in vnum.split('.') {
        if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // Leading zeros are forbidden except for a standalone "0" in non-first segments.
        if segment.len() > 1 && segment.starts_with('0') {
            return None;
        }
        let value = segment.parse::<i32>().ok()?;
        let value_u32 = u32::try_from(value).ok()?;
        if count == 0 {
            if value_u32 == 0 {
                return None;
            }
            feature = Some(value_u32);
        }
        last_value = value_u32;
        count += 1;
    }

    // JEP 322 forbids trailing zero version elements (e.g., "8.0" or "25.0.0").
    if count > 1 && last_value == 0 {
        return None;
    }

    feature
}

/// Validate the optional `-$PRE`, `+$BUILD`, `-$OPT` tail of a `Runtime.Version` string.
fn validate_tail(full: &str, tail: &str) -> Result<()> {
    let invalid = || Error::InvalidRelease {
        value: full.to_string(),
        reason: format!("Invalid version string: '{full}'"),
    };

    if let Some(after_dash) = tail.strip_prefix('-') {
        // `-$PRE` optionally followed by `-$OPT` or `+$BUILD(-$OPT)?`.
        let pre_end = after_dash.find(['-', '+']).unwrap_or(after_dash.len());
        let pre = after_dash.get(..pre_end).ok_or_else(invalid)?;
        let rest = after_dash.get(pre_end..).ok_or_else(invalid)?;
        if pre.is_empty() || !pre.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(invalid());
        }
        if rest.is_empty() {
            return Ok(());
        }
        if let Some(opt) = rest.strip_prefix('-') {
            return validate_opt(opt).ok_or_else(invalid);
        }
        if let Some(after_plus) = rest.strip_prefix('+') {
            if after_plus.starts_with('-') {
                return Err(Error::InvalidRelease {
                    value: full.to_string(),
                    reason: format!("'+' found with pre-release and optional components:'{full}'"),
                });
            }
            return validate_build_and_opt(after_plus).ok_or_else(invalid);
        }
        return Err(invalid());
    }

    if let Some(after_plus) = tail.strip_prefix('+') {
        if let Some(opt) = after_plus.strip_prefix('-') {
            return validate_opt(opt).ok_or_else(invalid);
        }
        return validate_build_and_opt(after_plus).ok_or_else(invalid);
    }

    Err(invalid())
}

fn validate_build_and_opt(input: &str) -> Option<()> {
    let (build, opt_part) = match input.split_once('-') {
        Some((b, o)) => (b, Some(o)),
        None => (input, None),
    };
    if build.is_empty() || !build.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if build.len() > 1 && build.starts_with('0') {
        return None;
    }
    let _ = build.parse::<i32>().ok()?;
    if let Some(opt) = opt_part {
        validate_opt(opt)?;
    }
    Some(())
}

fn validate_opt(opt: &str) -> Option<()> {
    if opt.is_empty() {
        return None;
    }
    opt.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        .then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_release_versions() {
        for (input, expected_feature) in [
            ("8", 8),
            ("9", 9),
            ("17", 17),
            ("21", 21),
            ("22", 22),
            ("23", 23),
            ("24", 24),
            ("25", 25),
            ("25.0.3", 25),
            ("25+36", 25),
            ("25+0", 25),
            ("25-ea", 25),
            ("25-ea-foo", 25),
            ("25+-opt", 25),
            ("25.0.1+1-LTS", 25),
            ("25-ea+1-LTS", 25),
        ] {
            let parsed = ReleaseVersion::parse_supported(input).unwrap();
            assert_eq!(parsed.feature(), expected_feature, "input={input}");
            assert_eq!(parsed.as_str(), input);
            assert_eq!(parsed.to_string(), input);
        }
    }

    #[test]
    fn test_invalid_release_versions() {
        for bad in [
            "",
            "0",
            "08",
            "-1",
            "foo",
            "8.0",
            "25.",
            "25.0.0",
            "25+01",
            "25+",
            "25-",
            "25-ea+-LTS",
            "25-ea-",
            "25+-",
            "25+1-",
            "25+1-bad$opt",
            "25-ea!",
            "25+abc",
        ] {
            let err = ReleaseVersion::parse(bad).unwrap_err();
            assert!(
                matches!(err, Error::InvalidRelease { .. }),
                "expected InvalidRelease for {bad:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn test_unsupported_release_versions() {
        for unsupported in ["1", "7", "26", "99"] {
            let err = ReleaseVersion::parse_supported(unsupported).unwrap_err();
            assert!(
                matches!(err, Error::UnsupportedRelease(_)),
                "expected UnsupportedRelease for {unsupported:?}, got {err:?}"
            );
        }
    }
}
