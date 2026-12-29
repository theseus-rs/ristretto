//! JDWP `EventRequest` registry, all 13 event modifiers, wildcard glob filtering, `HoldEvents`
//! queueing, and `Event.Composite` (64, 100) packet encoding.

use super::ids::IdRegistry;
use super::protocol::{
    CommandPacket, FLAGS_NONE, JdwpLocation, PacketReader, PacketWriter, command_set, error_code,
    event_kind, modifier_kind, suspend_policy, tag,
};
use crate::Result;
use crate::jvmti::{
    BreakpointKey, FieldWatchKey, JvmtiEventData, JvmtiManager, StepDepth, StepSize,
};
use dashmap::DashMap;
use parking_lot::Mutex;
use ristretto_classloader::{Class, Value};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

/// Parsed JDWP event modifier attached to an [`EventRequest`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EventModifier {
    /// Fire only after being matched `count` times (`Count = 1`).
    Count(i32),
    /// Conditional expression ID (`Conditional = 2`).
    Conditional(i32),
    /// Match only events occurring on `thread_object_id` (`ThreadOnly = 3`).
    ThreadOnly(u64),
    /// Match only events in `class_id` or its subclasses (`ClassOnly = 4`).
    ClassOnly(u64),
    /// Match classes whose dotted name matches glob `pattern` (`ClassMatch = 5`).
    ClassMatch(String),
    /// Exclude classes whose dotted name matches glob `pattern` (`ClassExclude = 6`).
    ClassExclude(String),
    /// Match only events at exact `location` (`LocationOnly = 7`).
    LocationOnly(JdwpLocation),
    /// Filter exception events by class (or 0 = any), `caught`, `uncaught` (`ExceptionOnly = 8`).
    ExceptionOnly {
        exception_or_null: u64,
        caught: bool,
        uncaught: bool,
    },
    /// Match only watchpoints on `(declaring, field_id)` (`FieldOnly = 9`).
    FieldOnly { declaring: u64, field_id: u64 },
    /// Single-step filter (`Step = 10`).
    Step {
        thread_object_id: u64,
        size: i32,
        depth: i32,
    },
    /// Match only events on receiver `instance_id` (`InstanceOnly = 11`).
    InstanceOnly(u64),
    /// Match classes whose `SourceFile` matches glob `pattern` (`SourceNameMatch = 12`).
    SourceNameMatch(String),
    /// Match only platform (non-virtual) threads (`PlatformThreadsOnly = 13`).
    PlatformThreadsOnly,
}

impl EventModifier {
    /// Parses a single JDWP event modifier from `reader`.
    ///
    /// # Errors
    /// Returns an error if the packet payload is truncated or contains an unknown modifier kind.
    pub(crate) fn read(reader: &mut PacketReader<'_>) -> Result<Self> {
        let kind = reader.read_u8()?;
        match kind {
            modifier_kind::COUNT => Ok(Self::Count(reader.read_i32()?)),
            modifier_kind::CONDITIONAL => Ok(Self::Conditional(reader.read_i32()?)),
            modifier_kind::THREAD_ONLY => Ok(Self::ThreadOnly(reader.read_id()?)),
            modifier_kind::CLASS_ONLY => Ok(Self::ClassOnly(reader.read_id()?)),
            modifier_kind::CLASS_MATCH => Ok(Self::ClassMatch(reader.read_string()?)),
            modifier_kind::CLASS_EXCLUDE => Ok(Self::ClassExclude(reader.read_string()?)),
            modifier_kind::LOCATION_ONLY => Ok(Self::LocationOnly(reader.read_location()?)),
            modifier_kind::EXCEPTION_ONLY => {
                let exception_or_null = reader.read_id()?;
                let caught = reader.read_bool()?;
                let uncaught = reader.read_bool()?;
                Ok(Self::ExceptionOnly {
                    exception_or_null,
                    caught,
                    uncaught,
                })
            }
            modifier_kind::FIELD_ONLY => {
                let declaring = reader.read_id()?;
                let field_id = reader.read_id()?;
                Ok(Self::FieldOnly {
                    declaring,
                    field_id,
                })
            }
            modifier_kind::STEP => {
                let thread_object_id = reader.read_id()?;
                let size = reader.read_i32()?;
                let depth = reader.read_i32()?;
                Ok(Self::Step {
                    thread_object_id,
                    size,
                    depth,
                })
            }
            modifier_kind::INSTANCE_ONLY => Ok(Self::InstanceOnly(reader.read_id()?)),
            modifier_kind::SOURCE_NAME_MATCH => Ok(Self::SourceNameMatch(reader.read_string()?)),
            modifier_kind::PLATFORM_THREADS_ONLY => Ok(Self::PlatformThreadsOnly),
            _ => Err(crate::Error::InternalError(format!(
                "Unsupported JDWP event modifier kind: {kind}"
            ))),
        }
    }
}

/// Active JDWP event request registered via `EventRequest.Set` (15, 1).
#[derive(Debug)]
pub(crate) struct EventRequest {
    /// Request identifier returned to the debugger.
    pub(crate) id: i32,
    /// JDWP `EventKind`.
    pub(crate) event_kind: u8,
    /// JDWP `SuspendPolicy`.
    pub(crate) suspend_policy: u8,
    /// Attached modifiers.
    pub(crate) modifiers: Vec<EventModifier>,
    /// Remaining hits for `Count` modifier (`None` if unconstrained).
    pub(crate) count_remaining: Option<AtomicI32>,
    /// Optional breakpoint key installed on [`JvmtiManager`] for cleanup on `Clear`.
    pub(crate) breakpoint_key: Option<BreakpointKey>,
    /// Optional field watchpoint key installed on [`JvmtiManager`] for cleanup on `Clear`.
    pub(crate) field_watch_key: Option<(bool, FieldWatchKey)>,
    /// Optional thread ID whose single-step state was armed by this request.
    pub(crate) step_thread_id: Option<u64>,
}

/// Manages active JDWP `EventRequest`s, event holding, and `Event.Composite` encoding.
#[derive(Debug)]
pub(crate) struct EventManager {
    next_request_id: AtomicI32,
    next_packet_id: AtomicU32,
    requests: DashMap<i32, Arc<EventRequest>>,
    hold_events: AtomicBool,
    held_packets: Mutex<Vec<Vec<u8>>>,
}

impl Default for EventManager {
    fn default() -> Self {
        Self::new()
    }
}

