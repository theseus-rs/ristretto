//! JFR XML configuration (`.jfc`) parser, merger, control-option evaluator, and serializer.

use crate::error::{Error, Result};
use indexmap::IndexMap;
use quick_xml::escape::{escape, resolve_xml_entity};
use quick_xml::events::{BytesStart, Event as XmlEvent};
use quick_xml::{Reader, XmlVersion};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// Maximum nesting depth allowed for `<condition>` boolean expressions (`<and>`, `<or>`, `<not>`).
const MAX_CONDITION_DEPTH: usize = 64;

/// A single `<setting name="..." control="...">value</setting>` entry inside an `<event>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingValue {
    /// Setting value text (e.g., `"true"`, `"20 ms"`, `"everyChunk"`).
    pub value: String,
    /// Optional `control="..."` binding referencing a control element or derived condition.
    pub control: Option<String>,
}

/// Event settings block (`<event name="...">`) inside a `.jfc` configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventConfig {
    /// Fully-qualified event name (e.g., `"jdk.JavaMonitorEnter"`).
    pub name: String,
    /// Ordered map from setting name (`"enabled"`, `"threshold"`, `"period"`, `"stackTrace"`) to value.
    pub settings: IndexMap<String, SettingValue>,
}

/// An option inside a `<selection>` control element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionOption {
    /// Option identifier passed on the command line (e.g., `"normal"`, `"high"`).
    pub name: String,
    /// Human-readable display label (e.g., `"Normal"`, `"High"`).
    pub label: String,
    /// Resolved value when this option is selected (e.g., `"20 ms"`).
    pub value: String,
}

/// Boolean predicate tree inside a `<condition>` element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConditionExpr {
    /// `<test name="..." operator="equal|notEqual" value="..."/>`
    Test {
        /// Control name to inspect.
        name: String,
        /// Comparison operator (`"equal"` or `"notEqual"`).
        operator: String,
        /// Expected comparison value.
        value: String,
    },
    /// `<and>...</and>` — logical conjunction.
    And(Vec<Self>),
    /// `<or>...</or>` — logical disjunction.
    Or(Vec<Self>),
    /// `<not>...</not>` — logical negation.
    Not(Box<Self>),
}

impl ConditionExpr {
    /// Evaluates this predicate against current control option values.
    #[must_use]
    pub fn evaluate(&self, env: &HashMap<String, String>) -> bool {
        self.evaluate_with(&mut |name| env.get(name).cloned())
            .unwrap_or(false)
    }

    fn evaluate_with(&self, lookup: &mut impl FnMut(&str) -> Option<String>) -> Option<bool> {
        match self {
            Self::Test {
                name,
                operator,
                value,
            } => {
                let actual = lookup(name)?;
                Some(if operator == "notEqual" {
                    actual != *value
                } else {
                    actual == *value
                })
            }
            Self::And(children) => children
                .iter()
                .filter_map(|c| c.evaluate_with(lookup))
                .reduce(|a, b| a && b),
            Self::Or(children) => children
                .iter()
                .filter_map(|c| c.evaluate_with(lookup))
                .reduce(|a, b| a || b),
            Self::Not(child) => child.evaluate_with(lookup).map(|value| !value),
        }
    }
}

/// An interactive or derived element inside a `.jfc` `<control>` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlElement {
    /// `<selection name="..." default="..." label="...">`
    Selection {
        /// Option name used on the CLI (e.g., `"gc"`, `"method-profiling"`).
        name: String,
        /// Currently selected option name (defaults to the `default` attribute).
        selected: String,
        /// Human-readable label shown in interactive prompts.
        label: String,
        /// Available choices.
        options: Vec<SelectionOption>,
    },
    /// `<flag name="..." label="...">true|false</flag>`
    Flag {
        /// Flag option name (e.g., `"class-loading"`).
        name: String,
        /// Human-readable label.
        label: String,
        /// Current boolean value.
        value: bool,
    },
    /// `<text name="..." label="..." contentType="..." minimum="...">value</text>`
    Text {
        /// Text option name (e.g., `"locking-threshold"`, `"method-timing"`).
        name: String,
        /// Human-readable label.
        label: String,
        /// Optional content type (e.g., `"timespan"`, `"method-filter"`).
        content_type: Option<String>,
        /// Optional minimum value constraint.
        minimum: Option<String>,
        /// Optional description text.
        description: Option<String>,
        /// Current text value.
        value: String,
    },
    /// `<condition name="..." true="..." false="...">`
    Condition {
        /// Derived control variable name referenced by `<setting control="...">`.
        name: String,
        /// Value assigned when the condition evaluates to `true`.
        true_value: Option<String>,
        /// Value assigned when the condition evaluates to `false`.
        false_value: Option<String>,
        /// Boolean expression tree.
        expr: Option<ConditionExpr>,
    },
}

/// Parsed representation of a JFR `.jfc` XML configuration file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    /// JFC schema version (typically `"2.0"`).
    pub version: String,
    /// Human-readable configuration label (e.g., `"Continuous"`, `"Profiling"`, `"Custom"`).
    pub label: String,
    /// Optional description attribute.
    pub description: Option<String>,
    /// Optional provider attribute.
    pub provider: Option<String>,
    /// Ordered map of event configurations keyed by event name.
    pub events: IndexMap<String, EventConfig>,
    /// Ordered control elements (`<selection>`, `<flag>`, `<text>`, `<condition>`).
    pub controls: Vec<ControlElement>,
}

impl Default for Configuration {
    fn default() -> Self {
        Self::empty()
    }
}

