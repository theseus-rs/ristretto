//! JDWP transport abstractions, in-memory channels, TCP `dt_socket`, and JVM launcher.

use crate::error::{Error, Result};
use crate::protocol::{HEADER_LEN, JDWP_HANDSHAKE, MAX_PACKET_LEN, Packet};
use std::fmt;
use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, Sender, channel};

#[cfg(not(target_family = "wasm"))]
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::process::{Child, Command, Stdio};
#[cfg(not(target_family = "wasm"))]
use std::thread;
#[cfg(not(target_family = "wasm"))]
use std::time::{Duration, Instant};

/// Read half of a split JDWP [`Transport`].
pub trait TransportReader: Send {
    /// Reads the next framed JDWP [`Packet`].
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`] on clean EOF, or [`Error::Io`] / [`Error::Protocol`] on
    /// transport or framing errors.
    fn read_packet(&mut self) -> Result<Packet>;
}

/// Write half of a split JDWP [`Transport`].
pub trait TransportWriter: Send {
    /// Writes a framed JDWP [`Packet`] and flushes the underlying stream.
    ///
    /// # Errors
    /// Returns [`Error::Disconnected`] or [`Error::Io`] if the peer has closed the connection.
    fn write_packet(&mut self, packet: &Packet) -> Result<()>;
}

/// Bidirectional JDWP packet transport ready for [`crate::JdwpClient`].
pub trait Transport: Send {
    /// Splits the transport into independent reader and writer halves.
    ///
    /// # Errors
    /// Returns [`Error::Io`] if cloning the underlying socket or stream fails.
    fn split(self: Box<Self>) -> Result<(Box<dyn TransportReader>, Box<dyn TransportWriter>)>;
}

/// Framed JDWP reader backed by any [`Read`] stream.
pub struct StreamTransportReader<R: Read + Send> {
    reader: R,
}

impl<R: Read + Send> fmt::Debug for StreamTransportReader<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamTransportReader")
            .finish_non_exhaustive()
    }
}

impl<R: Read + Send> StreamTransportReader<R> {
    /// Wraps `reader` as a JDWP packet reader.
    #[must_use]
    pub fn new(reader: R) -> Self {
        Self { reader }
    }
}

impl<R: Read + Send> TransportReader for StreamTransportReader<R> {
    fn read_packet(&mut self) -> Result<Packet> {
        let mut header = [0u8; HEADER_LEN];
        read_exact_or_disconnect(&mut self.reader, &mut header, false)?;
        let declared_len = usize::try_from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]))
        .map_err(|_| Error::Protocol("JDWP packet length exceeds usize".to_string()))?;
        if !(HEADER_LEN..=MAX_PACKET_LEN).contains(&declared_len) {
            return Err(Error::Protocol(format!(
                "invalid JDWP packet length: {declared_len}"
            )));
        }
        let mut raw = vec![0u8; declared_len];
        if let Some(prefix) = raw.get_mut(..HEADER_LEN) {
            prefix.copy_from_slice(&header);
        }
        if declared_len > HEADER_LEN
            && let Some(payload) = raw.get_mut(HEADER_LEN..)
        {
            read_exact_or_disconnect(&mut self.reader, payload, true)?;
        }
        Packet::decode(&raw)
    }
}

fn read_exact_or_disconnect<R: Read>(
    reader: &mut R,
    mut buf: &mut [u8],
    mut packet_started: bool,
) -> Result<()> {
    while !buf.is_empty() {
        match reader.read(buf) {
            Ok(0) => {
                return if packet_started {
                    Err(Error::Protocol(
                        "unexpected EOF mid-JDWP packet".to_string(),
                    ))
                } else {
                    Err(Error::Disconnected)
                };
            }
            Ok(n) => {
                packet_started = true;
                buf = buf
                    .get_mut(n..)
                    .ok_or_else(|| Error::Protocol("read slice out of bounds".to_string()))?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::UnexpectedEof
                ) =>
            {
                return Err(Error::Disconnected);
            }
            Err(err) => return Err(Error::Io(err)),
        }
    }
    Ok(())
}

/// Framed JDWP writer backed by any [`Write`] stream.
pub struct StreamTransportWriter<W: Write + Send> {
    writer: W,
}

impl<W: Write + Send> fmt::Debug for StreamTransportWriter<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamTransportWriter")
            .finish_non_exhaustive()
    }
}

impl<W: Write + Send> StreamTransportWriter<W> {
    /// Wraps `writer` as a JDWP packet writer.
    #[must_use]
    pub fn new(writer: W) -> Self {
        Self { writer }
    }
}

impl<W: Write + Send> TransportWriter for StreamTransportWriter<W> {
    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        let encoded = packet.encode()?;
        self.writer.write_all(&encoded).map_err(|err| {
            if matches!(
                err.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
            ) {
                Error::Disconnected
            } else {
                Error::Io(err)
            }
        })?;
        self.writer.flush().map_err(Error::Io)
    }
}

/// Performs the client side of the 14-byte `JDWP-Handshake` (send banner, then verify peer reply).
///
/// # Errors
/// Returns [`Error::Handshake`] or [`Error::Io`] if the peer fails to return `JDWP-Handshake`.
pub fn client_handshake<S: Read + Write>(stream: &mut S) -> Result<()> {
    stream.write_all(JDWP_HANDSHAKE)?;
    stream.flush()?;
    let mut reply = [0u8; 14];
    stream.read_exact(&mut reply).map_err(|err| {
        Error::Handshake(format!(
            "failed reading handshake reply from target VM: {err}"
        ))
    })?;
    if &reply != JDWP_HANDSHAKE {
        return Err(Error::Handshake(format!(
            "unexpected handshake reply: {:?}",
            String::from_utf8_lossy(&reply)
        )));
    }
    Ok(())
}

/// Performs the server/listener side of the 14-byte `JDWP-Handshake` (read peer banner, then reply).
///
/// # Errors
/// Returns [`Error::Handshake`] or [`Error::Io`] if the peer does not send `JDWP-Handshake`.
pub fn server_handshake<S: Read + Write>(stream: &mut S) -> Result<()> {
    let mut incoming = [0u8; 14];
    stream.read_exact(&mut incoming).map_err(|err| {
        Error::Handshake(format!(
            "failed reading handshake from connecting VM: {err}"
        ))
    })?;
    if &incoming != JDWP_HANDSHAKE {
        return Err(Error::Handshake(format!(
            "unexpected incoming handshake: {:?}",
            String::from_utf8_lossy(&incoming)
        )));
    }
    stream.write_all(JDWP_HANDSHAKE)?;
    stream.flush()?;
    Ok(())
}

/// In-memory channel-backed JDWP [`Transport`] that works on all targets including `wasm32-wasip3`.
pub struct InMemoryTransport {
    rx: Receiver<Packet>,
    tx: Sender<Packet>,
}

impl fmt::Debug for InMemoryTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InMemoryTransport").finish_non_exhaustive()
    }
}

impl InMemoryTransport {
    /// Creates a connected pair of in-memory transports `(client_end, server_end)`.
    #[must_use]
    pub fn pair() -> (Self, Self) {
        let (a_tx, b_rx) = channel();
        let (b_tx, a_rx) = channel();
        (Self { rx: a_rx, tx: a_tx }, Self { rx: b_rx, tx: b_tx })
    }
}

struct ChannelReader {
    rx: Receiver<Packet>,
}

impl TransportReader for ChannelReader {
    fn read_packet(&mut self) -> Result<Packet> {
        self.rx.recv().map_err(|_| Error::Disconnected)
    }
}

struct ChannelWriter {
    tx: Sender<Packet>,
}

impl TransportWriter for ChannelWriter {
    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        self.tx
            .send(packet.clone())
            .map_err(|_| Error::Disconnected)
    }
}

impl Transport for InMemoryTransport {
    fn split(self: Box<Self>) -> Result<(Box<dyn TransportReader>, Box<dyn TransportWriter>)> {
        Ok((
            Box::new(ChannelReader { rx: self.rx }),
            Box::new(ChannelWriter { tx: self.tx }),
        ))
    }
}

/// Parses a `jdb` socket address string (`port`, `host:port`, `*:port`, or empty for ephemeral).
///
/// Used for both attaching and listening connectors.
///
/// # Errors
/// Returns [`Error::InvalidOption`] if the address cannot be interpreted as a host and port.
pub fn parse_socket_address(address: &str, for_listen: bool) -> Result<(String, u16)> {
    let trimmed = address.trim();
    if trimmed.is_empty() {
        return if for_listen {
            Ok(("127.0.0.1".to_string(), 0))
        } else {
            Err(Error::InvalidOption("missing socket address".to_string()))
        };
    }
    if let Some((host_raw, port_raw)) = trimmed.rsplit_once(':') {
        let port = port_raw
            .parse::<u16>()
            .map_err(|_| Error::InvalidOption(format!("invalid port in address '{trimmed}'")))?;
        let host = if host_raw.is_empty() || host_raw == "*" {
            if for_listen {
                "0.0.0.0".to_string()
            } else {
                "127.0.0.1".to_string()
            }
        } else {
            host_raw.trim_matches(['[', ']']).to_string()
        };
        Ok((host, port))
    } else {
        let port = trimmed
            .parse::<u16>()
            .map_err(|_| Error::InvalidOption(format!("invalid socket address '{trimmed}'")))?;
        Ok(("127.0.0.1".to_string(), port))
    }
}

/// Native TCP `dt_socket` JDWP transport.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct SocketTransport {
    stream: TcpStream,
}

#[cfg(not(target_family = "wasm"))]
impl SocketTransport {
    /// Connects to a target JVM listening via `dt_socket` and completes the JDWP handshake.
    ///
    /// Accepts `host:port`, `port` (defaults to `127.0.0.1`), or `*:port`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidOption`], [`Error::Io`], or [`Error::Handshake`] on failure.
    pub fn attach(address: &str) -> Result<Self> {
        Self::attach_with_timeout(address, None)
    }

    /// Connects to a target JVM with an optional connection timeout and completes the JDWP
    /// handshake.
    ///
    /// # Errors
    /// Returns [`Error::InvalidOption`], [`Error::Io`], or [`Error::Handshake`] on failure.
    pub fn attach_with_timeout(address: &str, timeout: Option<Duration>) -> Result<Self> {
        let (host, port) = parse_socket_address(address, false)?;
        let mut stream = if let Some(limit) = timeout {
            let mut last_err = None;
            let mut connected = None;
            for sock_addr in (host.as_str(), port).to_socket_addrs()? {
                match TcpStream::connect_timeout(&sock_addr, limit) {
                    Ok(s) => {
                        connected = Some(s);
                        break;
                    }
                    Err(err) => last_err = Some(err),
                }
            }
            match connected {
                Some(s) => s,
                None => {
                    return Err(Error::Io(last_err.unwrap_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::AddrNotAvailable,
                            format!("unable to resolve address {host}:{port}"),
                        )
                    })));
                }
            }
        } else {
            TcpStream::connect((host.as_str(), port))?
        };
        let _ = stream.set_nodelay(true);
        client_handshake(&mut stream)?;
        Ok(Self { stream })
    }

    /// Binds a TCP listener for an incoming JDWP connection (`dt_socket`, `server=n` on debuggee).
    ///
    /// Pass `"0"` or `""` to bind an ephemeral port on `127.0.0.1` (equivalent to `-listenany`).
    ///
    /// # Errors
    /// Returns [`Error::InvalidOption`] or [`Error::Io`] if binding fails.
    pub fn listen(address: &str) -> Result<SocketListener> {
        SocketListener::bind(address)
    }

    /// Returns the peer socket address of the connected VM.
    ///
    /// # Errors
    /// Returns [`Error::Io`] if querying the OS socket fails.
    pub fn peer_addr(&self) -> Result<SocketAddr> {
        Ok(self.stream.peer_addr()?)
    }
}

