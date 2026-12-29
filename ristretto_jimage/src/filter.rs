//! `OpenJDK`-compatible `--include <pattern-list>` filter matching.
//!
//! Supports comma-separated lists of patterns where each element has one of the forms:
//! - `<glob-pattern>`
//! - `glob:<glob-pattern>`
//! - `regex:<regex-pattern>`
//!
//! Matching follows `OpenJDK` `java.nio.file.FileSystem.getPathMatcher` semantics against full
//! `JImage` paths (e.g. `"/java.base/java/lang/Object.class"`).

use crate::{Error, Result};
use regex::Regex;

/// Compiled `--include` pattern filter for `JImage` resource paths.
#[derive(Clone, Debug, Default)]
pub struct IncludeFilter {
    matchers: Vec<Regex>,
}

impl IncludeFilter {
    /// Creates an empty filter that matches every resource path.
    #[must_use]
    pub fn all() -> Self {
        Self {
            matchers: Vec::new(),
        }
    }

    /// Parses an `OpenJDK` comma-separated `<pattern-list>` (e.g.
    /// `"/java.base/java/lang/Obj*.class,regex:.*/String\\.class"`).
    ///
    /// An empty string yields a filter matching all entries.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPattern`] if any glob or regex pattern is malformed.
    pub fn parse(pattern_list: &str) -> Result<Self> {
        if pattern_list.is_empty() {
            return Ok(Self::all());
        }
        let patterns: Vec<&str> = pattern_list.split(',').collect();
        Self::from_patterns(&patterns)
    }

    /// Compiles an explicit slice of individual `glob:` / `regex:` / bare-glob patterns.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPattern`] if any pattern is malformed.
    pub fn from_patterns<S: AsRef<str>>(patterns: &[S]) -> Result<Self> {
        let mut matchers = Vec::with_capacity(patterns.len());
        for pattern in patterns {
            matchers.push(compile_pattern(pattern.as_ref())?);
        }
        Ok(Self { matchers })
    }

    /// Returns `true` if no patterns were configured (matches all entries).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.matchers.is_empty()
    }

    /// Returns `true` if `full_path` matches at least one configured pattern, or if the filter is
    /// empty.
    #[must_use]
    pub fn matches(&self, full_path: &str) -> bool {
        self.matchers.is_empty() || self.matchers.iter().any(|re| re.is_match(full_path))
    }
}

fn compile_pattern(spec: &str) -> Result<Regex> {
    let regex_source = if let Some(raw_regex) = spec.strip_prefix("regex:") {
        format!(r"\A(?:{raw_regex})\z")
    } else if let Some(raw_glob) = spec.strip_prefix("glob:") {
        glob_to_regex(raw_glob)?
    } else {
        glob_to_regex(spec)?
    };
    Regex::new(&regex_source).map_err(|err| Error::InvalidPattern(format!("{spec}: {err}")))
}

/// Converts a Java NIO `FileSystem.getPathMatcher("glob:...")` Unix glob pattern into an
/// anchored Rust `regex` pattern.
fn glob_to_regex(glob: &str) -> Result<String> {
    let chars: Vec<char> = glob.chars().collect();
    let mut regex = String::with_capacity(glob.len() * 2 + 8);
    regex.push_str(r"\A");
    let mut in_group = false;
    let mut idx = 0usize;

    while idx < chars.len() {
        let Some(&ch) = chars.get(idx) else {
            break;
        };
        idx += 1;

        match ch {
            '\\' => {
                let Some(&next) = chars.get(idx) else {
                    return Err(Error::InvalidPattern(format!(
                        "No character to escape in glob: {glob}"
                    )));
                };
                idx += 1;
                push_escaped_regex_char(&mut regex, next);
            }
            '*' => {
                if chars.get(idx) == Some(&'*') {
                    idx += 1;
                    regex.push_str(".*");
                } else {
                    regex.push_str("[^/]*");
                }
            }
            '?' => regex.push_str("[^/]"),
            '[' => {
                parse_glob_bracket(&chars, &mut idx, &mut regex, glob)?;
            }
            '{' => {
                if in_group {
                    return Err(Error::InvalidPattern(format!(
                        "Cannot nest groups in glob: {glob}"
                    )));
                }
                regex.push_str("(?:");
                in_group = true;
            }
            '}' => {
                if in_group {
                    regex.push(')');
                    in_group = false;
                } else {
                    regex.push('}');
                }
            }
            ',' if in_group => regex.push('|'),
            other => push_escaped_regex_char(&mut regex, other),
        }
    }

    if in_group {
        return Err(Error::InvalidPattern(format!(
            "Missing '}}' in glob: {glob}"
        )));
    }

    regex.push_str(r"\z");
    Ok(regex)
}

