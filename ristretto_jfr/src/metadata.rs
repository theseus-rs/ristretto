//! JFR `MetadataDescriptor` (`typeId = 0`) parser, schema types, and Java-style formatter.

use crate::error::{Error, Result};
use crate::filter::EventFilter;
use crate::leb128::{BinaryReader, write_string, write_u32};
use indexmap::IndexMap;
use std::collections::HashMap;
use std::fmt::Write as _;

/// Maximum XML/element nesting depth accepted while parsing a metadata event.
const MAX_METADATA_DEPTH: usize = 64;

/// Semantic content type inferred from JFR field annotations (`@Timestamp`, `@Timespan`,
/// `@DataAmount`, `@Percentage`, `@Frequency`, `@MemoryAddress`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    /// `@Timestamp("TICKS")` — value in chunk clock ticks.
    TimestampTicks,
    /// `@Timestamp("MILLISECONDS_SINCE_EPOCH")` — epoch milliseconds.
    TimestampMillis,
    /// `@Timespan("TICKS")` — duration in chunk clock ticks.
    TimespanTicks,
    /// `@Timespan("NANOSECONDS")`.
    TimespanNanos,
    /// `@Timespan("MICROSECONDS")`.
    TimespanMicros,
    /// `@Timespan("MILLISECONDS")`.
    TimespanMillis,
    /// `@Timespan("SECONDS")`.
    TimespanSeconds,
    /// `@DataAmount("BYTES")`.
    DataAmountBytes,
    /// `@DataAmount("BITS")`.
    DataAmountBits,
    /// `@Percentage` — fractional ratio `0.0..=1.0` formatted as `0.00%..=100.00%`.
    Percentage,
    /// `@Frequency` — hertz (`Hz`).
    Frequency,
    /// `@MemoryAddress` — hexadecimal memory address.
    MemoryAddress,
}

/// Locale and timezone region metadata embedded in a JFR chunk's metadata event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Region {
    /// Locale identifier (e.g., `"en_US"`).
    pub locale: String,
    /// Raw GMT offset in milliseconds (e.g., `-25_200_000` for `-07:00`).
    pub gmt_offset_ms: i64,
    /// Daylight saving time offset in milliseconds.
    pub dst_ms: i64,
}

impl Region {
    /// Returns the total UTC offset in seconds (`(gmt_offset_ms + dst_ms) / 1000`).
    #[must_use]
    pub fn total_offset_seconds(&self) -> i32 {
        let secs = self.gmt_offset_ms.saturating_add(self.dst_ms) / 1000;
        i32::try_from(secs).unwrap_or(0)
    }
}

/// An annotation attached to a JFR type, field, or setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotation {
    /// Metadata type ID of the annotation class (e.g., `jdk.jfr.Label`).
    pub type_id: i64,
    /// Attribute key/value pairs (such as `value`, `value-0`, `value-1`, ...).
    pub values: IndexMap<String, String>,
}

impl Annotation {
    /// Returns the scalar `"value"` attribute, if present.
    #[must_use]
    pub fn value(&self) -> Option<&str> {
        self.values.get("value").map(String::as_str)
    }

    /// Returns array annotation values (`value-0`, `value-1`, ...) in ascending index order,
    /// falling back to scalar `"value"` if present.
    #[must_use]
    pub fn array_values(&self) -> Vec<String> {
        let mut indexed: Vec<(usize, String)> = Vec::new();
        for (k, v) in &self.values {
            if let Some(rest) = k.strip_prefix("value-")
                && let Ok(idx) = rest.parse::<usize>()
            {
                indexed.push((idx, v.clone()));
            }
        }
        if !indexed.is_empty() {
            indexed.sort_by_key(|(idx, _)| *idx);
            return indexed.into_iter().map(|(_, v)| v).collect();
        }
        if let Some(val) = self.values.get("value") {
            return vec![val.clone()];
        }
        Vec::new()
    }
}

/// Schema of a single field within a JFR struct or event type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDescriptor {
    /// Field identifier (e.g., `"startTime"`, `"eventThread"`).
    pub name: String,
    /// Metadata type ID of the field's element type.
    pub type_id: i64,
    /// Whether non-String values are encoded as constant-pool IDs.
    pub is_constant_pool: bool,
    /// Array dimensionality (`0` for scalar, `1` for `T[]`, etc.).
    pub dimension: u32,
    /// Annotations attached to this field.
    pub annotations: Vec<Annotation>,
}

impl FieldDescriptor {
    /// Returns the `@Label` annotation value for this field, if present.
    #[must_use]
    pub fn label<'a>(&'a self, metadata: &Metadata) -> Option<&'a str> {
        find_annotation_value(&self.annotations, metadata, "jdk.jfr.Label")
    }

    /// Returns the `@Description` annotation value for this field, if present.
    #[must_use]
    pub fn description<'a>(&'a self, metadata: &Metadata) -> Option<&'a str> {
        find_annotation_value(&self.annotations, metadata, "jdk.jfr.Description")
    }

    /// Returns `true` if this field carries the `@jdk.jfr.Unsigned` annotation.
    #[must_use]
    pub fn is_unsigned(&self, metadata: &Metadata) -> bool {
        has_annotation(&self.annotations, metadata, "jdk.jfr.Unsigned")
    }

    /// Returns the semantic [`ContentType`] derived from this field's annotations, if any.
    #[must_use]
    pub fn content_type(&self, metadata: &Metadata) -> Option<ContentType> {
        for ann in &self.annotations {
            let Some(name) = metadata.type_name(ann.type_id) else {
                continue;
            };
            match name {
                "jdk.jfr.Timestamp" => {
                    return match ann.value().unwrap_or("TICKS") {
                        "MILLISECONDS_SINCE_EPOCH" => Some(ContentType::TimestampMillis),
                        _ => Some(ContentType::TimestampTicks),
                    };
                }
                "jdk.jfr.Timespan" => {
                    return match ann.value().unwrap_or("TICKS") {
                        "NANOSECONDS" => Some(ContentType::TimespanNanos),
                        "MICROSECONDS" => Some(ContentType::TimespanMicros),
                        "MILLISECONDS" => Some(ContentType::TimespanMillis),
                        "SECONDS" => Some(ContentType::TimespanSeconds),
                        _ => Some(ContentType::TimespanTicks),
                    };
                }
                "jdk.jfr.DataAmount" => {
                    return match ann.value().unwrap_or("BYTES") {
                        "BITS" => Some(ContentType::DataAmountBits),
                        _ => Some(ContentType::DataAmountBytes),
                    };
                }
                "jdk.jfr.Percentage" => return Some(ContentType::Percentage),
                "jdk.jfr.Frequency" => return Some(ContentType::Frequency),
                "jdk.jfr.MemoryAddress" => return Some(ContentType::MemoryAddress),
                _ => {}
            }
        }
        None
    }
}

