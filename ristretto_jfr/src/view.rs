//! Predefined and ad-hoc tabular/form views for `jfr view`.

mod catalog;
mod formatting;
mod render;

use crate::chunk::{Chunk, Recording};
use crate::error::{Error, Result};
use crate::event::RecordedEvent;
use crate::metadata::TypeDescriptor;
use catalog::PREDEFINED_VIEWS;
use render::{render_event_type_table, render_predefined_view};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Truncation mode for table cells that exceed available column width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TruncateMode {
    /// Truncate from the start, prefixing with `...`.
    Beginning,
    /// Truncate from the end, suffixing with `...` (default).
    #[default]
    End,
}

/// Logical category grouping shown by `jfr help view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCategory {
    /// Java Virtual Machine views.
    Jvm,
    /// Environment views.
    Environment,
    /// Application views.
    Application,
}

/// Options controlling view layout and verbosity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewOptions {
    /// Maximum view width in characters (`None` uses view default of `100`).
    pub width: Option<usize>,
    /// Cell truncation strategy.
    pub truncate: TruncateMode,
    /// Maximum number of lines per table cell.
    pub cell_height: Option<usize>,
    /// When `true`, displays the underlying query/event description.
    pub verbose: bool,
}

/// Metadata describing a predefined `jfr view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewDefinition {
    /// CLI name (e.g., `"hot-methods"`, `"events-by-count"`, `"jvm-information"`).
    pub name: &'static str,
    /// Human-readable view title.
    pub label: &'static str,
    /// Category (`Jvm`, `Environment`, or `Application`).
    pub category: ViewCategory,
    /// Primary JFR event type(s) queried by this view.
    pub event_types: &'static [&'static str],
    /// Concise query expression shown under `--verbose`.
    pub query: &'static str,
}

/// Returns all predefined `OpenJDK` `jfr view` definitions.
#[must_use]
pub fn available_views() -> &'static [ViewDefinition] {
    PREDEFINED_VIEWS
}

/// Renders a predefined view, special keyword (`types`, `all-views`, `all-events`), or
/// arbitrary event type table for `recording`.
///
/// # Errors
/// Returns [`Error::UnknownView`] if `view_name` matches neither a predefined view nor any event
/// type declared in `recording`.
pub fn render_view(
    recording: &Recording,
    view_name: &str,
    options: &ViewOptions,
) -> Result<String> {
    let all_events = collect_events_with_chunk(recording)?;
    let width = options.width.unwrap_or(100).max(20);

    match view_name {
        "types" => return Ok(render_types_view(recording, &all_events, width)),
        "all-views" => return Ok(render_all_views(recording, &all_events, options, width)),
        "all-events" => return Ok(render_all_events(recording, &all_events, options, width)),
        _ => {}
    }

    if let Some(def) = PREDEFINED_VIEWS.iter().find(|v| v.name == view_name) {
        return Ok(render_predefined_view(
            def,
            recording,
            &all_events,
            options,
            width,
        ));
    }

    // Match arbitrary event type (qualified or simple name).
    if let Some((chunk, td)) = find_event_type_in_recording(recording, view_name) {
        return Ok(render_event_type_table(
            td,
            &chunk.metadata,
            &all_events,
            options,
            width,
        ));
    }

    Err(Error::UnknownView(view_name.to_string()))
}

struct EventRef<'a> {
    chunk: &'a Chunk,
    event: RecordedEvent,
}

fn collect_events_with_chunk(recording: &Recording) -> Result<Vec<EventRef<'_>>> {
    let mut out = Vec::new();
    for chunk in recording.chunks() {
        for event in chunk.events()? {
            out.push(EventRef { chunk, event });
        }
    }
    Ok(out)
}

fn find_event_type_in_recording<'a>(
    recording: &'a Recording,
    name: &str,
) -> Option<(&'a Chunk, &'a TypeDescriptor)> {
    for chunk in recording.chunks().iter().rev() {
        for td in chunk.metadata.event_types() {
            if td.name == name || td.simple_name() == name {
                return Some((chunk, td));
            }
        }
    }
    None
}

fn render_types_view(recording: &Recording, events: &[EventRef<'_>], width: usize) -> String {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for chunk in recording.chunks() {
        for td in chunk.metadata.event_types() {
            counts.entry(td.simple_name().to_string()).or_insert(0);
        }
    }
    for ev in events {
        let simple = ev
            .event
            .type_name
            .rsplit_once('.')
            .map_or(ev.event.type_name.as_str(), |(_, s)| s);
        *counts.entry(simple.to_string()).or_insert(0) += 1;
    }

    let items: Vec<String> = counts
        .into_iter()
        .map(|(name, cnt)| {
            if cnt > 0 {
                format!("{name} ({cnt})")
            } else {
                name
            }
        })
        .collect();

    let mut out = String::from("Event Types (number of events):\n\n");
    if items.is_empty() {
        out.push_str("  (none)\n");
        return out;
    }

    let col_width = items.iter().map(String::len).max().unwrap_or(20) + 2;
    let cols = (width / col_width).clamp(1, 3);
    let rows = items.len().div_ceil(cols);
    for r in 0..rows {
        out.push(' ');
        for c in 0..cols {
            let idx = c * rows + r;
            if let Some(item) = items.get(idx) {
                let _ = write!(out, "{item:<col_width$}");
            }
        }
        out.push('\n');
    }
    out
}

fn render_all_views(
    recording: &Recording,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut out = String::new();
    for def in PREDEFINED_VIEWS {
        let has_data = def.event_types.is_empty()
            || events
                .iter()
                .any(|e| def.event_types.contains(&e.event.type_name.as_str()));
        if !has_data {
            continue;
        }
        let section = render_predefined_view(def, recording, events, options, width);
        if !section.trim().is_empty() {
            out.push_str(&section);
            out.push('\n');
        }
    }
    out
}

fn render_all_events(
    recording: &Recording,
    events: &[EventRef<'_>],
    options: &ViewOptions,
    width: usize,
) -> String {
    let mut seen: BTreeMap<String, (&Chunk, &TypeDescriptor)> = BTreeMap::new();
    for ev in events {
        if !seen.contains_key(&ev.event.type_name)
            && let Some(td) = ev.chunk.metadata.get_by_id(ev.event.type_id)
        {
            seen.insert(ev.event.type_name.clone(), (ev.chunk, td));
        }
    }
    let mut out = String::new();
    for (chunk, td) in seen.into_values() {
        let _ = recording;
        out.push_str(&render_event_type_table(
            td,
            &chunk.metadata,
            events,
            options,
            width,
        ));
        out.push('\n');
    }
    out
}
