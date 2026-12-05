//! Formatting for JFR `print` (text, JSON, XML, exact) and `summary` output.

use crate::chunk::{Chunk, ChunkHeader, Recording};
use crate::error::Result;
use crate::event::{
    RecordedEvent, StackTrace, extract_method_parts, extract_thread_name, format_descriptor_params,
    format_jvm_class_name,
};
use crate::filter::EventFilter;
use crate::metadata::{ContentType, FieldDescriptor, Metadata, Region, TypeDescriptor};
use crate::value::{StructValue, Value};
use jiff::Timestamp;
use jiff::tz::Offset;
use std::fmt::Write as _;

/// Output serialization format for [`format_events`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputFormat {
    /// `OpenJDK` human-readable text format.
    #[default]
    Text,
    /// `OpenJDK` structured JSON format (`{"recording":{"events":[...]}}`).
    Json,
    /// `OpenJDK` structured XML format (`<recording><events>...</events></recording>`).
    Xml,
}

/// Configuration options controlling event printing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintOptions {
    /// Target output format (text, JSON, or XML).
    pub format: OutputFormat,
    /// When `true`, disables rounding of timestamps, durations, and byte sizes in text output.
    pub exact: bool,
    /// Maximum number of stack frames emitted per stack trace (`OpenJDK` default: `5`).
    pub stack_depth: usize,
    /// Event and category filter.
    pub filter: EventFilter,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
            exact: false,
            stack_depth: 5,
            filter: EventFilter::default(),
        }
    }
}

/// Per-event-type aggregate statistics in a recording [`Summary`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventTypeSummary {
    /// Fully-qualified event type name (including `jdk.Metadata` and `jdk.Checkpoint`).
    pub name: String,
    /// Number of occurrences across all chunks.
    pub count: u64,
    /// Total serialized record bytes across all chunks.
    pub size_bytes: u64,
}

/// High-level summary of a JFR recording produced by [`crate::operations::summarize`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// JFR major format version.
    pub major_version: u16,
    /// JFR minor format version.
    pub minor_version: u16,
    /// Number of chunks in the recording.
    pub chunk_count: usize,
    /// Earliest chunk start time in nanoseconds since the Unix epoch.
    pub start_nanos: i64,
    /// Total duration across all chunks in nanoseconds.
    pub duration_nanos: i64,
    /// Per-event-type counts and byte sizes sorted by count descending, then name ascending.
    pub event_types: Vec<EventTypeSummary>,
}

/// Formats a [`Summary`] in `OpenJDK` `jfr summary` tabular form.
#[must_use]
pub fn format_summary(summary: &Summary) -> String {
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        " Version: {}.{}",
        summary.major_version, summary.minor_version
    );
    let _ = writeln!(out, " Chunks: {}", summary.chunk_count);
    let _ = writeln!(
        out,
        " Start: {} (UTC)",
        format_utc_summary_time(summary.start_nanos)
    );
    let duration_secs = summary.duration_nanos / 1_000_000_000;
    let _ = writeln!(out, " Duration: {duration_secs} s");
    let _ = writeln!(out);

    let name_width = summary
        .event_types
        .iter()
        .map(|e| e.name.len())
        .max()
        .unwrap_or(10)
        .max(38);
    let header_line = format!(
        " {:<name_width$}  {:>5}  {:>12} ",
        "Event Type", "Count", "Size (bytes)"
    );
    let rule = "=".repeat(header_line.len());
    let _ = writeln!(out, "{header_line}");
    let _ = writeln!(out, "{rule}");

    for entry in &summary.event_types {
        let _ = writeln!(
            out,
            " {:<name_width$}  {:>5}  {:>12}",
            entry.name, entry.count, entry.size_bytes
        );
    }
    out
}

/// Formats all matching events in `recording` into `out` according to `options`.
///
/// # Errors
/// Returns an error if decoding events from any chunk fails.
pub fn format_events(
    recording: &Recording,
    options: &PrintOptions,
    out: &mut String,
) -> Result<()> {
    match options.format {
        OutputFormat::Text => format_events_text(recording, options, out),
        OutputFormat::Json => format_events_json(recording, options, out),
        OutputFormat::Xml => format_events_xml(recording, options, out),
    }
}

/// Formats a single [`RecordedEvent`] in `OpenJDK` human-readable text form.
#[must_use]
pub fn format_event(
    event: &RecordedEvent,
    type_desc: Option<&TypeDescriptor>,
    chunk: &Chunk,
    options: &PrintOptions,
) -> String {
    let mut out = String::new();
    write_event_text(event, type_desc, chunk, options, &mut out);
    out
}