impl EventManager {
    /// Creates an empty [`EventManager`].
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            next_request_id: AtomicI32::new(1),
            next_packet_id: AtomicU32::new(1),
            requests: DashMap::new(),
            hold_events: AtomicBool::new(false),
            held_packets: Mutex::new(Vec::new()),
        }
    }

    /// Allocates the next target-initiated JDWP command packet ID.
    pub(crate) fn next_packet_id(&self) -> u32 {
        self.next_packet_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Registers a new `EventRequest` and returns its `request_id`.
    pub(crate) fn insert_request(
        &self,
        event_kind: u8,
        suspend_policy: u8,
        modifiers: Vec<EventModifier>,
        breakpoint_key: Option<BreakpointKey>,
        field_watch_key: Option<(bool, FieldWatchKey)>,
        step_thread_id: Option<u64>,
    ) -> std::result::Result<i32, u16> {
        let mut count_remaining = None;
        for modifier in &modifiers {
            if let EventModifier::Count(count) = modifier {
                if *count <= 0 {
                    return Err(error_code::INVALID_COUNT);
                }
                count_remaining = Some(AtomicI32::new(*count));
            }
        }
        let id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request = Arc::new(EventRequest {
            id,
            event_kind,
            suspend_policy,
            modifiers,
            count_remaining,
            breakpoint_key,
            field_watch_key,
            step_thread_id,
        });
        self.requests.insert(id, request);
        Ok(id)
    }

    /// Removes an `EventRequest` by ID and releases any associated breakpoint/watchpoint/step.
    pub(crate) fn clear_request(&self, request_id: i32, jvmti: &JvmtiManager) -> bool {
        let Some((_, req)) = self.requests.remove(&request_id) else {
            return false;
        };
        Self::cleanup_request(&req, jvmti);
        true
    }

    /// Releases all breakpoint requests owned by this debugger session.
    pub(crate) fn clear_all_breakpoints(&self, jvmti: &JvmtiManager) {
        let bp_ids: Vec<i32> = self
            .requests
            .iter()
            .filter(|entry| entry.value().event_kind == event_kind::BREAKPOINT)
            .map(|entry| *entry.key())
            .collect();
        for id in bp_ids {
            if let Some((_, req)) = self.requests.remove(&id) {
                Self::cleanup_request(&req, jvmti);
            }
        }
    }

    /// Clears every registered event request (used on `VirtualMachine.Dispose` / disconnect).
    pub(crate) fn clear_all(&self, jvmti: &JvmtiManager) {
        let ids: Vec<i32> = self.requests.iter().map(|entry| *entry.key()).collect();
        for id in ids {
            if let Some((_, req)) = self.requests.remove(&id) {
                Self::cleanup_request(&req, jvmti);
            }
        }
        self.hold_events.store(false, Ordering::Release);
        self.held_packets.lock().clear();
    }

    fn cleanup_request(req: &EventRequest, jvmti: &JvmtiManager) {
        if let Some(key) = &req.breakpoint_key {
            let _ = jvmti.clear_breakpoint(key);
        }
        if let Some((is_mod, key)) = &req.field_watch_key {
            if *is_mod {
                let _ = jvmti.clear_field_modification_watch(key);
            } else {
                let _ = jvmti.clear_field_access_watch(key);
            }
        }
        if let Some(tid) = req.step_thread_id {
            if let Some(ts) = jvmti.try_thread_state(tid) {
                ts.set_step_state(None);
            }
            jvmti.recompute_flags();
        }
    }

    /// Enables event holding (`VirtualMachine.HoldEvents`).
    pub(crate) fn hold_events(&self) {
        self.hold_events.store(true, Ordering::Release);
    }

    /// Releases event holding and returns all queued event packets (`VirtualMachine.ReleaseEvents`).
    pub(crate) fn release_events(&self) -> Vec<Vec<u8>> {
        self.hold_events.store(false, Ordering::Release);
        let mut held = self.held_packets.lock();
        std::mem::take(&mut *held)
    }

    /// Queues `packet` if `HoldEvents` is active, otherwise returns `Some(packet)` to send now.
    pub(crate) fn maybe_hold(&self, packet: Vec<u8>) -> Option<Vec<u8>> {
        if self.hold_events.load(Ordering::Acquire) {
            self.held_packets.lock().push(packet);
            None
        } else {
            Some(packet)
        }
    }

    /// Finds all active requests matching `event` (respecting modifiers and decrementing `Count`
    /// filters). Returns `(effective_suspend_policy, matched_requests)` where each entry is
    /// `(request_id, event_kind)`.
    pub(crate) fn match_event(
        &self,
        event: &JvmtiEventData,
        ids: &IdRegistry,
        jvmti: &JvmtiManager,
    ) -> (u8, Vec<(i32, u8)>) {
        let target_kinds = jdwp_event_kinds_for(event);
        if target_kinds.is_empty() {
            return (suspend_policy::NONE, Vec::new());
        }

        let mut matched = Vec::new();
        let mut expired = Vec::new();
        let mut policy = suspend_policy::NONE;

        let candidates: Vec<Arc<EventRequest>> = self
            .requests
            .iter()
            .filter(|entry| target_kinds.contains(&entry.value().event_kind))
            .map(|entry| entry.value().clone())
            .collect();

        for req in candidates {
            if !request_matches_event(&req, event, ids) {
                continue;
            }
            if let Some(remaining) = &req.count_remaining {
                let prev = remaining.fetch_sub(1, Ordering::AcqRel);
                if prev > 1 {
                    // Not yet reached the requested count.
                    continue;
                }
                if prev <= 0 {
                    expired.push(req.id);
                    continue;
                }
                // prev == 1 -> fire this once and mark expired.
                expired.push(req.id);
            }
            policy = max_suspend_policy(policy, req.suspend_policy);
            matched.push((req.id, req.event_kind));
        }

        for id in expired {
            self.clear_request(id, jvmti);
        }

        (policy, matched)
    }

    /// Encodes a `VM_START` composite event packet (requestID = 0).
    #[must_use]
    pub(crate) fn build_vm_start_packet(&self, policy: u8, thread_object_id: u64) -> Vec<u8> {
        let mut writer = PacketWriter::new();
        writer.write_u8(policy);
        writer.write_i32(1); // events count
        writer.write_u8(event_kind::VM_START);
        writer.write_i32(0); // requestID = 0 (unsolicited)
        writer.write_id(thread_object_id);
        CommandPacket {
            id: self.next_packet_id(),
            flags: FLAGS_NONE,
            command_set: command_set::EVENT,
            command: 100,
            data: writer.into_bytes(),
        }
        .encode()
    }

    /// Encodes a `VM_DEATH` composite event packet (including any explicit `VM_DEATH` request IDs
    /// plus the unsolicited `requestID = 0` event required by JDWP).
    #[must_use]
    pub(crate) fn build_vm_death_packet(&self, policy: u8, request_ids: &[i32]) -> Vec<u8> {
        let mut writer = PacketWriter::new();
        writer.write_u8(policy);
        let total = i32::try_from(request_ids.len() + 1).unwrap_or(1);
        writer.write_i32(total);
        for &req_id in request_ids {
            writer.write_u8(event_kind::VM_DEATH);
            writer.write_i32(req_id);
        }
        writer.write_u8(event_kind::VM_DEATH);
        writer.write_i32(0);
        CommandPacket {
            id: self.next_packet_id(),
            flags: FLAGS_NONE,
            command_set: command_set::EVENT,
            command: 100,
            data: writer.into_bytes(),
        }
        .encode()
    }

    /// Encodes a `Event.Composite` (64, 100) packet for a matched JVMTI event.
    #[must_use]
    pub(crate) fn build_composite_packet(
        &self,
        policy: u8,
        matched: &[(i32, u8)],
        event: &JvmtiEventData,
        ids: &IdRegistry,
        thread_object_id: u64,
    ) -> Vec<u8> {
        let mut writer = PacketWriter::new();
        writer.write_u8(policy);
        writer.write_i32(i32::try_from(matched.len()).unwrap_or(0));

        for &(req_id, req_kind) in matched {
            encode_single_event(&mut writer, req_kind, req_id, event, ids, thread_object_id);
        }

        CommandPacket {
            id: self.next_packet_id(),
            flags: FLAGS_NONE,
            command_set: command_set::EVENT,
            command: 100,
            data: writer.into_bytes(),
        }
        .encode()
    }
}