impl Configuration {
    /// Creates an empty `"Custom"` JFC 2.0 configuration (equivalent to `--input none`).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            version: "2.0".to_string(),
            label: "Custom".to_string(),
            description: None,
            provider: None,
            events: IndexMap::new(),
            controls: Vec::new(),
        }
    }

    /// Reads and parses a `.jfc` configuration file from disk.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or contains invalid `.jfc` XML.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let content = fs::read_to_string(path.as_ref())?;
        Self::parse_xml(&content)
    }

    /// Parses a `.jfc` configuration from an XML string.
    ///
    /// # Errors
    /// Returns [`Error::InvalidJfc`] if the XML is malformed or missing `<configuration>`.
    pub fn parse_xml(xml: &str) -> Result<Self> {
        let mut reader = Reader::from_str(xml);

        let mut config = Self::empty();
        let mut saw_root = false;
        let mut root_open = false;
        let mut buf = Vec::new();

        loop {
            match reader.read_event_into(&mut buf) {
                Ok(XmlEvent::Start(e)) => {
                    let tag = tag_name(&e);
                    match tag.as_str() {
                        "configuration" => {
                            saw_root = true;
                            root_open = true;
                            parse_configuration_attrs(&e, &mut config);
                        }
                        "event" => {
                            let ev = parse_event_block(&mut reader, &e)?;
                            config.events.insert(ev.name.clone(), ev);
                        }
                        "control" => {
                            parse_control_block(&mut reader, &mut config.controls)?;
                        }
                        _ => {}
                    }
                }
                Ok(XmlEvent::Empty(e)) => {
                    let tag = tag_name(&e);
                    if tag == "configuration" {
                        saw_root = true;
                        parse_configuration_attrs(&e, &mut config);
                    } else if tag == "event"
                        && let Some(name) = get_attr(&e, "name")
                    {
                        config
                            .events
                            .entry(name.clone())
                            .or_insert_with(|| EventConfig {
                                name,
                                settings: IndexMap::new(),
                            });
                    }
                }
                Ok(XmlEvent::End(e)) if e.name().as_ref() == "configuration" => root_open = false,
                Ok(XmlEvent::Eof) if root_open => {
                    return Err(Error::InvalidJfc(
                        "unclosed <configuration> element".to_string(),
                    ));
                }
                Ok(XmlEvent::Eof) => break,
                Err(err) => {
                    return Err(Error::InvalidJfc(format!("XML parse error: {err}")));
                }
                _ => {}
            }
            buf.clear();
        }

        if !saw_root {
            return Err(Error::InvalidJfc(
                "missing <configuration> root element".to_string(),
            ));
        }

        Ok(config)
    }

    /// Merges another configuration into `self` (events and controls from `other` override or
    /// extend those in `self`).
    pub fn merge(&mut self, other: Self) {
        for (name, ev) in other.events {
            let entry = self
                .events
                .entry(name.clone())
                .or_insert_with(|| EventConfig {
                    name,
                    settings: IndexMap::new(),
                });
            for (sname, sval) in ev.settings {
                entry.settings.insert(sname, sval);
            }
        }
        for ctrl in other.controls {
            let existing_pos = self
                .controls
                .iter()
                .position(|c| control_name(c) == control_name(&ctrl) && !is_condition(c));
            if let Some(pos) = existing_pos
                && let Some(slot) = self.controls.get_mut(pos)
            {
                *slot = ctrl;
            } else {
                self.controls.push(ctrl);
            }
        }
    }

    /// Sets a named `<control>` option (`option=value`), validates choices, and re-evaluates all
    /// dependent `<condition>` elements and bound `<setting control="...">` entries.
    ///
    /// Returns a list of `(event_name, setting_name, old_value, new_value)` modifications.
    ///
    /// # Errors
    /// Returns [`Error::InvalidJfc`] if the option does not exist or `value` is not a valid choice.
    pub fn set_option(
        &mut self,
        option_name: &str,
        raw_value: &str,
    ) -> Result<Vec<(String, String, String, String)>> {
        let mut found = false;
        for ctrl in &mut self.controls {
            match ctrl {
                ControlElement::Selection {
                    name,
                    selected,
                    options,
                    ..
                } if name == option_name => {
                    if !options.iter().any(|o| o.name == raw_value) {
                        let valid: Vec<&str> = options.iter().map(|o| o.name.as_str()).collect();
                        return Err(Error::InvalidJfc(format!(
                            "invalid value '{raw_value}' for option '{option_name}'; valid values: {}",
                            valid.join(", ")
                        )));
                    }
                    *selected = raw_value.to_string();
                    found = true;
                    break;
                }
                ControlElement::Flag { name, value, .. } if name == option_name => {
                    *value = match raw_value {
                        "true" => true,
                        "false" => false,
                        _ => {
                            return Err(Error::InvalidJfc(format!(
                                "invalid boolean value '{raw_value}' for flag '{option_name}' (expected true or false)"
                            )));
                        }
                    };
                    found = true;
                    break;
                }
                ControlElement::Text {
                    name,
                    content_type,
                    value,
                    ..
                } if name == option_name => {
                    *value = if content_type.as_deref() == Some("timespan") {
                        normalize_timespan(raw_value)
                    } else {
                        raw_value.to_string()
                    };
                    found = true;
                    break;
                }
                _ => {}
            }
        }

        if !found {
            return Err(Error::InvalidJfc(format!(
                "unknown configuration option '{option_name}'"
            )));
        }

        Ok(self.apply_controls())
    }

    /// Sets or adds an event setting (`[+]<event>#<setting>=<value>`).
    ///
    /// When `allow_add` is `false` (no leading `+`), modifying an unknown event or unknown setting
    /// returns [`Error::InvalidJfc`]. Returns `(event_name, setting_name, old_value, new_value)`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidJfc`] if `allow_add` is `false` and the event or setting does not exist.
    pub fn set_event_setting(
        &mut self,
        event_name: &str,
        setting_name: &str,
        raw_value: &str,
        allow_add: bool,
    ) -> Result<(String, String, Option<String>, String)> {
        let normalized = if matches!(setting_name, "threshold" | "period" | "cutoff") {
            normalize_timespan(raw_value)
        } else {
            raw_value.to_string()
        };

        // Allow matching by simple name if exact qualified name is not found.
        let resolved_name = if self.events.contains_key(event_name) {
            event_name.to_string()
        } else if let Some(found) = self.events.keys().find(|k| {
            k.rsplit_once('.')
                .is_some_and(|(_, simple)| simple == event_name)
        }) {
            found.clone()
        } else if allow_add {
            event_name.to_string()
        } else {
            return Err(Error::InvalidJfc(format!(
                "event '{event_name}' does not exist in configuration (prefix with '+' to add it)"
            )));
        };

        let event = self
            .events
            .entry(resolved_name.clone())
            .or_insert_with(|| EventConfig {
                name: resolved_name.clone(),
                settings: IndexMap::new(),
            });

        if !allow_add && !event.settings.contains_key(setting_name) {
            return Err(Error::InvalidJfc(format!(
                "setting '{setting_name}' does not exist on event '{resolved_name}' (prefix with '+' to add it)"
            )));
        }

        let old = event.settings.get(setting_name).map(|s| s.value.clone());
        event.settings.insert(
            setting_name.to_string(),
            SettingValue {
                value: normalized.clone(),
                control: None,
            },
        );
        Ok((resolved_name, setting_name.to_string(), old, normalized))
    }

    /// Evaluates all `<control>` elements and updates every `<setting control="...">` accordingly.
    ///
    /// Returns a list of `(event_name, setting_name, old_value, new_value)` changes.
    pub fn apply_controls(&mut self) -> Vec<(String, String, String, String)> {
        let mut resolved = HashMap::new();
        let mut visiting = HashSet::new();
        let mut changes = Vec::new();
        for ev in self.events.values_mut() {
            for (sname, sval) in &mut ev.settings {
                if let Some(ctrl_ref) = &sval.control
                    && let Some(new_val) =
                        resolve_control(ctrl_ref, &self.controls, &mut visiting, &mut resolved)
                    && new_val != sval.value
                {
                    changes.push((
                        ev.name.clone(),
                        sname.clone(),
                        sval.value.clone(),
                        new_val.clone(),
                    ));
                    sval.value = new_val;
                }
            }
        }
        changes
    }

    /// Serializes this configuration to a formatted JFR 2.0 `.jfc` XML document.
    #[must_use]
    pub fn to_xml(&self) -> String {
        let mut out = String::new();
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        out.push_str("<!--\n");
        out.push_str("  Generated by Ristretto jfr configure\n");
        out.push_str("-->\n");
        let _ = write!(
            out,
            "<configuration version=\"{}\" label=\"{}\"",
            escape(&self.version),
            escape(&self.label)
        );
        if let Some(desc) = &self.description {
            let _ = write!(out, " description=\"{}\"", escape(desc));
        }
        if let Some(prov) = &self.provider {
            let _ = write!(out, " provider=\"{}\"", escape(prov));
        }
        out.push_str(">\n\n");

        for ev in self.events.values() {
            let _ = writeln!(out, "  <event name=\"{}\">", escape(&ev.name));
            for (sname, sval) in &ev.settings {
                if let Some(ctrl) = &sval.control {
                    let _ = writeln!(
                        out,
                        "    <setting name=\"{}\" control=\"{}\">{}</setting>",
                        escape(sname),
                        escape(ctrl),
                        escape(&sval.value)
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "    <setting name=\"{}\">{}</setting>",
                        escape(sname),
                        escape(&sval.value)
                    );
                }
            }
            out.push_str("  </event>\n\n");
        }

        if !self.controls.is_empty() {
            out.push_str("  <control>\n");
            for ctrl in &self.controls {
                write_control_xml(ctrl, &mut out);
            }
            out.push_str("  </control>\n\n");
        }

        out.push_str("</configuration>\n");
        out
    }

    /// Writes this `.jfc` configuration to `path`.
    ///
    /// # Errors
    /// Returns an I/O error if the file cannot be created or written.
    pub fn write_to_file(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.to_xml())?;
        Ok(())
    }
}

