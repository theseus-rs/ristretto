//! Predefined form, aggregated, and event-table renderers for `jfr view`.

use super::formatting::{
    class_field_name, empty_view_message, field_display_str, format_cell_value, format_form_view,
    format_grouped_int, format_table, is_numeric_field, opt_str, top_frame_label,
};
use super::{EventRef, ViewDefinition, ViewOptions};
use crate::chunk::Recording;
use crate::event::extract_method_parts;
use crate::format::{format_bytes_text, format_duration_text, format_local_time_hms};
use crate::metadata::{FieldDescriptor, Metadata, TypeDescriptor};
use crate::value::Value;
use indexmap::IndexMap;
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[expect(
    clippy::too_many_lines,
    reason = "dispatches all predefined OpenJDK jfr view names"
)]
pub(super) fn render_predefined_view(
    def: &ViewDefinition,
    recording: &Recording,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut prefix = String::new();
    if options.verbose {
        let _ = writeln!(prefix, "Query: {}\n", def.query);
    }

    let body = match def.name {
        "jvm-information" => render_jvm_information(events, width),
        "recording" => render_recording_form(recording, events, width),
        "system-information" => render_system_information(events, width),
        "gc-configuration" => render_single_event_form(def.label, "jdk.GCConfiguration", events),
        "heap-configuration" => {
            render_single_event_form(def.label, "jdk.GCHeapConfiguration", events)
        }
        "compiler-configuration" => {
            render_single_event_form(def.label, "jdk.CompilerConfiguration", events)
        }
        "tlabs" => render_single_event_form(def.label, "jdk.GCTLABConfiguration", events),
        "cpu-tsc" => render_single_event_form(def.label, "jdk.CPUTimeStampCounter", events),
        "events-by-count" => render_events_by_count(events, true, options, width),
        "events-by-name" => render_events_by_count(events, false, options, width),
        "hot-methods" => {
            render_top_frame_counts(def.label, &["jdk.ExecutionSample"], events, options, width)
        }
        "cpu-time-hot-methods" => {
            render_top_frame_counts(def.label, &["jdk.CPUTimeSample"], events, options, width)
        }
        "native-methods" => render_top_frame_counts(
            def.label,
            &["jdk.NativeMethodSample"],
            events,
            options,
            width,
        ),
        "allocation-by-class" => {
            render_allocation_group(def.label, AllocGroupBy::Class, events, options, width)
        }
        "allocation-by-site" => {
            render_allocation_group(def.label, AllocGroupBy::Site, events, options, width)
        }
        "allocation-by-thread" => {
            render_allocation_group(def.label, AllocGroupBy::Thread, events, options, width)
        }
        "thread-allocation" => render_thread_allocation(def.label, events, options, width),
        "system-properties" => render_kv_table(
            def.label,
            "jdk.InitialSystemProperty",
            events,
            options,
            width,
        ),
        "environment-variables" => render_kv_table(
            def.label,
            "jdk.InitialEnvironmentVariable",
            events,
            options,
            width,
        ),
        "jvm-flags" => render_jvm_flags(def.label, events, options, width),
        "deoptimizations-by-reason" => render_grouped_count(
            def.label,
            "Reason",
            &["jdk.Deoptimization"],
            |e| field_display_str(&e.event, "reason"),
            events,
            options,
            width,
        ),
        "deoptimizations-by-site" => render_grouped_count(
            def.label,
            "Method",
            &["jdk.Deoptimization"],
            |e| {
                e.event
                    .get("method")
                    .and_then(Value::as_struct)
                    .map_or_else(
                        || "N/A".to_string(),
                        |m| {
                            let (c, n, _) = extract_method_parts(m);
                            format!("{c}.{n}")
                        },
                    )
            },
            events,
            options,
            width,
        ),
        "exception-by-type" => render_grouped_count(
            def.label,
            "Exception Class",
            &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
            |e| class_field_name(&e.event, "thrownClass"),
            events,
            options,
            width,
        ),
        "exception-by-message" => render_grouped_count(
            def.label,
            "Message",
            &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
            |e| {
                let cls = class_field_name(&e.event, "thrownClass");
                let msg = e.event.get_str("message").unwrap_or("");
                if msg.is_empty() {
                    cls
                } else {
                    format!("{cls}: {msg}")
                }
            },
            events,
            options,
            width,
        ),
        "exception-by-site" => render_top_frame_counts(
            def.label,
            &["jdk.JavaExceptionThrow", "jdk.JavaErrorThrow"],
            events,
            options,
            width,
        ),
        "contention-by-class" => render_duration_group(
            def.label,
            "Monitor Class",
            &["jdk.JavaMonitorEnter"],
            |e| class_field_name(&e.event, "monitorClass"),
            events,
            options,
            width,
        ),
        "contention-by-site" => render_duration_group(
            def.label,
            "Method",
            &["jdk.JavaMonitorEnter"],
            |e| top_frame_label(&e.event),
            events,
            options,
            width,
        ),
        "contention-by-thread" => render_duration_group(
            def.label,
            "Thread",
            &["jdk.JavaMonitorEnter"],
            |e| e.event.event_thread_name().unwrap_or("N/A").to_string(),
            events,
            options,
            width,
        ),
        "file-reads-by-path" => render_io_group(
            def.label,
            "Path",
            "jdk.FileRead",
            "path",
            "bytesRead",
            events,
            options,
            width,
        ),
        "file-writes-by-path" => render_io_group(
            def.label,
            "Path",
            "jdk.FileWrite",
            "path",
            "bytesWritten",
            events,
            options,
            width,
        ),
        "socket-reads-by-host" => render_io_group(
            def.label,
            "Host",
            "jdk.SocketRead",
            "host",
            "bytesRead",
            events,
            options,
            width,
        ),
        "socket-writes-by-host" => render_io_group(
            def.label,
            "Host",
            "jdk.SocketWrite",
            "host",
            "bytesWritten",
            events,
            options,
            width,
        ),
        "latencies-by-type" => render_latencies_by_type(def.label, events, options, width),
        "memory-leaks-by-site" => {
            render_top_frame_counts(def.label, &["jdk.OldObjectSample"], events, options, width)
        }
        _ => render_generic_event_list(def, events, options, width),
    };

    format!("{prefix}{body}")
}

