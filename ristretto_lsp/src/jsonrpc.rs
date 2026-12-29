//! JSON-RPC 2.0 message types and `Content-Length` framing codec for LSP.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, Write};

/// Standard JSON-RPC 2.0 error codes and LSP-defined codes.
pub mod error_codes {
    /// Invalid JSON was received by the server.
    pub const PARSE_ERROR: i32 = -32700;
    /// The JSON sent is not a valid Request object.
    pub const INVALID_REQUEST: i32 = -32600;
    /// The method does not exist / is not available.
    pub const METHOD_NOT_FOUND: i32 = -32601;
    /// Invalid method parameter(s).
    pub const INVALID_PARAMS: i32 = -32602;
    /// Internal JSON-RPC error.
    pub const INTERNAL_ERROR: i32 = -32603;
    /// Server received a request before `initialize`.
    pub const SERVER_NOT_INITIALIZED: i32 = -32002;
    /// Request was cancelled by client.
    pub const REQUEST_CANCELLED: i32 = -32800;
}

/// Maximum accepted LSP Content-Length payload (64 MiB) to guard against malformed streams.
const MAX_CONTENT_LENGTH: usize = 64 * 1024 * 1024;
/// Maximum accepted byte length of a single LSP header line (8 KiB).
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
/// Maximum number of headers allowed per LSP message frame.
const MAX_HEADER_COUNT: usize = 64;

/// JSON-RPC request identifier (`number` or `string`).
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// Numeric request ID.
    Number(i64),
    /// String request ID.
    String(String),
}

/// Incoming JSON-RPC 2.0 message (request, notification, or client response).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IncomingMessage {
    /// Protocol version (`"2.0"`).
    #[serde(default = "default_jsonrpc")]
    pub jsonrpc: String,
    /// Present for requests and responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    /// Present for requests and notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Request/notification parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// Present if this is a response from the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Present if this is an error response from the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// Outgoing JSON-RPC 2.0 response.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    /// Always `"2.0"`.
    #[serde(default = "default_jsonrpc")]
    pub jsonrpc: String,
    /// Matching request ID (or `None` for parse error).
    pub id: Option<RequestId>,
    /// Successful result payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    /// Create a successful JSON-RPC response.
    #[must_use]
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    /// Create an error JSON-RPC response.
    #[must_use]
    pub fn err(id: Option<RequestId>, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

/// Outgoing JSON-RPC 2.0 notification.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RpcNotification {
    /// Always `"2.0"`.
    #[serde(default = "default_jsonrpc")]
    pub jsonrpc: String,
    /// LSP notification method name (e.g. `textDocument/publishDiagnostics`).
    pub method: String,
    /// Notification parameters.
    pub params: Value,
}

impl RpcNotification {
    /// Create a JSON-RPC notification.
    #[must_use]
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            method: method.into(),
            params,
        }
    }
}

/// Outgoing JSON-RPC 2.0 message (either a response or a server-initiated notification).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OutgoingMessage {
    /// Response to a client request.
    Response(RpcResponse),
    /// Server-initiated notification.
    Notification(RpcNotification),
}

/// JSON-RPC 2.0 error object.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// Numeric error code.
    pub code: i32,
    /// Human-readable error message.
    pub message: String,
    /// Optional structured error data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

fn default_jsonrpc() -> String {
    "2.0".to_string()
}

/// Read a single `Content-Length` framed JSON-RPC message from `reader`.
///
/// Returns `Ok(None)` on clean EOF before any header bytes are read.
///
/// # Errors
///
/// Returns an error on I/O failure, missing/invalid `Content-Length` header, or truncated body.
pub fn read_framed_message<R: BufRead>(reader: &mut R) -> Result<Option<String>> {
    let mut content_length: Option<usize> = None;
    let mut saw_header = false;
    let mut header_count: usize = 0;

    loop {
        let Some(line) = read_bounded_header_line(reader)? else {
            if !saw_header {
                return Ok(None);
            }
            return Err(Error::Protocol(
                "unexpected EOF while reading LSP headers".to_string(),
            ));
        };
        saw_header = true;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADER_COUNT {
            return Err(Error::Protocol(format!(
                "LSP header count exceeded maximum {MAX_HEADER_COUNT}"
            )));
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| Error::Protocol(format!("invalid Content-Length header: {value}")))?;
            if parsed > MAX_CONTENT_LENGTH {
                return Err(Error::Protocol(format!(
                    "Content-Length {parsed} exceeds maximum {MAX_CONTENT_LENGTH}"
                )));
            }
            content_length = Some(parsed);
        }
    }

    let length = content_length
        .ok_or_else(|| Error::Protocol("missing Content-Length header".to_string()))?;
    let mut buf = vec![0u8; length];
    reader.read_exact(&mut buf)?;
    let body = String::from_utf8(buf)
        .map_err(|e| Error::Protocol(format!("non-UTF-8 LSP payload: {e}")))?;
    Ok(Some(body))
}