#[cfg(not(target_family = "wasm"))]
impl Transport for SocketTransport {
    fn split(self: Box<Self>) -> Result<(Box<dyn TransportReader>, Box<dyn TransportWriter>)> {
        let read_stream = self.stream.try_clone()?;
        let write_stream = self.stream;
        Ok((
            Box::new(StreamTransportReader::new(read_stream)),
            Box::new(StreamTransportWriter::new(write_stream)),
        ))
    }
}

/// Bound TCP listener waiting for a debuggee VM to connect over `dt_socket`.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct SocketListener {
    listener: TcpListener,
}

#[cfg(not(target_family = "wasm"))]
impl SocketListener {
    /// Binds a `dt_socket` listener at `address` (`host:port`, `*:port`, `port`, or `0`/`""`).
    ///
    /// # Errors
    /// Returns [`Error::InvalidOption`] or [`Error::Io`] if binding fails.
    pub fn bind(address: &str) -> Result<Self> {
        let (host, port) = parse_socket_address(address, true)?;
        let listener = TcpListener::bind((host.as_str(), port))?;
        Ok(Self { listener })
    }

    /// Returns the local bound socket address (including the OS-assigned port when bound to `0`).
    ///
    /// # Errors
    /// Returns [`Error::Io`] if querying the listener fails.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Accepts a single incoming debuggee connection and completes the JDWP handshake.
    ///
    /// # Errors
    /// Returns [`Error::Io`] or [`Error::Handshake`] if accepting or handshaking fails.
    pub fn accept(self) -> Result<SocketTransport> {
        self.accept_with_timeout(None)
    }

