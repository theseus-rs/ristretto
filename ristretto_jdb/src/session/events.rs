//! Composite JDWP event processing, deferred request resolution, and stop-event waiting.

use super::DebugSession;
use super::types::ProcessedEvents;
use crate::error::{Error, Result};
use crate::protocol::{
    CompositeEvent, Event, EventKind, EventModifier, SuspendPolicy, TypeTag, class_pattern_matches,
    signature_to_type_name,
};
use std::time::{Duration, Instant};

impl DebugSession {
    /// Processes a single incoming [`CompositeEvent`], updating session state and automatically
    /// resolving any matching deferred breakpoints, watchpoints, or exception catches.
    pub fn process_composite_event(&mut self, composite: &CompositeEvent) -> ProcessedEvents {
        let mut out = ProcessedEvents::default();
        let mut only_internal_prepares = !composite.events.is_empty();

        for event in &composite.events {
            match event {
                Event::VmStart { thread, .. } => {
                    self.vm_started = true;
                    if *thread != 0 {
                        self.current_thread = Some(*thread);
                        self.current_frame_index = 0;
                    }
                    out.messages.push("VM Started:".to_string());
                    only_internal_prepares = false;
                }
                Event::VmDeath { .. } => {
                    self.vm_dead = true;
                    out.vm_exited = true;
                    out.messages.push("The application exited".to_string());
                    only_internal_prepares = false;
                }
                Event::ClassPrepare {
                    request_id,
                    ref_type_tag,
                    type_id,
                    signature,
                    ..
                } => {
                    self.class_signatures.insert(*type_id, signature.clone());
                    let is_internal = self.deferred_prepare_requests.remove(request_id);
                    let resolved_msgs = self.resolve_deferred_for_class(
                        *request_id,
                        *ref_type_tag,
                        *type_id,
                        signature,
                    );
                    if is_internal {
                        out.messages.extend(resolved_msgs);
                    } else if resolved_msgs.is_empty() {
                        only_internal_prepares = false;
                    } else {
                        out.messages.extend(resolved_msgs);
                    }
                }
                Event::SingleStep {
                    thread, location, ..
                } => {
                    only_internal_prepares = false;
                    if let Some(req_id) = self.pending_steps.remove(thread) {
                        let _ = self
                            .client
                            .event_request_clear(EventKind::SingleStep, req_id);
                    }
                    self.current_thread = Some(*thread);
                    self.current_frame_index = 0;
                    out.location = Some(*location);
                    out.messages.push(self.format_event(event));
                }
                Event::Breakpoint {
                    thread, location, ..
                }
                | Event::Exception {
                    thread, location, ..
                }
                | Event::FieldAccess {
                    thread, location, ..
                }
                | Event::FieldModification {
                    thread, location, ..
                }
                | Event::MethodEntry {
                    thread, location, ..
                }
                | Event::MethodExit {
                    thread, location, ..
                }
                | Event::MethodExitWithReturnValue {
                    thread, location, ..
                } => {
                    only_internal_prepares = false;
                    if composite.suspend_policy != SuspendPolicy::None {
                        self.current_thread = Some(*thread);
                        self.current_frame_index = 0;
                        out.location = Some(*location);
                    }
                    out.messages.push(self.format_event(event));
                }
                other => {
                    only_internal_prepares = false;
                    out.messages.push(self.format_event(other));
                }
            }
        }

        if only_internal_prepares && composite.suspend_policy != SuspendPolicy::None {
            out.auto_resume = true;
            out.stopped = false;
        } else if !out.vm_exited && composite.suspend_policy != SuspendPolicy::None {
            out.stopped = true;
        }
        out
    }

    fn resolve_deferred_for_class(
        &mut self,
        prepare_req_id: i32,
        type_tag: TypeTag,
        type_id: u64,
        signature: &str,
    ) -> Vec<String> {
        let class_name = signature_to_type_name(signature);
        let mut messages =
            self.resolve_deferred_breakpoints(prepare_req_id, type_tag, type_id, &class_name);
        messages.extend(self.resolve_deferred_watchpoints(prepare_req_id, type_id, &class_name));
        messages.extend(self.resolve_deferred_exceptions(prepare_req_id, type_id, &class_name));
        messages
    }

    fn resolve_deferred_breakpoints(
        &mut self,
        prepare_req_id: i32,
        type_tag: TypeTag,
        type_id: u64,
        class_name: &str,
    ) -> Vec<String> {
        let mut messages = Vec::new();
        let bp_indices: Vec<usize> = self
            .breakpoints
            .iter()
            .enumerate()
            .filter(|(_, bp)| {
                !bp.resolved
                    && (bp.class_prepare_request_id == Some(prepare_req_id)
                        || bp.target.class_name() == class_name)
            })
            .map(|(idx, _)| idx)
            .collect();

        for idx in bp_indices {
            let (target, options, prep_id) = match self.breakpoints.get(idx) {
                Some(bp) => (bp.target.clone(), bp.options, bp.class_prepare_request_id),
                None => continue,
            };
            match self.resolve_breakpoint_locations(type_tag, type_id, &target) {
                Ok(locs) => {
                    let mut req_ids = Vec::new();
                    for loc in locs {
                        let mut mods = vec![EventModifier::LocationOnly { location: loc }];
                        if let Some(tid) = options.thread_id {
                            mods.push(EventModifier::ThreadOnly { thread: tid });
                        }
                        if let Ok(req_id) = self.client.event_request_set(
                            EventKind::Breakpoint,
                            options.suspend_policy,
                            &mods,
                        ) {
                            req_ids.push(req_id);
                        }
                    }
                    if let Some(pid) = prep_id {
                        let _ = self
                            .client
                            .event_request_clear(EventKind::ClassPrepare, pid);
                    }
                    if let Some(bp) = self.breakpoints.get_mut(idx) {
                        bp.request_ids = req_ids;
                        bp.class_prepare_request_id = None;
                        bp.resolved = true;
                    }
                    messages.push(format!("Set deferred breakpoint {target}"));
                }
                Err(err) => {
                    messages.push(format!("Unable to set deferred breakpoint {target}: {err}"));
                }
            }
        }
        messages
    }

