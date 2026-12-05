//! Breakpoints, watchpoints, exception catches, method tracing, stepping, and execution control.

use super::DebugSession;
use super::types::{
    BreakpointEntry, BreakpointOptions, BreakpointTarget, ExceptionCatchEntry, RequestStatus,
    WatchKind, WatchpointEntry,
};
use crate::client::MethodInfo;
use crate::error::{Error, Result};
use crate::protocol::{
    EventKind, EventModifier, Location, StepDepth, StepSize, SuspendPolicy, TypeTag,
    class_pattern_matches, parse_method_signature,
};

impl DebugSession {
    /// Sets a line breakpoint at `class_name:line` with default options.
    ///
    /// Automatically defers the breakpoint via `CLASS_PREPARE` if `class_name` is not yet loaded.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if the loaded class has no executable code at `line`, or a JDWP
    /// error.
    pub fn set_breakpoint_at_line(&mut self, class_name: &str, line: i32) -> Result<RequestStatus> {
        self.set_breakpoint(
            BreakpointTarget::Line {
                class_name: class_name.to_string(),
                line,
            },
            BreakpointOptions::default(),
        )
    }

    /// Sets a method-entry breakpoint at `class_name.method_name` with optional argument types.
    ///
    /// Automatically defers via `CLASS_PREPARE` if `class_name` is not yet loaded.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if the loaded class has no matching method, or a JDWP error.
    pub fn set_breakpoint_in_method(
        &mut self,
        class_name: &str,
        method_name: &str,
        arg_types: Option<Vec<String>>,
    ) -> Result<RequestStatus> {
        self.set_breakpoint(
            BreakpointTarget::Method {
                class_name: class_name.to_string(),
                method_name: method_name.to_string(),
                arg_types,
            },
            BreakpointOptions::default(),
        )
    }

    /// Sets a breakpoint with full [`BreakpointTarget`] and [`BreakpointOptions`].
    ///
    /// # Errors
    /// Returns [`Error`] if resolving on a loaded class fails or JDWP rejects the request.
    pub fn set_breakpoint(
        &mut self,
        target: BreakpointTarget,
        options: BreakpointOptions,
    ) -> Result<RequestStatus> {
        if let Some((type_tag, class_id)) = self.find_loaded_class(target.class_name())? {
            let locations = self.resolve_breakpoint_locations(type_tag, class_id, &target)?;
            let mut request_ids = Vec::with_capacity(locations.len());
            for loc in locations {
                let mut mods = vec![EventModifier::LocationOnly { location: loc }];
                if let Some(tid) = options.thread_id {
                    mods.push(EventModifier::ThreadOnly { thread: tid });
                }
                let req_id = self.client.event_request_set(
                    EventKind::Breakpoint,
                    options.suspend_policy,
                    &mods,
                )?;
                request_ids.push(req_id);
            }
            self.breakpoints.push(BreakpointEntry {
                target,
                options,
                request_ids,
                class_prepare_request_id: None,
                resolved: true,
            });
            Ok(RequestStatus::Active)
        } else {
            let prep_id = self.client.event_request_set(
                EventKind::ClassPrepare,
                SuspendPolicy::All,
                &[EventModifier::ClassMatch {
                    class_pattern: target.class_name().to_string(),
                }],
            )?;
            self.deferred_prepare_requests.insert(prep_id);
            self.breakpoints.push(BreakpointEntry {
                target,
                options,
                request_ids: Vec::new(),
                class_prepare_request_id: Some(prep_id),
                resolved: false,
            });
            Ok(RequestStatus::Deferred)
        }
    }

