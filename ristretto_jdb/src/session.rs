//! High-level ergonomic debugger session built on [`JdwpClient`].
//!
//! [`DebugSession`] manages class/method/line-table caches, current thread and stack frame
//! selection, active and deferred breakpoints (automatically resolved via `CLASS_PREPARE`),
//! watchpoints, exception catches, method tracing, stepping, source listing, and Java expression
//! evaluation / mutation.

use crate::client::{
    FieldInfo, FrameInfo, JdwpClient, LineTable, MethodInfo, VariableSlot, VariableTable,
};
use crate::error::{Error, Result};
use crate::expr::{BinaryOp, Expr, Literal, UnaryOp, parse_assignment, parse_expr};
use crate::protocol::{
    ClassStatus, CompositeEvent, Event, EventKind, EventModifier, InvokeOptions, Location,
    SUSPEND_STATUS_SUSPENDED, StepDepth, StepSize, SuspendPolicy, Tag, TaggedObjectId, TaggedValue,
    TypeTag, UntaggedValue, class_name_to_signature, class_pattern_matches,
    parse_method_param_tags, parse_method_signature, signature_to_type_name,
};
use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Default `OpenJDK` `jdb` step/trace class exclusion patterns.
pub const DEFAULT_EXCLUDES: &[&str] =
    &["java.*", "javax.*", "sun.*", "com.sun.*", "jdk.internal.*"];

/// Target specification for a breakpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BreakpointTarget {
    /// Breakpoint at a 1-based source line number within a class.
    Line {
        /// Fully qualified class name (e.g. `com.example.Main`).
        class_name: String,
        /// 1-based source line number.
        line: i32,
    },
    /// Breakpoint at the entry of a method (optionally disambiguated by argument type names).
    Method {
        /// Fully qualified class name.
        class_name: String,
        /// Method name (`<init>` for constructors).
        method_name: String,
        /// Optional parameter type names for overload disambiguation.
        arg_types: Option<Vec<String>>,
    },
}

impl BreakpointTarget {
    /// Returns the target class name.
    #[must_use]
    pub fn class_name(&self) -> &str {
        match self {
            Self::Line { class_name, .. } | Self::Method { class_name, .. } => class_name,
        }
    }
}

impl fmt::Display for BreakpointTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Line { class_name, line } => write!(f, "{class_name}:{line}"),
            Self::Method {
                class_name,
                method_name,
                arg_types: None,
            } => write!(f, "{class_name}.{method_name}"),
            Self::Method {
                class_name,
                method_name,
                arg_types: Some(args),
            } => write!(f, "{class_name}.{method_name}({})", args.join(",")),
        }
    }
}

/// Options controlling breakpoint suspension and thread filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakpointOptions {
    /// Suspension policy applied when the breakpoint hits (default [`SuspendPolicy::All`]).
    pub suspend_policy: SuspendPolicy,
    /// Optional thread ID filter (`ThreadOnly`).
    pub thread_id: Option<u64>,
}

impl Default for BreakpointOptions {
    fn default() -> Self {
        Self {
            suspend_policy: SuspendPolicy::All,
            thread_id: None,
        }
    }
}

/// Outcome returned when setting a breakpoint, watchpoint, or exception catch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
    /// Installed immediately on the loaded class.
    Active,
    /// Class is not yet loaded; deferred via `CLASS_PREPARE`.
    Deferred,
}

/// Tracked breakpoint record owned by [`DebugSession`].
#[derive(Debug, Clone)]
pub struct BreakpointEntry {
    /// Breakpoint target specification.
    pub target: BreakpointTarget,
    /// Suspension and thread options.
    pub options: BreakpointOptions,
    /// Installed JDWP `EventKind::Breakpoint` request IDs.
    pub request_ids: Vec<i32>,
    /// Pending `CLASS_PREPARE` request ID if deferred.
    pub class_prepare_request_id: Option<i32>,
    /// Whether the breakpoint has been resolved to concrete bytecode location(s).
    pub resolved: bool,
}

/// Field watchpoint mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    /// Watch field reads (`FIELD_ACCESS`).
    Access,
    /// Watch field writes (`FIELD_MODIFICATION`).
    Modification,
    /// Watch both reads and writes.
    All,
}

/// Tracked field watchpoint record.
#[derive(Debug, Clone)]
pub struct WatchpointEntry {
    /// Declaring class name.
    pub class_name: String,
    /// Field name.
    pub field_name: String,
    /// Access, modification, or both.
    pub kind: WatchKind,
    /// Installed JDWP `(EventKind, request_id)` pairs.
    pub request_ids: Vec<(EventKind, i32)>,
    /// Pending `CLASS_PREPARE` request ID if deferred.
    pub class_prepare_request_id: Option<i32>,
    /// Whether resolved to a loaded class/field.
    pub resolved: bool,
}

/// Tracked exception catch record.
#[derive(Debug, Clone)]
pub struct ExceptionCatchEntry {
    /// Exception class name or pattern (`*` for all throwables).
    pub class_pattern: String,
    /// Catch caught exceptions.
    pub caught: bool,
    /// Catch uncaught exceptions.
    pub uncaught: bool,
    /// Installed JDWP `EventKind::Exception` request IDs.
    pub request_ids: Vec<i32>,
    /// Pending `CLASS_PREPARE` request ID if deferred.
    pub class_prepare_request_id: Option<i32>,
    /// Whether active on the target VM.
    pub resolved: bool,
}

/// Local variable snapshot in the selected stack frame.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalVariable {
    /// Variable name.
    pub name: String,
    /// JNI type signature.
    pub signature: String,
    /// Local slot index.
    pub slot: i32,
    /// Whether this local is a method parameter.
    pub is_arg: bool,
    /// Current runtime value.
    pub value: TaggedValue,
}

/// Summary of processing one or more JDWP [`CompositeEvent`] batches.
#[derive(Debug, Clone, Default)]
pub struct ProcessedEvents {
    /// Human-readable event status lines (`OpenJDK` `jdb` style).
    pub messages: Vec<String>,
    /// Whether the target VM is now suspended for user interaction.
    pub stopped: bool,
    /// Whether the event batch only resolved internal deferred requests and should auto-resume.
    pub auto_resume: bool,
    /// Whether a `VM_DEATH` event was observed.
    pub vm_exited: bool,
    /// Location of the primary stopping event, if any.
    pub location: Option<Location>,
}

/// High-level debugger session wrapping a [`JdwpClient`].
#[derive(Debug)]
pub struct DebugSession {
    client: JdwpClient,
    source_paths: Vec<PathBuf>,
    current_thread: Option<u64>,
    current_frame_index: usize,
    current_thread_group: Option<u64>,
    vm_started: bool,
    vm_dead: bool,
    exclude_patterns: Vec<String>,
    breakpoints: Vec<BreakpointEntry>,
    watchpoints: Vec<WatchpointEntry>,
    exception_catches: Vec<ExceptionCatchEntry>,
    trace_requests: Vec<(EventKind, i32)>,
    deferred_prepare_requests: std::collections::HashSet<i32>,
    pending_steps: HashMap<u64, i32>,
    class_signatures: HashMap<u64, String>,
    class_methods: HashMap<u64, Vec<MethodInfo>>,
    class_fields: HashMap<u64, Vec<FieldInfo>>,
    method_lines: HashMap<(u64, u64), LineTable>,
    method_vars: HashMap<(u64, u64), VariableTable>,
}

impl DebugSession {
    /// Creates a new [`DebugSession`] wrapping `client`.
    #[must_use]
    pub fn new(client: JdwpClient) -> Self {
        Self {
            client,
            source_paths: Vec::new(),
            current_thread: None,
            current_frame_index: 0,
            current_thread_group: None,
            vm_started: false,
            vm_dead: false,
            exclude_patterns: DEFAULT_EXCLUDES.iter().map(|s| (*s).to_string()).collect(),
            breakpoints: Vec::new(),
            watchpoints: Vec::new(),
            exception_catches: Vec::new(),
            trace_requests: Vec::new(),
            deferred_prepare_requests: std::collections::HashSet::new(),
            pending_steps: HashMap::new(),
            class_signatures: HashMap::new(),
            class_methods: HashMap::new(),
            class_fields: HashMap::new(),
            method_lines: HashMap::new(),
            method_vars: HashMap::new(),
        }
    }

    /// Returns a shared reference to the underlying [`JdwpClient`].
    #[must_use]
    pub fn client(&self) -> &JdwpClient {
        &self.client
    }

    /// Returns the configured source search directories.
    #[must_use]
    pub fn source_paths(&self) -> &[PathBuf] {
        &self.source_paths
    }

    /// Replaces the source search directories.
    pub fn set_source_paths(&mut self, paths: Vec<PathBuf>) {
        self.source_paths = paths;
    }

    /// Parses a platform-delimited source path string (`:` on Unix, `;` on Windows) and updates
    /// the session's source search directories.
    pub fn set_source_path_str(&mut self, path_list: &str) {
        self.source_paths = std::env::split_paths(path_list)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
    }

    /// Returns the active step/trace class exclusion patterns.
    #[must_use]
    pub fn exclude_patterns(&self) -> &[String] {
        &self.exclude_patterns
    }

    /// Replaces the step/trace class exclusion patterns.
    pub fn set_exclude_patterns(&mut self, patterns: Vec<String>) {
        self.exclude_patterns = patterns;
    }