/// Normalizes timespan strings where whitespace between number and unit is omitted
/// (e.g., `"20ms"` -> `"20 ms"`, `"1s"` -> `"1 s"`).
#[must_use]
pub fn normalize_timespan(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains(' ') {
        return trimmed.to_string();
    }
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    if split == 0 || split == trimmed.len() {
        return trimmed.to_string();
    }
    let (num, unit) = trimmed.split_at(split);
    if matches!(unit, "ns" | "us" | "ms" | "s" | "m" | "h" | "d") {
        format!("{num} {unit}")
    } else {
        trimmed.to_string()
    }
}

/// Returns the built-in `default.jfc` (Continuous, low-overhead) configuration.
#[must_use]
pub fn built_in_default_jfc() -> Configuration {
    Configuration::parse_xml(DEFAULT_JFC_XML).unwrap_or_else(|_| Configuration::empty())
}

/// Returns the built-in `profile.jfc` (Profiling, higher-detail) configuration.
#[must_use]
pub fn built_in_profile_jfc() -> Configuration {
    let mut cfg = built_in_default_jfc();
    cfg.label = "Profiling".to_string();
    cfg.description =
        Some("Configuration with higher detail suitable for profiling applications.".to_string());
    let _ = cfg.set_option("gc", "detailed");
    let _ = cfg.set_option("allocation-profiling", "medium");
    let _ = cfg.set_option("compiler", "detailed");
    let _ = cfg.set_option("method-profiling", "high");
    let _ = cfg.set_option("exceptions", "all");
    let _ = cfg.set_option("locking-threshold", "10 ms");
    cfg
}