fn jdwp_event_kinds_for(event: &JvmtiEventData) -> &'static [u8] {
    match event {
        JvmtiEventData::SingleStep { .. } => &[event_kind::SINGLE_STEP],
        JvmtiEventData::Breakpoint { .. } => &[event_kind::BREAKPOINT],
        JvmtiEventData::FramePop { .. } => &[event_kind::FRAME_POP],
        JvmtiEventData::Exception { .. } => &[event_kind::EXCEPTION],
        JvmtiEventData::ExceptionCatch { .. } => &[event_kind::EXCEPTION_CATCH],
        JvmtiEventData::ThreadStart { .. } | JvmtiEventData::VirtualThreadStart { .. } => {
            &[event_kind::THREAD_START]
        }
        JvmtiEventData::ThreadEnd { .. } | JvmtiEventData::VirtualThreadEnd { .. } => {
            &[event_kind::THREAD_DEATH]
        }
        JvmtiEventData::ClassPrepare { .. } => &[event_kind::CLASS_PREPARE],
        JvmtiEventData::ClassLoad { .. } => &[event_kind::CLASS_LOAD],
        JvmtiEventData::FieldAccess { .. } => &[event_kind::FIELD_ACCESS],
        JvmtiEventData::FieldModification { .. } => &[event_kind::FIELD_MODIFICATION],
        JvmtiEventData::MethodEntry { .. } => &[event_kind::METHOD_ENTRY],
        JvmtiEventData::MethodExit { .. } => &[
            event_kind::METHOD_EXIT,
            event_kind::METHOD_EXIT_WITH_RETURN_VALUE,
        ],
        JvmtiEventData::VmStart { .. } => &[event_kind::VM_START],
        JvmtiEventData::VmDeath => &[event_kind::VM_DEATH],
        _ => &[],
    }
}

fn max_suspend_policy(a: u8, b: u8) -> u8 {
    match (a, b) {
        (suspend_policy::ALL, _) | (_, suspend_policy::ALL) => suspend_policy::ALL,
        (suspend_policy::EVENT_THREAD, _) | (_, suspend_policy::EVENT_THREAD) => {
            suspend_policy::EVENT_THREAD
        }
        _ => suspend_policy::NONE,
    }
}

fn event_class(event: &JvmtiEventData) -> Option<&Arc<Class>> {
    match event {
        JvmtiEventData::ClassLoad { class, .. }
        | JvmtiEventData::ClassPrepare { class, .. }
        | JvmtiEventData::MethodEntry { class, .. }
        | JvmtiEventData::MethodExit { class, .. }
        | JvmtiEventData::FramePop { class, .. } => Some(class),
        JvmtiEventData::Breakpoint { location, .. }
        | JvmtiEventData::SingleStep { location, .. }
        | JvmtiEventData::Exception { location, .. }
        | JvmtiEventData::ExceptionCatch { location, .. } => Some(&location.class),
        JvmtiEventData::FieldAccess { field_class, .. }
        | JvmtiEventData::FieldModification { field_class, .. } => Some(field_class),
        _ => None,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "evaluates all 13 standard JDWP EventRequest modifiers"
)]
fn request_matches_event(req: &EventRequest, event: &JvmtiEventData, ids: &IdRegistry) -> bool {
    for modifier in &req.modifiers {
        match modifier {
            EventModifier::Count(_) | EventModifier::Conditional(_) => {}
            EventModifier::ThreadOnly(expected_tid_obj) => {
                let Some(event_tid) = event.thread_id() else {
                    return false;
                };
                if ids.thread_id_for_object_id(*expected_tid_obj) != Some(event_tid) {
                    return false;
                }
            }
            EventModifier::Step {
                thread_object_id, ..
            } => {
                let Some(event_tid) = event.thread_id() else {
                    return false;
                };
                if ids.thread_id_for_object_id(*thread_object_id) != Some(event_tid) {
                    return false;
                }
            }
            EventModifier::ClassOnly(expected_cid) => {
                let Some(cls) = event_class(event) else {
                    return false;
                };
                let Some(expected_cls) = ids.get_class(*expected_cid) else {
                    return false;
                };
                if !is_class_or_subclass(cls, &expected_cls) {
                    return false;
                }
            }
            EventModifier::ClassMatch(pattern) => {
                let Some(cls) = event_class(event) else {
                    return false;
                };
                let dotted = cls.name().replace('/', ".");
                if !matches_glob(pattern, &dotted) {
                    return false;
                }
            }
            EventModifier::ClassExclude(pattern) => {
                let Some(cls) = event_class(event) else {
                    continue;
                };
                let dotted = cls.name().replace('/', ".");
                if matches_glob(pattern, &dotted) {
                    return false;
                }
            }
            EventModifier::LocationOnly(expected_loc) => {
                let actual_loc = match event {
                    JvmtiEventData::Breakpoint { location, .. }
                    | JvmtiEventData::SingleStep { location, .. }
                    | JvmtiEventData::FieldAccess { location, .. }
                    | JvmtiEventData::FieldModification { location, .. }
                    | JvmtiEventData::Exception { location, .. }
                    | JvmtiEventData::ExceptionCatch { location, .. } => {
                        ids.location(&location.class, &location.method, location.bci)
                    }
                    _ => return false,
                };
                if actual_loc.class_id != expected_loc.class_id
                    || actual_loc.method_id != expected_loc.method_id
                    || actual_loc.index != expected_loc.index
                {
                    return false;
                }
            }
            EventModifier::ExceptionOnly {
                exception_or_null,
                caught,
                uncaught,
            } => {
                let JvmtiEventData::Exception {
                    exception,
                    catch_location,
                    ..
                } = event
                else {
                    return false;
                };
                let is_caught = catch_location.is_some();
                if is_caught && !*caught {
                    return false;
                }
                if !is_caught && !*uncaught {
                    return false;
                }
                if *exception_or_null != 0 {
                    let Some(expected_cls) = ids.get_class(*exception_or_null) else {
                        return false;
                    };
                    let Ok(actual_cls) = exception.as_object_ref().map(|o| o.class().clone())
                    else {
                        return false;
                    };
                    if !is_class_or_subclass(&actual_cls, &expected_cls) {
                        return false;
                    }
                }
            }
            EventModifier::FieldOnly {
                declaring,
                field_id,
            } => {
                let (JvmtiEventData::FieldAccess {
                    field_class,
                    field_name,
                    ..
                }
                | JvmtiEventData::FieldModification {
                    field_class,
                    field_name,
                    ..
                }) = event
                else {
                    return false;
                };
                let actual_declaring = ids.reference_type_id(field_class);
                let actual_field = ids.field_id(field_class, field_name);
                if actual_declaring != *declaring || actual_field != *field_id {
                    return false;
                }
            }
            EventModifier::InstanceOnly(expected_instance_id) => {
                let actual_obj = match event {
                    JvmtiEventData::FieldAccess { object, .. }
                    | JvmtiEventData::FieldModification { object, .. } => object.as_ref(),
                    _ => None,
                };
                let Some(obj) = actual_obj else {
                    return false;
                };
                if ids.object_id(obj) != *expected_instance_id {
                    return false;
                }
            }
            EventModifier::SourceNameMatch(pattern) => {
                let Some(cls) = event_class(event) else {
                    return false;
                };
                let Some(source) = cls.source_file() else {
                    return false;
                };
                if !matches_glob(pattern, source) {
                    return false;
                }
            }
            EventModifier::PlatformThreadsOnly => {
                if matches!(
                    event,
                    JvmtiEventData::VirtualThreadStart { .. }
                        | JvmtiEventData::VirtualThreadEnd { .. }
                ) {
                    return false;
                }
            }
        }
    }
    true
}

fn is_class_or_subclass(candidate: &Arc<Class>, expected: &Arc<Class>) -> bool {
    if Arc::ptr_eq(candidate, expected) || candidate.name() == expected.name() {
        return true;
    }
    let mut cur = candidate.parent().ok().flatten();
    while let Some(cls) = cur {
        if Arc::ptr_eq(&cls, expected) || cls.name() == expected.name() {
            return true;
        }
        cur = cls.parent().ok().flatten();
    }
    false
}

