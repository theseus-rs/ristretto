//! `OpenJDK` `jmod --exclude` glob and regular expression path matching.

use crate::error::{Error, Result};
use regex::Regex;

/// Compiled `--exclude` pattern matching relative file paths inside a `JMOD` section.
///
/// Supports the three `OpenJDK` `jmod --exclude` syntaxes:
/// - `<glob-pattern>` (shorthand for `glob:<glob-pattern>`)
/// - `glob:<glob-pattern>` (Java NIO `FileSystem.getPathMatcher("glob:...")` semantics)
/// - `regex:<regex-pattern>` (full-path regular expression)
#[derive(Clone, Debug)]
pub struct ExcludePattern {
    raw: String,
    regex: Regex,
}

impl ExcludePattern {
    /// Parse and compile a single `<glob>`, `glob:<glob>`, or `regex:<regex>` pattern.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPattern`] if the pattern is empty or has invalid glob/regex syntax.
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

    /// Parse a comma-separated list of exclude patterns (`--exclude <pattern-list>`).
    ///
    /// Commas inside `{a,b}` brace groups or `[...]` character classes are preserved as part of
    /// the enclosing pattern rather than splitting the list.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPattern`] if any pattern in the list is empty or malformed.
    pub fn parse_list(list: &str) -> Result<Vec<Self>> {
        if list.is_empty() {
            return Err(Error::InvalidPattern("empty pattern list".to_string()));
        }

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

        let mut compiled = Vec::with_capacity(parts.len());
        for part in parts {
            compiled.push(Self::parse(&part)?);
        }
        Ok(compiled)
    }

    /// Return the original pattern string.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// Return `true` if `relative_path` matches this exclude pattern.
    ///
    /// Windows backslashes are normalized to `/` before matching.
    #[must_use]
    pub fn matches(&self, relative_path: &str) -> bool {
        if relative_path.contains('\\') {
            let normalized = relative_path.replace('\\', "/");
            self.regex.is_match(&normalized)
        } else {
            self.regex.is_match(relative_path)
        }
    }
}

/// Convert a Java NIO `glob:` pattern into an anchored regular expression matching Unix-style
/// relative paths (`/` separator).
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
    out.push('[');
    let negated = if chars.get(*idx) == Some(&'!') {
        *idx += 1;
        out.push('^');
        // Never allow negated character class to cross `/`.
        out.push('/');
        true
    } else {
        false
    };

    let mut closed = false;
    let mut first = true;
    while let Some(&ch) = chars.get(*idx) {
        *idx += 1;
        if ch == ']' && !first {
            closed = true;
            break;
        }
        first = false;
        if ch == '/' && !negated {
            return Err(Error::InvalidPattern(format!(
                "explicit '/' in character class in glob: {glob}"
            )));
        }
        if ch == '\\' {
            let Some(&escaped) = chars.get(*idx) else {
                return Err(Error::InvalidPattern(format!(
                    "unterminated escape in character class in glob: {glob}"
                )));
            };
            *idx += 1;
            push_escaped_class_char(out, escaped);
        } else if ch == '^' && !negated && out.ends_with('[') {
            out.push_str("\\^");
        } else {
            out.push(ch);
        }
    }

    if !closed {
        return Err(Error::InvalidPattern(format!(
            "unclosed '[' in glob: {glob}"
        )));
    }
    out.push(']');
    Ok(())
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
    if matches!(ch, '\\' | '[' | ']' | '-' | '^') {
        out.push('\\');
    }
    out.push(ch);
}
