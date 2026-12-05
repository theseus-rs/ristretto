//! JDWP transport layer (`dt_socket` TCP server/client and `dt_shmem` bridge) on non-WASM targets.

use super::protocol::{HEADER_SIZE, JDWP_HANDSHAKE};
use crate::Error::{ConfigurationError, InternalError};
use crate::Result;
use ristretto_types::{JdwpOptions, JdwpTransport};
use std::io::Write;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

/// Active JDWP connection split into independent read and write halves.
#[derive(Debug)]
pub(crate) struct JdwpConnection {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
}

impl JdwpConnection {
    /// Splits the connection into concurrent reader and writer handles.
    pub(crate) fn split(self) -> (JdwpReader, JdwpWriter) {
        (
            JdwpReader {
                reader: self.reader,
            },
            JdwpWriter {
                writer: self.writer,
            },
        )
    }

    /// Performs the 14-byte `"JDWP-Handshake"` exchange as the target VM.
    ///
    /// # Errors
    /// Returns an error if the peer disconnects, times out, or sends an invalid handshake banner.
    pub(crate) async fn handshake(&mut self, timeout: Option<Duration>) -> Result<()> {
        let do_handshake = async {
            let mut buf = [0u8; 14];
            self.reader
                .read_exact(&mut buf)
                .await
                .map_err(|error| InternalError(format!("JDWP handshake read failed: {error}")))?;
            if &buf != JDWP_HANDSHAKE {
                return Err(InternalError(format!(
                    "Invalid JDWP handshake: {:?}",
                    String::from_utf8_lossy(&buf)
                )));
            }
            self.writer
                .write_all(JDWP_HANDSHAKE)
                .await
                .map_err(|error| InternalError(format!("JDWP handshake write failed: {error}")))?;
            self.writer
                .flush()
                .await
                .map_err(|error| InternalError(format!("JDWP handshake flush failed: {error}")))?;
            Ok(())
        };

        if let Some(limit) = timeout {
            tokio::time::timeout(limit, do_handshake)
                .await
                .map_err(|_| InternalError("JDWP handshake timed out".to_owned()))?
        } else {
            do_handshake.await
        }
    }
}

/// Framed reader for incoming JDWP packets.
#[derive(Debug)]
pub(crate) struct JdwpReader {
    reader: OwnedReadHalf,
}

impl JdwpReader {
    /// Reads the next complete JDWP packet (including its 11-byte header), returning `Ok(None)` on
    /// clean EOF.
    ///
    /// # Errors
    /// Returns an error on malformed packet lengths or I/O failure.
    pub(crate) async fn read_packet(&mut self) -> Result<Option<Vec<u8>>> {
        let mut len_buf = [0u8; 4];
        match self.reader.read_exact(&mut len_buf).await {
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::BrokenPipe
                ) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(InternalError(format!("JDWP read failed: {error}")));
            }
        }
        let total_len = usize::try_from(u32::from_be_bytes(len_buf))
            .map_err(|_| InternalError("Invalid JDWP packet length".to_owned()))?;
        if total_len < HEADER_SIZE {
            return Err(InternalError(format!(
                "Invalid JDWP packet length {total_len} (< {HEADER_SIZE})"
            )));
        }
        let mut packet = vec![0u8; total_len];
        if let Some(prefix) = packet.get_mut(..4) {
            prefix.copy_from_slice(&len_buf);
        }
        if let Some(rest) = packet.get_mut(4..) {
            self.reader
                .read_exact(rest)
                .await
                .map_err(|error| InternalError(format!("JDWP body read failed: {error}")))?;
        }
        Ok(Some(packet))
    }
}

/// Framed writer for outgoing JDWP reply and event packets.
#[derive(Debug)]
pub(crate) struct JdwpWriter {
    writer: OwnedWriteHalf,
}

impl JdwpWriter {
    /// Writes and flushes a complete encoded JDWP packet.
    ///
    /// # Errors
    /// Returns an error if the underlying transport write fails.
    pub(crate) async fn write_packet(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer
            .write_all(bytes)
            .await
            .map_err(|error| InternalError(format!("JDWP write failed: {error}")))?;
        self.writer
            .flush()
            .await
            .map_err(|error| InternalError(format!("JDWP flush failed: {error}")))?;
        Ok(())
    }
}

/// Bound listening socket for `server=y` JDWP mode.
#[derive(Debug)]
pub(crate) struct JdwpListener {
    listener: TcpListener,
    local_addr: SocketAddr,
}