/// Converts JDWP `StepSize` / `StepDepth` integers into JVMTI enums.
#[must_use]
pub(crate) const fn parse_jdwp_step(size: i32, depth: i32) -> Option<(StepSize, StepDepth)> {
    let step_size = match size {
        0 => StepSize::Min,
        1 => StepSize::Line,
        _ => return None,
    };
    let step_depth = match depth {
        0 => StepDepth::Into,
        1 => StepDepth::Over,
        2 => StepDepth::Out,
        _ => return None,
    };
    Some((step_size, step_depth))
}

/// Glob matcher for JDWP `ClassMatch`, `ClassExclude`, and `SourceNameMatch` patterns (`*`).
#[must_use]
pub(crate) fn matches_glob(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pat: Option<usize> = None;
    let mut star_txt: usize = 0;

    while ti < t.len() {
        if let Some(&pc) = p.get(pi) {
            if pc == b'*' {
                star_pat = Some(pi);
                star_txt = ti;
                pi += 1;
                continue;
            }
            if t.get(ti) == Some(&pc) {
                pi += 1;
                ti += 1;
                continue;
            }
        }
        if let Some(sp) = star_pat {
            star_txt += 1;
            ti = star_txt;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while p.get(pi) == Some(&b'*') {
        pi += 1;
    }
    pi == p.len()
}

#[expect(
    clippy::too_many_lines,
    reason = "encodes every JDWP composite event variant according to wire specification"
)]
fn encode_single_event(
    writer: &mut PacketWriter,
    kind: u8,
    req_id: i32,
    event: &JvmtiEventData,
    ids: &IdRegistry,
    thread_object_id: u64,
) {
    writer.write_u8(kind);
    writer.write_i32(req_id);
    match event {
        JvmtiEventData::Breakpoint { location, .. }
        | JvmtiEventData::SingleStep { location, .. } => {
            writer.write_id(thread_object_id);
            let loc = ids.location(&location.class, &location.method, location.bci);
            writer.write_location(&loc);
        }
        JvmtiEventData::MethodEntry { class, method, .. } => {
            writer.write_id(thread_object_id);
            let loc = ids.location(class, method, 0);
            writer.write_location(&loc);
        }
        JvmtiEventData::MethodExit {
            class,
            method,
            return_value,
            ..
        } => {
            writer.write_id(thread_object_id);
            let loc = ids.location(class, method, 0);
            writer.write_location(&loc);
            if kind == event_kind::METHOD_EXIT_WITH_RETURN_VALUE {
                write_tagged_return_value(writer, method.return_type(), return_value.as_ref(), ids);
            }
        }
        JvmtiEventData::ClassPrepare { class, .. } | JvmtiEventData::ClassLoad { class, .. } => {
            writer.write_id(thread_object_id);
            writer.write_u8(IdRegistry::type_tag_for(class));
            writer.write_id(ids.reference_type_id(class));
            writer.write_string(&crate::jvmti::class_signature(class));
            writer.write_i32(crate::jvmti::JvmtiEnv::get_class_status(class));
        }
        JvmtiEventData::ThreadStart { thread_object, .. }
        | JvmtiEventData::ThreadEnd { thread_object, .. } => {
            let tid_obj = if thread_object.is_null() {
                thread_object_id
            } else {
                ids.object_id(thread_object)
            };
            writer.write_id(tid_obj);
        }
        JvmtiEventData::VirtualThreadStart { virtual_thread, .. }
        | JvmtiEventData::VirtualThreadEnd { virtual_thread, .. } => {
            writer.write_id(ids.object_id(virtual_thread));
        }
        JvmtiEventData::FieldAccess {
            location,
            field_class,
            field_name,
            object,
            ..
        } => {
            writer.write_id(thread_object_id);
            let loc = ids.location(&location.class, &location.method, location.bci);
            writer.write_location(&loc);
            writer.write_u8(IdRegistry::type_tag_for(field_class));
            writer.write_id(ids.reference_type_id(field_class));
            writer.write_id(ids.field_id(field_class, field_name));
            match object {
                Some(obj) => writer
                    .write_tagged_object_id(IdRegistry::tag_for_object(obj), ids.object_id(obj)),
                None => writer.write_tagged_object_id(tag::OBJECT, 0),
            }
        }
        JvmtiEventData::FieldModification {
            location,
            field_class,
            field_name,
            object,
            new_value,
            ..
        } => {
            writer.write_id(thread_object_id);
            let loc = ids.location(&location.class, &location.method, location.bci);
            writer.write_location(&loc);
            writer.write_u8(IdRegistry::type_tag_for(field_class));
            writer.write_id(ids.reference_type_id(field_class));
            writer.write_id(ids.field_id(field_class, field_name));
            match object {
                Some(obj) => writer
                    .write_tagged_object_id(IdRegistry::tag_for_object(obj), ids.object_id(obj)),
                None => writer.write_tagged_object_id(tag::OBJECT, 0),
            }
            let field_type = field_class
                .declared_field(field_name)
                .ok()
                .map(|f| f.field_type().clone());
            write_tagged_value(writer, field_type.as_ref(), new_value, ids);
        }
        JvmtiEventData::Exception {
            location,
            exception,
            catch_location,
            ..
        } => {
            writer.write_id(thread_object_id);
            let throw_loc = ids.location(&location.class, &location.method, location.bci);
            writer.write_location(&throw_loc);
            writer.write_tagged_object_id(
                IdRegistry::tag_for_object(exception),
                ids.object_id(exception),
            );
            if let Some(catch) = catch_location {
                let catch_loc = ids.location(&catch.class, &catch.method, catch.bci);
                writer.write_location(&catch_loc);
            } else {
                writer.write_location(&JdwpLocation {
                    type_tag: super::protocol::type_tag::CLASS,
                    class_id: 0,
                    method_id: 0,
                    index: 0,
                });
            }
        }
        JvmtiEventData::ExceptionCatch {
            location,
            exception,
            ..
        } => {
            writer.write_id(thread_object_id);
            let loc = ids.location(&location.class, &location.method, location.bci);
            writer.write_location(&loc);
            writer.write_tagged_object_id(
                IdRegistry::tag_for_object(exception),
                ids.object_id(exception),
            );
        }
        JvmtiEventData::VmStart { .. } => {
            writer.write_id(thread_object_id);
        }
        _ => {}
    }
}