    /// Accepts a single incoming debuggee connection with an optional timeout.
    ///
    /// # Errors
    /// Returns [`Error::Io`] or [`Error::Handshake`] on timeout, I/O error, or handshake failure.
    pub fn accept_with_timeout(self, timeout: Option<Duration>) -> Result<SocketTransport> {
        let mut stream = if let Some(limit) = timeout {
            self.listener.set_nonblocking(true)?;
            let deadline = Instant::now() + limit;
            loop {
                match self.listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false)?;
                        break stream;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return Err(Error::Io(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "timed out waiting for debuggee JDWP connection",
                            )));
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => return Err(Error::Io(err)),
                }
            }
        } else {
            let (stream, _) = self.listener.accept()?;
            stream
        };
        let _ = stream.set_nodelay(true);
        client_handshake(&mut stream)?;
        Ok(SocketTransport { stream })
    }
}

/// Configuration for launching a target JVM process with the JDWP agent enabled.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone)]
pub struct LaunchConfig {
    /// Optional explicit path to the `java` launcher executable.
    pub java_bin: Option<PathBuf>,
    /// Additional JVM options forwarded before the main class (e.g. `-cp`, `-D`, `-X`).
    pub vm_options: Vec<String>,
    /// Main class name (or empty if `-jar` is included in `vm_options`).
    pub main_class: String,
    /// Arguments passed to `main(String[] args)`.
    pub args: Vec<String>,
    /// Suspend all threads before `main` starts (`suspend=y`, default `true`).
    pub suspend: bool,
    /// Include virtual threads in VM thread lists when supported by the JVM.
    pub include_virtual_threads: bool,
    /// Maximum duration to wait for the launched JVM to connect back (default 30s).
    pub connect_timeout: Duration,
}

