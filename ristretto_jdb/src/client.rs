//! Multiplexed JDWP client covering all 18 standard JDWP command sets and asynchronous event
//! delivery.

use crate::error::{Error, Result};
use crate::protocol::{
    ClassStatus, CommandPacket, CommandSet, CompositeEvent, EventKind, EventModifier, IdSizes,
    InvokeOptions, Location, Packet, PacketReader, PacketWriter, ReplyPacket, SuspendPolicy, Tag,
    TaggedObjectId, TaggedValue, ThreadStatus, TypeTag, UntaggedValue,
};
use crate::transport::{Transport, TransportWriter};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[cfg(target_family = "wasm")]
use crate::transport::TransportReader;
#[cfg(target_family = "wasm")]
use std::collections::VecDeque;

#[cfg(not(target_family = "wasm"))]
use std::collections::HashMap;
#[cfg(not(target_family = "wasm"))]
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
#[cfg(not(target_family = "wasm"))]
use std::thread;

/// Reply from `VirtualMachine.Version` (1, 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmVersion {
    /// Human-readable VM description.
    pub description: String,
    /// Major JDWP version number.
    pub jdwp_major: i32,
    /// Minor JDWP version number.
    pub jdwp_minor: i32,
    /// Target JVM version string (e.g. `java.version`).
    pub vm_version: String,
    /// Target JVM name (e.g. `java.vm.name`).
    pub vm_name: String,
}

/// Entry returned by `VirtualMachine.ClassesBySignature` (1, 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassMatchInfo {
    /// Reference type kind (class, interface, or array).
    pub ref_type_tag: TypeTag,
    /// Reference type ID.
    pub type_id: u64,
    /// Class lifecycle status flags.
    pub status: ClassStatus,
}

/// Entry returned by `VirtualMachine.AllClasses` (1, 3) and `AllClassesWithGeneric` (1, 20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassInfo {
    /// Reference type kind.
    pub ref_type_tag: TypeTag,
    /// Reference type ID.
    pub type_id: u64,
    /// JNI signature (e.g. `Ljava/lang/String;`).
    pub signature: String,
    /// Optional generic signature (empty if unavailable).
    pub generic_signature: String,
    /// Class lifecycle status flags.
    pub status: ClassStatus,
}

/// Reply from `VirtualMachine.Capabilities` (1, 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JDWP VirtualMachine.Capabilities defines 7 boolean flags"
)]
pub struct Capabilities {
    /// VM supports field modification watchpoints.
    pub can_watch_field_modification: bool,
    /// VM supports field access watchpoints.
    pub can_watch_field_access: bool,
    /// VM supports `Method.Bytecodes`.
    pub can_get_bytecodes: bool,
    /// VM supports synthetic attribute queries.
    pub can_get_synthetic_attribute: bool,
    /// VM supports `ThreadReference.OwnedMonitors`.
    pub can_get_owned_monitor_info: bool,
    /// VM supports `ThreadReference.CurrentContendedMonitor`.
    pub can_get_current_contended_monitor: bool,
    /// VM supports `ObjectReference.MonitorInfo`.
    pub can_get_monitor_info: bool,
}

/// Reply from `VirtualMachine.CapabilitiesNew` (1, 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JDWP VirtualMachine.CapabilitiesNew defines 21 boolean flags"
)]
pub struct CapabilitiesNew {
    /// Basic JDWP capabilities.
    pub base: Capabilities,
    /// VM supports `VirtualMachine.RedefineClasses`.
    pub can_redefine_classes: bool,
    /// VM supports adding methods during class redefinition.
    pub can_add_method: bool,
    /// VM supports unrestricted class redefinition.
    pub can_unrestrictedly_redefine_classes: bool,
    /// VM supports `StackFrame.PopFrames`.
    pub can_pop_frames: bool,
    /// VM supports `InstanceOnly` event modifiers.
    pub can_use_instance_filters: bool,
    /// VM supports `ReferenceType.SourceDebugExtension`.
    pub can_get_source_debug_extension: bool,
    /// VM supports requesting `VM_DEATH` events.
    pub can_request_vm_death_event: bool,
    /// VM supports `VirtualMachine.SetDefaultStratum`.
    pub can_set_default_stratum: bool,
    /// VM supports `InstanceCounts`, `Instances`, and `ReferringObjects`.
    pub can_get_instance_info: bool,
    /// VM supports monitor contention and wait events.
    pub can_request_monitor_events: bool,
    /// VM supports `ThreadReference.OwnedMonitorsStackDepthInfo`.
    pub can_get_monitor_frame_info: bool,
    /// VM supports `SourceNameMatch` event modifiers.
    pub can_use_source_name_filters: bool,
    /// VM supports `ReferenceType.ConstantPool`.
    pub can_get_constant_pool: bool,
    /// VM supports `ThreadReference.ForceEarlyReturn`.
    pub can_force_early_return: bool,
}

/// Reply from `VirtualMachine.ClassPaths` (1, 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassPaths {
    /// Base directory for relative paths.
    pub base_dir: String,
    /// Application classpath entries.
    pub classpaths: Vec<String>,
    /// Bootstrap classpath entries.
    pub boot_classpaths: Vec<String>,
}

/// Field descriptor returned by `ReferenceType.Fields` (2, 4) and `FieldsWithGeneric` (2, 14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldInfo {
    /// Field ID.
    pub field_id: u64,
    /// Field name.
    pub name: String,
    /// JNI field type signature.
    pub signature: String,
    /// Optional generic signature.
    pub generic_signature: String,
    /// JVM access modifier bitmask.
    pub mod_bits: u32,
}

impl FieldInfo {
    /// Returns `true` if `ACC_STATIC` (`0x0008`) is set.
    #[must_use]
    pub fn is_static(&self) -> bool {
        (self.mod_bits & 0x0008) != 0
    }
}

/// Method descriptor returned by `ReferenceType.Methods` (2, 5) and `MethodsWithGeneric` (2, 15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodInfo {
    /// Method ID.
    pub method_id: u64,
    /// Method name (`<init>` for constructors, `<clinit>` for static initializers).
    pub name: String,
    /// JNI method descriptor (e.g. `([Ljava/lang/String;)V`).
    pub signature: String,
    /// Optional generic signature.
    pub generic_signature: String,
    /// JVM access modifier bitmask.
    pub mod_bits: u32,
}

impl MethodInfo {
    /// Returns `true` if `ACC_STATIC` (`0x0008`) is set.
    #[must_use]
    pub fn is_static(&self) -> bool {
        (self.mod_bits & 0x0008) != 0
    }
}

/// Nested or visible reference type pair (`ref_type_tag`, `type_id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NestedTypeInfo {
    /// Reference type kind.
    pub ref_type_tag: TypeTag,
    /// Reference type ID.
    pub type_id: u64,
}