    /// Returns the currently selected thread ID, if any.
    #[must_use]
    pub fn current_thread(&self) -> Option<u64> {
        self.current_thread
    }

    /// Selects the current thread and resets the selected stack frame index to `0`.
    pub fn set_current_thread(&mut self, thread_id: u64) {
        self.current_thread = Some(thread_id);
        self.current_frame_index = 0;
    }

    /// Returns the currently selected 0-based stack frame index (`0` = top frame).
    #[must_use]
    pub fn current_frame_index(&self) -> usize {
        self.current_frame_index
    }

    /// Returns the currently selected thread group ID, if explicitly set.
    #[must_use]
    pub fn current_thread_group(&self) -> Option<u64> {
        self.current_thread_group
    }

    /// Sets or clears the current thread group ID (`None` reverts to top-level groups).
    pub fn set_current_thread_group(&mut self, group_id: Option<u64>) {
        self.current_thread_group = group_id;
    }

    /// Returns `true` if `VM_START` has been observed.
    #[must_use]
    pub fn is_vm_started(&self) -> bool {
        self.vm_started
    }

    /// Returns `true` if `VM_DEATH` or transport disconnection has been observed.
    #[must_use]
    pub fn is_vm_dead(&self) -> bool {
        self.vm_dead || self.client.is_disconnected()
    }

    /// Returns all currently tracked breakpoints (active and deferred).
    #[must_use]
    pub fn breakpoints(&self) -> &[BreakpointEntry] {
        &self.breakpoints
    }

    /// Returns all currently tracked field watchpoints.
    #[must_use]
    pub fn watchpoints(&self) -> &[WatchpointEntry] {
        &self.watchpoints
    }

    /// Returns all currently tracked exception catch filters.
    #[must_use]
    pub fn exception_catches(&self) -> &[ExceptionCatchEntry] {
        &self.exception_catches
    }

    /// Moves up `count` frames (towards caller frames, increasing frame index).
    ///
    /// # Errors
    /// Returns [`Error`] if no thread is selected or frames cannot be queried.
    pub fn frame_up(&mut self, count: usize) -> Result<usize> {
        let tid = self.require_current_thread()?;
        let total = usize::try_from(self.client.thread_frame_count(tid)?).unwrap_or(0);
        if total == 0 {
            return Err(Error::NotFound("thread has no stack frames".to_string()));
        }
        let max_idx = total.saturating_sub(1);
        self.current_frame_index = self.current_frame_index.saturating_add(count).min(max_idx);
        Ok(self.current_frame_index)
    }

    /// Moves down `count` frames (towards callee/top frame, decreasing frame index).
    ///
    /// # Errors
    /// Returns [`Error`] if no thread is selected.
    pub fn frame_down(&mut self, count: usize) -> Result<usize> {
        let _ = self.require_current_thread()?;
        self.current_frame_index = self.current_frame_index.saturating_sub(count);
        Ok(self.current_frame_index)
    }

    /// Ensures a current thread is selected (falling back to the first live thread if unset).
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if no thread is selected and the VM has no live threads.
    pub fn require_current_thread(&mut self) -> Result<u64> {
        if let Some(tid) = self.current_thread {
            return Ok(tid);
        }
        let threads = self.client.vm_all_threads()?;
        if let Some(&first) = threads.first() {
            self.current_thread = Some(first);
            self.current_frame_index = 0;
            return Ok(first);
        }
        Err(Error::NotFound("no current thread".to_string()))
    }

    /// Returns the currently selected [`FrameInfo`].
    ///
    /// # Errors
    /// Returns [`Error`] if the thread is not suspended or has no frame at the selected depth.
    pub fn current_frame(&mut self) -> Result<(u64, FrameInfo)> {
        let tid = self.require_current_thread()?;
        let frames = self.client.thread_frames(tid, 0, -1)?;
        let frame = frames
            .get(self.current_frame_index)
            .copied()
            .or_else(|| frames.first().copied())
            .ok_or_else(|| Error::NotFound("no active stack frames".to_string()))?;
        Ok((tid, frame))
    }

    // -------------------------------------------------------------------------
    // Cached metadata lookups
    // -------------------------------------------------------------------------

    /// Returns the JNI signature for `ref_type_id` (cached).
    ///
    /// # Errors
    /// Returns [`Error`] if the JDWP lookup fails.
    pub fn class_signature(&mut self, ref_type_id: u64) -> Result<String> {
        if let Some(sig) = self.class_signatures.get(&ref_type_id) {
            return Ok(sig.clone());
        }
        let sig = self.client.ref_type_signature(ref_type_id)?;
        self.class_signatures.insert(ref_type_id, sig.clone());
        Ok(sig)
    }

    /// Returns the Java source class name (e.g. `java.lang.String`) for `ref_type_id`.
    ///
    /// # Errors
    /// Returns [`Error`] if the JDWP lookup fails.
    pub fn class_name(&mut self, ref_type_id: u64) -> Result<String> {
        let sig = self.class_signature(ref_type_id)?;
        Ok(signature_to_type_name(&sig))
    }

    /// Returns declared methods of `ref_type_id` (cached).
    ///
    /// # Errors
    /// Returns [`Error`] if the JDWP lookup fails.
    pub fn methods_for_class(&mut self, ref_type_id: u64) -> Result<Vec<MethodInfo>> {
        if let Some(methods) = self.class_methods.get(&ref_type_id) {
            return Ok(methods.clone());
        }
        let methods = match self.client.ref_type_methods_with_generic(ref_type_id) {
            Ok(m) => m,
            Err(Error::Jdwp(_)) => self.client.ref_type_methods(ref_type_id)?,
            Err(err) => return Err(err),
        };
        self.class_methods.insert(ref_type_id, methods.clone());
        Ok(methods)
    }

    /// Returns declared fields of `ref_type_id` (cached).
    ///
    /// # Errors
    /// Returns [`Error`] if the JDWP lookup fails.
    pub fn fields_for_class(&mut self, ref_type_id: u64) -> Result<Vec<FieldInfo>> {
        if let Some(fields) = self.class_fields.get(&ref_type_id) {
            return Ok(fields.clone());
        }
        let fields = match self.client.ref_type_fields_with_generic(ref_type_id) {
            Ok(f) => f,
            Err(Error::Jdwp(_)) => self.client.ref_type_fields(ref_type_id)?,
            Err(err) => return Err(err),
        };
        self.class_fields.insert(ref_type_id, fields.clone());
        Ok(fields)
    }

    /// Returns all fields visible on `class_id` including inherited superclass and interface
    /// fields (most-derived first).
    ///
    /// # Errors
    /// Returns [`Error`] if JDWP queries fail.
    pub fn all_fields_for_class(&mut self, class_id: u64) -> Result<Vec<(u64, FieldInfo)>> {
        let mut result = Vec::new();
        let mut visited = Vec::new();
        self.collect_fields_recursive(class_id, &mut visited, &mut result)?;
        Ok(result)
    }

    fn collect_fields_recursive(
        &mut self,
        type_id: u64,
        visited: &mut Vec<u64>,
        out: &mut Vec<(u64, FieldInfo)>,
    ) -> Result<()> {
        if type_id == 0 || visited.contains(&type_id) {
            return Ok(());
        }
        visited.push(type_id);
        let declared = self.fields_for_class(type_id)?;
        for field in declared {
            out.push((type_id, field));
        }
        if let Ok(super_id) = self.client.class_superclass(type_id)
            && super_id != 0
        {
            self.collect_fields_recursive(super_id, visited, out)?;
        }
        if let Ok(ifaces) = self.client.ref_type_interfaces(type_id) {
            for iface in ifaces {
                self.collect_fields_recursive(iface, visited, out)?;
            }
        }
        Ok(())
    }

    /// Returns the line table for `(ref_type_id, method_id)` if available (cached).
    pub fn line_table(&mut self, ref_type_id: u64, method_id: u64) -> Option<LineTable> {
        if let Some(table) = self.method_lines.get(&(ref_type_id, method_id)) {
            return Some(table.clone());
        }
        let table = self.client.method_line_table(ref_type_id, method_id).ok()?;
        self.method_lines
            .insert((ref_type_id, method_id), table.clone());
        Some(table)
    }

    /// Returns the variable table for `(ref_type_id, method_id)` if available (cached).
    pub fn variable_table(&mut self, ref_type_id: u64, method_id: u64) -> Option<VariableTable> {
        if let Some(table) = self.method_vars.get(&(ref_type_id, method_id)) {
            return Some(table.clone());
        }
        let table = self
            .client
            .method_variable_table_with_generic(ref_type_id, method_id)
            .or_else(|_| self.client.method_variable_table(ref_type_id, method_id))
            .ok()?;
        self.method_vars
            .insert((ref_type_id, method_id), table.clone());
        Some(table)
    }

    /// Looks up a loaded reference type ID by Java class name (e.g. `com.example.Main`).
    ///
    /// # Errors
    /// Returns [`Error`] on JDWP communication failure.
    pub fn find_loaded_class(&self, class_name: &str) -> Result<Option<(TypeTag, u64)>> {
        let sig = class_name_to_signature(class_name);
        let matches = self.client.vm_classes_by_signature(&sig)?;
        Ok(matches
            .into_iter()
            .find(|c| c.status.is_prepared() || c.status.0 == 0)
            .map(|c| (c.ref_type_tag, c.type_id)))
    }

