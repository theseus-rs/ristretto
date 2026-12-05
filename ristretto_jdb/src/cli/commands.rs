//! Execution control, breakpoint, watchpoint, exception, tracing, and meta commands for
//! `InteractiveShell`.

use super::InteractiveShell;
use super::args::{parse_u32_flag, split_shell_words};
use super::parse::{
    parse_breakpoint_target, parse_catch_args, parse_id_token, parse_stop_spec, parse_watch_args,
    split_first_word,
};
use crate::error::{Error, Result};
use crate::protocol::{StepDepth, StepSize, SuspendPolicy};
use crate::session::RequestStatus;
use std::io::Write;

impl InteractiveShell {
    pub(super) fn cmd_repeat<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        match rest.trim() {
            "" => {
                let state = if self.repeat_enabled { "on" } else { "off" };
                let _ = writeln!(stdout, "Repeat is {state}.");
            }
            "on" => {
                self.repeat_enabled = true;
                let _ = writeln!(stdout, "Repeat is on.");
            }
            "off" => {
                self.repeat_enabled = false;
                let _ = writeln!(stdout, "Repeat is off.");
            }
            other => {
                return Err(Error::InvalidCommand(format!(
                    "Usage: repeat [on|off], got '{other}'"
                )));
            }
        }
        Ok(())
    }

    pub(super) fn cmd_dbgtrace<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let flags = if rest.trim().is_empty() {
            0
        } else {
            parse_u32_flag(rest.trim())
                .map_err(|_| Error::InvalidCommand(format!("invalid dbgtrace flags '{rest}'")))?
        };
        self.opts.dbgtrace = flags;
        if let Some(session) = &self.session {
            session.client().set_dbgtrace(flags);
        }
        let _ = writeln!(stdout, "dbgtrace flags set to {flags}");
        Ok(())
    }

    pub(super) fn cmd_sourcepath<W1: Write>(&mut self, rest: &str, stdout: &mut W1) {
        if rest.trim().is_empty() {
            if let Some(session) = &self.session {
                let joined = std::env::join_paths(session.source_paths())
                    .map_or_default(|s| s.to_string_lossy().into_owned());
                let _ = writeln!(stdout, "{joined}");
            } else {
                let _ = writeln!(stdout, "{}", self.opts.sourcepath.as_deref().unwrap_or(""));
            }
        } else {
            self.opts.sourcepath = Some(rest.trim().to_string());
            if let Some(session) = self.session.as_mut() {
                session.set_source_path_str(rest.trim());
            }
        }
    }

    pub(super) fn cmd_exclude<W1: Write>(&mut self, rest: &str, stdout: &mut W1) {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            let _ = writeln!(stdout, "{}", self.excludes.join(", "));
            return;
        }
        let new_excludes = if trimmed.eq_ignore_ascii_case("none") || trimmed == "\"none\"" {
            Vec::new()
        } else {
            trimmed
                .split([',', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        };
        self.excludes.clone_from(&new_excludes);
        if let Some(session) = self.session.as_mut() {
            session.set_exclude_patterns(new_excludes);
        }
    }

    pub(super) fn cmd_monitor<W1: Write>(&mut self, rest: &str, stdout: &mut W1) {
        if rest.trim().is_empty() {
            for (id, cmd) in &self.monitors {
                let _ = writeln!(stdout, "{id}: {cmd}");
            }
        } else {
            self.monitors
                .insert(self.next_monitor_id, rest.trim().to_string());
            self.next_monitor_id += 1;
        }
    }

    pub(super) fn cmd_unmonitor<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let num = rest
            .trim()
            .parse::<usize>()
            .map_err(|_| Error::InvalidCommand("Usage: unmonitor <monitor#>".to_string()))?;
        let removed = self
            .monitors
            .remove(&num)
            .ok_or_else(|| Error::NotFound(format!("monitor #{num} not found")))?;
        let _ = writeln!(stdout, "Unmonitoring {num}: {removed}");
        Ok(())
    }

    pub(super) fn cmd_read<W1: Write, W2: Write>(
        &mut self,
        rest: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        let path = rest.trim();
        if path.is_empty() {
            return Err(Error::InvalidCommand("Usage: read <filename>".to_string()));
        }
        let content = std::fs::read_to_string(path)?;
        for line in content.lines() {
            if self.should_exit {
                break;
            }
            self.execute_line(line, stdout, stderr);
        }
        Ok(())
    }

    pub(super) fn cmd_run<W1: Write, W2: Write>(
        &mut self,
        rest: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        if self.session.is_none() {
            let mut words = split_shell_words(rest).into_iter();
            let override_class = words.next();
            let override_args: Vec<String> = words.collect();
            let display_class = override_class
                .as_deref()
                .or(self.opts.main_class.as_deref())
                .unwrap_or("");
            let _ = writeln!(stdout, "run {display_class}");
            self.launch_target(override_class, override_args, true, stdout)?;
        }
        {
            let session = self.require_session_mut()?;
            session.cont()?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    pub(super) fn cmd_cont<W1: Write, W2: Write>(
        &mut self,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        {
            let session = self.require_session_mut()?;
            session.cont()?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    pub(super) fn cmd_step<W1: Write, W2: Write>(
        &mut self,
        rest: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        let depth = match rest.trim() {
            "" => StepDepth::Into,
            "up" => StepDepth::Out,
            other => {
                return Err(Error::InvalidCommand(format!(
                    "Usage: step [up], got '{other}'"
                )));
            }
        };
        {
            let session = self.require_session_mut()?;
            session.step(StepSize::Line, depth)?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    pub(super) fn cmd_stepi<W1: Write, W2: Write>(
        &mut self,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        {
            let session = self.require_session_mut()?;
            session.step(StepSize::Min, StepDepth::Into)?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    pub(super) fn cmd_next<W1: Write, W2: Write>(
        &mut self,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        {
            let session = self.require_session_mut()?;
            session.step(StepSize::Line, StepDepth::Over)?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    pub(super) fn cmd_pop<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let (tid, frame) = session.current_frame()?;
        session
            .client()
            .stack_frame_pop_frames(tid, frame.frame_id)?;
        let _ = writeln!(stdout, "Popped frame.");
        Ok(())
    }

    pub(super) fn cmd_suspend<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        if rest.trim().is_empty() {
            session.client().vm_suspend()?;
            let _ = writeln!(stdout, "All threads suspended.");
        } else {
            for tok in rest.split_whitespace() {
                let tid = parse_id_token(tok)?;
                session.client().thread_suspend(tid)?;
            }
        }
        Ok(())
    }

    pub(super) fn cmd_resume<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        if rest.trim().is_empty() {
            session.client().vm_resume()?;
            let _ = writeln!(stdout, "All threads resumed.");
        } else {
            for tok in rest.split_whitespace() {
                let tid = parse_id_token(tok)?;
                session.client().thread_resume(tid)?;
            }
        }
        Ok(())
    }

    pub(super) fn cmd_kill<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (tid_str, expr_str) = split_first_word(rest)
            .ok_or_else(|| Error::InvalidCommand("Usage: kill <thread id> <expr>".to_string()))?;
        if expr_str.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: kill <thread id> <expr>".to_string(),
            ));
        }
        let tid = parse_id_token(tid_str)?;
        let session = self.require_session_mut()?;
        let val = session.eval(expr_str)?;
        let exc_id = val.as_object_id().filter(|&id| id != 0).ok_or_else(|| {
            Error::Evaluation("kill expression must evaluate to a Throwable object".to_string())
        })?;
        session.client().thread_stop(tid, exc_id)?;
        let _ = writeln!(stdout, "killed thread 0x{tid:x}");
        Ok(())
    }

    pub(super) fn cmd_interrupt<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let tid = parse_id_token(rest.trim())?;
        let session = self.require_session_mut()?;
        session.client().thread_interrupt(tid)?;
        let _ = writeln!(stdout, "Interrupted thread 0x{tid:x}");
        Ok(())
    }

    pub(super) fn cmd_stop<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            self.list_breakpoints(stdout);
            return Ok(());
        }
        let (target, options) = parse_stop_spec(trimmed)?;
        if let Some(session) = self.session.as_mut() {
            match session.set_breakpoint(target.clone(), options)? {
                RequestStatus::Active => {
                    let _ = writeln!(stdout, "Set breakpoint {target}");
                }
                RequestStatus::Deferred => {
                    let _ = writeln!(
                        stdout,
                        "Deferring breakpoint {target}.\nIt will be set after the class is loaded."
                    );
                }
            }
        } else {
            self.pending_breakpoints.push((target.clone(), options));
            let _ = writeln!(
                stdout,
                "Deferring breakpoint {target}.\nIt will be set after the class is loaded."
            );
        }
        Ok(())
    }

    pub(super) fn cmd_clear<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            self.list_breakpoints(stdout);
            return Ok(());
        }
        let target = parse_breakpoint_target(trimmed)?;
        if let Some(session) = self.session.as_mut() {
            session.clear_breakpoint(&target)?;
            let _ = writeln!(stdout, "Removed: breakpoint {target}");
        } else if let Some(idx) = self
            .pending_breakpoints
            .iter()
            .position(|(t, _)| t == &target)
        {
            self.pending_breakpoints.remove(idx);
            let _ = writeln!(stdout, "Removed: breakpoint {target}");
        } else {
            return Err(Error::NotFound(format!("Not found: breakpoint {target}")));
        }
        Ok(())
    }

    fn list_breakpoints<W1: Write>(&self, stdout: &mut W1) {
        let mut any = false;
        if let Some(session) = &self.session {
            if !session.breakpoints().is_empty() {
                let _ = writeln!(stdout, "Breakpoints set:");
                for bp in session.breakpoints() {
                    let _ = writeln!(stdout, "\tbreakpoint {}", bp.target);
                }
                any = true;
            }
        } else if !self.pending_breakpoints.is_empty() {
            let _ = writeln!(stdout, "Breakpoints set:");
            for (target, _) in &self.pending_breakpoints {
                let _ = writeln!(stdout, "\tbreakpoint {target}");
            }
            any = true;
        }
        if !any {
            let _ = writeln!(stdout, "No breakpoints set.");
        }
    }

    pub(super) fn cmd_catch<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (caught, uncaught, pattern) = parse_catch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            match session.catch_exception(&pattern, caught, uncaught)? {
                RequestStatus::Active => {
                    let _ = writeln!(stdout, "Set catch {pattern}");
                }
                RequestStatus::Deferred => {
                    let _ = writeln!(
                        stdout,
                        "Deferring exception catch {pattern}.\nIt will be set after the class is loaded."
                    );
                }
            }
        } else {
            self.pending_catches
                .push((pattern.clone(), caught, uncaught));
            let _ = writeln!(
                stdout,
                "Deferring exception catch {pattern}.\nIt will be set after the class is loaded."
            );
        }
        Ok(())
    }

    pub(super) fn cmd_ignore<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (_, _, pattern) = parse_catch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            session.ignore_exception(&pattern)?;
            let _ = writeln!(stdout, "Removed: exception catch {pattern}");
        } else if let Some(idx) = self
            .pending_catches
            .iter()
            .position(|(p, _, _)| p == &pattern)
        {
            self.pending_catches.remove(idx);
            let _ = writeln!(stdout, "Removed: exception catch {pattern}");
        } else {
            return Err(Error::NotFound(format!(
                "Not found: exception catch {pattern}"
            )));
        }
        Ok(())
    }

    pub(super) fn cmd_watch<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (kind, class_name, field_name) = parse_watch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            match session.set_watchpoint(&class_name, &field_name, kind)? {
                RequestStatus::Active => {
                    let _ = writeln!(stdout, "Set watchpoint {class_name}.{field_name}");
                }
                RequestStatus::Deferred => {
                    let _ = writeln!(
                        stdout,
                        "Deferring watchpoint {class_name}.{field_name}.\nIt will be set after the class is loaded."
                    );
                }
            }
        } else {
            self.pending_watchpoints
                .push((class_name.clone(), field_name.clone(), kind));
            let _ = writeln!(
                stdout,
                "Deferring watchpoint {class_name}.{field_name}.\nIt will be set after the class is loaded."
            );
        }
        Ok(())
    }

    pub(super) fn cmd_unwatch<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (kind, class_name, field_name) = parse_watch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            session.clear_watchpoint(&class_name, &field_name, kind)?;
        } else {
            let mut found = false;
            self.pending_watchpoints
                .retain_mut(|(class, field, active)| {
                    if class != &class_name || field != &field_name {
                        return true;
                    }
                    let remaining = active.without(kind);
                    found |= remaining != Some(*active);
                    if let Some(remaining) = remaining {
                        *active = remaining;
                        true
                    } else {
                        false
                    }
                });
            if !found {
                return Err(Error::NotFound(format!(
                    "Not found: watchpoint {class_name}.{field_name}"
                )));
            }
        }
        let _ = writeln!(stdout, "Removed: watchpoint {class_name}.{field_name}");
        Ok(())
    }

    pub(super) fn cmd_trace<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let mut tokens: Vec<&str> = rest.split_whitespace().collect();
        let mut policy = SuspendPolicy::All;
        if tokens.first().copied() == Some("go") {
            policy = SuspendPolicy::None;
            tokens.remove(0);
        }
        let mut exits_only = false;
        let mut thread_id = None;
        match tokens.as_slice() {
            ["methods"] => {}
            ["methods", tid] => thread_id = Some(parse_id_token(tid)?),
            ["method", "exit" | "exits"] => exits_only = true,
            ["method", "exit" | "exits", tid] => {
                exits_only = true;
                thread_id = Some(parse_id_token(tid)?);
            }
            _ => {
                return Err(Error::InvalidCommand(
                    "Usage: trace [go] methods [thread] | trace [go] method exit|exits [thread]"
                        .to_string(),
                ));
            }
        }
        let session = self.require_session_mut()?;
        session.trace_methods(policy, thread_id, exits_only)?;
        let _ = writeln!(stdout, "Method tracing enabled.");
        Ok(())
    }

    pub(super) fn cmd_untrace<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        session.untrace_methods();
        let _ = writeln!(stdout, "Method tracing disabled.");
        Ok(())
    }
}
