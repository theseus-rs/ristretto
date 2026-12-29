//! Parser for JFR's binary `MetadataDescriptor` blob passed to `JVM.storeMetadataDescriptor([B)`.
//!
//! `OpenJDK`'s `jdk.jfr.internal.MetadataWriter.writeBinary` serializes the metadata element tree
//! into a string-pooled binary format that is identical across Java 8, 11, 17, 21, and 25.
//! Parsing this blob gives the chunk writer the exact per-JDK `type_id` and ordered field list
//! for every constant-pool struct (`java.lang.Thread`, `java.lang.Class`, `jdk.types.Package`,
//! `jdk.types.Method`, `jdk.types.StackTrace`, `jdk.DataLoss`, etc.).

use crate::jdk::jfr::internal::leb128::Reader;
use ristretto_types::Result;
use std::collections::HashMap;

/// Schema of a single field inside a JFR struct or event type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldSchema {
    pub name: String,
    pub type_id: i64,
    pub is_constant_pool: bool,
    pub is_array: bool,
}

/// Schema of a JFR type (struct, primitive, or event) extracted from `MetadataDescriptor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeSchema {
    pub id: i64,
    pub name: String,
    pub super_type: Option<String>,
    pub fields: Vec<FieldSchema>,
}

/// Parsed JFR metadata schema keyed by full JFR type name (e.g., `"java.lang.Thread"`).
#[derive(Clone, Debug, Default)]
pub struct MetadataSchema {
    pub types_by_name: HashMap<String, TypeSchema>,
    pub types_by_id: HashMap<i64, String>,
}

impl MetadataSchema {
    /// Looks up a type schema by exact JFR type name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&TypeSchema> {
        self.types_by_name.get(name)
    }

    /// Parses the binary blob produced by `jdk.jfr.internal.MetadataWriter.writeBinary`.
    ///
    /// # Errors
    /// Returns an error if the binary payload is malformed or truncated.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let string_count = usize::try_from(reader.read_u32()?).unwrap_or(0);
        let mut pool = Vec::with_capacity(string_count.min(4096));
        for _ in 0..string_count {
            pool.push(reader.read_string()?);
        }

        let mut schema = Self::default();
        parse_element(&mut reader, &pool, &mut schema, 0)?;
        Ok(schema)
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
    reader: &mut Reader<'_>,
    pool: &[Option<String>],
    schema: &mut MetadataSchema,
    depth: usize,
) -> Result<()> {
    if depth > 64 {
        return Ok(());
    }
    let name_idx = reader.read_u32()?;
    let elem_name = pool_str(pool, name_idx);

    let attr_count = usize::try_from(reader.read_u32()?).unwrap_or(0);
    let mut id_attr: Option<i64> = None;
    let mut name_attr: Option<String> = None;
    let mut super_type_attr: Option<String> = None;

    for _ in 0..attr_count {
        let key_idx = reader.read_u32()?;
        let val_idx = reader.read_u32()?;
        if elem_name == "class" {
            let key = pool_str(pool, key_idx);
            let val = pool_str(pool, val_idx);
            match key {
                "id" => id_attr = val.parse::<i64>().ok(),
                "name" => name_attr = Some(val.to_string()),
                "superType" => super_type_attr = Some(val.to_string()),
                _ => {}
            }
        }
    }

    let child_count = usize::try_from(reader.read_u32()?).unwrap_or(0);
    if elem_name == "class" {
        let mut fields = Vec::new();
        for _ in 0..child_count {
            parse_class_child(reader, pool, &mut fields, depth + 1)?;
        }
        if let (Some(id), Some(name)) = (id_attr, name_attr) {
            schema.types_by_id.insert(id, name.clone());
            schema.types_by_name.insert(
                name.clone(),
                TypeSchema {
                    id,
                    name,
                    super_type: super_type_attr,
                    fields,
                },
            );
        }
    } else {
        for _ in 0..child_count {
            parse_element(reader, pool, schema, depth + 1)?;
        }
    }
    Ok(())
}