/// Returns raw `endTimeTicks` (`startTime + duration`) matching `OpenJDK`'s
/// `JdkJfrConsumer.eventComparator()` (`Long.compare(e1.endTimeTicks, e2.endTimeTicks)`).
fn event_end_time_ticks(event: &RecordedEvent) -> i64 {
    let start = event.get("startTime").and_then(Value::as_i64).unwrap_or(0);
    let duration = event.get("duration").and_then(Value::as_i64).unwrap_or(0);
    start.wrapping_add(duration)
}

/// Decodes and filters events from `chunk`, then stably sorts them by raw `endTimeTicks`
/// to match `OpenJDK` `EventPrintWriter.print(Path)`.
fn sorted_chunk_events(chunk: &Chunk, filter: &EventFilter) -> Result<Vec<RecordedEvent>> {
    let mut events: Vec<RecordedEvent> = chunk
        .events()?
        .into_iter()
        .filter(|event| {
            chunk
                .metadata
                .get_by_id(event.type_id)
                .is_none_or(|desc| filter.matches_type(desc, &chunk.metadata))
        })
        .collect();
    events.sort_by_key(event_end_time_ticks);
    Ok(events)
}

fn format_events_text(
    recording: &Recording,
    options: &PrintOptions,
    out: &mut String,
) -> Result<()> {
    for chunk in recording.chunks() {
        for event in sorted_chunk_events(chunk, &options.filter)? {
            let td = chunk.metadata.get_by_id(event.type_id);
            write_event_text(&event, td, chunk, options, out);
            out.push('\n');
        }
    }
    Ok(())
}

fn write_event_text(
    event: &RecordedEvent,
    type_desc: Option<&TypeDescriptor>,
    chunk: &Chunk,
    options: &PrintOptions,
    out: &mut String,
) {
    let _ = writeln!(out, "{} {{", event.type_name);
    let ordinary = event
        .fields
        .iter()
        .filter(|(name, value)| match name.as_str() {
            "eventThread" | "stackTrace" => false,
            "duration" => value.as_i64() != Some(0),
            _ => true,
        });
    let trailing = ["eventThread", "stackTrace"]
        .into_iter()
        .filter_map(|name| {
            event
                .fields
                .get_key_value(name)
                .filter(|(_, value)| !value.is_null())
        });
    for (field_name, value) in ordinary.chain(trailing) {
        let field_desc = type_desc.and_then(|td| td.field(field_name));
        let formatted = format_field_text(
            value,
            field_desc,
            &chunk.header,
            &chunk.metadata,
            options,
            1,
        );
        let _ = writeln!(out, "  {field_name} = {formatted}");
    }
    out.push_str("}\n");
}

fn format_field_text(
    value: &Value,
    field_desc: Option<&FieldDescriptor>,
    header: &ChunkHeader,
    metadata: &Metadata,
    options: &PrintOptions,
    indent_level: usize,
) -> String {
    if value.is_null()
        || value
            .as_f64()
            .is_some_and(|v| v.is_nan() || v == f64::NEG_INFINITY)
    {
        return "N/A".to_string();
    }

    if let Some(fd) = field_desc {
        if let Some(ct) = fd.content_type(metadata) {
            return format_content_value_text(value, ct, header, &metadata.region, options.exact);
        }
        if fd.is_unsigned(metadata) {
            return format_unsigned_value(value);
        }
    }

    match value {
        Value::Null => "N/A".to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Byte(v) => v.to_string(),
        Value::Char(_) => scalar_to_plain_string(value),
        Value::Short(v) => v.to_string(),
        Value::Int(v) => v.to_string(),
        Value::Long(v) => v.to_string(),
        Value::Float(v) => format_recorded_float(*v),
        Value::Double(v) => format_recorded_float(*v),
        Value::String(s) => format!("\"{s}\""),
        Value::Struct(sv) => format_struct_text(sv, header, metadata, options, indent_level),
        Value::Array(items) => {
            if items.is_empty() {
                return "[]".to_string();
            }
            let pad = "  ".repeat(indent_level + 1);
            let close_pad = "  ".repeat(indent_level);
            let mut buf = String::from("[\n");
            for item in items {
                let s = format_field_text(item, None, header, metadata, options, indent_level + 1);
                let _ = writeln!(buf, "{pad}{s}");
            }
            let _ = write!(buf, "{close_pad}]");
            buf
        }
    }
}

