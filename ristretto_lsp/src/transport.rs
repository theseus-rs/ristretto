//! Native `stdio` and optional TCP `Content-Length` framed JSON-RPC transport loops.

use crate::error::Result;
use crate::jsonrpc::{read_framed_message, write_framed_message};
use crate::server::LspServer;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::net::TcpListener;

/// Run the LSP server loop over standard input and standard output.
///
/// # Errors
///
/// Returns an error if reading from stdin or writing to stdout fails.
pub fn serve_stdio(server: &mut LspServer) -> Result<i32> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    serve_streams(&mut reader, &mut writer, server)
}

/// Listen on TCP `addr` (e.g. `127.0.0.1:9257`) and serve a single LSP client session.
///
/// # Errors
///
/// Returns an error if binding, accepting, or stream I/O fails.
pub fn serve_tcp(addr: &str, server: &mut LspServer) -> Result<i32> {
    let listener = TcpListener::bind(addr)?;
    tracing::info!("ristretto-lsp listening on tcp://{addr}");
    let (stream, peer) = listener.accept()?;
    tracing::info!("ristretto-lsp accepted client from {peer}");
    let read_stream = stream.try_clone()?;
    let mut reader = BufReader::new(read_stream);
    let mut writer = BufWriter::new(stream);
    serve_streams(&mut reader, &mut writer, server)
}

/// Drive [`LspServer`] over arbitrary buffered `reader` and `writer` streams until `exit` or EOF.
///
/// # Errors
///
/// Returns an error on malformed framing or underlying stream I/O failure.
pub fn serve_streams<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    server: &mut LspServer,
) -> Result<i32> {
    while let Some(raw) = read_framed_message(reader)? {
        let outgoing = server.handle_raw(&raw);
        for message in outgoing {
            write_framed_message(writer, &message)?;
        }
        if server.has_exited() {
            return Ok(server.exit_code());
        }
    }
    Ok(server.exit_code())
}
