//! Decoded JFR events and structured stack-trace / method accessors.

use crate::value::{StructValue, Value};
use indexmap::IndexMap;
use std::fmt::Write as _;

/// A decoded stack frame extracted from a `jdk.types.StackFrame` struct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackFrame {
    /// Fully-qualified binary class name (dot-separated, e.g., `"java.lang.Thread"`).
    pub class_name: String,
    /// Method name (e.g., `"run"`).
    pub method_name: String,
    /// Raw JVM method descriptor (e.g., `"()V"`).
    pub descriptor: String,
    /// Source line number (`-1` if unavailable).
    pub line_number: i32,
    /// Bytecode index (`-1` if unavailable).
    pub bytecode_index: i32,
    /// Frame type description (e.g., `"Interpreted"`, `"JIT compiled"`, `"Inlined"`, `"Native"`).
    pub frame_type: Option<String>,
}

impl StackFrame {
    /// Formats this frame in `OpenJDK` `jfr print` style (e.g., `java.lang.Thread.run() line: 1583`).
    #[must_use]
    pub fn format_frame(&self) -> String {
        let params = format_descriptor_params(&self.descriptor);
        let mut out = if self.class_name.is_empty() {
            format!("{}({params})", self.method_name)
        } else {
            format!("{}.{}({params})", self.class_name, self.method_name)
        };
        if self.line_number >= 0 {
            let _ = write!(out, " line: {}", self.line_number);
        }
        out
    }

    /// Formats the method signature without line number (e.g., `java.lang.Thread.run()`).
    #[must_use]
    pub fn format_method(&self) -> String {
        let params = format_descriptor_params(&self.descriptor);
        if self.class_name.is_empty() {
            format!("{}({params})", self.method_name)
        } else {
            format!("{}.{}({params})", self.class_name, self.method_name)
        }
    }
}

/// A decoded stack trace extracted from a `jdk.types.StackTrace` struct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackTrace {
    /// Whether the JVM truncated this stack trace.
    pub truncated: bool,
    /// Ordered frames from top-of-stack (innermost) to bottom.
    pub frames: Vec<StackFrame>,
}

impl StackTrace {
    /// Extracts a [`StackTrace`] from a decoded [`StructValue`].
    #[must_use]
    pub fn from_struct(sv: &StructValue) -> Option<Self> {
        let truncated = sv.get_bool("truncated").unwrap_or(false);
        let frames_val = sv.get_array("frames")?;
        let mut frames = Vec::with_capacity(frames_val.len());
        for item in frames_val {
            let Some(frame_sv) = item.as_struct() else {
                continue;
            };
            let (class_name, method_name, descriptor) = frame_sv.get_struct("method").map_or_else(
                || (String::new(), String::new(), String::new()),
                extract_method_parts,
            );
            let line_number = frame_sv
                .get_i64("lineNumber")
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(-1);
            let bytecode_index = frame_sv
                .get_i64("bytecodeIndex")
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(-1);
            let frame_type = frame_sv.get_str("type").map(ToString::to_string);
            frames.push(StackFrame {
                class_name,
                method_name,
                descriptor,
                line_number,
                bytecode_index,
                frame_type,
            });
        }
        Some(Self { truncated, frames })
    }
}

/// A single decoded event record from a JFR chunk.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedEvent {
    /// Chunk-local numeric metadata type ID.
    pub type_id: i64,
    /// Fully-qualified event type name (e.g., `"jdk.JVMInformation"`).
    pub type_name: String,
    /// On-disk size of this event record in bytes (including its size header).
    pub byte_size: u64,
    /// Zero-based index of the chunk containing this event.
    pub chunk_index: usize,
    /// Event start timestamp in nanoseconds since the Unix epoch, if `startTime` is present.
    pub start_time_nanos: Option<i64>,
    /// Event duration in nanoseconds, if `duration` is present.
    pub duration_nanos: Option<i64>,
    /// Ordered field map decoded according to the chunk's metadata schema.
    pub fields: IndexMap<String, Value>,
}