#[cfg(not(target_family = "wasm"))]
impl LaunchConfig {
    /// Creates a new [`LaunchConfig`] for `main_class` with default settings (`suspend = true`).
    #[must_use]
    pub fn new(main_class: impl Into<String>) -> Self {
        Self {
            java_bin: None,
            vm_options: Vec::new(),
            main_class: main_class.into(),
            args: Vec::new(),
            suspend: true,
            include_virtual_threads: false,
            connect_timeout: Duration::from_secs(30),
        }
    }
}

/// Handle to a JVM child process launched by [`LaunchingConnector`].
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct LaunchedProcess {
    child: Child,
    stdout_thread: Option<thread::JoinHandle<Vec<u8>>>,
    stderr_thread: Option<thread::JoinHandle<Vec<u8>>>,
}

#[cfg(not(target_family = "wasm"))]
impl LaunchedProcess {
    /// Returns the OS process identifier of the launched JVM.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Waits for the launched JVM process to exit and collects any captured stdout/stderr bytes.
    ///
    /// # Errors
    /// Returns [`Error::Io`] if waiting on the child process fails.
    pub fn wait_with_output(mut self) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
        let status = self.child.wait()?;
        let stdout = self
            .stdout_thread
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        let stderr = self
            .stderr_thread
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        Ok((status, stdout, stderr))
    }

    /// Terminates the launched JVM process if it is still running.
    ///
    /// # Errors
    /// Returns [`Error::Io`] if killing the child process fails.
    pub fn kill(&mut self) -> Result<()> {
        let _ = self.child.kill();
        let _ = self.child.wait()?;
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for LaunchedProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Resolves the `java` executable used by [`LaunchingConnector`].
///
/// Search order:
/// 1. Explicit `override_bin`
/// 2. `JDB_JAVA_BIN` environment variable
/// 3. Sibling `java` binary next to the current executable
/// 4. `$JAVA_HOME/bin/java`
/// 5. `java` on `PATH`
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn resolve_java_binary(override_bin: Option<&Path>) -> PathBuf {
    if let Some(bin) = override_bin {
        return bin.to_path_buf();
    }
    if let Ok(env_bin) = std::env::var("JDB_JAVA_BIN")
        && !env_bin.trim().is_empty()
    {
        return PathBuf::from(env_bin);
    }
    let exe_name = if cfg!(windows) { "java.exe" } else { "java" };
    if let Ok(current) = std::env::current_exe()
        && let Some(dir) = current.parent()
    {
        let sibling = dir.join(exe_name);
        if sibling.is_file() {
            return sibling;
        }
    }
    if let Ok(java_home) = std::env::var("JAVA_HOME")
        && !java_home.trim().is_empty()
    {
        let candidate = PathBuf::from(java_home).join("bin").join(exe_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(exe_name)
}

/// Connector that launches a target JVM and accepts its `dt_socket` JDWP connection.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone, Copy, Default)]
pub struct LaunchingConnector;

#[cfg(not(target_family = "wasm"))]
impl LaunchingConnector {
    /// Launches a target JVM configured to connect back to an ephemeral local TCP listener,
    /// waits for the connection, and completes the JDWP handshake.
    ///
    /// Debuggee stdout and stderr are drained asynchronously into in-memory buffers retrievable
    /// via [`LaunchedProcess::wait_with_output`] (or forwarded when using
    /// [`Self::launch_with_io`]).
    ///
    /// # Errors
    /// Returns [`Error::Io`] or [`Error::Handshake`] if spawning the JVM or connecting fails.
    pub fn launch(config: &LaunchConfig) -> Result<(SocketTransport, LaunchedProcess)> {
        Self::launch_internal(config, None, None)
    }

    /// Launches a target JVM, forwarding debuggee stdout and stderr to the provided sinks.
    ///
    /// # Errors
    /// Returns [`Error::Io`] or [`Error::Handshake`] if spawning the JVM or connecting fails.
    pub fn launch_with_io(
        config: &LaunchConfig,
        stdout_sink: Option<Box<dyn Write + Send>>,
        stderr_sink: Option<Box<dyn Write + Send>>,
    ) -> Result<(SocketTransport, LaunchedProcess)> {
        Self::launch_internal(config, stdout_sink, stderr_sink)
    }

    fn launch_internal(
        config: &LaunchConfig,
        stdout_sink: Option<Box<dyn Write + Send>>,
        stderr_sink: Option<Box<dyn Write + Send>>,
    ) -> Result<(SocketTransport, LaunchedProcess)> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let java_bin = resolve_java_binary(config.java_bin.as_deref());
        let suspend_flag = if config.suspend { 'y' } else { 'n' };
        let mut jdwp_arg = format!(
            "-agentlib:jdwp=transport=dt_socket,address=127.0.0.1:{port},suspend={suspend_flag},server=n"
        );
        if config.include_virtual_threads {
            jdwp_arg.push_str(",includevirtualthreads=y");
        }

        let mut command = Command::new(&java_bin);
        command.arg(&jdwp_arg);
        command.args(&config.vm_options);
        if !config.main_class.is_empty() {
            command.arg(&config.main_class);
        }
        command.args(&config.args);
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|err| {
            Error::Io(std::io::Error::new(
                err.kind(),
                format!("failed to launch '{}': {err}", java_bin.display()),
            ))
        })?;

        let stdout_thread = child
            .stdout
            .take()
            .map(|out| spawn_pipe_drainer(out, stdout_sink));
        let stderr_thread = child
            .stderr
            .take()
            .map(|err| spawn_pipe_drainer(err, stderr_sink));

        let deadline = Instant::now() + config.connect_timeout;
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    break stream;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child.try_wait()? {
                        let stderr_bytes = stderr_thread
                            .and_then(|h| h.join().ok())
                            .unwrap_or_default();
                        let detail = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
                        return Err(Error::Handshake(if detail.is_empty() {
                            format!("target VM exited with status {status} before JDWP connection")
                        } else {
                            format!(
                                "target VM exited with status {status} before JDWP connection: {detail}"
                            )
                        }));
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(Error::Handshake(
                            "timed out waiting for launched target VM to connect".to_string(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Io(err));
                }
            }
        };

        let _ = stream.set_nodelay(true);
        if let Err(err) = client_handshake(&mut stream) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }

        Ok((
            SocketTransport { stream },
            LaunchedProcess {
                child,
                stdout_thread,
                stderr_thread,
            },
        ))
    }
}

