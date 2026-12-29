//! Socket handle types for managing TCP and UDP sockets.
//!
//! # Architecture: Async Socket I/O
//!
//! Socket handles use `tokio::net` types for true async I/O when possible:
//!
//! - **`Raw(socket2::Socket)`**: Pre-configured sockets before bind/connect/listen.
//!   Used during socket creation and option setting. Transitions to a specific
//!   async type once the socket's role is determined.
//!
//! - **`TcpStream(tokio::net::TcpStream)`**: Connected TCP sockets. Provides async
//!   `readable()`/`writable()` and `try_read()`/`try_write()` for non-blocking I/O
//!   that cooperates with the tokio runtime instead of blocking OS threads.
//!
//! - **`TcpListener(Arc<tokio::net::TcpListener>)`**: TCP server sockets. Arc-wrapped
//!   to allow cloning the handle for concurrent accept without removing from the map.
//!
//! - **`UdpSocket(Arc<tokio::net::UdpSocket>)`**: UDP sockets. Provides async
//!   `send_to()`/`recv_from()` for datagram I/O.
//!
//! This design eliminates the need for `spawn_blocking` + `try_clone()` on I/O
//! operations, which previously tied up threads from the blocking thread pool.

#[cfg(not(target_family = "wasm"))]
use socket2::Socket;
#[cfg(not(target_family = "wasm"))]
#[cfg(windows)]
use std::net::SocketAddr;
#[cfg(not(target_family = "wasm"))]
use std::sync::Arc;
#[cfg(windows)]
use std::sync::RwLock;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_family = "wasm"))]
use std::time::Duration;

/// Represents the underlying socket type managed by the VM.
///
/// Sockets start as `Raw` during creation and transition to specific async types:
/// - After `listen()` -> `TcpListener`
/// - After `connect()` -> `TcpStream`
/// - After `bind()` (UDP) -> `UdpSocket`
/// - After `accept()` on a listener -> new `TcpStream`
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub enum SocketType {
    /// Raw socket2 socket; used during creation and configuration before
    /// transitioning to a specific async socket type.
    Raw(Socket),
    /// Connected TCP stream for async read/write.
    TcpStream(Arc<tokio::net::TcpStream>),
    /// TCP server listener for async accept.
    TcpListener(Arc<tokio::net::TcpListener>),
    /// UDP socket for async send/receive.
    UdpSocket(Arc<tokio::net::UdpSocket>),
}

#[cfg(not(target_family = "wasm"))]
impl SocketType {
    /// Returns a reference to the raw socket, if this is a `Raw` variant.
    #[must_use]
    pub fn as_raw(&self) -> Option<&Socket> {
        match self {
            Self::Raw(s) => Some(s),
            _ => None,
        }
    }

    /// Returns a reference to the TCP stream, if this is a `TcpStream` variant.
    #[must_use]
    pub fn as_tcp_stream(&self) -> Option<&Arc<tokio::net::TcpStream>> {
        match self {
            Self::TcpStream(s) => Some(s),
            _ => None,
        }
    }

    /// Returns a reference to the TCP listener, if this is a `TcpListener` variant.
    #[must_use]
    pub fn as_tcp_listener(&self) -> Option<&Arc<tokio::net::TcpListener>> {
        match self {
            Self::TcpListener(l) => Some(l),
            _ => None,
        }
    }

    /// Returns a reference to the UDP socket, if this is a `UdpSocket` variant.
    #[must_use]
    pub fn as_udp_socket(&self) -> Option<&Arc<tokio::net::UdpSocket>> {
        match self {
            Self::UdpSocket(u) => Some(u),
            _ => None,
        }
    }

    /// Get the raw file descriptor for this socket type.
    ///
    /// This can be used with `socket2::SockRef` for option operations.
    #[cfg(unix)]
    #[must_use]
    pub fn raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        match self {
            Self::Raw(s) => s.as_raw_fd(),
            Self::TcpStream(s) => s.as_raw_fd(),
            Self::TcpListener(s) => s.as_raw_fd(),
            Self::UdpSocket(s) => s.as_raw_fd(),
        }
    }

    /// Get the raw socket handle for this socket type (Windows).
    #[cfg(windows)]
    #[must_use]
    pub fn raw_socket(&self) -> std::os::windows::io::RawSocket {
        use std::os::windows::io::AsRawSocket;
        match self {
            Self::Raw(s) => s.as_raw_socket(),
            Self::TcpStream(s) => s.as_raw_socket(),
            Self::TcpListener(s) => s.as_raw_socket(),
            Self::UdpSocket(s) => s.as_raw_socket(),
        }
    }
}