fn read_bounded_header_line<R: BufRead>(reader: &mut R) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            return Err(Error::Protocol(
                "unexpected EOF while reading LSP header line".to_string(),
            ));
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let take = newline_pos.map_or(available.len(), |pos| pos + 1);
        if bytes.len().saturating_add(take) > MAX_HEADER_LINE_BYTES {
            return Err(Error::Protocol(format!(
                "LSP header line exceeds maximum {MAX_HEADER_LINE_BYTES} bytes"
            )));
        }
        if let Some(chunk) = available.get(..take) {
            bytes.extend_from_slice(chunk);
        }
        reader.consume(take);
        if newline_pos.is_some() {
            let line = String::from_utf8(bytes)
                .map_err(|e| Error::Protocol(format!("non-UTF-8 LSP header line: {e}")))?;
            return Ok(Some(line));
        }
    }
}

/// Write a single JSON-RPC message with LSP `Content-Length` framing to `writer`.
///
/// # Errors
///
/// Returns an error if serialization or writing to `writer` fails.
pub fn write_framed_message<W: Write>(writer: &mut W, message: &OutgoingMessage) -> Result<()> {
    let payload = serde_json::to_string(message)?;
    write_framed_raw(writer, &payload)
}

/// Write a raw JSON string with LSP `Content-Length` framing to `writer`.
///
/// # Errors
///
/// Returns an error if writing or flushing fails.
pub fn write_framed_raw<W: Write>(writer: &mut W, json: &str) -> Result<()> {
    write!(writer, "Content-Length: {}\r\n\r\n{}", json.len(), json)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_framed_roundtrip() {
        let msg = OutgoingMessage::Notification(RpcNotification::new(
            "window/logMessage",
            serde_json::json!({"type": 3, "message": "hello ☕"}),
        ));
        let mut buf = Vec::new();
        write_framed_message(&mut buf, &msg).expect("write");
        let mut cursor = Cursor::new(buf);
        let raw = read_framed_message(&mut cursor)
            .expect("read")
            .expect("some");
        let parsed: Value = serde_json::from_str(&raw).expect("json");
        assert_eq!(
            parsed.get("method").and_then(Value::as_str),
            Some("window/logMessage")
        );
        assert_eq!(
            parsed
                .get("params")
                .and_then(|p| p.get("message"))
                .and_then(Value::as_str),
            Some("hello ☕")
        );
        assert!(read_framed_message(&mut cursor).expect("eof").is_none());
    }

    #[test]
    fn covers_all_framed_message_error_paths_in_single_instantiation() {
        // EOF mid-headers
        let mut cursor = Cursor::new(b"Content-Length: 5\r\n".to_vec());
        assert!(read_framed_message(&mut cursor).is_err());

        // Header count exceeded (> MAX_HEADER_COUNT)
        let mut many_headers = Vec::new();
        for i in 0..=(MAX_HEADER_COUNT + 1) {
            many_headers.extend_from_slice(format!("X-H{i}: v\r\n").as_bytes());
        }
        many_headers.extend_from_slice(b"\r\n");
        let mut cursor = Cursor::new(many_headers);
        assert!(read_framed_message(&mut cursor).is_err());

        // Invalid Content-Length
        let mut cursor = Cursor::new(b"Content-Length: nope\r\n\r\n".to_vec());
        assert!(read_framed_message(&mut cursor).is_err());

        // Content-Length exceeds MAX_CONTENT_LENGTH
        let mut cursor =
            Cursor::new(format!("Content-Length: {}\r\n\r\n", MAX_CONTENT_LENGTH + 1).into_bytes());
        assert!(read_framed_message(&mut cursor).is_err());

        // Missing Content-Length header
        let mut cursor = Cursor::new(b"Content-Type: application/json\r\n\r\n".to_vec());
        assert!(read_framed_message(&mut cursor).is_err());

        // Non-UTF-8 body
        let mut bad_body = b"Content-Length: 2\r\n\r\n".to_vec();
        bad_body.extend_from_slice(&[0xFF, 0xFE]);
        let mut cursor = Cursor::new(bad_body);
        assert!(read_framed_message(&mut cursor).is_err());

        // EOF mid header line (no newline)
        let mut cursor = Cursor::new(b"Content-Length: 1".to_vec());
        assert!(read_framed_message(&mut cursor).is_err());

        // Header line exceeds MAX_HEADER_LINE_BYTES
        let mut long_line = vec![b'a'; MAX_HEADER_LINE_BYTES + 2];
        long_line.push(b'\n');
        let mut cursor = Cursor::new(long_line);
        assert!(read_framed_message(&mut cursor).is_err());

        // Non-UTF-8 header line
        let mut cursor = Cursor::new(vec![0xFF, 0xFE, b'\n']);
        assert!(read_framed_message(&mut cursor).is_err());
    }
}