fn format_struct_text(
    sv: &StructValue,
    header: &ChunkHeader,
    metadata: &Metadata,
    options: &PrintOptions,
    indent_level: usize,
) -> String {
    match sv.type_name.as_str() {
        "java.lang.Thread" => format_thread_text(sv),
        "java.lang.Class" => format_class_text(sv),
        "jdk.types.Method" => format_method_text(sv),
        "jdk.types.StackTrace" => format_stack_trace_text(sv, options.stack_depth, indent_level),
        _ => {
            if sv.fields.is_empty() {
                return "{}".to_string();
            }
            let pad = "  ".repeat(indent_level + 1);
            let close_pad = "  ".repeat(indent_level);
            let td = metadata.get_by_name(&sv.type_name);
            let mut buf = String::from("{\n");
            for (k, v) in &sv.fields {
                let fd = td.and_then(|d| d.field(k));
                let formatted =
                    format_field_text(v, fd, header, metadata, options, indent_level + 1);
                let _ = writeln!(buf, "{pad}{k} = {formatted}");
            }
            let _ = write!(buf, "{close_pad}}}");
            buf
        }
    }
}

fn format_thread_text(sv: &StructValue) -> String {
    let name = extract_thread_name(sv).unwrap_or("");
    let java_id = sv.get_i64("javaThreadId").unwrap_or(0);
    let os_id = sv.get_i64("osThreadId").unwrap_or(0);
    let is_virtual = sv.get_bool("virtual").unwrap_or(false);
    let mut parts = Vec::new();
    if java_id > 0 {
        parts.push(format!("javaThreadId = {java_id}"));
    } else if os_id > 0 {
        parts.push(format!("osThreadId = {os_id}"));
    }
    if is_virtual {
        parts.push("virtual".to_string());
    }
    if parts.is_empty() {
        format!("\"{name}\"")
    } else {
        format!("\"{name}\" ({})", parts.join(", "))
    }
}

fn format_class_text(sv: &StructValue) -> String {
    let class_name = sv
        .get_str("name")
        .map_or_else(|| "N/A".to_string(), format_jvm_class_name);
    let loader_name = sv
        .get_struct("classLoader")
        .and_then(|cl| cl.get_str("name"))
        .unwrap_or("bootstrap");
    format!("{class_name} (classLoader = {loader_name})")
}

fn format_method_text(sv: &StructValue) -> String {
    let (cls, name, desc) = extract_method_parts(sv);
    let params = format_descriptor_params(&desc);
    if cls.is_empty() {
        format!("{name}({params})")
    } else {
        format!("{cls}.{name}({params})")
    }
}

fn format_stack_trace_text(sv: &StructValue, stack_depth: usize, indent_level: usize) -> String {
    let Some(trace) = StackTrace::from_struct(sv) else {
        return "[]".to_string();
    };
    if trace.frames.is_empty() {
        return "[]".to_string();
    }
    let pad = "  ".repeat(indent_level + 1);
    let close_pad = "  ".repeat(indent_level);
    let mut buf = String::from("[\n");
    let limit = trace.frames.len().min(stack_depth);
    for frame in trace.frames.iter().take(limit) {
        let _ = writeln!(buf, "{pad}{}", frame.format_frame());
    }
    if trace.frames.len() > limit || trace.truncated {
        let _ = writeln!(buf, "{pad}...");
    }
    let _ = write!(buf, "{close_pad}]");
    buf
}

pub(crate) fn format_content_value_text(
    value: &Value,
    ct: ContentType,
    header: &ChunkHeader,
    region: &Region,
    exact: bool,
) -> String {
    match ct {
        ContentType::TimestampTicks => {
            let Some(ticks) = value.as_i64() else {
                return "N/A".to_string();
            };
            if ticks == i64::MIN {
                return "N/A".to_string();
            }
            let nanos = header.ticks_to_epoch_nanos(ticks);
            format_local_timestamp_text(nanos, region, exact)
        }
        ContentType::TimestampMillis => {
            let Some(ms) = value.as_i64() else {
                return "N/A".to_string();
            };
            if ms == i64::MIN || ms == 0 {
                return "N/A".to_string();
            }
            format_local_timestamp_text(ms.saturating_mul(1_000_000), region, exact)
        }
        ContentType::TimespanTicks
        | ContentType::TimespanNanos
        | ContentType::TimespanMicros
        | ContentType::TimespanMillis
        | ContentType::TimespanSeconds => {
            let Some(raw) = value.as_i64() else {
                return "N/A".to_string();
            };
            if raw == i64::MAX {
                return "Forever".to_string();
            }
            if raw == i64::MIN {
                return "N/A".to_string();
            }
            let nanos = timespan_to_nanos(raw, ct, header);
            format_duration_text(nanos, exact)
        }
        ContentType::DataAmountBytes => {
            let Some(bytes) = value.as_i64() else {
                return "N/A".to_string();
            };
            if bytes == i64::MIN {
                return "N/A".to_string();
            }
            format_bytes_text(bytes, exact)
        }
        ContentType::DataAmountBits => {
            let Some(bits) = value.as_i64() else {
                return "N/A".to_string();
            };
            if bits == i64::MIN {
                return "N/A".to_string();
            }
            format_data_amount(bits, exact, "bit", "bit")
        }
        ContentType::Percentage => {
            let Some(v) = value.as_f64() else {
                return "N/A".to_string();
            };
            if v.is_nan() || v.is_infinite() {
                return "N/A".to_string();
            }
            format!("{:.*}%", if exact { 9 } else { 2 }, v * 100.0)
        }
        ContentType::Frequency => {
            let Some(hz) = value.as_i64() else {
                return "N/A".to_string();
            };
            format!("{hz} Hz")
        }
        ContentType::MemoryAddress => {
            let Some(addr) = value.as_i64() else {
                return "N/A".to_string();
            };
            format!("0x{:08X}", addr.cast_unsigned())
        }
    }
}