fn parse_class_child(
    reader: &mut Reader<'_>,
    pool: &[Option<String>],
    fields: &mut Vec<FieldSchema>,
    depth: usize,
) -> Result<()> {
    let name_idx = reader.read_u32()?;
    let elem_name = pool_str(pool, name_idx);
    let attr_count = usize::try_from(reader.read_u32()?).unwrap_or(0);

    let mut field_name: Option<String> = None;
    let mut field_type_id: Option<i64> = None;
    let mut is_constant_pool = false;
    let mut is_array = false;

    for _ in 0..attr_count {
        let key_idx = reader.read_u32()?;
        let val_idx = reader.read_u32()?;
        if elem_name == "field" {
            let key = pool_str(pool, key_idx);
            let val = pool_str(pool, val_idx);
            match key {
                "name" => field_name = Some(val.to_string()),
                "class" => field_type_id = val.parse::<i64>().ok(),
                "constantPool" => is_constant_pool = val == "true",
                "dimension" => is_array = val != "0" && !val.is_empty(),
                _ => {}
            }
        }
    }

    let child_count = usize::try_from(reader.read_u32()?).unwrap_or(0);
    for _ in 0..child_count {
        skip_element(reader, depth + 1)?;
    }

    if elem_name == "field"
        && let (Some(name), Some(type_id)) = (field_name, field_type_id)
    {
        fields.push(FieldSchema {
            name,
            type_id,
            is_constant_pool,
            is_array,
        });
    }
    Ok(())
}

