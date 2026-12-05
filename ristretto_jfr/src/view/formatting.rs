//! Cell, form, and table formatting helpers for `jfr view`.

use super::TruncateMode;
use crate::chunk::Chunk;
use crate::event::{RecordedEvent, extract_method_parts, format_jvm_class_name};
use crate::format::{
    format_bytes_text, format_duration_text, format_local_time_hms, timespan_to_nanos,
};
use crate::metadata::{ContentType, FieldDescriptor, Metadata};
use crate::value::Value;
use std::fmt::Write as _;

pub(super) fn format_cell_value(
    value: &Value,
    fd: Option<&FieldDescriptor>,
    chunk: &Chunk,
) -> String {
    if value.is_null() {
        return "N/A".to_string();
    }
    if let Some(field) = fd
        && let Some(ct) = field.content_type(&chunk.metadata)
    {
        match ct {
            ContentType::TimestampTicks => {
                if let Some(t) = value.as_i64() {
                    return format_local_time_hms(
                        chunk.header.ticks_to_epoch_nanos(t),
                        &chunk.metadata.region,
                    );
                }
            }
            ContentType::TimestampMillis => {
                if let Some(ms) = value.as_i64() {
                    return format_local_time_hms(
                        ms.saturating_mul(1_000_000),
                        &chunk.metadata.region,
                    );
                }
            }
            ContentType::TimespanTicks
            | ContentType::TimespanNanos
            | ContentType::TimespanMicros
            | ContentType::TimespanMillis
            | ContentType::TimespanSeconds => {
                if let Some(r) = value.as_i64() {
                    return format_duration_text(timespan_to_nanos(r, ct, &chunk.header), false);
                }
            }
            ContentType::DataAmountBytes => {
                if let Some(b) = value.as_i64() {
                    return format_bytes_text(b, false);
                }
            }
            ContentType::Percentage => {
                if let Some(p) = value.as_f64() {
                    return format!("{:.2}%", p * 100.0);
                }
            }
            ContentType::Frequency => {
                if let Some(hz) = value.as_i64() {
                    return format!("{hz} Hz");
                }
            }
            ContentType::MemoryAddress => {
                if let Some(addr) = value.as_i64() {
                    return format!("0x{:016X}", addr.cast_unsigned());
                }
            }
            ContentType::DataAmountBits => {
                if let Some(b) = value.as_i64() {
                    return format!("{b} bits");
                }
            }
        }
    }

    match value {
        Value::Null => "N/A".to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Byte(v) => v.to_string(),
        Value::Char(v) => {
            char::from_u32(u32::from(*v)).map_or_else(|| format!("\\u{v:04x}"), |c| c.to_string())
        }
        Value::Short(v) => v.to_string(),
        Value::Int(v) => v.to_string(),
        Value::Long(v) => v.to_string(),
        Value::Float(v) => format!("{v:.2}"),
        Value::Double(v) => format!("{v:.2}"),
        Value::String(s) => s.replace('\n', " "),
        Value::Struct(sv) => match sv.type_name.as_str() {
            "java.lang.Thread" => sv
                .get_str("javaName")
                .or_else(|| sv.get_str("osName"))
                .unwrap_or("N/A")
                .to_string(),
            "java.lang.Class" => sv
                .get_str("name")
                .map_or_else(|| "N/A".to_string(), format_jvm_class_name),
            "jdk.types.Method" => {
                let (c, n, _) = extract_method_parts(sv);
                format!("{c}.{n}")
            }
            _ => sv
                .fields
                .values()
                .find_map(Value::as_str)
                .unwrap_or(&sv.type_name)
                .to_string(),
        },
        Value::Array(items) => format!("[{} items]", items.len()),
    }
}

pub(super) fn is_numeric_field(field: &FieldDescriptor, metadata: &Metadata) -> bool {
    if field.name == "startTime" {
        return false;
    }
    matches!(
        metadata.type_name(field.type_id),
        Some("byte" | "short" | "int" | "long" | "float" | "double")
    )
}