/// Constant pool reply from `ReferenceType.ConstantPool` (2, 18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantPoolInfo {
    /// Number of constant pool entries (`constant_pool_count`).
    pub count: i32,
    /// Raw constant pool bytes in class file format.
    pub bytes: Vec<u8>,
}

/// Line table entry returned by `Method.LineTable` (6, 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineEntry {
    /// Starting bytecode index for `line_number`.
    pub line_code_index: i64,
    /// 1-based source line number.
    pub line_number: i32,
}

/// Reply from `Method.LineTable` (6, 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineTable {
    /// Lowest valid code index for the method (or `-1` if native/abstract).
    pub start: i64,
    /// Highest valid code index for the method (or `-1` if native/abstract).
    pub end: i64,
    /// Mapping from bytecode indices to source lines.
    pub lines: Vec<LineEntry>,
}

impl LineTable {
    /// Resolves the 1-based source line number covering bytecode `code_index`.
    #[must_use]
    pub fn line_for_bci(&self, code_index: u64) -> Option<i32> {
        let bci = i64::try_from(code_index).ok()?;
        let mut best: Option<LineEntry> = None;
        for &entry in &self.lines {
            if entry.line_code_index <= bci
                && best.is_none_or(|prev| entry.line_code_index >= prev.line_code_index)
            {
                best = Some(entry);
            }
        }
        best.map(|e| e.line_number)
    }

    /// Resolves the first bytecode index matching source `line_number`.
    #[must_use]
    pub fn bci_for_line(&self, line_number: i32) -> Option<u64> {
        self.lines
            .iter()
            .find(|entry| entry.line_number == line_number)
            .and_then(|entry| u64::try_from(entry.line_code_index).ok())
    }
}

/// Local variable slot descriptor returned by `Method.VariableTable` (6, 2) and
/// `VariableTableWithGeneric` (6, 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableSlot {
    /// First bytecode index where the variable is live.
    pub code_index: u64,
    /// Variable name.
    pub name: String,
    /// JNI type signature.
    pub signature: String,
    /// Optional generic signature.
    pub generic_signature: String,
    /// Bytecode range length where the variable is live.
    pub length: u32,
    /// Local variable table slot index.
    pub slot: i32,
}

impl VariableSlot {
    /// Returns `true` if this variable is in scope at bytecode offset `bci`.
    #[must_use]
    pub fn is_live_at(&self, bci: u64) -> bool {
        let end = self.code_index.saturating_add(u64::from(self.length));
        bci >= self.code_index && (bci < end || (self.length == 0 && bci == self.code_index))
    }
}

/// Reply from `Method.VariableTable` (6, 2) and `VariableTableWithGeneric` (6, 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableTable {
    /// Number of parameter slots (including `this` for instance methods).
    pub arg_cnt: i32,
    /// Local variable slots.
    pub slots: Vec<VariableSlot>,
}

/// Result of a JDWP method invocation (`ClassType`, `InterfaceType`, or `ObjectReference`).
#[derive(Debug, Clone, PartialEq)]
pub struct InvokeResult {
    /// Value returned by the invoked method.
    pub return_value: TaggedValue,
    /// Uncaught exception thrown by the method (`object_id == 0` if none).
    pub exception: TaggedObjectId,
}

/// Result of `ClassType.NewInstance` (3, 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInstanceResult {
    /// Newly allocated object (`object_id == 0` if an exception was thrown).
    pub new_object: TaggedObjectId,
    /// Uncaught exception thrown by the constructor (`object_id == 0` if none).
    pub exception: TaggedObjectId,
}

/// Reply from `ObjectReference.MonitorInfo` (9, 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    /// Thread ID currently owning the monitor (`0` if unowned).
    pub owner: u64,
    /// Re-entrant lock acquisition count.
    pub entry_count: i32,
    /// Threads currently waiting for the monitor.
    pub waiters: Vec<u64>,
}

/// Reply from `ThreadReference.Status` (11, 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadStatusInfo {
    /// Thread execution status.
    pub thread_status: ThreadStatus,
    /// Suspend status flags (`SUSPEND_STATUS_SUSPENDED` when suspended).
    pub suspend_status: u32,
}

/// Stack frame entry returned by `ThreadReference.Frames` (11, 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// Unique frame ID (valid while the thread remains suspended).
    pub frame_id: u64,
    /// Bytecode location of the frame.
    pub location: Location,
}

/// Entry returned by `ThreadReference.OwnedMonitorsStackDepthInfo` (11, 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorStackDepthInfo {
    /// Owned monitor object.
    pub monitor: TaggedObjectId,
    /// Stack depth at which the monitor was acquired (`-1` if unknown).
    pub stack_depth: i32,
}

/// Reply from `ThreadGroupReference.Children` (12, 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadGroupChildren {
    /// Live child threads directly in this thread group.
    pub child_threads: Vec<u64>,
    /// Child thread groups directly in this thread group.
    pub child_groups: Vec<u64>,
}

#[cfg(not(target_family = "wasm"))]
type PendingMap = HashMap<u32, Sender<Result<ReplyPacket>>>;

/// Multiplexed JDWP protocol client supporting all 18 command sets and asynchronous events.
pub struct JdwpClient {
    writer: Mutex<Box<dyn TransportWriter>>,
    next_id: AtomicU32,
    id_sizes: Arc<RwLock<IdSizes>>,
    disconnected: Arc<AtomicBool>,
    dbgtrace: AtomicU32,
    #[cfg(not(target_family = "wasm"))]
    pending: Arc<Mutex<PendingMap>>,
    #[cfg(not(target_family = "wasm"))]
    raw_events_rx: Mutex<Receiver<Vec<u8>>>,
    #[cfg(not(target_family = "wasm"))]
    _reader_thread: Option<thread::JoinHandle<()>>,
    #[cfg(target_family = "wasm")]
    reader: Mutex<Box<dyn TransportReader>>,
    #[cfg(target_family = "wasm")]
    raw_events: Mutex<VecDeque<Vec<u8>>>,
}

impl fmt::Debug for JdwpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JdwpClient")
            .field("id_sizes", &self.id_sizes())
            .field("disconnected", &self.is_disconnected())
            .finish_non_exhaustive()
    }
}

impl JdwpClient {
    /// Connects a JDWP client over `transport` and immediately negotiates [`IdSizes`] via
    /// `VirtualMachine.IDSizes`.
    ///
    /// # Errors
    /// Returns [`Error`] if splitting the transport or querying `VirtualMachine.IDSizes` fails.
    pub fn connect(transport: Box<dyn Transport>) -> Result<Self> {
        let client = Self::from_transport(transport, IdSizes::default())?;
        let sizes = client.vm_id_sizes()?;
        client.set_id_sizes(sizes);
        Ok(client)
    }