    /// Invalidates cached class/method/line/variable metadata (e.g. after `redefine`).
    pub fn invalidate_class_cache(&mut self, ref_type_id: u64) {
        self.class_signatures.remove(&ref_type_id);
        self.class_methods.remove(&ref_type_id);
        self.class_fields.remove(&ref_type_id);
        self.method_lines.retain(|&(cid, _), _| cid != ref_type_id);
        self.method_vars.retain(|&(cid, _), _| cid != ref_type_id);
    }

    // -------------------------------------------------------------------------
    // Breakpoints, watchpoints, exceptions, tracing, stepping
    // -------------------------------------------------------------------------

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

    fn resolve_breakpoint_locations(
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
                let mut locations = Vec::new();
                for method in &methods {
                    if method.name != *method_name {
                        continue;
                    }
                    if let Some(expected_args) = arg_types
                        && !method_matches_arg_types(&method.signature, expected_args)
                    {
                        continue;
                    }
                    let bci = self
                        .line_table(class_id, method.method_id)
                        .and_then(|t| {
                            let first = t.lines.first()?;
                            u64::try_from(first.line_code_index).ok()
                        })
                        .unwrap_or(0);
                    locations.push(Location {
                        type_tag,
                        class_id,
                        method_id: method.method_id,
                        index: bci,
                    });
                }
                if locations.is_empty() {
                    return Err(Error::NotFound(format!(
                        "method {class_name}.{method_name} not found"
                    )));
                }
                Ok(locations)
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

    fn install_watchpoint(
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
        if matches!(kind, WatchKind::Access | WatchKind::All) {
            let id =
                self.client
                    .event_request_set(EventKind::FieldAccess, SuspendPolicy::All, &mods)?;
            ids.push((EventKind::FieldAccess, id));
        }
        if matches!(kind, WatchKind::Modification | WatchKind::All) {
            let id = self.client.event_request_set(
                EventKind::FieldModification,
                SuspendPolicy::All,
                &mods,
            )?;
            ids.push((EventKind::FieldModification, id));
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
        let idx = self
            .watchpoints
            .iter()
            .position(|w| {
                w.class_name == class_name
                    && w.field_name == field_name
                    && (kind == WatchKind::All || w.kind == kind)
            })
            .ok_or_else(|| {
                Error::NotFound(format!("watchpoint {class_name}.{field_name} not set"))
            })?;
        let entry = self.watchpoints.remove(idx);
        for (ev_kind, req_id) in entry.request_ids {
            let _ = self.client.event_request_clear(ev_kind, req_id);
        }
        if let Some(prep_id) = entry.class_prepare_request_id {
            self.deferred_prepare_requests.remove(&prep_id);
            let _ = self
                .client
                .event_request_clear(EventKind::ClassPrepare, prep_id);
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

    // -------------------------------------------------------------------------
    // Event processing & waiting
    // -------------------------------------------------------------------------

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

    // -------------------------------------------------------------------------
    // Formatting locations, stack frames, locals, source code, and values
    // -------------------------------------------------------------------------

    /// Formats a bytecode [`Location`] as `Class.method() (File.java:42)` or `Class.method(), line=42 bci=10`.
    pub fn format_location_event(&mut self, location: Location) -> String {
        let class_name = self
            .class_name(location.class_id)
            .unwrap_or_else(|_| format!("class#{}", location.class_id));
        let method_name = self
            .methods_for_class(location.class_id)
            .ok()
            .and_then(|ms| {
                ms.into_iter()
                    .find(|m| m.method_id == location.method_id)
                    .map(|m| m.name)
            })
            .unwrap_or_else(|| format!("method#{}", location.method_id));
        let line_part = self
            .line_table(location.class_id, location.method_id)
            .and_then(|t| t.line_for_bci(location.index))
            .map_or_else(String::new, |line| format!("line={line} "));
        format!(
            "{class_name}.{method_name}(), {line_part}bci={}",
            location.index
        )
    }

    /// Formats a stack frame entry for `where` / `wherei`.
    pub fn format_stack_frame(
        &mut self,
        index: usize,
        location: Location,
        include_bci: bool,
    ) -> String {
        let class_name = self
            .class_name(location.class_id)
            .unwrap_or_else(|_| format!("class#{}", location.class_id));
        let method_name = self
            .methods_for_class(location.class_id)
            .ok()
            .and_then(|ms| {
                ms.into_iter()
                    .find(|m| m.method_id == location.method_id)
                    .map(|m| m.name)
            })
            .unwrap_or_else(|| format!("method#{}", location.method_id));
        let source_file = self.client.ref_type_source_file(location.class_id).ok();
        let line = self
            .line_table(location.class_id, location.method_id)
            .and_then(|t| t.line_for_bci(location.index));
        let loc_info = match (source_file, line) {
            (Some(file), Some(l)) => format!(" ({file}:{l})"),
            (Some(file), None) => format!(" ({file})"),
            (None, Some(l)) => format!(" (line:{l})"),
            (None, None) => " (native method)".to_string(),
        };
        let frame_num = index + 1;
        if include_bci {
            format!(
                "  [{frame_num}] {class_name}.{method_name}{loc_info}, pc = {}",
                location.index
            )
        } else {
            format!("  [{frame_num}] {class_name}.{method_name}{loc_info}")
        }
    }

    /// Formats a JDWP [`Event`] in `OpenJDK` `jdb` style.
    pub fn format_event(&mut self, event: &Event) -> String {
        match event {
            Event::VmStart { .. } => "VM Started:".to_string(),
            Event::VmDeath { .. } => "The application exited".to_string(),
            Event::Breakpoint {
                thread, location, ..
            } => self.format_thread_loc_event("Breakpoint hit:", *thread, *location),
            Event::SingleStep {
                thread, location, ..
            } => self.format_thread_loc_event("Step completed:", *thread, *location),
            Event::MethodEntry {
                thread, location, ..
            } => self.format_thread_loc_event("Method entered:", *thread, *location),
            Event::MethodExit {
                thread, location, ..
            } => self.format_thread_loc_event("Method exited:", *thread, *location),
            Event::MethodExitWithReturnValue {
                thread,
                location,
                value,
                ..
            } => {
                let val_str = self.format_value(value);
                self.format_thread_loc_event(
                    &format!("Method exited: return value = {val_str},"),
                    *thread,
                    *location,
                )
            }
            Event::Exception {
                thread,
                location,
                exception,
                catch_location,
                ..
            } => {
                let exc_name = self
                    .client
                    .object_reference_type(exception.object_id)
                    .ok()
                    .and_then(|(_, cid)| self.class_name(cid).ok())
                    .unwrap_or_else(|| "java.lang.Throwable".to_string());
                let caught_str = if catch_location.class_id == 0 {
                    "uncaught"
                } else {
                    "caught"
                };
                self.format_thread_loc_event(
                    &format!("Exception occurred: {exc_name} ({caught_str})"),
                    *thread,
                    *location,
                )
            }
            Event::FieldAccess {
                thread,
                location,
                type_id,
                field_id,
                ..
            } => {
                let fname = self.field_display_name(*type_id, *field_id);
                self.format_thread_loc_event(
                    &format!("Field ({fname}) access encountered:"),
                    *thread,
                    *location,
                )
            }
            Event::FieldModification {
                thread,
                location,
                type_id,
                field_id,
                value_to_be,
                ..
            } => {
                let fname = self.field_display_name(*type_id, *field_id);
                let val_str = self.format_value(value_to_be);
                self.format_thread_loc_event(
                    &format!("Field ({fname}) is modified, will be {val_str}:"),
                    *thread,
                    *location,
                )
            }
            Event::ThreadStart { thread, .. } => {
                format!("Thread started: {}", self.thread_name_or_id(*thread))
            }
            Event::ThreadDeath { thread, .. } => {
                format!("Thread exited: {}", self.thread_name_or_id(*thread))
            }
            Event::ClassPrepare { signature, .. } => {
                format!("Class prepared: {}", signature_to_type_name(signature))
            }
            Event::ClassUnload { signature, .. } => {
                format!("Class unloaded: {}", signature_to_type_name(signature))
            }
            other => format!("Event: {other:?}"),
        }
    }

    fn format_thread_loc_event(&mut self, prefix: &str, thread: u64, location: Location) -> String {
        let tname = self.thread_name_or_id(thread);
        let loc = self.format_location_event(location);
        format!("{prefix} \"thread={tname}\", {loc}")
    }

    fn thread_name_or_id(&self, thread_id: u64) -> String {
        self.client
            .thread_name(thread_id)
            .unwrap_or_else(|_| format!("0x{thread_id:x}"))
    }

    fn field_display_name(&mut self, type_id: u64, field_id: u64) -> String {
        let cname = self
            .class_name(type_id)
            .unwrap_or_else(|_| format!("class#{type_id}"));
        let fname = self
            .fields_for_class(type_id)
            .ok()
            .and_then(|fs| {
                fs.into_iter()
                    .find(|f| f.field_id == field_id)
                    .map(|f| f.name)
            })
            .unwrap_or_else(|| format!("field#{field_id}"));
        format!("{cname}.{fname}")
    }

    /// Reads all in-scope local variables (and method arguments) in the currently selected frame.
    ///
    /// # Errors
    /// Returns [`Error`] if the thread is not suspended or the method lacks local variable debug
    /// information.
    pub fn locals(&mut self) -> Result<Vec<LocalVariable>> {
        let (tid, frame) = self.current_frame()?;
        let var_table = self
            .variable_table(frame.location.class_id, frame.location.method_id)
            .ok_or_else(|| {
                Error::NotFound(
                    "Local variable information not available. Compile with -g to generate variable information".to_string(),
                )
            })?;
        let live_slots: Vec<VariableSlot> = var_table
            .slots
            .into_iter()
            .filter(|s| s.name != "this" && s.is_live_at(frame.location.index))
            .collect();
        if live_slots.is_empty() {
            return Ok(Vec::new());
        }
        let query: Vec<(i32, Tag)> = live_slots
            .iter()
            .filter_map(|s| Tag::from_signature(&s.signature).map(|t| (s.slot, t)))
            .collect();
        let values = self
            .client
            .stack_frame_get_values(tid, frame.frame_id, &query)?;
        let mut out = Vec::with_capacity(values.len());
        for (slot_info, val) in live_slots.into_iter().zip(values) {
            let is_arg = slot_info.slot < var_table.arg_cnt;
            out.push(LocalVariable {
                name: slot_info.name,
                signature: slot_info.signature,
                slot: slot_info.slot,
                is_arg,
                value: val,
            });
        }
        Ok(out)
    }

    /// Lists source lines around `target_line` (or the current frame's line if `None`).
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if source file or line table information cannot be located.
    pub fn list_source(&mut self, target_line: Option<i32>, context: usize) -> Result<String> {
        let (_, frame) = self.current_frame()?;
        let current_line = self
            .line_table(frame.location.class_id, frame.location.method_id)
            .and_then(|t| t.line_for_bci(frame.location.index));
        let center = target_line
            .or(current_line)
            .ok_or_else(|| Error::NotFound("line number information not available".to_string()))?;
        let source_file = self.client.ref_type_source_file(frame.location.class_id)?;
        let class_name = self.class_name(frame.location.class_id)?;

        let path = self
            .resolve_source_file(&class_name, &source_file)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "Source file not found: {source_file} (for {class_name})"
                ))
            })?;
        let source_text = std::fs::read_to_string(&path)?;
        let lines: Vec<&str> = source_text.lines().collect();
        let center_idx = usize::try_from(center.saturating_sub(1)).unwrap_or(0);
        let start = center_idx.saturating_sub(context);
        let end = (center_idx + context + 1).min(lines.len());

        let mut out = String::new();
        for idx in start..end {
            let line_no = idx + 1;
            let marker = if current_line.is_some_and(|cl| usize::try_from(cl) == Ok(line_no)) {
                " =>"
            } else {
                "   "
            };
            let text = lines.get(idx).copied().unwrap_or("");
            let _ = writeln!(out, "{line_no:<5}{marker} {text}");
        }
        Ok(out)
    }