fn format_unsigned_value(value: &Value) -> String {
    match value {
        Value::Byte(v) => v.cast_unsigned().to_string(),
        Value::Short(v) => v.cast_unsigned().to_string(),
        Value::Int(v) => v.cast_unsigned().to_string(),
        Value::Long(v) => v.cast_unsigned().to_string(),
        other => other
            .as_i64()
            .map_or_else(|| "N/A".to_string(), |v| v.to_string()),
    }
}

/// Converts a raw timespan integer field into nanoseconds using `ct` and chunk clock frequency.
#[must_use]
pub fn timespan_to_nanos(raw: i64, ct: ContentType, header: &ChunkHeader) -> i64 {
    if raw == i64::MAX || raw == i64::MIN {
        return raw;
    }
    match ct {
        ContentType::TimespanTicks => header.ticks_to_duration_nanos(raw),
        ContentType::TimespanMicros => raw.saturating_mul(1_000),
        ContentType::TimespanMillis => raw.saturating_mul(1_000_000),
        ContentType::TimespanSeconds => raw.saturating_mul(1_000_000_000),
        _ => raw,
    }
}

/// Formats a nanosecond duration for human-readable output (`20.0 ms`, `1.00 s`, `Forever`).
#[must_use]
#[expect(clippy::cast_precision_loss)]
pub fn format_duration_text(nanos: i64, exact: bool) -> String {
    const SECOND: u64 = 1_000_000_000;
    const MINUTE: u64 = 60 * SECOND;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    if nanos == i64::MAX {
        return "Forever".to_string();
    }
    if nanos == i64::MIN {
        return "N/A".to_string();
    }
    if exact {
        let sign = if nanos < 0 { "-" } else { "" };
        let abs = nanos.unsigned_abs();
        let secs = abs / 1_000_000_000;
        let rem = abs % 1_000_000_000;
        return format!("{sign}{secs}.{rem:09} s");
    }
    let magnitude = nanos.unsigned_abs();
    if magnitude == 0 {
        return "0 s".to_string();
    }
    // Round sub-minute durations to three significant figures; longer durations
    // show the two largest units. Select the display units after rounding.
    let step = if magnitude < MINUTE {
        10u64.pow(magnitude.ilog10().saturating_sub(2))
    } else if magnitude < HOUR {
        SECOND
    } else if magnitude < DAY {
        MINUTE
    } else {
        HOUR
    };
    let rounded = (magnitude + step / 2) / step * step;
    let sign = if nanos < 0 { "-" } else { "" };
    if rounded < SECOND {
        let precision = 8u32.saturating_sub(rounded.ilog10()).min(6) as usize;
        format!("{sign}{:.*} ms", precision, rounded as f64 / 1_000_000.0)
    } else if rounded < MINUTE {
        let precision = if rounded < 10 * SECOND { 2 } else { 1 };
        format!("{sign}{:.*} s", precision, rounded as f64 / SECOND as f64)
    } else if rounded < HOUR {
        format!(
            "{sign}{} m {} s",
            rounded / MINUTE,
            rounded % MINUTE / SECOND
        )
    } else if rounded < DAY {
        format!("{sign}{} h {} m", rounded / HOUR, rounded % HOUR / MINUTE)
    } else {
        format!("{sign}{} d {} h", rounded / DAY, rounded % DAY / HOUR)
    }
}

/// Formats a byte count for human-readable output (`16.0 kB`, `4.2 MB`, `0 bytes`).
#[must_use]
pub fn format_bytes_text(bytes: i64, exact: bool) -> String {
    format_data_amount(bytes, exact, "byte", "B")
}

