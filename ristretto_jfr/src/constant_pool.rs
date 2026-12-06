//! JFR Checkpoint (`typeId = 1`) constant pool decoding and recursive reference resolution.

use crate::error::{Error, Result};
use crate::leb128::{BinaryReader, RawString};
use crate::metadata::{FieldDescriptor, Metadata, TypeDescriptor};
use crate::value::{StructValue, Value};
use indexmap::IndexMap;
use std::collections::HashMap;

/// Maximum constant-pool indirection depth when resolving nested struct references.
const MAX_RESOLVE_DEPTH: usize = 16;

/// Maximum nesting depth when decoding recursive struct fields or multi-dimensional arrays.
const MAX_DECODE_DEPTH: usize = 64;

/// Composite key identifying a constant-pool entry by `(type_id, entry_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PoolKey {
    /// Numeric type ID from the chunk's [`Metadata`].
    pub type_id: i64,
    /// Constant-pool entry ID referenced by events or other constant-pool entries.
    pub id: u64,
}

/// Unresolved constant-pool value stored prior to cross-pool reference resolution.
#[derive(Clone, Debug)]
enum RawPoolValue {
    Boolean(bool),
    Byte(i8),
    Char(u16),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(RawString),
    ConstantPoolRef {
        type_id: i64,
        id: u64,
    },
    Struct {
        type_id: i64,
        fields: Vec<(String, Self)>,
    },
    Array(Vec<Self>),
}

/// Constant pools aggregated from all Checkpoint (`typeId = 1`) records in a JFR chunk.
#[derive(Clone, Debug, Default)]
pub struct ConstantPools {
    entries: HashMap<PoolKey, RawPoolValue>,
    string_type_id: Option<i64>,
}

impl ConstantPools {
    /// Parses a single Checkpoint record body (positioned immediately after `typeId = 1`)
    /// and merges its constant-pool entries into `self`.
    ///
    /// Returns the checkpoint's signed `delta_to_next` offset.
    ///
    /// # Errors
    /// Returns an error if the checkpoint record is truncated or malformed.
    pub fn parse_checkpoint_body(
        &mut self,
        reader: &mut BinaryReader<'_>,
        metadata: &Metadata,
        compressed: bool,
    ) -> Result<i64> {
        if self.string_type_id.is_none() {
            self.string_type_id = metadata.id_by_name.get("java.lang.String").copied();
        }
        let _timestamp = reader.read_i64(compressed)?;
        let _duration = reader.read_i64(compressed)?;
        let delta_to_next = reader.read_i64(compressed)?;
        let _checkpoint_type = reader.read_u8()?;
        let pool_count = usize::try_from(reader.read_u32(compressed)?)
            .map_err(|_| Error::InvalidFormat("checkpoint pool count exceeds usize".to_string()))?;

        for _ in 0..pool_count {
            let pool_type_id = reader.read_i64(compressed)?;
            let entry_count = usize::try_from(reader.read_u32(compressed)?).map_err(|_| {
                Error::InvalidFormat("checkpoint entry count exceeds usize".to_string())
            })?;
            let Some(type_desc) = metadata.get_by_id(pool_type_id) else {
                return Err(Error::InvalidFormat(format!(
                    "checkpoint references unknown type id {pool_type_id}"
                )));
            };
            for _ in 0..entry_count {
                let key_id = reader.read_u64(compressed)?;
                let raw_val =
                    read_raw_type_value(reader, type_desc, metadata, compressed, false, 0, 0)?;
                self.entries.insert(
                    PoolKey {
                        type_id: pool_type_id,
                        id: key_id,
                    },
                    raw_val,
                );
            }
        }

        Ok(delta_to_next)
    }

    /// Returns the total number of constant-pool entries across all types.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no constant-pool entries were loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resolves a constant-pool reference `(type_id, id)` into a fully-expanded [`Value`].
    ///
    /// A missing entry resolves to [`Value::Null`]. A recorded pool can contain key zero,
    /// for example the `System.gc()` collection cause. Single-field `simpleType` structs
    /// (such as `jdk.types.Symbol` and `jdk.types.FrameType`) are unwrapped to their scalar value.
    #[must_use]
    pub fn resolve(&self, type_id: i64, id: u64, metadata: &Metadata) -> Value {
        self.resolve_depth(type_id, id, metadata, 0)
    }