    pub(super) fn resolve_breakpoint_locations(
        &mut self,
        type_tag: TypeTag,
        class_id: u64,
        target: &BreakpointTarget,
    ) -> Result<Vec<Location>> {
        let methods = self.methods_for_class(class_id)?;
        match target {
            BreakpointTarget::Line { class_name, line } => {
                for method in &methods {
                    if let Some(table) = self.line_table(class_id, method.method_id)
                        && let Some(bci) = table.bci_for_line(*line)
                    {
                        return Ok(vec![Location {
                            type_tag,
                            class_id,
                            method_id: method.method_id,
                            index: bci,
                        }]);
                    }
                }
                Err(Error::NotFound(format!(
                    "no code at line {line} in {class_name}"
                )))
            }
            BreakpointTarget::Method {
                class_name,
                method_name,
                arg_types,
            } => {
                let mut matches = methods.iter().filter(|method| {
                    method.name == *method_name
                        && arg_types
                            .as_ref()
                            .is_none_or(|args| method_matches_arg_types(method, args))
                });
                let method = matches.next().ok_or_else(|| {
                    Error::NotFound(format!("method {class_name}.{method_name} not found"))
                })?;
                if arg_types.is_none() && matches.next().is_some() {
                    return Err(Error::InvalidCommand(format!(
                        "Method {method_name} is overloaded; specify arguments"
                    )));
                }
                let method_id = method.method_id;
                let index = self
                    .line_table(class_id, method_id)
                    .and_then(|table| u64::try_from(table.lines.first()?.line_code_index).ok())
                    .unwrap_or(0);
                Ok(vec![Location {
                    type_tag,
                    class_id,
                    method_id,
                    index,
                }])
            }
        }
    }

    /// Clears a matching breakpoint (active or deferred).
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if no matching breakpoint is registered, or a JDWP error.
    pub fn clear_breakpoint(&mut self, target: &BreakpointTarget) -> Result<()> {
        let idx = self
            .breakpoints
            .iter()
            .position(|bp| &bp.target == target)
            .ok_or_else(|| Error::NotFound(format!("breakpoint {target} not set")))?;
        let entry = self.breakpoints.remove(idx);
        for req_id in entry.request_ids {
            let _ = self
                .client
                .event_request_clear(EventKind::Breakpoint, req_id);
        }
        if let Some(prep_id) = entry.class_prepare_request_id {
            self.deferred_prepare_requests.remove(&prep_id);
            let _ = self
                .client
                .event_request_clear(EventKind::ClassPrepare, prep_id);
        }
        Ok(())
    }

    /// Clears all breakpoints in the session and target VM.
    ///
    /// # Errors
    /// Returns [`Error`] on JDWP communication failure.
    pub fn clear_all_breakpoints(&mut self) -> Result<()> {
        self.client.event_request_clear_all_breakpoints()?;
        for entry in self.breakpoints.drain(..) {
            if let Some(prep_id) = entry.class_prepare_request_id {
                self.deferred_prepare_requests.remove(&prep_id);
                let _ = self
                    .client
                    .event_request_clear(EventKind::ClassPrepare, prep_id);
            }
        }
        Ok(())
    }

    /// Sets a field access/modification watchpoint on `class_name.field_name`.
    ///
    /// Automatically defers via `CLASS_PREPARE` if `class_name` is not yet loaded.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if the field does not exist on the loaded class, or a JDWP
    /// error.
    pub fn set_watchpoint(
        &mut self,
        class_name: &str,
        field_name: &str,
        kind: WatchKind,
    ) -> Result<RequestStatus> {
        if let Some((_, class_id)) = self.find_loaded_class(class_name)? {
            let request_ids = self.install_watchpoint(class_id, class_name, field_name, kind)?;
            self.watchpoints.push(WatchpointEntry {
                class_name: class_name.to_string(),
                field_name: field_name.to_string(),
                kind,
                request_ids,
                class_prepare_request_id: None,
                resolved: true,
            });
            Ok(RequestStatus::Active)
        } else {
            let prep_id = self.client.event_request_set(
                EventKind::ClassPrepare,
                SuspendPolicy::All,
                &[EventModifier::ClassMatch {
                    class_pattern: class_name.to_string(),
                }],
            )?;
            self.deferred_prepare_requests.insert(prep_id);
            self.watchpoints.push(WatchpointEntry {
                class_name: class_name.to_string(),
                field_name: field_name.to_string(),
                kind,
                request_ids: Vec::new(),
                class_prepare_request_id: Some(prep_id),
                resolved: false,
            });
            Ok(RequestStatus::Deferred)
        }
    }

    pub(super) fn install_watchpoint(
        &mut self,
        class_id: u64,
        class_name: &str,
        field_name: &str,
        kind: WatchKind,
    ) -> Result<Vec<(EventKind, i32)>> {
        let fields = self.all_fields_for_class(class_id)?;
        let (declaring, field) = fields
            .into_iter()
            .find(|(_, f)| f.name == field_name)
            .ok_or_else(|| Error::NotFound(format!("field {class_name}.{field_name} not found")))?;
        let mods = [EventModifier::FieldOnly {
            declaring,
            field_id: field.field_id,
        }];
        let mut ids = Vec::new();
        for &(_, event) in kind.requests() {
            match self
                .client
                .event_request_set(event, SuspendPolicy::All, &mods)
            {
                Ok(id) => ids.push((event, id)),
                Err(error) => {
                    for (installed, id) in ids {
                        let _ = self.client.event_request_clear(installed, id);
                    }
                    return Err(error);
                }
            }
        }
        Ok(ids)
    }

