//! `OpenJDK`-compatible `@argfile` command-line argument expansion.

use std::fs;
use std::path::Path;

const MAX_INCLUDE_DEPTH: usize = 32;

/// Error returned when expanding an `@argfile` fails.
#[derive(Debug)]
pub(crate) struct ArgFileError {
    pub(crate) message: String,
}

/// Expands any `@<file>` arguments in `args`, recursively up to a safe nesting limit.
pub(crate) fn expand_args(args: &[String]) -> Result<Vec<String>, ArgFileError> {
    expand_args_inner(args, 0)
}

fn expand_args_inner(args: &[String], depth: usize) -> Result<Vec<String>, ArgFileError> {
    let mut result = Vec::with_capacity(args.len());

    for arg in args {
        if let Some(path) = arg.strip_prefix('@') {
            if path.is_empty() {
                result.push(arg.clone());
                continue;
            }
            if depth >= MAX_INCLUDE_DEPTH {
                return Err(ArgFileError {
                    message: format!("argument file nesting too deep: @{path}"),
                });
            }
            let content = fs::read_to_string(Path::new(path)).map_err(|_| ArgFileError {
                message: format!("could not open `{path}'"),
            })?;
            let tokens = tokenize_argfile(&content);
            let expanded = expand_args_inner(&tokens, depth + 1)?;
            result.extend(expanded);
        } else {
            result.push(arg.clone());
        }
    }

    Ok(result)
}

/// Tokenizes an `OpenJDK` argument file (whitespace-separated tokens, single/double quotes,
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
