//! Formatting locations, stack frames, events, locals, source listings, and runtime values.

use super::DebugSession;
use super::types::LocalVariable;
use crate::client::VariableSlot;
use crate::error::{Error, Result};
use crate::protocol::{Event, Location, Tag, TaggedValue, signature_to_type_name};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

impl DebugSession {
    /// Formats a bytecode [`Location`] as `Class.method() (File.java:42)` or `Class.method(), line=42 bci=10`.
    pub fn format_location_event(&mut self, location: Location) -> String {
        let class_name = self
            .class_name(location.class_id)
            .unwrap_or_else(|_| format!("class#{}", location.class_id));
        let method_name = self
            .methods_for_class(location.class_id)
            .ok()
            .and_then(|ms| {
                ms.into_iter()
                    .find(|m| m.method_id == location.method_id)
                    .map(|m| m.name)
            })
            .unwrap_or_else(|| format!("method#{}", location.method_id));
        let line_part = self
            .line_table(location.class_id, location.method_id)
            .and_then(|t| t.line_for_bci(location.index))
            .map_or_else(String::new, |line| format!("line={line} "));
        format!(
            "{class_name}.{method_name}(), {line_part}bci={}",
            location.index
        )
    }

    /// Formats a stack frame entry for `where` / `wherei`.
    pub fn format_stack_frame(
        &mut self,
        index: usize,
        location: Location,
        include_bci: bool,
    ) -> String {
        let class_name = self
            .class_name(location.class_id)
            .unwrap_or_else(|_| format!("class#{}", location.class_id));
        let method_name = self
            .methods_for_class(location.class_id)
            .ok()
            .and_then(|ms| {
                ms.into_iter()
                    .find(|m| m.method_id == location.method_id)
                    .map(|m| m.name)
            })
            .unwrap_or_else(|| format!("method#{}", location.method_id));
        let source_file = self.client.ref_type_source_file(location.class_id).ok();
        let line = self
            .line_table(location.class_id, location.method_id)
            .and_then(|t| t.line_for_bci(location.index));
        let loc_info = match (source_file, line) {
            (Some(file), Some(l)) => format!(" ({file}:{l})"),
            (Some(file), None) => format!(" ({file})"),
            (None, Some(l)) => format!(" (line:{l})"),
            (None, None) => " (native method)".to_string(),
        };
        let frame_num = index + 1;
        if include_bci {
            format!(
                "  [{frame_num}] {class_name}.{method_name}{loc_info}, pc = {}",
                location.index
            )
        } else {
            format!("  [{frame_num}] {class_name}.{method_name}{loc_info}")
        }
    }

    /// Formats a JDWP [`Event`] in `OpenJDK` `jdb` style.
    pub fn format_event(&mut self, event: &Event) -> String {
        match event {
            Event::VmStart { .. } => "VM Started:".to_string(),
            Event::VmDeath { .. } => "The application exited".to_string(),
            Event::Breakpoint {
                thread, location, ..
            } => self.format_thread_loc_event("Breakpoint hit:", *thread, *location),
            Event::SingleStep {
                thread, location, ..
            } => self.format_thread_loc_event("Step completed:", *thread, *location),
            Event::MethodEntry {
                thread, location, ..
            } => self.format_thread_loc_event("Method entered:", *thread, *location),
            Event::MethodExit {
                thread, location, ..
            } => self.format_thread_loc_event("Method exited:", *thread, *location),
            Event::MethodExitWithReturnValue {
                thread,
                location,
                value,
                ..
            } => {
                let val_str = self.format_value(value);
                self.format_thread_loc_event(
                    &format!("Method exited: return value = {val_str},"),
                    *thread,
                    *location,
                )
            }
            Event::Exception {
                thread,
                location,
                exception,
                catch_location,
                ..
            } => {
                let exc_name = self
                    .client
                    .object_reference_type(exception.object_id)
                    .ok()
                    .and_then(|(_, cid)| self.class_name(cid).ok())
                    .unwrap_or_else(|| "java.lang.Throwable".to_string());
                let caught_str = if catch_location.class_id == 0 {
                    "uncaught"
                } else {
                    "caught"
                };
                self.format_thread_loc_event(
                    &format!("Exception occurred: {exc_name} ({caught_str})"),
                    *thread,
                    *location,
                )
            }
            Event::FieldAccess {
                thread,
                location,
                type_id,
                field_id,
                ..
            } => {
                let fname = self.field_display_name(*type_id, *field_id);
                self.format_thread_loc_event(
                    &format!("Field ({fname}) access encountered:"),
                    *thread,
                    *location,
                )
            }
            Event::FieldModification {
                thread,
                location,
                type_id,
                field_id,
                value_to_be,
                ..
            } => {
                let fname = self.field_display_name(*type_id, *field_id);
                let val_str = self.format_value(value_to_be);
                self.format_thread_loc_event(
                    &format!("Field ({fname}) is modified, will be {val_str}:"),
                    *thread,
                    *location,
                )
            }
            Event::ThreadStart { thread, .. } => {
                format!("Thread started: {}", self.thread_name_or_id(*thread))
            }
            Event::ThreadDeath { thread, .. } => {
                format!("Thread exited: {}", self.thread_name_or_id(*thread))
            }
            Event::ClassPrepare { signature, .. } => {
                format!("Class prepared: {}", signature_to_type_name(signature))
            }
            Event::ClassUnload { signature, .. } => {
                format!("Class unloaded: {}", signature_to_type_name(signature))
            }
            other => format!("Event: {other:?}"),
        }
    }