// JFC settings use the first producer with a value. Conditions may depend on
// controls declared later and on the results of other conditions.
fn resolve_control(
    name: &str,
    controls: &[ControlElement],
    visiting: &mut HashSet<String>,
    resolved: &mut HashMap<String, Option<String>>,
) -> Option<String> {
    if let Some(value) = resolved.get(name) {
        return value.clone();
    }
    if !visiting.insert(name.to_string()) {
        return None;
    }
    let value = controls
        .iter()
        .filter(|ctrl| control_name(ctrl) == name)
        .find_map(|ctrl| match ctrl {
            ControlElement::Selection {
                selected, options, ..
            } => options
                .iter()
                .find(|option| option.name == *selected)
                .or_else(|| options.first())
                .map(|option| option.value.clone()),
            ControlElement::Flag { value, .. } => Some(value.to_string()),
            ControlElement::Text { value, .. } => Some(value.clone()),
            ControlElement::Condition {
                true_value,
                false_value,
                expr,
                ..
            } => {
                let matched = expr.as_ref()?.evaluate_with(&mut |dependency| {
                    resolve_control(dependency, controls, visiting, resolved)
                })?;
                if matched {
                    true_value.clone()
                } else {
                    false_value.clone()
                }
            }
        });
    visiting.remove(name);
    resolved.insert(name.to_string(), value.clone());
    value
}

pub(crate) fn control_name(ctrl: &ControlElement) -> &str {
    match ctrl {
        ControlElement::Selection { name, .. }
        | ControlElement::Flag { name, .. }
        | ControlElement::Text { name, .. }
        | ControlElement::Condition { name, .. } => name.as_str(),
    }
}

fn is_condition(ctrl: &ControlElement) -> bool {
    matches!(ctrl, ControlElement::Condition { .. })
}

fn tag_name(e: &BytesStart<'_>) -> String {
    e.name().as_ref().to_string()
}

fn get_attr(e: &BytesStart<'_>, attr_name: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == attr_name {
            return attr
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(Into::into);
        }
    }
    None
}

fn parse_configuration_attrs(e: &BytesStart<'_>, config: &mut Configuration) {
    if let Some(v) = get_attr(e, "version") {
        config.version = v;
    }
    if let Some(l) = get_attr(e, "label") {
        config.label = l;
    }
    config.description = get_attr(e, "description");
    config.provider = get_attr(e, "provider");
}

fn parse_event_block(reader: &mut Reader<&[u8]>, start: &BytesStart<'_>) -> Result<EventConfig> {
    let name = get_attr(start, "name")
        .ok_or_else(|| Error::InvalidJfc("<event> missing name attribute".to_string()))?;
    let mut settings = IndexMap::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(e)) if tag_name(&e) == "setting" => {
                let sname = get_attr(&e, "name").ok_or_else(|| {
                    Error::InvalidJfc(format!("<setting> in event '{name}' missing name"))
                })?;
                let ctrl = get_attr(&e, "control");
                let value = read_simple_text(reader, "setting")?;
                settings.insert(
                    sname,
                    SettingValue {
                        value,
                        control: ctrl,
                    },
                );
            }
            Ok(XmlEvent::Empty(e)) if tag_name(&e) == "setting" => {
                if let Some(sname) = get_attr(&e, "name") {
                    settings.insert(
                        sname,
                        SettingValue {
                            value: String::new(),
                            control: get_attr(&e, "control"),
                        },
                    );
                }
            }
            Ok(XmlEvent::End(e)) if e.name().as_ref() == "event" => break,
            Ok(XmlEvent::Eof) => break,
            Err(err) => return Err(Error::InvalidJfc(format!("XML error in <event>: {err}"))),
            _ => {}
        }
        buf.clear();
    }

    Ok(EventConfig { name, settings })
}