impl JdwpListener {
    /// Returns the actual bound local socket address.
    #[must_use]
    pub(crate) const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Accepts the next incoming debugger connection and performs the JDWP handshake.
    ///
    /// # Errors
    /// Returns an error if accepting or handshaking fails.
    pub(crate) async fn accept(&self, timeout: Option<Duration>) -> Result<JdwpConnection> {
        let stream = if let Some(limit) = timeout {
            let (stream, _) = tokio::time::timeout(limit, self.listener.accept())
                .await
                .map_err(|_| InternalError("JDWP accept timed out".to_owned()))?
                .map_err(|error| InternalError(format!("JDWP accept failed: {error}")))?;
            stream
        } else {
            let (stream, _) = self
                .listener
                .accept()
                .await
                .map_err(|error| InternalError(format!("JDWP accept failed: {error}")))?;
            stream
        };
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        let mut conn = JdwpConnection { reader, writer };
        conn.handshake(timeout).await?;
        Ok(conn)
    }
}

/// Resolves a JDWP `address` specification into a `host:port` socket target string.
#[must_use]
pub(crate) fn normalize_socket_address(address: Option<&str>, _server: bool) -> String {
    let Some(raw) = address.map(str::trim).filter(|s| !s.is_empty()) else {
        return "127.0.0.1:0".to_owned();
    };
    if let Some(port) = raw.strip_prefix("*:") {
        return format!("0.0.0.0:{port}");
    }
    if let Some(port) = raw.strip_prefix(':') {
        return format!("0.0.0.0:{port}");
    }
    if raw.chars().all(|c| c.is_ascii_digit()) {
        return format!("127.0.0.1:{raw}");
    }
    raw.to_owned()
}

/// Binds a `dt_socket` listening transport (`server=y`) and prints the standard `OpenJDK` listening
/// banner to stdout unless `quiet=y`.
///
/// # Errors
/// Returns an error if the transport is unsupported or binding fails.
#[expect(
    clippy::print_stdout,
    reason = "JDWP server transport prints standard listening port banner matching JVM specification"
)]
pub(crate) async fn bind_listener(options: &JdwpOptions) -> Result<JdwpListener> {
    if options.transport == JdwpTransport::Shmem {
        return Err(ConfigurationError(
            "JDWP transport dt_shmem requires Windows shared-memory IPC; use dt_socket".to_owned(),
        ));
    }
    let bind_target = normalize_socket_address(options.address.as_deref(), true);
    let listener = TcpListener::bind(&bind_target).await.map_err(|error| {
        ConfigurationError(format!(
            "Failed to bind JDWP dt_socket listener on '{bind_target}': {error}"
        ))
    })?;
    let local_addr = listener
        .local_addr()
        .map_err(|error| InternalError(format!("Failed to query JDWP local address: {error}")))?;
    if !options.quiet {
        println!(
            "Listening for transport dt_socket at address: {}",
            local_addr.port()
        );
        let _ = std::io::stdout().flush();
    }
    Ok(JdwpListener {
        listener,
        local_addr,
    })
}

/// Connects to a listening debugger in `server=n` client mode and performs the JDWP handshake.
///
/// # Errors
/// Returns an error if the transport is unsupported, address is missing, or connecting fails.
pub(crate) async fn connect_client(options: &JdwpOptions) -> Result<JdwpConnection> {
    if options.transport == JdwpTransport::Shmem {
        return Err(ConfigurationError(
            "JDWP transport dt_shmem requires Windows shared-memory IPC; use dt_socket".to_owned(),
        ));
    }
    let target = normalize_socket_address(options.address.as_deref(), false);
    let timeout = options.timeout.map(Duration::from_millis);
    let stream = if let Some(limit) = timeout {
        tokio::time::timeout(limit, TcpStream::connect(&target))
            .await
            .map_err(|_| ConfigurationError(format!("JDWP connect to '{target}' timed out")))?
            .map_err(|error| {
                ConfigurationError(format!("JDWP connect to '{target}' failed: {error}"))
            })?
    } else {
        TcpStream::connect(&target).await.map_err(|error| {
            ConfigurationError(format!("JDWP connect to '{target}' failed: {error}"))
        })?
    };
    let _ = stream.set_nodelay(true);
    let (reader, writer) = stream.into_split();
    let mut conn = JdwpConnection { reader, writer };
    conn.handshake(timeout).await?;
    Ok(conn)
}
