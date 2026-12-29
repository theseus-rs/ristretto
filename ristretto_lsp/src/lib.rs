//! Pure-Rust Java 1.0–25 Language Server Protocol (LSP 3.17) library and CLI powered by
//! [`ristretto_compiler`].
//!
//! `ristretto_lsp` exposes a transport-agnostic [`LspServer`] state machine that processes
//! JSON-RPC 2.0 messages identically over native `stdio`/TCP transports (via the `cli` feature and
//! `ristretto-lsp` binary) and inside WebAssembly browser workers (such as the Ristretto Java Web
//! Playground).

#![forbid(unsafe_code)]

pub mod document;
pub mod error;
pub mod features;
pub mod formatter;
pub mod jsonrpc;
pub mod position;
pub mod server;

#[cfg(feature = "cli")]
pub mod cli;
#[cfg(feature = "cli")]
pub mod project;
#[cfg(feature = "cli")]
pub mod transport;

pub use document::DocumentStore;
pub use error::{Error, Result};
pub use jsonrpc::{
    IncomingMessage, OutgoingMessage, RequestId, RpcError, RpcNotification, RpcResponse,
};
pub use position::PositionEncoding;
pub use server::{DiscoveredProject, LspConfig, LspServer, server_capabilities};