/// Schema of a configurable setting declared on a JFR event type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingDescriptor {
    /// Setting name (e.g., `"enabled"`, `"threshold"`, `"period"`, `"stackTrace"`).
    pub name: String,
    /// Metadata type ID of the setting control class.
    pub type_id: i64,
    /// Default value declared by the event class, if present.
    pub default_value: Option<String>,
    /// Annotations attached to this setting.
    pub annotations: Vec<Annotation>,
}

/// Schema of a JFR type (primitive, struct, annotation, setting, or event).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeDescriptor {
    /// Numeric type ID within this chunk.
    pub id: i64,
    /// Fully-qualified type name (e.g., `"jdk.JVMInformation"` or `"java.lang.Thread"`).
    pub name: String,
    /// Supertype name (e.g., `Some("jdk.jfr.Event")` for event classes).
    pub super_type: Option<String>,
    /// Whether this type is a simple single-field wrapper (such as `jdk.types.Symbol`).
    pub simple_type: bool,
    /// Ordered field definitions.
    pub fields: Vec<FieldDescriptor>,
    /// Configurable event settings.
    pub settings: Vec<SettingDescriptor>,
    /// Class-level annotations.
    pub annotations: Vec<Annotation>,
}

impl TypeDescriptor {
    /// Returns `true` if this descriptor represents a JFR event (`superType == "jdk.jfr.Event"`).
    #[must_use]
    pub fn is_event(&self) -> bool {
        self.super_type.as_deref() == Some("jdk.jfr.Event")
    }

    /// Returns the unqualified simple name (the segment after the final `.`).
    #[must_use]
    pub fn simple_name(&self) -> &str {
        self.name
            .rsplit_once('.')
            .map_or(self.name.as_str(), |(_, tail)| tail)
    }

    /// Returns the `@Label` annotation value, if present.
    #[must_use]
    pub fn label<'a>(&'a self, metadata: &Metadata) -> Option<&'a str> {
        find_annotation_value(&self.annotations, metadata, "jdk.jfr.Label")
    }

    /// Returns the `@Description` annotation value, if present.
    #[must_use]
    pub fn description<'a>(&'a self, metadata: &Metadata) -> Option<&'a str> {
        find_annotation_value(&self.annotations, metadata, "jdk.jfr.Description")
    }

    /// Returns the `@Category` path components for this type.
    #[must_use]
    pub fn categories(&self, metadata: &Metadata) -> Vec<String> {
        for ann in &self.annotations {
            if metadata.type_name(ann.type_id) == Some("jdk.jfr.Category") {
                return ann.array_values();
            }
        }
        Vec::new()
    }

    /// Looks up a field descriptor by name.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&FieldDescriptor> {
        self.fields.iter().find(|f| f.name == name)
    }
}

/// Parsed JFR chunk metadata containing all type descriptors and locale/region information.
#[derive(Clone, Debug, Default)]
pub struct Metadata {
    /// All types keyed by numeric type ID in declaration order.
    pub types_by_id: IndexMap<i64, TypeDescriptor>,
    /// Secondary lookup from fully-qualified type name to type ID.
    pub id_by_name: HashMap<String, i64>,
    /// Locale and UTC offset region metadata from the chunk.
    pub region: Region,
}

impl Metadata {
    /// Parses a binary `MetadataDescriptor` payload (starting at the string table count).
    ///
    /// # Errors
    /// Returns [`Error::InvalidMetadata`] or [`Error::UnexpectedEof`] if the payload is malformed.
    pub fn parse(bytes: &[u8], compressed: bool) -> Result<Self> {
        let mut reader = BinaryReader::new(bytes);
        let string_count = usize::try_from(reader.read_u32(compressed)?).map_err(|_| {
            Error::InvalidMetadata("metadata string count exceeds usize".to_string())
        })?;
        let mut pool = Vec::with_capacity(string_count.min(4096));
        for _ in 0..string_count {
            pool.push(reader.read_string(compressed)?.into_inline());
        }

        let mut metadata = Self::default();
        parse_element(&mut reader, &pool, compressed, &mut metadata, 0)?;
        Ok(metadata)
    }