    fn format_thread_loc_event(&mut self, prefix: &str, thread: u64, location: Location) -> String {
        let tname = self.thread_name_or_id(thread);
        let loc = self.format_location_event(location);
        format!("{prefix} \"thread={tname}\", {loc}")
    }

    fn thread_name_or_id(&self, thread_id: u64) -> String {
        self.client
            .thread_name(thread_id)
            .unwrap_or_else(|_| format!("0x{thread_id:x}"))
    }

    fn field_display_name(&mut self, type_id: u64, field_id: u64) -> String {
        let cname = self
            .class_name(type_id)
            .unwrap_or_else(|_| format!("class#{type_id}"));
        let fname = self
            .fields_for_class(type_id)
            .ok()
            .and_then(|fs| {
                fs.into_iter()
                    .find(|f| f.field_id == field_id)
                    .map(|f| f.name)
            })
            .unwrap_or_else(|| format!("field#{field_id}"));
        format!("{cname}.{fname}")
    }

    /// Reads all in-scope local variables (and method arguments) in the currently selected frame.
    ///
    /// # Errors
    /// Returns [`Error`] if the thread is not suspended or the method lacks local variable debug
    /// information.
    pub fn locals(&mut self) -> Result<Vec<LocalVariable>> {
        let (tid, frame) = self.current_frame()?;
        let var_table = self
            .variable_table(frame.location.class_id, frame.location.method_id)
            .ok_or_else(|| {
                Error::NotFound(
                    "Local variable information not available. Compile with -g to generate variable information".to_string(),
                )
            })?;
        let live_slots: Vec<VariableSlot> = var_table
            .slots
            .into_iter()
            .filter(|s| s.name != "this" && s.is_live_at(frame.location.index))
            .collect();
        if live_slots.is_empty() {
            return Ok(Vec::new());
        }
        let query: Vec<(i32, Tag)> = live_slots
            .iter()
            .filter_map(|s| Tag::from_signature(&s.signature).map(|t| (s.slot, t)))
            .collect();
        let values = self
            .client
            .stack_frame_get_values(tid, frame.frame_id, &query)?;
        let mut out = Vec::with_capacity(values.len());
        for (slot_info, val) in live_slots.into_iter().zip(values) {
            let is_arg = slot_info.slot < var_table.arg_cnt;
            out.push(LocalVariable {
                name: slot_info.name,
                signature: slot_info.signature,
                slot: slot_info.slot,
                is_arg,
                value: val,
            });
        }
        Ok(out)
    }

