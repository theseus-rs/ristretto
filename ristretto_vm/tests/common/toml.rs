//! Minimal, strict, zero-dependency TOML parser for conformance catalogs.
//!
//! Supports tables, nested dotted tables, arrays of tables (`[[...]]`), inline tables,
//! multiline arrays, basic/literal/multiline strings, booleans, integers, and comments.

#![cfg(not(target_family = "wasm"))]

use std::collections::BTreeMap;

/// A parsed TOML value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    String(String),
    Integer(i64),
    Bool(bool),
    Array(Vec<Self>),
    Table(BTreeMap<String, Self>),
}

impl Value {
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(v) => Some(*v),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_table(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Table(t) => Some(t),
            _ => None,
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        let t = self.as_table()?;
        t.get(key)
    }
}

/// Parses a TOML document into a root table.
///
/// # Errors
/// Returns a human-readable error message with line number on syntax error.
pub fn parse(input: &str) -> Result<BTreeMap<String, Value>, String> {
    let mut parser = Parser::new(input);
    parser.parse_document()
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn err(&self, msg: impl std::fmt::Display) -> String {
        format!("TOML parse error at line {}: {msg}", self.line)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r')) {
            self.bump();
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.bump();
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.bump() {
                    if b == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn skip_line_tail(&mut self) -> Result<(), String> {
        self.skip_inline_ws();
        if self.peek() == Some(b'#') {
            while let Some(b) = self.bump() {
                if b == b'\n' {
                    break;
                }
            }
            return Ok(());
        }
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => {
                self.bump();
                Ok(())
            }
            Some(other) => Err(self.err(format!("unexpected trailing byte '{}'", other as char))),
        }
    }

    fn parse_document(&mut self) -> Result<BTreeMap<String, Value>, String> {
        let mut root = BTreeMap::new();
        let mut current_path: Vec<String> = Vec::new();

        loop {
            self.skip_ws_and_comments();
            let Some(ch) = self.peek() else {
                break;
            };
            if ch == b'[' {
                if self.peek_at(1) == Some(b'[') {
                    self.bump();
                    self.bump();
                    let path = self.parse_key_path()?;
                    self.skip_inline_ws();
                    if self.bump() != Some(b']') || self.bump() != Some(b']') {
                        return Err(self.err("expected ']]'"));
                    }
                    self.skip_line_tail()?;
                    ensure_array_table(&mut root, &path)?;
                    current_path = path;
                } else {
                    self.bump();
                    let path = self.parse_key_path()?;
                    self.skip_inline_ws();
                    if self.bump() != Some(b']') {
                        return Err(self.err("expected ']'"));
                    }
                    self.skip_line_tail()?;
                    ensure_table(&mut root, &path)?;
                    current_path = path;
                }
            } else {
                let key_path = self.parse_key_path()?;
                self.skip_inline_ws();
                if self.bump() != Some(b'=') {
                    return Err(self.err("expected '='"));
                }
                self.skip_inline_ws();
                let value = self.parse_value()?;
                self.skip_line_tail()?;
                let target = resolve_table_mut(&mut root, &current_path)?;
                insert_nested(target, &key_path, value)?;
            }
        }
        Ok(root)
    }

    fn parse_key_path(&mut self) -> Result<Vec<String>, String> {
        let mut parts = Vec::new();
        loop {
            self.skip_inline_ws();
            parts.push(self.parse_key_segment()?);
            self.skip_inline_ws();
            if self.peek() == Some(b'.') {
                self.bump();
            } else {
                break;
            }
        }
        Ok(parts)
    }

    fn parse_key_segment(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(b'"') => self.parse_basic_string(),
            Some(b'\'') => self.parse_literal_string(),
            Some(_) => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                        self.bump();
                    } else {
                        break;
                    }
                }
                if self.pos == start {
                    return Err(self.err("expected key"));
                }
                self.src
                    .get(start..self.pos)
                    .map(str::to_string)
                    .ok_or_else(|| self.err("invalid UTF-8 in key"))
            }
            None => Err(self.err("unexpected EOF while parsing key")),
        }
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_inline_ws();
        match self.peek() {
            Some(b'"') => {
                if self.peek_at(1) == Some(b'"') && self.peek_at(2) == Some(b'"') {
                    self.parse_multiline_basic_string().map(Value::String)
                } else {
                    self.parse_basic_string().map(Value::String)
                }
            }
            Some(b'\'') => {
                if self.peek_at(1) == Some(b'\'') && self.peek_at(2) == Some(b'\'') {
                    self.parse_multiline_literal_string().map(Value::String)
                } else {
                    self.parse_literal_string().map(Value::String)
                }
            }
            Some(b'[') => self.parse_array().map(Value::Array),
            Some(b'{') => self.parse_inline_table().map(Value::Table),
            Some(b't' | b'f') => self.parse_bool().map(Value::Bool),
            Some(b'0'..=b'9' | b'-' | b'+') => self.parse_integer().map(Value::Integer),
            Some(other) => Err(self.err(format!("unexpected value start '{}'", other as char))),
            None => Err(self.err("unexpected EOF while parsing value")),
        }
    }

    fn parse_basic_string(&mut self) -> Result<String, String> {
        if self.bump() != Some(b'"') {
            return Err(self.err("expected '\"'"));
        }
        let mut out = String::new();
        while let Some(b) = self.bump() {
            match b {
                b'"' => return Ok(out),
                b'\\' => out.push(self.parse_escape()?),
                b'\n' => return Err(self.err("unterminated basic string")),
                _ => {
                    let ch = self.decode_utf8_char(b)?;
                    out.push(ch);
                }
            }
        }
        Err(self.err("unterminated basic string"))
    }

    fn parse_multiline_basic_string(&mut self) -> Result<String, String> {
        for _ in 0..3 {
            if self.bump() != Some(b'"') {
                return Err(self.err("expected '\"\"\"'"));
            }
        }
        if self.peek() == Some(b'\r') && self.peek_at(1) == Some(b'\n') {
            self.bump();
            self.bump();
        } else if self.peek() == Some(b'\n') {
            self.bump();
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            if self.peek() == Some(b'"')
                && self.peek_at(1) == Some(b'"')
                && self.peek_at(2) == Some(b'"')
            {
                self.bump();
                self.bump();
                self.bump();
                return Ok(out);
            }
            let Some(b) = self.bump() else {
                break;
            };
            if b == b'\\' {
                if self.skip_line_ending_backslash() {
                    continue;
                }
                out.push(self.parse_escape()?);
            } else {
                let ch = self.decode_utf8_char(b)?;
                out.push(ch);
            }
        }
        Err(self.err("unterminated multiline basic string"))
    }

    fn skip_line_ending_backslash(&mut self) -> bool {
        let saved_pos = self.pos;
        let saved_line = self.line;
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r')) {
            self.bump();
        }
        if self.peek() == Some(b'\n') {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.bump();
            }
            true
        } else {
            self.pos = saved_pos;
            self.line = saved_line;
            false
        }
    }

    fn parse_literal_string(&mut self) -> Result<String, String> {
        if self.bump() != Some(b'\'') {
            return Err(self.err("expected '\''"));
        }
        let start = self.pos;
        while let Some(b) = self.bump() {
            if b == b'\'' {
                return self
                    .src
                    .get(start..self.pos - 1)
                    .map(str::to_string)
                    .ok_or_else(|| self.err("invalid UTF-8 in literal string"));
            }
            if b == b'\n' {
                return Err(self.err("unterminated literal string"));
            }
        }
        Err(self.err("unterminated literal string"))
    }

    fn parse_multiline_literal_string(&mut self) -> Result<String, String> {
        for _ in 0..3 {
            if self.bump() != Some(b'\'') {
                return Err(self.err("expected '''"));
            }
        }
        if self.peek() == Some(b'\r') && self.peek_at(1) == Some(b'\n') {
            self.bump();
            self.bump();
        } else if self.peek() == Some(b'\n') {
            self.bump();
        }
        let start = self.pos;
        while self.pos < self.bytes.len() {
            if self.peek() == Some(b'\'')
                && self.peek_at(1) == Some(b'\'')
                && self.peek_at(2) == Some(b'\'')
            {
                let end = self.pos;
                self.bump();
                self.bump();
                self.bump();
                return self
                    .src
                    .get(start..end)
                    .map(str::to_string)
                    .ok_or_else(|| self.err("invalid UTF-8 in multiline literal string"));
            }
            self.bump();
        }
        Err(self.err("unterminated multiline literal string"))
    }

    fn parse_escape(&mut self) -> Result<char, String> {
        match self.bump() {
            Some(b'b') => Ok('\u{0008}'),
            Some(b't') => Ok('\t'),
            Some(b'n') => Ok('\n'),
            Some(b'f') => Ok('\u{000C}'),
            Some(b'r') => Ok('\r'),
            Some(b'"') => Ok('"'),
            Some(b'\\') => Ok('\\'),
            Some(b'u') => self.parse_unicode_escape(4),
            Some(b'U') => self.parse_unicode_escape(8),
            Some(other) => Err(self.err(format!("invalid escape '\\{}'", other as char))),
            None => Err(self.err("unexpected EOF in escape")),
        }
    }

    fn parse_unicode_escape(&mut self, digits: usize) -> Result<char, String> {
        let start = self.pos;
        for _ in 0..digits {
            if self.bump().is_none() {
                return Err(self.err("truncated unicode escape"));
            }
        }
        let hex = self
            .src
            .get(start..self.pos)
            .ok_or_else(|| self.err("invalid unicode escape slice"))?;
        let code = u32::from_str_radix(hex, 16)
            .map_err(|e| self.err(format!("invalid unicode escape '{hex}': {e}")))?;
        char::from_u32(code).ok_or_else(|| self.err(format!("invalid unicode scalar {code:#x}")))
    }

    fn decode_utf8_char(&mut self, first: u8) -> Result<char, String> {
        if first < 0x80 {
            return Ok(char::from(first));
        }
        let start = self.pos - 1;
        let width = if first & 0xE0 == 0xC0 {
            2
        } else if first & 0xF0 == 0xE0 {
            3
        } else if first & 0xF8 == 0xF0 {
            4
        } else {
            return Err(self.err("invalid UTF-8 lead byte"));
        };
        for _ in 1..width {
            if self.bump().is_none() {
                return Err(self.err("truncated UTF-8 sequence"));
            }
        }
        let slice = self
            .src
            .get(start..self.pos)
            .ok_or_else(|| self.err("invalid UTF-8 sequence"))?;
        slice
            .chars()
            .next()
            .ok_or_else(|| self.err("empty UTF-8 sequence"))
    }

    fn parse_array(&mut self) -> Result<Vec<Value>, String> {
        if self.bump() != Some(b'[') {
            return Err(self.err("expected '['"));
        }
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.bump();
                return Ok(items);
            }
            items.push(self.parse_value()?);
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b',') => {
                    self.bump();
                }
                Some(b']') => {
                    self.bump();
                    return Ok(items);
                }
                _ => return Err(self.err("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<BTreeMap<String, Value>, String> {
        if self.bump() != Some(b'{') {
            return Err(self.err("expected '{'"));
        }
        let mut map = BTreeMap::new();
        loop {
            self.skip_inline_ws();
            if self.peek() == Some(b'}') {
                self.bump();
                return Ok(map);
            }
            let key_path = self.parse_key_path()?;
            self.skip_inline_ws();
            if self.bump() != Some(b'=') {
                return Err(self.err("expected '=' in inline table"));
            }
            self.skip_inline_ws();
            let value = self.parse_value()?;
            insert_nested(&mut map, &key_path, value)?;
            self.skip_inline_ws();
            match self.peek() {
                Some(b',') => {
                    self.bump();
                }
                Some(b'}') => {
                    self.bump();
                    return Ok(map);
                }
                _ => return Err(self.err("expected ',' or '}' in inline table")),
            }
        }
    }

    fn parse_bool(&mut self) -> Result<bool, String> {
        if self
            .src
            .get(self.pos..)
            .is_some_and(|s| s.starts_with("true"))
        {
            self.pos += 4;
            Ok(true)
        } else if self
            .src
            .get(self.pos..)
            .is_some_and(|s| s.starts_with("false"))
        {
            self.pos += 5;
            Ok(false)
        } else {
            Err(self.err("invalid boolean"))
        }
    }

    fn parse_integer(&mut self) -> Result<i64, String> {
        let start = self.pos;
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.bump();
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_hexdigit() || b == b'_' || b == b'x' || b == b'X' {
                self.bump();
            } else {
                break;
            }
        }
        let raw = self
            .src
            .get(start..self.pos)
            .ok_or_else(|| self.err("invalid integer slice"))?;
        let cleaned = raw.replace('_', "");
        if let Some(hex) = cleaned
            .strip_prefix("0x")
            .or_else(|| cleaned.strip_prefix("0X"))
        {
            i64::from_str_radix(hex, 16)
                .map_err(|e| self.err(format!("invalid hex integer '{raw}': {e}")))
        } else {
            cleaned
                .parse::<i64>()
                .map_err(|e| self.err(format!("invalid integer '{raw}': {e}")))
        }
    }
}