pub(super) fn format_form_view(title: &str, fields: &[(&str, String)], width: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(out, "{title}");
    let _ = writeln!(out, "{}", "-".repeat(title.len()));
    for (label, value) in fields {
        let _ = writeln!(out);
        let prefix = format!("{label}: ");
        let avail = width.saturating_sub(prefix.len()).max(16);
        let lines = wrap_text(value, avail);
        for (idx, line) in lines.iter().enumerate() {
            if idx == 0 {
                let _ = writeln!(out, "{prefix}{line}");
            } else {
                let _ = writeln!(out, "{}{line}", " ".repeat(prefix.len()));
            }
        }
    }
    out
}

pub(super) fn format_table(
    title: &str,
    headers: &[&str],
    right_align: &[bool],
    rows: &[Vec<String>],
    max_width: usize,
    truncate: TruncateMode,
) -> String {
    let col_count = headers.len();
    if col_count == 0 {
        return empty_view_message(title);
    }

    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row.iter()) {
            *w = (*w).max(cell.chars().count());
        }
    }

    // Shrink widest columns if total exceeds `max_width`.
    let gaps = col_count.saturating_sub(1);
    while widths.iter().sum::<usize>() + gaps > max_width {
        let Some((idx, &max_col)) = widths.iter().enumerate().max_by_key(|&(_, w)| *w) else {
            break;
        };
        if max_col <= 6 {
            break;
        }
        if let Some(slot) = widths.get_mut(idx) {
            *slot -= 1;
        }
    }

    let total_width = (widths.iter().sum::<usize>() + gaps).max(title.len());
    let title_pad = total_width.saturating_sub(title.len()) / 2;

    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(out, "{}{title}", " ".repeat(title_pad));
    let _ = writeln!(out);

    // Header row
    for (i, (header, &w)) in headers.iter().zip(widths.iter()).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let text = truncate_cell(header, w, truncate);
        if *right_align.get(i).unwrap_or(&false) {
            let _ = write!(out, "{text:>w$}");
        } else {
            let _ = write!(out, "{text:<w$}");
        }
    }
    out.push('\n');

    // Separator row
    for (i, &w) in widths.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&"-".repeat(w));
    }
    out.push('\n');

    // Data rows
    for row in rows {
        for (i, &w) in widths.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let raw = row.get(i).map_or("", String::as_str);
            let text = truncate_cell(raw, w, truncate);
            if *right_align.get(i).unwrap_or(&false) {
                let _ = write!(out, "{text:>w$}");
            } else {
                let _ = write!(out, "{text:<w$}");
            }
        }
        out.push('\n');
    }

    out
}

fn truncate_cell(text: &str, max_chars: usize, mode: TruncateMode) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return chars.iter().take(max_chars).collect();
    }
    let keep = max_chars - 3;
    match mode {
        TruncateMode::End => {
            let head: String = chars.iter().take(keep).collect();
            format!("{head}...")
        }
        TruncateMode::Beginning => {
            let skip = chars.len().saturating_sub(keep);
            let tail: String = chars.iter().skip(skip).collect();
            format!("...{tail}")
        }
    }
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lines = Vec::new();
    for chunk in chars.chunks(width.max(1)) {
        lines.push(chunk.iter().collect());
    }
    lines
}

pub(super) fn empty_view_message(title: &str) -> String {
    format!(
        "\n{title}\n{}\n\nNo events found.\n",
        "-".repeat(title.len())
    )
}

pub(super) fn opt_str(event: &RecordedEvent, field: &str) -> String {
    event
        .get_str(field)
        .filter(|s| !s.is_empty())
        .map_or_else(|| "N/A".to_string(), ToString::to_string)
}

pub(super) fn field_display_str(event: &RecordedEvent, field: &str) -> String {
    match event.get(field) {
        None | Some(Value::Null) => "N/A".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Boolean(b)) => b.to_string(),
        Some(v) => v
            .as_i64()
            .map_or_else(|| "N/A".to_string(), |n| n.to_string()),
    }
}

pub(super) fn class_field_name(event: &RecordedEvent, field: &str) -> String {
    event
        .get(field)
        .and_then(Value::as_struct)
        .and_then(|sv| sv.get_str("name"))
        .map_or_else(|| "N/A".to_string(), format_jvm_class_name)
}

pub(super) fn top_frame_label(event: &RecordedEvent) -> String {
    event
        .stack_trace()
        .and_then(|st| st.frames.into_iter().next())
        .map_or_else(|| "N/A".to_string(), |f| f.format_method())
}

pub(super) fn format_grouped_int(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if neg {
        out.push('-');
    }
    out.chars().rev().collect()
}