    /// Resolves a `java.lang.String` constant-pool ID, if present.
    #[must_use]
    pub fn resolve_string(&self, id: u64, metadata: &Metadata) -> Option<String> {
        let string_type_id = self
            .string_type_id
            .or_else(|| metadata.id_by_name.get("java.lang.String").copied())?;
        match self.resolve(string_type_id, id, metadata) {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// Decodes a field value directly from `reader` and resolves any constant-pool references.
    ///
    /// # Errors
    /// Returns an error on malformed or truncated binary input.
    pub fn decode_field(
        &self,
        reader: &mut BinaryReader<'_>,
        field: &FieldDescriptor,
        metadata: &Metadata,
        compressed: bool,
    ) -> Result<Value> {
        let Some(type_desc) = metadata.get_by_id(field.type_id) else {
            return Err(Error::InvalidFormat(format!(
                "field '{}' references unknown type id {}",
                field.name, field.type_id
            )));
        };
        let raw = read_raw_type_value(
            reader,
            type_desc,
            metadata,
            compressed,
            field.is_constant_pool,
            field.dimension,
            0,
        )?;
        Ok(self.materialize(&raw, metadata, 0))
    }

    fn resolve_depth(&self, type_id: i64, id: u64, metadata: &Metadata, depth: usize) -> Value {
        if depth >= MAX_RESOLVE_DEPTH {
            return Value::Null;
        }
        let Some(raw) = self.entries.get(&PoolKey { type_id, id }) else {
            return Value::Null;
        };
        self.materialize(raw, metadata, depth + 1)
    }

    fn materialize(&self, raw: &RawPoolValue, metadata: &Metadata, depth: usize) -> Value {
        if depth >= MAX_RESOLVE_DEPTH {
            return Value::Null;
        }
        match raw {
            RawPoolValue::Boolean(b) => Value::Boolean(*b),
            RawPoolValue::Byte(v) => Value::Byte(*v),
            RawPoolValue::Char(v) => Value::Char(*v),
            RawPoolValue::Short(v) => Value::Short(*v),
            RawPoolValue::Int(v) => Value::Int(*v),
            RawPoolValue::Long(v) => Value::Long(*v),
            RawPoolValue::Float(v) => Value::Float(*v),
            RawPoolValue::Double(v) => Value::Double(*v),
            RawPoolValue::String(raw_str) => match raw_str {
                RawString::Null => Value::Null,
                RawString::Empty => Value::String(String::new()),
                RawString::Inline(s) => Value::String(s.clone()),
                RawString::ConstantPoolRef(id) => {
                    if let Some(string_tid) = self
                        .string_type_id
                        .or_else(|| metadata.id_by_name.get("java.lang.String").copied())
                    {
                        self.resolve_depth(string_tid, *id, metadata, depth + 1)
                    } else {
                        Value::Null
                    }
                }
            },
            RawPoolValue::ConstantPoolRef { type_id, id } => {
                self.resolve_depth(*type_id, *id, metadata, depth + 1)
            }
            RawPoolValue::Struct { type_id, fields } => {
                let type_desc = metadata.get_by_id(*type_id);
                // Unwrap single-field `simpleType` wrappers (e.g., `jdk.types.Symbol`,
                // `jdk.types.FrameType`, `jdk.types.FlagValueOrigin`) just like OpenJDK.
                if let Some(td) = type_desc
                    && td.simple_type
                    && fields.len() == 1
                    && let Some((_, only_val)) = fields.first()
                {
                    return self.materialize(only_val, metadata, depth + 1);
                }
                let type_name =
                    type_desc.map_or_else(|| format!("type#{type_id}"), |td| td.name.clone());
                let mut map = IndexMap::with_capacity(fields.len());
                for (name, val) in fields {
                    map.insert(name.clone(), self.materialize(val, metadata, depth + 1));
                }
                Value::Struct(StructValue {
                    type_name,
                    fields: map,
                })
            }
            RawPoolValue::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| self.materialize(item, metadata, depth + 1))
                    .collect(),
            ),
        }
    }
}