    /// Creates a JDWP client over `transport` using explicit `id_sizes` without issuing
    /// `VirtualMachine.IDSizes` automatically.
    ///
    /// # Errors
    /// Returns [`Error`] if splitting the transport fails.
    pub fn from_transport(transport: Box<dyn Transport>, id_sizes: IdSizes) -> Result<Self> {
        let (reader, writer) = transport.split()?;
        let id_sizes_arc = Arc::new(RwLock::new(id_sizes));
        let disconnected = Arc::new(AtomicBool::new(false));

        #[cfg(not(target_family = "wasm"))]
        {
            let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
            let (raw_events_tx, raw_events_rx) = channel::<Vec<u8>>();
            let pending_bg = Arc::clone(&pending);
            let disconnected_bg = Arc::clone(&disconnected);

            let handle = thread::spawn(move || {
                let mut reader = reader;
                loop {
                    match reader.read_packet() {
                        Ok(Packet::Reply(reply)) => {
                            let tx = pending_bg
                                .lock()
                                .ok()
                                .and_then(|mut map| map.remove(&reply.id));
                            if let Some(sender) = tx {
                                let _ = sender.send(Ok(reply));
                            }
                        }
                        Ok(Packet::Command(cmd)) => {
                            if cmd.command_set == CommandSet::Event.as_u8() && cmd.command == 100 {
                                let _ = raw_events_tx.send(cmd.data);
                            }
                        }
                        Err(err) => {
                            disconnected_bg.store(true, Ordering::SeqCst);
                            fail_all_pending(&pending_bg, &err);
                            break;
                        }
                    }
                }
            });

            Ok(Self {
                writer: Mutex::new(writer),
                next_id: AtomicU32::new(1),
                id_sizes: id_sizes_arc,
                disconnected,
                dbgtrace: AtomicU32::new(0),
                pending,
                raw_events_rx: Mutex::new(raw_events_rx),
                _reader_thread: Some(handle),
            })
        }

        #[cfg(target_family = "wasm")]
        {
            Ok(Self {
                writer: Mutex::new(writer),
                next_id: AtomicU32::new(1),
                id_sizes: id_sizes_arc,
                disconnected,
                dbgtrace: AtomicU32::new(0),
                reader: Mutex::new(reader),
                raw_events: Mutex::new(VecDeque::new()),
            })
        }
    }

    /// Returns the currently configured [`IdSizes`].
    #[must_use]
    pub fn id_sizes(&self) -> IdSizes {
        self.id_sizes.read().map_or_default(|guard| *guard)
    }

    /// Updates the [`IdSizes`] used for encoding commands and decoding replies/events.
    pub fn set_id_sizes(&self, sizes: IdSizes) {
        if let Ok(mut guard) = self.id_sizes.write() {
            *guard = sizes;
        }
    }

