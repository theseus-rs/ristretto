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

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_client_vm_edge_cases_and_ignored_packets() {
        let (client_end, server_end) = InMemoryTransport::pair();
        let (mut srv_r, mut srv_w) = Box::new(server_end).split().expect("split");
        let sizes = IdSizes::default();

        let server = thread::spawn(move || {
            srv_w
                .write_packet(&Packet::Reply(ReplyPacket::ok(9999, Vec::new())))
                .expect("unmatched reply");
            srv_w
                .write_packet(&Packet::Command(CommandPacket::new(
                    8888,
                    CommandSet::VirtualMachine,
                    1,
                    Vec::new(),
                )))
                .expect("non-event cmd");

            for bad_idx in 0..5 {
                let pkt = srv_r.read_packet().expect("id_sizes req");
                let mut w = PacketWriter::new(sizes);
                for j in 0..5 {
                    w.write_i32(if j == bad_idx { -1 } else { 8 });
                }
                srv_w
                    .write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))
                    .expect("reply bad id_sizes");
            }

            let pkt = srv_r.read_packet().expect("class_paths req");
            let mut w = PacketWriter::new(sizes);
            w.write_string("/app").expect("base");
            w.write_i32(1);
            w.write_string("app.jar").expect("cp");
            w.write_i32(1);
            w.write_string("boot.jar").expect("boot");
            srv_w
                .write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))
                .expect("reply class_paths");

            let pkt = srv_r.read_packet().expect("sde req");
            let mut w = PacketWriter::new(sizes);
            w.write_string("SMAP\n").expect("sde");
            srv_w
                .write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))
                .expect("reply sde");
        });

        let client = JdwpClient::from_transport(Box::new(client_end), sizes).expect("client");
        assert!(format!("{client:?}").contains("JdwpClient"));
        client.set_dbgtrace(5);
        assert_eq!(client.dbgtrace(), 5);
        assert!(
            client
                .recv_event_timeout(Duration::from_millis(10))
                .expect("timeout")
                .is_none()
        );
        for _ in 0..5 {
            assert!(matches!(client.vm_id_sizes(), Err(Error::Protocol(_))));
        }
        let cp = client.vm_class_paths().expect("class_paths");
        assert_eq!(cp.boot_classpaths, vec!["boot.jar"]);
        assert_eq!(
            client.ref_type_source_debug_extension(10).expect("sde"),
            "SMAP\n"
        );
        server.join().expect("server join");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_client_try_recv_and_disconnect_pending() {
        let (client_end, server_end) = InMemoryTransport::pair();
        let (mut srv_r, mut srv_w) = Box::new(server_end).split().expect("split");
        let sizes = IdSizes::default();

        let server = thread::spawn(move || {
            let mut ew = PacketWriter::new(sizes);
            ew.write_composite_event(&CompositeEvent {
                suspend_policy: SuspendPolicy::None,
                events: vec![Event::VmDeath { request_id: 0 }],
            })
            .expect("ev");
            srv_w
                .write_packet(&Packet::Command(CommandPacket::new(
                    7777,
                    CommandSet::Event,
                    100,
                    ew.into_bytes(),
                )))
                .expect("send ev");
            let _pkt = srv_r.read_packet().expect("pending cmd");
            drop(srv_w);
            drop(srv_r);
        });

        let client = JdwpClient::from_transport(Box::new(client_end), sizes).expect("client");
        let mut got_event = false;
        for _ in 0..50 {
            if let Some(ev) = client.try_recv_event().expect("try_recv") {
                assert_eq!(ev.events.len(), 1);
                got_event = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(got_event, "expected queued VmDeath event");

        assert!(matches!(client.vm_version(), Err(Error::Disconnected)));
        server.join().expect("server join");

        assert!(client.is_disconnected());
        assert!(matches!(client.vm_version(), Err(Error::Disconnected)));
        assert!(matches!(client.recv_event(), Err(Error::Disconnected)));
        assert!(matches!(
            client.recv_event_timeout(Duration::from_millis(5)),
            Err(Error::Disconnected)
        ));
        assert!(matches!(client.try_recv_event(), Err(Error::Disconnected)));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_client_writer_failure_and_protocol_fail_pending() {
        use crate::transport::TransportReader;

        struct MockTransport {
            reader: Option<Box<dyn TransportReader>>,
            writer: Option<Box<dyn TransportWriter>>,
        }
        impl Transport for MockTransport {
            fn split(
                mut self: Box<Self>,
            ) -> Result<(Box<dyn TransportReader>, Box<dyn TransportWriter>)> {
                Ok((
                    self.reader.take().expect("reader"),
                    self.writer.take().expect("writer"),
                ))
            }
        }
        struct BlockingErrReader(Receiver<()>);
        impl TransportReader for BlockingErrReader {
            fn read_packet(&mut self) -> Result<Packet> {
                let _ = self.0.recv();
                Err(Error::Protocol("corrupt frame".to_string()))
            }
        }
        struct SignalWriter(Sender<()>);
        impl TransportWriter for SignalWriter {
            fn write_packet(&mut self, _packet: &Packet) -> Result<()> {
                let _ = self.0.send(());
                Ok(())
            }
        }
        struct ErrWriter(bool);
        impl TransportWriter for ErrWriter {
            fn write_packet(&mut self, _packet: &Packet) -> Result<()> {
                if self.0 {
                    Err(Error::Disconnected)
                } else {
                    Err(Error::Io(std::io::Error::other("write failed")))
                }
            }
        }

        // Case 1: reader errors with Protocol while a command is pending
        let (tx, rx) = channel();
        let t1 = MockTransport {
            reader: Some(Box::new(BlockingErrReader(rx))),
            writer: Some(Box::new(SignalWriter(tx))),
        };
        let c1 = JdwpClient::from_transport(Box::new(t1), IdSizes::default()).expect("c1");
        assert!(matches!(c1.vm_version(), Err(Error::Protocol(_))));

        // Case 2: writer errors with Io, then Disconnected
        let (_tx2, rx2) = channel();
        let t2 = MockTransport {
            reader: Some(Box::new(BlockingErrReader(rx2))),
            writer: Some(Box::new(ErrWriter(false))),
        };
        let c2 = JdwpClient::from_transport(Box::new(t2), IdSizes::default()).expect("c2");
        assert!(matches!(c2.vm_version(), Err(Error::Io(_))));

        let (_tx3, rx3) = channel();
        let t3 = MockTransport {
            reader: Some(Box::new(BlockingErrReader(rx3))),
            writer: Some(Box::new(ErrWriter(true))),
        };
        let c3 = JdwpClient::from_transport(Box::new(t3), IdSizes::default()).expect("c3");
        assert!(matches!(c3.vm_version(), Err(Error::Disconnected)));
        assert!(c3.is_disconnected());
    }
}