#[expect(clippy::cast_precision_loss)]
fn format_data_amount(value: i64, exact: bool, unit: &str, symbol: &str) -> String {
    if value == i64::MIN {
        return "N/A".to_string();
    }
    let magnitude = value.unsigned_abs();
    if exact || magnitude < 1024 {
        let plural = if exact { value > 1 } else { magnitude != 1 };
        return format!("{value} {unit}{}", if plural { "s" } else { "" });
    }
    let exponent = magnitude.ilog2() / 10;
    let prefix = match exponent {
        1 => "k",
        2 => "M",
        3 => "G",
        4 => "T",
        5 => "P",
        _ => "E",
    };
    let scaled = value as f64 / (1u64 << (10 * exponent)) as f64;
    format!("{scaled:.1} {prefix}{symbol}")
}

/// Formats an epoch-nanosecond timestamp as `YYYY-MM-DD HH:MM:SS` in UTC (used by `jfr summary`).
#[must_use]
pub fn format_utc_summary_time(epoch_nanos: i64) -> String {
    let Ok(ts) = Timestamp::from_nanosecond(i128::from(epoch_nanos)) else {
        return "1970-01-01 00:00:00".to_string();
    };
    let dt = Offset::UTC.to_datetime(ts);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

/// Formats an epoch-nanosecond timestamp in local chunk timezone (`HH:MM:SS.mmm (YYYY-MM-DD)`).
#[must_use]
pub fn format_local_timestamp_text(epoch_nanos: i64, region: &Region, exact: bool) -> String {
    let Ok(ts) = Timestamp::from_nanosecond(i128::from(epoch_nanos)) else {
        return "N/A".to_string();
    };
    let offset = Offset::from_seconds(region.total_offset_seconds()).unwrap_or(Offset::UTC);
    let dt = offset.to_datetime(ts);
    let subsec = dt.subsec_nanosecond();
    if exact {
        format!(
            "{:02}:{:02}:{:02}.{:09} ({:04}-{:02}-{:02})",
            dt.hour(),
            dt.minute(),
            dt.second(),
            subsec,
            dt.year(),
            dt.month(),
            dt.day()
        )
    } else {
        format!(
            "{:02}:{:02}:{:02}.{:03} ({:04}-{:02}-{:02})",
            dt.hour(),
            dt.minute(),
            dt.second(),
            subsec / 1_000_000,
            dt.year(),
            dt.month(),
            dt.day()
        )
    }
}

/// Formats an epoch-nanosecond timestamp as `HH:MM:SS` in the chunk's local timezone (used by `view`).
#[must_use]
pub fn format_local_time_hms(epoch_nanos: i64, region: &Region) -> String {
    let Ok(ts) = Timestamp::from_nanosecond(i128::from(epoch_nanos)) else {
        return "N/A".to_string();
    };
    let offset = Offset::from_seconds(region.total_offset_seconds()).unwrap_or(Offset::UTC);
    let dt = offset.to_datetime(ts);
    format!("{:02}:{:02}:{:02}", dt.hour(), dt.minute(), dt.second())
}

/// Formats an epoch-nanosecond timestamp as ISO-8601 offset datetime for JSON/XML output.
#[must_use]
pub fn format_iso_timestamp(epoch_nanos: i64, region: &Region) -> String {
    let Ok(ts) = Timestamp::from_nanosecond(i128::from(epoch_nanos)) else {
        return "1970-01-01T00:00:00Z".to_string();
    };
    let secs = region.total_offset_seconds();
    let offset = Offset::from_seconds(secs).unwrap_or(Offset::UTC);
    let dt = offset.to_datetime(ts);
    let nanos = dt.subsec_nanosecond().unsigned_abs();
    let mut out = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute()
    );
    if dt.second() != 0 || nanos != 0 {
        let _ = write!(out, ":{:02}", dt.second());
    }
    // OffsetDateTime prints the fraction in groups of three digits.
    if nanos != 0 {
        if nanos.is_multiple_of(1_000_000) {
            let _ = write!(out, ".{:03}", nanos / 1_000_000);
        } else if nanos.is_multiple_of(1_000) {
            let _ = write!(out, ".{:06}", nanos / 1_000);
        } else {
            let _ = write!(out, ".{nanos:09}");
        }
    }
    if secs == 0 {
        out.push('Z');
    } else {
        let sign = if secs < 0 { '-' } else { '+' };
        let abs = secs.unsigned_abs();
        let h = abs / 3600;
        let m = (abs % 3600) / 60;
        let _ = write!(out, "{sign}{h:02}:{m:02}");
        let seconds = abs % 60;
        if seconds != 0 {
            let _ = write!(out, ":{seconds:02}");
        }
    }
    out
}