    /// Serializes this metadata descriptor into JFR binary `MetadataDescriptor` payload bytes
    /// (string pool followed by the `<root>` element tree).
    #[must_use]
    pub fn to_binary(&self, compressed: bool) -> Vec<u8> {
        let mut pool_index: IndexMap<String, u32> = IndexMap::new();
        let mut intern = |s: &str| -> u32 {
            if let Some(&idx) = pool_index.get(s) {
                return idx;
            }
            let idx = u32::try_from(pool_index.len()).unwrap_or(u32::MAX);
            pool_index.insert(s.to_string(), idx);
            idx
        };

        // Pre-build element tree using interned string indices.
        let mut class_elems = Vec::with_capacity(self.types_by_id.len());
        for td in self.types_by_id.values() {
            let mut attrs = vec![
                (intern("id"), intern(&td.id.to_string())),
                (intern("name"), intern(&td.name)),
            ];
            if let Some(st) = &td.super_type {
                attrs.push((intern("superType"), intern(st)));
            }
            if td.simple_type {
                attrs.push((intern("simpleType"), intern("true")));
            }

            let mut children = Vec::new();
            for setting in &td.settings {
                let mut sattrs = vec![
                    (intern("name"), intern(&setting.name)),
                    (intern("class"), intern(&setting.type_id.to_string())),
                ];
                if let Some(dv) = &setting.default_value {
                    sattrs.push((intern("defaultValue"), intern(dv)));
                }
                let anns = encode_annotations(&setting.annotations, &mut intern);
                children.push(RawElem {
                    name: intern("setting"),
                    attrs: sattrs,
                    children: anns,
                });
            }
            for field in &td.fields {
                let mut fattrs = vec![
                    (intern("name"), intern(&field.name)),
                    (intern("class"), intern(&field.type_id.to_string())),
                ];
                if field.is_constant_pool {
                    fattrs.push((intern("constantPool"), intern("true")));
                }
                if field.dimension > 0 {
                    fattrs.push((intern("dimension"), intern(&field.dimension.to_string())));
                }
                let anns = encode_annotations(&field.annotations, &mut intern);
                children.push(RawElem {
                    name: intern("field"),
                    attrs: fattrs,
                    children: anns,
                });
            }
            children.extend(encode_annotations(&td.annotations, &mut intern));

            class_elems.push(RawElem {
                name: intern("class"),
                attrs,
                children,
            });
        }

        let region_elem = RawElem {
            name: intern("region"),
            attrs: vec![
                (intern("locale"), intern(&self.region.locale)),
                (
                    intern("gmtOffset"),
                    intern(&self.region.gmt_offset_ms.to_string()),
                ),
                (intern("dst"), intern(&self.region.dst_ms.to_string())),
            ],
            children: Vec::new(),
        };
        let meta_elem = RawElem {
            name: intern("metadata"),
            attrs: Vec::new(),
            children: class_elems,
        };
        let root_elem = RawElem {
            name: intern("root"),
            attrs: Vec::new(),
            children: vec![meta_elem, region_elem],
        };

        let mut out = Vec::new();
        write_u32(
            &mut out,
            u32::try_from(pool_index.len()).unwrap_or(u32::MAX),
            compressed,
        );
        for s in pool_index.keys() {
            write_string(&mut out, Some(s.as_str()), compressed);
        }
        write_raw_elem(&mut out, &root_elem, compressed);
        out
    }

    /// Adds or replaces a type descriptor in this metadata table.
    pub fn insert_type(&mut self, descriptor: TypeDescriptor) {
        self.id_by_name
            .insert(descriptor.name.clone(), descriptor.id);
        self.types_by_id.insert(descriptor.id, descriptor);
    }

    /// Looks up a type descriptor by numeric ID.
    #[must_use]
    pub fn get_by_id(&self, id: i64) -> Option<&TypeDescriptor> {
        self.types_by_id.get(&id)
    }

    /// Looks up a type descriptor by fully-qualified type name.
    #[must_use]
    pub fn get_by_name(&self, name: &str) -> Option<&TypeDescriptor> {
        let id = *self.id_by_name.get(name)?;
        self.types_by_id.get(&id)
    }

    /// Returns the fully-qualified name of type `id`, if known.
    #[must_use]
    pub fn type_name(&self, id: i64) -> Option<&str> {
        self.types_by_id.get(&id).map(|t| t.name.as_str())
    }

    /// Returns an iterator over all event type descriptors (`superType == "jdk.jfr.Event"`).
    pub fn event_types(&self) -> impl Iterator<Item = &TypeDescriptor> {
        self.types_by_id.values().filter(|t| t.is_event())
    }

    /// Returns a built-in default metadata schema covering standard JDK event types
    /// (used when `jfr metadata` is invoked without a recording file).
    #[must_use]
    pub fn built_in_default() -> Self {
        build_default_metadata()
    }
}

struct RawElem {
    name: u32,
    attrs: Vec<(u32, u32)>,
    children: Vec<Self>,
}

fn encode_annotations(
    annotations: &[Annotation],
    intern: &mut impl FnMut(&str) -> u32,
) -> Vec<RawElem> {
    annotations
        .iter()
        .map(|ann| {
            let mut attrs = vec![(intern("class"), intern(&ann.type_id.to_string()))];
            for (k, v) in &ann.values {
                attrs.push((intern(k), intern(v)));
            }
            RawElem {
                name: intern("annotation"),
                attrs,
                children: Vec::new(),
            }
        })
        .collect()
}

fn write_raw_elem(out: &mut Vec<u8>, elem: &RawElem, compressed: bool) {
    write_u32(out, elem.name, compressed);
    write_u32(
        out,
        u32::try_from(elem.attrs.len()).unwrap_or(u32::MAX),
        compressed,
    );
    for &(k, v) in &elem.attrs {
        write_u32(out, k, compressed);
        write_u32(out, v, compressed);
    }
    write_u32(
        out,
        u32::try_from(elem.children.len()).unwrap_or(u32::MAX),
        compressed,
    );
    for child in &elem.children {
        write_raw_elem(out, child, compressed);
    }
}

fn pool_str(pool: &[Option<String>], idx: u32) -> &str {
    usize::try_from(idx)
        .ok()
        .and_then(|i| pool.get(i))
        .and_then(Option::as_deref)
        .unwrap_or("")
}

