//! High-level ergonomic debugger session built on [`JdwpClient`].
//!
//! [`DebugSession`] manages class/method/line-table caches, current thread and stack frame
//! selection, active and deferred breakpoints (automatically resolved via `CLASS_PREPARE`),
//! watchpoints, exception catches, method tracing, stepping, source listing, and Java expression
//! evaluation / mutation.

mod eval;
mod events;
mod format;
mod ops;
mod requests;
mod types;

pub use types::{
    BreakpointEntry, BreakpointOptions, BreakpointTarget, DEFAULT_EXCLUDES, ExceptionCatchEntry,
    LocalVariable, ProcessedEvents, RequestStatus, WatchKind, WatchpointEntry,
};

use crate::client::{FieldInfo, FrameInfo, JdwpClient, LineTable, MethodInfo, VariableTable};
use crate::error::{Error, Result};
use crate::protocol::{
    ClassStatus, EventKind, SUSPEND_STATUS_SUSPENDED, TaggedValue, TypeTag, UntaggedValue,
    class_name_to_signature, signature_to_type_name,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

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
    deferred_prepare_requests: HashSet<i32>,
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
            deferred_prepare_requests: HashSet::new(),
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
}

/// Checks whether a thread is currently reported as suspended by `ThreadReference.Status`.
#[must_use]
pub fn is_thread_suspended(suspend_status: u32) -> bool {
    (suspend_status & SUSPEND_STATUS_SUSPENDED) != 0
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
            ("1 << 32L", Int(1)),
            ("-2 >> 0x100000021L", Int(-1)),
            ("-1 >>> -1L", Int(1)),
            ("1L << 32", Long(1i64 << 32)),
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
            "1 << 3.5",
            "1.0 >> 3",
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