/// Formats a nanosecond duration as an ISO-8601 duration string (`PT1S`, `PT0.02S`).
#[must_use]
pub fn format_iso_duration(nanos: i64) -> String {
    if nanos == 0 {
        return "PT0S".to_string();
    }
    let sign = if nanos < 0 { "-" } else { "" };
    let abs = nanos.unsigned_abs();
    let total_secs = abs / 1_000_000_000;
    let rem_nanos = abs % 1_000_000_000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;

    let mut out = String::from("PT");
    if hours > 0 {
        let _ = write!(out, "{sign}{hours}H");
    }
    if mins > 0 {
        let _ = write!(out, "{sign}{mins}M");
    }
    if secs > 0 || rem_nanos > 0 || (hours == 0 && mins == 0) {
        if rem_nanos > 0 {
            let frac = format!("{rem_nanos:09}");
            let trimmed = frac.trim_end_matches('0');
            let _ = write!(out, "{sign}{secs}.{trimmed}S");
        } else {
            let _ = write!(out, "{sign}{secs}S");
        }
    }
    out
}

fn format_events_json(
    recording: &Recording,
    options: &PrintOptions,
    out: &mut String,
) -> Result<()> {
    out.push_str("{\n  \"recording\": {\n    \"events\": [");
    let mut first = true;
    for chunk in recording.chunks() {
        for event in sorted_chunk_events(chunk, &options.filter)? {
            let td = chunk.metadata.get_by_id(event.type_id);
            if !first {
                out.push_str(", ");
            }
            first = false;
            out.push_str("{\n");
            let _ = writeln!(
                out,
                "      \"type\": \"{}\",",
                escape_json_string(&event.type_name)
            );
            out.push_str("      \"values\": {\n");
            let field_count = event.fields.len();
            for (idx, (field_name, value)) in event.fields.iter().enumerate() {
                let fd = td.and_then(|d| d.field(field_name));
                let _ = write!(out, "        \"{}\": ", escape_json_string(field_name));
                write_value_json(
                    value,
                    fd,
                    &chunk.header,
                    &chunk.metadata,
                    options.stack_depth,
                    4,
                    out,
                );
                if idx + 1 < field_count {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str("      }\n    }");
        }
    }
    out.push_str("]\n  }\n}\n");
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "dispatches all JFR value variants for JSON output"
)]
fn write_value_json(
    value: &Value,
    field_desc: Option<&FieldDescriptor>,
    header: &ChunkHeader,
    metadata: &Metadata,
    stack_depth: usize,
    indent: usize,
    out: &mut String,
) {
    if value.is_null() {
        out.push_str("null");
        return;
    }

    if let Some(fd) = field_desc {
        if let Some(ct) = fd.content_type(metadata) {
            match ct {
                ContentType::TimestampTicks => {
                    if let Some(ticks) = value.as_i64() {
                        let nanos = header.ticks_to_epoch_nanos(ticks);
                        let iso = format_iso_timestamp(nanos, &metadata.region);
                        let _ = write!(out, "\"{iso}\"");
                        return;
                    }
                }
                ContentType::TimestampMillis => {
                    if let Some(ms) = value.as_i64() {
                        let iso =
                            format_iso_timestamp(ms.saturating_mul(1_000_000), &metadata.region);
                        let _ = write!(out, "\"{iso}\"");
                        return;
                    }
                }
                ContentType::TimespanTicks
                | ContentType::TimespanNanos
                | ContentType::TimespanMicros
                | ContentType::TimespanMillis
                | ContentType::TimespanSeconds => {
                    if let Some(raw) = value.as_i64() {
                        let nanos = timespan_to_nanos(raw, ct, header);
                        let iso = format_iso_duration(nanos);
                        let _ = write!(out, "\"{iso}\"");
                        return;
                    }
                }
                _ => {}
            }
        }
        if fd.is_unsigned(metadata) {
            out.push_str(&format_unsigned_value(value));
            return;
        }
    }

    match value {
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Byte(v) => {
            let _ = write!(out, "{v}");
        }
        Value::Char(v) => {
            let s = char::from_u32(u32::from(*v))
                .map_or_else(|| format!("\\u{v:04x}"), |c| c.to_string());
            let _ = write!(out, "\"{}\"", escape_json_string(&s));
        }
        Value::Short(v) => {
            let _ = write!(out, "{v}");
        }
        Value::Int(v) => {
            let _ = write!(out, "{v}");
        }
        Value::Long(v) => {
            let _ = write!(out, "{v}");
        }
        Value::Float(v) if v.is_finite() => out.push_str(&format_recorded_float(*v)),
        Value::Double(v) if v.is_finite() => out.push_str(&format_recorded_float(*v)),
        Value::Null | Value::Float(_) | Value::Double(_) => out.push_str("null"),
        Value::String(s) => {
            let _ = write!(out, "\"{}\"", escape_json_string(s));
        }
        Value::Struct(sv) => {
            let td = metadata.get_by_name(&sv.type_name);
            let is_stack_trace = sv.type_name == "jdk.types.StackTrace";
            let child_pad = "  ".repeat(indent + 1);
            let close_pad = "  ".repeat(indent);
            out.push_str("{\n");
            let count = sv.fields.len();
            for (idx, (k, v)) in sv.fields.iter().enumerate() {
                let child_fd = td.and_then(|d| d.field(k));
                let _ = write!(out, "{child_pad}\"{}\": ", escape_json_string(k));
                if is_stack_trace
                    && k == "frames"
                    && let Value::Array(frames) = v
                {
                    let truncated_slice = frames
                        .get(..frames.len().min(stack_depth))
                        .unwrap_or(frames);
                    write_array_json(
                        truncated_slice,
                        child_fd,
                        header,
                        metadata,
                        stack_depth,
                        indent + 1,
                        out,
                    );
                } else {
                    write_value_json(v, child_fd, header, metadata, stack_depth, indent + 1, out);
                }
                if idx + 1 < count {
                    out.push(',');
                }
                out.push('\n');
            }
            let _ = write!(out, "{close_pad}}}");
        }
        Value::Array(items) => {
            write_array_json(
                items,
                field_desc,
                header,
                metadata,
                stack_depth,
                indent,
                out,
            );
        }
    }
}

fn write_array_json(
    items: &[Value],
    field_desc: Option<&FieldDescriptor>,
    header: &ChunkHeader,
    metadata: &Metadata,
    stack_depth: usize,
    indent: usize,
    out: &mut String,
) {
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        write_value_json(item, field_desc, header, metadata, stack_depth, indent, out);
    }
    out.push(']');
}