impl RecordedEvent {
    /// Returns the value of field `name`, if present.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.fields.get(name)
    }

    /// Returns field `name` as a string slice if it is [`Value::String`].
    #[must_use]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.fields.get(name).and_then(Value::as_str)
    }

    /// Returns field `name` as an `i64` if it is an integer primitive.
    #[must_use]
    pub fn get_i64(&self, name: &str) -> Option<i64> {
        self.fields.get(name).and_then(Value::as_i64)
    }

    /// Returns field `name` as an `f64` if it is numeric.
    #[must_use]
    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.fields.get(name).and_then(Value::as_f64)
    }

    /// Returns field `name` as a `bool` if it is [`Value::Boolean`].
    #[must_use]
    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.fields.get(name).and_then(Value::as_bool)
    }

    /// Returns the event end timestamp in nanoseconds since the Unix epoch, if available.
    #[must_use]
    pub fn end_time_nanos(&self) -> Option<i64> {
        let start = self.start_time_nanos?;
        Some(start.saturating_add(self.duration_nanos.unwrap_or(0)))
    }

    /// Returns the display name (`javaName` or `osName`) of the event thread, if present.
    #[must_use]
    pub fn event_thread_name(&self) -> Option<&str> {
        let thread = self
            .fields
            .get("eventThread")
            .or_else(|| self.fields.get("sampledThread"))
            .or_else(|| self.fields.get("thread"))
            .and_then(Value::as_struct)?;
        extract_thread_name(thread)
    }

    /// Returns all thread names referenced by any `java.lang.Thread` field on this event.
    #[must_use]
    pub fn referenced_thread_names(&self) -> Vec<&str> {
        let mut names = Vec::new();
        for val in self.fields.values() {
            if let Some(sv) = val.as_struct()
                && sv.type_name == "java.lang.Thread"
                && let Some(name) = extract_thread_name(sv)
            {
                names.push(name);
            }
        }
        names
    }

    /// Extracts the decoded [`StackTrace`] from the `stackTrace` field, if present and non-null.
    #[must_use]
    pub fn stack_trace(&self) -> Option<StackTrace> {
        let sv = self.fields.get("stackTrace")?.as_struct()?;
        StackTrace::from_struct(sv)
    }
}

/// Extracts `(dot_class_name, method_name, descriptor)` from a `jdk.types.Method` struct.
#[must_use]
pub fn extract_method_parts(method: &StructValue) -> (String, String, String) {
    let class_name = method
        .get_struct("type")
        .and_then(|cls| cls.get_str("name"))
        .map_or_else(String::new, format_jvm_class_name);
    let method_name = method.get_str("name").unwrap_or_default().to_string();
    let descriptor = method.get_str("descriptor").unwrap_or_default().to_string();
    (class_name, method_name, descriptor)
}

/// Extracts the display name (`javaName`, falling back to `osName`) from a `java.lang.Thread` struct.
#[must_use]
pub fn extract_thread_name(thread: &StructValue) -> Option<&str> {
    thread
        .get_str("javaName")
        .filter(|s| !s.is_empty())
        .or_else(|| thread.get_str("osName").filter(|s| !s.is_empty()))
}

/// Converts a JVM internal class name (`java/lang/String`, `[B`, `[Ljava/lang/Object;`)
/// into human-readable Java syntax (`java.lang.String`, `byte[]`, `java.lang.Object[]`).
#[must_use]
pub fn format_jvm_class_name(internal: &str) -> String {
    if !internal.starts_with('[') {
        return internal.replace('/', ".");
    }
    let mut dims = 0usize;
    let mut rest = internal;
    while let Some(next) = rest.strip_prefix('[') {
        dims += 1;
        rest = next;
    }
    let base = match rest {
        "B" => "byte".to_string(),
        "C" => "char".to_string(),
        "D" => "double".to_string(),
        "F" => "float".to_string(),
        "I" => "int".to_string(),
        "J" => "long".to_string(),
        "S" => "short".to_string(),
        "Z" => "boolean".to_string(),
        other => other
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            .unwrap_or(other)
            .replace('/', "."),
    };
    let mut out = base;
    for _ in 0..dims {
        out.push_str("[]");
    }
    out
}

/// Formats the parameter list of a JVM method descriptor (e.g., `"(Ljava/lang/String;[I)V"` ->
/// `"String, int[]"`).
#[must_use]
pub fn format_descriptor_params(descriptor: &str) -> String {
    let Some((_, after_open)) = descriptor.split_once('(') else {
        return String::new();
    };
    let Some((slice, _)) = after_open.split_once(')') else {
        return String::new();
    };
    let mut chars = slice.chars().peekable();
    let mut params = Vec::new();
    while let Some(&ch) = chars.peek() {
        let mut dims = 0usize;
        while chars.peek() == Some(&'[') {
            dims += 1;
            let _ = chars.next();
        }
        let Some(code) = chars.next() else {
            break;
        };
        let _ = ch;
        let mut name = match code {
            'B' => "byte".to_string(),
            'C' => "char".to_string(),
            'D' => "double".to_string(),
            'F' => "float".to_string(),
            'I' => "int".to_string(),
            'J' => "long".to_string(),
            'S' => "short".to_string(),
            'Z' => "boolean".to_string(),
            'L' => {
                let mut raw = String::new();
                for c in chars.by_ref() {
                    if c == ';' {
                        break;
                    }
                    raw.push(c);
                }
                raw.rsplit('/').next().unwrap_or(&raw).to_string()
            }
            _ => continue,
        };
        for _ in 0..dims {
            name.push_str("[]");
        }
        params.push(name);
    }
    params.join(", ")
}