fn render_jvm_information(events: &[EventRef<'_>], width: usize) -> String {
    let Some(ev) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.JVMInformation")
    else {
        return empty_view_message("JVM Information");
    };
    let start_str = ev.event.get_i64("jvmStartTime").map_or_else(
        || "N/A".to_string(),
        |ms| format_local_time_hms(ms.saturating_mul(1_000_000), &ev.chunk.metadata.region),
    );
    let pid_str = ev
        .event
        .get_i64("pid")
        .map_or_else(|| "N/A".to_string(), format_grouped_int);

    let fields = [
        ("PID", pid_str),
        ("VM Start", start_str),
        ("Name", opt_str(&ev.event, "jvmName")),
        ("Version", opt_str(&ev.event, "jvmVersion")),
        ("VM Arguments", opt_str(&ev.event, "jvmArguments")),
        ("Program Arguments", opt_str(&ev.event, "javaArguments")),
    ];
    format_form_view("JVM Information", &fields, width)
}

fn render_recording_form(recording: &Recording, events: &[EventRef<'_>], width: usize) -> String {
    let chunks = recording.chunks();
    let Some(first) = chunks.first() else {
        return empty_view_message("Recording");
    };
    let min_start = chunks
        .iter()
        .map(|c| c.header.start_nanos)
        .min()
        .unwrap_or(0);
    let total_dur: i64 = chunks.iter().map(|c| c.header.duration_nanos.max(0)).sum();
    let total_bytes: u64 = chunks.iter().map(|c| c.raw_bytes().len() as u64).sum();

    let fields = [
        (
            "Start",
            format_local_time_hms(min_start, &first.metadata.region),
        ),
        ("Duration", format_duration_text(total_dur, false)),
        ("Chunks", chunks.len().to_string()),
        (
            "Events",
            format_grouped_int(i64::try_from(events.len()).unwrap_or(i64::MAX)),
        ),
        (
            "File Size",
            format_bytes_text(i64::try_from(total_bytes).unwrap_or(i64::MAX), false),
        ),
    ];
    format_form_view("Recording", &fields, width)
}

fn render_system_information(events: &[EventRef<'_>], width: usize) -> String {
    let mut fields = Vec::new();
    if let Some(os) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.OSInformation")
    {
        fields.push(("OS Version", opt_str(&os.event, "osVersion")));
    }
    if let Some(cpu) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.CPUInformation")
    {
        fields.push(("CPU", opt_str(&cpu.event, "cpu")));
        fields.push(("Cores", field_display_str(&cpu.event, "cores")));
        fields.push((
            "Hardware Threads",
            field_display_str(&cpu.event, "hwThreads"),
        ));
    }
    if let Some(mem) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.PhysicalMemory")
        && let Some(total) = mem.event.get_i64("totalSize")
    {
        fields.push(("Total Memory", format_bytes_text(total, false)));
    }
    if let Some(virt) = events
        .iter()
        .find(|e| e.event.type_name == "jdk.VirtualizationInformation")
    {
        fields.push(("Virtualization", opt_str(&virt.event, "name")));
    }
    if fields.is_empty() {
        return empty_view_message("System Information");
    }
    format_form_view("System Information", &fields, width)
}

fn render_single_event_form(title: &str, event_type: &str, events: &[EventRef<'_>]) -> String {
    let Some(ev) = events.iter().find(|e| e.event.type_name == event_type) else {
        return empty_view_message(title);
    };
    let td = ev.chunk.metadata.get_by_id(ev.event.type_id);
    let mut fields = Vec::new();
    for (k, v) in &ev.event.fields {
        if k == "startTime" {
            continue;
        }
        let fd = td.and_then(|d| d.field(k));
        let label = fd
            .and_then(|f| f.label(&ev.chunk.metadata))
            .unwrap_or(k.as_str());
        fields.push((label, format_cell_value(v, fd, ev.chunk)));
    }
    format_form_view(title, &fields, 100)
}

fn render_events_by_count(
    events: &[EventRef<'_>],
    sort_by_count: bool,
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut counts: IndexMap<String, u64> = IndexMap::new();
    for ev in events {
        let label = ev
            .chunk
            .metadata
            .get_by_id(ev.event.type_id)
            .and_then(|td| td.label(&ev.chunk.metadata))
            .unwrap_or(&ev.event.type_name)
            .to_string();
        *counts.entry(label).or_insert(0) += 1;
    }

    let mut rows: Vec<(String, u64)> = counts.into_iter().collect();
    if sort_by_count {
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    } else {
        rows.sort_by(|a, b| a.0.cmp(&b.0));
    }

    let title = if sort_by_count {
        "Event Types by Count"
    } else {
        "Event Types by Name"
    };
    let table_rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|(label, count)| vec![label, count.to_string()])
        .collect();
    format_table(
        title,
        &["Event Type", "Count"],
        &[false, true],
        &table_rows,
        width,
        options.truncate,
    )
}

fn render_top_frame_counts(
    title: &str,
    event_types: &[&str],
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut total = 0u64;
    for ev in events {
        if !event_types.contains(&ev.event.type_name.as_str()) {
            continue;
        }
        *counts.entry(top_frame_label(&ev.event)).or_insert(0) += 1;
        total += 1;
    }
    if total == 0 {
        return empty_view_message(title);
    }

    let mut sorted: Vec<(String, u64)> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    #[expect(clippy::cast_precision_loss)]
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .take(25)
        .map(|(method, count)| {
            let pct = (count as f64) * 100.0 / (total as f64);
            vec![method, count.to_string(), format!("{pct:.2}%")]
        })
        .collect();
    format_table(
        title,
        &["Method", "Samples", "Percent"],
        &[false, true, true],
        &rows,
        width,
        options.truncate,
    )
}

#[derive(Clone, Copy)]
enum AllocGroupBy {
    Class,
    Site,
    Thread,
}

fn render_allocation_group(
    title: &str,
    group_by: AllocGroupBy,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut sums: BTreeMap<String, i64> = BTreeMap::new();
    let mut total: i64 = 0;

    for ev in events {
        let bytes = match ev.event.type_name.as_str() {
            "jdk.ObjectAllocationSample" => ev.event.get_i64("weight").unwrap_or(0),
            "jdk.ObjectAllocationInNewTLAB" => ev
                .event
                .get_i64("tlabSize")
                .or_else(|| ev.event.get_i64("allocationSize"))
                .unwrap_or(0),
            "jdk.ObjectAllocationOutsideTLAB" => ev.event.get_i64("allocationSize").unwrap_or(0),
            _ => continue,
        };
        let key = match group_by {
            AllocGroupBy::Class => class_field_name(&ev.event, "objectClass"),
            AllocGroupBy::Site => top_frame_label(&ev.event),
            AllocGroupBy::Thread => ev.event.event_thread_name().unwrap_or("N/A").to_string(),
        };
        *sums.entry(key).or_insert(0) += bytes;
        total = total.saturating_add(bytes);
    }

    if sums.is_empty() {
        return empty_view_message(title);
    }

    let mut sorted: Vec<(String, i64)> = sums.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let key_header = match group_by {
        AllocGroupBy::Class => "Object Type",
        AllocGroupBy::Site => "Method",
        AllocGroupBy::Thread => "Thread",
    };

    #[expect(clippy::cast_precision_loss)]
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .take(25)
        .map(|(key, bytes)| {
            let pct = if total > 0 {
                (bytes as f64) * 100.0 / (total as f64)
            } else {
                0.0
            };
            vec![key, format_bytes_text(bytes, false), format!("{pct:.2}%")]
        })
        .collect();
    format_table(
        title,
        &[key_header, "Allocated", "Percent"],
        &[false, true, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_thread_allocation(
    title: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut max_by_thread: BTreeMap<String, i64> = BTreeMap::new();
    for ev in events {
        if ev.event.type_name != "jdk.ThreadAllocationStatistics" {
            continue;
        }
        let thread = ev.event.event_thread_name().unwrap_or("N/A").to_string();
        let allocated = ev.event.get_i64("allocated").unwrap_or(0);
        let entry = max_by_thread.entry(thread).or_insert(0);
        *entry = (*entry).max(allocated);
    }
    if max_by_thread.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, i64)> = max_by_thread.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(t, b)| vec![t, format_bytes_text(b, false)])
        .collect();
    format_table(
        title,
        &["Thread", "Allocated"],
        &[false, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_kv_table(
    title: &str,
    event_type: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut rows: Vec<Vec<String>> = events
        .iter()
        .filter(|e| e.event.type_name == event_type)
        .map(|e| {
            vec![
                e.event.get_str("key").unwrap_or("").to_string(),
                e.event.get_str("value").unwrap_or("").to_string(),
            ]
        })
        .collect();
    if rows.is_empty() {
        return empty_view_message(title);
    }
    rows.sort_by(|a, b| a.first().cmp(&b.first()));
    format_table(
        title,
        &["Key", "Value"],
        &[false, false],
        &rows,
        width,
        options.truncate,
    )
}

fn render_jvm_flags(
    title: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let flag_types = [
        "jdk.BooleanFlag",
        "jdk.IntFlag",
        "jdk.UnsignedIntFlag",
        "jdk.LongFlag",
        "jdk.UnsignedLongFlag",
        "jdk.DoubleFlag",
        "jdk.StringFlag",
    ];
    let mut rows: Vec<Vec<String>> = events
        .iter()
        .filter(|e| flag_types.contains(&e.event.type_name.as_str()))
        .map(|e| {
            vec![
                field_display_str(&e.event, "name"),
                field_display_str(&e.event, "value"),
                field_display_str(&e.event, "origin"),
            ]
        })
        .collect();
    if rows.is_empty() {
        return empty_view_message(title);
    }
    rows.sort_by(|a, b| a.first().cmp(&b.first()));
    format_table(
        title,
        &["Name", "Value", "Origin"],
        &[false, false, false],
        &rows,
        width,
        options.truncate,
    )
}

fn render_grouped_count<F>(
    title: &str,
    key_header: &str,
    event_types: &[&str],
    key_fn: F,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String
where
    F: Fn(&EventRef<'_>) -> String,
{
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for ev in events {
        if !event_types.contains(&ev.event.type_name.as_str()) {
            continue;
        }
        *counts.entry(key_fn(ev)).or_insert(0) += 1;
    }
    if counts.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, u64)> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(k, c)| vec![k, c.to_string()])
        .collect();
    format_table(
        title,
        &[key_header, "Count"],
        &[false, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_duration_group<F>(
    title: &str,
    key_header: &str,
    event_types: &[&str],
    key_fn: F,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String
where
    F: Fn(&EventRef<'_>) -> String,
{
    let mut agg: BTreeMap<String, (u64, i64, i64)> = BTreeMap::new();
    for ev in events {
        if !event_types.contains(&ev.event.type_name.as_str()) {
            continue;
        }
        let dur = ev.event.duration_nanos.unwrap_or(0);
        let entry = agg.entry(key_fn(ev)).or_insert((0, 0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(dur);
        entry.2 = entry.2.max(dur);
    }
    if agg.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, (u64, i64, i64))> = agg.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.1));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(k, (cnt, sum, max))| {
            vec![
                k,
                cnt.to_string(),
                format_duration_text(sum, false),
                format_duration_text(max, false),
            ]
        })
        .collect();
    format_table(
        title,
        &[key_header, "Count", "Total", "Max"],
        &[false, true, true, true],
        &rows,
        width,
        options.truncate,
    )
}

#[expect(clippy::too_many_arguments)]
fn render_io_group(
    title: &str,
    key_header: &str,
    event_type: &str,
    key_field: &str,
    bytes_field: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut agg: BTreeMap<String, (u64, i64, i64)> = BTreeMap::new();
    for ev in events {
        if ev.event.type_name != event_type {
            continue;
        }
        let key = ev.event.get_str(key_field).unwrap_or("N/A").to_string();
        let bytes = ev.event.get_i64(bytes_field).unwrap_or(0);
        let dur = ev.event.duration_nanos.unwrap_or(0);
        let entry = agg.entry(key).or_insert((0, 0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(bytes);
        entry.2 = entry.2.saturating_add(dur);
    }
    if agg.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, (u64, i64, i64))> = agg.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.1));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(k, (cnt, bytes, dur))| {
            vec![
                k,
                cnt.to_string(),
                format_bytes_text(bytes, false),
                format_duration_text(dur, false),
            ]
        })
        .collect();
    format_table(
        title,
        &[key_header, "Count", "Bytes", "Total Time"],
        &[false, true, true, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_latencies_by_type(
    title: &str,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut agg: BTreeMap<String, (u64, i64, i64)> = BTreeMap::new();
    for ev in events {
        let Some(dur) = ev.event.duration_nanos.filter(|&d| d > 0) else {
            continue;
        };
        let label = ev
            .chunk
            .metadata
            .get_by_id(ev.event.type_id)
            .and_then(|td| td.label(&ev.chunk.metadata))
            .unwrap_or(&ev.event.type_name)
            .to_string();
        let entry = agg.entry(label).or_insert((0, 0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(dur);
        entry.2 = entry.2.max(dur);
    }
    if agg.is_empty() {
        return empty_view_message(title);
    }
    let mut sorted: Vec<(String, (u64, i64, i64))> = agg.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.2));
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .map(|(label, (cnt, sum, max))| {
            let avg = sum / i64::try_from(cnt.max(1)).unwrap_or(1);
            vec![
                label,
                cnt.to_string(),
                format_duration_text(avg, false),
                format_duration_text(max, false),
            ]
        })
        .collect();
    format_table(
        title,
        &["Event Type", "Count", "Average", "Longest"],
        &[false, true, true, true],
        &rows,
        width,
        options.truncate,
    )
}

fn render_generic_event_list(
    def: &ViewDefinition,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let matching: Vec<&EventRef<'_>> = events
        .iter()
        .filter(|e| def.event_types.contains(&e.event.type_name.as_str()))
        .collect();
    let Some(first) = matching.first() else {
        return empty_view_message(def.label);
    };
    let Some(td) = first.chunk.metadata.get_by_id(first.event.type_id) else {
        return empty_view_message(def.label);
    };
    render_event_slice_table(
        def.label,
        td,
        &first.chunk.metadata,
        &matching,
        options,
        width,
    )
}

pub(super) fn render_event_type_table(
    td: &TypeDescriptor,
    metadata: &Metadata,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let matching: Vec<&EventRef<'_>> = events
        .iter()
        .filter(|e| e.event.type_name == td.name)
        .collect();
    let title = td.label(metadata).unwrap_or(&td.name);
    if matching.is_empty() {
        return empty_view_message(title);
    }
    render_event_slice_table(title, td, metadata, &matching, options, width)
}

fn render_event_slice_table(
    title: &str,
    td: &TypeDescriptor,
    metadata: &Metadata,
    matching: &[&EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut columns: Vec<(&FieldDescriptor, String, bool)> = Vec::new();
    for field in &td.fields {
        if field.name == "stackTrace" {
            continue;
        }
        let header = if field.name == "startTime" {
            "Time".to_string()
        } else {
            field.label(metadata).unwrap_or(&field.name).to_string()
        };
        let right_align = is_numeric_field(field, metadata);
        columns.push((field, header, right_align));
        if columns.len() >= 8 {
            break;
        }
    }

    let headers: Vec<&str> = columns.iter().map(|(_, h, _)| h.as_str()).collect();
    let aligns: Vec<bool> = columns.iter().map(|(_, _, a)| *a).collect();
    let rows: Vec<Vec<String>> = matching
        .iter()
        .map(|ev| {
            columns
                .iter()
                .map(|(fd, _, _)| {
                    if fd.name == "startTime" {
                        ev.event.start_time_nanos.map_or_else(
                            || "N/A".to_string(),
                            |ns| format_local_time_hms(ns, &ev.chunk.metadata.region),
                        )
                    } else if let Some(val) = ev.event.get(&fd.name) {
                        format_cell_value(val, Some(fd), ev.chunk)
                    } else {
                        String::new()
                    }
                })
                .collect()
        })
        .collect();

    format_table(title, &headers, &aligns, &rows, width, options.truncate)
}