fn format_events_xml(
    recording: &Recording,
    options: &PrintOptions,
    out: &mut String,
) -> Result<()> {
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<recording xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n");
    out.push_str("  <events>\n");
    for chunk in recording.chunks() {
        for event in sorted_chunk_events(chunk, &options.filter)? {
            let td = chunk.metadata.get_by_id(event.type_id);
            let _ = writeln!(out, "    <event type=\"{}\">", escape_xml(&event.type_name));
            for (field_name, value) in &event.fields {
                let fd = td.and_then(|d| d.field(field_name));
                write_field_xml(
                    Some(field_name.as_str()),
                    value,
                    fd,
                    &chunk.header,
                    &chunk.metadata,
                    options.stack_depth,
                    3,
                    out,
                );
            }
            out.push_str("    </event>\n\n");
        }
    }
    out.push_str("  </events>\n");
    out.push_str("</recording>\n");
    Ok(())
}

#[expect(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "dispatches all JFR value variants for XML output"
)]
fn write_field_xml(
    name: Option<&str>,
    value: &Value,
    field_desc: Option<&FieldDescriptor>,
    header: &ChunkHeader,
    metadata: &Metadata,
    stack_depth: usize,
    indent: usize,
    out: &mut String,
) {
    let pad = "  ".repeat(indent);
    let name_attr = name.map_or_else(String::new, |n| format!(" name=\"{}\"", escape_xml(n)));

    if value.is_null() {
        let is_struct_field = field_desc
            .and_then(|fd| metadata.get_by_id(fd.type_id))
            .is_some_and(|td| !is_primitive_or_string(&td.name) && !td.simple_type);
        let tag = if is_struct_field { "struct" } else { "value" };
        let _ = writeln!(out, "{pad}<{tag}{name_attr} xsi:nil=\"true\"/>");
        return;
    }

    if let Some(fd) = field_desc
        && let Some(ct) = fd.content_type(metadata)
    {
        let text = match ct {
            ContentType::TimestampTicks => value
                .as_i64()
                .map(|t| format_iso_timestamp(header.ticks_to_epoch_nanos(t), &metadata.region)),
            ContentType::TimestampMillis => value
                .as_i64()
                .map(|ms| format_iso_timestamp(ms.saturating_mul(1_000_000), &metadata.region)),
            ContentType::TimespanTicks
            | ContentType::TimespanNanos
            | ContentType::TimespanMicros
            | ContentType::TimespanMillis
            | ContentType::TimespanSeconds => value
                .as_i64()
                .map(|r| format_iso_duration(timespan_to_nanos(r, ct, header))),
            _ => None,
        };
        if let Some(s) = text {
            let _ = writeln!(out, "{pad}<value{name_attr}>{}</value>", escape_xml(&s));
            return;
        }
    }

    match value {
        Value::Null => {
            let _ = writeln!(out, "{pad}<value{name_attr} xsi:nil=\"true\"/>");
        }
        Value::Struct(sv) => {
            let td = metadata.get_by_name(&sv.type_name);
            let is_stack_trace = sv.type_name == "jdk.types.StackTrace";
            let _ = writeln!(out, "{pad}<struct{name_attr}>");
            for (k, v) in &sv.fields {
                let child_fd = td.and_then(|d| d.field(k));
                if is_stack_trace
                    && k == "frames"
                    && let Value::Array(frames) = v
                {
                    let slice = frames
                        .get(..frames.len().min(stack_depth))
                        .unwrap_or(frames);
                    let arr_pad = "  ".repeat(indent + 1);
                    let _ = writeln!(out, "{arr_pad}<array name=\"frames\">");
                    for item in slice {
                        write_field_xml(
                            None,
                            item,
                            child_fd,
                            header,
                            metadata,
                            stack_depth,
                            indent + 2,
                            out,
                        );
                    }
                    let _ = writeln!(out, "{arr_pad}</array>");
                } else {
                    write_field_xml(
                        Some(k.as_str()),
                        v,
                        child_fd,
                        header,
                        metadata,
                        stack_depth,
                        indent + 1,
                        out,
                    );
                }
            }
            let _ = writeln!(out, "{pad}</struct>");
        }
        Value::Array(items) => {
            let _ = writeln!(out, "{pad}<array{name_attr}>");
            for item in items {
                write_field_xml(
                    None,
                    item,
                    field_desc,
                    header,
                    metadata,
                    stack_depth,
                    indent + 1,
                    out,
                );
            }
            let _ = writeln!(out, "{pad}</array>");
        }
        scalar => {
            let text = if field_desc.is_some_and(|fd| fd.is_unsigned(metadata)) {
                format_unsigned_value(scalar)
            } else {
                scalar_to_plain_string(scalar)
            };
            let _ = writeln!(out, "{pad}<value{name_attr}>{}</value>", escape_xml(&text));
        }
    }
}