fn parse_glob_bracket(
    chars: &[char],
    idx: &mut usize,
    regex: &mut String,
    full_glob: &str,
) -> Result<()> {
    let negated = if chars.get(*idx) == Some(&'!') {
        *idx += 1;
        true
    } else {
        false
    };

    let mut inner = String::new();
    let mut first = true;
    let mut closed = false;

    while let Some(&ch) = chars.get(*idx) {
        *idx += 1;
        if ch == ']' && !first {
            closed = true;
            break;
        }
        if ch == '/' {
            // In Java NIO Unix globs, '/' cannot be matched inside `[...]`.
            if !negated {
                first = false;
                continue;
            }
        }
        match ch {
            '\\' | '[' | ']' | '^' => {
                inner.push('\\');
                inner.push(ch);
            }
            '-' if first => {
                inner.push_str(r"\-");
            }
            other => inner.push(other),
        }
        first = false;
    }

    if !closed {
        return Err(Error::InvalidPattern(format!(
            "Missing ']' in glob: {full_glob}"
        )));
    }

    if negated {
        regex.push_str("[^/");
        regex.push_str(&inner);
        regex.push(']');
    } else if inner.is_empty() {
        // Class that contained only '/' can never match any single char.
        regex.push_str(r"[^\s\S]");
    } else {
        regex.push('[');
        regex.push_str(&inner);
        regex.push(']');
    }
    Ok(())
}