    fn resolve_source_file(&self, class_name: &str, source_file: &str) -> Option<PathBuf> {
        let pkg_rel = class_name.rsplit_once('.').map_or_else(
            || PathBuf::from(source_file),
            |(pkg, _)| PathBuf::from(pkg.replace('.', "/")).join(source_file),
        );
        let mut search_roots = self.source_paths.clone();
        search_roots.push(PathBuf::from("."));

        for root in &search_roots {
            let candidate = root.join(&pkg_rel);
            if candidate.is_file() {
                return Some(candidate);
            }
            let flat = root.join(source_file);
            if flat.is_file() {
                return Some(flat);
            }
        }
        let direct = Path::new(source_file);
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
        None
    }

    /// Formats a runtime [`TaggedValue`] concisely (for `print` / `eval` / `locals`).
    pub fn format_value(&mut self, value: &TaggedValue) -> String {
        match *value {
            TaggedValue::Byte(v) => v.to_string(),
            TaggedValue::Short(v) => v.to_string(),
            TaggedValue::Int(v) => v.to_string(),
            TaggedValue::Long(v) => v.to_string(),
            TaggedValue::Float(v) => format!("{v}"),
            TaggedValue::Double(v) => format!("{v}"),
            TaggedValue::Boolean(v) => v.to_string(),
            TaggedValue::Void => "<void value>".to_string(),
            TaggedValue::Char(c) => char::from_u32(u32::from(c))
                .map_or_else(|| format!("'\\u{c:04x}'"), |ch| format!("'{ch}'")),
            TaggedValue::String(id) => {
                if id == 0 {
                    "null".to_string()
                } else {
                    match self.client.string_value(id) {
                        Ok(s) => format!("\"{s}\""),
                        Err(_) => format!("instance of java.lang.String(id={id})"),
                    }
                }
            }
            TaggedValue::Array(id) => {
                if id == 0 {
                    "null".to_string()
                } else {
                    let type_name = self
                        .client
                        .object_reference_type(id)
                        .ok()
                        .and_then(|(_, tid)| self.class_name(tid).ok())
                        .unwrap_or_else(|| "array".to_string());
                    let len = self.client.array_length(id).unwrap_or(0);
                    if let Some(base) = type_name.strip_suffix("[]") {
                        format!("instance of {base}[{len}] (id={id})")
                    } else {
                        format!("instance of {type_name} (id={id})")
                    }
                }
            }
            TaggedValue::Object(id)
            | TaggedValue::Thread(id)
            | TaggedValue::ThreadGroup(id)
            | TaggedValue::ClassLoader(id)
            | TaggedValue::ClassObject(id) => {
                if id == 0 {
                    "null".to_string()
                } else {
                    let type_name = self
                        .client
                        .object_reference_type(id)
                        .ok()
                        .and_then(|(_, tid)| self.class_name(tid).ok())
                        .unwrap_or_else(|| "java.lang.Object".to_string());
                    format!("instance of {type_name}(id={id})")
                }
            }
        }
    }

    /// Formats a runtime [`TaggedValue`] verbosely (for `dump`), showing all fields of objects or
    /// elements of arrays.
    ///
    /// # Errors
    /// Returns [`Error`] if reading object fields or array elements fails.
    pub fn dump_value(&mut self, value: &TaggedValue) -> Result<String> {
        match *value {
            TaggedValue::Array(id) if id != 0 => {
                let len = self.client.array_length(id)?;
                let elements = if len > 0 {
                    self.client.array_get_values(id, 0, len)?
                } else {
                    Vec::new()
                };
                let formatted: Vec<String> =
                    elements.iter().map(|e| self.format_value(e)).collect();
                Ok(format!("{{ {} }}", formatted.join(", ")))
            }
            TaggedValue::Object(id)
            | TaggedValue::String(id)
            | TaggedValue::Thread(id)
            | TaggedValue::ThreadGroup(id)
            | TaggedValue::ClassLoader(id)
            | TaggedValue::ClassObject(id)
                if id != 0 =>
            {
                let (_, class_id) = self.client.object_reference_type(id)?;
                let class_name = self.class_name(class_id)?;
                let all_fields = self.all_fields_for_class(class_id)?;
                let mut out = format!("{class_name}(id={id}) {{\n");
                for (decl_cid, field) in &all_fields {
                    let val = if field.is_static() {
                        self.client
                            .ref_type_get_values(*decl_cid, &[field.field_id])
                            .ok()
                            .and_then(|mut v| v.pop())
                    } else {
                        self.client
                            .object_get_values(id, &[field.field_id])
                            .ok()
                            .and_then(|mut v| v.pop())
                    };
                    let val_str =
                        val.map_or_else(|| "<unavailable>".to_string(), |v| self.format_value(&v));
                    let _ = writeln!(out, "    {}: {val_str}", field.name);
                }
                out.push('}');
                Ok(out)
            }
            _ => Ok(self.format_value(value)),
        }
    }

    // -------------------------------------------------------------------------
    // Expression evaluation & assignment
    // -------------------------------------------------------------------------

    /// Evaluates a Java expression string in the context of the current thread and stack frame.
    ///
    /// # Errors
    /// Returns [`Error::Evaluation`], [`Error::NotFound`], or a JDWP error.
    pub fn eval(&mut self, expr_str: &str) -> Result<TaggedValue> {
        let ast = parse_expr(expr_str)?;
        self.eval_ast(&ast)
    }

    /// Evaluates and performs a `set <lvalue> = <expr>` assignment, returning the assigned value.
    ///
    /// # Errors
    /// Returns [`Error::Evaluation`], [`Error::NotFound`], or a JDWP error.
    pub fn set_expression(&mut self, assignment: &str) -> Result<TaggedValue> {
        let (lhs, rhs_ast) = parse_assignment(assignment)?;
        let rhs_val = self.eval_ast(&rhs_ast)?;
        self.assign_lvalue(&lhs, rhs_val)
    }