    /// Removes a watchpoint matching `class_name.field_name`.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if no matching watchpoint is registered.
    pub fn clear_watchpoint(
        &mut self,
        class_name: &str,
        field_name: &str,
        kind: WatchKind,
    ) -> Result<()> {
        let mut found = false;
        for &(mode, event) in kind.requests() {
            let Some((index, entry)) =
                self.watchpoints.iter_mut().enumerate().find(|(_, entry)| {
                    entry.class_name == class_name
                        && entry.field_name == field_name
                        && entry.kind.without(mode) != Some(entry.kind)
                })
            else {
                continue;
            };
            let remaining = entry.kind.without(mode);
            if let Some((request, &(_, id))) = entry
                .request_ids
                .iter()
                .enumerate()
                .find(|(_, (kind, _))| *kind == event)
            {
                self.client.event_request_clear(event, id)?;
                entry.request_ids.remove(request);
            }
            if let Some(remaining) = remaining {
                entry.kind = remaining;
            } else {
                if let Some(id) = entry.class_prepare_request_id {
                    self.client
                        .event_request_clear(EventKind::ClassPrepare, id)?;
                    self.deferred_prepare_requests.remove(&id);
                }
                self.watchpoints.remove(index);
            }
            found = true;
        }
        if !found {
            return Err(Error::NotFound(format!(
                "watchpoint {class_name}.{field_name} not set"
            )));
        }
        Ok(())
    }

    /// Installs an exception catch breakpoint for `class_pattern` (or `*` for all throwables).
    ///
    /// Automatically defers via `CLASS_PREPARE` if a specific exception class is not yet loaded.
    ///
    /// # Errors
    /// Returns [`Error`] on JDWP communication failure.
    pub fn catch_exception(
        &mut self,
        class_pattern: &str,
        caught: bool,
        uncaught: bool,
    ) -> Result<RequestStatus> {
        if class_pattern == "*" || class_pattern == "java.lang.Throwable" {
            let req_id = self.client.event_request_set(
                EventKind::Exception,
                SuspendPolicy::All,
                &[EventModifier::ExceptionOnly {
                    exception_or_null: 0,
                    caught,
                    uncaught,
                }],
            )?;
            self.exception_catches.push(ExceptionCatchEntry {
                class_pattern: class_pattern.to_string(),
                caught,
                uncaught,
                request_ids: vec![req_id],
                class_prepare_request_id: None,
                resolved: true,
            });
            return Ok(RequestStatus::Active);
        }

        if let Some((_, class_id)) = self.find_loaded_class(class_pattern)? {
            let req_id = self.client.event_request_set(
                EventKind::Exception,
                SuspendPolicy::All,
                &[EventModifier::ExceptionOnly {
                    exception_or_null: class_id,
                    caught,
                    uncaught,
                }],
            )?;
            self.exception_catches.push(ExceptionCatchEntry {
                class_pattern: class_pattern.to_string(),
                caught,
                uncaught,
                request_ids: vec![req_id],
                class_prepare_request_id: None,
                resolved: true,
            });
            Ok(RequestStatus::Active)
        } else {
            let prep_id = self.client.event_request_set(
                EventKind::ClassPrepare,
                SuspendPolicy::All,
                &[EventModifier::ClassMatch {
                    class_pattern: class_pattern.to_string(),
                }],
            )?;
            self.deferred_prepare_requests.insert(prep_id);
            self.exception_catches.push(ExceptionCatchEntry {
                class_pattern: class_pattern.to_string(),
                caught,
                uncaught,
                request_ids: Vec::new(),
                class_prepare_request_id: Some(prep_id),
                resolved: false,
            });
            Ok(RequestStatus::Deferred)
        }
    }