/// Shared lifecycle state for a managed socket.
///
/// Blocking Java socket operations keep a clone of this value while they are
/// waiting. Closing the Java socket marks the lifecycle closed and wakes those
/// operations even when the underlying Tokio socket is still temporarily held
/// by an in-flight future.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct SocketLifecycle {
    closed: AtomicBool,
    changed: tokio::sync::watch::Sender<bool>,
    /// Address explicitly supplied to `bind`. Winsock can report an any-local
    /// address for an IPv4 bind on an IPv6 dual-stack socket, so legacy Java
    /// socket queries retain the requested address as a fallback.
    #[cfg(windows)]
    bound_address: RwLock<Option<SocketAddr>>,
    /// Address explicitly supplied to `connect`. Retaining the requested peer
    /// avoids depending on a platform ABI round-trip for Java-visible metadata.
    #[cfg(windows)]
    peer_address: RwLock<Option<SocketAddr>>,
}

#[cfg(not(target_family = "wasm"))]
impl SocketLifecycle {
    fn new() -> Self {
        let (changed, _receiver) = tokio::sync::watch::channel(false);
        Self {
            closed: AtomicBool::new(false),
            changed,
            #[cfg(windows)]
            bound_address: RwLock::new(None),
            #[cfg(windows)]
            peer_address: RwLock::new(None),
        }
    }

    /// Record the address explicitly supplied to `bind`.
    #[cfg(windows)]
    pub fn set_bound_address(&self, address: SocketAddr) {
        if let Ok(mut bound_address) = self.bound_address.write() {
            *bound_address = Some(address);
        }
    }

    /// Return the address explicitly supplied to `bind`, if one was recorded.
    #[cfg(windows)]
    #[must_use]
    pub fn bound_address(&self) -> Option<SocketAddr> {
        let address = self.bound_address.read().ok()?;
        *address
    }

    /// Record the address explicitly supplied to `connect`.
    #[cfg(windows)]
    pub fn set_peer_address(&self, address: Option<SocketAddr>) {
        if let Ok(mut peer_address) = self.peer_address.write() {
            *peer_address = address;
        }
    }

    /// Return the address explicitly supplied to `connect`, if one was recorded.
    #[cfg(windows)]
    #[must_use]
    pub fn peer_address(&self) -> Option<SocketAddr> {
        let address = self.peer_address.read().ok()?;
        *address
    }

    /// Returns whether this socket has been closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Mark this socket closed and wake all pending operations.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.changed.send_replace(true);
        }
    }

    /// Wait until this socket is closed.
    pub async fn cancelled(&self) {
        if self.is_closed() {
            return;
        }
        let mut receiver = self.changed.subscribe();
        while !*receiver.borrow_and_update() {
            if receiver.changed().await.is_err() {
                break;
            }
        }
    }
}

/// A managed socket handle that bundles the socket type with per-socket metadata.
///
/// This consolidates what was previously spread across separate `SocketTimeouts`,
/// `SocketDomains`, and `SocketModes` maps into a single struct stored in the
/// `HandleManager`.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct SocketHandle {
    /// The underlying socket type (`Raw`, `TcpStream`, `TcpListener`, `UdpSocket`).
    pub socket_type: SocketType,
    /// The `SO_TIMEOUT` value for this socket. `None` means no timeout.
    pub timeout: Option<Duration>,
    /// Whether this socket uses IPv6.
    pub is_ipv6: bool,
    /// Whether this socket belongs to the Unix-domain address family.
    pub is_unix: bool,
    /// Whether this socket is in non-blocking mode.
    pub non_blocking: bool,
    /// Lifecycle signal shared with in-flight operations.
    pub lifecycle: Arc<SocketLifecycle>,
}

#[cfg(not(target_family = "wasm"))]
impl SocketHandle {
    /// Create a new `SocketHandle` with the given socket type and default metadata.
    #[must_use]
    pub fn new(socket_type: SocketType) -> Self {
        Self {
            socket_type,
            timeout: None,
            is_ipv6: false,
            is_unix: false,
            non_blocking: false,
            lifecycle: Arc::new(SocketLifecycle::new()),
        }
    }