fn skip_element(reader: &mut Reader<'_>, depth: usize) -> Result<()> {
    if depth > 64 {
        return Ok(());
    }
    let _name_idx = reader.read_u32()?;
    let attr_count = usize::try_from(reader.read_u32()?).unwrap_or(0);
    for _ in 0..attr_count {
        let _key = reader.read_u32()?;
        let _val = reader.read_u32()?;
    }
    let child_count = usize::try_from(reader.read_u32()?).unwrap_or(0);
    for _ in 0..child_count {
        skip_element(reader, depth + 1)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jdk::jfr::internal::leb128::{write_string, write_u32};

    #[test]
    fn test_parse_metadata_descriptor() -> Result<()> {
        // Build a minimal MetadataWriter.writeBinary blob containing a Thread struct with virtual field.
        let strings = [
            "root",
            "metadata",
            "class",
            "id",
            "name",
            "field",
            "constantPool",
            "dimension",
            "true",
            "1",
            "322",
            "java.lang.Thread",
            "osName",
            "321",
            "virtual",
            "304",
            "323",
            "jdk.types.StackTrace",
            "frames",
            "40",
        ];
        let idx = |s: &str| -> u32 {
            u32::try_from(strings.iter().position(|&x| x == s).expect("in pool")).expect("u32")
        };

        let mut blob = Vec::new();
        write_u32(&mut blob, u32::try_from(strings.len())?);
        for s in strings {
            write_string(&mut blob, Some(s));
        }

        // <root> (0 attrs, 1 child: <metadata>)
        write_u32(&mut blob, idx("root"));
        write_u32(&mut blob, 0);
        write_u32(&mut blob, 1);

        // <metadata> (0 attrs, 2 children: Thread, StackTrace)
        write_u32(&mut blob, idx("metadata"));
        write_u32(&mut blob, 0);
        write_u32(&mut blob, 2);

        // <class id="322" name="java.lang.Thread"> (2 fields)
        write_u32(&mut blob, idx("class"));
        write_u32(&mut blob, 2);
        write_u32(&mut blob, idx("id"));
        write_u32(&mut blob, idx("322"));
        write_u32(&mut blob, idx("name"));
        write_u32(&mut blob, idx("java.lang.Thread"));
        write_u32(&mut blob, 2);

        // <field name="osName" class="321"/>
        write_u32(&mut blob, idx("field"));
        write_u32(&mut blob, 2);
        write_u32(&mut blob, idx("name"));
        write_u32(&mut blob, idx("osName"));
        write_u32(&mut blob, idx("class"));
        write_u32(&mut blob, idx("321"));
        write_u32(&mut blob, 0);

        // <field name="virtual" class="304"/>
        write_u32(&mut blob, idx("field"));
        write_u32(&mut blob, 2);
        write_u32(&mut blob, idx("name"));
        write_u32(&mut blob, idx("virtual"));
        write_u32(&mut blob, idx("class"));
        write_u32(&mut blob, idx("304"));
        write_u32(&mut blob, 0);

        // <class id="323" name="jdk.types.StackTrace"> (1 array field)
        write_u32(&mut blob, idx("class"));
        write_u32(&mut blob, 2);
        write_u32(&mut blob, idx("id"));
        write_u32(&mut blob, idx("323"));
        write_u32(&mut blob, idx("name"));
        write_u32(&mut blob, idx("jdk.types.StackTrace"));
        write_u32(&mut blob, 1);

        // <field name="frames" class="40" dimension="1"/>
        write_u32(&mut blob, idx("field"));
        write_u32(&mut blob, 3);
        write_u32(&mut blob, idx("name"));
        write_u32(&mut blob, idx("frames"));
        write_u32(&mut blob, idx("class"));
        write_u32(&mut blob, idx("40"));
        write_u32(&mut blob, idx("dimension"));
        write_u32(&mut blob, idx("1"));
        write_u32(&mut blob, 0);

        let schema = MetadataSchema::parse(&blob)?;
        let thread_schema = schema.get("java.lang.Thread").expect("Thread schema");
        assert_eq!(thread_schema.id, 322);
        assert_eq!(thread_schema.fields.len(), 2);
        assert_eq!(
            thread_schema.fields.first().map(|f| f.name.as_str()),
            Some("osName")
        );
        assert_eq!(
            thread_schema.fields.get(1).map(|f| f.name.as_str()),
            Some("virtual")
        );

        let trace_schema = schema
            .get("jdk.types.StackTrace")
            .expect("StackTrace schema");
        assert_eq!(trace_schema.id, 323);
        assert!(trace_schema.fields.first().is_some_and(|f| f.is_array));
        Ok(())
    }

    #[test]
    fn test_parse_metadata_supertype_annotations_and_depth_limit() -> Result<()> {
        let strings = [
            "root",
            "class",
            "id",
            "name",
            "superType",
            "extra",
            "field",
            "annotation",
            "10",
            "MyEvent",
            "jdk.jfr.Event",
            "ignored",
            "f1",
            "321",
            "nested",
        ];
        let idx = |s: &str| -> u32 {
            u32::try_from(strings.iter().position(|&x| x == s).expect("in pool")).expect("u32")
        };
        let mut blob = Vec::new();
        write_u32(&mut blob, u32::try_from(strings.len())?);
        for s in strings {
            write_string(&mut blob, Some(s));
        }
        write_u32(&mut blob, idx("root"));
        write_u32(&mut blob, 0);
        write_u32(&mut blob, 2);

        // <class id="10" name="MyEvent" superType="jdk.jfr.Event" extra="ignored">
        write_u32(&mut blob, idx("class"));
        write_u32(&mut blob, 4);
        for pair in [
            ("id", "10"),
            ("name", "MyEvent"),
            ("superType", "jdk.jfr.Event"),
            ("extra", "ignored"),
        ] {
            write_u32(&mut blob, idx(pair.0));
            write_u32(&mut blob, idx(pair.1));
        }
        write_u32(&mut blob, 2);
        // <field name="f1" class="321" extra="ignored"> with nested <annotation>
        write_u32(&mut blob, idx("field"));
        write_u32(&mut blob, 3);
        for pair in [("name", "f1"), ("class", "321"), ("extra", "ignored")] {
            write_u32(&mut blob, idx(pair.0));
            write_u32(&mut blob, idx(pair.1));
        }
        write_u32(&mut blob, 1);
        write_u32(&mut blob, idx("annotation"));
        write_u32(&mut blob, 1);
        write_u32(&mut blob, idx("name"));
        write_u32(&mut blob, idx("ignored"));
        write_u32(&mut blob, 1);
        write_u32(&mut blob, idx("nested"));
        write_u32(&mut blob, 0);
        write_u32(&mut blob, 0);
        // Non-field child of class
        write_u32(&mut blob, idx("annotation"));
        write_u32(&mut blob, 0);
        write_u32(&mut blob, 0);

        // Deeply nested chain (>64 depth) for parse_element guard.
        for _ in 0..66 {
            write_u32(&mut blob, idx("nested"));
            write_u32(&mut blob, 0);
            write_u32(&mut blob, 1);
        }
        write_u32(&mut blob, idx("nested"));
        write_u32(&mut blob, 0);
        write_u32(&mut blob, 0);

        let schema = MetadataSchema::parse(&blob)?;
        assert_eq!(
            schema.get("MyEvent").and_then(|c| c.super_type.as_deref()),
            Some("jdk.jfr.Event")
        );
        assert_eq!(
            schema.types_by_id.get(&10).map(String::as_str),
            Some("MyEvent")
        );
        Ok(())
    }

    #[test]
    fn test_skip_element_depth_limit() -> Result<()> {
        let mut deep_skip = Vec::new();
        for _ in 0..66 {
            write_u32(&mut deep_skip, 0);
            write_u32(&mut deep_skip, 0);
            write_u32(&mut deep_skip, 1);
        }
        write_u32(&mut deep_skip, 0);
        write_u32(&mut deep_skip, 0);
        write_u32(&mut deep_skip, 0);
        skip_element(&mut Reader::new(&deep_skip), 0)?;
        Ok(())
    }
}