fn read_raw_type_value(
    reader: &mut BinaryReader<'_>,
    type_desc: &TypeDescriptor,
    metadata: &Metadata,
    compressed: bool,
    is_constant_pool: bool,
    dimension: u32,
    depth: usize,
) -> Result<RawPoolValue> {
    if depth >= MAX_DECODE_DEPTH {
        return Err(Error::InvalidFormat(
            "JFR value nesting exceeds maximum depth".to_string(),
        ));
    }
    if dimension > 0 {
        let len = usize::try_from(reader.read_u32(compressed)?)
            .map_err(|_| Error::InvalidFormat("JFR array length exceeds usize".to_string()))?;
        if len > reader.remaining() {
            return Err(Error::UnexpectedEof(format!(
                "JFR array length {len} exceeds remaining bytes {}",
                reader.remaining()
            )));
        }
        let mut items = Vec::with_capacity(len.min(1024));
        for _ in 0..len {
            items.push(read_raw_type_value(
                reader,
                type_desc,
                metadata,
                compressed,
                is_constant_pool,
                dimension - 1,
                depth + 1,
            )?);
        }
        return Ok(RawPoolValue::Array(items));
    }

    if type_desc.name == "java.lang.String" {
        return Ok(RawPoolValue::String(reader.read_string(compressed)?));
    }

    if is_constant_pool {
        let id = reader.read_u64(compressed)?;
        return Ok(RawPoolValue::ConstantPoolRef {
            type_id: type_desc.id,
            id,
        });
    }

    match type_desc.name.as_str() {
        "boolean" => Ok(RawPoolValue::Boolean(reader.read_bool()?)),
        "byte" => Ok(RawPoolValue::Byte(reader.read_i8()?)),
        "char" => Ok(RawPoolValue::Char(reader.read_u16(compressed)?)),
        "short" => Ok(RawPoolValue::Short(reader.read_i16(compressed)?)),
        "int" => Ok(RawPoolValue::Int(reader.read_i32(compressed)?)),
        "long" => Ok(RawPoolValue::Long(reader.read_i64(compressed)?)),
        "float" => Ok(RawPoolValue::Float(reader.read_f32()?)),
        "double" => Ok(RawPoolValue::Double(reader.read_f64()?)),
        _ => {
            let mut fields = Vec::with_capacity(type_desc.fields.len());
            for field in &type_desc.fields {
                let Some(field_type) = metadata.get_by_id(field.type_id) else {
                    return Err(Error::InvalidFormat(format!(
                        "struct '{}' field '{}' references unknown type id {}",
                        type_desc.name, field.name, field.type_id
                    )));
                };
                let val = read_raw_type_value(
                    reader,
                    field_type,
                    metadata,
                    compressed,
                    field.is_constant_pool,
                    field.dimension,
                    depth + 1,
                )?;
                fields.push((field.name.clone(), val));
            }
            Ok(RawPoolValue::Struct {
                type_id: type_desc.id,
                fields,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_struct_type_returns_error_instead_of_stack_overflow() {
        let mut metadata = Metadata::default();
        metadata.insert_type(TypeDescriptor {
            id: 100,
            name: "example.Cycle".to_string(),
            super_type: None,
            simple_type: false,
            fields: vec![FieldDescriptor {
                name: "self_ref".to_string(),
                type_id: 100,
                is_constant_pool: false,
                dimension: 0,
                annotations: Vec::new(),
            }],
            settings: Vec::new(),
            annotations: Vec::new(),
        });

        let pools = ConstantPools::default();
        let field = FieldDescriptor {
            name: "cycle".to_string(),
            type_id: 100,
            is_constant_pool: false,
            dimension: 0,
            annotations: Vec::new(),
        };
        let mut reader = BinaryReader::new(&[]);
        assert!(matches!(
            pools.decode_field(&mut reader, &field, &metadata, true),
            Err(Error::InvalidFormat(_))
        ));
    }
}
