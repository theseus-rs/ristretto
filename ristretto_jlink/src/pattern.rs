//! `OpenJDK` `jlink` `<pattern-list>` glob and regular expression path matching.
//!
//! Supports all four `OpenJDK` `jlink` pattern forms:
//! - `<glob-pattern>` (shorthand for `glob:<glob-pattern>`)
//! - `glob:<glob-pattern>` (Java NIO `FileSystem.getPathMatcher("glob:...")` semantics)
//! - `regex:<regex-pattern>` (regular expression matching full normalized path)
//! - `@<filename>` (loads patterns from a file, one pattern per non-empty line)

use crate::error::{Error, Result};
use regex::Regex;
use std::fs;
use std::path::Path;

/// A single compiled `jlink` path filter pattern.
#[derive(Clone, Debug)]
pub struct PatternMatcher {
    raw: String,
    regex: Regex,
}

impl PatternMatcher {
    /// Parse and compile a single `<glob>`, `glob:<glob>`, or `regex:<regex>` pattern.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPattern`] if the pattern is empty or has invalid syntax.
    pub fn parse(pattern: &str) -> Result<Self> {
        if pattern.is_empty() {
            return Err(Error::InvalidPattern("empty pattern".to_string()));
        }

        let regex_src = if let Some(expr) = pattern.strip_prefix("regex:") {
            if expr.is_empty() {
                return Err(Error::InvalidPattern(pattern.to_string()));
            }
            format!("^(?:{expr})$")
        } else {
            let glob_expr = pattern.strip_prefix("glob:").unwrap_or(pattern);
            if glob_expr.is_empty() {
                return Err(Error::InvalidPattern(pattern.to_string()));
            }
            glob_to_regex(glob_expr)?
        };

        let regex = Regex::new(&regex_src)
            .map_err(|err| Error::InvalidPattern(format!("{pattern}: {err}")))?;

        Ok(Self {
            raw: pattern.to_string(),
            regex,
        })
    }

    /// Return the original raw pattern string.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// Return `true` if `path` matches this pattern (normalizing `\` to `/`).
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        if path.contains('\\') {
            let normalized = path.replace('\\', "/");
            self.regex.is_match(&normalized)
        } else {
            self.regex.is_match(path)
        }
    }
}

/// Ordered list of [`PatternMatcher`] filters parsed from a `<pattern-list>` argument.
#[derive(Clone, Debug, Default)]
pub struct PatternList {
    matchers: Vec<PatternMatcher>,
}