    fn eval_ast(&mut self, expr: &Expr) -> Result<TaggedValue> {
        match expr {
            Expr::Literal(lit) => self.eval_literal(lit),
            Expr::This => {
                let (tid, frame) = self.current_frame()?;
                let obj = self.client.stack_frame_this_object(tid, frame.frame_id)?;
                if obj.is_null() {
                    return Err(Error::Evaluation(
                        "'this' is not available in a static method".to_string(),
                    ));
                }
                Ok(tagged_object_to_value(obj))
            }
            Expr::Ident(name) => self.eval_ident(name),
            Expr::FieldAccess { target, name } => self.eval_field_access(target, name),
            Expr::Index { array, index } => {
                let arr_val = self.eval_ast(array)?;
                let idx_val = self.eval_ast(index)?;
                let arr_id = match arr_val {
                    TaggedValue::Array(id) if id != 0 => id,
                    TaggedValue::Array(0) | TaggedValue::Object(0) => {
                        return Err(Error::Evaluation(
                            "NullPointerException on array".to_string(),
                        ));
                    }
                    other => {
                        return Err(Error::Evaluation(format!(
                            "cannot index non-array value: {:?}",
                            other.tag()
                        )));
                    }
                };
                let idx = value_to_i32(&idx_val)?;
                let mut vals = self.client.array_get_values(arr_id, idx, 1)?;
                vals.pop()
                    .ok_or_else(|| Error::Evaluation("empty array read result".to_string()))
            }
            Expr::Call { target, name, args } => self.eval_call(target.as_deref(), name, args),
            Expr::New { class_name, args } => self.eval_new(class_name, args),
            Expr::Unary { op, expr } => {
                let val = self.eval_ast(expr)?;
                eval_unary(*op, &val)
            }
            Expr::Binary { op, left, right } => {
                // Short-circuit boolean operators.
                if *op == BinaryOp::And {
                    let l = self.eval_ast(left)?;
                    let lb = value_to_bool(&l)?;
                    if !lb {
                        return Ok(TaggedValue::Boolean(false));
                    }
                    let r = self.eval_ast(right)?;
                    return Ok(TaggedValue::Boolean(value_to_bool(&r)?));
                }
                if *op == BinaryOp::Or {
                    let l = self.eval_ast(left)?;
                    let lb = value_to_bool(&l)?;
                    if lb {
                        return Ok(TaggedValue::Boolean(true));
                    }
                    let r = self.eval_ast(right)?;
                    return Ok(TaggedValue::Boolean(value_to_bool(&r)?));
                }
                let l = self.eval_ast(left)?;
                let r = self.eval_ast(right)?;
                self.eval_binary(*op, &l, &r)
            }
        }
    }

    fn eval_literal(&self, lit: &Literal) -> Result<TaggedValue> {
        Ok(match lit {
            Literal::Null => TaggedValue::Object(0),
            Literal::Bool(v) => TaggedValue::Boolean(*v),
            Literal::Int(v) => TaggedValue::Int(*v),
            Literal::Long(v) => TaggedValue::Long(*v),
            Literal::Float(v) => TaggedValue::Float(*v),
            Literal::Double(v) => TaggedValue::Double(*v),
            Literal::Char(v) => TaggedValue::Char(*v),
            Literal::String(s) => {
                let id = self.client.vm_create_string(s)?;
                TaggedValue::String(id)
            }
        })
    }

    fn eval_ident(&mut self, name: &str) -> Result<TaggedValue> {
        let (tid, frame) = self.current_frame()?;

        // 1. Check live local variables in current frame.
        if let Some(table) = self.variable_table(frame.location.class_id, frame.location.method_id)
            && let Some(slot) = table
                .slots
                .iter()
                .find(|s| s.name == name && s.is_live_at(frame.location.index))
            && let Some(tag) = Tag::from_signature(&slot.signature)
        {
            let mut vals =
                self.client
                    .stack_frame_get_values(tid, frame.frame_id, &[(slot.slot, tag)])?;
            if let Some(val) = vals.pop() {
                return Ok(val);
            }
        }

        // 2. Check instance fields of `this`.
        if let Ok(this_obj) = self.client.stack_frame_this_object(tid, frame.frame_id)
            && !this_obj.is_null()
            && let Ok((_, class_id)) = self.client.object_reference_type(this_obj.object_id)
            && let Ok(fields) = self.all_fields_for_class(class_id)
            && let Some((decl_cid, field)) = fields.into_iter().find(|(_, f)| f.name == name)
        {
            return self.read_field_value(Some(this_obj.object_id), decl_cid, &field);
        }

        // 3. Check static fields of the current frame's class.
        if let Ok(fields) = self.all_fields_for_class(frame.location.class_id)
            && let Some((decl_cid, field)) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
        {
            return self.read_field_value(None, decl_cid, &field);
        }

        Err(Error::NotFound(format!("unknown identifier '{name}'")))
    }

    fn eval_field_access(&mut self, target: &Expr, name: &str) -> Result<TaggedValue> {
        // First try evaluating target as a runtime expression (local/field/call).
        if let Ok(receiver) = self.eval_ast(target) {
            if name == "length"
                && let TaggedValue::Array(arr_id) = receiver
            {
                if arr_id == 0 {
                    return Err(Error::Evaluation("NullPointerException".to_string()));
                }
                return Ok(TaggedValue::Int(self.client.array_length(arr_id)?));
            }
            let obj_id = receiver.as_object_id().ok_or_else(|| {
                Error::Evaluation(format!("cannot access field '{name}' on primitive value"))
            })?;
            if obj_id == 0 {
                return Err(Error::Evaluation("NullPointerException".to_string()));
            }
            let (_, class_id) = self.client.object_reference_type(obj_id)?;
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.name == name)
                .ok_or_else(|| Error::NotFound(format!("field '{name}' not found")))?;
            return self.read_field_value(Some(obj_id), decl_cid, &field);
        }

        // Otherwise interpret `target` as a class name (e.g. `java.lang.System` or `MyClass`).
        if let Some(class_name) = expr_as_dotted_name(target)
            && let Some((_, class_id)) = self.resolve_class_by_name(&class_name)?
        {
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
                .ok_or_else(|| {
                    Error::NotFound(format!("static field '{class_name}.{name}' not found"))
                })?;
            return self.read_field_value(None, decl_cid, &field);
        }

