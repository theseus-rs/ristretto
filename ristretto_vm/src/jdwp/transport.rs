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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_socket_address_variants() {
        assert_eq!(normalize_socket_address(None, true), "127.0.0.1:0");
        assert_eq!(normalize_socket_address(Some("  "), true), "127.0.0.1:0");
        assert_eq!(
            normalize_socket_address(Some("*:8000"), true),
            "0.0.0.0:8000"
        );
        assert_eq!(
            normalize_socket_address(Some(":8000"), true),
            "0.0.0.0:8000"
        );
        assert_eq!(
            normalize_socket_address(Some("5005"), true),
            "127.0.0.1:5005"
        );
        assert_eq!(
            normalize_socket_address(Some("127.0.0.1:5005"), false),
            "127.0.0.1:5005"
        );
    }

    #[expect(
        clippy::too_many_lines,
        reason = "tests JDWP listener/client handshake, timeouts, and packet framing"
    )]
    #[tokio::test]
    async fn transport_listener_client_handshake_and_packet_errors() -> Result<()> {
        // Unsupported dt_shmem transport rejected by both bind_listener and connect_client.
        let shmem_opts = JdwpOptions {
            transport: JdwpTransport::Shmem,
            address: Some("test".to_owned()),
            server: true,
            suspend: false,
            quiet: true,
            timeout: None,
            include_virtual_threads: true,
            ..JdwpOptions::default()
        };
        assert!(bind_listener(&shmem_opts).await.is_err());
        assert!(connect_client(&shmem_opts).await.is_err());

        // Bind with quiet=false and quiet=true, plus accept timeout.
        let opts_loud = JdwpOptions {
            transport: JdwpTransport::Socket,
            address: Some("127.0.0.1:0".to_owned()),
            server: true,
            suspend: false,
            quiet: false,
            timeout: Some(25),
            include_virtual_threads: true,
            ..JdwpOptions::default()
        };
        let listener = bind_listener(&opts_loud).await?;
        let addr = listener.local_addr();
        assert!(
            listener
                .accept(Some(Duration::from_millis(20)))
                .await
                .is_err()
        );

        // Bad handshake banner rejected.
        let client_bad = tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await?;
            s.write_all(b"NOT-A-JDWP-HDR").await?;
            Ok::<(), std::io::Error>(())
        });
        assert!(listener.accept(Some(Duration::from_secs(2))).await.is_err());
        let _ = client_bad.await;

        // Handshake timeout rejected when peer sends nothing.
        let client_silent = tokio::spawn(async move {
            let _s = TcpStream::connect(addr).await?;
            tokio::time::sleep(Duration::from_millis(120)).await;
            Ok::<(), std::io::Error>(())
        });
        assert!(
            listener
                .accept(Some(Duration::from_millis(30)))
                .await
                .is_err()
        );
        let _ = client_silent.await;

        // Successful connect_client <-> listener.accept handshake + packet round-trip + short-len error + clean EOF.
        let client_opts = JdwpOptions {
            transport: JdwpTransport::Socket,
            address: Some(addr.to_string()),
            server: false,
            suspend: false,
            quiet: true,
            timeout: Some(2000),
            include_virtual_threads: true,
            ..JdwpOptions::default()
        };
        let accept_task = tokio::spawn(async move { listener.accept(None).await });
        // `connect_client` runs `handshake` expecting peer to send first; have the server side wait
        // only after sending? Wait: both `accept` and `connect_client` call `handshake` which reads
        // before writing; test `connect_client` against a raw TcpListener that writes first!
        drop(accept_task);

        let raw_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| InternalError(e.to_string()))?;
        let raw_addr = raw_listener
            .local_addr()
            .map_err(|e| InternalError(e.to_string()))?;
        let peer = tokio::spawn(async move {
            let (mut s, _) = raw_listener.accept().await?;
            s.write_all(JDWP_HANDSHAKE).await?;
            let mut ack = [0u8; 14];
            s.read_exact(&mut ack).await?;
            assert_eq!(&ack, JDWP_HANDSHAKE);
            // Send a valid 11-byte packet, then an invalid short length (4 bytes), then close.
            let mut valid = [0u8; 11];
            if let Some(prefix) = valid.get_mut(0..4) {
                prefix.copy_from_slice(&11u32.to_be_bytes());
            }
            s.write_all(&valid).await?;
            s.write_all(&5u32.to_be_bytes()).await?;
            Ok::<(), std::io::Error>(())
        });
        let conn = connect_client(&JdwpOptions {
            address: Some(raw_addr.to_string()),
            ..client_opts
        })
        .await?;
        let (mut reader, mut writer) = conn.split();
        let pkt = reader.read_packet().await?;
        assert!(pkt.is_some());
        writer
            .write_packet(&[0, 0, 0, 11, 0, 0, 0, 1, 0x80, 0, 0])
            .await?;
        assert!(reader.read_packet().await.is_err());
        let _ = peer.await;

        // `bind_listener` on an invalid address returns ConfigurationError.
        assert!(
            bind_listener(&JdwpOptions {
                transport: JdwpTransport::Socket,
                address: Some("256.256.256.256:99999".to_owned()),
                server: true,
                ..JdwpOptions::default()
            })
            .await
            .is_err()
        );

        // Truncated packet body after a valid 4-byte length header triggers body read error!
        let trunc_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| InternalError(e.to_string()))?;
        let trunc_addr = trunc_listener
            .local_addr()
            .map_err(|e| InternalError(e.to_string()))?;
        let trunc_peer = tokio::spawn(async move {
            let (mut s, _) = trunc_listener.accept().await?;
            s.write_all(JDWP_HANDSHAKE).await?;
            let mut ack = [0u8; 14];
            let _ = s.read_exact(&mut ack).await;
            // Claim 20-byte packet, only send 4-byte header + 2 bytes, then close!
            s.write_all(&20u32.to_be_bytes()).await?;
            s.write_all(&[1, 2]).await?;
            drop(s);
            Ok::<(), std::io::Error>(())
        });
        let trunc_conn = connect_client(&JdwpOptions {
            transport: JdwpTransport::Socket,
            address: Some(trunc_addr.to_string()),
            server: false,
            suspend: false,
            quiet: true,
            timeout: Some(2000),
            include_virtual_threads: true,
            ..JdwpOptions::default()
        })
        .await?;
        let (mut trunc_reader, _) = trunc_conn.split();
        assert!(trunc_reader.read_packet().await.is_err());
        let _ = trunc_peer.await;

        // Clean EOF returns Ok(None).
        let eof_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| InternalError(e.to_string()))?;
        let eof_addr = eof_listener
            .local_addr()
            .map_err(|e| InternalError(e.to_string()))?;
        let eof_peer = tokio::spawn(async move {
            let (mut s, _) = eof_listener.accept().await?;
            s.write_all(JDWP_HANDSHAKE).await?;
            let mut ack = [0u8; 14];
            let _ = s.read_exact(&mut ack).await;
            drop(s);
            Ok::<(), std::io::Error>(())
        });
        let eof_conn = connect_client(&JdwpOptions {
            transport: JdwpTransport::Socket,
            address: Some(eof_addr.to_string()),
            server: false,
            suspend: false,
            quiet: true,
            timeout: None,
            include_virtual_threads: true,
            ..JdwpOptions::default()
        })
        .await?;
        let (mut eof_reader, _eof_writer) = eof_conn.split();
        assert!(eof_reader.read_packet().await?.is_none());
        let _ = eof_peer.await;

        // Connection refused fails with ConfigurationError.
        assert!(
            connect_client(&JdwpOptions {
                transport: JdwpTransport::Socket,
                address: Some("127.0.0.1:1".to_owned()),
                server: false,
                suspend: false,
                quiet: true,
                timeout: Some(200),
                include_virtual_threads: true,
                ..JdwpOptions::default()
            })
            .await
            .is_err()
        );
        Ok(())
    }
}