    /// Returns `true` if the underlying JDWP transport has disconnected.
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::SeqCst)
    }

    /// Sets the JDWP debug trace flag mask (matching `jdb -dbgtrace`).
    pub fn set_dbgtrace(&self, flags: u32) {
        self.dbgtrace.store(flags, Ordering::Relaxed);
    }

    /// Returns the active debug trace flag mask.
    #[must_use]
    pub fn dbgtrace(&self) -> u32 {
        self.dbgtrace.load(Ordering::Relaxed)
    }

    /// Sends a raw JDWP command and waits for its correlated [`ReplyPacket`].
    ///
    /// Returns [`Error::Jdwp`] if the reply carries a non-zero JDWP error code.
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`], [`Error::Io`], [`Error::Protocol`], or [`Error::Jdwp`].
    pub fn send_command(
        &self,
        command_set: CommandSet,
        command: u8,
        data: Vec<u8>,
    ) -> Result<ReplyPacket> {
        let reply = self.send_command_raw(command_set, command, data)?;
        if !reply.error_code.is_ok() {
            return Err(Error::Jdwp(reply.error_code));
        }
        Ok(reply)
    }

    /// Sends a raw JDWP command and returns the raw [`ReplyPacket`] without converting non-zero
    /// error codes into `Err`.
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`], [`Error::Io`], or [`Error::Protocol`].
    pub fn send_command_raw(
        &self,
        command_set: CommandSet,
        command: u8,
        data: Vec<u8>,
    ) -> Result<ReplyPacket> {
        if self.is_disconnected() {
            return Err(Error::Disconnected);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let packet = Packet::Command(CommandPacket::new(id, command_set, command, data));

        #[cfg(not(target_family = "wasm"))]
        {
            let (tx, rx) = channel();
            {
                let mut pending = self
                    .pending
                    .lock()
                    .map_err(|_| Error::Protocol("JDWP pending table lock poisoned".to_string()))?;
                if self.is_disconnected() {
                    return Err(Error::Disconnected);
                }
                pending.insert(id, tx);
            }

            let write_res = {
                let mut writer = self
                    .writer
                    .lock()
                    .map_err(|_| Error::Protocol("JDWP writer lock poisoned".to_string()))?;
                writer.write_packet(&packet)
            };
            if let Err(err) = write_res {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                if matches!(err, Error::Disconnected) {
                    self.disconnected.store(true, Ordering::SeqCst);
                }
                return Err(err);
            }

            rx.recv().map_err(|_| Error::Disconnected)?
        }

        #[cfg(target_family = "wasm")]
        {
            {
                let mut writer = self
                    .writer
                    .lock()
                    .map_err(|_| Error::Protocol("JDWP writer lock poisoned".to_string()))?;
                writer.write_packet(&packet)?;
            }
            let mut reader = self
                .reader
                .lock()
                .map_err(|_| Error::Protocol("JDWP reader lock poisoned".to_string()))?;
            loop {
                match reader.read_packet() {
                    Ok(Packet::Reply(reply)) if reply.id == id => return Ok(reply),
                    Ok(Packet::Reply(_)) => {}
                    Ok(Packet::Command(cmd)) => {
                        if cmd.command_set == CommandSet::Event.as_u8()
                            && cmd.command == 100
                            && let Ok(mut queue) = self.raw_events.lock()
                        {
                            queue.push_back(cmd.data);
                        }
                    }
                    Err(err) => {
                        self.disconnected.store(true, Ordering::SeqCst);
                        return Err(err);
                    }
                }
            }
        }
    }

    /// Blocks until the next asynchronous `Event.Composite` arrives from the target VM.
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`] if the VM connection closes, or [`Error::Protocol`] if the
    /// event payload is malformed.
    pub fn recv_event(&self) -> Result<CompositeEvent> {
        #[cfg(not(target_family = "wasm"))]
        {
            let rx = self
                .raw_events_rx
                .lock()
                .map_err(|_| Error::Protocol("JDWP event queue lock poisoned".to_string()))?;
            let raw = rx.recv().map_err(|_| Error::Disconnected)?;
            let mut reader = PacketReader::new(&raw, self.id_sizes());
            reader.read_composite_event()
        }

        #[cfg(target_family = "wasm")]
        {
            let queued = self
                .raw_events
                .lock()
                .map_err(|_| Error::Protocol("JDWP event queue lock poisoned".to_string()))?
                .pop_front();
            if let Some(raw) = queued {
                let mut reader = PacketReader::new(&raw, self.id_sizes());
                return reader.read_composite_event();
            }
            let mut reader = self
                .reader
                .lock()
                .map_err(|_| Error::Protocol("JDWP reader lock poisoned".to_string()))?;
            loop {
                match reader.read_packet()? {
                    Packet::Command(cmd)
                        if cmd.command_set == CommandSet::Event.as_u8() && cmd.command == 100 =>
                    {
                        let mut pr = PacketReader::new(&cmd.data, self.id_sizes());
                        return pr.read_composite_event();
                    }
                    _ => {}
                }
            }
        }
    }

    /// Waits up to `timeout` for the next `Event.Composite`, returning `Ok(None)` on timeout.
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`] if the VM connection closes, or [`Error::Protocol`] if the
    /// event payload is malformed.
    pub fn recv_event_timeout(&self, timeout: Duration) -> Result<Option<CompositeEvent>> {
        #[cfg(not(target_family = "wasm"))]
        {
            let rx = self
                .raw_events_rx
                .lock()
                .map_err(|_| Error::Protocol("JDWP event queue lock poisoned".to_string()))?;
            match rx.recv_timeout(timeout) {
                Ok(raw) => {
                    let mut reader = PacketReader::new(&raw, self.id_sizes());
                    Ok(Some(reader.read_composite_event()?))
                }
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(Error::Disconnected),
            }
        }

        #[cfg(target_family = "wasm")]
        {
            let _ = timeout;
            self.try_recv_event()
        }
    }

    /// Non-blocking poll for an already-queued `Event.Composite`.
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`] if the VM connection has closed and the queue is empty, or
    /// [`Error::Protocol`] if the event payload is malformed.
    pub fn try_recv_event(&self) -> Result<Option<CompositeEvent>> {
        #[cfg(not(target_family = "wasm"))]
        {
            let rx = self
                .raw_events_rx
                .lock()
                .map_err(|_| Error::Protocol("JDWP event queue lock poisoned".to_string()))?;
            match rx.try_recv() {
                Ok(raw) => {
                    let mut reader = PacketReader::new(&raw, self.id_sizes());
                    Ok(Some(reader.read_composite_event()?))
                }
                Err(TryRecvError::Empty) => Ok(None),
                Err(TryRecvError::Disconnected) => Err(Error::Disconnected),
            }
        }

        #[cfg(target_family = "wasm")]
        {
            let raw = self
                .raw_events
                .lock()
                .map_err(|_| Error::Protocol("JDWP event queue lock poisoned".to_string()))?
                .pop_front();
            match raw {
                Some(bytes) => {
                    let mut reader = PacketReader::new(&bytes, self.id_sizes());
                    Ok(Some(reader.read_composite_event()?))
                }
                None => Ok(None),
            }
        }
    }

    // -------------------------------------------------------------------------
    // Command Set 1: VirtualMachine
    // -------------------------------------------------------------------------

    /// `VirtualMachine.Version` (1, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_version(&self) -> Result<VmVersion> {
        let reply = self.send_command(CommandSet::VirtualMachine, 1, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(VmVersion {
            description: r.read_string()?,
            jdwp_major: r.read_i32()?,
            jdwp_minor: r.read_i32()?,
            vm_version: r.read_string()?,
            vm_name: r.read_string()?,
        })
    }

    /// `VirtualMachine.ClassesBySignature` (1, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_classes_by_signature(&self, signature: &str) -> Result<Vec<ClassMatchInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_string(signature)?;
        let reply = self.send_command(CommandSet::VirtualMachine, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(ClassMatchInfo {
                ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
                type_id: r.read_reference_type_id()?,
                status: ClassStatus(r.read_u32()?),
            });
        }
        Ok(out)
    }

    /// `VirtualMachine.AllClasses` (1, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_classes(&self) -> Result<Vec<ClassInfo>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 3, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(ClassInfo {
                ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
                type_id: r.read_reference_type_id()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                status: ClassStatus(r.read_u32()?),
            });
        }
        Ok(out)
    }

    /// `VirtualMachine.AllThreads` (1, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_threads(&self) -> Result<Vec<u64>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 4, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_object_id()?);
        }
        Ok(out)
    }

    /// `VirtualMachine.TopLevelThreadGroups` (1, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_top_level_thread_groups(&self) -> Result<Vec<u64>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 5, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_object_id()?);
        }
        Ok(out)
    }

    /// `VirtualMachine.Dispose` (1, 6).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_dispose(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 6, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.IDSizes` (1, 7).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_id_sizes(&self) -> Result<IdSizes> {
        let reply = self.send_command(CommandSet::VirtualMachine, 7, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let field = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid fieldID size".to_string()))?;
        let method = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid methodID size".to_string()))?;
        let object = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid objectID size".to_string()))?;
        let ref_type = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid referenceTypeID size".to_string()))?;
        let frame = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid frameID size".to_string()))?;
        Ok(IdSizes {
            field_id_size: field,
            method_id_size: method,
            object_id_size: object,
            reference_type_id_size: ref_type,
            frame_id_size: frame,
        })
    }

    /// `VirtualMachine.Suspend` (1, 8).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_suspend(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 8, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.Resume` (1, 9).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_resume(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 9, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.Exit` (1, 10).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_exit(&self, exit_code: i32) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_i32(exit_code);
        let _ = self.send_command(CommandSet::VirtualMachine, 10, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.CreateString` (1, 11).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_create_string(&self, value: &str) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_string(value)?;
        let reply = self.send_command(CommandSet::VirtualMachine, 11, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `VirtualMachine.Capabilities` (1, 12).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_capabilities(&self) -> Result<Capabilities> {
        let reply = self.send_command(CommandSet::VirtualMachine, 12, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_capabilities(&mut r)
    }

    /// `VirtualMachine.ClassPaths` (1, 13).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_class_paths(&self) -> Result<ClassPaths> {
        let reply = self.send_command(CommandSet::VirtualMachine, 13, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let base_dir = r.read_string()?;
        let cp_count = r.read_count()?;
        let mut classpaths = Vec::with_capacity(cp_count);
        for _ in 0..cp_count {
            classpaths.push(r.read_string()?);
        }
        let boot_count = r.read_count()?;
        let mut boot_classpaths = Vec::with_capacity(boot_count);
        for _ in 0..boot_count {
            boot_classpaths.push(r.read_string()?);
        }
        Ok(ClassPaths {
            base_dir,
            classpaths,
            boot_classpaths,
        })
    }

    /// `VirtualMachine.DisposeObjects` (1, 14).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_dispose_objects(&self, requests: &[(u64, i32)]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_count(requests.len())?;
        for &(object_id, ref_cnt) in requests {
            w.write_object_id(object_id)?;
            w.write_i32(ref_cnt);
        }
        let _ = self.send_command(CommandSet::VirtualMachine, 14, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.HoldEvents` (1, 15).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_hold_events(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 15, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.ReleaseEvents` (1, 16).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_release_events(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 16, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.CapabilitiesNew` (1, 17).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_capabilities_new(&self) -> Result<CapabilitiesNew> {
        let reply = self.send_command(CommandSet::VirtualMachine, 17, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let base = read_capabilities(&mut r)?;
        Ok(CapabilitiesNew {
            base,
            can_redefine_classes: r.read_bool()?,
            can_add_method: r.read_bool()?,
            can_unrestrictedly_redefine_classes: r.read_bool()?,
            can_pop_frames: r.read_bool()?,
            can_use_instance_filters: r.read_bool()?,
            can_get_source_debug_extension: r.read_bool()?,
            can_request_vm_death_event: r.read_bool()?,
            can_set_default_stratum: r.read_bool()?,
            can_get_instance_info: r.read_bool()?,
            can_request_monitor_events: r.read_bool()?,
            can_get_monitor_frame_info: r.read_bool()?,
            can_use_source_name_filters: r.read_bool()?,
            can_get_constant_pool: r.read_bool()?,
            can_force_early_return: r.read_bool()?,
        })
    }

    /// `VirtualMachine.RedefineClasses` (1, 18).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_redefine_classes(&self, classes: &[(u64, &[u8])]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_count(classes.len())?;
        for &(ref_type, classfile) in classes {
            w.write_reference_type_id(ref_type)?;
            w.write_count(classfile.len())?;
            w.write_bytes(classfile);
        }
        let _ = self.send_command(CommandSet::VirtualMachine, 18, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.SetDefaultStratum` (1, 19).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_set_default_stratum(&self, stratum_id: &str) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_string(stratum_id)?;
        let _ = self.send_command(CommandSet::VirtualMachine, 19, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.AllClassesWithGeneric` (1, 20).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_classes_with_generic(&self) -> Result<Vec<ClassInfo>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 20, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(ClassInfo {
                ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
                type_id: r.read_reference_type_id()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                status: ClassStatus(r.read_u32()?),
            });
        }
        Ok(out)
    }

    /// `VirtualMachine.AllModules` (1, 22).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_modules(&self) -> Result<Vec<u64>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 22, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_object_id()?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Command Set 2: ReferenceType
    // -------------------------------------------------------------------------

    /// `ReferenceType.Signature` (2, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_signature(&self, ref_type: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ReferenceType.ClassLoader` (2, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_class_loader(&self, ref_type: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ReferenceType.Modifiers` (2, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_modifiers(&self, ref_type: u64) -> Result<u32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_u32()
    }

    /// `ReferenceType.Fields` (2, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_fields(&self, ref_type: u64) -> Result<Vec<FieldInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(FieldInfo {
                field_id: r.read_field_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.Methods` (2, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_methods(&self, ref_type: u64) -> Result<Vec<MethodInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(MethodInfo {
                method_id: r.read_method_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.GetValues` (2, 6) for static fields.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_get_values(
        &self,
        ref_type: u64,
        field_ids: &[u64],
    ) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_count(field_ids.len())?;
        for &fid in field_ids {
            w.write_field_id(fid)?;
        }
        let reply = self.send_command(CommandSet::ReferenceType, 6, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_tagged_value_list(&mut r)
    }

    /// `ReferenceType.SourceFile` (2, 7).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_source_file(&self, ref_type: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 7, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ReferenceType.NestedTypes` (2, 8).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_nested_types(&self, ref_type: u64) -> Result<Vec<NestedTypeInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 8, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_nested_type_list(&mut r)
    }

    /// `ReferenceType.Status` (2, 9).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_status(&self, ref_type: u64) -> Result<ClassStatus> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 9, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(ClassStatus(r.read_u32()?))
    }

    /// `ReferenceType.Interfaces` (2, 10).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_interfaces(&self, ref_type: u64) -> Result<Vec<u64>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 10, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_reference_type_id()?);
        }
        Ok(out)
    }

    /// `ReferenceType.ClassObject` (2, 11).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_class_object(&self, ref_type: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 11, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ReferenceType.SourceDebugExtension` (2, 12).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_source_debug_extension(&self, ref_type: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 12, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ReferenceType.SignatureWithGeneric` (2, 13).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_signature_with_generic(&self, ref_type: u64) -> Result<(String, String)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 13, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((r.read_string()?, r.read_string()?))
    }

    /// `ReferenceType.FieldsWithGeneric` (2, 14).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_fields_with_generic(&self, ref_type: u64) -> Result<Vec<FieldInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 14, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(FieldInfo {
                field_id: r.read_field_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.MethodsWithGeneric` (2, 15).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_methods_with_generic(&self, ref_type: u64) -> Result<Vec<MethodInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 15, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(MethodInfo {
                method_id: r.read_method_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.ClassFileVersion` (2, 17).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_class_file_version(&self, ref_type: u64) -> Result<(i32, i32)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 17, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((r.read_i32()?, r.read_i32()?))
    }

    /// `ReferenceType.ConstantPool` (2, 18).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_constant_pool(&self, ref_type: u64) -> Result<ConstantPoolInfo> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 18, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_i32()?;
        let len = r.read_count()?;
        let bytes = r.read_bytes(len)?.to_vec();
        Ok(ConstantPoolInfo { count, bytes })
    }

    /// `ReferenceType.Module` (2, 19).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_module(&self, ref_type: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 19, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    // -------------------------------------------------------------------------
    // Command Set 3: ClassType
    // -------------------------------------------------------------------------

    /// `ClassType.Superclass` (3, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_superclass(&self, class_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        let reply = self.send_command(CommandSet::ClassType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_reference_type_id()
    }

    /// `ClassType.SetValues` (3, 2) for static fields.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_set_values(&self, class_id: u64, values: &[(u64, UntaggedValue)]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        w.write_count(values.len())?;
        for (field_id, value) in values {
            w.write_field_id(*field_id)?;
            w.write_untagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::ClassType, 2, w.into_bytes())?;
        Ok(())
    }

    /// `ClassType.InvokeMethod` (3, 3) for static method invocation.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_invoke_method(
        &self,
        class_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<InvokeResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        w.write_object_id(thread_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::ClassType, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(InvokeResult {
            return_value: r.read_tagged_value()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    /// `ClassType.NewInstance` (3, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_new_instance(
        &self,
        class_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<NewInstanceResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        w.write_object_id(thread_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::ClassType, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(NewInstanceResult {
            new_object: r.read_tagged_object_id()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    // -------------------------------------------------------------------------
    // Command Set 4: ArrayType
    // -------------------------------------------------------------------------

    /// `ArrayType.NewInstance` (4, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn array_type_new_instance(
        &self,
        array_type_id: u64,
        length: i32,
    ) -> Result<TaggedObjectId> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(array_type_id)?;
        w.write_i32(length);
        let reply = self.send_command(CommandSet::ArrayType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_tagged_object_id()
    }

    // -------------------------------------------------------------------------
    // Command Set 5: InterfaceType
    // -------------------------------------------------------------------------

    /// `InterfaceType.InvokeMethod` (5, 1) for static interface methods.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn interface_invoke_method(
        &self,
        interface_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<InvokeResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(interface_id)?;
        w.write_object_id(thread_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::InterfaceType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(InvokeResult {
            return_value: r.read_tagged_value()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    // -------------------------------------------------------------------------
    // Command Set 6: Method
    // -------------------------------------------------------------------------

    /// `Method.LineTable` (6, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_line_table(&self, ref_type: u64, method_id: u64) -> Result<LineTable> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let start = r.read_i64()?;
        let end = r.read_i64()?;
        let count = r.read_count()?;
        let mut lines = Vec::with_capacity(count);
        for _ in 0..count {
            lines.push(LineEntry {
                line_code_index: r.read_i64()?,
                line_number: r.read_i32()?,
            });
        }
        Ok(LineTable { start, end, lines })
    }

    /// `Method.VariableTable` (6, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_variable_table(&self, ref_type: u64, method_id: u64) -> Result<VariableTable> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let arg_cnt = r.read_i32()?;
        let count = r.read_count()?;
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(VariableSlot {
                code_index: r.read_u64()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                length: r.read_u32()?,
                slot: r.read_i32()?,
            });
        }
        Ok(VariableTable { arg_cnt, slots })
    }

    /// `Method.Bytecodes` (6, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_bytecodes(&self, ref_type: u64, method_id: u64) -> Result<Vec<u8>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let len = r.read_count()?;
        Ok(r.read_bytes(len)?.to_vec())
    }

    /// `Method.IsObsolete` (6, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_is_obsolete(&self, ref_type: u64, method_id: u64) -> Result<bool> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_bool()
    }

    /// `Method.VariableTableWithGeneric` (6, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_variable_table_with_generic(
        &self,
        ref_type: u64,
        method_id: u64,
    ) -> Result<VariableTable> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let arg_cnt = r.read_i32()?;
        let count = r.read_count()?;
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(VariableSlot {
                code_index: r.read_u64()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                length: r.read_u32()?,
                slot: r.read_i32()?,
            });
        }
        Ok(VariableTable { arg_cnt, slots })
    }

    // -------------------------------------------------------------------------
    // Command Set 9: ObjectReference
    // -------------------------------------------------------------------------

    /// `ObjectReference.ReferenceType` (9, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_reference_type(&self, object_id: u64) -> Result<(TypeTag, u64)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let reply = self.send_command(CommandSet::ObjectReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((TypeTag::from_u8(r.read_u8()?)?, r.read_reference_type_id()?))
    }

    /// `ObjectReference.GetValues` (9, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_get_values(&self, object_id: u64, field_ids: &[u64]) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        w.write_count(field_ids.len())?;
        for &fid in field_ids {
            w.write_field_id(fid)?;
        }
        let reply = self.send_command(CommandSet::ObjectReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_tagged_value_list(&mut r)
    }

    /// `ObjectReference.SetValues` (9, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_set_values(&self, object_id: u64, values: &[(u64, UntaggedValue)]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        w.write_count(values.len())?;
        for (field_id, value) in values {
            w.write_field_id(*field_id)?;
            w.write_untagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::ObjectReference, 3, w.into_bytes())?;
        Ok(())
    }

    /// `ObjectReference.MonitorInfo` (9, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_monitor_info(&self, object_id: u64) -> Result<MonitorInfo> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let reply = self.send_command(CommandSet::ObjectReference, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let owner = r.read_object_id()?;
        let entry_count = r.read_i32()?;
        let count = r.read_count()?;
        let mut waiters = Vec::with_capacity(count);
        for _ in 0..count {
            waiters.push(r.read_object_id()?);
        }
        Ok(MonitorInfo {
            owner,
            entry_count,
            waiters,
        })
    }

    /// `ObjectReference.InvokeMethod` (9, 6).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_invoke_method(
        &self,
        object_id: u64,
        thread_id: u64,
        class_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<InvokeResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        w.write_object_id(thread_id)?;
        w.write_reference_type_id(class_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::ObjectReference, 6, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(InvokeResult {
            return_value: r.read_tagged_value()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    /// `ObjectReference.DisableCollection` (9, 7).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_disable_collection(&self, object_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let _ = self.send_command(CommandSet::ObjectReference, 7, w.into_bytes())?;
        Ok(())
    }

    /// `ObjectReference.EnableCollection` (9, 8).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_enable_collection(&self, object_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let _ = self.send_command(CommandSet::ObjectReference, 8, w.into_bytes())?;
        Ok(())
    }

    /// `ObjectReference.IsCollected` (9, 9).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn object_is_collected(&self, object_id: u64) -> Result<bool> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let reply = self.send_command(CommandSet::ObjectReference, 9, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_bool()
    }

    // -------------------------------------------------------------------------
    // Command Set 10: StringReference
    // -------------------------------------------------------------------------

    /// `StringReference.Value` (10, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn string_value(&self, string_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(string_id)?;
        let reply = self.send_command(CommandSet::StringReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    // -------------------------------------------------------------------------
    // Command Set 11: ThreadReference
    // -------------------------------------------------------------------------

    /// `ThreadReference.Name` (11, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_name(&self, thread_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ThreadReference.Suspend` (11, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_suspend(&self, thread_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 2, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.Resume` (11, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_resume(&self, thread_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 3, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.Status` (11, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_status(&self, thread_id: u64) -> Result<ThreadStatusInfo> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(ThreadStatusInfo {
            thread_status: ThreadStatus::from_i32(r.read_i32()?)?,
            suspend_status: r.read_u32()?,
        })
    }

    /// `ThreadReference.ThreadGroup` (11, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_group(&self, thread_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ThreadReference.Frames` (11, 6). Pass `length = -1` to fetch all remaining frames.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_frames(
        &self,
        thread_id: u64,
        start_frame: i32,
        length: i32,
    ) -> Result<Vec<FrameInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_i32(start_frame);
        w.write_i32(length);
        let reply = self.send_command(CommandSet::ThreadReference, 6, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            frames.push(FrameInfo {
                frame_id: r.read_frame_id()?,
                location: r.read_location()?,
            });
        }
        Ok(frames)
    }

    /// `ThreadReference.FrameCount` (11, 7).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_frame_count(&self, thread_id: u64) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 7, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `ThreadReference.OwnedMonitors` (11, 8).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_owned_monitors(&self, thread_id: u64) -> Result<Vec<TaggedObjectId>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 8, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_tagged_object_id()?);
        }
        Ok(out)
    }

    /// `ThreadReference.CurrentContendedMonitor` (11, 9).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_current_contended_monitor(&self, thread_id: u64) -> Result<TaggedObjectId> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 9, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_tagged_object_id()
    }

    /// `ThreadReference.Stop` (11, 10).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_stop(&self, thread_id: u64, throwable_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_object_id(throwable_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 10, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.Interrupt` (11, 11).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_interrupt(&self, thread_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 11, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.SuspendCount` (11, 12).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_suspend_count(&self, thread_id: u64) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 12, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `ThreadReference.OwnedMonitorsStackDepthInfo` (11, 13).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_owned_monitors_stack_depth_info(
        &self,
        thread_id: u64,
    ) -> Result<Vec<MonitorStackDepthInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 13, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(MonitorStackDepthInfo {
                monitor: r.read_tagged_object_id()?,
                stack_depth: r.read_i32()?,
            });
        }
        Ok(out)
    }

    /// `ThreadReference.ForceEarlyReturn` (11, 14).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_force_early_return(&self, thread_id: u64, value: &TaggedValue) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_tagged_value(value)?;
        let _ = self.send_command(CommandSet::ThreadReference, 14, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.IsVirtual` (11, 15).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_is_virtual(&self, thread_id: u64) -> Result<bool> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 15, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_bool()
    }

    // -------------------------------------------------------------------------
    // Command Set 12: ThreadGroupReference
    // -------------------------------------------------------------------------

    /// `ThreadGroupReference.Name` (12, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_group_name(&self, group_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(group_id)?;
        let reply = self.send_command(CommandSet::ThreadGroupReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ThreadGroupReference.Parent` (12, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_group_parent(&self, group_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(group_id)?;
        let reply = self.send_command(CommandSet::ThreadGroupReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ThreadGroupReference.Children` (12, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn thread_group_children(&self, group_id: u64) -> Result<ThreadGroupChildren> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(group_id)?;
        let reply = self.send_command(CommandSet::ThreadGroupReference, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let t_count = r.read_count()?;
        let mut child_threads = Vec::with_capacity(t_count);
        for _ in 0..t_count {
            child_threads.push(r.read_object_id()?);
        }
        let g_count = r.read_count()?;
        let mut child_groups = Vec::with_capacity(g_count);
        for _ in 0..g_count {
            child_groups.push(r.read_object_id()?);
        }
        Ok(ThreadGroupChildren {
            child_threads,
            child_groups,
        })
    }

    // -------------------------------------------------------------------------
    // Command Set 13: ArrayReference
    // -------------------------------------------------------------------------

    /// `ArrayReference.Length` (13, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn array_length(&self, array_id: u64) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(array_id)?;
        let reply = self.send_command(CommandSet::ArrayReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `ArrayReference.GetValues` (13, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn array_get_values(
        &self,
        array_id: u64,
        first_index: i32,
        length: i32,
    ) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(array_id)?;
        w.write_i32(first_index);
        w.write_i32(length);
        let reply = self.send_command(CommandSet::ArrayReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_array_region()
    }

    /// `ArrayReference.SetValues` (13, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn array_set_values(
        &self,
        array_id: u64,
        first_index: i32,
        values: &[UntaggedValue],
    ) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(array_id)?;
        w.write_i32(first_index);
        w.write_count(values.len())?;
        for value in values {
            w.write_untagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::ArrayReference, 3, w.into_bytes())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Command Set 14: ClassLoaderReference
    // -------------------------------------------------------------------------

    /// `ClassLoaderReference.VisibleClasses` (14, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_loader_visible_classes(&self, loader_id: u64) -> Result<Vec<NestedTypeInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(loader_id)?;
        let reply = self.send_command(CommandSet::ClassLoaderReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_nested_type_list(&mut r)
    }

    // -------------------------------------------------------------------------
    // Command Set 15: EventRequest
    // -------------------------------------------------------------------------

    /// `EventRequest.Set` (15, 1). Returns the assigned `requestID`.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn event_request_set(
        &self,
        event_kind: EventKind,
        suspend_policy: SuspendPolicy,
        modifiers: &[EventModifier],
    ) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_u8(event_kind.as_u8());
        w.write_u8(suspend_policy.as_u8());
        w.write_count(modifiers.len())?;
        for modifier in modifiers {
            w.write_event_modifier(modifier)?;
        }
        let reply = self.send_command(CommandSet::EventRequest, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `EventRequest.Clear` (15, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn event_request_clear(&self, event_kind: EventKind, request_id: i32) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_u8(event_kind.as_u8());
        w.write_i32(request_id);
        let _ = self.send_command(CommandSet::EventRequest, 2, w.into_bytes())?;
        Ok(())
    }

    /// `EventRequest.ClearAllBreakpoints` (15, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn event_request_clear_all_breakpoints(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::EventRequest, 3, Vec::new())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Command Set 16: StackFrame
    // -------------------------------------------------------------------------

    /// `StackFrame.GetValues` (16, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_get_values(
        &self,
        thread_id: u64,
        frame_id: u64,
        slots: &[(i32, Tag)],
    ) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        w.write_count(slots.len())?;
        for &(slot, sig_byte) in slots {
            w.write_i32(slot);
            w.write_u8(sig_byte.as_u8());
        }
        let reply = self.send_command(CommandSet::StackFrame, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_tagged_value_list(&mut r)
    }

    /// `StackFrame.SetValues` (16, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_set_values(
        &self,
        thread_id: u64,
        frame_id: u64,
        slot_values: &[(i32, TaggedValue)],
    ) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        w.write_count(slot_values.len())?;
        for (slot, value) in slot_values {
            w.write_i32(*slot);
            w.write_tagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::StackFrame, 2, w.into_bytes())?;
        Ok(())
    }

    /// `StackFrame.ThisObject` (16, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_this_object(&self, thread_id: u64, frame_id: u64) -> Result<TaggedObjectId> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        let reply = self.send_command(CommandSet::StackFrame, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_tagged_object_id()
    }

    /// `StackFrame.PopFrames` (16, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_pop_frames(&self, thread_id: u64, frame_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        let _ = self.send_command(CommandSet::StackFrame, 4, w.into_bytes())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Command Set 17: ClassObjectReference
    // -------------------------------------------------------------------------

    /// `ClassObjectReference.ReflectedType` (17, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_object_reflected_type(&self, class_object_id: u64) -> Result<(TypeTag, u64)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(class_object_id)?;
        let reply = self.send_command(CommandSet::ClassObjectReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((TypeTag::from_u8(r.read_u8()?)?, r.read_reference_type_id()?))
    }

    // -------------------------------------------------------------------------
    // Command Set 18: ModuleReference
    // -------------------------------------------------------------------------

    /// `ModuleReference.Name` (18, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn module_name(&self, module_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(module_id)?;
        let reply = self.send_command(CommandSet::ModuleReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ModuleReference.ClassLoader` (18, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn module_class_loader(&self, module_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(module_id)?;
        let reply = self.send_command(CommandSet::ModuleReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }
}

#[cfg(not(target_family = "wasm"))]
fn fail_all_pending(pending: &Arc<Mutex<PendingMap>>, err: &Error) {
    let Ok(mut map) = pending.lock() else {
        return;
    };
    let is_disc = matches!(err, Error::Disconnected);
    let reason = err.to_string();
    for (_, sender) in map.drain() {
        let reply_err = if is_disc {
            Error::Disconnected
        } else {
            Error::Protocol(reason.clone())
        };
        let _ = sender.send(Err(reply_err));
    }
}

fn read_capabilities(r: &mut PacketReader<'_>) -> Result<Capabilities> {
    Ok(Capabilities {
        can_watch_field_modification: r.read_bool()?,
        can_watch_field_access: r.read_bool()?,
        can_get_bytecodes: r.read_bool()?,
        can_get_synthetic_attribute: r.read_bool()?,
        can_get_owned_monitor_info: r.read_bool()?,
        can_get_current_contended_monitor: r.read_bool()?,
        can_get_monitor_info: r.read_bool()?,
    })
}

fn read_tagged_value_list(r: &mut PacketReader<'_>) -> Result<Vec<TaggedValue>> {
    let count = r.read_count()?;
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        values.push(r.read_tagged_value()?);
    }
    Ok(values)
}

fn read_nested_type_list(r: &mut PacketReader<'_>) -> Result<Vec<NestedTypeInfo>> {
    let count = r.read_count()?;
    let mut types = Vec::with_capacity(count);
    for _ in 0..count {
        types.push(NestedTypeInfo {
            ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
            type_id: r.read_reference_type_id()?,
        });
    }
    Ok(types)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ErrorCode, Event};
    use crate::transport::InMemoryTransport;

    #[cfg(target_family = "wasm")]
    #[test]
    fn synchronous_client_queues_events_while_waiting_for_a_reply() {
        let (client_end, server_end) = InMemoryTransport::pair();
        let (mut requests, mut responses) = Box::new(server_end).split().expect("split server");
        let sizes = IdSizes::default();
        let event = CompositeEvent {
            suspend_policy: SuspendPolicy::All,
            events: vec![Event::VmStart {
                request_id: 0,
                thread: 101,
            }],
        };
        let mut encoded = PacketWriter::new(sizes);
        encoded.write_composite_event(&event).expect("encode event");
        responses
            .write_packet(&Packet::Command(CommandPacket::new(
                999,
                CommandSet::Event,
                100,
                encoded.into_bytes(),
            )))
            .expect("send event");
        responses
            .write_packet(&Packet::Reply(ReplyPacket::err(
                1,
                ErrorCode::AbsentInformation,
            )))
            .expect("send reply");
        let client = JdwpClient::from_transport(Box::new(client_end), sizes).expect("connect");
        assert!(client.vm_version().is_err());
        assert_eq!(requests.read_packet().expect("version request").id(), 1);
        assert_eq!(client.recv_event().expect("queued event"), event);
        assert!(client.try_recv_event().expect("poll events").is_none());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_client_in_memory_roundtrip_and_events() {
        let (client_end, server_end) = InMemoryTransport::pair();
        let (mut srv_r, mut srv_w) = Box::new(server_end).split().expect("split server");

        let sizes = IdSizes::default();
        let server_thread = thread::spawn(move || {
            // 1. Handle VirtualMachine.IDSizes
            let pkt = srv_r.read_packet().expect("read id_sizes");
            let id = pkt.id();
            let mut w = PacketWriter::new(sizes);
            for _ in 0..5 {
                w.write_i32(8);
            }
            srv_w
                .write_packet(&Packet::Reply(ReplyPacket::ok(id, w.into_bytes())))
                .expect("reply id_sizes");

            // Push an unsolicited VM_START event before answering Version!
            let mut ew = PacketWriter::new(sizes);
            ew.write_composite_event(&CompositeEvent {
                suspend_policy: SuspendPolicy::All,
                events: vec![Event::VmStart {
                    request_id: 0,
                    thread: 101,
                }],
            })
            .expect("encode vm_start");
            srv_w
                .write_packet(&Packet::Command(CommandPacket::new(
                    999,
                    CommandSet::Event,
                    100,
                    ew.into_bytes(),
                )))
                .expect("send vm_start");

            // 2. Handle VirtualMachine.Version
            let pkt = srv_r.read_packet().expect("read version");
            let mut vw = PacketWriter::new(sizes);
            vw.write_string("Mock JVM").expect("desc");
            vw.write_i32(17);
            vw.write_i32(0);
            vw.write_string("17.0").expect("vm_ver");
            vw.write_string("MockVM").expect("vm_name");
            srv_w
                .write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), vw.into_bytes())))
                .expect("reply version");

            // 3. Handle JDWP error reply
            let pkt = srv_r.read_packet().expect("read err cmd");
            srv_w
                .write_packet(&Packet::Reply(ReplyPacket::err(
                    pkt.id(),
                    ErrorCode::AbsentInformation,
                )))
                .expect("reply err");
        });

        let client = JdwpClient::connect(Box::new(client_end)).expect("connect");
        assert_eq!(client.id_sizes(), sizes);

        let version = client.vm_version().expect("vm_version");
        assert_eq!(version.vm_name, "MockVM");
        assert_eq!(version.jdwp_major, 17);

        let event = client
            .recv_event_timeout(Duration::from_secs(2))
            .expect("recv event")
            .expect("vm_start present");
        assert_eq!(event.events.len(), 1);
        assert!(matches!(
            event.events.first(),
            Some(Event::VmStart { thread: 101, .. })
        ));

        let err = client.ref_type_source_file(1).unwrap_err();
        assert!(matches!(err, Error::Jdwp(ErrorCode::AbsentInformation)));

        server_thread.join().expect("server thread");
    }
}