fn parse_element(
    reader: &mut BinaryReader<'_>,
    pool: &[Option<String>],
    compressed: bool,
    metadata: &mut Metadata,
    depth: usize,
) -> Result<()> {
    if depth > MAX_METADATA_DEPTH {
        return Err(Error::InvalidMetadata(
            "metadata element nesting exceeds limit".to_string(),
        ));
    }

    let name_idx = reader.read_u32(compressed)?;
    let elem_name = pool_str(pool, name_idx);
    let attr_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);

    let mut id_attr: Option<i64> = None;
    let mut name_attr: Option<String> = None;
    let mut super_type_attr: Option<String> = None;
    let mut simple_type = false;

    for _ in 0..attr_count {
        let key_idx = reader.read_u32(compressed)?;
        let val_idx = reader.read_u32(compressed)?;
        let key = pool_str(pool, key_idx);
        let val = pool_str(pool, val_idx);
        match elem_name {
            "class" => match key {
                "id" => id_attr = val.parse::<i64>().ok(),
                "name" => name_attr = Some(val.to_string()),
                "superType" => super_type_attr = Some(val.to_string()),
                "simpleType" => simple_type = val == "true",
                _ => {}
            },
            "region" => match key {
                "locale" => metadata.region.locale = val.to_string(),
                "gmtOffset" => metadata.region.gmt_offset_ms = val.parse::<i64>().unwrap_or(0),
                "dst" => metadata.region.dst_ms = val.parse::<i64>().unwrap_or(0),
                _ => {}
            },
            _ => {}
        }
    }

    let child_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);
    if elem_name == "class" {
        let mut fields = Vec::new();
        let mut settings = Vec::new();
        let mut annotations = Vec::new();
        for _ in 0..child_count {
            parse_class_child(
                reader,
                pool,
                compressed,
                &mut fields,
                &mut settings,
                &mut annotations,
                depth + 1,
            )?;
        }
        if let (Some(id), Some(name)) = (id_attr, name_attr) {
            metadata.insert_type(TypeDescriptor {
                id,
                name,
                super_type: super_type_attr,
                simple_type,
                fields,
                settings,
                annotations,
            });
        }
    } else {
        for _ in 0..child_count {
            parse_element(reader, pool, compressed, metadata, depth + 1)?;
        }
    }
    Ok(())
}

fn parse_class_child(
    reader: &mut BinaryReader<'_>,
    pool: &[Option<String>],
    compressed: bool,
    fields: &mut Vec<FieldDescriptor>,
    settings: &mut Vec<SettingDescriptor>,
    annotations: &mut Vec<Annotation>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_METADATA_DEPTH {
        return Err(Error::InvalidMetadata(
            "metadata class child nesting exceeds limit".to_string(),
        ));
    }
    let name_idx = reader.read_u32(compressed)?;
    let elem_name = pool_str(pool, name_idx);
    let attr_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);

    let mut attrs: IndexMap<String, String> =
        IndexMap::with_capacity(attr_count.min(reader.remaining() / 2).min(4096));
    for _ in 0..attr_count {
        let key_idx = reader.read_u32(compressed)?;
        let val_idx = reader.read_u32(compressed)?;
        attrs.insert(
            pool_str(pool, key_idx).to_string(),
            pool_str(pool, val_idx).to_string(),
        );
    }

    let child_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);
    let mut child_annotations = Vec::new();
    for _ in 0..child_count {
        parse_annotation_child(reader, pool, compressed, &mut child_annotations, depth + 1)?;
    }

    match elem_name {
        "field" => {
            if let (Some(name), Some(type_id)) = (
                attrs.get("name").cloned(),
                attrs.get("class").and_then(|s| s.parse::<i64>().ok()),
            ) {
                let is_constant_pool = attrs.get("constantPool").is_some_and(|v| v == "true");
                let dimension = attrs
                    .get("dimension")
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(0);
                fields.push(FieldDescriptor {
                    name,
                    type_id,
                    is_constant_pool,
                    dimension,
                    annotations: child_annotations,
                });
            }
        }
        "setting" => {
            if let (Some(name), Some(type_id)) = (
                attrs.get("name").cloned(),
                attrs.get("class").and_then(|s| s.parse::<i64>().ok()),
            ) {
                settings.push(SettingDescriptor {
                    name,
                    type_id,
                    default_value: attrs.get("defaultValue").cloned(),
                    annotations: child_annotations,
                });
            }
        }
        "annotation" => {
            if let Some(type_id) = attrs
                .swap_remove("class")
                .and_then(|s| s.parse::<i64>().ok())
            {
                annotations.push(Annotation {
                    type_id,
                    values: attrs,
                });
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_annotation_child(
    reader: &mut BinaryReader<'_>,
    pool: &[Option<String>],
    compressed: bool,
    annotations: &mut Vec<Annotation>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_METADATA_DEPTH {
        return Err(Error::InvalidMetadata(
            "metadata annotation nesting exceeds limit".to_string(),
        ));
    }
    let name_idx = reader.read_u32(compressed)?;
    let elem_name = pool_str(pool, name_idx);
    let attr_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);

    let mut attrs: IndexMap<String, String> =
        IndexMap::with_capacity(attr_count.min(reader.remaining() / 2).min(4096));
    for _ in 0..attr_count {
        let key_idx = reader.read_u32(compressed)?;
        let val_idx = reader.read_u32(compressed)?;
        attrs.insert(
            pool_str(pool, key_idx).to_string(),
            pool_str(pool, val_idx).to_string(),
        );
    }

    let child_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);
    for _ in 0..child_count {
        skip_element(reader, compressed, depth + 1)?;
    }

    if elem_name == "annotation"
        && let Some(type_id) = attrs
            .swap_remove("class")
            .and_then(|s| s.parse::<i64>().ok())
    {
        annotations.push(Annotation {
            type_id,
            values: attrs,
        });
    }
    Ok(())
}

fn skip_element(reader: &mut BinaryReader<'_>, compressed: bool, depth: usize) -> Result<()> {
    if depth > MAX_METADATA_DEPTH {
        return Ok(());
    }
    let _name_idx = reader.read_u32(compressed)?;
    let attr_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);
    for _ in 0..attr_count {
        let _k = reader.read_u32(compressed)?;
        let _v = reader.read_u32(compressed)?;
    }
    let child_count = usize::try_from(reader.read_u32(compressed)?).unwrap_or(0);
    for _ in 0..child_count {
        skip_element(reader, compressed, depth + 1)?;
    }
    Ok(())
}