/// Encodes a tagged JDWP value using the declared [`ristretto_classfile::FieldType`] (when known)
/// so narrow integer types (`boolean`, `byte`, `char`, `short`) use their exact JDWP wire width.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    reason = "JVM integer narrowing for JDWP boolean/byte/char/short wire tags"
)]
pub(crate) fn write_tagged_value(
    writer: &mut PacketWriter,
    declared_type: Option<&ristretto_classfile::FieldType>,
    value: &Value,
    ids: &IdRegistry,
) {
    use ristretto_classfile::{BaseType, FieldType};

    match declared_type {
        Some(FieldType::Base(BaseType::Boolean)) => {
            let b = match value {
                Value::Int(v) => *v != 0,
                _ => false,
            };
            writer.write_u8(tag::BOOLEAN);
            writer.write_bool(b);
            return;
        }
        Some(FieldType::Base(BaseType::Byte)) => {
            let b = match value {
                Value::Int(v) => *v as i8,
                _ => 0,
            };
            writer.write_u8(tag::BYTE);
            writer.write_i8(b);
            return;
        }
        Some(FieldType::Base(BaseType::Char)) => {
            let c = match value {
                Value::Int(v) => *v as u16,
                _ => 0,
            };
            writer.write_u8(tag::CHAR);
            writer.write_u16(c);
            return;
        }
        Some(FieldType::Base(BaseType::Short)) => {
            let s = match value {
                Value::Int(v) => *v as i16,
                _ => 0,
            };
            writer.write_u8(tag::SHORT);
            writer.write_i16(s);
            return;
        }
        Some(FieldType::Base(BaseType::Int)) => {
            let i = match value {
                Value::Int(v) => *v,
                _ => 0,
            };
            writer.write_u8(tag::INT);
            writer.write_i32(i);
            return;
        }
        Some(FieldType::Base(BaseType::Long)) => {
            let l = match value {
                Value::Long(v) => *v,
                _ => 0,
            };
            writer.write_u8(tag::LONG);
            writer.write_i64(l);
            return;
        }
        Some(FieldType::Base(BaseType::Float)) => {
            let f = match value {
                Value::Float(v) => *v,
                _ => 0.0,
            };
            writer.write_u8(tag::FLOAT);
            writer.write_f32(f);
            return;
        }
        Some(FieldType::Base(BaseType::Double)) => {
            let d = match value {
                Value::Double(v) => *v,
                _ => 0.0,
            };
            writer.write_u8(tag::DOUBLE);
            writer.write_f64(d);
            return;
        }
        Some(FieldType::Object(_) | FieldType::Array(_)) => {
            let obj_tag = IdRegistry::tag_for_object(value);
            let obj_id = ids.object_id(value);
            writer.write_tagged_object_id(obj_tag, obj_id);
            return;
        }
        None => {}
    }

    match value {
        Value::Int(v) => {
            writer.write_u8(tag::INT);
            writer.write_i32(*v);
        }
        Value::Long(v) => {
            writer.write_u8(tag::LONG);
            writer.write_i64(*v);
        }
        Value::Float(v) => {
            writer.write_u8(tag::FLOAT);
            writer.write_f32(*v);
        }
        Value::Double(v) => {
            writer.write_u8(tag::DOUBLE);
            writer.write_f64(*v);
        }
        Value::Object(_) => {
            let obj_tag = IdRegistry::tag_for_object(value);
            let obj_id = ids.object_id(value);
            writer.write_tagged_object_id(obj_tag, obj_id);
        }
        Value::Unused => {
            writer.write_u8(tag::VOID);
        }
    }
}

