//! Java compliant JDWP debugger library and `OpenJDK`-compatible `jdb` CLI.
//!
//! `ristretto_jdb` implements the Java Debug Wire Protocol (JDWP) binary wire codec, socket and
//! in-memory transports, a multiplexed [`JdwpClient`] covering all 18 standard JDWP command sets,
//! a high-level [`DebugSession`] with deferred breakpoints and Java expression evaluation, and an
//! `OpenJDK`-compatible `jdb` command-line debugger in pure Rust (`#![forbid(unsafe_code)]`).
//!
//! # Architecture
//!
//! - [`protocol`]: Complete JDWP wire protocol codec (`Packet`, `CommandSet`, `ErrorCode`, `Tag`,
//!   `EventKind`, `EventModifier`, `CompositeEvent`, `PacketReader`, `PacketWriter`, and JNI type
//!   signature utilities). Compiles on all targets including `wasm32-wasip3`.
//! - [`transport`]: [`Transport`] trait, [`InMemoryTransport`] (all targets), plus native TCP
//!   `dt_socket` [`SocketTransport`], [`SocketListener`], and [`LaunchingConnector`].
//! - [`client`]: Multiplexed [`JdwpClient`] correlating command replies while delivering
//!   asynchronous `Event.Composite` batches.
//! - [`expr`]: Java expression lexer and recursive-descent parser.
//! - [`session`]: High-level [`DebugSession`] managing caches, deferred breakpoints, watchpoints,
//!   exception catches, stepping, source listings, expression evaluation, and mutation.
//! - `cli` (behind the default `cli` feature): `OpenJDK`-compatible `jdb` CLI runner and
//!   interactive shell.
//!
//! # Library Usage
//!
//! ```rust,no_run
//! use ristretto_jdb::{DebugSession, JdwpClient, SocketTransport};
//!
//! let transport = SocketTransport::attach("127.0.0.1:5005")?;
//! let client = JdwpClient::connect(Box::new(transport))?;
//! let version = client.vm_version()?;
//! println!("Connected to {} ({})", version.vm_name, version.vm_version);
//!
//! let mut session = DebugSession::new(client);
//! session.set_breakpoint_at_line("com.example.Main", 12)?;
//! # Ok::<(), ristretto_jdb::Error>(())
//! ```

#![forbid(unsafe_code)]

#[cfg(feature = "cli")]
pub mod cli;
pub mod client;
pub mod error;
pub mod expr;
pub mod protocol;
pub mod session;
pub mod transport;

pub use client::{
    Capabilities, CapabilitiesNew, ClassInfo, ClassMatchInfo, ClassPaths, ConstantPoolInfo,
    FieldInfo, FrameInfo, InvokeResult, JdwpClient, LineEntry, LineTable, MethodInfo, MonitorInfo,
    MonitorStackDepthInfo, NestedTypeInfo, NewInstanceResult, ThreadGroupChildren,
    ThreadStatusInfo, VariableSlot, VariableTable, VmVersion,
};
pub use error::{Error, Result};
pub use expr::{BinaryOp, Expr, Literal, UnaryOp, parse_assignment, parse_expr};
pub use protocol::{
    ClassStatus, CommandPacket, CommandSet, CompositeEvent, ErrorCode, Event, EventKind,
    EventModifier, HEADER_LEN, IdSizes, InvokeOptions, JDWP_HANDSHAKE, Location, Packet,
    PacketReader, PacketWriter, REPLY_FLAG, ReplyPacket, SUSPEND_STATUS_SUSPENDED, StepDepth,
    StepSize, SuspendPolicy, Tag, TaggedObjectId, TaggedValue, ThreadStatus, TypeTag,
    UntaggedValue, class_name_to_signature, class_pattern_matches, parse_method_param_tags,
    parse_method_signature, signature_to_type_name,
};
pub use session::{
    BreakpointEntry, BreakpointOptions, BreakpointTarget, DEFAULT_EXCLUDES, DebugSession,
    ExceptionCatchEntry, LocalVariable, ProcessedEvents, RequestStatus, WatchKind, WatchpointEntry,
};
pub use transport::{
    InMemoryTransport, StreamTransportReader, StreamTransportWriter, Transport, TransportReader,
    TransportWriter, client_handshake, parse_socket_address, server_handshake,
};

#[cfg(not(target_family = "wasm"))]
pub use transport::{
    LaunchConfig, LaunchedProcess, LaunchingConnector, SocketListener, SocketTransport,
    resolve_java_binary,
};