#[cfg(not(target_family = "wasm"))]
fn spawn_pipe_drainer<R: Read + Send + 'static>(
    mut reader: R,
    mut sink: Option<Box<dyn Write + Send>>,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut collected = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Some(chunk) = buf.get(..n) {
                        if let Some(writer) = sink.as_mut() {
                            let _ = writer.write_all(chunk);
                            let _ = writer.flush();
                        } else {
                            collected.extend_from_slice(chunk);
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        collected
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CommandPacket, CommandSet, ReplyPacket};
    use std::io::Cursor;

    #[test]
    fn test_parse_socket_address() {
        assert_eq!(
            parse_socket_address("5005", false).expect("port"),
            ("127.0.0.1".to_string(), 5005)
        );
        assert_eq!(
            parse_socket_address("localhost:8000", false).expect("host:port"),
            ("localhost".to_string(), 8000)
        );
        assert_eq!(
            parse_socket_address("*:5005", true).expect("listen wildcard"),
            ("0.0.0.0".to_string(), 5005)
        );
        assert_eq!(
            parse_socket_address("", true).expect("listenany"),
            ("127.0.0.1".to_string(), 0)
        );
        assert!(parse_socket_address("", false).is_err());
        assert!(parse_socket_address("bad:port", false).is_err());
    }

    #[test]
    fn test_stream_transport_framing() {
        let pkt = Packet::Command(CommandPacket::new(
            1,
            CommandSet::VirtualMachine,
            1,
            vec![9],
        ));
        let mut buf = Vec::new();
        {
            let mut writer = StreamTransportWriter::new(&mut buf);
            writer.write_packet(&pkt).expect("write");
        }
        let mut reader = StreamTransportReader::new(Cursor::new(buf));
        assert_eq!(reader.read_packet().expect("read"), pkt);
        assert!(matches!(reader.read_packet(), Err(Error::Disconnected)));
    }

    #[test]
    fn stream_distinguishes_a_clean_close_from_a_truncated_reply() {
        let reply = Packet::Reply(ReplyPacket::ok(8, vec![1, 2, 3]));
        let encoded = reply.encode().expect("encoded reply");
        for length in [1, HEADER_LEN - 1, HEADER_LEN, HEADER_LEN + 1] {
            let mut reader = StreamTransportReader::new(Cursor::new(
                encoded.get(..length).expect("partial reply"),
            ));
            assert!(
                matches!(reader.read_packet(), Err(Error::Protocol(message)) if message.contains("EOF"))
            );
        }
        let mut reader = StreamTransportReader::new(Cursor::new(encoded));
        assert_eq!(reader.read_packet().expect("complete reply"), reply);
        assert!(matches!(reader.read_packet(), Err(Error::Disconnected)));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn listening_connector_handshakes_then_reads_a_reply() {
        let listener = SocketTransport::listen("0").expect("loopback listener");
        let address = listener.local_addr().expect("bound address");
        let reply = Packet::Reply(ReplyPacket::ok(42, vec![8]));
        let expected = reply.clone();
        let peer = thread::spawn(move || -> Result<()> {
            let mut socket = TcpStream::connect(address)?;
            socket.set_read_timeout(Some(Duration::from_secs(10)))?;
            server_handshake(&mut socket)?;
            StreamTransportWriter::new(socket).write_packet(&reply)
        });
        let transport = listener
            .accept_with_timeout(Some(Duration::from_secs(10)))
            .expect("debuggee connection");
        assert!(
            transport
                .peer_addr()
                .expect("connected peer")
                .ip()
                .is_loopback()
        );
        let (mut reader, _writer) = Box::new(transport).split().expect("split socket");
        assert_eq!(reader.read_packet().expect("complete reply"), expected);
        peer.join()
            .expect("debuggee thread")
            .expect("debuggee reply");
        assert!(matches!(reader.read_packet(), Err(Error::Disconnected)));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn listening_connector_times_out_without_a_debuggee() {
        let listener = SocketTransport::listen("0").expect("loopback listener");
        assert!(
            matches!(listener.accept_with_timeout(Some(Duration::ZERO)), Err(Error::Io(err)) if err.kind() == std::io::ErrorKind::TimedOut)
        );
    }

    #[test]
    fn test_in_memory_transport_pair() {
        let (a, b) = InMemoryTransport::pair();
        let (mut a_r, mut a_w) = Box::new(a).split().expect("split a");
        let (mut b_r, mut b_w) = Box::new(b).split().expect("split b");

        let cmd = Packet::Command(CommandPacket::new(7, CommandSet::VirtualMachine, 7, vec![]));
        a_w.write_packet(&cmd).expect("send cmd");
        assert_eq!(b_r.read_packet().expect("recv cmd"), cmd);

        let reply = Packet::Reply(ReplyPacket::ok(7, vec![0, 0, 0, 8]));
        b_w.write_packet(&reply).expect("send reply");
        assert_eq!(a_r.read_packet().expect("recv reply"), reply);
    }

    struct ScriptedReader {
        steps: Vec<std::io::Result<Vec<u8>>>,
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.steps.is_empty() {
                return Ok(0);
            }
            match self.steps.remove(0) {
                Ok(bytes) => {
                    let n = bytes.len().min(buf.len());
                    if let (Some(dst), Some(src)) = (buf.get_mut(..n), bytes.get(..n)) {
                        dst.copy_from_slice(src);
                    }
                    Ok(n)
                }
                Err(err) => Err(err),
            }
        }
    }

    struct FailingWriter {
        kind: std::io::ErrorKind,
    }

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(self.kind, "boom"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct MockStream {
        read_data: Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Read for MockStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.read_data.read(buf)
        }
    }

    impl Write for MockStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn test_stream_reader_writer_debug_and_errors() {
        let (mem_a, _mem_b) = InMemoryTransport::pair();
        assert!(format!("{mem_a:?}").contains("InMemoryTransport"));

        let pkt = Packet::Command(CommandPacket::new(
            1,
            CommandSet::VirtualMachine,
            1,
            Vec::new(),
        ));
        let encoded = pkt.encode().expect("encode");

        // Interrupted then valid header-only packet (declared_len == HEADER_LEN)
        let mut reader = StreamTransportReader::new(ScriptedReader {
            steps: vec![
                Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "retry",
                )),
                Ok(encoded),
            ],
        });
        assert!(format!("{reader:?}").contains("StreamTransportReader"));
        assert_eq!(reader.read_packet().expect("header-only"), pkt);

        // Invalid packet length (< HEADER_LEN)
        let mut bad_len = [0u8; HEADER_LEN];
        bad_len[3] = 4;
        let mut bad_reader = StreamTransportReader::new(Cursor::new(bad_len));
        assert!(matches!(bad_reader.read_packet(), Err(Error::Protocol(_))));

        // Disconnect errors and generic IO error
        for kind in [
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::ConnectionAborted,
            std::io::ErrorKind::BrokenPipe,
            std::io::ErrorKind::UnexpectedEof,
        ] {
            let mut r = StreamTransportReader::new(ScriptedReader {
                steps: vec![Err(std::io::Error::new(kind, "closed"))],
            });
            assert!(matches!(r.read_packet(), Err(Error::Disconnected)));
        }
        let mut io_r = StreamTransportReader::new(ScriptedReader {
            steps: vec![Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            ))],
        });
        assert!(matches!(io_r.read_packet(), Err(Error::Io(_))));

        // Writer debug, disconnect, and generic IO errors
        let mut w_disc = StreamTransportWriter::new(FailingWriter {
            kind: std::io::ErrorKind::BrokenPipe,
        });
        assert!(format!("{w_disc:?}").contains("StreamTransportWriter"));
        assert!(matches!(
            w_disc.write_packet(&pkt),
            Err(Error::Disconnected)
        ));

        let mut w_io = StreamTransportWriter::new(FailingWriter {
            kind: std::io::ErrorKind::PermissionDenied,
        });
        assert!(matches!(w_io.write_packet(&pkt), Err(Error::Io(_))));
    }

    #[test]
    fn test_handshakes_and_socket_address_edge_cases() {
        assert_eq!(
            parse_socket_address("*:5005", false).expect("attach wildcard"),
            ("127.0.0.1".to_string(), 5005)
        );
        assert!(parse_socket_address("not-a-port", false).is_err());

        // Client handshake EOF and wrong reply
        let mut short_client = MockStream {
            read_data: Cursor::new(b"short".to_vec()),
            written: Vec::new(),
        };
        assert!(matches!(
            client_handshake(&mut short_client),
            Err(Error::Handshake(_))
        ));

        let mut wrong_client = MockStream {
            read_data: Cursor::new(b"WRONG-HANDSHAK".to_vec()),
            written: Vec::new(),
        };
        assert!(matches!(
            client_handshake(&mut wrong_client),
            Err(Error::Handshake(_))
        ));

        // Server handshake EOF and wrong incoming
        let mut short_server = MockStream {
            read_data: Cursor::new(b"short".to_vec()),
            written: Vec::new(),
        };
        assert!(matches!(
            server_handshake(&mut short_server),
            Err(Error::Handshake(_))
        ));

        let mut wrong_server = MockStream {
            read_data: Cursor::new(b"WRONG-HANDSHAK".to_vec()),
            written: Vec::new(),
        };
        assert!(matches!(
            server_handshake(&mut wrong_server),
            Err(Error::Handshake(_))
        ));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_socket_attach_listen_and_resolve_java() {
        struct VecSink(Sender<Vec<u8>>);
        impl Write for VecSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let _ = self.0.send(buf.to_vec());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        assert_eq!(
            resolve_java_binary(Some(Path::new("/custom/java"))),
            PathBuf::from("/custom/java")
        );
        let resolved = resolve_java_binary(None);
        assert!(!resolved.as_os_str().is_empty());

        // Attach timeout failure against a closed loopback port
        let ephemeral = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let closed_port = ephemeral.local_addr().expect("addr").port();
        drop(ephemeral);
        assert!(
            SocketTransport::attach_with_timeout(
                &format!("127.0.0.1:{closed_port}"),
                Some(Duration::from_millis(200)),
            )
            .is_err()
        );

        // Blocking SocketListener::accept without timeout + SocketTransport::attach
        let listener = SocketListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local");
        let peer = thread::spawn(move || -> Result<()> {
            let mut s = TcpStream::connect(addr)?;
            server_handshake(&mut s)
        });
        let transport = listener.accept().expect("accept");
        assert!(transport.peer_addr().is_ok());
        peer.join().expect("join").expect("handshake");

        // SocketTransport::attach against a mock server
        let srv = TcpListener::bind(("127.0.0.1", 0)).expect("bind srv");
        let srv_addr = srv.local_addr().expect("srv addr");
        let srv_thread = thread::spawn(move || -> Result<()> {
            let (mut s, _) = srv.accept()?;
            server_handshake(&mut s)
        });
        let attached = SocketTransport::attach(&srv_addr.to_string()).expect("attach");
        assert!(attached.peer_addr().is_ok());
        srv_thread.join().expect("srv join").expect("srv hs");

        // Pipe drainer handling Interrupted, data to sink, and error termination
        let (sink_tx, sink_rx) = channel::<Vec<u8>>();
        let drainer = spawn_pipe_drainer(
            ScriptedReader {
                steps: vec![
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "retry",
                    )),
                    Ok(b"hello".to_vec()),
                    Err(std::io::Error::other("stop")),
                ],
            },
            Some(Box::new(VecSink(sink_tx))),
        );
        let collected = drainer.join().expect("drainer");
        assert_eq!(collected, Vec::<u8>::new());
        assert_eq!(sink_rx.recv().expect("chunk"), b"hello");
    }

    #[cfg(all(unix, not(target_family = "wasm")))]
    #[test]
    fn test_launching_connector_lifecycle_and_errors() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().expect("tempdir");

        // 1. Spawn failure (nonexistent binary)
        let mut bad_cfg = LaunchConfig::new("Main");
        bad_cfg.java_bin = Some(dir.path().join("no-such-java"));
        assert!(matches!(
            LaunchingConnector::launch(&bad_cfg),
            Err(Error::Io(_))
        ));

        // 2. Exits immediately with empty stderr
        let silent_exit = dir.path().join("silent.sh");
        std::fs::write(&silent_exit, "#!/bin/sh\nexit 1\n").expect("write");
        std::fs::set_permissions(&silent_exit, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        let mut silent_cfg = LaunchConfig::new("Main");
        silent_cfg.java_bin = Some(silent_exit);
        silent_cfg.include_virtual_threads = true;
        silent_cfg.suspend = false;
        assert!(matches!(
            LaunchingConnector::launch(&silent_cfg),
            Err(Error::Handshake(msg)) if msg.contains("exited with status")
        ));

        // 3. Timeout waiting for connection
        let hang = dir.path().join("hang.sh");
        std::fs::write(&hang, "#!/bin/sh\nsleep 5\n").expect("write");
        std::fs::set_permissions(&hang, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut timeout_cfg = LaunchConfig::new("Main");
        timeout_cfg.java_bin = Some(hang);
        timeout_cfg.connect_timeout = Duration::from_millis(60);
        assert!(matches!(
            LaunchingConnector::launch(&timeout_cfg),
            Err(Error::Handshake(msg)) if msg.contains("timed out")
        ));

        // 4. Connects back with bad handshake
        let bad_hs = dir.path().join("bad_hs.sh");
        std::fs::write(
            &bad_hs,
            "#!/bin/sh\nPORT=$(printf '%s' \"$1\" | sed 's/.*127\\.0\\.0\\.1:\\([0-9]*\\).*/\\1/')\npython3 -c \"import socket; s=socket.create_connection(('127.0.0.1',$PORT)); s.sendall(b'BAD-HANDSHAKE!'); s.close()\"\n",
        )
        .expect("write");
        std::fs::set_permissions(&bad_hs, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut hs_cfg = LaunchConfig::new("Main");
        hs_cfg.java_bin = Some(bad_hs);
        hs_cfg.connect_timeout = Duration::from_secs(5);
        assert!(matches!(
            LaunchingConnector::launch(&hs_cfg),
            Err(Error::Handshake(_))
        ));

        // 5. Connects back with valid handshake -> test id(), kill(), and Drop cleanup
        let good_hs = dir.path().join("good_hs.sh");
        std::fs::write(
            &good_hs,
            "#!/bin/sh\nPORT=$(printf '%s' \"$1\" | sed 's/.*127\\.0\\.0\\.1:\\([0-9]*\\).*/\\1/')\npython3 -c \"import socket,time; s=socket.create_connection(('127.0.0.1',$PORT)); assert s.recv(14)==b'JDWP-Handshake'; s.sendall(b'JDWP-Handshake'); time.sleep(5)\"\n",
        )
        .expect("write");
        std::fs::set_permissions(&good_hs, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut ok_cfg = LaunchConfig::new("");
        ok_cfg.java_bin = Some(good_hs);
        ok_cfg.connect_timeout = Duration::from_secs(5);
        let (_transport, mut proc_handle) =
            LaunchingConnector::launch_with_io(&ok_cfg, None, None).expect("launch ok");
        assert!(proc_handle.id() > 0);
        proc_handle.kill().expect("kill");

        // Drop while running
        let (_transport2, proc_handle2) =
            LaunchingConnector::launch(&ok_cfg).expect("launch for drop");
        drop(proc_handle2);
    }
}