    /// Removes a previously installed exception catch filter (`ignore`).
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if no matching catch entry exists.
    pub fn ignore_exception(&mut self, class_pattern: &str) -> Result<()> {
        let idx = self
            .exception_catches
            .iter()
            .position(|e| e.class_pattern == class_pattern)
            .ok_or_else(|| Error::NotFound(format!("no catch set for {class_pattern}")))?;
        let entry = self.exception_catches.remove(idx);
        for req_id in entry.request_ids {
            let _ = self
                .client
                .event_request_clear(EventKind::Exception, req_id);
        }
        if let Some(prep_id) = entry.class_prepare_request_id {
            self.deferred_prepare_requests.remove(&prep_id);
            let _ = self
                .client
                .event_request_clear(EventKind::ClassPrepare, prep_id);
        }
        Ok(())
    }

    /// Enables method entry and exit tracing (matching `trace [go] methods [thread]`).
    ///
    /// # Errors
    /// Returns [`Error`] on JDWP communication failure.
    pub fn trace_methods(
        &mut self,
        suspend_policy: SuspendPolicy,
        thread_id: Option<u64>,
        exits_only: bool,
    ) -> Result<()> {
        let mut mods = Vec::new();
        if let Some(tid) = thread_id {
            mods.push(EventModifier::ThreadOnly { thread: tid });
        }
        for pat in &self.exclude_patterns {
            mods.push(EventModifier::ClassExclude {
                class_pattern: pat.clone(),
            });
        }
        if !exits_only {
            let entry_id =
                self.client
                    .event_request_set(EventKind::MethodEntry, suspend_policy, &mods)?;
            self.trace_requests.push((EventKind::MethodEntry, entry_id));
        }
        let exit_res = self.client.event_request_set(
            EventKind::MethodExitWithReturnValue,
            suspend_policy,
            &mods,
        );
        if let Ok(id) = exit_res {
            self.trace_requests
                .push((EventKind::MethodExitWithReturnValue, id));
        } else {
            let id = self
                .client
                .event_request_set(EventKind::MethodExit, suspend_policy, &mods)?;
            self.trace_requests.push((EventKind::MethodExit, id));
        }
        Ok(())
    }

    /// Disables all active method entry/exit trace requests (`untrace`).
    pub fn untrace_methods(&mut self) {
        for (kind, id) in self.trace_requests.drain(..) {
            let _ = self.client.event_request_clear(kind, id);
        }
    }

    /// Issues a single-step request on the current thread and resumes the VM.
    ///
    /// # Errors
    /// Returns [`Error`] if no thread is selected or JDWP rejects the step/resume command.
    pub fn step(&mut self, size: StepSize, depth: StepDepth) -> Result<()> {
        let tid = self.require_current_thread()?;
        if let Some(prev_id) = self.pending_steps.remove(&tid) {
            let _ = self
                .client
                .event_request_clear(EventKind::SingleStep, prev_id);
        }
        let current_class = self
            .current_frame()
            .ok()
            .and_then(|(_, f)| self.class_name(f.location.class_id).ok());

        let mut mods = vec![
            EventModifier::Step {
                thread: tid,
                size,
                depth,
            },
            EventModifier::Count { count: 1 },
        ];
        if depth != StepDepth::Out {
            for pat in &self.exclude_patterns {
                if current_class
                    .as_deref()
                    .is_some_and(|cls| class_pattern_matches(pat, cls))
                {
                    continue;
                }
                mods.push(EventModifier::ClassExclude {
                    class_pattern: pat.clone(),
                });
            }
        }
        let req_id =
            self.client
                .event_request_set(EventKind::SingleStep, SuspendPolicy::All, &mods)?;
        self.pending_steps.insert(tid, req_id);
        self.client.vm_resume()
    }

    /// Resumes VM execution (`cont`).
    ///
    /// # Errors
    /// Returns [`Error`] on JDWP communication failure.
    pub fn cont(&self) -> Result<()> {
        self.client.vm_resume()
    }
}

fn method_matches_arg_types(method: &MethodInfo, expected: &[String]) -> bool {
    let Some((actual, _)) = parse_method_signature(&method.signature) else {
        return false;
    };
    if actual.len() != expected.len() {
        return false;
    }
    actual
        .iter()
        .zip(expected)
        .enumerate()
        .all(|(index, (act, exp))| {
            let mut act = act.as_str();
            let mut exp = exp.trim();
            if method.is_varargs()
                && index + 1 == actual.len()
                && let Some(element) = exp.strip_suffix("...")
            {
                let Some(actual_element) = act.strip_suffix("[]") else {
                    return false;
                };
                exp = element;
                act = actual_element;
            }
            act == exp
                || act
                    .rsplit_once('.')
                    .is_some_and(|(_, simple)| simple == exp)
        })
}