fn find_annotation_value<'a>(
    annotations: &'a [Annotation],
    metadata: &Metadata,
    annotation_name: &str,
) -> Option<&'a str> {
    annotations
        .iter()
        .find(|ann| metadata.type_name(ann.type_id) == Some(annotation_name))
        .and_then(Annotation::value)
}

fn has_annotation(annotations: &[Annotation], metadata: &Metadata, annotation_name: &str) -> bool {
    annotations
        .iter()
        .any(|ann| metadata.type_name(ann.type_id) == Some(annotation_name))
}

/// Formats matching event type descriptors from `metadata` in `OpenJDK` `jfr metadata` Java-like syntax.
#[must_use]
pub fn format_metadata(metadata: &Metadata, filter: &EventFilter) -> String {
    let mut events: Vec<&TypeDescriptor> = metadata
        .event_types()
        .filter(|td| filter.matches_type(td, metadata))
        .collect();
    events.sort_by(|a, b| a.name.cmp(&b.name));

    let mut out = String::new();
    for (idx, td) in events.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let has_name_ann = td
            .annotations
            .iter()
            .any(|a| metadata.type_name(a.type_id) == Some("jdk.jfr.Name"));
        if !has_name_ann {
            let _ = writeln!(out, "@Name(\"{}\")", escape_java_string(&td.name));
        }
        format_annotation_list(&mut out, &td.annotations, metadata, "");
        let _ = writeln!(out, "class {} extends jdk.jfr.Event {{", td.simple_name());
        for (fidx, field) in td.fields.iter().enumerate() {
            if fidx > 0 {
                out.push('\n');
            }
            format_annotation_list(&mut out, &field.annotations, metadata, "  ");
            let type_name = display_field_type(field, metadata);
            let _ = writeln!(out, "  {type_name} {};", field.name);
        }
        out.push_str("}\n");
    }
    out
}

fn format_annotation_list(
    out: &mut String,
    annotations: &[Annotation],
    metadata: &Metadata,
    indent: &str,
) {
    for ann in annotations {
        let Some(full_name) = metadata.type_name(ann.type_id) else {
            continue;
        };
        let simple = full_name
            .rsplit_once('.')
            .map_or(full_name, |(_, tail)| tail);
        let array_vals = ann.array_values();
        if ann.values.is_empty() {
            let _ = writeln!(out, "{indent}@{simple}");
        } else if array_vals.len() > 1 {
            let quoted: Vec<String> = array_vals
                .iter()
                .map(|v| format!("\"{}\"", escape_java_string(v)))
                .collect();
            let _ = writeln!(out, "{indent}@{simple}({{{}}})", quoted.join(", "));
        } else if let Some(single) = array_vals.first() {
            let _ = writeln!(out, "{indent}@{simple}(\"{}\")", escape_java_string(single));
        } else {
            let pairs: Vec<String> = ann
                .values
                .iter()
                .map(|(k, v)| format!("{k} = \"{}\"", escape_java_string(v)))
                .collect();
            let _ = writeln!(out, "{indent}@{simple}({})", pairs.join(", "));
        }
    }
}

fn display_field_type(field: &FieldDescriptor, metadata: &Metadata) -> String {
    let base = metadata
        .type_name(field.type_id)
        .map_or("Object", |name| match name {
            "java.lang.String" => "String",
            "java.lang.Thread" => "Thread",
            "java.lang.Class" => "Class",
            other => other.rsplit_once('.').map_or(other, |(_, tail)| tail),
        });
    let mut result = base.to_string();
    for _ in 0..field.dimension {
        result.push_str("[]");
    }
    result
}