fn ensure_table(root: &mut BTreeMap<String, Value>, path: &[String]) -> Result<(), String> {
    let mut current = root;
    for segment in path {
        let entry = current
            .entry(segment.clone())
            .or_insert_with(|| Value::Table(BTreeMap::new()));
        current = match entry {
            Value::Table(t) => t,
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Table(t)) => t,
                _ => return Err(format!("expected table array at '{segment}'")),
            },
            _ => return Err(format!("cannot open table at non-table key '{segment}'")),
        };
    }
    Ok(())
}

fn ensure_array_table(root: &mut BTreeMap<String, Value>, path: &[String]) -> Result<(), String> {
    let Some((last, parents)) = path.split_last() else {
        return Err("empty array-of-tables path".to_string());
    };
    let mut current = root;
    for segment in parents {
        let entry = current
            .entry(segment.clone())
            .or_insert_with(|| Value::Table(BTreeMap::new()));
        current = match entry {
            Value::Table(t) => t,
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Table(t)) => t,
                _ => return Err(format!("expected table array at '{segment}'")),
            },
            _ => return Err(format!("cannot traverse non-table key '{segment}'")),
        };
    }
    let entry = current
        .entry(last.clone())
        .or_insert_with(|| Value::Array(Vec::new()));
    match entry {
        Value::Array(arr) => {
            arr.push(Value::Table(BTreeMap::new()));
            Ok(())
        }
        _ => Err(format!("key '{last}' is not an array of tables")),
    }
}