        Err(Error::NotFound(format!(
            "cannot resolve field access '.{name}'"
        )))
    }

    fn eval_call(
        &mut self,
        target: Option<&Expr>,
        method_name: &str,
        arg_exprs: &[Expr],
    ) -> Result<TaggedValue> {
        let mut evaluated_args = Vec::with_capacity(arg_exprs.len());
        for arg in arg_exprs {
            evaluated_args.push(self.eval_ast(arg)?);
        }
        let tid = self.require_current_thread()?;
        match target {
            None => self.eval_unqualified_call(tid, method_name, &evaluated_args),
            Some(recv_expr) => {
                self.eval_qualified_call(tid, recv_expr, method_name, &evaluated_args)
            }
        }
    }

    fn eval_unqualified_call(
        &mut self,
        tid: u64,
        method_name: &str,
        evaluated_args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        let (_, frame) = self.current_frame()?;
        if let Ok(this_obj) = self.client.stack_frame_this_object(tid, frame.frame_id)
            && !this_obj.is_null()
            && let Ok((_, class_id)) = self.client.object_reference_type(this_obj.object_id)
            && let Some((decl_cid, method, coerced)) =
                self.find_matching_method(class_id, method_name, evaluated_args, false)?
        {
            return self.invoke_instance_method(
                this_obj.object_id,
                tid,
                decl_cid,
                method.method_id,
                &coerced,
            );
        }
        if let Some((decl_cid, method, coerced)) =
            self.find_matching_method(frame.location.class_id, method_name, evaluated_args, true)?
        {
            return self.invoke_static_method(
                TypeTag::Class,
                decl_cid,
                tid,
                method.method_id,
                &coerced,
            );
        }
        Err(Error::NotFound(format!(
            "method '{method_name}' with {} argument(s) not found",
            evaluated_args.len()
        )))
    }

    fn eval_qualified_call(
        &mut self,
        tid: u64,
        recv_expr: &Expr,
        method_name: &str,
        evaluated_args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        if let Ok(receiver) = self.eval_ast(recv_expr) {
            let obj_id = receiver.as_object_id().ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot invoke method '{method_name}' on primitive value"
                ))
            })?;
            if obj_id == 0 {
                return Err(Error::Evaluation("NullPointerException".to_string()));
            }
            let (_, class_id) = self.client.object_reference_type(obj_id)?;
            let (decl_cid, method, coerced) = self
                .find_matching_method(class_id, method_name, evaluated_args, false)?
                .ok_or_else(|| {
                    Error::NotFound(format!(
                        "method '{method_name}' with {} argument(s) not found",
                        evaluated_args.len()
                    ))
                })?;
            return if method.is_static() {
                self.invoke_static_method(TypeTag::Class, decl_cid, tid, method.method_id, &coerced)
            } else {
                self.invoke_instance_method(obj_id, tid, decl_cid, method.method_id, &coerced)
            };
        }

        if let Some(class_name) = expr_as_dotted_name(recv_expr)
            && let Some((type_tag, class_id)) = self.resolve_class_by_name(&class_name)?
        {
            let (decl_cid, method, coerced) = self
                .find_matching_method(class_id, method_name, evaluated_args, true)?
                .ok_or_else(|| {
                    Error::NotFound(format!(
                        "static method '{class_name}.{method_name}' not found"
                    ))
                })?;
            return self.invoke_static_method(type_tag, decl_cid, tid, method.method_id, &coerced);
        }

        Err(Error::NotFound(format!(
            "cannot resolve target for method call '{method_name}'"
        )))
    }

    fn eval_new(&mut self, class_name: &str, arg_exprs: &[Expr]) -> Result<TaggedValue> {
        let mut evaluated_args = Vec::with_capacity(arg_exprs.len());
        for arg in arg_exprs {
            evaluated_args.push(self.eval_ast(arg)?);
        }
        let tid = self.require_current_thread()?;
        let (_, class_id) = self
            .resolve_class_by_name(class_name)?
            .ok_or_else(|| Error::NotFound(format!("class '{class_name}' not loaded")))?;
        let (_, ctor, coerced) = self
            .find_matching_method(class_id, "<init>", &evaluated_args, false)?
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "constructor '{class_name}' with {} argument(s) not found",
                    evaluated_args.len()
                ))
            })?;
        let res = self.client.class_new_instance(
            class_id,
            tid,
            ctor.method_id,
            &coerced,
            InvokeOptions::SINGLE_THREADED,
        )?;
        if !res.exception.is_null() {
            return Err(Error::Evaluation(self.describe_exception(res.exception)));
        }
        Ok(tagged_object_to_value(res.new_object))
    }

    fn invoke_instance_method(
        &mut self,
        object_id: u64,
        thread_id: u64,
        decl_class_id: u64,
        method_id: u64,
        args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        let res = self.client.object_invoke_method(
            object_id,
            thread_id,
            decl_class_id,
            method_id,
            args,
            InvokeOptions::SINGLE_THREADED,
        )?;
        if !res.exception.is_null() {
            return Err(Error::Evaluation(self.describe_exception(res.exception)));
        }
        Ok(res.return_value)
    }

    fn invoke_static_method(
        &mut self,
        type_tag: TypeTag,
        class_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        let res = if type_tag == TypeTag::Interface {
            self.client.interface_invoke_method(
                class_id,
                thread_id,
                method_id,
                args,
                InvokeOptions::SINGLE_THREADED,
            )?
        } else {
            self.client.class_invoke_method(
                class_id,
                thread_id,
                method_id,
                args,
                InvokeOptions::SINGLE_THREADED,
            )?
        };
        if !res.exception.is_null() {
            return Err(Error::Evaluation(self.describe_exception(res.exception)));
        }
        Ok(res.return_value)
    }

    fn describe_exception(&mut self, exc: TaggedObjectId) -> String {
        let cname = self
            .client
            .object_reference_type(exc.object_id)
            .ok()
            .and_then(|(_, cid)| self.class_name(cid).ok())
            .unwrap_or_else(|| "java.lang.Throwable".to_string());
        format!(
            "Exception thrown during invocation: {cname}(id={})",
            exc.object_id
        )
    }

    fn find_matching_method(
        &mut self,
        class_id: u64,
        name: &str,
        args: &[TaggedValue],
        static_only: bool,
    ) -> Result<Option<(u64, MethodInfo, Vec<TaggedValue>)>> {
        let mut queue = vec![class_id];
        let mut visited = Vec::new();
        while let Some(cid) = queue.first().copied() {
            queue.remove(0);
            if cid == 0 || visited.contains(&cid) {
                continue;
            }
            visited.push(cid);
            let methods = self.methods_for_class(cid)?;
            for method in methods {
                if method.name != name {
                    continue;
                }
                if static_only && !method.is_static() {
                    continue;
                }
                if let Some((param_tags, _)) = parse_method_param_tags(&method.signature)
                    && param_tags.len() == args.len()
                    && let Some(coerced) = coerce_arguments(args, &param_tags)
                {
                    return Ok(Some((cid, method, coerced)));
                }
            }
            if let Ok(super_id) = self.client.class_superclass(cid)
                && super_id != 0
            {
                queue.push(super_id);
            }
            if let Ok(ifaces) = self.client.ref_type_interfaces(cid) {
                queue.extend(ifaces);
            }
        }
        Ok(None)
    }

    fn resolve_class_by_name(&self, name: &str) -> Result<Option<(TypeTag, u64)>> {
        if let Some(found) = self.find_loaded_class(name)? {
            return Ok(Some(found));
        }
        if !name.contains('.') {
            let java_lang = format!("java.lang.{name}");
            if let Some(found) = self.find_loaded_class(&java_lang)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn read_field_value(
        &self,
        object_id: Option<u64>,
        decl_class_id: u64,
        field: &FieldInfo,
    ) -> Result<TaggedValue> {
        let mut vals = if field.is_static() {
            self.client
                .ref_type_get_values(decl_class_id, &[field.field_id])?
        } else {
            let oid = object_id.ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot access instance field '{}' without an object",
                    field.name
                ))
            })?;
            self.client.object_get_values(oid, &[field.field_id])?
        };
        vals.pop()
            .ok_or_else(|| Error::NotFound(format!("empty field value for '{}'", field.name)))
    }

    fn assign_lvalue(&mut self, lhs: &Expr, value: TaggedValue) -> Result<TaggedValue> {
        match lhs {
            Expr::Ident(name) => self.assign_ident(name, value),
            Expr::FieldAccess { target, name } => self.assign_field_access(target, name, value),
            Expr::Index { array, index } => self.assign_array_index(array, index, value),
            _ => Err(Error::Evaluation("invalid assignment target".to_string())),
        }
    }

    fn assign_ident(&mut self, name: &str, value: TaggedValue) -> Result<TaggedValue> {
        let (tid, frame) = self.current_frame()?;
        if let Some(table) = self.variable_table(frame.location.class_id, frame.location.method_id)
            && let Some(slot) = table
                .slots
                .iter()
                .find(|s| s.name == name && s.is_live_at(frame.location.index))
            && let Some(target_tag) = Tag::from_signature(&slot.signature)
        {
            let coerced = coerce_value(&value, target_tag).ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot assign {:?} to variable '{}' of type {}",
                    value.tag(),
                    name,
                    signature_to_type_name(&slot.signature)
                ))
            })?;
            self.client
                .stack_frame_set_values(tid, frame.frame_id, &[(slot.slot, coerced)])?;
            return Ok(coerced);
        }

        if let Ok(this_obj) = self.client.stack_frame_this_object(tid, frame.frame_id)
            && !this_obj.is_null()
            && let Ok((_, class_id)) = self.client.object_reference_type(this_obj.object_id)
            && let Ok(fields) = self.all_fields_for_class(class_id)
            && let Some((decl_cid, field)) = fields.into_iter().find(|(_, f)| f.name == name)
        {
            return self.write_field_value(Some(this_obj.object_id), decl_cid, &field, &value);
        }

        if let Ok(fields) = self.all_fields_for_class(frame.location.class_id)
            && let Some((decl_cid, field)) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
        {
            return self.write_field_value(None, decl_cid, &field, &value);
        }

        Err(Error::NotFound(format!("unknown lvalue '{name}'")))
    }

    fn assign_field_access(
        &mut self,
        target: &Expr,
        name: &str,
        value: TaggedValue,
    ) -> Result<TaggedValue> {
        if let Ok(receiver) = self.eval_ast(target) {
            let oid = receiver.as_object_id().ok_or_else(|| {
                Error::Evaluation("cannot assign field on primitive value".to_string())
            })?;
            if oid == 0 {
                return Err(Error::Evaluation("NullPointerException".to_string()));
            }
            let (_, class_id) = self.client.object_reference_type(oid)?;
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.name == name)
                .ok_or_else(|| Error::NotFound(format!("field '{name}' not found")))?;
            return self.write_field_value(Some(oid), decl_cid, &field, &value);
        }
        if let Some(class_name) = expr_as_dotted_name(target)
            && let Some((_, class_id)) = self.resolve_class_by_name(&class_name)?
        {
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
                .ok_or_else(|| {
                    Error::NotFound(format!("static field '{class_name}.{name}' not found"))
                })?;
            return self.write_field_value(None, decl_cid, &field, &value);
        }
        Err(Error::NotFound(format!(
            "cannot resolve assignment target '.{name}'"
        )))
    }

    fn assign_array_index(
        &mut self,
        array: &Expr,
        index: &Expr,
        value: TaggedValue,
    ) -> Result<TaggedValue> {
        let arr_val = self.eval_ast(array)?;
        let idx_val = self.eval_ast(index)?;
        let arr_id = match arr_val {
            TaggedValue::Array(id) if id != 0 => id,
            _ => {
                return Err(Error::Evaluation(
                    "assignment target is not a non-null array".to_string(),
                ));
            }
        };
        let idx = value_to_i32(&idx_val)?;
        let (_, arr_type_id) = self.client.object_reference_type(arr_id)?;
        let arr_sig = self.class_signature(arr_type_id)?;
        let elem_sig = arr_sig
            .strip_prefix('[')
            .ok_or_else(|| Error::Evaluation("invalid array signature".to_string()))?;
        let elem_tag = Tag::from_signature(elem_sig)
            .ok_or_else(|| Error::Evaluation("unknown array element tag".to_string()))?;
        let coerced = coerce_value(&value, elem_tag).ok_or_else(|| {
            Error::Evaluation(format!(
                "cannot store {:?} into array of type {}",
                value.tag(),
                signature_to_type_name(elem_sig)
            ))
        })?;
        self.client
            .array_set_values(arr_id, idx, &[coerced.to_untagged()])?;
        Ok(coerced)
    }

    fn write_field_value(
        &self,
        object_id: Option<u64>,
        decl_class_id: u64,
        field: &FieldInfo,
        value: &TaggedValue,
    ) -> Result<TaggedValue> {
        let target_tag = Tag::from_signature(&field.signature)
            .ok_or_else(|| Error::Evaluation(format!("unknown field tag for '{}'", field.name)))?;
        let coerced = coerce_value(value, target_tag).ok_or_else(|| {
            Error::Evaluation(format!(
                "cannot assign {:?} to field '{}' of type {}",
                value.tag(),
                field.name,
                signature_to_type_name(&field.signature)
            ))
        })?;
        let untagged = coerced.to_untagged();
        if field.is_static() {
            self.client
                .class_set_values(decl_class_id, &[(field.field_id, untagged)])?;
        } else {
            let oid = object_id.ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot set instance field '{}' without an object",
                    field.name
                ))
            })?;
            self.client
                .object_set_values(oid, &[(field.field_id, untagged)])?;
        }
        Ok(coerced)
    }

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        left: &TaggedValue,
        right: &TaggedValue,
    ) -> Result<TaggedValue> {
        // String concatenation with `+`.
        if op == BinaryOp::Add
            && (matches!(left, TaggedValue::String(_)) || matches!(right, TaggedValue::String(_)))
        {
            let ls = self.value_to_concat_string(left);
            let rs = self.value_to_concat_string(right);
            let combined = format!("{ls}{rs}");
            let sid = self.client.vm_create_string(&combined)?;
            return Ok(TaggedValue::String(sid));
        }

        // Reference / boolean equality.
        if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
            if let (Some(l_id), Some(r_id)) = (left.as_object_id(), right.as_object_id()) {
                let eq = l_id == r_id;
                return Ok(TaggedValue::Boolean(if op == BinaryOp::Eq {
                    eq
                } else {
                    !eq
                }));
            }
            if let (TaggedValue::Boolean(l), TaggedValue::Boolean(r)) = (left, right) {
                let eq = l == r;
                return Ok(TaggedValue::Boolean(if op == BinaryOp::Eq {
                    eq
                } else {
                    !eq
                }));
            }
        }

        // Numeric operations (Java binary numeric promotion).
        let (ln, rn) = (to_numeric(left)?, to_numeric(right)?);
        match (ln, rn) {
            (Numeric::Double(a), b) => eval_float_binary(op, a, b.as_f64(), false),
            (a, Numeric::Double(b)) => eval_float_binary(op, a.as_f64(), b, false),
            (Numeric::Float(a), b) => eval_float_binary(op, f64::from(a), b.as_f64(), true),
            (a, Numeric::Float(b)) => eval_float_binary(op, a.as_f64(), f64::from(b), true),
            (Numeric::Long(a), b) => eval_long_binary(op, a, b.as_i64()),
            (a, Numeric::Long(b)) => eval_long_binary(op, a.as_i64(), b),
            (Numeric::Int(a), Numeric::Int(b)) => eval_int_binary(op, a, b),
        }
    }

    fn value_to_concat_string(&mut self, value: &TaggedValue) -> String {
        match *value {
            TaggedValue::String(id) if id != 0 => self
                .client
                .string_value(id)
                .unwrap_or_else(|_| "null".to_string()),
            TaggedValue::Char(c) => char::from_u32(u32::from(c))
                .map_or_else(|| format!("\\u{c:04x}"), |ch| ch.to_string()),
            _ => self.format_value(value),
        }
    }
}