impl PatternList {
    /// Create an empty [`PatternList`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            matchers: Vec::new(),
        }
    }

    /// Parse a comma-separated `OpenJDK` `jlink` `<pattern-list>`.
    ///
    /// Commas inside `{a,b}` brace groups or `[...]` character classes are preserved as part of
    /// the enclosing pattern. Any element prefixed with `@` loads additional patterns from the
    /// referenced file, one pattern per line.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPattern`] if the list is empty or any pattern is malformed, or
    /// [`Error::Io`] if an `@<filename>` pattern file cannot be read.
    pub fn parse(list: &str) -> Result<Self> {
        if list.is_empty() {
            return Err(Error::InvalidPattern("empty pattern list".to_string()));
        }

        let parts = split_pattern_list(list);
        let mut matchers = Vec::with_capacity(parts.len());

        for part in parts {
            if let Some(file_path) = part.strip_prefix('@') {
                if file_path.is_empty() {
                    return Err(Error::InvalidPattern(
                        "missing filename after '@' in pattern list".to_string(),
                    ));
                }
                load_pattern_file(Path::new(file_path), &mut matchers)?;
            } else {
                matchers.push(PatternMatcher::parse(&part)?);
            }
        }

        Ok(Self { matchers })
    }

    /// Create a [`PatternList`] directly from compiled [`PatternMatcher`] items.
    #[must_use]
    pub const fn from_matchers(matchers: Vec<PatternMatcher>) -> Self {
        Self { matchers }
    }

    /// Append a compiled [`PatternMatcher`] to this list.
    pub fn push(&mut self, matcher: PatternMatcher) {
        self.matchers.push(matcher);
    }

    /// Extend this list with matchers from another [`PatternList`].
    pub fn extend_from(&mut self, other: Self) {
        self.matchers.extend(other.matchers);
    }

    /// Return `true` if no patterns are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.matchers.is_empty()
    }

    /// Return the number of compiled patterns.
    #[must_use]
    pub fn len(&self) -> usize {
        self.matchers.len()
    }

    /// Return the underlying compiled matchers.
    #[must_use]
    pub fn matchers(&self) -> &[PatternMatcher] {
        &self.matchers
    }

    /// Encode expanded matchers as one CLI option, preserving commas read from pattern files.
    pub(crate) fn option_value(&self) -> String {
        self.matchers
            .iter()
            .map(|matcher| {
                let raw = matcher.raw();
                let escaped = split_pattern_list(raw).join("\\,");
                if raw.starts_with('@') {
                    format!("glob:{escaped}")
                } else {
                    escaped
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Return `true` if any pattern in this list matches `path`.
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        self.matchers.iter().any(|m| m.matches(path))
    }

    /// Return `true` if any pattern matches any of the candidate path forms.
    #[must_use]
    pub fn matches_any(&self, candidates: &[&str]) -> bool {
        candidates
            .iter()
            .any(|candidate| self.matchers.iter().any(|m| m.matches(candidate)))
    }
}

fn load_pattern_file(path: &Path, out: &mut Vec<PatternMatcher>) -> Result<()> {
    let contents = fs::read_to_string(path)?;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        out.push(PatternMatcher::parse(trimmed)?);
    }
    Ok(())
}

fn split_pattern_list(list: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut brace_depth = 0usize;
    let mut in_bracket = false;
    let mut escaped = false;

    for ch in list.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                current.push(ch);
                escaped = true;
            }
            '[' if !in_bracket => {
                in_bracket = true;
                current.push(ch);
            }
            ']' if in_bracket => {
                in_bracket = false;
                current.push(ch);
            }
            '{' if !in_bracket => {
                brace_depth += 1;
                current.push(ch);
            }
            '}' if !in_bracket && brace_depth > 0 => {
                brace_depth -= 1;
                current.push(ch);
            }
            ',' if !in_bracket && brace_depth == 0 => {
                parts.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    parts.push(current);
    parts
}

/// Convert a Java NIO `glob:` pattern into an anchored regular expression matching Unix-style
/// `/` paths.
fn glob_to_regex(glob: &str) -> Result<String> {
    let chars: Vec<char> = glob.chars().collect();
    let mut out = String::from("^");
    let mut idx = 0usize;
    let mut in_group = false;

    while let Some(&ch) = chars.get(idx) {
        idx += 1;
        match ch {
            '\\' => {
                let Some(&next) = chars.get(idx) else {
                    return Err(Error::InvalidPattern(format!(
                        "trailing backslash in glob: {glob}"
                    )));
                };
                idx += 1;
                push_escaped_regex_char(&mut out, next);
            }
            '*' => {
                if chars.get(idx) == Some(&'*') {
                    idx += 1;
                    out.push_str(".*");
                } else {
                    out.push_str("[^/]*");
                }
            }
            '?' => {
                out.push_str("[^/]");
            }
            '[' => {
                translate_char_class(&chars, &mut idx, &mut out, glob)?;
            }
            '{' => {
                if in_group {
                    return Err(Error::InvalidPattern(format!(
                        "nested brace groups are not allowed in glob: {glob}"
                    )));
                }
                in_group = true;
                out.push_str("(?:");
            }
            '}' => {
                if in_group {
                    in_group = false;
                    out.push(')');
                } else {
                    out.push_str("\\}");
                }
            }
            ',' => {
                if in_group {
                    out.push('|');
                } else {
                    out.push(',');
                }
            }
            other => push_escaped_regex_char(&mut out, other),
        }
    }

    if in_group {
        return Err(Error::InvalidPattern(format!(
            "unclosed '{{' in glob: {glob}"
        )));
    }

    out.push('$');
    Ok(out)
}

fn translate_char_class(
    chars: &[char],
    idx: &mut usize,
    out: &mut String,
    glob: &str,
) -> Result<()> {
    // A path component class must exclude the separator even when a range spans it.
    out.push_str("[[^/]&&[");
    if chars.get(*idx) == Some(&'!') {
        *idx += 1;
        out.push('^');
    }
    let mut has_member = chars.get(*idx) == Some(&'-');
    if has_member {
        *idx += 1;
        out.push_str("\\-");
    }
    let mut range_start = None;
    while let Some(&ch) = chars.get(*idx) {
        *idx += 1;
        match ch {
            ']' if has_member => {
                out.push_str("]]");
                return Ok(());
            }
            ']' => break,
            '/' => {
                return Err(Error::InvalidPattern(format!(
                    "name separator in glob class: {glob}"
                )));
            }
            '-' => {
                let Some(start) = range_start.take() else {
                    return Err(Error::InvalidPattern(format!(
                        "invalid range in glob: {glob}"
                    )));
                };
                match chars.get(*idx).copied() {
                    Some(']') => out.push_str("\\-"),
                    Some(end) if end != '/' && start <= end => {
                        *idx += 1;
                        out.push('-');
                        push_escaped_class_char(out, end);
                    }
                    _ => {
                        return Err(Error::InvalidPattern(format!(
                            "invalid range in glob: {glob}"
                        )));
                    }
                }
            }
            member => {
                range_start = Some(member);
                push_escaped_class_char(out, member);
            }
        }
        has_member = true;
    }
    Err(Error::InvalidPattern(format!(
        "empty or unclosed class in glob: {glob}"
    )))
}

fn push_escaped_regex_char(out: &mut String, ch: char) {
    if matches!(
        ch,
        '.' | '+' | '(' | ')' | '|' | '^' | '$' | '[' | ']' | '{' | '}' | '\\' | '*' | '?'
    ) {
        out.push('\\');
    }
    out.push(ch);
}

fn push_escaped_class_char(out: &mut String, ch: char) {
    if matches!(ch, '\\' | '[' | ']' | '-' | '^' | '&' | '~') {
        out.push('\\');
    }
    out.push(ch);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_pattern_files_round_trip_through_a_saved_option() -> Result<()> {
        let patterns = PatternList::from_matchers(
            [
                "regex:/data/a,b",
                "@metadata",
                "glob:**/{src,doc}/[a,b].txt",
            ]
            .into_iter()
            .map(PatternMatcher::parse)
            .collect::<Result<Vec<_>>>()?,
        );
        let restored = PatternList::parse(&patterns.option_value())?;
        for path in [
            "/data/a,b",
            "@metadata",
            "/a/doc/b.txt",
            "/data/a",
            "metadata",
        ] {
            assert_eq!(restored.matches(path), patterns.matches(path), "{path}");
        }
        assert!(restored.matches("/data/a,b"));
        assert!(restored.matches("@metadata"));
        Ok(())
    }

    #[test]
    fn test_glob_and_regex_patterns() -> Result<()> {
        let list = PatternList::parse("**.java,glob:/java.base/lib/client/**,regex:.*\\.jcov")?;
        assert_eq!(list.len(), 3);
        assert!(list.matches("foo/Bar.java"));
        assert!(list.matches("/java.base/lib/client/libjvm.so"));
        assert!(list.matches("/demo.mod/coverage/data.jcov"));
        assert!(!list.matches("/java.base/java/lang/Object.class"));
        Ok(())
    }

    #[test]
    fn test_brace_groups_and_char_classes() -> Result<()> {
        let list = PatternList::parse("**.{txt,md},glob:file_[!0-9].dat")?;
        assert!(list.matches("/mod/doc/README.md"));
        assert!(list.matches("/mod/doc/notes.txt"));
        assert!(list.matches("file_a.dat"));
        assert!(!list.matches("file_5.dat"));
        Ok(())
    }

    #[test]
    fn test_pattern_file_loading() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;
        let pat_file = dir.path().join("excludes.txt");
        fs::write(&pat_file, "# comment\n**.bak\n\nregex:.*/secret\\.key\n")?;
        let spec = format!("@{}", pat_file.display());
        let list = PatternList::parse(&spec)?;
        assert!(list.matches("a/b/c.bak"));
        assert!(list.matches("/my.mod/conf/secret.key"));
        assert!(!list.matches("/my.mod/conf/public.key"));
        Ok(())
    }

    #[test]
    fn glob_character_classes_match_java_path_components() -> Result<()> {
        for (pattern, accepted, rejected) in [
            ("[!a]", "b^]-", "a/"),
            ("[^a]", "^a", "b/"),
            ("[[]", "[", "]/"),
            ("[a&&c]", "a&c", "b/"),
            ("[a~~c]", "a~c", "b/"),
            ("[.-0]", ".0", "/1"),
            ("[-ac]", "-ac", "b/"),
            ("[a-cx-]", "abcx-", "d/"),
        ] {
            let matcher = PatternMatcher::parse(pattern)?;
            for ch in accepted.chars() {
                assert!(
                    matcher.matches(&ch.to_string()),
                    "{ch} should match {pattern}"
                );
            }
            for ch in rejected.chars() {
                assert!(
                    !matcher.matches(&ch.to_string()),
                    "{ch} should miss {pattern}"
                );
            }
        }
        for pattern in ["[!a/]", "[/]", "[--a]", "[a-z-]", "[a-b-c]", "[]]", "[!]"] {
            assert!(PatternMatcher::parse(pattern).is_err(), "{pattern}");
        }
        Ok(())
    }

    #[test]
    fn pattern_list_preserves_escaped_separators_and_filter_order() -> Result<()> {
        let first = PatternMatcher::parse("glob:**/{java,javax}/[a-c]?.class")?;
        let mut filters = PatternList::from_matchers(vec![first]);
        filters.push(PatternMatcher::parse(r"glob:**/file\,one")?);
        filters.extend_from(PatternList::parse("regex:.*/last,glob:**/file}")?);
        assert_eq!(
            filters
                .matchers()
                .iter()
                .map(PatternMatcher::raw)
                .collect::<Vec<_>>(),
            [
                "glob:**/{java,javax}/[a-c]?.class",
                r"glob:**/file\,one",
                "regex:.*/last",
                "glob:**/file}"
            ]
        );
        for entry in [
            r"module\java\b2.class",
            "module/javax/c3.class",
            "module/file,one",
            "module/file}",
        ] {
            assert!(filters.matches(entry), "{entry}");
        }
        assert!(filters.matches_any(&["module/miss", "module/last"]));
        assert!(!filters.matches("module/java/d1.class"));
        assert!(PatternList::parse("@").is_err());
        Ok(())
    }

    #[test]
    fn test_invalid_patterns_rejected() {
        assert!(PatternList::parse("").is_err());
        assert!(PatternMatcher::parse("").is_err());
        assert!(PatternMatcher::parse("glob:").is_err());
        assert!(PatternMatcher::parse("regex:").is_err());
        assert!(PatternMatcher::parse("regex:[unclosed").is_err());
        assert!(PatternMatcher::parse("{unclosed").is_err());
        assert!(PatternMatcher::parse("[unclosed").is_err());
        assert!(PatternMatcher::parse(r"trailing\").is_err());
        assert!(PatternMatcher::parse("{a,{b,c}}").is_err());
        assert!(PatternMatcher::parse("[z-a]").is_err());
        assert!(PatternMatcher::parse("[a-/]").is_err());
        assert!(PatternMatcher::parse("[a-").is_err());
    }

    #[test]
    fn test_pattern_list_new_single_star_and_literal_comma() -> Result<()> {
        let empty = PatternList::new();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(!empty.matches("anything"));

        let single_star = PatternMatcher::parse("glob:dir/*.class")?;
        assert!(single_star.matches("dir/Foo.class"));
        assert!(!single_star.matches("dir/sub/Foo.class"));

        let comma_glob = PatternMatcher::parse("glob:a,b.txt")?;
        assert!(comma_glob.matches("a,b.txt"));
        assert!(!comma_glob.matches("a"));
        Ok(())
    }
}
