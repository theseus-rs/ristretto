//! `OpenJDK`-compatible `@argfile` command-line argument expansion.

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
            if ch == q {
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
mod tests {
    use super::*;

    #[test]
    fn test_expand_args_double_dash_bare_at_and_max_depth() {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().unwrap();
        let recursive = dir.path().join("loop.args");
        let at_loop = format!("@{}", recursive.display());
        fs::write(
            &recursive,
            format!("\"{}\"\n", at_loop.replace('\\', "\\\\")),
        )
        .unwrap();

        // `--` disables `@` expansion for subsequent arguments; bare `@` is passed through
        let args = vec![
            "@".to_string(),
            "-s".to_string(),
            "--".to_string(),
            "@not_expanded".to_string(),
        ];
        let expanded = expand_args(&args).unwrap();
        assert_eq!(expanded, args);

        // Self-recursive argfile triggers MAX_INCLUDE_DEPTH error
        let err = expand_args(&[at_loop]).unwrap_err();
        assert!(
            matches!(err, Error::InvalidOption(msg) if msg.contains("argument file nesting too deep"))
        );
    }

    #[test]
    fn test_tokenize_argfile_quotes_escapes_continuations_and_comments() {
        let input = "\
# leading comment
\"line\\nbreak\\r\\t\\f\\\"\\\\\\x\"
'single quoted'
\"cont1\\\n   \tpart2\"
\"cont2\\\r\n  \tpart3\"
\"cont3\\\r \tpart4\"
foo#notcomment
# trailing comment without newline";
        let tokens = tokenize_argfile(input);
        assert_eq!(
            tokens,
            vec![
                "line\nbreak\r\t\u{000C}\"\\x",
                "single quoted",
                "cont1part2",
                "cont2part3",
                "cont3part4",
                "foo#notcomment",
            ]
        );

        // Trailing token without newline and trailing backslash at EOF inside quotes
        assert_eq!(tokenize_argfile("-v"), vec!["-v"]);
        assert_eq!(tokenize_argfile("\"dangling\\"), vec!["dangling"]);
    }
}