/// Checks whether a thread is currently reported as suspended by `ThreadReference.Status`.
#[must_use]
pub fn is_thread_suspended(suspend_status: u32) -> bool {
    (suspend_status & SUSPEND_STATUS_SUSPENDED) != 0
}

fn tagged_object_to_value(obj: TaggedObjectId) -> TaggedValue {
    match obj.tag {
        Tag::Array => TaggedValue::Array(obj.object_id),
        Tag::String => TaggedValue::String(obj.object_id),
        Tag::Thread => TaggedValue::Thread(obj.object_id),
        Tag::ThreadGroup => TaggedValue::ThreadGroup(obj.object_id),
        Tag::ClassLoader => TaggedValue::ClassLoader(obj.object_id),
        Tag::ClassObject => TaggedValue::ClassObject(obj.object_id),
        _ => TaggedValue::Object(obj.object_id),
    }
}

fn expr_as_dotted_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Ident(name) => Some(name.clone()),
        Expr::FieldAccess { target, name } => {
            let mut prefix = expr_as_dotted_name(target)?;
            prefix.push('.');
            prefix.push_str(name);
            Some(prefix)
        }
        _ => None,
    }
}

fn method_matches_arg_types(descriptor: &str, expected: &[String]) -> bool {
    let Some((actual, _)) = parse_method_signature(descriptor) else {
        return false;
    };
    if actual.len() != expected.len() {
        return false;
    }
    actual.iter().zip(expected).all(|(act, exp)| {
        let exp = exp.trim();
        act == exp
            || act
                .rsplit_once('.')
                .is_some_and(|(_, simple)| simple == exp)
    })
}