/// Encodes a tagged JDWP method return value (`VOID` when `return_type` is `None`).
pub(crate) fn write_tagged_return_value(
    writer: &mut PacketWriter,
    return_type: Option<&ristretto_classfile::FieldType>,
    value: Option<&Value>,
    ids: &IdRegistry,
) {
    let Some(ret_type) = return_type else {
        writer.write_u8(tag::VOID);
        return;
    };
    let val = value.cloned().unwrap_or_else(Value::null);
    write_tagged_value(writer, Some(ret_type), &val, ids);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn clearing_debugger_breakpoints_preserves_other_clients_and_event_kinds() -> Result<()> {
        let (_vm, _thread, class) = crate::test::class().await?;
        let method = class.try_get_method("test", "()V")?;
        let jvmti = JvmtiManager::new();
        let manager = EventManager::new();
        let shared = BreakpointKey::new(&class, &method, 0);
        jvmti
            .set_breakpoint(shared.clone())
            .expect("agent breakpoint");
        for key in [shared.clone(), BreakpointKey::new(&class, &method, 1)] {
            jvmti.add_breakpoint_ref(key.clone());
            manager
                .insert_request(
                    event_kind::BREAKPOINT,
                    suspend_policy::ALL,
                    vec![],
                    Some(key),
                    None,
                    None,
                )
                .expect("debugger breakpoint");
        }
        let entry = manager
            .insert_request(
                event_kind::METHOD_ENTRY,
                suspend_policy::NONE,
                vec![],
                None,
                None,
                None,
            )
            .expect("entry request");
        manager.clear_all_breakpoints(&jvmti);
        assert!(!jvmti.has_breakpoint_at(&class, &method, 1));
        assert!(jvmti.has_breakpoint_at(&class, &method, 0));
        assert!(manager.clear_request(entry, &jvmti));
        jvmti
            .clear_breakpoint(&shared)
            .expect("remove agent breakpoint");
        assert!(!jvmti.has_breakpoint_at(&class, &method, 0));
        Ok(())
    }

    #[tokio::test]
    async fn counted_prepare_request_applies_class_and_source_filters() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let manager = EventManager::new();
        let ids = IdRegistry::new();
        let jvmti = JvmtiManager::new();
        let number = thread.class("java/lang/Number").await?;
        let requested = manager
            .insert_request(
                event_kind::CLASS_PREPARE,
                suspend_policy::ALL,
                vec![
                    EventModifier::ClassOnly(ids.reference_type_id(&number)),
                    EventModifier::ClassMatch("java.lang.*".into()),
                    EventModifier::ClassExclude("*.Long".into()),
                    EventModifier::SourceNameMatch("Integer.java".into()),
                    EventModifier::Count(2),
                ],
                None,
                None,
                None,
            )
            .expect("register counted class prepare request");
        let every_prepare = manager
            .insert_request(
                event_kind::CLASS_PREPARE,
                suspend_policy::EVENT_THREAD,
                vec![],
                None,
                None,
                None,
            )
            .expect("register unrestricted class prepare request");
        let integer = thread.class("java/lang/Integer").await?;
        for (class, should_stop_all) in [
            (thread.class("java/lang/String").await?, false),
            (integer.clone(), false),
            (thread.class("java/lang/Long").await?, false),
            (thread.class("java/lang/Double").await?, false),
            (integer.clone(), true),
            (integer, false),
        ] {
            let event = JvmtiEventData::ClassPrepare {
                thread_id: thread.id(),
                class,
            };
            let (policy, mut matched) = manager.match_event(&event, &ids, &jvmti);
            matched.sort_unstable();
            if should_stop_all {
                assert_eq!(policy, suspend_policy::ALL);
                assert_eq!(
                    matched,
                    [
                        (requested, event_kind::CLASS_PREPARE),
                        (every_prepare, event_kind::CLASS_PREPARE)
                    ]
                );
            } else {
                assert_eq!(policy, suspend_policy::EVENT_THREAD);
                assert_eq!(matched, [(every_prepare, event_kind::CLASS_PREPARE)]);
            }
        }
        assert!(!manager.clear_request(requested, &jvmti));
        assert!(manager.clear_request(every_prepare, &jvmti));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn debugger_decodes_consecutive_method_returns_at_the_declared_width() {
        use ristretto_classfile::{BaseType, FieldType};
        use ristretto_jdb::{IdSizes, PacketReader, TaggedValue};

        let ids = IdRegistry::new();
        let mut writer = PacketWriter::new();
        let values = [
            (BaseType::Boolean, Value::Int(1), TaggedValue::Boolean(true)),
            (BaseType::Byte, Value::Int(-120), TaggedValue::Byte(-120)),
            (
                BaseType::Char,
                Value::Int(0xFF00),
                TaggedValue::Char(0xFF00),
            ),
            (
                BaseType::Short,
                Value::Int(-1234),
                TaggedValue::Short(-1234),
            ),
            (
                BaseType::Int,
                Value::Int(i32::MIN),
                TaggedValue::Int(i32::MIN),
            ),
            (
                BaseType::Long,
                Value::Long(i64::MAX),
                TaggedValue::Long(i64::MAX),
            ),
            (
                BaseType::Float,
                Value::Float(-1.25),
                TaggedValue::Float(-1.25),
            ),
            (
                BaseType::Double,
                Value::Double(3.5),
                TaggedValue::Double(3.5),
            ),
        ];
        for (kind, value, _) in &values {
            write_tagged_return_value(
                &mut writer,
                Some(&FieldType::Base(*kind)),
                Some(value),
                &ids,
            );
        }
        write_tagged_return_value(&mut writer, None, None, &ids);
        let bytes = writer.into_bytes();
        let mut reader = PacketReader::new(&bytes, IdSizes::default());
        for (_, _, expected) in values {
            assert_eq!(reader.read_tagged_value().expect("method return"), expected);
        }
        assert_eq!(
            reader.read_tagged_value().expect("void return"),
            TaggedValue::Void
        );
        assert_eq!(reader.remaining(), 0);
    }

    #[test]
    fn held_packets_preserve_order_and_dispose_drops_pending_events() {
        let manager = EventManager::new();
        let start = manager.build_vm_start_packet(suspend_policy::ALL, 17);
        let death = manager.build_vm_death_packet(suspend_policy::NONE, &[23]);
        manager.hold_events();
        assert!(manager.maybe_hold(start.clone()).is_none());
        manager.hold_events();
        assert!(manager.maybe_hold(death.clone()).is_none());
        assert_eq!(manager.release_events(), [start.clone(), death.clone()]);
        assert_eq!(manager.release_events(), Vec::<Vec<u8>>::new());
        manager.hold_events();
        assert!(manager.maybe_hold(start).is_none());
        manager.clear_all(&JvmtiManager::new());
        assert_eq!(manager.release_events(), Vec::<Vec<u8>>::new());
        assert_eq!(manager.maybe_hold(death.clone()), Some(death));
    }

    #[cfg(not(target_family = "wasm"))]
    fn check_watchpoint_packet(
        bytes: &[u8],
        kind: u8,
        site: JdwpLocation,
        watched: u64,
        receiver: u64,
    ) -> Result<()> {
        use ristretto_jdb::{Event, IdSizes, PacketReader, TaggedValue};
        let packet = CommandPacket::decode(bytes)?;
        let mut reader = PacketReader::new(&packet.data, IdSizes::default());
        let decoded = reader
            .read_composite_event()
            .map_err(|error| crate::Error::InternalError(error.to_string()))?;
        let (got_site, field, object) = match decoded.events.as_slice() {
            [
                Event::FieldAccess {
                    location,
                    field_id,
                    object,
                    ..
                },
            ] if kind == event_kind::FIELD_ACCESS => (location, field_id, object),
            [
                Event::FieldModification {
                    location,
                    field_id,
                    object,
                    value_to_be: TaggedValue::Int(-5),
                    ..
                },
            ] if kind == event_kind::FIELD_MODIFICATION => (location, field_id, object),
            other => {
                return Err(crate::Error::InternalError(format!(
                    "unexpected field event {other:?}"
                )));
            }
        };
        assert_eq!(
            (got_site.class_id, got_site.method_id, got_site.index),
            (site.class_id, site.method_id, site.index)
        );
        assert_eq!(*field, watched);
        assert_eq!(object.object_id, receiver);
        assert_eq!(reader.remaining(), 0);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn watchpoint_filters_and_packets_identify_the_field_and_access_site() -> Result<()> {
        use crate::jvmti::JvmtiLocation;

        let (_vm, thread) = crate::test::thread().await?;
        let point = thread.class("java/awt/Point").await?;
        let receiver = thread
            .object("java/awt/Point", "II", &[Value::Int(2), Value::Int(3)])
            .await?;
        let method = point.try_get_method("move", "(II)V")?;
        let ids = IdRegistry::new();
        let declaring = ids.reference_type_id(&point);
        let watched = ids.field_id(&point, "x");
        let site = ids.location(&point, &method, 2);
        let manager = EventManager::new();
        let jvmti = JvmtiManager::new();
        for kind in [event_kind::FIELD_ACCESS, event_kind::FIELD_MODIFICATION] {
            let request = manager
                .insert_request(
                    kind,
                    suspend_policy::EVENT_THREAD,
                    vec![
                        EventModifier::FieldOnly {
                            declaring,
                            field_id: watched,
                        },
                        EventModifier::LocationOnly(site),
                    ],
                    None,
                    None,
                    None,
                )
                .expect("register watchpoint");
            for (name, bci) in [("y", 2), ("x", 5), ("x", 2)] {
                let location = JvmtiLocation {
                    class: point.clone(),
                    method: method.clone(),
                    bci,
                };
                let event = if kind == event_kind::FIELD_ACCESS {
                    JvmtiEventData::FieldAccess {
                        thread_id: thread.id(),
                        location,
                        field_class: point.clone(),
                        field_name: name.into(),
                        object: Some(receiver.clone()),
                    }
                } else {
                    JvmtiEventData::FieldModification {
                        thread_id: thread.id(),
                        location,
                        field_class: point.clone(),
                        field_name: name.into(),
                        object: Some(receiver.clone()),
                        new_value: Value::Int(-5),
                    }
                };
                let (policy, matched) = manager.match_event(&event, &ids, &jvmti);
                if name != "x" || bci != 2 {
                    assert_eq!(matched, Vec::<(i32, u8)>::new());
                    continue;
                }
                assert_eq!(policy, suspend_policy::EVENT_THREAD);
                assert_eq!(matched, [(request, kind)]);
                let bytes = manager.build_composite_packet(policy, &matched, &event, &ids, 11);
                check_watchpoint_packet(&bytes, kind, site, watched, ids.object_id(&receiver))?;
            }
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn debugger_receives_only_the_requested_caught_or_uncaught_exception() -> Result<()> {
        use crate::jvmti::JvmtiLocation;
        use ristretto_classloader::Object;
        use ristretto_jdb::{Event, IdSizes, PacketReader, TypeTag};

        let (vm, thread, class) = crate::test::class().await?;
        let method = class.try_get_method("test", "()V")?;
        let location = JvmtiLocation {
            class,
            method,
            bci: 4,
        };
        let manager = EventManager::new();
        let ids = IdRegistry::new();
        let jvmti = JvmtiManager::new();
        let runtime_error = thread.class("java/lang/RuntimeException").await?;
        let thrown_class = thread.class("java/lang/IllegalArgumentException").await?;
        let exception = Value::try_from_object(vm.garbage_collector(), Object::new(thrown_class)?)?;
        let other = thread.class("java/io/IOException").await?;
        let register = |filter: &Arc<Class>, caught, uncaught| {
            manager
                .insert_request(
                    event_kind::EXCEPTION,
                    suspend_policy::EVENT_THREAD,
                    vec![EventModifier::ExceptionOnly {
                        exception_or_null: ids.reference_type_id(filter),
                        caught,
                        uncaught,
                    }],
                    None,
                    None,
                    None,
                )
                .expect("exception request")
        };
        let caught_request = register(&runtime_error, true, false);
        let uncaught_request = register(&runtime_error, false, true);
        register(&other, true, true);

        for (caught, expected_request) in [(true, caught_request), (false, uncaught_request)] {
            let event = JvmtiEventData::Exception {
                thread_id: thread.id(),
                location: location.clone(),
                exception: exception.clone(),
                catch_location: caught.then(|| JvmtiLocation {
                    bci: 17,
                    ..location.clone()
                }),
            };
            let (policy, matches) = manager.match_event(&event, &ids, &jvmti);
            assert_eq!(policy, suspend_policy::EVENT_THREAD);
            assert_eq!(matches, [(expected_request, event_kind::EXCEPTION)]);
            let bytes = manager.build_composite_packet(policy, &matches, &event, &ids, 31);
            let command = CommandPacket::decode(&bytes)?;
            let mut reader = PacketReader::new(&command.data, IdSizes::default());
            let packet = reader
                .read_composite_event()
                .expect("debugger must decode the exception");
            let [
                Event::Exception {
                    request_id,
                    thread,
                    location: site,
                    exception: object,
                    catch_location: handler,
                },
            ] = packet.events.as_slice()
            else {
                return Err(crate::Error::InternalError(format!(
                    "expected one exception event, got {:?}",
                    packet.events
                )));
            };
            assert_eq!((*request_id, *thread), (expected_request, 31));
            assert_eq!(object.object_id, ids.object_id(&exception));
            assert_eq!(site.index, 4);
            assert_eq!(handler.type_tag, TypeTag::Class);
            let handler_ids = (handler.class_id, handler.method_id, handler.index);
            assert_eq!(
                handler_ids,
                if caught {
                    (site.class_id, site.method_id, 17)
                } else {
                    (0, 0, 0)
                }
            );
            assert_eq!(reader.remaining(), 0);
        }
        Ok(())
    }

    #[test]
    fn test_matches_glob() {
        assert!(matches_glob("*", "java.lang.String"));
        assert!(matches_glob("java.lang.*", "java.lang.String"));
        assert!(!matches_glob("java.lang.*", "java.util.List"));
        assert!(matches_glob("*.String", "java.lang.String"));
        assert!(matches_glob("TestClass", "TestClass"));
        assert!(!matches_glob("TestClass", "OtherClass"));
        assert!(matches_glob("com.*.Test*", "com.example.TestApp"));
    }

    #[test]
    fn test_event_modifier_decoding_and_parse_step() {
        let mut w = PacketWriter::new();
        w.write_u8(modifier_kind::COUNT);
        w.write_i32(3);
        w.write_u8(modifier_kind::CONDITIONAL);
        w.write_i32(7);
        w.write_u8(modifier_kind::THREAD_ONLY);
        w.write_id(11);
        w.write_u8(modifier_kind::CLASS_ONLY);
        w.write_id(22);
        w.write_u8(modifier_kind::CLASS_MATCH);
        w.write_string("java.*");
        w.write_u8(modifier_kind::CLASS_EXCLUDE);
        w.write_string("sun.*");
        w.write_u8(modifier_kind::LOCATION_ONLY);
        w.write_location(&JdwpLocation {
            type_tag: 1,
            class_id: 1,
            method_id: 2,
            index: 3,
        });
        w.write_u8(modifier_kind::EXCEPTION_ONLY);
        w.write_id(0);
        w.write_bool(true);
        w.write_bool(false);
        w.write_u8(modifier_kind::FIELD_ONLY);
        w.write_id(10);
        w.write_id(20);
        w.write_u8(modifier_kind::STEP);
        w.write_id(11);
        w.write_i32(0);
        w.write_i32(0);
        w.write_u8(modifier_kind::INSTANCE_ONLY);
        w.write_id(33);
        w.write_u8(modifier_kind::SOURCE_NAME_MATCH);
        w.write_string("Foo.java");
        w.write_u8(modifier_kind::PLATFORM_THREADS_ONLY);
        w.write_u8(99); // unknown modifier kind

        let bytes = w.into_bytes();
        let mut r = PacketReader::new(&bytes);
        for _ in 0..13 {
            assert!(EventModifier::read(&mut r).is_ok());
        }
        assert!(EventModifier::read(&mut r).is_err());

        assert!(parse_jdwp_step(0, 0).is_some());
        assert!(parse_jdwp_step(1, 1).is_some());
        assert!(parse_jdwp_step(1, 2).is_some());
        assert!(parse_jdwp_step(99, 0).is_none());
        assert!(parse_jdwp_step(0, 99).is_none());
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises EventManager filtering, field watches, hold/release, and composite packet building for all event kinds"
    )]
    #[tokio::test]
    async fn event_manager_all_event_kinds_modifiers_and_hold_release() -> Result<()> {
        let (vm, _unused_thread, class) = crate::test::class().await?;
        let thread = vm.primordial_thread().await?;
        let method = class.try_get_method("test", "()V")?;
        let mgr = EventManager::default();
        let ids = IdRegistry::new();
        let jvmti = JvmtiManager::new();

        // Count(0) -> INVALID_COUNT.
        assert_eq!(
            mgr.insert_request(
                event_kind::METHOD_ENTRY,
                suspend_policy::NONE,
                vec![EventModifier::Count(0)],
                None,
                None,
                None,
            ),
            Err(error_code::INVALID_COUNT)
        );

        // Hold/release events.
        assert!(mgr.maybe_hold(vec![1]).is_some());
        mgr.hold_events();
        assert!(mgr.maybe_hold(vec![2]).is_none());
        assert_eq!(mgr.release_events(), vec![vec![2]]);

        // Register thread object, class, method, field, instance.
        let thread_obj = thread.java_object().await;
        let tid_oid = ids.thread_object_id(thread.id(), &thread_obj);
        let cls_id = ids.reference_type_id(&class);
        let m_id = ids.method_id(&class, &method);
        let f_id = ids.field_id(&class, "x");
        let inst = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let inst_id = ids.object_id(&inst);

        // Field access & modification watches + clear_request + clear_all.
        let fkey = FieldWatchKey::new(class.name(), "x");
        jvmti.add_field_access_watch_ref(fkey.clone());
        let fa_req = mgr
            .insert_request(
                event_kind::FIELD_ACCESS,
                suspend_policy::EVENT_THREAD,
                vec![
                    EventModifier::ThreadOnly(tid_oid),
                    EventModifier::FieldOnly {
                        declaring: cls_id,
                        field_id: f_id,
                    },
                    EventModifier::InstanceOnly(inst_id),
                ],
                None,
                Some((false, fkey.clone())),
                None,
            )
            .map_err(|c| crate::Error::InternalError(format!("fa_req err {c}")))?;
        jvmti.add_field_modification_watch_ref(fkey.clone());
        let mod_watch_req = mgr
            .insert_request(
                event_kind::FIELD_MODIFICATION,
                suspend_policy::EVENT_THREAD,
                vec![EventModifier::FieldOnly {
                    declaring: cls_id,
                    field_id: f_id,
                }],
                None,
                Some((true, fkey)),
                None,
            )
            .map_err(|c| crate::Error::InternalError(format!("mod_watch_req err {c}")))?;

        let loc0 = crate::jvmti::JvmtiLocation {
            class: Arc::clone(&class),
            method: Arc::clone(&method),
            bci: 0,
        };
        let fa_ev = JvmtiEventData::FieldAccess {
            thread_id: thread.id(),
            location: loc0.clone(),
            field_class: Arc::clone(&class),
            field_name: "x".to_owned(),
            object: Some(inst.clone()),
        };
        let (pol, matched) = mgr.match_event(&fa_ev, &ids, &jvmti);
        assert_eq!(matched, vec![(fa_req, event_kind::FIELD_ACCESS)]);
        let _ = mgr.build_composite_packet(pol, &matched, &fa_ev, &ids, tid_oid);

        let mod_watch_ev = JvmtiEventData::FieldModification {
            thread_id: thread.id(),
            location: loc0.clone(),
            field_class: Arc::clone(&class),
            field_name: "x".to_owned(),
            object: Some(inst.clone()),
            new_value: Value::Int(42),
        };
        let (pol, matched) = mgr.match_event(&mod_watch_ev, &ids, &jvmti);
        assert_eq!(
            matched,
            vec![(mod_watch_req, event_kind::FIELD_MODIFICATION)]
        );
        let _ = mgr.build_composite_packet(pol, &matched, &mod_watch_ev, &ids, tid_oid);

        // Exercise remaining event kinds through match_event + build_composite_packet.
        let reqs_and_events: Vec<(u8, JvmtiEventData)> = vec![
            (
                event_kind::VM_START,
                JvmtiEventData::VmStart {
                    thread_id: thread.id(),
                },
            ),
            (
                event_kind::THREAD_START,
                JvmtiEventData::ThreadStart {
                    thread_id: thread.id(),
                    thread_object: thread_obj.clone(),
                },
            ),
            (
                event_kind::THREAD_DEATH,
                JvmtiEventData::ThreadEnd {
                    thread_id: thread.id(),
                    thread_object: thread_obj.clone(),
                },
            ),
            (
                event_kind::CLASS_LOAD,
                JvmtiEventData::ClassLoad {
                    thread_id: thread.id(),
                    class: Arc::clone(&class),
                },
            ),
            (
                event_kind::METHOD_ENTRY,
                JvmtiEventData::MethodEntry {
                    thread_id: thread.id(),
                    class: Arc::clone(&class),
                    method: Arc::clone(&method),
                },
            ),
            (
                event_kind::METHOD_EXIT_WITH_RETURN_VALUE,
                JvmtiEventData::MethodExit {
                    thread_id: thread.id(),
                    class: Arc::clone(&class),
                    method: Arc::clone(&method),
                    was_popped_by_exception: false,
                    return_value: Some(Value::Int(5)),
                },
            ),
            (
                event_kind::METHOD_EXIT,
                JvmtiEventData::MethodExit {
                    thread_id: thread.id(),
                    class: Arc::clone(&class),
                    method: Arc::clone(&method),
                    was_popped_by_exception: false,
                    return_value: None,
                },
            ),
            (
                event_kind::SINGLE_STEP,
                JvmtiEventData::SingleStep {
                    thread_id: thread.id(),
                    location: loc0.clone(),
                },
            ),
            (
                event_kind::BREAKPOINT,
                JvmtiEventData::Breakpoint {
                    thread_id: thread.id(),
                    location: loc0.clone(),
                },
            ),
            (
                event_kind::FRAME_POP,
                JvmtiEventData::FramePop {
                    thread_id: thread.id(),
                    class: Arc::clone(&class),
                    method: Arc::clone(&method),
                    was_popped_by_exception: false,
                },
            ),
            (
                event_kind::EXCEPTION_CATCH,
                JvmtiEventData::ExceptionCatch {
                    thread_id: thread.id(),
                    location: loc0.clone(),
                    exception: inst.clone(),
                },
            ),
            (
                event_kind::THREAD_START,
                JvmtiEventData::VirtualThreadStart {
                    carrier_thread_id: thread.id(),
                    virtual_thread: inst.clone(),
                },
            ),
            (
                event_kind::THREAD_DEATH,
                JvmtiEventData::VirtualThreadEnd {
                    carrier_thread_id: thread.id(),
                    virtual_thread: inst,
                },
            ),
        ];

        for (kind, ev) in &reqs_and_events {
            let rid = mgr
                .insert_request(*kind, suspend_policy::NONE, vec![], None, None, None)
                .map_err(|c| crate::Error::InternalError(format!("req err {c}")))?;
            let (pol, matched) = mgr.match_event(ev, &ids, &jvmti);
            let _ = mgr.build_composite_packet(pol, &matched, ev, &ids, tid_oid);
            let _ = mgr.clear_request(rid, &jvmti);
        }

        // Unmatched modifier branches (wrong thread, wrong location, PlatformThreadsOnly on virtual thread, VmInit).
        let _ = mgr.match_event(&JvmtiEventData::VmInit { thread_id: 1 }, &ids, &jvmti);
        // `MethodExit` with Long/Float/Double/Object return values exercises `write_tagged_value`!
        let ret_samples = [
            Value::Long(99),
            Value::Float(1.5),
            Value::Double(2.5),
            Value::Object(None),
        ];
        for rv in ret_samples {
            let ev = JvmtiEventData::MethodExit {
                thread_id: thread.id(),
                class: Arc::clone(&class),
                method: Arc::clone(&method),
                was_popped_by_exception: false,
                return_value: Some(rv),
            };
            let rid = mgr
                .insert_request(
                    event_kind::METHOD_EXIT_WITH_RETURN_VALUE,
                    suspend_policy::NONE,
                    vec![EventModifier::Count(1)],
                    None,
                    None,
                    None,
                )
                .map_err(|c| crate::Error::InternalError(format!("rv err {c}")))?;
            let (pol, matched) = mgr.match_event(&ev, &ids, &jvmti);
            assert_eq!(matched.len(), 1);
            assert_eq!(matched.first().map(|(id, _)| *id), Some(rid));
            let _ = mgr.build_composite_packet(pol, &matched, &ev, &ids, tid_oid);
            // Second match hits Count(1) expiration cleanup.
            let (_, m2) = mgr.match_event(&ev, &ids, &jvmti);
            assert_eq!(m2, []);
        }
        // `PlatformThreadsOnly` modifier rejects `VirtualThreadStart`!
        let pt_req = mgr
            .insert_request(
                event_kind::THREAD_START,
                suspend_policy::NONE,
                vec![EventModifier::PlatformThreadsOnly],
                None,
                None,
                None,
            )
            .map_err(|c| crate::Error::InternalError(format!("pt err {c}")))?;
        let (_, m_vt) = mgr.match_event(
            &JvmtiEventData::VirtualThreadStart {
                carrier_thread_id: thread.id(),
                virtual_thread: thread_obj.clone(),
            },
            &ids,
            &jvmti,
        );
        assert_eq!(m_vt, []);
        let _ = mgr.clear_request(pt_req, &jvmti);
        // `FieldAccess` with `ClassMatch` exercises `event_class` FieldAccess arm.
        let fa_req = mgr
            .insert_request(
                event_kind::FIELD_ACCESS,
                suspend_policy::NONE,
                vec![EventModifier::ClassMatch(class.name().replace('/', "."))],
                None,
                None,
                None,
            )
            .map_err(|c| crate::Error::InternalError(format!("fa err {c}")))?;
        let _ = mgr.match_event(
            &JvmtiEventData::FieldAccess {
                thread_id: thread.id(),
                location: loc0.clone(),
                field_class: Arc::clone(&class),
                field_name: "x".to_owned(),
                object: None,
            },
            &ids,
            &jvmti,
        );
        let _ = mgr.clear_request(fa_req, &jvmti);
        let loc_req = mgr
            .insert_request(
                event_kind::BREAKPOINT,
                suspend_policy::NONE,
                vec![
                    EventModifier::LocationOnly(JdwpLocation {
                        type_tag: crate::jdwp::protocol::type_tag::CLASS,
                        class_id: cls_id,
                        method_id: m_id,
                        index: 99,
                    }),
                    EventModifier::ThreadOnly(999_999),
                    EventModifier::InstanceOnly(999_999),
                ],
                None,
                None,
                None,
            )
            .map_err(|c| crate::Error::InternalError(format!("loc err {c}")))?;
        let (_, m_none) = mgr.match_event(
            &JvmtiEventData::Breakpoint {
                thread_id: thread.id(),
                location: loc0,
            },
            &ids,
            &jvmti,
        );
        assert_eq!(m_none, []);
        let _ = mgr.clear_request(loc_req, &jvmti);

        // `build_vm_start_packet`, `build_vm_death_packet`, and `clear_all`.
        let _ = mgr.build_vm_start_packet(suspend_policy::NONE, tid_oid);
        let _ = mgr.build_vm_death_packet(suspend_policy::NONE, &[1]);
        mgr.clear_all(&jvmti);
        drop(vm);
        Ok(())
    }
}
