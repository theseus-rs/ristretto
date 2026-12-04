//! Line-prefixed output writer for attributing concurrent JVM streams.

use std::fmt::{self, Debug, Formatter};
use std::io::{self, Write};
use std::sync::{Arc, Mutex as StdMutex};

/// A `Write` adapter that forwards lines to an inner writer with a fixed prefix and optionally
/// mirrors the raw unprefixed bytes to a shared buffer for inspection.
pub(crate) struct PrefixedWriter<W: Write> {
    prefix: &'static str,
    inner: W,
    pending: Vec<u8>,
    mirror: Option<Arc<StdMutex<Vec<u8>>>>,
}

impl<W: Write> PrefixedWriter<W> {
    /// Creates a new line-prefixed writer forwarding to `inner`.
    #[must_use]
    pub(crate) fn new(prefix: &'static str, inner: W) -> Self {
        Self {
            prefix,
            inner,
            pending: Vec::new(),
            mirror: None,
        }
    }

    /// Attaches a mirror buffer that captures every emitted prefixed line.
    #[must_use]
    pub(crate) fn with_mirror(mut self, mirror: Arc<StdMutex<Vec<u8>>>) -> Self {
        self.mirror = Some(mirror);
        self
    }

    /// Flushes any trailing unterminated partial line to the underlying writer.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if writing to the underlying stream fails.
    pub(crate) fn finish_line(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let line = std::mem::take(&mut self.pending);
        self.emit_line(&line)
    }

    fn emit_line(&mut self, line: &[u8]) -> io::Result<()> {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        self.inner.write_all(self.prefix.as_bytes())?;
        self.inner.write_all(b" ")?;
        self.inner.write_all(trimmed)?;
        self.inner.write_all(b"\n")?;
        self.inner.flush()?;

        if let Some(mirror) = &self.mirror
            && let Ok(mut buffer) = mirror.lock()
        {
            buffer.extend_from_slice(self.prefix.as_bytes());
            buffer.push(b' ');
            buffer.extend_from_slice(trimmed);
            buffer.push(b'\n');
        }
        Ok(())
    }
}

impl<W: Write> Write for PrefixedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut start = 0;
        for (index, byte) in buf.iter().enumerate() {
            if *byte == b'\n' {
                if let Some(chunk) = buf.get(start..index) {
                    self.pending.extend_from_slice(chunk);
                }
                let line = std::mem::take(&mut self.pending);
                self.emit_line(&line)?;
                start = index + 1;
            }
        }
        if let Some(remainder) = buf.get(start..) {
            self.pending.extend_from_slice(remainder);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Write> Drop for PrefixedWriter<W> {
    fn drop(&mut self) {
        let _ = self.finish_line();
    }
}

impl<W: Write> Debug for PrefixedWriter<W> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PrefixedWriter")
            .field("prefix", &self.prefix)
            .field("pending_len", &self.pending.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit test uses assertions while propagating io::Error"
)]
mod tests {
    use super::*;

    #[test]
    fn test_prefixed_writer_handles_split_and_multiline_writes() -> io::Result<()> {
        let mirror = Arc::new(StdMutex::new(Vec::new()));
        let mut output = Vec::new();
        {
            let mut writer =
                PrefixedWriter::new("[server]", &mut output).with_mirror(mirror.clone());
            writer.write_all(b"first ")?;
            writer.write_all(b"line\nsecond line\r\nthird")?;
            writer.finish_line()?;
        }

        let rendered = String::from_utf8_lossy(&output);
        assert_eq!(
            rendered,
            "[server] first line\n[server] second line\n[server] third\n"
        );
        let mirrored = mirror
            .lock()
            .map_err(|_| io::Error::other("mirror lock poisoned"))?;
        assert_eq!(mirrored.as_slice(), output.as_slice());
        Ok(())
    }
}