fn is_primitive_or_string(type_name: &str) -> bool {
    matches!(
        type_name,
        "boolean"
            | "byte"
            | "char"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "java.lang.String"
    )
}

fn format_recorded_float<T: Copy + Into<f64> + std::fmt::Display + std::fmt::UpperExp>(
    value: T,
) -> String {
    let number = value.into();
    if number.is_infinite() {
        return if number.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .to_string();
    }
    if number.is_nan() {
        return "NaN".to_string();
    }
    if number != 0.0 && !(0.001..10_000_000.0).contains(&number.abs()) {
        let scientific = format!("{value:E}");
        if let Some((mantissa, exponent)) = scientific.split_once('E')
            && !mantissa.contains('.')
        {
            return format!("{mantissa}.0E{exponent}");
        }
        return scientific;
    }
    let mut decimal = value.to_string();
    if !decimal.contains('.') {
        decimal.push_str(".0");
    }
    decimal
}

fn scalar_to_plain_string(value: &Value) -> String {
    match value {
        Value::Null | Value::Struct(_) | Value::Array(_) => String::new(),
        Value::Boolean(b) => b.to_string(),
        Value::Byte(v) => v.to_string(),
        Value::Char(v) => {
            char::from_u32(u32::from(*v)).map_or_else(|| format!("\\u{v:04x}"), |c| c.to_string())
        }
        Value::Short(v) => v.to_string(),
        Value::Int(v) => v.to_string(),
        Value::Long(v) => v.to_string(),
        Value::Float(v) => format_recorded_float(*v),
        Value::Double(v) => format_recorded_float(*v),
        Value::String(s) => s.clone(),
    }
}

fn escape_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if !c.is_ascii() => {
                let _ = write!(out, "&#{};", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_timestamps_use_offset_date_time_precision() {
        let region = Region::default();
        for (nanos, expected) in [
            (0, "1970-01-01T00:00Z"),
            (1_000_000_000, "1970-01-01T00:00:01Z"),
            (100_000_000, "1970-01-01T00:00:00.100Z"),
            (120_000, "1970-01-01T00:00:00.000120Z"),
            (100, "1970-01-01T00:00:00.000000100Z"),
            (-1, "1969-12-31T23:59:59.999999999Z"),
        ] {
            assert_eq!(format_iso_timestamp(nanos, &region), expected);
        }
        let region = Region {
            gmt_offset_ms: -3_630_000,
            ..region
        };
        assert_eq!(
            format_iso_timestamp(0, &region),
            "1969-12-31T22:59:30-01:00:30"
        );
    }
}