fn resolve_table_mut<'a>(
    root: &'a mut BTreeMap<String, Value>,
    path: &[String],
) -> Result<&'a mut BTreeMap<String, Value>, String> {
    let mut current = root;
    for segment in path {
        let entry = current
            .get_mut(segment)
            .ok_or_else(|| format!("missing table '{segment}'"))?;
        current = match entry {
            Value::Table(t) => t,
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Table(t)) => t,
                _ => return Err(format!("empty array table '{segment}'")),
            },
            _ => return Err(format!("key '{segment}' is not a table")),
        };
    }
    Ok(current)
}

fn insert_nested(
    table: &mut BTreeMap<String, Value>,
    path: &[String],
    value: Value,
) -> Result<(), String> {
    let Some((last, parents)) = path.split_last() else {
        return Err("empty key path".to_string());
    };
    let mut current = table;
    for segment in parents {
        let entry = current
            .entry(segment.clone())
            .or_insert_with(|| Value::Table(BTreeMap::new()));
        current = match entry {
            Value::Table(t) => t,
            _ => return Err(format!("cannot traverse non-table '{segment}'")),
        };
    }
    if current.contains_key(last) {
        return Err(format!("duplicate key '{last}'"));
    }
    current.insert(last.clone(), value);
    Ok(())
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "TOML parser test uses assertions in Result-returning test"
)]
mod tests {
    use super::*;

    #[test]
    fn parses_tables_arrays_inline_and_multiline() -> Result<(), String> {
        let doc = r#"
# comment
version = 2
suite = "jvms/ch5_linking"
inventory = true

[sets]
all = ["8", "11", "17", "21", "25"]

[[case]]
id = "JVMS.5.3.5"
java = "$all"
axes = { mode = ["a", "b"], kind = "x" }
expect = """
Multi-line \
joined text."""
[[case.xfail]]
java = ["8"]
engine = ["jit"]
reason = "pending"
"#;
        let root = parse(doc)?;
        assert_eq!(root.get("version").and_then(Value::as_i64), Some(2));
        assert_eq!(root.get("inventory").and_then(Value::as_bool), Some(true));
        let cases = root
            .get("case")
            .and_then(Value::as_array)
            .ok_or("missing case array")?;
        assert_eq!(cases.len(), 1);
        let case = cases.first().ok_or("missing first case")?;
        assert_eq!(
            case.get("expect").and_then(Value::as_str),
            Some("Multi-line joined text.")
        );
        let xfails = case
            .get("xfail")
            .and_then(Value::as_array)
            .ok_or("missing xfail")?;
        assert_eq!(xfails.len(), 1);
        Ok(())
    }
}
