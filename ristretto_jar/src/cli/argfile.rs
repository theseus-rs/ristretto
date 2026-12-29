//! OpenJDK-compatible `@argfile` command-line argument expansion.

use crate::error::{Error, Result};
use std::fs;
use std::path::Path;

const MAX_INCLUDE_DEPTH: usize = 32;

/// Expand any `@<file>` arguments in `args`, recursively up to a safe nesting limit.
///
/// Arguments appearing after `--` are not expanded.
pub(crate) fn expand_args(args: &[String]) -> Result<Vec<String>> {
    expand_args_inner(args, 0)
}

fn expand_args_inner(args: &[String], depth: usize) -> Result<Vec<String>> {
    let mut result = Vec::with_capacity(args.len());
    let mut literal_only = false;

    for arg in args {
        if literal_only {
            result.push(arg.clone());
            continue;
        }
        if arg == "--" {
            literal_only = true;
            result.push(arg.clone());
            continue;
        }
        if let Some(path) = arg.strip_prefix('@') {
            if path.is_empty() {
                result.push(arg.clone());
                continue;
            }
            if depth >= MAX_INCLUDE_DEPTH {
                return Err(Error::InvalidOption(format!(
                    "argument file nesting too deep: @{path}"
                )));
            }
            let content = fs::read_to_string(Path::new(path))?;
            let tokens = tokenize_argfile(&content);
            let expanded = expand_args_inner(&tokens, depth + 1)?;
            result.extend(expanded);
        } else {
            result.push(arg.clone());
        }
    }

    Ok(result)
}

/// Tokenize an `OpenJDK` argument file (whitespace-separated tokens, single/double quotes,
/// backslash escapes inside quotes, and `#` line comments).
fn tokenize_argfile(content: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = content.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if matches!(ch, '\n' | '\r') {
                quote = None;
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            } else if ch == q {
                quote = None;
            } else if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    match escaped {
                        'n' => current.push('\n'),
                        'r' => current.push('\r'),
                        't' => current.push('\t'),
                        'f' => current.push('\u{000C}'),
                        '\n' => {
                            while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                                chars.next();
                            }
                        }
                        '\r' => {
                            if chars.peek() == Some(&'\n') {
                                chars.next();
                            }
                            while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                                chars.next();
                            }
                        }
                        other => current.push(other),
                    }
                }
            } else {
                current.push(ch);
            }
            continue;
        }

        match ch {
            '#' if !in_token => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '\'' | '"' => {
                quote = Some(ch);
                in_token = true;
            }
            other => {
                current.push(other);
                in_token = true;
            }
        }
    }

    if in_token {
        tokens.push(current);
    }

    tokens
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit tests assert expected argfile expansion and tokenization behavior"
)]
mod tests {
    use super::*;

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            tempfile::tempdir_in("/tmp")
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[test]
    fn test_expand_args_literal_separator_and_bare_at() -> Result<()> {
        let args: Vec<String> = vec![
            "-c".to_string(),
            "@".to_string(),
            "--".to_string(),
            "@not-a-file".to_string(),
            "file.txt".to_string(),
        ];
        let expanded = expand_args(&args)?;
        assert_eq!(expanded, args);
        Ok(())
    }

    #[test]
    fn test_expand_args_nesting_limit_rejected() -> Result<()> {
        let dir = create_tempdir()?;
        let self_ref = dir.path().join("loop.args");
        let at_self = format!("@{}", self_ref.display());
        fs::write(&self_ref, format!("{at_self}\n"))?;

        let err = expand_args(&[at_self]);
        assert!(matches!(&err, Err(Error::InvalidOption(msg)) if msg.contains("nesting too deep")));
        Ok(())
    }

    #[test]
    fn test_tokenize_argfile_escapes_continuations_quotes_and_eof() {
        // Escape sequences inside double and single quotes, plus literal escapes and trailing EOF token.
        let content = "\"a\\nb\\rc\\td\\fe\\\\g\\\"h\" 'single\\nval' \"line1\\\n  \tline2\" \"cr1\\\r  cr2\" \"crlf1\\\r\n\tcrlf2\" # comment\nlast_token";
        let tokens = tokenize_argfile(content);
        assert_eq!(
            tokens,
            vec![
                "a\nb\rc\td\u{000C}e\\g\"h",
                "single\nval",
                "line1line2",
                "cr1cr2",
                "crlf1crlf2",
                "last_token",
            ]
        );

        // Trailing backslash at EOF inside quotes and unterminated comment at EOF.
        assert_eq!(tokenize_argfile("\"dangling\\"), vec!["dangling"]);
        assert_eq!(tokenize_argfile("tok # trailing comment"), vec!["tok"]);
    }
}
