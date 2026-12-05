//! Multiplexed JDWP client covering all 18 standard JDWP command sets and asynchronous event
//! delivery.

mod runtime;
mod types;
mod vm;

pub use types::{
    Capabilities, CapabilitiesNew, ClassInfo, ClassMatchInfo, ClassPaths, ConstantPoolInfo,
    FieldInfo, FrameInfo, InvokeResult, LineEntry, LineTable, MethodInfo, MonitorInfo,
    MonitorStackDepthInfo, NestedTypeInfo, NewInstanceResult, ThreadGroupChildren,
    ThreadStatusInfo, VariableSlot, VariableTable, VmVersion,
};

use crate::error::{Error, Result};
use crate::protocol::{
    CommandPacket, CommandSet, CompositeEvent, IdSizes, Packet, PacketReader, ReplyPacket,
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
            let raw = self
                .raw_events
                .lock()
                .map_err(|_| Error::Protocol("JDWP event queue lock poisoned".to_string()))?
                .pop_front();
            if let Some(raw) = raw {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ErrorCode, Event, PacketWriter, SuspendPolicy};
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