    /// Lists source lines around `target_line` (or the current frame's line if `None`).
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] if source file or line table information cannot be located.
    pub fn list_source(&mut self, target_line: Option<i32>, context: usize) -> Result<String> {
        let (_, frame) = self.current_frame()?;
        let current_line = self
            .line_table(frame.location.class_id, frame.location.method_id)
            .and_then(|t| t.line_for_bci(frame.location.index));
        let center = target_line
            .or(current_line)
            .ok_or_else(|| Error::NotFound("line number information not available".to_string()))?;
        let source_file = self.client.ref_type_source_file(frame.location.class_id)?;
        let class_name = self.class_name(frame.location.class_id)?;

        let path = self
            .resolve_source_file(&class_name, &source_file)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "Source file not found: {source_file} (for {class_name})"
                ))
            })?;
        let source_text = std::fs::read_to_string(&path)?;
        let lines: Vec<&str> = source_text.lines().collect();
        let center_idx = usize::try_from(center.saturating_sub(1)).unwrap_or(0);
        let start = center_idx.saturating_sub(context);
        let end = (center_idx + context + 1).min(lines.len());

        let mut out = String::new();
        for idx in start..end {
            let line_no = idx + 1;
            let marker = if current_line.is_some_and(|cl| usize::try_from(cl) == Ok(line_no)) {
                " =>"
            } else {
                "   "
            };
            let text = lines.get(idx).copied().unwrap_or("");
            let _ = writeln!(out, "{line_no:<5}{marker} {text}");
        }
        Ok(out)
    }

    fn resolve_source_file(&self, class_name: &str, source_file: &str) -> Option<PathBuf> {
        let pkg_rel = class_name.rsplit_once('.').map_or_else(
            || PathBuf::from(source_file),
            |(pkg, _)| PathBuf::from(pkg.replace('.', "/")).join(source_file),
        );
        let mut search_roots = self.source_paths.clone();
        search_roots.push(PathBuf::from("."));

        for root in &search_roots {
            let candidate = root.join(&pkg_rel);
            if candidate.is_file() {
                return Some(candidate);
            }
            let flat = root.join(source_file);
            if flat.is_file() {
                return Some(flat);
            }
        }
        let direct = Path::new(source_file);
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
        None
    }

    /// Formats a runtime [`TaggedValue`] concisely (for `print` / `eval` / `locals`).
    pub fn format_value(&mut self, value: &TaggedValue) -> String {
        match *value {
            TaggedValue::Byte(v) => v.to_string(),
            TaggedValue::Short(v) => v.to_string(),
            TaggedValue::Int(v) => v.to_string(),
            TaggedValue::Long(v) => v.to_string(),
            TaggedValue::Float(v) => format!("{v}"),
            TaggedValue::Double(v) => format!("{v}"),
            TaggedValue::Boolean(v) => v.to_string(),
            TaggedValue::Void => "<void value>".to_string(),
            TaggedValue::Char(c) => char::from_u32(u32::from(c))
                .map_or_else(|| format!("'\\u{c:04x}'"), |ch| format!("'{ch}'")),
            TaggedValue::String(id) => {
                if id == 0 {
                    "null".to_string()
                } else {
                    match self.client.string_value(id) {
                        Ok(s) => format!("\"{s}\""),
                        Err(_) => format!("instance of java.lang.String(id={id})"),
                    }
                }
            }
            TaggedValue::Array(id) => {
                if id == 0 {
                    "null".to_string()
                } else {
                    let type_name = self
                        .client
                        .object_reference_type(id)
                        .ok()
                        .and_then(|(_, tid)| self.class_name(tid).ok())
                        .unwrap_or_else(|| "array".to_string());
                    let len = self.client.array_length(id).unwrap_or(0);
                    if let Some(base) = type_name.strip_suffix("[]") {
                        format!("instance of {base}[{len}] (id={id})")
                    } else {
                        format!("instance of {type_name} (id={id})")
                    }
                }
            }
            TaggedValue::Object(id)
            | TaggedValue::Thread(id)
            | TaggedValue::ThreadGroup(id)
            | TaggedValue::ClassLoader(id)
            | TaggedValue::ClassObject(id) => {
                if id == 0 {
                    "null".to_string()
                } else {
                    let type_name = self
                        .client
                        .object_reference_type(id)
                        .ok()
                        .and_then(|(_, tid)| self.class_name(tid).ok())
                        .unwrap_or_else(|| "java.lang.Object".to_string());
                    format!("instance of {type_name}(id={id})")
                }
            }
        }
    }

    /// Formats a runtime [`TaggedValue`] verbosely (for `dump`), showing all fields of objects or
    /// elements of arrays.
    ///
    /// # Errors
    /// Returns [`Error`] if reading object fields or array elements fails.
    pub fn dump_value(&mut self, value: &TaggedValue) -> Result<String> {
        match *value {
            TaggedValue::Array(id) if id != 0 => {
                let len = self.client.array_length(id)?;
                let elements = if len > 0 {
                    self.client.array_get_values(id, 0, len)?
                } else {
                    Vec::new()
                };
                let formatted: Vec<String> =
                    elements.iter().map(|e| self.format_value(e)).collect();
                Ok(format!("{{ {} }}", formatted.join(", ")))
            }
            TaggedValue::Object(id)
            | TaggedValue::String(id)
            | TaggedValue::Thread(id)
            | TaggedValue::ThreadGroup(id)
            | TaggedValue::ClassLoader(id)
            | TaggedValue::ClassObject(id)
                if id != 0 =>
            {
                let (_, class_id) = self.client.object_reference_type(id)?;
                let class_name = self.class_name(class_id)?;
                let all_fields = self.all_fields_for_class(class_id)?;
                let mut out = format!("{class_name}(id={id}) {{\n");
                for (decl_cid, field) in &all_fields {
                    let val = if field.is_static() {
                        self.client
                            .ref_type_get_values(*decl_cid, &[field.field_id])
                            .ok()
                            .and_then(|mut v| v.pop())
                    } else {
                        self.client
                            .object_get_values(id, &[field.field_id])
                            .ok()
                            .and_then(|mut v| v.pop())
                    };
                    let val_str =
                        val.map_or_else(|| "<unavailable>".to_string(), |v| self.format_value(&v));
                    let _ = writeln!(out, "    {}: {val_str}", field.name);
                }
                out.push('}');
                Ok(out)
            }
            _ => Ok(self.format_value(value)),
        }
    }
}