    fn resolve_deferred_watchpoints(
        &mut self,
        prepare_req_id: i32,
        type_id: u64,
        class_name: &str,
    ) -> Vec<String> {
        let mut messages = Vec::new();
        let wp_indices: Vec<usize> = self
            .watchpoints
            .iter()
            .enumerate()
            .filter(|(_, wp)| {
                !wp.resolved
                    && (wp.class_prepare_request_id == Some(prepare_req_id)
                        || wp.class_name == class_name)
            })
            .map(|(idx, _)| idx)
            .collect();

        for idx in wp_indices {
            let (cn, fn_name, kind, prep_id) = match self.watchpoints.get(idx) {
                Some(wp) => (
                    wp.class_name.clone(),
                    wp.field_name.clone(),
                    wp.kind,
                    wp.class_prepare_request_id,
                ),
                None => continue,
            };
            match self.install_watchpoint(type_id, &cn, &fn_name, kind) {
                Ok(ids) => {
                    if let Some(pid) = prep_id {
                        let _ = self
                            .client
                            .event_request_clear(EventKind::ClassPrepare, pid);
                    }
                    if let Some(wp) = self.watchpoints.get_mut(idx) {
                        wp.request_ids = ids;
                        wp.class_prepare_request_id = None;
                        wp.resolved = true;
                    }
                    messages.push(format!("Set deferred watchpoint {cn}.{fn_name}"));
                }
                Err(err) => {
                    messages.push(format!(
                        "Unable to set deferred watchpoint {cn}.{fn_name}: {err}"
                    ));
                }
            }
        }
        messages
    }

    fn resolve_deferred_exceptions(
        &mut self,
        prepare_req_id: i32,
        type_id: u64,
        class_name: &str,
    ) -> Vec<String> {
        let mut messages = Vec::new();
        let ex_indices: Vec<usize> = self
            .exception_catches
            .iter()
            .enumerate()
            .filter(|(_, ex)| {
                !ex.resolved
                    && (ex.class_prepare_request_id == Some(prepare_req_id)
                        || class_pattern_matches(&ex.class_pattern, class_name))
            })
            .map(|(idx, _)| idx)
            .collect();

        for idx in ex_indices {
            let (pattern, caught, uncaught, prep_id) = match self.exception_catches.get(idx) {
                Some(ex) => (
                    ex.class_pattern.clone(),
                    ex.caught,
                    ex.uncaught,
                    ex.class_prepare_request_id,
                ),
                None => continue,
            };
            if let Ok(req_id) = self.client.event_request_set(
                EventKind::Exception,
                SuspendPolicy::All,
                &[EventModifier::ExceptionOnly {
                    exception_or_null: type_id,
                    caught,
                    uncaught,
                }],
            ) {
                if let Some(pid) = prep_id {
                    let _ = self
                        .client
                        .event_request_clear(EventKind::ClassPrepare, pid);
                }
                if let Some(ex) = self.exception_catches.get_mut(idx) {
                    ex.request_ids.push(req_id);
                    ex.class_prepare_request_id = None;
                    ex.resolved = true;
                }
                messages.push(format!("Set deferred uncaught/caught {pattern}"));
            }
        }
        messages
    }

    /// Waits for the target VM to stop on a user-visible event or exit, automatically resolving
    /// and resuming internal `CLASS_PREPARE` events for deferred breakpoints/watchpoints.
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`] if the VM closes without sending `VM_DEATH`, or
    /// [`Error::Protocol`] / [`Error::Io`] on transport failure.
    pub fn wait_for_stop(&mut self, timeout: Option<Duration>) -> Result<ProcessedEvents> {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut combined = ProcessedEvents::default();

        loop {
            let event_res = if let Some(end) = deadline {
                let remaining = end.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(combined);
                }
                match self.client.recv_event_timeout(remaining)? {
                    Some(ev) => Ok(ev),
                    None => return Ok(combined),
                }
            } else {
                self.client.recv_event()
            };

            let composite = match event_res {
                Ok(c) => c,
                Err(Error::Disconnected) => {
                    self.vm_dead = true;
                    combined.vm_exited = true;
                    if combined.messages.is_empty() {
                        combined
                            .messages
                            .push("The application has been disconnected".to_string());
                    }
                    return Ok(combined);
                }
                Err(err) => return Err(err),
            };

            let step = self.process_composite_event(&composite);
            combined.messages.extend(step.messages);
            if step.location.is_some() {
                combined.location = step.location;
            }
            if step.vm_exited {
                combined.vm_exited = true;
                return Ok(combined);
            }
            if step.auto_resume {
                let _ = self.client.vm_resume();
                continue;
            }
            if step.stopped {
                combined.stopped = true;
                return Ok(combined);
            }
        }
    }

    /// Drains any already-queued events without blocking.
    pub fn drain_pending_events(&mut self) -> ProcessedEvents {
        let mut combined = ProcessedEvents::default();
        while let Ok(Some(composite)) = self.client.try_recv_event() {
            let step = self.process_composite_event(&composite);
            combined.messages.extend(step.messages);
            if step.location.is_some() {
                combined.location = step.location;
            }
            if step.auto_resume {
                let _ = self.client.vm_resume();
            }
            if step.stopped {
                combined.stopped = true;
            }
            if step.vm_exited {
                combined.vm_exited = true;
                break;
            }
        }
        combined
    }
}
