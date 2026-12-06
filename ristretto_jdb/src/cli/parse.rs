//! Parsing helpers for interactive `jdb` command arguments (IDs, breakpoints, watchpoints,
//! exception catches).

use crate::error::{Error, Result};
use crate::protocol::SuspendPolicy;
use crate::session::{BreakpointOptions, BreakpointTarget, WatchKind};

pub(super) fn split_first_word(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(idx) => {
            let first = trimmed.get(..idx)?;
            let rest = trimmed.get(idx..)?.trim();
            Some((first, rest))
        }
        None => Some((trimmed, "")),
    }
}

pub(super) fn parse_id_token(token: &str) -> Result<u64> {
    let trimmed = token.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .map_err(|_| Error::InvalidCommand(format!("invalid hex id '{trimmed}'")))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| Error::InvalidCommand(format!("invalid numeric id '{trimmed}'")))
    }
}

pub(super) fn parse_stop_spec(rest: &str) -> Result<(BreakpointTarget, BreakpointOptions)> {
    let mut options = BreakpointOptions::default();
    let mut remaining = rest.trim();

    loop {
        let Some((word, after)) = split_first_word(remaining) else {
            return Err(Error::InvalidCommand(
                "Usage: stop [go|thread] [<thread_id>] <at|in> <location>".to_string(),
            ));
        };
        match word {
            "go" => {
                options.suspend_policy = SuspendPolicy::None;
                remaining = after;
            }
            "thread" => {
                options.suspend_policy = SuspendPolicy::EventThread;
                remaining = after;
            }
            "at" | "in" => {
                let target = parse_breakpoint_target(after)?;
                return Ok((target, options));
            }
            other if parse_id_token(other).is_ok() => {
                options.thread_id = Some(parse_id_token(other)?);
                remaining = after;
            }
            _ => {
                return Err(Error::InvalidCommand(
                    "Usage: stop [go|thread] [<thread_id>] <at|in> <location>".to_string(),
                ));
            }
        }
    }
}

pub(super) fn parse_breakpoint_target(spec: &str) -> Result<BreakpointTarget> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(Error::InvalidCommand(
            "missing breakpoint location".to_string(),
        ));
    }
    if let Some((class_name, line_str)) = spec.rsplit_once(':') {
        let line = line_str
            .trim()
            .parse::<i32>()
            .map_err(|_| Error::InvalidCommand(format!("invalid line number '{line_str}'")))?;
        if class_name.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "missing class name in line breakpoint".to_string(),
            ));
        }
        return Ok(BreakpointTarget::Line {
            class_name: class_name.trim().to_string(),
            line,
        });
    }

    let (base, arg_types) = if let Some(lparen) = spec.find('(') {
        let rparen = spec
            .rfind(')')
            .ok_or_else(|| Error::InvalidCommand("missing ')' in method breakpoint".to_string()))?;
        let args_inner = spec
            .get(lparen + 1..rparen)
            .ok_or_else(|| Error::InvalidCommand("invalid method signature".to_string()))?
            .trim();
        let parsed_args = if args_inner.is_empty() {
            Vec::new()
        } else {
            args_inner
                .split(',')
                .map(|s| s.trim().to_string())
                .collect()
        };
        let prefix = spec
            .get(..lparen)
            .ok_or_else(|| Error::InvalidCommand("invalid method prefix".to_string()))?;
        (prefix.trim(), Some(parsed_args))
    } else {
        (spec, None)
    };

    let (class_name, method_name) = base.rsplit_once('.').ok_or_else(|| {
        Error::InvalidCommand(format!(
            "invalid breakpoint location '{spec}'; expected <class>:<line> or <class>.<method>"
        ))
    })?;
    if class_name.is_empty() || method_name.is_empty() {
        return Err(Error::InvalidCommand(format!(
            "invalid method breakpoint '{spec}'"
        )));
    }
    Ok(BreakpointTarget::Method {
        class_name: class_name.to_string(),
        method_name: method_name.to_string(),
        arg_types,
    })
}

pub(super) fn parse_catch_args(rest: &str) -> Result<(bool, bool, String)> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidCommand(
            "Usage: catch [uncaught|caught|all] <class id>|<class pattern>".to_string(),
        ));
    }
    if let Some((first, after)) = split_first_word(trimmed)
        && !after.is_empty()
    {
        match first {
            "caught" => return Ok((true, false, after.to_string())),
            "uncaught" => return Ok((false, true, after.to_string())),
            "all" => return Ok((true, true, after.to_string())),
            _ => {}
        }
    }
    Ok((true, true, trimmed.to_string()))
}

pub(super) fn parse_watch_args(rest: &str) -> Result<(WatchKind, String, String)> {
    let trimmed = rest.trim();
    let (kind, spec) = if let Some((first, after)) = split_first_word(trimmed)
        && !after.is_empty()
    {
        match first {
            "access" => (WatchKind::Access, after),
            "all" => (WatchKind::All, after),
            _ => (WatchKind::Modification, trimmed),
        }
    } else {
        (WatchKind::Modification, trimmed)
    };
    let (class_name, field_name) = spec.rsplit_once('.').ok_or_else(|| {
        Error::InvalidCommand("Usage: watch [access|all] <class id>.<field name>".to_string())
    })?;
    if class_name.is_empty() || field_name.is_empty() {
        return Err(Error::InvalidCommand(format!(
            "invalid watch target '{spec}'"
        )));
    }
    Ok((kind, class_name.to_string(), field_name.to_string()))
}