fn coerce_arguments(args: &[TaggedValue], expected: &[Tag]) -> Option<Vec<TaggedValue>> {
    let mut out = Vec::with_capacity(args.len());
    for (arg, &tag) in args.iter().zip(expected) {
        out.push(coerce_value(arg, tag)?);
    }
    Some(out)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "Java primitive narrowing/widening coercions match JLS semantics"
)]
fn coerce_value(value: &TaggedValue, target: Tag) -> Option<TaggedValue> {
    if value.tag() == target {
        return Some(*value);
    }
    if target.is_reference() && value.tag().is_reference() {
        return Some(*value);
    }
    match (value, target) {
        (TaggedValue::Int(v), Tag::Byte) => Some(TaggedValue::Byte(*v as i8)),
        (TaggedValue::Int(v), Tag::Short) => Some(TaggedValue::Short(*v as i16)),
        (TaggedValue::Int(v), Tag::Char) => Some(TaggedValue::Char(*v as u16)),
        (TaggedValue::Int(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Int(v), Tag::Float) => Some(TaggedValue::Float(*v as f32)),
        (TaggedValue::Int(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Byte(v), Tag::Short) => Some(TaggedValue::Short(i16::from(*v))),
        (TaggedValue::Byte(v), Tag::Int) => Some(TaggedValue::Int(i32::from(*v))),
        (TaggedValue::Byte(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Byte(v), Tag::Float) => Some(TaggedValue::Float(f32::from(*v))),
        (TaggedValue::Byte(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Short(v), Tag::Int) => Some(TaggedValue::Int(i32::from(*v))),
        (TaggedValue::Short(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Short(v), Tag::Float) => Some(TaggedValue::Float(f32::from(*v))),
        (TaggedValue::Short(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Char(v), Tag::Int) => Some(TaggedValue::Int(i32::from(*v))),
        (TaggedValue::Char(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Char(v), Tag::Float) => Some(TaggedValue::Float(f32::from(*v))),
        (TaggedValue::Char(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Long(v), Tag::Float) => Some(TaggedValue::Float(*v as f32)),
        (TaggedValue::Long(v), Tag::Double) => Some(TaggedValue::Double(*v as f64)),
        (TaggedValue::Float(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Double(v), Tag::Float) => Some(TaggedValue::Float(*v as f32)),
        _ => None,
    }
}

fn value_to_i32(val: &TaggedValue) -> Result<i32> {
    match *val {
        TaggedValue::Byte(v) => Ok(i32::from(v)),
        TaggedValue::Short(v) => Ok(i32::from(v)),
        TaggedValue::Char(v) => Ok(i32::from(v)),
        TaggedValue::Int(v) => Ok(v),
        _ => Err(Error::Evaluation(format!(
            "expected integer value, got {:?}",
            val.tag()
        ))),
    }
}

fn value_to_bool(val: &TaggedValue) -> Result<bool> {
    match *val {
        TaggedValue::Boolean(b) => Ok(b),
        _ => Err(Error::Evaluation(format!(
            "expected boolean value, got {:?}",
            val.tag()
        ))),
    }
}

#[derive(Clone, Copy)]
enum Numeric {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
}

impl Numeric {
    #[expect(
        clippy::cast_precision_loss,
        reason = "Java numeric promotion to double"
    )]
    fn as_f64(self) -> f64 {
        match self {
            Self::Int(v) => f64::from(v),
            Self::Long(v) => v as f64,
            Self::Float(v) => f64::from(v),
            Self::Double(v) => v,
        }
    }

    fn as_i64(self) -> i64 {
        match self {
            Self::Int(v) => i64::from(v),
            Self::Long(v) => v,
            Self::Float(_) | Self::Double(_) => 0,
        }
    }
}

fn to_numeric(val: &TaggedValue) -> Result<Numeric> {
    match *val {
        TaggedValue::Byte(v) => Ok(Numeric::Int(i32::from(v))),
        TaggedValue::Short(v) => Ok(Numeric::Int(i32::from(v))),
        TaggedValue::Char(v) => Ok(Numeric::Int(i32::from(v))),
        TaggedValue::Int(v) => Ok(Numeric::Int(v)),
        TaggedValue::Long(v) => Ok(Numeric::Long(v)),
        TaggedValue::Float(v) => Ok(Numeric::Float(v)),
        TaggedValue::Double(v) => Ok(Numeric::Double(v)),
        _ => Err(Error::Evaluation(format!(
            "expected numeric operand, got {:?}",
            val.tag()
        ))),
    }
}

fn eval_unary(op: UnaryOp, val: &TaggedValue) -> Result<TaggedValue> {
    match op {
        UnaryOp::Not => Ok(TaggedValue::Boolean(!value_to_bool(val)?)),
        UnaryOp::BitNot => match to_numeric(val)? {
            Numeric::Int(v) => Ok(TaggedValue::Int(!v)),
            Numeric::Long(v) => Ok(TaggedValue::Long(!v)),
            Numeric::Float(_) | Numeric::Double(_) => Err(Error::Evaluation(
                "bitwise complement requires integral operand".to_string(),
            )),
        },
        UnaryOp::Pos => match to_numeric(val)? {
            Numeric::Int(v) => Ok(TaggedValue::Int(v)),
            Numeric::Long(v) => Ok(TaggedValue::Long(v)),
            Numeric::Float(v) => Ok(TaggedValue::Float(v)),
            Numeric::Double(v) => Ok(TaggedValue::Double(v)),
        },
        UnaryOp::Neg => match to_numeric(val)? {
            Numeric::Int(v) => Ok(TaggedValue::Int(v.wrapping_neg())),
            Numeric::Long(v) => Ok(TaggedValue::Long(v.wrapping_neg())),
            Numeric::Float(v) => Ok(TaggedValue::Float(-v)),
            Numeric::Double(v) => Ok(TaggedValue::Double(-v)),
        },
    }
}

#[expect(
    clippy::cast_sign_loss,
    reason = "Java shift counts mask low 5 bits per JLS"
)]
fn eval_int_binary(op: BinaryOp, a: i32, b: i32) -> Result<TaggedValue> {
    let shift = (b & 0x1f) as u32;
    Ok(match op {
        BinaryOp::Add => TaggedValue::Int(a.wrapping_add(b)),
        BinaryOp::Sub => TaggedValue::Int(a.wrapping_sub(b)),
        BinaryOp::Mul => TaggedValue::Int(a.wrapping_mul(b)),
        BinaryOp::Div => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Int(a.wrapping_div(b))
        }
        BinaryOp::Rem => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Int(a.wrapping_rem(b))
        }
        BinaryOp::Shl => TaggedValue::Int(a.wrapping_shl(shift)),
        BinaryOp::Shr => TaggedValue::Int(a.wrapping_shr(shift)),
        BinaryOp::UShr => {
            let u = u32::from_be_bytes(a.to_be_bytes()).wrapping_shr(shift);
            TaggedValue::Int(i32::from_be_bytes(u.to_be_bytes()))
        }
        BinaryOp::BitAnd => TaggedValue::Int(a & b),
        BinaryOp::BitXor => TaggedValue::Int(a ^ b),
        BinaryOp::BitOr => TaggedValue::Int(a | b),
        BinaryOp::Lt => TaggedValue::Boolean(a < b),
        BinaryOp::Le => TaggedValue::Boolean(a <= b),
        BinaryOp::Gt => TaggedValue::Boolean(a > b),
        BinaryOp::Ge => TaggedValue::Boolean(a >= b),
        BinaryOp::Eq => TaggedValue::Boolean(a == b),
        BinaryOp::Ne => TaggedValue::Boolean(a != b),
        BinaryOp::And | BinaryOp::Or => {
            return Err(Error::Evaluation(
                "logical operator requires boolean operands".to_string(),
            ));
        }
    })
}

#[expect(
    clippy::cast_sign_loss,
    reason = "Java long shift counts mask low 6 bits per JLS"
)]
fn eval_long_binary(op: BinaryOp, a: i64, b: i64) -> Result<TaggedValue> {
    let shift = (b & 0x3f) as u32;
    Ok(match op {
        BinaryOp::Add => TaggedValue::Long(a.wrapping_add(b)),
        BinaryOp::Sub => TaggedValue::Long(a.wrapping_sub(b)),
        BinaryOp::Mul => TaggedValue::Long(a.wrapping_mul(b)),
        BinaryOp::Div => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Long(a.wrapping_div(b))
        }
        BinaryOp::Rem => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Long(a.wrapping_rem(b))
        }
        BinaryOp::Shl => TaggedValue::Long(a.wrapping_shl(shift)),
        BinaryOp::Shr => TaggedValue::Long(a.wrapping_shr(shift)),
        BinaryOp::UShr => {
            let u = u64::from_be_bytes(a.to_be_bytes()).wrapping_shr(shift);
            TaggedValue::Long(i64::from_be_bytes(u.to_be_bytes()))
        }
        BinaryOp::BitAnd => TaggedValue::Long(a & b),
        BinaryOp::BitXor => TaggedValue::Long(a ^ b),
        BinaryOp::BitOr => TaggedValue::Long(a | b),
        BinaryOp::Lt => TaggedValue::Boolean(a < b),
        BinaryOp::Le => TaggedValue::Boolean(a <= b),
        BinaryOp::Gt => TaggedValue::Boolean(a > b),
        BinaryOp::Ge => TaggedValue::Boolean(a >= b),
        BinaryOp::Eq => TaggedValue::Boolean(a == b),
        BinaryOp::Ne => TaggedValue::Boolean(a != b),
        BinaryOp::And | BinaryOp::Or => {
            return Err(Error::Evaluation(
                "logical operator requires boolean operands".to_string(),
            ));
        }
    })
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::float_cmp,
    reason = "Java IEEE 754 float/double equality and arithmetic match JLS"
)]
fn eval_float_binary(op: BinaryOp, a: f64, b: f64, as_float: bool) -> Result<TaggedValue> {
    let wrap = |v: f64| {
        if as_float {
            TaggedValue::Float(v as f32)
        } else {
            TaggedValue::Double(v)
        }
    };
    Ok(match op {
        BinaryOp::Add => wrap(a + b),
        BinaryOp::Sub => wrap(a - b),
        BinaryOp::Mul => wrap(a * b),
        BinaryOp::Div => wrap(a / b),
        BinaryOp::Rem => wrap(a % b),
        BinaryOp::Lt => TaggedValue::Boolean(a < b),
        BinaryOp::Le => TaggedValue::Boolean(a <= b),
        BinaryOp::Gt => TaggedValue::Boolean(a > b),
        BinaryOp::Ge => TaggedValue::Boolean(a >= b),
        BinaryOp::Eq => TaggedValue::Boolean(a == b),
        BinaryOp::Ne => TaggedValue::Boolean(a != b),
        _ => {
            return Err(Error::Evaluation(format!(
                "operator {op:?} is not valid for floating-point operands"
            )));
        }
    })
}

/// Exported helper for creating an [`UntaggedValue`] from a [`TaggedValue`].
#[must_use]
pub fn to_untagged(value: &TaggedValue) -> UntaggedValue {
    value.to_untagged()
}

/// Checks whether a class status reports `PREPARED`.
#[must_use]
pub fn is_class_prepared(status: ClassStatus) -> bool {
    status.is_prepared()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IdSizes, InMemoryTransport};

    #[test]
    fn evaluate_java_primitive_expressions() {
        use TaggedValue::{Boolean, Char, Double, Float, Int, Long};

        let (transport, _peer) = InMemoryTransport::pair();
        let client = JdwpClient::from_transport(Box::new(transport), IdSizes::default()).unwrap();
        let mut session = DebugSession::new(client);
        for (expr, expected) in [
            ("0x7fff_ffff + 1", Int(i32::MIN)),
            ("0xffff_ffff_ffff_ffffL + 1", Long(0)),
            ("0x80000000 / -1", Int(i32::MIN)),
            ("0x8000000000000000L / -1", Long(i64::MIN)),
            ("-17 % 5", Int(-2)),
            ("-17L % 5", Long(-2)),
            ("1 << 32", Int(1)),
            ("1L << 63", Long(i64::MIN)),
            ("-2 >> 33", Int(-1)),
            ("-2L >> 65", Long(-1)),
            ("-1 >>> 1", Int(i32::MAX)),
            ("-1L >>> 1", Long(i64::MAX)),
            ("~0b1100 & (3 ^ 1) | 8", Int(10)),
            ("~0b1100L & (3L ^ 1) | 8", Long(10)),
            ("7L * 3 - 5L", Long(16)),
            ("3.5f * 2 - .5f", Float(6.5)),
            ("-1.5e+1 / 2.0d + 1", Double(-6.5)),
            ("9 % 2.5f", Float(1.5)),
            ("1.0 / 0.0", Double(f64::INFINITY)),
            ("'\\u00E9'", Char(0xe9)),
            ("'\\n' + 1", Int(11)),
            ("2 + 3 * 4 == 14 && 5L >= 2L", Boolean(true)),
            ("1.5 < 2 && 2 <= 2.0 && 3.0f > 2L", Boolean(true)),
            ("false && (1 / 0 == 0)", Boolean(false)),
            ("true || (1 / 0 == 0)", Boolean(true)),
            ("null == null && !false != false", Boolean(true)),
        ] {
            assert_eq!(session.eval(expr).expect(expr), expected, "{expr}");
        }
        for expr in [
            "1 / 0",
            "1L % 0",
            "1.0 & 1",
            "~1f",
            "!42",
            "false || 7",
            "true && null",
            "null[0]",
            "3[0]",
            "0b",
            "'\\u12'",
            "'\\xyz'",
            "'ab'",
            "0x100000000",
            "f(1,)",
            "(1 + 2",
            "1 2",
        ] {
            assert!(session.eval(expr).is_err(), "{expr}");
        }
    }
}