fn parse_control_block(
    reader: &mut Reader<&[u8]>,
    controls: &mut Vec<ControlElement>,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(e)) => match tag_name(&e).as_str() {
                "selection" => controls.push(parse_selection_block(reader, &e)?),
                "flag" => controls.push(parse_flag_block(reader, &e)?),
                "text" => controls.push(parse_text_block(reader, &e)?),
                "condition" => controls.push(parse_condition_block(reader, &e)?),
                _ => {}
            },
            Ok(XmlEvent::Empty(e)) => match tag_name(&e).as_str() {
                "flag" => {
                    if let Some(name) = get_attr(&e, "name") {
                        controls.push(ControlElement::Flag {
                            label: get_attr(&e, "label").unwrap_or_else(|| name.clone()),
                            name,
                            value: false,
                        });
                    }
                }
                "text" => {
                    if let Some(name) = get_attr(&e, "name") {
                        controls.push(ControlElement::Text {
                            label: get_attr(&e, "label").unwrap_or_else(|| name.clone()),
                            name,
                            content_type: get_attr(&e, "contentType"),
                            minimum: get_attr(&e, "minimum"),
                            description: get_attr(&e, "description"),
                            value: String::new(),
                        });
                    }
                }
                _ => {}
            },
            Ok(XmlEvent::End(e)) if e.name().as_ref() == "control" => break,
            Ok(XmlEvent::Eof) => break,
            Err(err) => return Err(Error::InvalidJfc(format!("XML error in <control>: {err}"))),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_selection_block(
    reader: &mut Reader<&[u8]>,
    start: &BytesStart<'_>,
) -> Result<ControlElement> {
    let name = get_attr(start, "name")
        .ok_or_else(|| Error::InvalidJfc("<selection> missing name".to_string()))?;
    let selected = get_attr(start, "default").unwrap_or_default();
    let label = get_attr(start, "label").unwrap_or_else(|| name.clone());
    let mut options = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(e)) if tag_name(&e) == "option" => {
                let oname = get_attr(&e, "name").unwrap_or_default();
                let olabel = get_attr(&e, "label").unwrap_or_else(|| oname.clone());
                options.push(SelectionOption {
                    name: oname,
                    label: olabel,
                    value: read_simple_text(reader, "option")?,
                });
            }
            Ok(XmlEvent::Empty(e)) if tag_name(&e) == "option" => {
                let oname = get_attr(&e, "name").unwrap_or_default();
                let olabel = get_attr(&e, "label").unwrap_or_else(|| oname.clone());
                options.push(SelectionOption {
                    name: oname,
                    label: olabel,
                    value: String::new(),
                });
            }
            Ok(XmlEvent::End(e)) if e.name().as_ref() == "selection" => break,
            Ok(XmlEvent::Eof) => break,
            Err(err) => {
                return Err(Error::InvalidJfc(format!(
                    "XML error in <selection>: {err}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }

    Ok(ControlElement::Selection {
        name,
        selected,
        label,
        options,
    })
}

fn parse_flag_block(reader: &mut Reader<&[u8]>, start: &BytesStart<'_>) -> Result<ControlElement> {
    let name = get_attr(start, "name")
        .ok_or_else(|| Error::InvalidJfc("<flag> missing name".to_string()))?;
    let label = get_attr(start, "label").unwrap_or_else(|| name.clone());
    let text = read_simple_text(reader, "flag")?;
    Ok(ControlElement::Flag {
        name,
        label,
        value: text.trim() == "true",
    })
}

fn parse_text_block(reader: &mut Reader<&[u8]>, start: &BytesStart<'_>) -> Result<ControlElement> {
    let name = get_attr(start, "name")
        .ok_or_else(|| Error::InvalidJfc("<text> missing name".to_string()))?;
    let label = get_attr(start, "label").unwrap_or_else(|| name.clone());
    let content_type = get_attr(start, "contentType");
    let minimum = get_attr(start, "minimum");
    let description = get_attr(start, "description");
    let value = read_simple_text(reader, "text")?;
    Ok(ControlElement::Text {
        name,
        label,
        content_type,
        minimum,
        description,
        value,
    })
}

fn read_simple_text(reader: &mut Reader<&[u8]>, end_tag: &str) -> Result<String> {
    let mut text = String::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Text(t)) => text.push_str(&t.xml_content(XmlVersion::Implicit1_0)),
            Ok(XmlEvent::CData(t)) => text.push_str(&t.xml_content(XmlVersion::Implicit1_0)),
            Ok(XmlEvent::GeneralRef(r)) => {
                if let Some(value) = r
                    .resolve_char_ref()
                    .map_err(|e| Error::InvalidJfc(e.to_string()))?
                {
                    text.push(value);
                } else {
                    let name = r.as_ref();
                    let value = resolve_xml_entity(name).ok_or_else(|| {
                        Error::InvalidJfc(format!("unknown entity '&{name};' in <{end_tag}>"))
                    })?;
                    text.push_str(value);
                }
            }
            Ok(XmlEvent::End(e)) if e.name().as_ref() == end_tag => break,
            Ok(XmlEvent::Eof) => return Err(Error::InvalidJfc(format!("unclosed <{end_tag}>"))),
            Err(err) => {
                return Err(Error::InvalidJfc(format!(
                    "XML error in <{end_tag}>: {err}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(text)
}

fn parse_condition_block(
    reader: &mut Reader<&[u8]>,
    start: &BytesStart<'_>,
) -> Result<ControlElement> {
    let name = get_attr(start, "name")
        .ok_or_else(|| Error::InvalidJfc("<condition> missing name".to_string()))?;
    let true_value = get_attr(start, "true");
    let false_value = get_attr(start, "false");
    let children = parse_expr_children(reader, "condition", 0)?;
    let expr = match children.len() {
        0 => None,
        1 => children.into_iter().next(),
        _ => Some(ConditionExpr::And(children)),
    };
    Ok(ControlElement::Condition {
        name,
        true_value,
        false_value,
        expr,
    })
}

fn parse_expr_children(
    reader: &mut Reader<&[u8]>,
    end_tag: &str,
    depth: usize,
) -> Result<Vec<ConditionExpr>> {
    if depth >= MAX_CONDITION_DEPTH {
        return Err(Error::InvalidJfc(
            "condition expression nesting exceeds limit".to_string(),
        ));
    }
    let mut items = Vec::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Empty(e)) if tag_name(&e) == "test" => {
                items.push(ConditionExpr::Test {
                    name: get_attr(&e, "name").unwrap_or_default(),
                    operator: get_attr(&e, "operator").unwrap_or_else(|| "equal".to_string()),
                    value: get_attr(&e, "value").unwrap_or_default(),
                });
            }
            Ok(XmlEvent::Start(e)) => match tag_name(&e).as_str() {
                "test" => {
                    let expr = ConditionExpr::Test {
                        name: get_attr(&e, "name").unwrap_or_default(),
                        operator: get_attr(&e, "operator").unwrap_or_else(|| "equal".to_string()),
                        value: get_attr(&e, "value").unwrap_or_default(),
                    };
                    let _ = read_simple_text(reader, "test")?;
                    items.push(expr);
                }
                "and" => items.push(ConditionExpr::And(parse_expr_children(
                    reader,
                    "and",
                    depth + 1,
                )?)),
                "or" => items.push(ConditionExpr::Or(parse_expr_children(
                    reader,
                    "or",
                    depth + 1,
                )?)),
                "not" => {
                    let sub = parse_expr_children(reader, "not", depth + 1)?;
                    if let Some(first) = sub.into_iter().next() {
                        items.push(ConditionExpr::Not(Box::new(first)));
                    }
                }
                _ => {}
            },
            Ok(XmlEvent::End(e)) if e.name().as_ref() == end_tag => break,
            Ok(XmlEvent::Eof) => break,
            Err(err) => {
                return Err(Error::InvalidJfc(format!(
                    "XML error in <{end_tag}>: {err}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(items)
}

fn write_control_xml(ctrl: &ControlElement, out: &mut String) {
    match ctrl {
        ControlElement::Selection {
            name,
            selected,
            label,
            options,
        } => {
            let _ = writeln!(
                out,
                "    <selection name=\"{}\" default=\"{}\" label=\"{}\">",
                escape(name),
                escape(selected),
                escape(label)
            );
            for opt in options {
                let _ = writeln!(
                    out,
                    "      <option label=\"{}\" name=\"{}\">{}</option>",
                    escape(&opt.label),
                    escape(&opt.name),
                    escape(&opt.value)
                );
            }
            out.push_str("    </selection>\n\n");
        }
        ControlElement::Flag { name, label, value } => {
            let _ = writeln!(
                out,
                "    <flag name=\"{}\" label=\"{}\">{value}</flag>\n",
                escape(name),
                escape(label)
            );
        }
        ControlElement::Text {
            name,
            label,
            content_type,
            minimum,
            description,
            value,
        } => {
            let _ = write!(
                out,
                "    <text name=\"{}\" label=\"{}\"",
                escape(name),
                escape(label)
            );
            if let Some(ct) = content_type {
                let _ = write!(out, " contentType=\"{}\"", escape(ct));
            }
            if let Some(min) = minimum {
                let _ = write!(out, " minimum=\"{}\"", escape(min));
            }
            if let Some(desc) = description {
                let _ = write!(out, " description=\"{}\"", escape(desc));
            }
            let _ = writeln!(out, ">{}</text>\n", escape(value));
        }
        ControlElement::Condition {
            name,
            true_value,
            false_value,
            expr,
        } => {
            let _ = write!(out, "    <condition name=\"{}\"", escape(name));
            if let Some(tv) = true_value {
                let _ = write!(out, " true=\"{}\"", escape(tv));
            }
            if let Some(fv) = false_value {
                let _ = write!(out, " false=\"{}\"", escape(fv));
            }
            out.push_str(">\n");
            if let Some(e) = expr {
                write_expr_xml(e, 3, out);
            }
            out.push_str("    </condition>\n\n");
        }
    }
}

fn write_expr_xml(expr: &ConditionExpr, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match expr {
        ConditionExpr::Test {
            name,
            operator,
            value,
        } => {
            let _ = writeln!(
                out,
                "{pad}<test name=\"{}\" operator=\"{}\" value=\"{}\"/>",
                escape(name),
                escape(operator),
                escape(value)
            );
        }
        ConditionExpr::And(children) => {
            let _ = writeln!(out, "{pad}<and>");
            for c in children {
                write_expr_xml(c, indent + 1, out);
            }
            let _ = writeln!(out, "{pad}</and>");
        }
        ConditionExpr::Or(children) => {
            let _ = writeln!(out, "{pad}<or>");
            for c in children {
                write_expr_xml(c, indent + 1, out);
            }
            let _ = writeln!(out, "{pad}</or>");
        }
        ConditionExpr::Not(inner) => {
            let _ = writeln!(out, "{pad}<not>");
            write_expr_xml(inner, indent + 1, out);
            let _ = writeln!(out, "{pad}</not>");
        }
    }
}

/// Built-in default JFR 2.0 configuration covering core JVM, GC, compiler, threading,
/// allocation, profiling, I/O, and exception events with standard `<control>` options.
const DEFAULT_JFC_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<configuration version="2.0" label="Continuous" description="Low overhead configuration safe for continuous use in production environments." provider="Ristretto">

  <event name="jdk.ThreadStart">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
  </event>

  <event name="jdk.ThreadEnd">
    <setting name="enabled">true</setting>
  </event>

  <event name="jdk.ThreadSleep">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold" control="locking-threshold">20 ms</setting>
  </event>

  <event name="jdk.ThreadPark">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold" control="locking-threshold">20 ms</setting>
  </event>

  <event name="jdk.JavaMonitorEnter">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold" control="locking-threshold">20 ms</setting>
  </event>

  <event name="jdk.JavaMonitorWait">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold" control="locking-threshold">20 ms</setting>
  </event>

  <event name="jdk.ClassLoad">
    <setting name="enabled" control="class-loading">false</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold">0 ms</setting>
  </event>

  <event name="jdk.ClassUnload">
    <setting name="enabled" control="class-loading">false</setting>
  </event>

  <event name="jdk.ExecutionSample">
    <setting name="enabled" control="method-sampling-enabled">true</setting>
    <setting name="period" control="method-sampling-java-interval">20 ms</setting>
  </event>

  <event name="jdk.NativeMethodSample">
    <setting name="enabled" control="method-sampling-enabled">true</setting>
    <setting name="period" control="method-sampling-native-interval">20 ms</setting>
  </event>

  <event name="jdk.ThreadDump">
    <setting name="enabled" control="thread-dump-enabled">true</setting>
    <setting name="period" control="thread-dump">everyChunk</setting>
  </event>

  <event name="jdk.GarbageCollection">
    <setting name="enabled" control="gc-enabled-normal">true</setting>
    <setting name="threshold">0 ms</setting>
  </event>

  <event name="jdk.GCPhasePause">
    <setting name="enabled" control="gc-enabled-normal">true</setting>
    <setting name="threshold">0 ms</setting>
  </event>

  <event name="jdk.GCPhaseParallel">
    <setting name="enabled" control="gc-enabled-high">false</setting>
    <setting name="threshold">0 ms</setting>
  </event>

  <event name="jdk.GCReferenceStatistics">
    <setting name="enabled" control="gc-enabled-normal">true</setting>
  </event>

  <event name="jdk.ObjectCount">
    <setting name="enabled" control="gc-enabled-all">false</setting>
    <setting name="period">everyChunk</setting>
  </event>

  <event name="jdk.ObjectAllocationSample">
    <setting name="enabled" control="allocation-profiling-enabled">true</setting>
    <setting name="throttle" control="allocation-profiling-throttle">150/s</setting>
  </event>

  <event name="jdk.ObjectAllocationInNewTLAB">
    <setting name="enabled" control="allocation-profiling-tlab">false</setting>
    <setting name="stackTrace">true</setting>
  </event>

  <event name="jdk.ObjectAllocationOutsideTLAB">
    <setting name="enabled" control="allocation-profiling-tlab">false</setting>
    <setting name="stackTrace">true</setting>
  </event>

  <event name="jdk.OldObjectSample">
    <setting name="enabled" control="old-objects-enabled">true</setting>
    <setting name="stackTrace" control="old-objects-stack-trace">false</setting>
    <setting name="cutoff" control="old-objects-cutoff">0 ns</setting>
  </event>

  <event name="jdk.Compilation">
    <setting name="enabled" control="compiler-enabled">true</setting>
    <setting name="threshold" control="compiler-compilation-threshold">1000 ms</setting>
  </event>

  <event name="jdk.CompilerPhase">
    <setting name="enabled" control="compiler-enabled-detailed">false</setting>
    <setting name="threshold">60 s</setting>
  </event>

  <event name="jdk.CompilerInlining">
    <setting name="enabled" control="compiler-enabled-all">false</setting>
  </event>

  <event name="jdk.JavaExceptionThrow">
    <setting name="enabled" control="exceptions-enabled">false</setting>
    <setting name="stackTrace">true</setting>
  </event>

  <event name="jdk.JavaErrorThrow">
    <setting name="enabled" control="errors-enabled">true</setting>
    <setting name="stackTrace">true</setting>
  </event>

  <event name="jdk.FileRead">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold">20 ms</setting>
  </event>

  <event name="jdk.FileWrite">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold">20 ms</setting>
  </event>

  <event name="jdk.SocketRead">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold">20 ms</setting>
  </event>

  <event name="jdk.SocketWrite">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold">20 ms</setting>
  </event>

  <event name="jdk.MethodTiming">
    <setting name="enabled">true</setting>
    <setting name="filter" control="method-timing"></setting>
  </event>

  <event name="jdk.MethodTrace">
    <setting name="enabled">true</setting>
    <setting name="stackTrace">true</setting>
    <setting name="threshold">0 ns</setting>
    <setting name="filter" control="method-trace"></setting>
  </event>

  <event name="jdk.JVMInformation">
    <setting name="enabled">true</setting>
    <setting name="period">beginChunk</setting>
  </event>

  <event name="jdk.OSInformation">
    <setting name="enabled">true</setting>
    <setting name="period">beginChunk</setting>
  </event>

  <event name="jdk.CPUInformation">
    <setting name="enabled">true</setting>
    <setting name="period">beginChunk</setting>
  </event>

  <event name="jdk.CPULoad">
    <setting name="enabled">true</setting>
    <setting name="period">1000 ms</setting>
  </event>

  <event name="jdk.InitialSystemProperty">
    <setting name="enabled">true</setting>
    <setting name="period">beginChunk</setting>
  </event>

  <event name="jdk.InitialEnvironmentVariable">
    <setting name="enabled">true</setting>
    <setting name="period">beginChunk</setting>
  </event>

  <control>
    <selection name="gc" default="normal" label="Garbage Collector">
      <option label="Off" name="off">off</option>
      <option label="Normal" name="normal">normal</option>
      <option label="Detailed" name="detailed">detailed</option>
      <option label="High" name="high">high</option>
      <option label="All" name="all">all</option>
    </selection>

    <condition name="gc-enabled-normal" true="false" false="true">
      <test name="gc" operator="equal" value="off"/>
    </condition>

    <condition name="gc-enabled-high" true="true" false="false">
      <or>
        <test name="gc" operator="equal" value="high"/>
        <test name="gc" operator="equal" value="all"/>
      </or>
    </condition>

    <condition name="gc-enabled-all" true="true" false="false">
      <test name="gc" operator="equal" value="all"/>
    </condition>

    <selection name="allocation-profiling" default="low" label="Allocation Profiling">
      <option label="Off" name="off">off</option>
      <option label="Low" name="low">150/s</option>
      <option label="Medium" name="medium">300/s</option>
      <option label="High" name="high">600/s</option>
      <option label="Maximum" name="maximum">maximum</option>
    </selection>

    <condition name="allocation-profiling-enabled" true="false" false="true">
      <test name="allocation-profiling" operator="equal" value="off"/>
    </condition>

    <condition name="allocation-profiling-throttle" true="150/s">
      <test name="allocation-profiling" operator="equal" value="low"/>
    </condition>

    <condition name="allocation-profiling-throttle" true="300/s">
      <test name="allocation-profiling" operator="equal" value="medium"/>
    </condition>

    <condition name="allocation-profiling-throttle" true="600/s">
      <test name="allocation-profiling" operator="equal" value="high"/>
    </condition>

    <condition name="allocation-profiling-tlab" true="true" false="false">
      <test name="allocation-profiling" operator="equal" value="maximum"/>
    </condition>

    <selection name="compiler" default="normal" label="Compiler">
      <option label="Off" name="off">off</option>
      <option label="Normal" name="normal">normal</option>
      <option label="Detailed" name="detailed">detailed</option>
      <option label="All" name="all">all</option>
    </selection>

    <condition name="compiler-enabled" true="false" false="true">
      <test name="compiler" operator="equal" value="off"/>
    </condition>

    <condition name="compiler-compilation-threshold" true="1000 ms" false="100 ms">
      <test name="compiler" operator="equal" value="normal"/>
    </condition>

    <condition name="compiler-enabled-detailed" true="true" false="false">
      <or>
        <test name="compiler" operator="equal" value="detailed"/>
        <test name="compiler" operator="equal" value="all"/>
      </or>
    </condition>

    <condition name="compiler-enabled-all" true="true" false="false">
      <test name="compiler" operator="equal" value="all"/>
    </condition>

    <selection name="method-profiling" default="normal" label="Method Profiling">
      <option label="Off" name="off">off</option>
      <option label="Normal" name="normal">normal</option>
      <option label="High" name="high">high</option>
      <option label="Maximum" name="max">max</option>
    </selection>

    <condition name="method-sampling-enabled" true="false" false="true">
      <test name="method-profiling" operator="equal" value="off"/>
    </condition>

    <condition name="method-sampling-java-interval" true="999 d">
      <test name="method-profiling" operator="equal" value="off"/>
    </condition>

    <condition name="method-sampling-java-interval" true="20 ms">
      <test name="method-profiling" operator="equal" value="normal"/>
    </condition>

    <condition name="method-sampling-java-interval" true="10 ms">
      <test name="method-profiling" operator="equal" value="high"/>
    </condition>

    <condition name="method-sampling-java-interval" true="1 ms">
      <test name="method-profiling" operator="equal" value="max"/>
    </condition>

    <condition name="method-sampling-native-interval" true="999 d" false="20 ms">
      <test name="method-profiling" operator="equal" value="off"/>
    </condition>

    <selection name="thread-dump" default="once" label="Thread Dump">
      <option label="Off" name="off">999 d</option>
      <option label="At least Once" name="once">everyChunk</option>
      <option label="Every 60 s" name="60s">60 s</option>
      <option label="Every 10 s" name="10s">10 s</option>
      <option label="Every 1 s" name="1s">1 s</option>
    </selection>

    <condition name="thread-dump-enabled" true="false" false="true">
      <test name="thread-dump" operator="equal" value="off"/>
    </condition>

    <selection name="exceptions" default="throttled" label="Exceptions">
      <option label="Off" name="off">off</option>
      <option label="Errors Only" name="throttled">throttled</option>
      <option label="All Exceptions, including Errors" name="all">all</option>
    </selection>

    <condition name="errors-enabled" true="false" false="true">
      <test name="exceptions" operator="equal" value="off"/>
    </condition>

    <condition name="exceptions-enabled" true="true" false="false">
      <test name="exceptions" operator="equal" value="all"/>
    </condition>

    <selection name="memory-leaks" default="types" label="Memory Leak Detection">
      <option label="Off" name="off">off</option>
      <option label="Object Types" name="types">types</option>
      <option label="Object Types + Allocation Stack Traces" name="stack-traces">stack-traces</option>
      <option label="Object Types + Allocation Stack Traces + Path to GC Root" name="gc-roots">gc-roots</option>
    </selection>

    <condition name="old-objects-enabled" true="false" false="true">
      <test name="memory-leaks" operator="equal" value="off"/>
    </condition>

    <condition name="old-objects-stack-trace" true="true" false="false">
      <or>
        <test name="memory-leaks" operator="equal" value="stack-traces"/>
        <test name="memory-leaks" operator="equal" value="gc-roots"/>
      </or>
    </condition>

    <condition name="old-objects-cutoff" true="1 h" false="0 ns">
      <test name="memory-leaks" operator="equal" value="gc-roots"/>
    </condition>

    <text name="locking-threshold" label="Locking Threshold" contentType="timespan" minimum="0 s">20 ms</text>

    <text name="method-timing" label="Method Timing Filter" contentType="method-filter"></text>

    <text name="method-trace" label="Method Trace Filter" contentType="method-filter"></text>

    <flag name="class-loading" label="Class Loading">false</flag>
  </control>

</configuration>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_jfc_round_trip_and_options() {
        let mut cfg = built_in_default_jfc();
        assert_eq!(cfg.version, "2.0");
        assert_eq!(
            cfg.events
                .get("jdk.ExecutionSample")
                .and_then(|e| e.settings.get("period"))
                .map(|s| s.value.as_str()),
            Some("20 ms")
        );

        let changes = cfg.set_option("method-profiling", "high");
        assert!(changes.is_ok());
        assert!(changes.is_ok_and(|c| !c.is_empty()));
        assert_eq!(
            cfg.events
                .get("jdk.ExecutionSample")
                .and_then(|e| e.settings.get("period"))
                .map(|s| s.value.as_str()),
            Some("10 ms")
        );

        assert!(cfg.set_option("gc", "all").is_ok());
        assert_eq!(
            cfg.events
                .get("jdk.ObjectCount")
                .and_then(|e| e.settings.get("enabled"))
                .map(|s| s.value.as_str()),
            Some("true")
        );

        assert!(cfg.set_option("locking-threshold", "1ms").is_ok());
        assert_eq!(
            cfg.events
                .get("jdk.JavaMonitorEnter")
                .and_then(|e| e.settings.get("threshold"))
                .map(|s| s.value.as_str()),
            Some("1 ms")
        );

        let xml = cfg.to_xml();
        let reparsed = Configuration::parse_xml(&xml);
        assert!(reparsed.is_ok());
        assert_eq!(
            reparsed
                .ok()
                .and_then(|c| c.events.get("jdk.JavaMonitorEnter").cloned())
                .and_then(|e| e.settings.get("threshold").cloned())
                .map(|s| s.value),
            Some("1 ms".to_string())
        );
    }

    #[test]
    fn test_event_setting_add_and_modify() {
        let mut cfg = Configuration::empty();
        assert!(
            cfg.set_event_setting("Hello", "enabled", "true", false)
                .is_err()
        );
        assert!(
            cfg.set_event_setting("Hello", "enabled", "true", true)
                .is_ok()
        );
        assert!(
            cfg.set_event_setting("Hello", "threshold", "5ms", true)
                .is_ok()
        );
        assert_eq!(
            cfg.events
                .get("Hello")
                .and_then(|e| e.settings.get("enabled"))
                .map(|s| s.value.as_str()),
            Some("true")
        );
        assert_eq!(
            cfg.events
                .get("Hello")
                .and_then(|e| e.settings.get("threshold"))
                .map(|s| s.value.as_str()),
            Some("5 ms")
        );
    }

    #[test]
    fn test_deeply_nested_condition_is_rejected() {
        let mut xml = String::from(
            "<configuration version=\"2.0\" label=\"Deep\"><control><condition name=\"c\" true=\"1\">",
        );
        for _ in 0..128 {
            xml.push_str("<not>");
        }
        xml.push_str("<test name=\"x\" operator=\"equal\" value=\"y\"/>");
        for _ in 0..128 {
            xml.push_str("</not>");
        }
        xml.push_str("</condition></control></configuration>");
        assert!(matches!(
            Configuration::parse_xml(&xml),
            Err(Error::InvalidJfc(_))
        ));
    }
}
