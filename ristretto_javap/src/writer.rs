//! Indentation- and column-aware writer mirroring `OpenJDK` `javap`'s `BasicWriter`.

use std::fmt::{self, Write};

pub(crate) const LINE_SEPARATOR: &str = if cfg!(windows) { "\r\n" } else { "\n" };

const INDENT_WIDTH: usize = 2;
const TAB_COLUMN: usize = 40;

/// Writer that tracks indentation depth and current line column to reproduce `OpenJDK` `javap`'s
/// exact column alignment (including `//` comment tabs at `indent * 2 + 40`) and line-ending
/// trailing-space trimming.
#[derive(Debug)]
pub(crate) struct IndentWriter<W: Write> {
    inner: W,
    indent: usize,
    line_buf: String,
    line_col: usize,
    has_indent: bool,
}

impl<W: Write> IndentWriter<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            indent: 0,
            line_buf: String::with_capacity(128),
            line_col: 0,
            has_indent: false,
        }
    }

    pub(crate) fn indent(&mut self, delta: isize) {
        if delta >= 0 {
            self.indent = self.indent.saturating_add(delta.unsigned_abs());
        } else {
            self.indent = self.indent.saturating_sub(delta.unsigned_abs());
        }
    }

    fn ensure_indent(&mut self) {
        if !self.has_indent {
            let spaces = self.indent * INDENT_WIDTH;
            for _ in 0..spaces {
                self.line_buf.push(' ');
            }
            self.line_col = spaces;
            self.has_indent = true;
        }
    }

    fn flush_line(&mut self) -> fmt::Result {
        let trimmed = self.line_buf.trim_end_matches(' ');
        self.inner.write_str(trimmed)?;
        self.inner.write_char('\n')?;
        self.line_buf.clear();
        self.line_col = 0;
        self.has_indent = false;
        Ok(())
    }

    pub(crate) fn print(&mut self, text: &str) -> fmt::Result {
        if text.is_empty() {
            return Ok(());
        }
        for (index, segment) in text.split('\n').enumerate() {
            if index > 0 {
                self.flush_line()?;
            }
            if !segment.is_empty() {
                self.ensure_indent();
                self.line_buf.push_str(segment);
                self.line_col += segment.chars().count();
            }
        }
        Ok(())
    }

    pub(crate) fn println(&mut self, text: &str) -> fmt::Result {
        if !text.is_empty() {
            self.print(text)?;
        }
        self.newline()
    }

    pub(crate) fn newline(&mut self) -> fmt::Result {
        self.flush_line()
    }

    pub(crate) fn print_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
        let formatted = args.to_string();
        self.print(&formatted)
    }

    pub(crate) fn println_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
        let formatted = args.to_string();
        self.println(&formatted)
    }

    /// Pad with spaces to `indent * 2 + 40`, emitting at least one space if already past it.
    pub(crate) fn tab(&mut self) {
        self.ensure_indent();
        let target = self.indent * INDENT_WIDTH + TAB_COLUMN;
        let spaces = if self.line_col < target {
            target - self.line_col
        } else {
            1
        };
        for _ in 0..spaces {
            self.line_buf.push(' ');
        }
        self.line_col += spaces;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn println_empty_string_emits_newline_only() {
        let mut out = String::new();
        let mut writer = IndentWriter::new(&mut out);
        writer.println("").unwrap();
        assert_eq!(out, "\n");
    }
}