fn escape_java_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Builds a concise, OpenJDK-compatible built-in metadata set covering core JDK event types
/// so `jfr metadata` works even without an input `.jfr` file.
#[expect(
    clippy::too_many_lines,
    reason = "declarative built-in JDK event schema table"
)]
fn build_default_metadata() -> Metadata {
    let mut m = Metadata::default();

    // Primitive & structural types
    let primitives = [
        (1, "byte", false),
        (2, "boolean", false),
        (3, "char", false),
        (4, "short", false),
        (5, "int", false),
        (6, "long", false),
        (7, "float", false),
        (8, "double", false),
        (9, "java.lang.String", false),
        (10, "java.lang.Thread", false),
        (11, "java.lang.Class", false),
        (12, "jdk.types.StackTrace", false),
        (13, "jdk.types.Method", false),
        (14, "jdk.types.Symbol", true),
        (15, "jdk.types.FrameType", true),
        (16, "jdk.types.FlagValueOrigin", true),
        (17, "jdk.types.GCName", true),
        (18, "jdk.types.GCCause", true),
    ];
    for (id, name, simple) in primitives {
        m.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: None,
            simple_type: simple,
            fields: Vec::new(),
            settings: Vec::new(),
            annotations: Vec::new(),
        });
    }

    // Standard annotations
    let annotations = [
        (50, "jdk.jfr.Name"),
        (51, "jdk.jfr.Label"),
        (52, "jdk.jfr.Description"),
        (53, "jdk.jfr.Category"),
        (54, "jdk.jfr.Timestamp"),
        (55, "jdk.jfr.Timespan"),
        (56, "jdk.jfr.DataAmount"),
        (57, "jdk.jfr.Percentage"),
        (58, "jdk.jfr.Frequency"),
        (59, "jdk.jfr.MemoryAddress"),
        (60, "jdk.jfr.Unsigned"),
    ];
    for (id, name) in annotations {
        m.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: Some("java.lang.annotation.Annotation".to_string()),
            simple_type: false,
            fields: Vec::new(),
            settings: Vec::new(),
            annotations: Vec::new(),
        });
    }

    let ann = |type_id: i64, val: &str| -> Annotation {
        let mut values = IndexMap::new();
        values.insert("value".to_string(), val.to_string());
        Annotation { type_id, values }
    };
    let cat_ann = |cats: &[&str]| -> Annotation {
        let mut values = IndexMap::new();
        for (i, c) in cats.iter().enumerate() {
            values.insert(format!("value-{i}"), (*c).to_string());
        }
        Annotation {
            type_id: 53,
            values,
        }
    };
    let fld = |name: &str, type_id: i64, cp: bool, label: &str, extra: Option<Annotation>| {
        let mut anns = vec![ann(51, label)];
        if let Some(a) = extra {
            anns.push(a);
        }
        FieldDescriptor {
            name: name.to_string(),
            type_id,
            is_constant_pool: cp,
            dimension: 0,
            annotations: anns,
        }
    };
    let start_time = || fld("startTime", 6, false, "Start Time", Some(ann(54, "TICKS")));
    let duration = || fld("duration", 6, false, "Duration", Some(ann(55, "TICKS")));
    let event_thread = || fld("eventThread", 10, true, "Event Thread", None);
    let stack_trace = || fld("stackTrace", 12, true, "Stack Trace", None);

    let mut next_id = 100i64;
    let mut add_event = |name: &str,
                         label: &str,
                         desc: Option<&str>,
                         cats: &[&str],
                         fields: Vec<FieldDescriptor>| {
        let id = next_id;
        next_id += 1;
        let mut anns = vec![ann(50, name), cat_ann(cats), ann(51, label)];
        if let Some(d) = desc {
            anns.push(ann(52, d));
        }
        m.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: Some("jdk.jfr.Event".to_string()),
            simple_type: false,
            fields,
            settings: Vec::new(),
            annotations: anns,
        });
    };

    add_event(
        "jdk.ActiveRecording",
        "Flight Recording",
        None,
        &["Flight Recorder"],
        vec![
            start_time(),
            fld("id", 6, false, "Id", None),
            fld("name", 9, false, "Name", None),
            fld("destination", 9, false, "Destination", None),
            fld("disk", 2, false, "To Disk", None),
            fld("maxAge", 6, false, "Max Age", Some(ann(55, "MILLISECONDS"))),
            fld(
                "flushInterval",
                6,
                false,
                "Flush Interval",
                Some(ann(55, "MILLISECONDS")),
            ),
            fld("maxSize", 6, false, "Max Size", Some(ann(56, "BYTES"))),
            fld(
                "recordingStart",
                6,
                false,
                "Start Time",
                Some(ann(54, "MILLISECONDS_SINCE_EPOCH")),
            ),
            fld(
                "recordingDuration",
                6,
                false,
                "Recording Duration",
                Some(ann(55, "MILLISECONDS")),
            ),
        ],
    );
    add_event(
        "jdk.ActiveSetting",
        "Recording Setting",
        None,
        &["Flight Recorder"],
        vec![
            start_time(),
            fld("id", 6, false, "Event Id", None),
            fld("name", 9, false, "Setting Name", None),
            fld("value", 9, false, "Setting Value", None),
        ],
    );
    add_event(
        "jdk.JVMInformation",
        "JVM Information",
        Some("Description of JVM and the Java application"),
        &["Java Virtual Machine"],
        vec![
            start_time(),
            fld("jvmName", 9, false, "JVM Name", None),
            fld("jvmVersion", 9, false, "JVM Version", None),
            fld("jvmArguments", 9, false, "JVM Command Line Arguments", None),
            fld("jvmFlags", 9, false, "JVM Settings File Arguments", None),
            fld(
                "javaArguments",
                9,
                false,
                "Java Application Arguments",
                None,
            ),
            fld(
                "jvmStartTime",
                6,
                false,
                "JVM Start Time",
                Some(ann(54, "MILLISECONDS_SINCE_EPOCH")),
            ),
            fld("pid", 6, false, "Process Identifier", None),
        ],
    );
    add_event(
        "jdk.OSInformation",
        "OS Information",
        None,
        &["Operating System"],
        vec![start_time(), fld("osVersion", 9, false, "OS Version", None)],
    );
    add_event(
        "jdk.CPUInformation",
        "CPU Information",
        None,
        &["Operating System", "Processor"],
        vec![
            start_time(),
            fld("cpu", 9, false, "Type", None),
            fld("description", 9, false, "Description", None),
            fld("sockets", 5, false, "Sockets", None),
            fld("cores", 5, false, "Cores", None),
            fld("hwThreads", 5, false, "Hardware Threads", None),
        ],
    );
    add_event(
        "jdk.CPULoad",
        "CPU Load",
        None,
        &["Operating System", "Processor"],
        vec![
            start_time(),
            fld("jvmUser", 7, false, "JVM User", Some(ann(57, ""))),
            fld("jvmSystem", 7, false, "JVM System", Some(ann(57, ""))),
            fld("machineTotal", 7, false, "Machine Total", Some(ann(57, ""))),
        ],
    );
    add_event(
        "jdk.InitialSystemProperty",
        "Initial System Property",
        None,
        &["Java Virtual Machine"],
        vec![
            start_time(),
            fld("key", 9, false, "Key", None),
            fld("value", 9, false, "Value", None),
        ],
    );
    add_event(
        "jdk.InitialEnvironmentVariable",
        "Initial Environment Variable",
        None,
        &["Operating System"],
        vec![
            start_time(),
            fld("key", 9, false, "Key", None),
            fld("value", 9, false, "Value", None),
        ],
    );
    add_event(
        "jdk.ThreadStart",
        "Java Thread Start",
        None,
        &["Java Application"],
        vec![
            start_time(),
            event_thread(),
            stack_trace(),
            fld("thread", 10, true, "New Java Thread", None),
            fld("parentThread", 10, true, "Parent Java Thread", None),
        ],
    );
    add_event(
        "jdk.ThreadEnd",
        "Java Thread End",
        None,
        &["Java Application"],
        vec![
            start_time(),
            event_thread(),
            fld("thread", 10, true, "Java Thread", None),
        ],
    );
    add_event(
        "jdk.ThreadSleep",
        "Java Thread Sleep",
        None,
        &["Java Application"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld(
                "time",
                6,
                false,
                "Sleep Time",
                Some(ann(55, "MILLISECONDS")),
            ),
        ],
    );
    add_event(
        "jdk.JavaMonitorEnter",
        "Java Monitor Blocked",
        None,
        &["Java Application"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld("monitorClass", 11, true, "Monitor Class", None),
            fld("previousOwner", 10, true, "Previous Monitor Owner", None),
            fld("address", 6, false, "Monitor Address", Some(ann(59, ""))),
        ],
    );
    add_event(
        "jdk.JavaMonitorWait",
        "Java Monitor Wait",
        None,
        &["Java Application"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld("monitorClass", 11, true, "Monitor Class", None),
            fld("notifier", 10, true, "Notifier Thread", None),
            fld(
                "timeout",
                6,
                false,
                "Timeout",
                Some(ann(55, "MILLISECONDS")),
            ),
            fld("timedOut", 2, false, "Timed Out", None),
            fld("address", 6, false, "Monitor Address", Some(ann(59, ""))),
        ],
    );
    add_event(
        "jdk.ExecutionSample",
        "Method Profiling Sample",
        None,
        &["Java Virtual Machine", "Profiling"],
        vec![
            start_time(),
            fld("sampledThread", 10, true, "Thread", None),
            stack_trace(),
            fld("state", 9, false, "Thread State", None),
        ],
    );
    add_event(
        "jdk.ObjectAllocationSample",
        "Object Allocation Sample",
        None,
        &["Java Application"],
        vec![
            start_time(),
            event_thread(),
            stack_trace(),
            fld("objectClass", 11, true, "Object Class", None),
            fld("weight", 6, false, "Sample Weight", Some(ann(56, "BYTES"))),
        ],
    );
    add_event(
        "jdk.ObjectAllocationInNewTLAB",
        "Allocation in new TLAB",
        None,
        &["Java Application"],
        vec![
            start_time(),
            event_thread(),
            stack_trace(),
            fld("objectClass", 11, true, "Object Class", None),
            fld(
                "allocationSize",
                6,
                false,
                "Allocation Size",
                Some(ann(56, "BYTES")),
            ),
            fld("tlabSize", 6, false, "TLAB Size", Some(ann(56, "BYTES"))),
        ],
    );
    add_event(
        "jdk.GarbageCollection",
        "Garbage Collection",
        None,
        &["Java Virtual Machine", "GC", "Collector"],
        vec![
            start_time(),
            duration(),
            fld("gcId", 5, false, "GC Identifier", None),
            fld("name", 17, true, "Name", None),
            fld("cause", 18, true, "Cause", None),
            fld(
                "sumOfPauses",
                6,
                false,
                "Sum of Pauses",
                Some(ann(55, "TICKS")),
            ),
            fld(
                "longestPause",
                6,
                false,
                "Longest Pause",
                Some(ann(55, "TICKS")),
            ),
        ],
    );
    add_event(
        "jdk.JavaExceptionThrow",
        "Java Exception",
        None,
        &["Java Application", "Statistics"],
        vec![
            start_time(),
            event_thread(),
            stack_trace(),
            fld("message", 9, false, "Message", None),
            fld("thrownClass", 11, true, "Class", None),
        ],
    );
    add_event(
        "jdk.FileRead",
        "File Read",
        None,
        &["Java Application"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld("path", 9, false, "Path", None),
            fld("bytesRead", 6, false, "Bytes Read", Some(ann(56, "BYTES"))),
            fld("endOfFile", 2, false, "End of File", None),
        ],
    );
    add_event(
        "jdk.FileWrite",
        "File Write",
        None,
        &["Java Application"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld("path", 9, false, "Path", None),
            fld(
                "bytesWritten",
                6,
                false,
                "Bytes Written",
                Some(ann(56, "BYTES")),
            ),
        ],
    );
    add_event(
        "jdk.SocketRead",
        "Socket Read",
        None,
        &["Java Application"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld("host", 9, false, "Remote Host", None),
            fld("address", 9, false, "Remote Address", None),
            fld("port", 5, false, "Remote Port", None),
            fld(
                "timeout",
                6,
                false,
                "Timeout Value",
                Some(ann(55, "MILLISECONDS")),
            ),
            fld("bytesRead", 6, false, "Bytes Read", Some(ann(56, "BYTES"))),
            fld("endOfStream", 2, false, "End of Stream", None),
        ],
    );
    add_event(
        "jdk.SocketWrite",
        "Socket Write",
        None,
        &["Java Application"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld("host", 9, false, "Remote Host", None),
            fld("address", 9, false, "Remote Address", None),
            fld("port", 5, false, "Remote Port", None),
            fld(
                "bytesWritten",
                6,
                false,
                "Bytes Written",
                Some(ann(56, "BYTES")),
            ),
        ],
    );
    add_event(
        "jdk.Compilation",
        "Compilation",
        None,
        &["Java Virtual Machine", "Compiler"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            fld("compileId", 5, false, "Compilation Identifier", None),
            fld("compilerLevel", 2, false, "Compiler Level", None),
            fld("method", 13, true, "Method", None),
            fld("isOsr", 2, false, "On Stack Replacement", None),
            fld(
                "codeSize",
                6,
                false,
                "Compiled Code Size",
                Some(ann(56, "BYTES")),
            ),
            fld(
                "inlinedBytes",
                6,
                false,
                "Inlined Code Size",
                Some(ann(56, "BYTES")),
            ),
            fld("succeded", 2, false, "Succeeded", None),
        ],
    );
    add_event(
        "jdk.ClassLoad",
        "Class Load",
        None,
        &["Java Virtual Machine", "Class Loading"],
        vec![
            start_time(),
            duration(),
            event_thread(),
            stack_trace(),
            fld("loadedClass", 11, true, "Loaded Class", None),
        ],
    );
    add_event(
        "jdk.SafepointBegin",
        "Safepoint Begin",
        None,
        &["Java Virtual Machine", "Runtime", "Safepoint"],
        vec![
            start_time(),
            duration(),
            fld("safepointId", 6, false, "Safepoint Identifier", None),
            fld("totalThreadCount", 5, false, "Total Threads", None),
            fld(
                "jniCriticalThreadCount",
                5,
                false,
                "JNI Critical Threads",
                None,
            ),
        ],
    );
    add_event(
        "jdk.DataLoss",
        "Data Loss",
        None,
        &["Flight Recorder"],
        vec![
            start_time(),
            fld("amount", 6, false, "Amount", Some(ann(56, "BYTES"))),
            fld("total", 6, false, "Total", Some(ann(56, "BYTES"))),
        ],
    );

    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_annotations_with_extensions_leave_following_fields_readable() {
        let strings = [
            "class",
            "id",
            "7",
            "name",
            "example.Read",
            "superType",
            "jdk.jfr.Event",
            "setting",
            "threshold",
            "42",
            "defaultValue",
            "20 ms",
            "annotation",
            "value",
            "Minimum delay",
            "43",
            "vendor",
            "units",
            "millis",
            "field",
            "duration",
            "6",
        ];
        let index = |text: &str| {
            u32::try_from(
                strings
                    .iter()
                    .position(|&s| s == text)
                    .expect("string pool entry"),
            )
            .expect("small pool")
        };
        let element = |name: &str, attrs: &[(&str, &str)], children: Vec<RawElem>| RawElem {
            name: index(name),
            attrs: attrs.iter().map(|&(k, v)| (index(k), index(v))).collect(),
            children,
        };
        let extension = element(
            "vendor",
            &[("units", "millis")],
            vec![element("units", &[], vec![])],
        );
        let label = element(
            "annotation",
            &[("class", "43"), ("value", "Minimum delay")],
            vec![extension],
        );
        let threshold = element(
            "setting",
            &[
                ("name", "threshold"),
                ("class", "42"),
                ("defaultValue", "20 ms"),
            ],
            vec![label],
        );
        let duration = element("field", &[("name", "duration"), ("class", "6")], vec![]);
        let event = element(
            "class",
            &[
                ("id", "7"),
                ("name", "example.Read"),
                ("superType", "jdk.jfr.Event"),
            ],
            vec![threshold, duration],
        );
        for compressed in [false, true] {
            let mut descriptor = Vec::new();
            write_u32(
                &mut descriptor,
                u32::try_from(strings.len()).expect("small pool"),
                compressed,
            );
            for text in strings {
                write_string(&mut descriptor, Some(text), compressed);
            }
            write_raw_elem(&mut descriptor, &event, compressed);
            let parsed = Metadata::parse(&descriptor, compressed).expect("read extended metadata");
            let restored = Metadata::parse(&parsed.to_binary(compressed), compressed)
                .expect("read serialized metadata");
            for metadata in [&parsed, &restored] {
                let event = metadata.get_by_name("example.Read").expect("event");
                assert!(event.is_event());
                let [setting] = event.settings.as_slice() else {
                    panic!("expected one setting")
                };
                assert_eq!(setting.name, "threshold");
                assert_eq!(setting.type_id, 42);
                assert_eq!(setting.default_value.as_deref(), Some("20 ms"));
                let [label] = setting.annotations.as_slice() else {
                    panic!("expected one annotation")
                };
                assert_eq!(label.type_id, 43);
                assert_eq!(label.value(), Some("Minimum delay"));
                assert_eq!(event.field("duration").expect("following field").type_id, 6);
            }
        }
    }

    #[test]
    fn metadata_rejects_oversized_attr_count_without_oom() {
        // String pool of 2 entries ("class", "field"), then a <class> with 0 attrs and 1 child
        // <field> declaring u32::MAX attributes in a truncated buffer.
        let mut bytes = Vec::new();
        write_u32(&mut bytes, 2, true);
        write_string(&mut bytes, Some("class"), true);
        write_string(&mut bytes, Some("field"), true);
        write_u32(&mut bytes, 0, true); // "class"
        write_u32(&mut bytes, 0, true); // attr_count = 0
        write_u32(&mut bytes, 1, true); // child_count = 1
        write_u32(&mut bytes, 1, true); // "field"
        write_u32(&mut bytes, u32::MAX, true); // huge attr_count

        assert!(matches!(
            Metadata::parse(&bytes, true),
            Err(Error::UnexpectedEof(_))
        ));

        // Region offset calculation must not overflow on extreme i64 values.
        let region = Region {
            locale: "en_US".to_string(),
            gmt_offset_ms: i64::MAX,
            dst_ms: i64::MAX,
        };
        assert_eq!(region.total_offset_seconds(), 0);
    }
}