    /// Replace the underlying socket while preserving all metadata and the
    /// lifecycle signal used by in-flight operations.
    #[must_use]
    pub fn with_socket_type(self, socket_type: SocketType) -> Self {
        Self {
            socket_type,
            timeout: self.timeout,
            is_ipv6: self.is_ipv6,
            is_unix: self.is_unix,
            non_blocking: self.non_blocking,
            lifecycle: self.lifecycle,
        }
    }

    /// Mark the handle closed and wake pending operations.
    pub fn close(&self) {
        self.lifecycle.close();
    }

    /// Get the timeout in milliseconds. Returns 0 if no timeout is set.
    #[must_use]
    #[expect(clippy::cast_possible_truncation)]
    pub fn timeout_millis(&self) -> i32 {
        self.timeout.map_or(0, |d| d.as_millis() as i32)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_socket_type_accessors_and_raw_fd() -> crate::Result<()> {
        let raw = crate::test_utils::raw_socket_type();
        assert!(raw.as_raw().is_some());
        assert!(raw.as_tcp_stream().is_none());
        assert!(raw.as_tcp_listener().is_none());
        assert!(raw.as_udp_socket().is_none());
        #[cfg(unix)]
        assert!(raw.raw_fd() >= 0);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let listener_addr = listener.local_addr()?;
        let accept_task = tokio::spawn(async move {
            listener
                .accept()
                .await
                .map(|(stream, _addr)| stream)
                .expect("accept")
        });
        let stream = tokio::net::TcpStream::connect(listener_addr).await?;
        let accepted_stream = accept_task.await.expect("accept task");
        drop(accepted_stream);

        let stream = SocketType::TcpStream(Arc::new(stream));
        assert!(stream.as_raw().is_none());
        assert!(stream.as_tcp_stream().is_some());
        assert!(stream.as_tcp_listener().is_none());
        assert!(stream.as_udp_socket().is_none());
        #[cfg(unix)]
        assert!(stream.raw_fd() >= 0);

        let listener = SocketType::TcpListener(Arc::new(
            tokio::net::TcpListener::bind("127.0.0.1:0").await?,
        ));
        assert!(listener.as_raw().is_none());
        assert!(listener.as_tcp_stream().is_none());
        assert!(listener.as_tcp_listener().is_some());
        assert!(listener.as_udp_socket().is_none());
        #[cfg(unix)]
        assert!(listener.raw_fd() >= 0);

        let udp =
            SocketType::UdpSocket(Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await?));
        assert!(udp.as_raw().is_none());
        assert!(udp.as_tcp_stream().is_none());
        assert!(udp.as_tcp_listener().is_none());
        assert!(udp.as_udp_socket().is_some());
        #[cfg(unix)]
        assert!(udp.raw_fd() >= 0);
        Ok(())
    }

    #[test]
    fn test_socket_handle_new_and_timeout_millis() {
        let mut handle = SocketHandle::new(crate::test_utils::raw_socket_type());
        assert!(handle.timeout.is_none());
        assert!(!handle.is_ipv6);
        assert!(!handle.is_unix);
        assert!(!handle.non_blocking);
        assert!(!handle.lifecycle.is_closed());
        assert_eq!(handle.timeout_millis(), 0);

        handle.timeout = Some(Duration::from_millis(1500));
        assert_eq!(handle.timeout_millis(), 1500);
        handle.close();
        assert!(handle.lifecycle.is_closed());
    }

    #[tokio::test]
    async fn test_socket_lifecycle_cancelled_and_with_socket_type() {
        let handle = SocketHandle::new(crate::test_utils::raw_socket_type());
        let lifecycle = handle.lifecycle.clone();
        let waiter = tokio::spawn(async move {
            lifecycle.cancelled().await;
        });
        tokio::task::yield_now().await;
        let replaced = handle.with_socket_type(crate::test_utils::raw_socket_type());
        replaced.close();
        // Closing an already-closed lifecycle is an idempotent no-op.
        replaced.close();
        waiter.await.expect("cancelled waiter");
        // Already-closed fast return path.
        replaced.lifecycle.cancelled().await;
    }
}