fn push_escaped_regex_char(out: &mut String, ch: char) {
    if matches!(
        ch,
        '.' | '^' | '$' | '+' | '(' | ')' | '|' | '{' | '}' | '[' | ']' | '\\' | '*' | '?'
    ) {
        out.push('\\');
    }
    out.push(ch);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_filter_matches_everything() -> Result<()> {
        let filter = IncludeFilter::parse("")?;
        assert!(filter.is_empty());
        assert!(filter.matches("/java.base/java/lang/Object.class"));
        assert!(IncludeFilter::all().matches("/anything"));
        Ok(())
    }

    #[test]
    fn test_glob_patterns() -> Result<()> {
        let single_star = IncludeFilter::parse("/*/Object.class")?;
        assert!(!single_star.matches("/java.base/java/lang/Object.class"));
        assert!(single_star.matches("/java.base/Object.class"));

        let double_star = IncludeFilter::parse("**/Object.class")?;
        assert!(double_star.matches("/java.base/java/lang/Object.class"));
        assert!(!double_star.matches("/java.base/java/lang/Object.txt"));

        let qmark = IncludeFilter::parse("glob:/java.base/java/lang/Objec?.class")?;
        assert!(qmark.matches("/java.base/java/lang/Object.class"));
        assert!(!qmark.matches("/java.base/java/lang/Objec/.class"));

        let bracket = IncludeFilter::parse("/java.base/java/lang/Objec[tu].class")?;
        assert!(bracket.matches("/java.base/java/lang/Object.class"));
        assert!(!bracket.matches("/java.base/java/lang/Objecs.class"));

        let negated = IncludeFilter::parse("/java.base/java/lang/Objec[!s].class")?;
        assert!(negated.matches("/java.base/java/lang/Object.class"));
        assert!(!negated.matches("/java.base/java/lang/Objecs.class"));
        assert!(!negated.matches("/java.base/java/lang/Objec/.class"));

        let group =
            IncludeFilter::from_patterns(&["glob:/java.base/java/lang/{Object,String}.class"])?;
        assert!(group.matches("/java.base/java/lang/Object.class"));
        assert!(group.matches("/java.base/java/lang/String.class"));
        assert!(!group.matches("/java.base/java/lang/Integer.class"));
        Ok(())
    }

    #[test]
    fn test_regex_and_comma_list() -> Result<()> {
        let filter = IncludeFilter::parse(
            "/java.base/java/lang/Object.class,regex:/java\\.base/java/lang/Str.*\\.class",
        )?;
        assert!(filter.matches("/java.base/java/lang/Object.class"));
        assert!(filter.matches("/java.base/java/lang/String.class"));
        assert!(!filter.matches("/java.base/java/lang/Integer.class"));
        Ok(())
    }

    #[test]
    fn test_invalid_patterns() {
        assert!(matches!(
            IncludeFilter::parse("regex:[unclosed"),
            Err(Error::InvalidPattern(_))
        ));
        assert!(matches!(
            IncludeFilter::parse("glob:trailing\\"),
            Err(Error::InvalidPattern(_))
        ));
        assert!(matches!(
            IncludeFilter::parse("glob:[unclosed"),
            Err(Error::InvalidPattern(_))
        ));
        assert!(matches!(
            IncludeFilter::from_patterns(&["glob:{a,{b,c}}"]),
            Err(Error::InvalidPattern(_))
        ));
        assert!(matches!(
            IncludeFilter::from_patterns(&["glob:{unclosed"]),
            Err(Error::InvalidPattern(_))
        ));
    }

    #[test]
    fn test_glob_escapes_braces_and_bracket_special_chars() -> Result<()> {
        // Escaped metacharacters in glob
        let escaped = IncludeFilter::parse(r"glob:/java.base/\*\.class")?;
        assert!(escaped.matches("/java.base/*.class"));
        assert!(!escaped.matches("/java.base/Object.class"));

        // Stray '}' outside a group is treated as a literal character
        let stray_brace = IncludeFilter::parse("glob:/java.base/a}.class")?;
        assert!(stray_brace.matches("/java.base/a}.class"));
        assert!(!stray_brace.matches("/java.base/a.class"));

        // '/' inside non-negated bracket class is ignored (never matches '/')
        let slash_in_bracket = IncludeFilter::parse("glob:/java.base/[a/b].class")?;
        assert!(slash_in_bracket.matches("/java.base/a.class"));
        assert!(slash_in_bracket.matches("/java.base/b.class"));
        assert!(!slash_in_bracket.matches("/java.base//.class"));

        // Bracket class containing only '/' never matches any character
        let only_slash = IncludeFilter::parse("glob:/java.base/[/].class")?;
        assert!(!only_slash.matches("/java.base//.class"));
        assert!(!only_slash.matches("/java.base/a.class"));

        // Special regex characters inside bracket class: leading '-', ']', '^', '\', '['
        let leading_dash = IncludeFilter::parse("glob:/java.base/[-a].class")?;
        assert!(leading_dash.matches("/java.base/-.class"));
        assert!(leading_dash.matches("/java.base/a.class"));

        let special_bracket = IncludeFilter::parse(r"glob:/java.base/[]a^\[].class")?;
        assert!(special_bracket.matches("/java.base/].class"));
        assert!(special_bracket.matches("/java.base/^.class"));
        assert!(special_bracket.matches(r"/java.base/\.class"));
        assert!(special_bracket.matches("/java.base/[.class"));
        Ok(())
    }
}
