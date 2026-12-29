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

    #[test]
    fn test_ops_coercion_and_session_helpers() {
        use super::ops::{
            Numeric, coerce_arguments, coerce_value, to_numeric, value_to_bool, value_to_i32,
        };
        use crate::protocol::Tag;

        assert_eq!(
            WatchKind::All.without(WatchKind::Modification),
            Some(WatchKind::Access)
        );
        assert_eq!(
            WatchKind::All.without(WatchKind::Access),
            Some(WatchKind::Modification)
        );
        assert_eq!(
            WatchKind::Access.without(WatchKind::Modification),
            Some(WatchKind::Access)
        );
        assert_eq!(WatchKind::Access.without(WatchKind::All), None);

        assert_eq!(to_untagged(&TaggedValue::Int(9)), UntaggedValue::Int(9));
        assert!(is_class_prepared(ClassStatus(ClassStatus::PREPARED)));
        assert!(!is_class_prepared(ClassStatus(0)));

        assert_eq!(
            coerce_value(&TaggedValue::String(5), Tag::Object),
            Some(TaggedValue::String(5))
        );
        assert_eq!(
            coerce_value(&TaggedValue::Int(65), Tag::Short),
            Some(TaggedValue::Short(65))
        );
        assert_eq!(
            coerce_value(&TaggedValue::Int(65), Tag::Char),
            Some(TaggedValue::Char(65))
        );
        assert_eq!(
            coerce_value(&TaggedValue::Double(1.5), Tag::Float),
            Some(TaggedValue::Float(1.5))
        );
        assert_eq!(
            coerce_arguments(&[TaggedValue::Int(1)], &[Tag::Long]),
            Some(vec![TaggedValue::Long(1)])
        );
        assert!(coerce_arguments(&[TaggedValue::Boolean(true)], &[Tag::Int]).is_none());

        assert_eq!(value_to_i32(&TaggedValue::Byte(-3)).expect("b"), -3);
        assert_eq!(value_to_i32(&TaggedValue::Short(-4)).expect("s"), -4);
        assert_eq!(value_to_i32(&TaggedValue::Char(66)).expect("c"), 66);
        assert_eq!(value_to_i32(&TaggedValue::Int(7)).expect("i"), 7);
        assert!(value_to_i32(&TaggedValue::Long(1)).is_err());
        assert!(value_to_bool(&TaggedValue::Int(0)).is_err());

        assert_eq!(Numeric::Double(2.5).as_f32().to_bits(), 2.5f32.to_bits());
        assert_eq!(Numeric::Float(1.5).as_i64(), 0);
        assert_eq!(Numeric::Double(1.5).as_i64(), 0);
        assert!(matches!(
            to_numeric(&TaggedValue::Byte(1)),
            Ok(Numeric::Int(1))
        ));
        assert!(matches!(
            to_numeric(&TaggedValue::Short(2)),
            Ok(Numeric::Int(2))
        ));
        assert!(matches!(
            to_numeric(&TaggedValue::Char(3)),
            Ok(Numeric::Int(3))
        ));
        assert!(to_numeric(&TaggedValue::Boolean(true)).is_err());
    }

    #[test]
    fn test_ops_unary_and_binary_operators() {
        use super::ops::{eval_float_binary, eval_int_binary, eval_long_binary, eval_unary};
        use crate::expr::{BinaryOp, UnaryOp};

        assert_eq!(
            eval_unary(UnaryOp::Pos, &TaggedValue::Int(3)).expect("+i"),
            TaggedValue::Int(3)
        );
        assert_eq!(
            eval_unary(UnaryOp::Pos, &TaggedValue::Long(4)).expect("+l"),
            TaggedValue::Long(4)
        );
        assert_eq!(
            eval_unary(UnaryOp::Pos, &TaggedValue::Float(1.5)).expect("+f"),
            TaggedValue::Float(1.5)
        );
        assert_eq!(
            eval_unary(UnaryOp::Pos, &TaggedValue::Double(2.5)).expect("+d"),
            TaggedValue::Double(2.5)
        );
        assert_eq!(
            eval_unary(UnaryOp::Neg, &TaggedValue::Float(1.5)).expect("-f"),
            TaggedValue::Float(-1.5)
        );

        assert_eq!(
            eval_int_binary(BinaryOp::Sub, 5, 2).expect("sub"),
            TaggedValue::Int(3)
        );
        assert_eq!(
            eval_int_binary(BinaryOp::Lt, 1, 2).expect("lt"),
            TaggedValue::Boolean(true)
        );
        assert_eq!(
            eval_int_binary(BinaryOp::Gt, 3, 2).expect("gt"),
            TaggedValue::Boolean(true)
        );
        assert_eq!(
            eval_int_binary(BinaryOp::Ge, 2, 2).expect("ge"),
            TaggedValue::Boolean(true)
        );
        assert_eq!(
            eval_int_binary(BinaryOp::Ne, 1, 2).expect("ne"),
            TaggedValue::Boolean(true)
        );
        assert!(eval_int_binary(BinaryOp::And, 1, 2).is_err());
        assert!(eval_int_binary(BinaryOp::Or, 1, 2).is_err());

        assert_eq!(
            eval_long_binary(BinaryOp::Lt, 1, 2).expect("lt"),
            TaggedValue::Boolean(true)
        );
        assert_eq!(
            eval_long_binary(BinaryOp::Le, 2, 2).expect("le"),
            TaggedValue::Boolean(true)
        );
        assert_eq!(
            eval_long_binary(BinaryOp::Gt, 3, 2).expect("gt"),
            TaggedValue::Boolean(true)
        );
        assert_eq!(
            eval_long_binary(BinaryOp::Ne, 1, 2).expect("ne"),
            TaggedValue::Boolean(true)
        );
        assert!(eval_long_binary(BinaryOp::And, 1, 2).is_err());
        assert!(eval_long_binary(BinaryOp::Or, 1, 2).is_err());

        assert!(eval_float_binary(BinaryOp::BitOr, 1.0f64, 2.0, TaggedValue::Double).is_err());
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[expect(clippy::expect_used, reason = "test mock helpers")]
pub(crate) mod test_mock {
    use super::*;
    use crate::protocol::{
        CommandPacket, CommandSet, CompositeEvent, ErrorCode, Event, IdSizes, Location, Packet,
        PacketReader, PacketWriter, ReplyPacket, SuspendPolicy, Tag, TaggedObjectId,
    };
    use crate::transport::{InMemoryTransport, Transport, TransportWriter};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    pub(crate) type SharedWriter = Arc<Mutex<Box<dyn TransportWriter>>>;

    pub(crate) fn start_mock_client<F>(mut handler: F) -> (JdwpClient, SharedWriter)
    where
        F: FnMut(u8, u8, &[u8]) -> std::result::Result<Vec<u8>, ErrorCode> + Send + 'static,
    {
        let (client_end, server_end) = InMemoryTransport::pair();
        let (mut srv_r, srv_w) = Box::new(server_end).split().expect("split");
        let srv_w: SharedWriter = Arc::new(Mutex::new(srv_w));
        let reply_w = Arc::clone(&srv_w);
        std::thread::spawn(move || {
            while let Ok(Packet::Command(cmd)) = srv_r.read_packet() {
                let reply = match handler(cmd.command_set, cmd.command, &cmd.data) {
                    Ok(data) => ReplyPacket::ok(cmd.id, data),
                    Err(code) => ReplyPacket::err(cmd.id, code),
                };
                let mut guard = reply_w.lock().expect("lock");
                let _ = guard.write_packet(&Packet::Reply(reply));
            }
        });
        let client =
            JdwpClient::from_transport(Box::new(client_end), IdSizes::default()).expect("client");
        (client, srv_w)
    }

    pub(crate) fn push_event(srv_w: &SharedWriter, composite: &CompositeEvent) {
        let mut w = PacketWriter::new(IdSizes::default());
        w.write_composite_event(composite).expect("encode event");
        srv_w
            .lock()
            .expect("lock")
            .write_packet(&Packet::Command(CommandPacket::new(
                9000,
                CommandSet::Event,
                100,
                w.into_bytes(),
            )))
            .expect("write event");
    }

    pub(crate) fn write_str(s: &str) -> Vec<u8> {
        let mut w = PacketWriter::new(IdSizes::default());
        w.write_string(s).expect("str");
        w.into_bytes()
    }

    pub(crate) fn write_i32(v: i32) -> Vec<u8> {
        v.to_be_bytes().to_vec()
    }

    pub(crate) fn write_u64(v: u64) -> Vec<u8> {
        v.to_be_bytes().to_vec()
    }

    pub(crate) fn read_u64(data: &[u8]) -> u64 {
        let mut r = PacketReader::new(data, IdSizes::default());
        r.read_u64().expect("u64")
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies state getters, caches, and fallback JDWP queries together"
    )]
    fn test_session_state_caches_and_fallbacks() {
        let (client, _w) = start_mock_client(|cs, cmd, data| {
            let mut w = PacketWriter::new(IdSizes::default());
            match (cs, cmd) {
                (1, 4) => {
                    // AllThreads: return [10]
                    w.write_i32(1);
                    w.write_object_id(10).expect("tid");
                    Ok(w.into_bytes())
                }
                (11, 7) => Ok(write_i32(0)), // FrameCount = 0
                (11, 6) => {
                    // ThreadFrames: empty for tid 10, 1 frame for tid 11
                    let tid = read_u64(data);
                    if tid == 11 {
                        w.write_i32(1);
                        w.write_frame_id(50).expect("fid");
                        w.write_location(Location {
                            type_tag: TypeTag::Class,
                            class_id: 100,
                            method_id: 200,
                            index: 0,
                        })
                        .expect("loc");
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                // (2, 14 | 15) intentionally fall through to NotImplemented to test fallback
                (2, 5) => {
                    w.write_i32(1);
                    w.write_method_id(200).expect("mid");
                    w.write_string("m").expect("name");
                    w.write_string("()V").expect("sig");
                    w.write_u32(0);
                    Ok(w.into_bytes())
                }
                (2, 4) => {
                    let cid = read_u64(data);
                    w.write_i32(1);
                    w.write_field_id(cid + 1).expect("fid");
                    w.write_string(&format!("f{cid}")).expect("name");
                    w.write_string("I").expect("sig");
                    w.write_u32(0);
                    Ok(w.into_bytes())
                }
                (3, 1) => Ok(write_u64(0)), // Superclass = 0
                (2, 10) => {
                    // Interfaces: class 100 -> [101, 102]; 101 -> [102]; 102 -> [] (diamond!)
                    let cid = read_u64(data);
                    let ifaces: &[u64] = match cid {
                        100 => &[101, 102],
                        101 => &[102],
                        _ => &[],
                    };
                    w.write_count(ifaces.len()).expect("cnt");
                    for &id in ifaces {
                        w.write_reference_type_id(id).expect("iface");
                    }
                    Ok(w.into_bytes())
                }
                (6, 5) => Err(ErrorCode::AbsentInformation), // VarTableWithGeneric fails
                (6, 2) => {
                    // VarTable succeeds for mid 200, fails for mid 201
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let _cid = r.read_reference_type_id().expect("cid");
                    let mid = r.read_method_id().expect("mid");
                    if mid == 200 {
                        w.write_i32(0);
                        w.write_i32(0);
                        Ok(w.into_bytes())
                    } else {
                        Err(ErrorCode::AbsentInformation)
                    }
                }
                _ => Err(ErrorCode::NotImplemented),
            }
        });

        let mut session = DebugSession::new(client);
        assert!(session.watchpoints().is_empty());
        assert!(session.exception_catches().is_empty());
        assert!(!session.is_vm_started());
        session.set_source_paths(vec![PathBuf::from("/tmp")]);
        assert_eq!(session.source_paths(), &[PathBuf::from("/tmp")]);
        session.set_current_thread_group(Some(42));
        assert_eq!(session.current_thread_group(), Some(42));

        // require_current_thread picks first from vm_all_threads
        assert_eq!(session.require_current_thread().expect("tid"), 10);
        assert!(session.frame_up(1).is_err()); // 0 frames
        assert!(session.current_frame().is_err()); // empty frames

        // Frame index >= frames.len() falls back to first frame
        session.set_current_thread(11);
        session.current_frame_index = 5;
        let (_, frame) = session.current_frame().expect("fallback frame");
        assert_eq!(frame.frame_id, 50);

        // Fallbacks for methods, fields (with diamond interface), variable_table
        assert_eq!(session.methods_for_class(100).expect("methods").len(), 1);
        assert_eq!(session.all_fields_for_class(100).expect("fields").len(), 3);
        assert!(session.variable_table(100, 200).is_some());
        assert!(session.variable_table(100, 201).is_none());

        // Empty vm_all_threads -> NotFound
        let (empty_client, _w2) = start_mock_client(|cs, cmd, _| match (cs, cmd) {
            (1, 4) => Ok(write_i32(0)),
            _ => Err(ErrorCode::NotImplemented),
        });
        let mut empty_session = DebugSession::new(empty_client);
        assert!(empty_session.require_current_thread().is_err());

        // Non-JDWP error (Disconnected) propagates from methods_for_class & fields_for_class
        let (disc_end, peer_end) = InMemoryTransport::pair();
        drop(peer_end);
        let disc_client =
            JdwpClient::from_transport(Box::new(disc_end), IdSizes::default()).expect("disc");
        let mut disc_session = DebugSession::new(disc_client);
        assert!(disc_session.methods_for_class(1).is_err());
        assert!(disc_session.fields_for_class(1).is_err());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "single cohesive mock server exercises all eval error and fallback branches"
    )]
    fn test_session_eval_edge_cases() {
        let static_mode = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let static_mode_srv = Arc::clone(&static_mode);
        let (client, _w) = start_mock_client(move |cs, cmd, data| {
            let mut w = PacketWriter::new(IdSizes::default());
            match (cs, cmd) {
                (1, 2) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let sig = r.read_string().expect("sig");
                    if sig == "LApp;" || sig == "Ljava/lang/Helper;" || sig == "Lcom/ex/App;" {
                        w.write_i32(1);
                        w.write_u8(TypeTag::Class.as_u8());
                        w.write_reference_type_id(if sig == "Ljava/lang/Helper;" {
                            200
                        } else {
                            100
                        })
                        .expect("cid");
                        w.write_u32(ClassStatus::PREPARED);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (1, 11) => Ok(write_u64(900)), // CreateString
                (2, 1) => {
                    let cid = read_u64(data);
                    match cid {
                        100 => Ok(write_str("LApp;")),
                        200 => Ok(write_str("Ljava/lang/Helper;")),
                        300 => Ok(write_str("LNotAnArray;")),
                        301 => Ok(write_str("[?")),
                        302 => Ok(write_str("[I")),
                        _ => Err(ErrorCode::InvalidObject),
                    }
                }
                (2, 14) => {
                    let cid = read_u64(data);
                    if cid == 100 {
                        w.write_i32(3);
                        // static field `sval`
                        w.write_field_id(1).expect("f1");
                        w.write_string("sval").expect("n");
                        w.write_string("I").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0x0008);
                        // instance field `emptyVal`
                        w.write_field_id(2).expect("f2");
                        w.write_string("emptyVal").expect("n");
                        w.write_string("I").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                        // instance field `badTag`
                        w.write_field_id(3).expect("f3");
                        w.write_string("badTag").expect("n");
                        w.write_string("?").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 15) => {
                    let cid = read_u64(data);
                    if cid == 100 {
                        w.write_i32(2);
                        // non-static method `inst`
                        w.write_method_id(1).expect("m1");
                        w.write_string("inst").expect("n");
                        w.write_string("()I").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                        // static method `boom`
                        w.write_method_id(2).expect("m2");
                        w.write_string("boom").expect("n");
                        w.write_string("()I").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0x0008);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 10) => {
                    // Interfaces: 100 -> [100] (self-cycle to hit visited check!)
                    let cid = read_u64(data);
                    if cid == 100 {
                        w.write_i32(1);
                        w.write_reference_type_id(100).expect("cycle");
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (3, 1) => Ok(write_u64(0)),
                (3, 2) => Ok(Vec::new()), // ClassType.SetValues
                (3, 3) => {
                    // ClassType.InvokeMethod: return exception obj 888 (whose ref type fails)
                    w.write_tagged_value(&TaggedValue::Void).expect("v");
                    w.write_tagged_object_id(TaggedObjectId {
                        tag: Tag::Object,
                        object_id: 888,
                    })
                    .expect("exc");
                    Ok(w.into_bytes())
                }
                (6, 5) => {
                    // Local variables: nullArr, emptyArr, badSigArr, badElemArr, intArr, num, nullObj, badStr, chSurr
                    let vars = [
                        (0, "nullArr", "[I"),
                        (1, "emptyArr", "[I"),
                        (2, "badSigArr", "[I"),
                        (3, "badElemArr", "[I"),
                        (4, "intArr", "[I"),
                        (5, "num", "I"),
                        (6, "nullObj", "Ljava/lang/Object;"),
                        (7, "badStr", "Ljava/lang/String;"),
                        (8, "chSurr", "C"),
                        (9, "emptyLocal", "I"),
                    ];
                    w.write_i32(0);
                    w.write_count(vars.len()).expect("cnt");
                    for (slot, name, sig) in vars {
                        w.write_u64(0);
                        w.write_string(name).expect("n");
                        w.write_string(sig).expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(100);
                        w.write_i32(slot);
                    }
                    Ok(w.into_bytes())
                }
                (9, 1) => {
                    let oid = read_u64(data);
                    match oid {
                        500 => {
                            w.write_u8(TypeTag::Class.as_u8());
                            w.write_reference_type_id(100).expect("c");
                            Ok(w.into_bytes())
                        }
                        502 => {
                            w.write_u8(TypeTag::Array.as_u8());
                            w.write_reference_type_id(300).expect("bad sig");
                            Ok(w.into_bytes())
                        }
                        503 => {
                            w.write_u8(TypeTag::Array.as_u8());
                            w.write_reference_type_id(301).expect("bad elem");
                            Ok(w.into_bytes())
                        }
                        504 => {
                            w.write_u8(TypeTag::Array.as_u8());
                            w.write_reference_type_id(302).expect("int arr");
                            Ok(w.into_bytes())
                        }
                        _ => Err(ErrorCode::InvalidObject),
                    }
                }
                (9, 2) => Ok(write_i32(0)), // ObjectReference.GetValues returns empty
                (10, 1) => Err(ErrorCode::InvalidObject), // StringReference.Value fails
                (11, 6) => {
                    w.write_i32(1);
                    w.write_frame_id(1).expect("f");
                    w.write_location(Location {
                        type_tag: TypeTag::Class,
                        class_id: 100,
                        method_id: 1,
                        index: 5,
                    })
                    .expect("loc");
                    Ok(w.into_bytes())
                }
                (13, 2) => {
                    // ArrayReference.GetValues returns 0 elements
                    w.write_u8(Tag::Int.as_u8());
                    w.write_i32(0);
                    Ok(w.into_bytes())
                }
                (16, 1) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let _tid = r.read_object_id().expect("t");
                    let _fid = r.read_frame_id().expect("f");
                    let _cnt = r.read_count().expect("c");
                    let slot = r.read_i32().expect("s");
                    if slot == 9 {
                        return Ok(write_i32(0)); // empty stack_frame_get_values
                    }
                    let val = match slot {
                        0 => TaggedValue::Array(0),
                        1 => TaggedValue::Array(501),
                        2 => TaggedValue::Array(502),
                        3 => TaggedValue::Array(503),
                        4 => TaggedValue::Array(504),
                        5 => TaggedValue::Int(7),
                        6 => TaggedValue::Object(0),
                        7 => TaggedValue::String(777),
                        _ => TaggedValue::Char(0xD800),
                    };
                    w.write_i32(1);
                    w.write_tagged_value(&val).expect("val");
                    Ok(w.into_bytes())
                }
                (16, 3) => {
                    let oid = if static_mode_srv.load(Ordering::Relaxed) {
                        0
                    } else {
                        500
                    };
                    w.write_tagged_object_id(TaggedObjectId {
                        tag: Tag::Object,
                        object_id: oid,
                    })
                    .expect("this");
                    Ok(w.into_bytes())
                }
                _ => Err(ErrorCode::NotImplemented),
            }
        });

        let mut session = DebugSession::new(client);
        session.set_current_thread(1);

        // Operators & concat edge cases
        assert_eq!(
            session.eval("true == false").expect("bool =="),
            TaggedValue::Boolean(false)
        );
        assert!(session.eval("true < false").is_err());
        assert_eq!(
            session.eval("null != null").expect("ref !="),
            TaggedValue::Boolean(false)
        );
        assert_eq!(session.eval("1 + 2L").expect("i+l"), TaggedValue::Long(3));
        assert!(matches!(
            session.eval("badStr + 'A'"),
            Ok(TaggedValue::String(900))
        ));
        assert!(matches!(
            session.eval("badStr + chSurr"),
            Ok(TaggedValue::String(900))
        ));

        // Static mode: `this` fails, static field assignment via bare ident succeeds!
        static_mode.store(true, Ordering::Relaxed);
        assert!(session.eval("this").is_err());
        assert_eq!(
            session.set_expression("sval = 42").expect("set static"),
            TaggedValue::Int(42)
        );
        static_mode.store(false, Ordering::Relaxed);

        // Eval error paths
        for expr in [
            "emptyArr[0]",
            "emptyLocal",
            "nullArr.length",
            "num.foo",
            "nullObj.foo",
            "this.emptyVal",
            "this.noField",
            "App.noStatic",
            "NoSuchClass.x",
            "com.ex.App.noStatic",
            "(1).foo",
            "noMethod(1)",
            "num.foo()",
            "App.inst()",
            "NoSuchClass.foo()",
            "(1).foo()",
            "App.boom()",
            "new NoSuchClass()",
            "new Helper()",
            "new App(1, 2)",
        ] {
            assert!(session.eval(expr).is_err(), "expected err for eval({expr})");
        }

        // Assignment error paths
        for assign in [
            "num = true",
            "noSuchVar = 1",
            "num.x = 1",
            "nullObj.x = 1",
            "this.noField = 1",
            "this.badTag = 1",
            "App.noStatic = 1",
            "NoSuchClass.x = 1",
            "nullArr[0] = 1",
            "num[0] = 1",
            "badSigArr[0] = 1",
            "badElemArr[0] = 1",
            "intArr[0] = true",
        ] {
            assert!(
                session.set_expression(assign).is_err(),
                "expected err for set({assign})"
            );
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises all formatting, source resolution, locals, and dump fallbacks"
    )]
    fn test_session_format_exhaustive() {
        let dir = tempfile::TempDir::new().expect("dir");
        let flat_file = dir.path().join("Flat.java");
        std::fs::write(&flat_file, "line1\nline2\nline3\n").expect("write flat");
        let direct_file = dir.path().join("Direct.java");
        std::fs::write(&direct_file, "d1\nd2\n").expect("write direct");
        let direct_srv = direct_file.to_string_lossy().into_owned();

        let (client, _w) = start_mock_client(move |cs, cmd, data| {
            let mut w = PacketWriter::new(IdSizes::default());
            match (cs, cmd) {
                (2, 1) => {
                    let cid = read_u64(data);
                    match cid {
                        10 => Ok(write_str("Lcom/example/Flat;")),
                        11 => Ok(write_str("LDirect;")),
                        12 => Ok(write_str("LMissing;")),
                        13 => Ok(write_str("LWeirdArr;")),
                        14 => Ok(write_str("LObj;")),
                        _ => Err(ErrorCode::InvalidObject),
                    }
                }
                (2, 7) => {
                    let cid = read_u64(data);
                    match cid {
                        10 => Ok(write_str("Flat.java")),
                        11 => Ok(write_str(&direct_srv)),
                        12 => Ok(write_str("DoesNotExist.java")),
                        _ => Err(ErrorCode::AbsentInformation),
                    }
                }
                (2, 14) => {
                    let cid = read_u64(data);
                    if cid == 14 {
                        w.write_i32(1);
                        w.write_field_id(1).expect("f1");
                        w.write_string("unavail").expect("n");
                        w.write_string("I").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                        Ok(w.into_bytes())
                    } else {
                        Err(ErrorCode::InvalidObject)
                    }
                }
                (2, 15 | 4 | 5 | 10) | (9, 2) | (10, 1) => Err(ErrorCode::InvalidObject),
                (3, 1) => Ok(write_u64(0)),
                (6, 1) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let cid = r.read_reference_type_id().expect("cid");
                    if cid == 20 {
                        w.write_i64(0);
                        w.write_i64(10);
                        w.write_i32(1);
                        w.write_i64(0);
                        w.write_i32(7);
                        Ok(w.into_bytes())
                    } else {
                        Err(ErrorCode::AbsentInformation)
                    }
                }
                (6, 5 | 2) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let cid = r.read_reference_type_id().expect("cid");
                    if cid == 10 {
                        // Variable table with no live slots (only `this`)
                        w.write_i32(1);
                        w.write_i32(1);
                        w.write_u64(0);
                        w.write_string("this").expect("n");
                        w.write_string("LFlat;").expect("s");
                        if cmd == 5 {
                            w.write_string("").expect("g");
                        }
                        w.write_u32(10);
                        w.write_i32(0);
                        Ok(w.into_bytes())
                    } else {
                        Err(ErrorCode::AbsentInformation)
                    }
                }
                (9, 1) => {
                    let oid = read_u64(data);
                    match oid {
                        601 => {
                            w.write_u8(TypeTag::Array.as_u8());
                            w.write_reference_type_id(13).expect("c");
                            Ok(w.into_bytes())
                        }
                        602 => {
                            w.write_u8(TypeTag::Class.as_u8());
                            w.write_reference_type_id(14).expect("c");
                            Ok(w.into_bytes())
                        }
                        _ => Err(ErrorCode::InvalidObject),
                    }
                }
                (11, 1) => Err(ErrorCode::InvalidThread),
                (11, 6) => {
                    let tid = read_u64(data);
                    w.write_i32(1);
                    w.write_frame_id(1).expect("f");
                    w.write_location(Location {
                        type_tag: TypeTag::Class,
                        class_id: tid,
                        method_id: 99,
                        index: 0,
                    })
                    .expect("loc");
                    Ok(w.into_bytes())
                }
                (13, 1) => Ok(write_i32(0)), // empty array length
                _ => Err(ErrorCode::NotImplemented),
            }
        });

        let mut session = DebugSession::new(client);
        let loc_unknown = Location {
            type_tag: TypeTag::Class,
            class_id: 99,
            method_id: 88,
            index: 4,
        };
        assert!(
            session
                .format_location_event(loc_unknown)
                .contains("class#99.method#88()")
        );

        // format_stack_frame: all 4 (source_file, line) branches
        assert!(
            session
                .format_stack_frame(0, loc_unknown, false)
                .contains("(native method)")
        );
        let loc_line_only = Location {
            type_tag: TypeTag::Class,
            class_id: 20,
            method_id: 1,
            index: 0,
        };
        assert!(
            session
                .format_stack_frame(0, loc_line_only, true)
                .contains("(line:7)")
        );
        let loc_file_only = Location {
            type_tag: TypeTag::Class,
            class_id: 10,
            method_id: 1,
            index: 0,
        };
        assert!(
            session
                .format_stack_frame(0, loc_file_only, false)
                .contains("(Flat.java)")
        );

        // format_event variants
        let dummy_obj = TaggedObjectId {
            tag: Tag::Object,
            object_id: 55,
        };
        for ev in [
            Event::VmStart {
                request_id: 0,
                thread: 1,
            },
            Event::VmDeath { request_id: 0 },
            Event::MethodEntry {
                request_id: 1,
                thread: 1,
                location: loc_unknown,
            },
            Event::MethodExit {
                request_id: 1,
                thread: 1,
                location: loc_unknown,
            },
            Event::Exception {
                request_id: 1,
                thread: 1,
                location: loc_unknown,
                exception: dummy_obj,
                catch_location: Location {
                    type_tag: TypeTag::Class,
                    class_id: 0,
                    method_id: 0,
                    index: 0,
                },
            },
            Event::FieldAccess {
                request_id: 1,
                thread: 1,
                location: loc_unknown,
                ref_type_tag: TypeTag::Class,
                type_id: 99,
                field_id: 77,
                object: dummy_obj,
            },
            Event::ThreadStart {
                request_id: 1,
                thread: 1,
            },
            Event::ThreadDeath {
                request_id: 1,
                thread: 1,
            },
            Event::ClassPrepare {
                request_id: 1,
                thread: 1,
                ref_type_tag: TypeTag::Class,
                type_id: 10,
                signature: "LFoo;".to_string(),
                status: ClassStatus(0),
            },
            Event::ClassUnload {
                request_id: 1,
                signature: "LFoo;".to_string(),
            },
            Event::MonitorWait {
                request_id: 1,
                thread: 1,
                object: dummy_obj,
                location: loc_unknown,
                timeout: 10,
            },
        ] {
            assert_ne!(session.format_event(&ev), "");
        }

        // locals: empty live slots (cid=10) and absent var table (cid=12)
        session.set_current_thread(10);
        assert_eq!(session.locals().expect("empty locals"), Vec::new());
        session.set_current_thread(12);
        assert!(session.locals().is_err());

        // list_source: no line info, flat fallback in sourcepath, direct path, not found
        session.set_current_thread(10);
        assert!(session.list_source(None, 1).is_err());
        session.set_source_paths(vec![dir.path().to_path_buf()]);
        assert!(
            session
                .list_source(Some(2), 1)
                .expect("flat")
                .contains("line2")
        );
        session.set_source_paths(Vec::new());
        session.set_current_thread(11);
        assert!(
            session
                .list_source(Some(1), 1)
                .expect("direct")
                .contains("d1")
        );
        session.set_current_thread(12);
        assert!(session.list_source(Some(1), 1).is_err());

        // format_value & dump_value edge cases
        assert_eq!(
            session.format_value(&TaggedValue::Char(0xD800)),
            "'\\ud800'"
        );
        assert_eq!(session.format_value(&TaggedValue::String(0)), "null");
        assert!(
            session
                .format_value(&TaggedValue::String(55))
                .contains("java.lang.String")
        );
        assert_eq!(session.format_value(&TaggedValue::Array(0)), "null");
        assert!(
            session
                .format_value(&TaggedValue::Array(55))
                .contains("array")
        );
        assert!(
            session
                .format_value(&TaggedValue::Array(601))
                .contains("WeirdArr")
        );
        assert_eq!(session.format_value(&TaggedValue::Object(0)), "null");
        assert!(
            session
                .format_value(&TaggedValue::Object(55))
                .contains("java.lang.Object")
        );

        assert_eq!(
            session
                .dump_value(&TaggedValue::Array(601))
                .expect("empty arr"),
            "{  }"
        );
        assert!(
            session
                .dump_value(&TaggedValue::Object(602))
                .expect("unavail")
                .contains("<unavailable>")
        );
        assert_eq!(
            session.dump_value(&TaggedValue::Int(42)).expect("prim"),
            "42"
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "tests all deferred resolution, event processing, wait_for_stop, and drain paths"
    )]
    fn test_session_events_and_requests_exhaustive() {
        let next_req = Arc::new(AtomicI32::new(10));
        let fail_second_watch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_exit_with_ret = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let nr_srv = Arc::clone(&next_req);
        let fsw_srv = Arc::clone(&fail_second_watch);
        let fer_srv = Arc::clone(&fail_exit_with_ret);

        let (client, srv_w) = start_mock_client(move |cs, cmd, data| {
            let mut w = PacketWriter::new(IdSizes::default());
            match (cs, cmd) {
                (1, 2) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let sig = r.read_string().expect("sig");
                    if sig == "LLoaded;" || sig == "Ljava/lang/Loaded;" {
                        w.write_i32(1);
                        w.write_u8(TypeTag::Class.as_u8());
                        w.write_reference_type_id(50).expect("c");
                        w.write_u32(ClassStatus::PREPARED);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (1, 9) | (15, 2 | 3) => Ok(Vec::new()), // VM Resume / EventRequest.Clear*
                (2, 1) => Ok(write_str("Ljava/lang/Loaded;")),
                (2, 15) => {
                    let cid = read_u64(data);
                    if cid == 50 {
                        w.write_i32(3);
                        // normal method `ok`
                        w.write_method_id(1).expect("m1");
                        w.write_string("ok").expect("n");
                        w.write_string("(I)V").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                        // varargs method with non-array param (edge case line 557)
                        w.write_method_id(2).expect("m2");
                        w.write_string("badVarargs").expect("n");
                        w.write_string("(I)V").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0x0080);
                        // method with invalid signature (edge case line 540)
                        w.write_method_id(3).expect("m3");
                        w.write_string("badSig").expect("n");
                        w.write_string("invalid").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 14) => {
                    let cid = read_u64(data);
                    if cid == 50 {
                        w.write_i32(1);
                        w.write_field_id(7).expect("f");
                        w.write_string("count").expect("n");
                        w.write_string("I").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 10) => Ok(write_i32(0)),
                (3, 1) => Ok(write_u64(0)),
                (6, 1) => {
                    w.write_i64(0);
                    w.write_i64(10);
                    w.write_i32(1);
                    w.write_i64(0);
                    w.write_i32(10);
                    Ok(w.into_bytes())
                }
                (11, 1) => Ok(write_str("worker")),
                (11, 6) => {
                    w.write_i32(1);
                    w.write_frame_id(1).expect("f");
                    w.write_location(Location {
                        type_tag: TypeTag::Class,
                        class_id: 50,
                        method_id: 1,
                        index: 0,
                    })
                    .expect("loc");
                    Ok(w.into_bytes())
                }
                (15, 1) => {
                    let kind = data.first().copied().unwrap_or(0);
                    if kind == EventKind::FieldModification.as_u8()
                        && fsw_srv.load(Ordering::Relaxed)
                    {
                        return Err(ErrorCode::NotImplemented);
                    }
                    if kind == EventKind::MethodExitWithReturnValue.as_u8()
                        && fer_srv.load(Ordering::Relaxed)
                    {
                        return Err(ErrorCode::NotImplemented);
                    }
                    Ok(write_i32(nr_srv.fetch_add(1, Ordering::Relaxed)))
                }
                _ => Err(ErrorCode::NotImplemented),
            }
        });

        let mut session = DebugSession::new(client);
        session.set_current_thread(1);

        // Requests edge cases: thread-filtered bp, missing line/method, bad varargs/sig, clear deferred & missing
        let status = session
            .set_breakpoint(
                BreakpointTarget::Line {
                    class_name: "Loaded".to_string(),
                    line: 10,
                },
                BreakpointOptions {
                    suspend_policy: SuspendPolicy::All,
                    thread_id: Some(1),
                },
            )
            .expect("bp with thread");
        assert_eq!(status, RequestStatus::Active);
        assert!(session.set_breakpoint_at_line("Loaded", 999).is_err());
        assert!(
            session
                .set_breakpoint_in_method("Loaded", "missing", None)
                .is_err()
        );
        assert!(
            session
                .set_breakpoint_in_method("Loaded", "badVarargs", Some(vec!["int...".to_string()]))
                .is_err()
        );
        assert!(
            session
                .set_breakpoint_in_method("Loaded", "badSig", Some(vec!["int".to_string()]))
                .is_err()
        );
        assert!(
            session
                .clear_breakpoint(&BreakpointTarget::Line {
                    class_name: "Nope".to_string(),
                    line: 1,
                })
                .is_err()
        );

        let def_bp = BreakpointTarget::Line {
            class_name: "Later".to_string(),
            line: 5,
        };
        assert_eq!(
            session
                .set_breakpoint(
                    def_bp.clone(),
                    BreakpointOptions {
                        suspend_policy: SuspendPolicy::All,
                        thread_id: Some(1),
                    },
                )
                .expect("defer bp"),
            RequestStatus::Deferred
        );
        session
            .clear_breakpoint(&def_bp)
            .expect("clear deferred bp");
        assert_eq!(
            session.set_breakpoint_at_line("Later2", 5).expect("defer2"),
            RequestStatus::Deferred
        );
        session.clear_all_breakpoints().expect("clear all");

        // Watchpoint errors, rollback, deferred clear, partial clear
        assert!(
            session
                .set_watchpoint("Loaded", "missing", WatchKind::Access)
                .is_err()
        );
        fail_second_watch.store(true, Ordering::Relaxed);
        assert!(
            session
                .set_watchpoint("Loaded", "count", WatchKind::All)
                .is_err()
        );
        fail_second_watch.store(false, Ordering::Relaxed);
        assert!(
            session
                .clear_watchpoint("Loaded", "count", WatchKind::All)
                .is_err()
        );
        assert_eq!(
            session
                .set_watchpoint("Loaded", "count", WatchKind::Access)
                .expect("wp access"),
            RequestStatus::Active
        );
        session
            .clear_watchpoint("Loaded", "count", WatchKind::All)
            .expect("clear all on access");
        assert_eq!(
            session
                .set_watchpoint("LaterWp", "f", WatchKind::Access)
                .expect("def wp"),
            RequestStatus::Deferred
        );
        session
            .clear_watchpoint("LaterWp", "f", WatchKind::Access)
            .expect("clear def wp");

        // Catch wildcard, deferred ignore, missing ignore
        assert_eq!(
            session.catch_exception("*", true, true).expect("star"),
            RequestStatus::Active
        );
        assert_eq!(
            session
                .catch_exception("LaterEx", true, false)
                .expect("def ex"),
            RequestStatus::Deferred
        );
        session.ignore_exception("LaterEx").expect("ignore def");
        assert!(session.ignore_exception("NopeEx").is_err());

        // Trace methods with thread + fallback to MethodExit
        session
            .trace_methods(SuspendPolicy::All, Some(1), false)
            .expect("trace");
        session.untrace_methods();

        // Step twice (clears previous pending step) with current class matching default exclude `java.*`
        session
            .step(crate::StepSize::Line, crate::StepDepth::Into)
            .expect("step1");
        session
            .step(crate::StepSize::Line, crate::StepDepth::Over)
            .expect("step2");

        // Events: VmStart thread=0, non-internal ClassPrepare (unmatched & matched), SingleStep,
        // Breakpoint SuspendPolicy::None, ThreadStart, deferred bp/wp/ex failures & successes
        let loc = Location {
            type_tag: TypeTag::Class,
            class_id: 50,
            method_id: 1,
            index: 0,
        };
        let p0 = session.process_composite_event(&CompositeEvent {
            suspend_policy: SuspendPolicy::All,
            events: vec![Event::VmStart {
                request_id: 0,
                thread: 0,
            }],
        });
        assert!(p0.stopped);
        let p_step = session.process_composite_event(&CompositeEvent {
            suspend_policy: SuspendPolicy::All,
            events: vec![Event::SingleStep {
                request_id: 1,
                thread: 999,
                location: loc,
            }],
        });
        assert!(p_step.stopped);
        let p_bp_go = session.process_composite_event(&CompositeEvent {
            suspend_policy: SuspendPolicy::None,
            events: vec![
                Event::Breakpoint {
                    request_id: 1,
                    thread: 2,
                    location: loc,
                },
                Event::ThreadStart {
                    request_id: 1,
                    thread: 2,
                },
            ],
        });
        assert!(!p_bp_go.stopped);

        // Non-internal ClassPrepare with no match -> stopped
        let p_cp_ext = session.process_composite_event(&CompositeEvent {
            suspend_policy: SuspendPolicy::All,
            events: vec![Event::ClassPrepare {
                request_id: 9999,
                thread: 1,
                ref_type_tag: TypeTag::Class,
                type_id: 51,
                signature: "LUnmatched;".to_string(),
                status: ClassStatus::default(),
            }],
        });
        assert!(p_cp_ext.stopped);

        // Register deferred bp (with thread_id + bad line), deferred wp (bad field), deferred ex
        session
            .set_breakpoint(
                BreakpointTarget::Line {
                    class_name: "DefOk".to_string(),
                    line: 10,
                },
                BreakpointOptions {
                    suspend_policy: SuspendPolicy::All,
                    thread_id: Some(1),
                },
            )
            .expect("def bp ok");
        session
            .set_breakpoint_at_line("DefFail", 999)
            .expect("def bp fail");
        session
            .set_watchpoint("DefOk", "count", WatchKind::Access)
            .expect("def wp ok");
        session
            .set_watchpoint("DefFail", "noField", WatchKind::Access)
            .expect("def wp fail");
        session
            .catch_exception("DefOk", true, true)
            .expect("def ex ok");

        // Non-internal ClassPrepare matching DefOk resolves deferred bp (with thread_id) & ex
        let p_def_ok = session.process_composite_event(&CompositeEvent {
            suspend_policy: SuspendPolicy::All,
            events: vec![Event::ClassPrepare {
                request_id: 8888,
                thread: 1,
                ref_type_tag: TypeTag::Class,
                type_id: 50,
                signature: "LDefOk;".to_string(),
                status: ClassStatus::default(),
            }],
        });
        assert!(p_def_ok.auto_resume);

        // ClassPrepare matching DefFail hits unable-to-set bp & wp messages
        let p_def_fail = session.process_composite_event(&CompositeEvent {
            suspend_policy: SuspendPolicy::All,
            events: vec![Event::ClassPrepare {
                request_id: 8889,
                thread: 1,
                ref_type_tag: TypeTag::Class,
                type_id: 50,
                signature: "LDefFail;".to_string(),
                status: ClassStatus::default(),
            }],
        });
        assert!(
            p_def_fail
                .messages
                .iter()
                .any(|m| m.contains("Unable to set deferred breakpoint"))
        );
        assert!(
            p_def_fail
                .messages
                .iter()
                .any(|m| m.contains("Unable to set deferred watchpoint"))
        );

        // wait_for_stop: Duration::ZERO, short timeout None, non-stopping then stopping
        assert!(
            !session
                .wait_for_stop(Some(Duration::ZERO))
                .expect("zero")
                .stopped
        );
        assert!(
            !session
                .wait_for_stop(Some(Duration::from_millis(10)))
                .expect("timeout")
                .stopped
        );

        push_event(
            &srv_w,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::None,
                events: vec![Event::ThreadStart {
                    request_id: 1,
                    thread: 1,
                }],
            },
        );
        push_event(
            &srv_w,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::All,
                events: vec![Event::Breakpoint {
                    request_id: 1,
                    thread: 1,
                    location: loc,
                }],
            },
        );
        let waited = session
            .wait_for_stop(Some(Duration::from_secs(2)))
            .expect("wait");
        assert!(waited.stopped);
        assert_eq!(waited.location, Some(loc));

        // drain_pending_events: internal ClassPrepare (auto_resume) + Breakpoint + VmDeath
        let prep_id = session
            .breakpoints
            .iter()
            .find_map(|b| b.class_prepare_request_id)
            .unwrap_or(8888);
        push_event(
            &srv_w,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::All,
                events: vec![Event::ClassPrepare {
                    request_id: prep_id,
                    thread: 1,
                    ref_type_tag: TypeTag::Class,
                    type_id: 50,
                    signature: "LDefOk;".to_string(),
                    status: ClassStatus::default(),
                }],
            },
        );
        push_event(
            &srv_w,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::All,
                events: vec![Event::Breakpoint {
                    request_id: 1,
                    thread: 1,
                    location: loc,
                }],
            },
        );
        push_event(
            &srv_w,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::None,
                events: vec![Event::VmDeath { request_id: 0 }],
            },
        );
        // Wait briefly for reader thread to enqueue all 3 events
        let mut drained = ProcessedEvents::default();
        for _ in 0..50 {
            let chunk = session.drain_pending_events();
            drained.messages.extend(chunk.messages);
            drained.stopped |= chunk.stopped;
            drained.vm_exited |= chunk.vm_exited;
            if drained.vm_exited {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(drained.vm_exited);
    }

    #[test]
    fn test_wait_for_stop_disconnect_and_protocol_error() {
        // Disconnect while waiting for stop
        let (client_end, server_end) = InMemoryTransport::pair();
        drop(server_end);
        let client =
            JdwpClient::from_transport(Box::new(client_end), IdSizes::default()).expect("client");
        let mut session = DebugSession::new(client);
        let res = session.wait_for_stop(None).expect("disconnect ok");
        assert!(res.vm_exited);
        assert!(res.messages.iter().any(|m| m.contains("disconnected")));

        // Malformed composite event payload -> Err(Protocol)
        let (client_end2, server_end2) = InMemoryTransport::pair();
        let (_r2, mut w2) = Box::new(server_end2).split().expect("split");
        w2.write_packet(&Packet::Command(CommandPacket::new(
            1,
            CommandSet::Event,
            100,
            vec![0xFF],
        )))
        .expect("send bad ev");
        let client2 =
            JdwpClient::from_transport(Box::new(client_end2), IdSizes::default()).expect("c2");
        let mut session2 = DebugSession::new(client2);
        assert!(matches!(
            session2.wait_for_stop(None),
            Err(Error::Protocol(_))
        ));
    }
}
