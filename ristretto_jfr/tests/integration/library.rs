//! Comprehensive library unit and integration tests for `ristretto_jfr`.

use indexmap::IndexMap;
use ristretto_jfr::chunk::{Chunk, RawRecord, scan_raw_records};
use ristretto_jfr::constant_pool::ConstantPools;
use ristretto_jfr::event::{
    RecordedEvent, StackFrame, StackTrace, extract_thread_name, format_descriptor_params,
    format_jvm_class_name,
};
use ristretto_jfr::format::{
    format_bytes_text, format_duration_text, format_event, format_iso_duration,
    format_iso_timestamp, timespan_to_nanos,
};
use ristretto_jfr::jfc::{ConditionExpr, ControlElement, SettingValue, normalize_timespan};
use ristretto_jfr::leb128::{
    BinaryReader, STRING_ENCODING_CHAR_ARRAY, STRING_ENCODING_CONSTANT_POOL, STRING_ENCODING_EMPTY,
    STRING_ENCODING_LATIN1, STRING_ENCODING_NULL, write_i32, write_i64, write_leb_u64,
    write_sized_record, write_string, write_u32, write_u64,
};
use ristretto_jfr::metadata::{ContentType, SettingDescriptor};
use ristretto_jfr::operations::{default_scrub_output_path, parse_byte_size};
use ristretto_jfr::value::StructValue;
use ristretto_jfr::{
    Annotation, CHUNK_HEADER_SIZE, ChunkHeader, Configuration, DisassembleOptions, Error,
    EventFilter, FEATURE_COMPRESSED_INTEGERS, FEATURE_FINAL_CHUNK, FILE_STATE_COMPLETE,
    FieldDescriptor, FilterAction, FilterTarget, Metadata, OutputFormat, PrintOptions, Recording,
    Region, ScrubFilter, TruncateMode, TypeDescriptor, Value, ViewOptions, assemble,
    available_views, built_in_default_jfc, built_in_profile_jfc, disassemble, format_events,
    format_metadata, format_summary, render_view, scrub_bytes, summarize,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn create_tempdir() -> std::io::Result<TempDir> {
    #[cfg(target_family = "wasm")]
    {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string());
        TempDir::new_in(base)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        TempDir::new()
    }
}

/// Builds a rich synthetic JFR v2.1 chunk exercising primitives, all 6 string encodings,
/// multi-checkpoint chains, nested constant-pool structs (`Thread`, `ThreadGroup`, `Class`,
/// `ClassLoader`, `Method`, `StackTrace`, `StackFrame`, `Symbol`, `FrameType`), and multiple event types.
#[expect(
    clippy::too_many_lines,
    reason = "constructs a complete self-contained JFR test fixture"
)]
fn build_synthetic_chunk(compressed: bool, start_nanos: i64, duration_nanos: i64) -> Vec<u8> {
    let mut meta = Metadata {
        region: Region {
            locale: "en_US".to_string(),
            gmt_offset_ms: 0,
            dst_ms: 0,
        },
        ..Metadata::default()
    };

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

    // Primitives
    for (id, name, simple) in [
        (1, "boolean", false),
        (2, "byte", false),
        (3, "char", false),
        (4, "short", false),
        (5, "int", false),
        (6, "long", false),
        (7, "float", false),
        (8, "double", false),
        (9, "java.lang.String", false),
    ] {
        meta.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: None,
            simple_type: simple,
            fields: Vec::new(),
            settings: Vec::new(),
            annotations: Vec::new(),
        });
    }

    // Annotations
    for (id, name) in [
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
    ] {
        meta.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: Some("java.lang.annotation.Annotation".to_string()),
            simple_type: false,
            fields: Vec::new(),
            settings: Vec::new(),
            annotations: Vec::new(),
        });
    }

    let fld =
        |name: &str, type_id: i64, cp: bool, dim: u32, anns: Vec<Annotation>| FieldDescriptor {
            name: name.to_string(),
            type_id,
            is_constant_pool: cp,
            dimension: dim,
            annotations: anns,
        };

    // Struct types: Symbol(14), FrameType(15), ThreadGroup(20), Thread(10), ClassLoader(21),
    // Class(11), Method(13), StackFrame(22), StackTrace(12)
    meta.insert_type(TypeDescriptor {
        id: 14,
        name: "jdk.types.Symbol".to_string(),
        super_type: None,
        simple_type: true,
        fields: vec![fld("string", 9, false, 0, Vec::new())],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 15,
        name: "jdk.types.FrameType".to_string(),
        super_type: None,
        simple_type: true,
        fields: vec![fld("description", 9, false, 0, Vec::new())],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 20,
        name: "jdk.types.ThreadGroup".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("parent", 20, true, 0, Vec::new()),
            fld("name", 9, false, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 10,
        name: "java.lang.Thread".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("osName", 9, false, 0, Vec::new()),
            fld("osThreadId", 6, false, 0, Vec::new()),
            fld("javaName", 9, false, 0, Vec::new()),
            fld("javaThreadId", 6, false, 0, Vec::new()),
            fld("group", 20, true, 0, Vec::new()),
            fld("virtual", 1, false, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 21,
        name: "jdk.types.ClassLoader".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("type", 11, true, 0, Vec::new()),
            fld("name", 14, true, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 11,
        name: "java.lang.Class".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("classLoader", 21, true, 0, Vec::new()),
            fld("name", 14, true, 0, Vec::new()),
            fld("modifiers", 5, false, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 13,
        name: "jdk.types.Method".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("type", 11, true, 0, Vec::new()),
            fld("name", 14, true, 0, Vec::new()),
            fld("descriptor", 14, true, 0, Vec::new()),
            fld("modifiers", 5, false, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 22,
        name: "jdk.types.StackFrame".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("method", 13, true, 0, Vec::new()),
            fld("lineNumber", 5, false, 0, Vec::new()),
            fld("bytecodeIndex", 5, false, 0, Vec::new()),
            fld("type", 15, true, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 12,
        name: "jdk.types.StackTrace".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("truncated", 1, false, 0, Vec::new()),
            fld("frames", 22, false, 1, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });

    // Event 100: jdk.JVMInformation
    meta.insert_type(TypeDescriptor {
        id: 100,
        name: "jdk.JVMInformation".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld(
                "startTime",
                6,
                false,
                0,
                vec![ann(51, "Start Time"), ann(54, "TICKS")],
            ),
            fld("jvmName", 9, false, 0, vec![ann(51, "JVM Name")]),
            fld("jvmVersion", 9, false, 0, vec![ann(51, "JVM Version")]),
            fld("jvmArguments", 9, false, 0, vec![ann(51, "JVM Arguments")]),
            fld(
                "javaArguments",
                9,
                false,
                0,
                vec![ann(51, "Java Arguments")],
            ),
            fld(
                "jvmStartTime",
                6,
                false,
                0,
                vec![
                    ann(51, "JVM Start Time"),
                    ann(54, "MILLISECONDS_SINCE_EPOCH"),
                ],
            ),
            fld("pid", 6, false, 0, vec![ann(51, "PID")]),
        ],
        settings: Vec::new(),
        annotations: vec![
            ann(50, "jdk.JVMInformation"),
            cat_ann(&["Java Virtual Machine"]),
            ann(51, "JVM Information"),
        ],
    });

    // Event 101: jdk.ExecutionSample
    meta.insert_type(TypeDescriptor {
        id: 101,
        name: "jdk.ExecutionSample".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("startTime", 6, false, 0, vec![ann(54, "TICKS")]),
            fld("sampledThread", 10, true, 0, Vec::new()),
            fld("stackTrace", 12, true, 0, Vec::new()),
            fld("state", 9, false, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: vec![
            ann(50, "jdk.ExecutionSample"),
            cat_ann(&["Java Virtual Machine", "Profiling"]),
            ann(51, "Method Profiling Sample"),
        ],
    });

    // Event 102: jdk.ObjectAllocationSample
    meta.insert_type(TypeDescriptor {
        id: 102,
        name: "jdk.ObjectAllocationSample".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("startTime", 6, false, 0, vec![ann(54, "TICKS")]),
            fld("eventThread", 10, true, 0, Vec::new()),
            fld("stackTrace", 12, true, 0, Vec::new()),
            fld("objectClass", 11, true, 0, Vec::new()),
            fld("weight", 6, false, 0, vec![ann(56, "BYTES")]),
        ],
        settings: Vec::new(),
        annotations: vec![
            ann(50, "jdk.ObjectAllocationSample"),
            cat_ann(&["Java Application"]),
            ann(51, "Object Allocation Sample"),
        ],
    });

    // Event 103: com.example.AllTypes (exercises every primitive, content type & string tag)
    meta.insert_type(TypeDescriptor {
        id: 103,
        name: "com.example.AllTypes".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("startTime", 6, false, 0, vec![ann(54, "TICKS")]),
            fld("duration", 6, false, 0, vec![ann(55, "TICKS")]),
            fld("eventThread", 10, true, 0, Vec::new()),
            fld("flag", 1, false, 0, Vec::new()),
            fld("bval", 2, false, 0, Vec::new()),
            fld("cval", 3, false, 0, Vec::new()),
            fld("sval", 4, false, 0, Vec::new()),
            fld("ival", 5, false, 0, Vec::new()),
            fld("uval", 5, false, 0, vec![ann(60, "")]),
            fld("fval", 7, false, 0, vec![ann(57, "")]),
            fld("dval", 8, false, 0, Vec::new()),
            fld("addr", 6, false, 0, vec![ann(59, "")]),
            fld("freq", 6, false, 0, vec![ann(58, "")]),
            fld("strCp", 9, false, 0, Vec::new()),
            fld("strEmpty", 9, false, 0, Vec::new()),
            fld("strNull", 9, false, 0, Vec::new()),
            fld("strCharArr", 9, false, 0, Vec::new()),
            fld("strLatin1", 9, false, 0, Vec::new()),
        ],
        settings: Vec::new(),
        annotations: vec![
            ann(50, "com.example.AllTypes"),
            cat_ann(&["My App", "Diagnostics"]),
            ann(51, "All Types Test"),
            ann(52, "Tests every JFR primitive and encoding"),
        ],
    });

    // Event 104: jdk.InitialSystemProperty
    meta.insert_type(TypeDescriptor {
        id: 104,
        name: "jdk.InitialSystemProperty".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("startTime", 6, false, 0, vec![ann(54, "TICKS")]),
            fld("key", 9, false, 0, vec![ann(51, "Key")]),
            fld("value", 9, false, 0, vec![ann(51, "Value")]),
        ],
        settings: Vec::new(),
        annotations: vec![
            ann(50, "jdk.InitialSystemProperty"),
            cat_ann(&["Java Virtual Machine"]),
            ann(51, "Initial System Property"),
        ],
    });

    // Event 105: jdk.FileRead
    meta.insert_type(TypeDescriptor {
        id: 105,
        name: "jdk.FileRead".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("startTime", 6, false, 0, vec![ann(54, "TICKS")]),
            fld("duration", 6, false, 0, vec![ann(55, "TICKS")]),
            fld("eventThread", 10, true, 0, Vec::new()),
            fld("path", 9, false, 0, Vec::new()),
            fld("bytesRead", 6, false, 0, vec![ann(56, "BYTES")]),
        ],
        settings: Vec::new(),
        annotations: vec![
            ann(50, "jdk.FileRead"),
            cat_ann(&["Java Application"]),
            ann(51, "File Read"),
        ],
    });

    let mut chunk = vec![0u8; CHUNK_HEADER_SIZE];

    // --- Checkpoint #1 (flush checkpoint with strings + symbols + thread groups + threads) ---
    let cp1_offset = chunk.len() as u64;
    let mut cp1_body = Vec::new();
    write_i64(&mut cp1_body, 1, compressed); // typeId = 1
    write_i64(&mut cp1_body, 1000, compressed); // timestamp
    write_i64(&mut cp1_body, 0, compressed); // duration
    write_i64(&mut cp1_body, 0, compressed); // delta_to_next = 0 (first checkpoint)
    cp1_body.push(0x01); // flush flag
    write_u32(&mut cp1_body, 4, compressed); // 4 pools

    // Pool 9: java.lang.String
    write_i64(&mut cp1_body, 9, compressed);
    write_u32(&mut cp1_body, 1, compressed);
    write_u64(&mut cp1_body, 1, compressed);
    write_string(&mut cp1_body, Some("pooled-string-value"), compressed);

    // Pool 14: jdk.types.Symbol
    write_i64(&mut cp1_body, 14, compressed);
    write_u32(&mut cp1_body, 4, compressed);
    for (id, sym) in [
        (1u64, "bootstrap"),
        (2, "com/example/Worker"),
        (3, "compute"),
        (4, "(Ljava/lang/String;I)V"),
    ] {
        write_u64(&mut cp1_body, id, compressed);
        write_string(&mut cp1_body, Some(sym), compressed);
    }

    // Pool 20: jdk.types.ThreadGroup (2 entries chained: 2 -> parent 1 -> parent 0)
    write_i64(&mut cp1_body, 20, compressed);
    write_u32(&mut cp1_body, 2, compressed);
    write_u64(&mut cp1_body, 1, compressed);
    write_u64(&mut cp1_body, 0, compressed);
    write_string(&mut cp1_body, Some("system"), compressed);
    write_u64(&mut cp1_body, 2, compressed);
    write_u64(&mut cp1_body, 1, compressed);
    write_string(&mut cp1_body, Some("main"), compressed);

    // Pool 10: java.lang.Thread (2 threads: main and worker-1)
    write_i64(&mut cp1_body, 10, compressed);
    write_u32(&mut cp1_body, 2, compressed);
    // Thread 1: main
    write_u64(&mut cp1_body, 1, compressed);
    write_string(&mut cp1_body, Some("main"), compressed);
    write_i64(&mut cp1_body, 1001, compressed);
    write_string(&mut cp1_body, Some("main"), compressed);
    write_i64(&mut cp1_body, 1, compressed);
    write_u64(&mut cp1_body, 2, compressed);
    cp1_body.push(0); // virtual = false
    // Thread 2: worker-1 (virtual = true)
    write_u64(&mut cp1_body, 2, compressed);
    write_string(&mut cp1_body, Some("worker-1"), compressed);
    write_i64(&mut cp1_body, 1002, compressed);
    write_string(&mut cp1_body, Some("worker-1"), compressed);
    write_i64(&mut cp1_body, 2, compressed);
    write_u64(&mut cp1_body, 2, compressed);
    cp1_body.push(1); // virtual = true

    write_sized_record(&mut chunk, &cp1_body, compressed);

    // --- Event 1: jdk.JVMInformation ---
    {
        let mut body = Vec::new();
        write_i64(&mut body, 100, compressed);
        write_i64(&mut body, 1_000_000, compressed); // startTime ticks
        write_string(&mut body, Some("Ristretto VM"), compressed);
        write_string(&mut body, Some("0.35.0"), compressed);
        write_string(&mut body, Some("-Xmx512m"), compressed);
        write_string(&mut body, None, compressed);
        write_i64(&mut body, start_nanos / 1_000_000, compressed);
        write_i64(&mut body, 12345, compressed);
        write_sized_record(&mut chunk, &body, compressed);
    }

    // --- Event 2: jdk.ExecutionSample (on main thread, stackTrace 1) ---
    {
        let mut body = Vec::new();
        write_i64(&mut body, 101, compressed);
        write_i64(&mut body, 2_000_000, compressed);
        write_u64(&mut body, 1, compressed); // sampledThread = main
        write_u64(&mut body, 1, compressed); // stackTrace = 1
        write_string(&mut body, Some("STATE_RUNNABLE"), compressed);
        write_sized_record(&mut chunk, &body, compressed);
    }

    // --- Event 3: jdk.ObjectAllocationSample (on worker-1, class 1, 4096 bytes) ---
    {
        let mut body = Vec::new();
        write_i64(&mut body, 102, compressed);
        write_i64(&mut body, 3_000_000, compressed);
        write_u64(&mut body, 2, compressed); // eventThread = worker-1
        write_u64(&mut body, 1, compressed); // stackTrace = 1
        write_u64(&mut body, 1, compressed); // objectClass = com/example/Worker
        write_i64(&mut body, 4096, compressed);
        write_sized_record(&mut chunk, &body, compressed);
    }

    // --- Event 4: com.example.AllTypes (all primitives + all 6 string encodings) ---
    {
        let mut body = Vec::new();
        write_i64(&mut body, 103, compressed);
        write_i64(&mut body, 4_000_000, compressed); // startTime
        write_i64(&mut body, 25_000_000, compressed); // duration = 25 ms
        write_u64(&mut body, 1, compressed); // eventThread = main
        body.push(1); // flag = true
        body.push((-5i8).cast_unsigned()); // bval = -5
        write_u32(&mut body, u32::from(b'Z'), compressed); // cval = 'Z' (char encoded via LEB128/BE)
        if !compressed {
            // fix 2-byte big-endian char in uncompressed mode
            let new_len = body.len().saturating_sub(4);
            body.truncate(new_len);
            body.extend_from_slice(&u16::from(b'Z').to_be_bytes());
        }
        if compressed {
            write_leb_u64(&mut body, u64::from((-123i16).cast_unsigned()));
        } else {
            body.extend_from_slice(&(-123i16).to_be_bytes());
        }
        write_i32(&mut body, -42, compressed); // ival = -42
        write_i32(&mut body, -1, compressed); // uval (unsigned -> 4294967295)
        body.extend_from_slice(&0.425f32.to_be_bytes()); // fval = 42.50%
        body.extend_from_slice(&3.125f64.to_be_bytes()); // dval = 3.125
        write_i64(&mut body, 0x7FFF_1234, compressed); // addr
        write_i64(&mut body, 1000, compressed); // freq = 1000 Hz
        // strCp (tag 2)
        body.push(STRING_ENCODING_CONSTANT_POOL);
        write_u64(&mut body, 1, compressed);
        // strEmpty (tag 1)
        body.push(STRING_ENCODING_EMPTY);
        // strNull (tag 0)
        body.push(STRING_ENCODING_NULL);
        // strCharArr (tag 4: "AB")
        body.push(STRING_ENCODING_CHAR_ARRAY);
        write_u32(&mut body, 2, compressed);
        if compressed {
            write_leb_u64(&mut body, u64::from(b'A'));
            write_leb_u64(&mut body, u64::from(b'B'));
        } else {
            body.extend_from_slice(&u16::from(b'A').to_be_bytes());
            body.extend_from_slice(&u16::from(b'B').to_be_bytes());
        }
        // strLatin1 (tag 5: "café")
        body.push(STRING_ENCODING_LATIN1);
        write_u32(&mut body, 4, compressed);
        body.extend_from_slice(&[b'c', b'a', b'f', 0xE9]);

        write_sized_record(&mut chunk, &body, compressed);
    }

    // --- Event 5: jdk.InitialSystemProperty ---
    {
        let mut body = Vec::new();
        write_i64(&mut body, 104, compressed);
        write_i64(&mut body, 3_000_000, compressed); // same end tick as ObjectAllocationSample
        write_string(&mut body, Some("java.vendor"), compressed);
        write_string(&mut body, Some("Ristretto"), compressed);
        write_sized_record(&mut chunk, &body, compressed);
    }

    // --- Event 6: jdk.FileRead ---
    {
        let mut body = Vec::new();
        write_i64(&mut body, 105, compressed);
        write_i64(&mut body, 6_000_000, compressed);
        write_i64(&mut body, 12_000_000, compressed); // 12 ms
        write_u64(&mut body, 2, compressed); // worker-1
        write_string(&mut body, Some("/var/data/input.bin"), compressed);
        write_i64(&mut body, 8192, compressed);
        write_sized_record(&mut chunk, &body, compressed);
    }

    // --- Checkpoint #2 (backward-linked to Checkpoint #1 via negative delta_to_next) ---
    let cp2_offset = chunk.len() as u64;
    let delta = i64::try_from(cp1_offset)
        .unwrap_or(0)
        .saturating_sub(i64::try_from(cp2_offset).unwrap_or(0));
    let mut cp2_body = Vec::new();
    write_i64(&mut cp2_body, 1, compressed); // typeId = 1
    write_i64(&mut cp2_body, 7_000_000, compressed);
    write_i64(&mut cp2_body, 0, compressed);
    write_i64(&mut cp2_body, delta, compressed);
    cp2_body.push(0x00); // final checkpoint
    write_u32(&mut cp2_body, 5, compressed); // 5 pools: FrameType, ClassLoader, Class, Method, StackTrace

    // Pool 15: FrameType
    write_i64(&mut cp2_body, 15, compressed);
    write_u32(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 1, compressed);
    write_string(&mut cp2_body, Some("JIT compiled"), compressed);

    // Pool 21: ClassLoader
    write_i64(&mut cp2_body, 21, compressed);
    write_u32(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 0, compressed); // type = null
    write_u64(&mut cp2_body, 1, compressed); // name = Symbol(1) "bootstrap"

    // Pool 11: Class
    write_i64(&mut cp2_body, 11, compressed);
    write_u32(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 1, compressed); // classLoader = 1
    write_u64(&mut cp2_body, 2, compressed); // name = Symbol(2) "com/example/Worker"
    write_i32(&mut cp2_body, 1, compressed); // modifiers = PUBLIC

    // Pool 13: Method
    write_i64(&mut cp2_body, 13, compressed);
    write_u32(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 1, compressed); // type = Class(1)
    write_u64(&mut cp2_body, 3, compressed); // name = Symbol(3) "compute"
    write_u64(&mut cp2_body, 4, compressed); // descriptor = Symbol(4) "(Ljava/lang/String;I)V"
    write_i32(&mut cp2_body, 1, compressed);

    // Pool 12: StackTrace (2 frames so --stack-depth 1 tests truncation!)
    write_i64(&mut cp2_body, 12, compressed);
    write_u32(&mut cp2_body, 1, compressed);
    write_u64(&mut cp2_body, 1, compressed);
    cp2_body.push(0); // truncated = false
    write_u32(&mut cp2_body, 2, compressed); // 2 frames
    // Frame 0
    write_u64(&mut cp2_body, 1, compressed); // method 1
    write_i32(&mut cp2_body, 42, compressed); // line 42
    write_i32(&mut cp2_body, 10, compressed); // bci 10
    write_u64(&mut cp2_body, 1, compressed); // FrameType 1
    // Frame 1
    write_u64(&mut cp2_body, 1, compressed);
    write_i32(&mut cp2_body, 17, compressed);
    write_i32(&mut cp2_body, 0, compressed);
    write_u64(&mut cp2_body, 1, compressed);

    write_sized_record(&mut chunk, &cp2_body, compressed);

    // --- Metadata Event (typeId = 0) ---
    let meta_offset = chunk.len() as u64;
    let raw_meta = meta.to_binary(compressed);
    let mut meta_body = Vec::with_capacity(32 + raw_meta.len());
    write_i64(&mut meta_body, 0, compressed); // typeId = 0
    write_i64(&mut meta_body, 8_000_000, compressed);
    write_i64(&mut meta_body, 0, compressed);
    write_i64(&mut meta_body, 1, compressed); // metadataId
    meta_body.extend_from_slice(&raw_meta);
    write_sized_record(&mut chunk, &meta_body, compressed);

    // --- Patch 68-byte chunk header ---
    let mut features = FEATURE_FINAL_CHUNK;
    if compressed {
        features |= FEATURE_COMPRESSED_INTEGERS;
    }
    let header = ChunkHeader {
        major_version: 2,
        minor_version: 1,
        chunk_size: chunk.len() as u64,
        constant_pool_offset: cp2_offset,
        metadata_offset: meta_offset,
        start_nanos,
        duration_nanos,
        start_ticks: 0,
        ticks_per_second: 1_000_000_000,
        file_state: FILE_STATE_COMPLETE,
        features,
    };
    if let Some(slot) = chunk.get_mut(..CHUNK_HEADER_SIZE) {
        slot.copy_from_slice(&header.encode());
    }
    chunk
}

#[test]
fn test_synthetic_compressed_and_uncompressed_round_trip() {
    for compressed in [true, false] {
        let bytes = build_synthetic_chunk(compressed, 1_700_000_000_000_000_000, 5_000_000_000);
        let recording = Recording::from_bytes(&bytes).expect("parse synthetic chunk");
        assert_eq!(recording.chunks().len(), 1);
        let events = recording.events().expect("decode all events");
        assert_eq!(events.len(), 6);

        // Verify JVMInformation
        let jvm = events.first().expect("jvm info");
        assert_eq!(jvm.type_name, "jdk.JVMInformation");
        assert_eq!(jvm.get_str("jvmName"), Some("Ristretto VM"));
        assert_eq!(jvm.get_i64("pid"), Some(12345));

        // Verify ExecutionSample stack trace & constant-pool resolution across 2 checkpoints
        let sample = events.get(1).expect("sample");
        assert_eq!(sample.event_thread_name(), Some("main"));
        let trace = sample.stack_trace().expect("stack trace");
        assert_eq!(trace.frames.len(), 2);
        let frame0 = trace.frames.first().expect("frame0");
        assert_eq!(frame0.class_name, "com.example.Worker");
        assert_eq!(frame0.method_name, "compute");
        assert_eq!(
            frame0.format_frame(),
            "com.example.Worker.compute(String, int) line: 42"
        );
        assert_eq!(frame0.frame_type.as_deref(), Some("JIT compiled"));

        // Verify AllTypes primitives and all 6 string encodings
        let all = events.get(3).expect("all types");
        assert_eq!(all.type_name, "com.example.AllTypes");
        assert_eq!(all.get_bool("flag"), Some(true));
        assert_eq!(all.get_i64("bval"), Some(-5));
        assert_eq!(all.get_i64("cval"), Some(i64::from(b'Z')));
        assert_eq!(all.get_i64("sval"), Some(-123));
        assert_eq!(all.get_i64("ival"), Some(-42));
        assert_eq!(all.get_i64("uval"), Some(-1));
        assert_eq!(all.get_str("strCp"), Some("pooled-string-value"));
        assert_eq!(all.get_str("strEmpty"), Some(""));
        assert_eq!(all.get("strNull"), Some(&Value::Null));
        assert_eq!(all.get_str("strCharArr"), Some("AB"));
        assert_eq!(all.get_str("strLatin1"), Some("café"));
        assert_eq!(all.duration_nanos, Some(25_000_000));
    }
}

#[test]
fn recording_scans_metadata_and_checkpoints_without_header_offsets() {
    let mut indexed = Vec::new();
    let mut unindexed = Vec::new();
    for (start, compressed) in [(0, true), (1_000_000_000, false)] {
        let mut chunk = build_synthetic_chunk(compressed, start, 1_000_000_000);
        indexed.extend_from_slice(&chunk);
        let mut header = ChunkHeader::parse(&chunk).expect("chunk header");
        header.metadata_offset = 0;
        header.constant_pool_offset = 0;
        chunk
            .get_mut(..CHUNK_HEADER_SIZE)
            .expect("complete header")
            .copy_from_slice(&header.encode());
        unindexed.extend_from_slice(&chunk);
    }
    let expected = Recording::from_bytes(&indexed)
        .expect("indexed recording")
        .events()
        .expect("indexed events");
    assert_eq!(expected.len(), 12);
    let scanned = Recording::from_bytes(&unindexed).expect("unindexed recording");
    assert_eq!(scanned.events().expect("scanned events"), expected);
}

#[test]
fn test_print_formats_text_exact_json_xml() {
    let bytes = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000_000_000);
    let recording = Recording::from_bytes(&bytes).expect("parse recording");

    // Text with stack-depth 1
    let mut text = String::new();
    let opts = PrintOptions {
        format: OutputFormat::Text,
        exact: false,
        stack_depth: 1,
        filter: EventFilter::default(),
    };
    format_events(&recording, &opts, &mut text).expect("format text");
    assert!(text.contains("com.example.Worker.compute(String, int) line: 42"));
    assert!(text.contains("..."));
    assert!(text.contains("uval = 4294967295"));
    assert!(text.contains("fval = 42.50%"));
    assert!(text.contains("freq = 1000 Hz"));
    assert!(text.contains("addr = 0x7FFF1234"));
    assert!(text.contains("strCp = \"pooled-string-value\""));
    assert!(text.contains("strNull = N/A"));

    // Exact text
    let mut exact = String::new();
    let exact_opts = PrintOptions {
        format: OutputFormat::Text,
        exact: true,
        stack_depth: 5,
        filter: EventFilter {
            events: vec!["AllTypes".to_string()],
            categories: Vec::new(),
        },
    };
    format_events(&recording, &exact_opts, &mut exact).expect("format exact");
    assert!(exact.contains("duration = 0.025000000 s"));
    assert!(!exact.contains("jdk.JVMInformation"));

    // JSON (validated with serde_json)
    let mut json_str = String::new();
    let json_opts = PrintOptions {
        format: OutputFormat::Json,
        exact: false,
        stack_depth: 1,
        filter: EventFilter::default(),
    };
    format_events(&recording, &json_opts, &mut json_str).expect("format json");
    let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid JSON output");
    let arr = parsed
        .pointer("/recording/events")
        .and_then(serde_json::Value::as_array)
        .expect("events array");
    // Preserve the file order for tied end ticks. AllTypes starts fourth and finishes last.
    let printed_types: Vec<_> = arr
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect();
    assert_eq!(
        printed_types,
        [
            "jdk.JVMInformation",
            "jdk.ExecutionSample",
            "jdk.ObjectAllocationSample",
            "jdk.InitialSystemProperty",
            "jdk.FileRead",
            "com.example.AllTypes",
        ]
    );
    assert_eq!(
        arr.last().and_then(|v| v.pointer("/values/uval")),
        Some(&serde_json::json!(4_294_967_295u64))
    );
    assert_eq!(
        arr.last().and_then(|v| v.pointer("/values/strNull")),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(
        arr.get(1)
            .and_then(|v| v.pointer("/values/stackTrace/frames"))
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    // XML
    let mut xml = String::new();
    let xml_opts = PrintOptions {
        format: OutputFormat::Xml,
        exact: false,
        stack_depth: 2,
        filter: EventFilter {
            events: Vec::new(),
            categories: vec!["JVM".to_string()],
        },
    };
    format_events(&recording, &xml_opts, &mut xml).expect("format xml");
    assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(xml.contains("<event type=\"jdk.JVMInformation\">"));
    assert!(xml.contains("xsi:nil=\"true\""));
    assert!(!xml.contains("com.example.AllTypes"));
}

#[test]
fn single_event_text_matches_the_filtered_recording() {
    let bytes = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000_000_000);
    let recording = Recording::from_bytes(&bytes).expect("recording");
    let options = PrintOptions {
        exact: true,
        filter: EventFilter {
            events: vec!["AllTypes".to_string()],
            categories: Vec::new(),
        },
        ..PrintOptions::default()
    };
    let mut text = String::new();
    format_events(&recording, &options, &mut text).expect("filtered recording");
    let chunk = recording.chunks().first().expect("recording chunk");
    let sample = chunk
        .events()
        .expect("decoded events")
        .into_iter()
        .find(|event| event.type_name == "com.example.AllTypes")
        .expect("AllTypes event");
    let single = format_event(
        &sample,
        chunk.metadata.get_by_id(sample.type_id),
        chunk,
        &options,
    );
    assert_eq!(single.trim_end(), text.trim_end());
}

#[test]
fn test_metadata_and_summary() {
    let bytes = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 3_000_000_000);
    let recording = Recording::from_bytes(&bytes).expect("parse");

    let summary = summarize(&recording).expect("summarize");
    assert_eq!(summary.major_version, 2);
    assert_eq!(summary.minor_version, 1);
    assert_eq!(summary.chunk_count, 1);
    assert_eq!(summary.duration_nanos, 3_000_000_000);
    let rendered = format_summary(&summary);
    assert!(rendered.contains("Version: 2.1"));
    assert!(rendered.contains("Duration: 3 s"));
    assert!(rendered.contains("jdk.Checkpoint"));
    assert!(rendered.contains("jdk.Metadata"));
    assert!(rendered.contains("com.example.AllTypes"));

    let meta = recording.metadata().expect("metadata");
    let meta_text = format_metadata(
        meta,
        &EventFilter {
            events: vec!["AllTypes".to_string()],
            categories: Vec::new(),
        },
    );
    assert!(meta_text.contains("@Name(\"com.example.AllTypes\")"));
    assert!(meta_text.contains("@Category({\"My App\", \"Diagnostics\"})"));
    assert!(meta_text.contains("class AllTypes extends jdk.jfr.Event"));

    // Built-in default metadata (when no file is passed)
    let builtin = Metadata::built_in_default();
    let builtin_text = format_metadata(&builtin, &EventFilter::default());
    assert!(builtin_text.contains("class JVMInformation extends jdk.jfr.Event"));
    assert!(builtin_text.contains("class ThreadStart extends jdk.jfr.Event"));
}

#[test]
fn test_scrub_ordered_filters_and_multi_chunk_round_trip() {
    let c1 = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000_000_000);
    let c2 = build_synthetic_chunk(true, 1_700_000_001_000_000_000, 1_000_000_000);
    let mut combined = Vec::with_capacity(c1.len() + c2.len());
    combined.extend_from_slice(&c1);
    combined.extend_from_slice(&c2);

    // Filter 1: exclude by thread "worker-1" (removes ObjectAllocationSample and FileRead from both chunks)
    let mut filter = ScrubFilter::default();
    filter.push(
        FilterAction::Exclude,
        FilterTarget::Thread,
        vec!["worker-*".to_string()],
    );
    let (scrubbed, res) = scrub_bytes(&combined, &filter).expect("scrub by thread");
    assert_eq!(res.removed_events, 4);
    assert_eq!(res.kept_events, 8);
    assert_eq!(
        res.removed_by_type.get("jdk.ObjectAllocationSample"),
        Some(&(2, 2))
    );
    assert_eq!(res.removed_by_type.get("jdk.FileRead"), Some(&(2, 2)));

    // Scrubbed recording must re-parse cleanly across both chunks with full CP resolution!
    let reparsed = Recording::from_bytes(&scrubbed).expect("reparse scrubbed");
    assert_eq!(reparsed.chunks().len(), 2);
    let events = reparsed.events().expect("events after scrub");
    assert_eq!(events.len(), 8);
    assert!(events.iter().all(|e| e.type_name != "jdk.FileRead"));
    // Verify stack trace still resolves through re-linked checkpoints!
    let sample = events
        .iter()
        .find(|e| e.type_name == "jdk.ExecutionSample")
        .expect("sample kept");
    assert!(sample.stack_trace().is_some());

    // Filter 2: include category "Java Application", then exclude "FileRead" (ordered chain)
    let mut ordered = ScrubFilter::default();
    ordered.push(
        FilterAction::Include,
        FilterTarget::Category,
        vec!["Java Application".to_string()],
    );
    ordered.push(
        FilterAction::Exclude,
        FilterTarget::Event,
        vec!["FileRead".to_string()],
    );
    let (scrubbed2, res2) = scrub_bytes(&c1, &ordered).expect("ordered scrub");
    assert_eq!(res2.kept_events, 1);
    let reparsed2 = Recording::from_bytes(&scrubbed2).expect("reparse ordered");
    let ev2 = reparsed2.events().expect("ev2");
    assert_eq!(ev2.len(), 1);
    assert_eq!(
        ev2.first().map(|e| e.type_name.as_str()),
        Some("jdk.ObjectAllocationSample")
    );
}

#[test]
fn test_disassemble_and_assemble_round_trip() {
    let tmp = create_tempdir().expect("tempdir");
    let c1 = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000_000_000);
    let c2 = build_synthetic_chunk(true, 1_700_000_002_000_000_000, 1_000_000_000);
    let c3 = build_synthetic_chunk(true, 1_700_000_004_000_000_000, 1_000_000_000);

    let input_path = tmp.path().join("multi.jfr");
    let mut combined = Vec::new();
    combined.extend_from_slice(&c1);
    combined.extend_from_slice(&c2);
    combined.extend_from_slice(&c3);
    std::fs::write(&input_path, &combined).expect("write multi");

    // Disassemble by max_chunks = 1
    let chunks_dir = tmp.path().join("chunks");
    let dis = disassemble(
        &input_path,
        &DisassembleOptions {
            output_dir: chunks_dir.clone(),
            max_chunks: Some(1),
            max_size: None,
        },
    )
    .expect("disassemble");
    assert_eq!(dis.total_chunks, 3);
    assert_eq!(dis.files.len(), 3);

    // Disassemble by max_size
    let size_dir = tmp.path().join("by_size");
    let dis_size = disassemble(
        &input_path,
        &DisassembleOptions {
            output_dir: size_dir,
            max_chunks: None,
            max_size: Some((c1.len() + 10) as u64),
        },
    )
    .expect("disassemble by size");
    assert_eq!(dis_size.files.len(), 3);

    // Disassemble fails cleanly when max_chunks >= total chunks
    assert!(
        disassemble(
            &input_path,
            &DisassembleOptions {
                output_dir: tmp.path().join("noop"),
                max_chunks: Some(5),
                max_size: None,
            },
        )
        .is_err()
    );

    // Assemble back into one file and verify byte-exact equality
    let reassembled_path = tmp.path().join("reassembled.jfr");
    let asm = assemble(&chunks_dir, &reassembled_path).expect("assemble");
    assert_eq!(asm.source_files.len(), 3);
    assert_eq!(asm.total_bytes, combined.len() as u64);
    let reassembled_bytes = std::fs::read(&reassembled_path).expect("read reassembled");
    assert_eq!(reassembled_bytes, combined);
}

#[test]
fn existing_recordings_survive_assemble_and_disassemble() {
    let tmp = create_tempdir().expect("temporary repository");
    let repo = tmp.path().join("repository");
    let parts = tmp.path().join("disassembled");
    std::fs::create_dir_all(&repo).expect("repository");
    std::fs::create_dir_all(&parts).expect("output directory");
    let first = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000_000_000);
    let second = build_synthetic_chunk(true, 1_700_000_001_000_000_000, 1_000_000_000);
    std::fs::write(repo.join("first.jfr"), &first).expect("first chunk");
    std::fs::write(repo.join("second.jfr"), &second).expect("second chunk");
    let joined = tmp.path().join("session.jfr");
    std::fs::write(&joined, b"existing recording").expect("existing destination");
    assert!(assemble(&repo, &joined).is_err());
    assert_eq!(
        std::fs::read(&joined).expect("preserved destination"),
        b"existing recording"
    );

    std::fs::write(&joined, [first, second].concat()).expect("two-chunk recording");
    let collision = parts.join("session_1.jfr");
    std::fs::write(&collision, b"existing chunk").expect("existing chunk");
    let options = DisassembleOptions {
        output_dir: parts.clone(),
        max_chunks: Some(1),
        max_size: None,
    };
    assert!(disassemble(&joined, &options).is_err());
    assert!(!parts.join("session_0.jfr").exists());
    assert_eq!(
        std::fs::read(&collision).expect("preserved chunk"),
        b"existing chunk"
    );
}

#[test]
fn test_views_comprehensive() {
    let bytes = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000_000_000);
    let recording = Recording::from_bytes(&bytes).expect("parse");

    assert!(available_views().len() >= 70);

    let opts = ViewOptions {
        width: Some(80),
        truncate: TruncateMode::End,
        cell_height: None,
        verbose: true,
    };

    for view_name in [
        "jvm-information",
        "recording",
        "events-by-count",
        "events-by-name",
        "hot-methods",
        "allocation-by-class",
        "allocation-by-site",
        "allocation-by-thread",
        "system-properties",
        "file-reads-by-path",
        "latencies-by-type",
        "types",
        "all-views",
        "all-events",
        "jdk.InitialSystemProperty",
        "AllTypes",
    ] {
        let out = render_view(&recording, view_name, &opts).expect("render view");
        assert!(!out.trim().is_empty(), "view {view_name} was empty");
    }

    let hot = render_view(&recording, "hot-methods", &opts).expect("hot-methods");
    assert!(hot.contains("com.example.Worker.compute"));
    assert!(hot.contains("100.00%"));

    let alloc = render_view(&recording, "allocation-by-class", &opts).expect("alloc");
    assert!(alloc.contains("com.example.Worker"));
    assert!(alloc.contains("4.0 kB"));

    let files = render_view(
        &recording,
        "file-reads-by-path",
        &ViewOptions {
            width: Some(36),
            truncate: TruncateMode::Beginning,
            cell_height: None,
            verbose: false,
        },
    )
    .expect("file-reads");
    assert!(files.contains("8.0 kB"));

    assert!(render_view(&recording, "nonexistent-view-xyz", &opts).is_err());
}

#[test]
fn test_jfc_profile_merge_and_error_cases() {
    let mut profile = built_in_profile_jfc();
    assert_eq!(profile.label, "Profiling");
    assert_eq!(
        profile
            .events
            .get("jdk.JavaMonitorEnter")
            .and_then(|e| e.settings.get("threshold"))
            .map(|s| s.value.as_str()),
        Some("10 ms")
    );

    let mut extra = Configuration::empty();
    let _ = extra
        .set_event_setting("com.example.Custom", "enabled", "true", true)
        .expect("add custom");
    profile.merge(extra);
    assert!(profile.events.contains_key("com.example.Custom"));

    // Invalid option / invalid choice / malformed XML
    let mut def = built_in_default_jfc();
    assert!(def.set_option("unknown-opt", "x").is_err());
    assert!(def.set_option("gc", "bogus").is_err());
    assert!(def.set_option("class-loading", "maybe").is_err());
    assert!(Configuration::parse_xml("<not-jfc/>").is_err());
}

#[test]
fn derived_controls_resolve_forward_references_and_use_selected_values() {
    let xml = r#"<configuration version="2.0" label="Controls">
        <event name="jdk.JavaMonitorEnter">
            <setting name="enabled" control="monitor">false</setting>
            <setting name="threshold" control="threshold">0 ns</setting>
        </event>
        <control>
            <condition name="threshold" true="5 ms" false="20 ms">
                <test name="monitor" operator="equal" value="true"/>
            </condition>
            <condition name="monitor" true="true" false="false">
                <test name="mode" operator="equal" value="true"/>
            </condition>
            <selection name="mode" label="Mode" default="off">
                <option name="off" label="Off">false</option>
                <option name="on" label="On">true</option>
            </selection>
        </control></configuration>"#;

    let mut config = Configuration::parse_xml(xml).expect("valid profile");
    for (option, enabled, threshold) in [("on", "true", "5 ms"), ("off", "false", "20 ms")] {
        config.set_option("mode", option).expect("selection");
        let event = config.events.get("jdk.JavaMonitorEnter").expect("event");
        assert_eq!(
            event.settings.get("enabled").expect("enabled").value,
            enabled
        );
        assert_eq!(
            event.settings.get("threshold").expect("threshold").value,
            threshold
        );
    }
}

#[test]
fn configuration_preserves_setting_text_and_control_values() {
    let xml = r#"<configuration version="2.0" label="text">
      <event name="example.Event">
        <setting name="message">  left &amp; right &#38; &#x2603; <![CDATA[<raw>]]>  </setting>
        <setting name="choice" control="format"/>
        <setting name="note" control="label"></setting>
      </event>
      <control>
        <selection name="format" default="plain">
          <option name="plain"/>
          <option name="quoted">&lt;tag&gt; &quot;x&quot; &apos;y&apos;</option>
        </selection>
        <text name="label"><![CDATA[A<B]]> &#x26; C</text>
      </control>
    </configuration>"#;
    let mut config = Configuration::parse_xml(xml).expect("parse configuration");
    let settings = &config.events.get("example.Event").expect("event").settings;
    assert_eq!(settings["message"].value, "  left & right & ☃ <raw>  ");
    assert_eq!(settings["choice"].value, "");
    config
        .set_option("format", "quoted")
        .expect("select format");
    let settings = &config.events.get("example.Event").expect("event").settings;
    assert_eq!(settings["choice"].value, "<tag> \"x\" 'y'");
    assert_eq!(settings["note"].value, "A<B & C");
    let reparsed = Configuration::parse_xml(&config.to_xml()).expect("round trip");
    assert_eq!(config, reparsed);
}

#[test]
fn malformed_setting_text_reports_the_xml_error() {
    for body in ["&unknown;", "&#x110000;", "&#xZZ;"] {
        let xml = format!(
            r#"<configuration version="2.0"><event name="A"><setting name="value">{body}</setting></event></configuration>"#
        );
        assert!(Configuration::parse_xml(&xml).is_err(), "{body}");
    }
    assert!(
        Configuration::parse_xml(
            r#"<configuration version="2.0"><event name="A"><setting name="value">unfinished"#
        )
        .is_err()
    );
}

#[test]
fn configuration_rejects_incomplete_events_and_controls() {
    for body in [
        "",
        "<event name='sample'/>",
        "<event name='sample'><setting name='threshold'>10 ms</setting>",
        "<control><selection name='mode'><option name='fast'>Fast</option></selection>",
        "<control><condition name='on'><and><test name='mode' value='fast'/>",
    ] {
        let xml = format!("<configuration version='2.0' label='sample'>{body}");
        assert!(Configuration::parse_xml(&xml).is_err(), "{xml}");
    }
    for valid in [
        "<configuration version='2.0'/>",
        "<configuration version='2.0'><control/></configuration>",
    ] {
        assert!(Configuration::parse_xml(valid).is_ok(), "{valid}");
    }
}

#[test]
fn test_malformed_recording_errors() {
    assert!(Recording::from_bytes(&[]).is_err());
    assert!(Recording::from_bytes(b"NOT_JFR").is_err());

    let mut bad_ver = [0u8; CHUNK_HEADER_SIZE];
    bad_ver[0..4].copy_from_slice(b"FLR\0");
    bad_ver[4..6].copy_from_slice(&1u16.to_be_bytes());
    bad_ver[8..16].copy_from_slice(&(CHUNK_HEADER_SIZE as u64).to_be_bytes());
    assert!(Recording::from_bytes(&bad_ver).is_err());

    let mut truncated = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 0);
    truncated.truncate(80);
    assert!(Recording::from_bytes(&truncated).is_err());
}

#[test]
fn assemble_orders_nested_chunks_and_ignores_empty_recordings() {
    let tmp = create_tempdir().expect("temporary repository");
    let repo = tmp.path().join("repository");
    let out = tmp.path().join("output").join("assembled.jfr");
    let nested = repo.join("previous");
    std::fs::create_dir_all(&nested).expect("nested repository");
    let early = build_synthetic_chunk(true, 100, 1);
    let late = build_synthetic_chunk(false, 200, 2);
    let earliest_file = nested.join("z.jfr");
    let latest_file = repo.join("a.jfr");
    std::fs::write(&latest_file, &late).expect("late chunk");
    std::fs::write(&earliest_file, &early).expect("early chunk");
    std::fs::write(repo.join("open.jfr"), []).expect("empty chunk");
    std::fs::write(nested.join("notes.txt"), b"notes").expect("other file");
    let result = assemble(&repo, &out).expect("assemble mixed repository");
    assert_eq!(result.source_files, [earliest_file, latest_file]);
    let expected = [early, late].concat();
    assert_eq!(result.total_bytes, expected.len() as u64);
    assert_eq!(std::fs::read(&out).expect("read assembled file"), expected);
}

#[test]
fn repository_errors_leave_the_requested_output_absent() {
    let tmp = create_tempdir().expect("temporary repository");
    let repo = tmp.path().join("repository");
    let out = tmp.path().join("result.jfr");
    let check = |input: &Path, message: &str| {
        let error = assemble(input, &out).expect_err("unusable repository");
        assert!(error.to_string().contains(message), "{error}");
        assert!(!out.exists());
    };
    check(&repo, "does not exist");
    std::fs::create_dir_all(&repo).expect("create repository");
    check(&repo, "no *.jfr files");
    let empty = repo.join("open.jfr");
    std::fs::write(&empty, []).expect("empty recording");
    check(&empty, "not a directory");
    check(&repo, "no non-empty *.jfr");
}

#[test]
fn views_without_matching_events_identify_the_empty_result() {
    let recording = Recording::from_bytes(&build_synthetic_chunk(true, 100, 1)).expect("recording");
    for view in [
        "cpu-time-hot-methods",
        "native-methods",
        "memory-leaks-by-site",
        "deoptimizations-by-reason",
        "deoptimizations-by-site",
        "exception-by-type",
        "exception-by-message",
        "exception-by-site",
        "contention-by-thread",
        "contention-by-class",
        "contention-by-site",
        "socket-reads-by-host",
        "socket-writes-by-host",
    ] {
        let rendered = render_view(&recording, view, &ViewOptions::default()).expect(view);
        assert!(
            rendered.ends_with("No events found.\n"),
            "{view}: {rendered}"
        );
        assert!(
            !rendered.contains("com.example.Worker"),
            "{view}: {rendered}"
        );
    }
}

fn make_annotation(type_id: i64, value: &str) -> Annotation {
    let mut values = IndexMap::new();
    values.insert("value".to_string(), value.to_string());
    Annotation { type_id, values }
}

fn make_minimal_primitives_metadata() -> Metadata {
    let mut meta = Metadata::default();
    for (id, name, simple) in [
        (1, "boolean", false),
        (2, "byte", false),
        (3, "char", false),
        (4, "short", false),
        (5, "int", false),
        (6, "long", false),
        (7, "float", false),
        (8, "double", false),
        (9, "java.lang.String", false),
        (50, "jdk.jfr.Name", false),
        (51, "jdk.jfr.Label", false),
        (52, "jdk.jfr.Description", false),
        (53, "jdk.jfr.Category", false),
        (54, "jdk.jfr.Timestamp", false),
        (55, "jdk.jfr.Timespan", false),
        (56, "jdk.jfr.DataAmount", false),
        (57, "jdk.jfr.Percentage", false),
        (58, "jdk.jfr.Frequency", false),
        (59, "jdk.jfr.MemoryAddress", false),
        (60, "jdk.jfr.Unsigned", false),
        (61, "example.CustomAnn", false),
    ] {
        meta.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: (id >= 50).then(|| "java.lang.annotation.Annotation".to_string()),
            simple_type: simple,
            fields: Vec::new(),
            settings: Vec::new(),
            annotations: Vec::new(),
        });
    }
    meta
}

fn encode_metadata_record(meta: &Metadata, compressed: bool) -> Vec<u8> {
    let payload = meta.to_binary(compressed);
    let mut body = Vec::new();
    write_i64(&mut body, 0, compressed);
    write_i64(&mut body, 0, compressed);
    write_i64(&mut body, 0, compressed);
    write_i64(&mut body, 0, compressed);
    body.extend_from_slice(&payload);
    let mut rec = Vec::new();
    write_sized_record(&mut rec, &body, compressed);
    rec
}

fn finalize_chunk(
    body: &[u8],
    meta_offset: u64,
    cp_offset: u64,
    compressed: bool,
    start_nanos: i64,
) -> Vec<u8> {
    let mut chunk = vec![0u8; CHUNK_HEADER_SIZE];
    chunk.extend_from_slice(body);
    let header = ChunkHeader {
        major_version: 2,
        minor_version: 1,
        chunk_size: chunk.len() as u64,
        constant_pool_offset: cp_offset,
        metadata_offset: meta_offset,
        start_nanos,
        duration_nanos: 1_000_000_000,
        start_ticks: 0,
        ticks_per_second: 1_000_000_000,
        file_state: FILE_STATE_COMPLETE,
        features: if compressed {
            FEATURE_COMPRESSED_INTEGERS | FEATURE_FINAL_CHUNK
        } else {
            FEATURE_FINAL_CHUNK
        },
    };
    if let Some(slot) = chunk.get_mut(..CHUNK_HEADER_SIZE) {
        slot.copy_from_slice(&header.encode());
    }
    chunk
}

#[test]
fn chunk_header_and_parsing_edge_cases() {
    // Bad magic on 68-byte buffer
    let mut bad_magic = [0u8; CHUNK_HEADER_SIZE];
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(matches!(
        ChunkHeader::parse(&bad_magic),
        Err(Error::InvalidHeader(msg)) if msg.contains("FLR\\0")
    ));

    // Chunk size smaller than CHUNK_HEADER_SIZE
    let mut small_hdr = ChunkHeader {
        major_version: 2,
        minor_version: 0,
        chunk_size: 10,
        constant_pool_offset: 0,
        metadata_offset: 0,
        start_nanos: 0,
        duration_nanos: 0,
        start_ticks: 0,
        ticks_per_second: 1_000_000_000,
        file_state: 0,
        features: 0,
    };
    assert!(matches!(
        ChunkHeader::parse(&small_hdr.encode()),
        Err(Error::InvalidHeader(msg)) if msg.contains("invalid chunk size")
    ));

    // is_final_chunk and ticks_to_duration_nanos sentinels
    assert!(!small_hdr.is_final_chunk());
    small_hdr.features = FEATURE_FINAL_CHUNK;
    assert!(small_hdr.is_final_chunk());
    assert_eq!(small_hdr.ticks_to_duration_nanos(i64::MAX), i64::MAX);
    assert_eq!(small_hdr.ticks_to_duration_nanos(i64::MIN), i64::MIN);

    // Chunk::parse truncated below declared chunk_size
    small_hdr.chunk_size = 512;
    assert!(matches!(
        Chunk::parse(small_hdr.encode().to_vec(), 0),
        Err(Error::UnexpectedEof(msg)) if msg.contains("declares size 512")
    ));

    // Recording::from_bytes chunk offset overflow on second chunk
    let valid_chunk = build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000);
    small_hdr.chunk_size = usize::MAX as u64;
    let mut overflow_rec = valid_chunk.clone();
    overflow_rec.extend_from_slice(&small_hdr.encode());
    assert!(matches!(
        Recording::from_bytes(&overflow_rec),
        Err(Error::InvalidHeader(msg)) if msg.contains("chunk offset overflow")
    ));

    // scan_raw_records error paths: zero size, exceeds chunk length, header exceeds declared size
    let mut zero_rec = vec![0u8; CHUNK_HEADER_SIZE];
    zero_rec.push(0);
    assert!(matches!(
        scan_raw_records(&zero_rec, true),
        Err(Error::InvalidFormat(msg)) if msg.contains("zero-sized")
    ));

    let mut oversized_rec = vec![0u8; CHUNK_HEADER_SIZE];
    write_u32(&mut oversized_rec, 500, true);
    assert!(matches!(
        scan_raw_records(&oversized_rec, true),
        Err(Error::UnexpectedEof(msg)) if msg.contains("exceeding chunk length")
    ));

    let mut tiny_rec = vec![0u8; CHUNK_HEADER_SIZE];
    tiny_rec.extend_from_slice(&[1, 2, 0, 0]);
    assert!(matches!(
        scan_raw_records(&tiny_rec, true),
        Err(Error::InvalidFormat(msg)) if msg.contains("exceeds declared size")
    ));

    // decode_event_record error paths: unknown type_id and record end out of bounds
    let parsed_chunk = Chunk::parse(valid_chunk, 0).expect("valid chunk");
    let unknown_rec = RawRecord {
        offset: CHUNK_HEADER_SIZE,
        size: 8,
        type_id: 9999,
        payload_offset: CHUNK_HEADER_SIZE + 2,
        raw_bytes: &[],
    };
    assert!(matches!(
        parsed_chunk.decode_event_record(&unknown_rec),
        Err(Error::InvalidFormat(msg)) if msg.contains("unknown type id 9999")
    ));

    let oob_rec = RawRecord {
        offset: CHUNK_HEADER_SIZE,
        size: parsed_chunk.raw_bytes().len() + 50,
        type_id: 100,
        payload_offset: CHUNK_HEADER_SIZE + 2,
        raw_bytes: &[],
    };
    assert!(matches!(
        parsed_chunk.decode_event_record(&oob_rec),
        Err(Error::UnexpectedEof(msg)) if msg.contains("exceeds chunk bounds")
    ));
}

#[expect(
    clippy::too_many_lines,
    reason = "covers chunk metadata/checkpoint error branches and timespan unit variants"
)]
#[test]
fn chunk_metadata_checkpoint_errors_and_timespan_units() {
    let meta = make_minimal_primitives_metadata();
    let meta_rec = encode_metadata_record(&meta, true);

    // metadata_offset == 0 and chunk has no metadata record
    let empty_chunk = finalize_chunk(&[], 0, 0, true, 100);
    assert!(matches!(
        Chunk::parse(empty_chunk, 0),
        Err(Error::InvalidMetadata(msg)) if msg.contains("does not contain a Metadata event")
    ));

    // metadata record declares size exceeding chunk length
    let mut bad_meta_size = Vec::new();
    write_u32(&mut bad_meta_size, 9999, true);
    bad_meta_size.extend_from_slice(&[0, 0, 0, 0]);
    let chunk = finalize_chunk(&bad_meta_size, CHUNK_HEADER_SIZE as u64, 0, true, 100);
    assert!(matches!(
        Chunk::parse(chunk, 0),
        Err(Error::InvalidMetadata(msg)) if msg.contains("exceeds chunk length")
    ));

    // metadata_offset points to non-zero typeId
    let mut wrong_meta_id = Vec::new();
    write_sized_record(&mut wrong_meta_id, &[5, 0, 0, 0], true);
    let chunk = finalize_chunk(&wrong_meta_id, CHUNK_HEADER_SIZE as u64, 0, true, 100);
    assert!(matches!(
        Chunk::parse(chunk, 0),
        Err(Error::InvalidMetadata(msg)) if msg.contains("expected metadata typeId 0")
    ));

    // metadata payload_start > rec_end (declared size=3, header fields take 5 bytes, trailing bytes exist)
    let bad_payload_bounds = [3u8, 0, 0, 0, 0, 0, 0, 0];
    let chunk = finalize_chunk(&bad_payload_bounds, CHUNK_HEADER_SIZE as u64, 0, true, 100);
    assert!(matches!(
        Chunk::parse(chunk, 0),
        Err(Error::InvalidMetadata(msg)) if msg.contains("metadata payload exceeds record bounds")
    ));

    // constant_pool_offset overflows i64
    let chunk = finalize_chunk(&meta_rec, CHUNK_HEADER_SIZE as u64, u64::MAX, true, 100);
    assert!(matches!(
        Chunk::parse(chunk, 0),
        Err(Error::InvalidFormat(msg)) if msg.contains("overflows i64")
    ));

    // constant_pool_offset beyond chunk length breaks cleanly
    let chunk = finalize_chunk(
        &meta_rec,
        CHUNK_HEADER_SIZE as u64,
        (CHUNK_HEADER_SIZE + meta_rec.len() + 100) as u64,
        true,
        100,
    );
    assert!(Chunk::parse(chunk, 0).is_ok());

    // constant_pool_offset points to metadata (typeId 0 != 1)
    let chunk = finalize_chunk(
        &meta_rec,
        CHUNK_HEADER_SIZE as u64,
        CHUNK_HEADER_SIZE as u64,
        true,
        100,
    );
    assert!(matches!(
        Chunk::parse(chunk, 0),
        Err(Error::InvalidFormat(msg)) if msg.contains("expected checkpoint typeId 1")
    ));

    // checkpoint cycle detection (2-node cycle)
    let cp1_off = CHUNK_HEADER_SIZE + meta_rec.len();
    let mut cp_body1 = Vec::new();
    write_i64(&mut cp_body1, 1, true);
    write_i64(&mut cp_body1, 0, true);
    write_i64(&mut cp_body1, 0, true);
    // placeholder delta to cp2: compute size of cp1 with delta = +16 (we pad body to match)
    let mut cp1_rec = Vec::new();
    let mut tmp_body = Vec::new();
    write_i64(&mut tmp_body, 1, true);
    write_i64(&mut tmp_body, 0, true);
    write_i64(&mut tmp_body, 0, true);
    write_i64(&mut tmp_body, 10, true);
    tmp_body.push(0); // checkpoint_type
    write_u32(&mut tmp_body, 0, true); // pool_count = 0
    write_sized_record(&mut cp1_rec, &tmp_body, true);
    let delta12 = i64::try_from(cp1_rec.len()).expect("small");
    cp1_rec.clear();
    tmp_body.clear();
    write_i64(&mut tmp_body, 1, true);
    write_i64(&mut tmp_body, 0, true);
    write_i64(&mut tmp_body, 0, true);
    write_i64(&mut tmp_body, delta12, true);
    tmp_body.push(0);
    write_u32(&mut tmp_body, 0, true);
    write_sized_record(&mut cp1_rec, &tmp_body, true);
    assert_eq!(i64::try_from(cp1_rec.len()).expect("small"), delta12);

    let cp2_off = cp1_off + cp1_rec.len();
    let mut cp2_body = Vec::new();
    write_i64(&mut cp2_body, 1, true);
    write_i64(&mut cp2_body, 0, true);
    write_i64(&mut cp2_body, 0, true);
    write_i64(&mut cp2_body, -delta12, true);
    cp2_body.push(0);
    write_u32(&mut cp2_body, 0, true);
    let mut cp2_rec = Vec::new();
    write_sized_record(&mut cp2_rec, &cp2_body, true);

    let mut cycle_body = meta_rec.clone();
    cycle_body.extend_from_slice(&cp1_rec);
    cycle_body.extend_from_slice(&cp2_rec);
    let cycle_chunk = finalize_chunk(
        &cycle_body,
        CHUNK_HEADER_SIZE as u64,
        cp2_off as u64,
        true,
        100,
    );
    assert!(Chunk::parse(cycle_chunk, 0).is_ok());

    // checkpoint size exceeds chunk bounds on second pass
    let mut bad_cp_body = meta_rec;
    let bad_cp_off = CHUNK_HEADER_SIZE + bad_cp_body.len();
    write_u32(&mut bad_cp_body, 50_000, true);
    write_i64(&mut bad_cp_body, 1, true); // type_id = 1
    write_i64(&mut bad_cp_body, 0, true); // ts
    write_i64(&mut bad_cp_body, 0, true); // dur
    write_i64(&mut bad_cp_body, 0, true); // delta = 0
    let bad_cp_chunk = finalize_chunk(
        &bad_cp_body,
        CHUNK_HEADER_SIZE as u64,
        bad_cp_off as u64,
        true,
        100,
    );
    assert!(matches!(
        Chunk::parse(bad_cp_chunk, 0),
        Err(Error::InvalidFormat(msg)) if msg.contains("exceeds chunk bounds")
    ));

    // Event decoding with TimestampMillis startTime and all 4 Timespan duration units
    let mut unit_meta = make_minimal_primitives_metadata();
    for (id, name, unit) in [
        (100, "example.Nanos", "NANOSECONDS"),
        (101, "example.Micros", "MICROSECONDS"),
        (102, "example.Millis", "MILLISECONDS"),
        (103, "example.Seconds", "SECONDS"),
    ] {
        unit_meta.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: Some("jdk.jfr.Event".to_string()),
            simple_type: false,
            fields: vec![
                FieldDescriptor {
                    name: "startTime".to_string(),
                    type_id: 6,
                    is_constant_pool: false,
                    dimension: 0,
                    annotations: vec![make_annotation(54, "MILLISECONDS_SINCE_EPOCH")],
                },
                FieldDescriptor {
                    name: "duration".to_string(),
                    type_id: 6,
                    is_constant_pool: false,
                    dimension: 0,
                    annotations: vec![make_annotation(55, unit)],
                },
            ],
            settings: Vec::new(),
            annotations: Vec::new(),
        });
    }
    let mut body = encode_metadata_record(&unit_meta, true);
    for (id, dur) in [(100i64, 5i64), (101, 6), (102, 7), (103, 8)] {
        let mut ev = Vec::new();
        write_i64(&mut ev, id, true);
        write_i64(&mut ev, 1_700_000_000_000, true);
        write_i64(&mut ev, dur, true);
        write_sized_record(&mut body, &ev, true);
    }
    let unit_chunk = Chunk::parse(
        finalize_chunk(&body, CHUNK_HEADER_SIZE as u64, 0, true, 0),
        0,
    )
    .expect("ok");
    let events = unit_chunk.events().expect("events");
    assert_eq!(events.len(), 4);
    assert_eq!(
        events.first().and_then(|e| e.start_time_nanos),
        Some(1_700_000_000_000_000_000)
    );
    assert_eq!(events.first().and_then(|e| e.duration_nanos), Some(5));
    assert_eq!(events.get(1).and_then(|e| e.duration_nanos), Some(6_000));
    assert_eq!(
        events.get(2).and_then(|e| e.duration_nanos),
        Some(7_000_000)
    );
    assert_eq!(
        events.get(3).and_then(|e| e.duration_nanos),
        Some(8_000_000_000)
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "covers constant pool lookup, resolution, and decode error branches"
)]
#[test]
fn constant_pool_methods_and_error_paths() {
    let mut meta = make_minimal_primitives_metadata();
    let empty_pools = ConstantPools::default();
    assert!(empty_pools.is_empty());
    assert_eq!(empty_pools.len(), 0);
    assert_eq!(empty_pools.resolve(9, 1, &meta), Value::Null);
    assert_eq!(empty_pools.resolve_string(1, &meta), None);

    // Parsed chunk pools: len, is_empty, resolve, resolve_string hit + miss
    let chunk = Chunk::parse(
        build_synthetic_chunk(true, 1_700_000_000_000_000_000, 1_000),
        0,
    )
    .expect("chunk");
    assert!(!chunk.constant_pools.is_empty());
    let pool_len = chunk.constant_pools.len();
    assert!(pool_len > 0);
    assert!(
        chunk
            .constant_pools
            .resolve_string(1, &chunk.metadata)
            .is_some()
    );
    assert_eq!(
        chunk.constant_pools.resolve_string(99_999, &chunk.metadata),
        None
    );
    assert_ne!(
        chunk.constant_pools.resolve(10, 1, &chunk.metadata),
        Value::Null
    );

    // resolve Struct when type is absent from metadata -> fallback "type#<id>"
    let unresolved = chunk.constant_pools.resolve(10, 1, &Metadata::default());
    assert!(matches!(
        unresolved,
        Value::Struct(sv) if sv.type_name == "type#10"
    ));

    // parse_checkpoint_body with unknown pool_type_id
    let mut cp_buf = Vec::new();
    write_i64(&mut cp_buf, 0, true); // ts
    write_i64(&mut cp_buf, 0, true); // dur
    write_i64(&mut cp_buf, 0, true); // delta
    cp_buf.push(0); // flags
    write_u32(&mut cp_buf, 1, true); // pool_count = 1
    write_i64(&mut cp_buf, 7777, true); // unknown pool_type_id
    write_u32(&mut cp_buf, 1, true); // entry_count = 1
    let mut pools = ConstantPools::default();
    let mut reader = BinaryReader::new(&cp_buf);
    assert!(matches!(
        pools.parse_checkpoint_body(&mut reader, &meta, true),
        Err(Error::InvalidFormat(msg)) if msg.contains("unknown type id 7777")
    ));

    // decode_field unknown type_id
    let bad_field = FieldDescriptor {
        name: "missing".to_string(),
        type_id: 8888,
        is_constant_pool: false,
        dimension: 0,
        annotations: Vec::new(),
    };
    let mut r = BinaryReader::new(&[]);
    assert!(matches!(
        pools.decode_field(&mut r, &bad_field, &meta, true),
        Err(Error::InvalidFormat(msg)) if msg.contains("unknown type id 8888")
    ));

    // decode_field cyclic struct exceeds MAX_DECODE_DEPTH (in LIB instantiation)
    meta.insert_type(TypeDescriptor {
        id: 200,
        name: "example.Cycle".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![FieldDescriptor {
            name: "self_ref".to_string(),
            type_id: 200,
            is_constant_pool: false,
            dimension: 0,
            annotations: Vec::new(),
        }],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    let cycle_field = FieldDescriptor {
        name: "c".to_string(),
        type_id: 200,
        is_constant_pool: false,
        dimension: 0,
        annotations: Vec::new(),
    };
    let mut r = BinaryReader::new(&[]);
    assert!(matches!(
        pools.decode_field(&mut r, &cycle_field, &meta, true),
        Err(Error::InvalidFormat(msg)) if msg.contains("maximum depth")
    ));

    // decode_field array length exceeds remaining bytes
    let arr_field = FieldDescriptor {
        name: "arr".to_string(),
        type_id: 5,
        is_constant_pool: false,
        dimension: 1,
        annotations: Vec::new(),
    };
    let mut arr_buf = Vec::new();
    write_u32(&mut arr_buf, 50, true);
    let mut r = BinaryReader::new(&arr_buf);
    assert!(matches!(
        pools.decode_field(&mut r, &arr_field, &meta, true),
        Err(Error::UnexpectedEof(msg)) if msg.contains("array length 50")
    ));

    // decode_field struct whose field references unknown type_id
    meta.insert_type(TypeDescriptor {
        id: 201,
        name: "example.BrokenStruct".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![FieldDescriptor {
            name: "bad".to_string(),
            type_id: 9999,
            is_constant_pool: false,
            dimension: 0,
            annotations: Vec::new(),
        }],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    let broken_field = FieldDescriptor {
        name: "s".to_string(),
        type_id: 201,
        is_constant_pool: false,
        dimension: 0,
        annotations: Vec::new(),
    };
    let mut r = BinaryReader::new(&[]);
    assert!(matches!(
        pools.decode_field(&mut r, &broken_field, &meta, true),
        Err(Error::InvalidFormat(msg)) if msg.contains("struct 'example.BrokenStruct' field 'bad'")
    ));

    // decode_field RawString::ConstantPoolRef with string_type_id == None:
    // once with java.lang.String present in id_by_name, once removed -> Value::Null
    let str_field = FieldDescriptor {
        name: "s".to_string(),
        type_id: 9,
        is_constant_pool: false,
        dimension: 0,
        annotations: Vec::new(),
    };
    let mut str_ref_buf = vec![STRING_ENCODING_CONSTANT_POOL];
    write_u64(&mut str_ref_buf, 1, true);
    let mut r1 = BinaryReader::new(&str_ref_buf);
    assert_eq!(
        pools
            .decode_field(&mut r1, &str_field, &meta, true)
            .expect("ok"),
        Value::Null
    );
    meta.id_by_name.remove("java.lang.String");
    let mut r2 = BinaryReader::new(&str_ref_buf);
    assert_eq!(
        pools
            .decode_field(&mut r2, &str_field, &meta, true)
            .expect("ok"),
        Value::Null
    );
}

#[test]
fn value_event_and_filter_accessors() {
    // value.rs: StructValue::new, StructValue::get, Value::as_bool/as_struct/as_array None arms
    let mut sv = StructValue::new("example.Box");
    assert_eq!(sv.type_name, "example.Box");
    assert_eq!(sv.get("x"), None);
    sv.fields.insert("x".to_string(), Value::Int(7));
    assert_eq!(sv.get("x"), Some(&Value::Int(7)));
    assert_eq!(Value::Int(1).as_bool(), None);
    assert_eq!(Value::Int(1).as_struct(), None);
    assert_eq!(Value::Int(1).as_array(), None);

    // event.rs: StackFrame without class name and with negative line_number
    let bare_frame = StackFrame {
        class_name: String::new(),
        method_name: "entry".to_string(),
        descriptor: "()V".to_string(),
        line_number: -1,
        bytecode_index: -1,
        frame_type: None,
    };
    assert_eq!(bare_frame.format_frame(), "entry()");
    assert_eq!(bare_frame.format_method(), "entry()");

    // StackTrace::from_struct skipping non-struct frame and handling missing method struct
    let mut st_sv = StructValue::new("jdk.types.StackTrace");
    st_sv
        .fields
        .insert("truncated".to_string(), Value::Boolean(false));
    let mut empty_frame = StructValue::new("jdk.types.StackFrame");
    empty_frame
        .fields
        .insert("lineNumber".to_string(), Value::Int(10));
    st_sv.fields.insert(
        "frames".to_string(),
        Value::Array(vec![Value::Null, Value::Struct(empty_frame)]),
    );
    let trace = StackTrace::from_struct(&st_sv).expect("trace");
    assert_eq!(trace.frames.len(), 1);
    assert_eq!(
        trace.frames.first().map(|f| f.class_name.as_str()),
        Some("")
    );

    // RecordedEvent::get_f64, end_time_nanos, referenced_thread_names, extract_thread_name osName fallback
    let mut os_thread = StructValue::new("java.lang.Thread");
    os_thread
        .fields
        .insert("javaName".to_string(), Value::String(String::new()));
    os_thread.fields.insert(
        "osName".to_string(),
        Value::String("native-worker".to_string()),
    );
    assert_eq!(extract_thread_name(&os_thread), Some("native-worker"));

    let mut nameless_thread = StructValue::new("java.lang.Thread");
    nameless_thread
        .fields
        .insert("osName".to_string(), Value::String(String::new()));
    assert_eq!(extract_thread_name(&nameless_thread), None);

    let mut fields = IndexMap::new();
    fields.insert("ratio".to_string(), Value::Double(0.75));
    fields.insert("eventThread".to_string(), Value::Struct(os_thread));
    fields.insert("otherStruct".to_string(), Value::Struct(sv));
    fields.insert("emptyThread".to_string(), Value::Struct(nameless_thread));
    let mut event = RecordedEvent {
        type_id: 100,
        type_name: "example.Metrics".to_string(),
        byte_size: 32,
        chunk_index: 0,
        start_time_nanos: Some(1_000),
        duration_nanos: Some(250),
        fields,
    };
    assert_eq!(
        event.get_f64("ratio").map(f64::to_bits),
        Some(0.75f64.to_bits())
    );
    assert_eq!(event.end_time_nanos(), Some(1_250));
    assert_eq!(event.referenced_thread_names(), vec!["native-worker"]);
    event.start_time_nanos = None;
    assert_eq!(event.end_time_nanos(), None);
}

#[test]
fn jvm_name_descriptor_and_filter_edge_cases() {
    // format_jvm_class_name all primitive arrays
    assert_eq!(format_jvm_class_name("[B"), "byte[]");
    assert_eq!(format_jvm_class_name("[C"), "char[]");
    assert_eq!(format_jvm_class_name("[D"), "double[]");
    assert_eq!(format_jvm_class_name("[F"), "float[]");
    assert_eq!(format_jvm_class_name("[I"), "int[]");
    assert_eq!(format_jvm_class_name("[J"), "long[]");
    assert_eq!(format_jvm_class_name("[S"), "short[]");
    assert_eq!(format_jvm_class_name("[Z"), "boolean[]");
    assert_eq!(
        format_jvm_class_name("[[Ljava/lang/String;"),
        "java.lang.String[][]"
    );

    // format_descriptor_params all branches including malformed and unknown codes
    assert_eq!(format_descriptor_params("no_parens"), "");
    assert_eq!(format_descriptor_params("(unclosed"), "");
    assert_eq!(format_descriptor_params("([)"), "");
    assert_eq!(
        format_descriptor_params("(BCDFIJSZ[I[Ljava/lang/String;X)V"),
        "byte, char, double, float, int, long, short, boolean, int[], String[]"
    );

    // filter.rs: EventFilter::is_empty, matches_type with both events & categories, ScrubFilter::push empty
    let empty_filter = EventFilter::default();
    assert!(empty_filter.is_empty());
    let both_filter = EventFilter {
        events: vec!["jdk.JVMInformation".to_string()],
        categories: vec!["OS".to_string()],
    };
    assert!(!both_filter.is_empty());
    let meta = Metadata::built_in_default();
    let jvm_td = meta.get_by_name("jdk.JVMInformation").expect("jvm");
    let os_td = meta.get_by_name("jdk.OSInformation").expect("os");
    let gc_td = meta.get_by_name("jdk.GarbageCollection").expect("gc");
    assert!(both_filter.matches_type(jvm_td, &meta));
    assert!(both_filter.matches_type(os_td, &meta));
    assert!(!both_filter.matches_type(gc_td, &meta));

    let mut scrub_filter = ScrubFilter::default();
    scrub_filter.push(FilterAction::Include, FilterTarget::Event, Vec::new());
    assert_eq!(scrub_filter.rules, []);
}

#[expect(
    clippy::too_many_lines,
    reason = "covers formatting helpers and text/JSON/XML edge cases"
)]
#[test]
fn format_helpers_and_text_json_xml_edge_cases() {
    let header = ChunkHeader {
        major_version: 2,
        minor_version: 1,
        chunk_size: CHUNK_HEADER_SIZE as u64,
        constant_pool_offset: 0,
        metadata_offset: 0,
        start_nanos: 0,
        duration_nanos: 0,
        start_ticks: 0,
        ticks_per_second: 1_000_000_000,
        file_state: 0,
        features: FEATURE_COMPRESSED_INTEGERS,
    };

    // timespan_to_nanos sentinels and TimespanNanos
    assert_eq!(
        timespan_to_nanos(i64::MAX, ContentType::TimespanTicks, &header),
        i64::MAX
    );
    assert_eq!(
        timespan_to_nanos(i64::MIN, ContentType::TimespanTicks, &header),
        i64::MIN
    );
    assert_eq!(
        timespan_to_nanos(123, ContentType::TimespanNanos, &header),
        123
    );

    // format_duration_text sentinels, minutes, hours, days
    assert_eq!(format_duration_text(i64::MAX, false), "Forever");
    assert_eq!(format_duration_text(i64::MIN, false), "N/A");
    assert_eq!(format_duration_text(90_000_000_000, false), "1 m 30 s");
    assert_eq!(format_duration_text(3_720_000_000_000, false), "1 h 2 m");
    assert_eq!(
        format_duration_text(2 * 86_400 * 1_000_000_000, false),
        "2 d 0 h"
    );

    // format_bytes_text sentinel, PB, EB
    assert_eq!(format_bytes_text(i64::MIN, false), "N/A");
    assert_eq!(format_bytes_text(2i64 << 50, false), "2.0 PB");
    assert_eq!(format_bytes_text(2i64 << 60, false), "2.0 EB");

    // format_iso_timestamp all precision tiers and offsets in LIB instantiation
    let utc = Region::default();
    assert_eq!(format_iso_timestamp(0, &utc), "1970-01-01T00:00Z");
    assert_eq!(
        format_iso_timestamp(1_000_000_000, &utc),
        "1970-01-01T00:00:01Z"
    );
    assert_eq!(
        format_iso_timestamp(100_000_000, &utc),
        "1970-01-01T00:00:00.100Z"
    );
    assert_eq!(
        format_iso_timestamp(120_000, &utc),
        "1970-01-01T00:00:00.000120Z"
    );
    assert_eq!(
        format_iso_timestamp(100, &utc),
        "1970-01-01T00:00:00.000000100Z"
    );
    assert_eq!(
        format_iso_timestamp(-1, &utc),
        "1969-12-31T23:59:59.999999999Z"
    );
    let plus_one = Region {
        gmt_offset_ms: 3_600_000,
        ..Region::default()
    };
    assert_eq!(format_iso_timestamp(0, &plus_one), "1970-01-01T01:00+01:00");
    let minus_one_thirty = Region {
        gmt_offset_ms: -3_630_000,
        ..Region::default()
    };
    assert_eq!(
        format_iso_timestamp(0, &minus_one_thirty),
        "1969-12-31T22:59:30-01:00:30"
    );

    // format_iso_duration: zero, exact hour, exact minute, negative mixed
    assert_eq!(format_iso_duration(0), "PT0S");
    assert_eq!(format_iso_duration(3_600_000_000_000), "PT1H");
    assert_eq!(format_iso_duration(60_000_000_000), "PT1M");
    assert_eq!(format_iso_duration(-3_661_500_000_000), "PT-1H-1M-1.5S");

    // Crafted RecordedEvent exercising text edge cases via format_event
    let mut meta = make_minimal_primitives_metadata();
    let fld = |name: &str, type_id: i64, dim: u32, anns: Vec<Annotation>| FieldDescriptor {
        name: name.to_string(),
        type_id,
        is_constant_pool: false,
        dimension: dim,
        annotations: anns,
    };
    let td = TypeDescriptor {
        id: 100,
        name: "example.FormatEdges".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("emptyArr", 5, 1, vec![]),
            fld("nums", 5, 1, vec![]),
            fld("emptyStruct", 5, 0, vec![]),
            fld("osThread", 5, 0, vec![]),
            fld("bareThread", 5, 0, vec![]),
            fld("namelessClass", 5, 0, vec![]),
            fld("bareMethod", 5, 0, vec![]),
            fld("badTrace", 5, 0, vec![]),
            fld("emptyTrace", 5, 0, vec![]),
            fld("shortTrace", 5, 0, vec![]),
            fld("tsTicksBad", 9, 0, vec![make_annotation(54, "TICKS")]),
            fld("tsTicksMin", 6, 0, vec![make_annotation(54, "TICKS")]),
            fld(
                "tsMillisBad",
                9,
                0,
                vec![make_annotation(54, "MILLISECONDS_SINCE_EPOCH")],
            ),
            fld("durBad", 9, 0, vec![make_annotation(55, "TICKS")]),
            fld("bytesBad", 9, 0, vec![make_annotation(56, "BYTES")]),
            fld("bitsBad", 9, 0, vec![make_annotation(56, "BITS")]),
            fld("pctBad", 9, 0, vec![make_annotation(57, "")]),
            fld("freqBad", 9, 0, vec![make_annotation(58, "")]),
            fld("addrBad", 9, 0, vec![make_annotation(59, "")]),
            fld("unsignedChar", 3, 0, vec![make_annotation(60, "")]),
            fld("unsignedBad", 9, 0, vec![make_annotation(60, "")]),
            fld("sciDouble", 8, 0, vec![]),
            fld("surrogateChar", 3, 0, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    };
    meta.insert_type(td.clone());
    let chunk = Chunk::parse(
        finalize_chunk(
            &encode_metadata_record(&meta, true),
            CHUNK_HEADER_SIZE as u64,
            0,
            true,
            0,
        ),
        0,
    )
    .expect("chunk");

    let mut os_thread = StructValue::new("java.lang.Thread");
    os_thread
        .fields
        .insert("osName".to_string(), Value::String("os-only".to_string()));
    os_thread
        .fields
        .insert("osThreadId".to_string(), Value::Long(77));

    let mut bare_thread = StructValue::new("java.lang.Thread");
    bare_thread
        .fields
        .insert("javaName".to_string(), Value::String("bare".to_string()));

    let nameless_class = StructValue::new("java.lang.Class");
    let mut bare_method = StructValue::new("jdk.types.Method");
    bare_method
        .fields
        .insert("name".to_string(), Value::String("run".to_string()));
    bare_method
        .fields
        .insert("descriptor".to_string(), Value::String("()V".to_string()));

    let bad_trace = StructValue::new("jdk.types.StackTrace");
    let mut empty_trace = StructValue::new("jdk.types.StackTrace");
    empty_trace
        .fields
        .insert("frames".to_string(), Value::Array(Vec::new()));
    let mut short_trace = StructValue::new("jdk.types.StackTrace");
    short_trace
        .fields
        .insert("truncated".to_string(), Value::Boolean(false));
    let mut one_frame = StructValue::new("jdk.types.StackFrame");
    one_frame
        .fields
        .insert("method".to_string(), Value::Struct(bare_method.clone()));
    one_frame
        .fields
        .insert("lineNumber".to_string(), Value::Int(12));
    short_trace.fields.insert(
        "frames".to_string(),
        Value::Array(vec![Value::Struct(one_frame)]),
    );

    let mut fields = IndexMap::new();
    fields.insert("emptyArr".to_string(), Value::Array(Vec::new()));
    fields.insert(
        "nums".to_string(),
        Value::Array(vec![Value::Int(1), Value::Int(2)]),
    );
    fields.insert(
        "emptyStruct".to_string(),
        Value::Struct(StructValue::new("example.Empty")),
    );
    fields.insert("osThread".to_string(), Value::Struct(os_thread));
    fields.insert("bareThread".to_string(), Value::Struct(bare_thread));
    fields.insert("namelessClass".to_string(), Value::Struct(nameless_class));
    fields.insert("bareMethod".to_string(), Value::Struct(bare_method));
    fields.insert("badTrace".to_string(), Value::Struct(bad_trace));
    fields.insert("emptyTrace".to_string(), Value::Struct(empty_trace));
    fields.insert("shortTrace".to_string(), Value::Struct(short_trace));
    for key in [
        "tsTicksBad",
        "tsMillisBad",
        "durBad",
        "bytesBad",
        "bitsBad",
        "pctBad",
        "freqBad",
        "addrBad",
        "unsignedBad",
    ] {
        fields.insert(key.to_string(), Value::String("bad".to_string()));
    }
    fields.insert("tsTicksMin".to_string(), Value::Long(i64::MIN));
    fields.insert("unsignedChar".to_string(), Value::Char(65));
    fields.insert("sciDouble".to_string(), Value::Double(1e8));
    fields.insert("surrogateChar".to_string(), Value::Char(0xD800));

    let ev = RecordedEvent {
        type_id: 100,
        type_name: "example.FormatEdges".to_string(),
        byte_size: 100,
        chunk_index: 0,
        start_time_nanos: None,
        duration_nanos: None,
        fields,
    };
    let text = format_event(&ev, Some(&td), &chunk, &PrintOptions::default());
    assert!(text.contains("emptyArr = []"));
    assert!(text.contains("nums = [\n"));
    assert!(text.contains("emptyStruct = {}"));
    assert!(text.contains("osThread = \"os-only\" (osThreadId = 77)"));
    assert!(text.contains("bareThread = \"bare\"\n"));
    assert!(text.contains("namelessClass = N/A (classLoader = bootstrap)"));
    assert!(text.contains("bareMethod = run()"));
    assert!(text.contains("badTrace = []"));
    assert!(text.contains("emptyTrace = []"));
    assert!(text.contains("unsignedChar = 65"));
    assert!(text.contains("unsignedBad = N/A"));
    assert!(text.contains("sciDouble = 1.0E8"));
    assert!(text.contains("surrogateChar = \\ud800"));

    // Binary chunk exercising JSON & XML arrays, Byte, Short, surrogate Char, Unsigned, control chars
    let mut rec_meta = make_minimal_primitives_metadata();
    rec_meta.insert_type(TypeDescriptor {
        id: 101,
        name: "example.Structured".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("nums", 5, 1, vec![]),
            fld("b", 2, 0, vec![]),
            fld("s", 4, 0, vec![]),
            fld("c", 3, 0, vec![]),
            fld("u", 2, 0, vec![make_annotation(60, "")]),
            fld("ctrl", 9, 0, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    let mut body = encode_metadata_record(&rec_meta, true);
    let mut ev_body = Vec::new();
    write_i64(&mut ev_body, 101, true);
    write_u32(&mut ev_body, 2, true); // nums len = 2
    write_i32(&mut ev_body, 10, true);
    write_i32(&mut ev_body, 20, true);
    ev_body.push(7); // byte
    write_u64(&mut ev_body, 300, true); // short
    write_u64(&mut ev_body, 0xD800, true); // char lone surrogate
    ev_body.push(0xFF); // unsigned byte -> 255
    write_string(&mut ev_body, Some("\x01\x1fok"), true); // control chars
    write_sized_record(&mut body, &ev_body, true);

    let recording =
        Recording::from_bytes(&finalize_chunk(&body, CHUNK_HEADER_SIZE as u64, 0, true, 0))
            .expect("recording");

    let mut json_out = String::new();
    format_events(
        &recording,
        &PrintOptions {
            format: OutputFormat::Json,
            ..PrintOptions::default()
        },
        &mut json_out,
    )
    .expect("json");
    assert!(json_out.contains("[10, 20]"));
    assert!(json_out.contains("\"u\": 255"));
    assert!(json_out.contains("\\u0001\\u001fok"));
    assert!(json_out.contains("\\\\ud800"));

    let mut xml_out = String::new();
    format_events(
        &recording,
        &PrintOptions {
            format: OutputFormat::Xml,
            ..PrintOptions::default()
        },
        &mut xml_out,
    )
    .expect("xml");
    assert!(xml_out.contains("<array name=\"nums\">"));
    assert!(xml_out.contains("<value name=\"b\">7</value>"));
    assert!(xml_out.contains("<value name=\"s\">300</value>"));
    assert!(xml_out.contains("<value name=\"c\">\\ud800</value>"));
    assert!(xml_out.contains("<value name=\"u\">255</value>"));
}

struct TestMetaElem {
    name: &'static str,
    attrs: Vec<(&'static str, &'static str)>,
    children: Vec<Self>,
}

fn collect_test_meta_strings<'a>(elem: &'a TestMetaElem, pool: &mut IndexMap<&'a str, u32>) {
    let len = u32::try_from(pool.len()).unwrap_or(0);
    pool.entry(elem.name).or_insert(len);
    for &(k, v) in &elem.attrs {
        let len = u32::try_from(pool.len()).unwrap_or(0);
        pool.entry(k).or_insert(len);
        let len = u32::try_from(pool.len()).unwrap_or(0);
        pool.entry(v).or_insert(len);
    }
    for c in &elem.children {
        collect_test_meta_strings(c, pool);
    }
}

fn write_test_meta_elem(
    out: &mut Vec<u8>,
    elem: &TestMetaElem,
    pool: &IndexMap<&str, u32>,
    compressed: bool,
) {
    write_u32(out, pool.get(elem.name).copied().unwrap_or(0), compressed);
    write_u32(
        out,
        u32::try_from(elem.attrs.len()).unwrap_or(0),
        compressed,
    );
    for &(k, v) in &elem.attrs {
        write_u32(out, pool.get(k).copied().unwrap_or(0), compressed);
        write_u32(out, pool.get(v).copied().unwrap_or(0), compressed);
    }
    write_u32(
        out,
        u32::try_from(elem.children.len()).unwrap_or(0),
        compressed,
    );
    for c in &elem.children {
        write_test_meta_elem(out, c, pool, compressed);
    }
}

fn encode_test_meta_tree(root: &TestMetaElem, compressed: bool) -> Vec<u8> {
    let mut pool: IndexMap<&str, u32> = IndexMap::new();
    collect_test_meta_strings(root, &mut pool);
    let mut out = Vec::new();
    write_u32(&mut out, u32::try_from(pool.len()).unwrap_or(0), compressed);
    for s in pool.keys() {
        write_string(&mut out, Some(s), compressed);
    }
    write_test_meta_elem(&mut out, root, &pool, compressed);
    out
}

fn wrap_meta_depth(leaf: TestMetaElem, depth: usize) -> TestMetaElem {
    let mut cur = leaf;
    for _ in 0..depth {
        cur = TestMetaElem {
            name: "wrap",
            attrs: Vec::new(),
            children: vec![cur],
        };
    }
    cur
}

#[expect(
    clippy::too_many_lines,
    reason = "covers metadata round-trip, formatting, and parser error/depth branches"
)]
#[test]
fn metadata_round_trip_formatting_and_error_cases() {
    let mut meta = make_minimal_primitives_metadata();

    // Annotation::array_values empty when only non-value key present
    let mut named_vals = IndexMap::new();
    named_vals.insert("key".to_string(), "val".to_string());
    let named_ann = Annotation {
        type_id: 61,
        values: named_vals,
    };
    assert_eq!(named_ann.array_values(), Vec::<String>::new());

    let empty_ann = Annotation {
        type_id: 60,
        values: IndexMap::new(),
    };
    let unknown_ann = Annotation {
        type_id: 9999,
        values: IndexMap::new(),
    };

    // Simple type (no superType) + Event type with settings (with & without defaultValue),
    // constant_pool field, array field, unknown annotation, empty annotation, named annotation,
    // Timespan NANOSECONDS, and escaped Description
    meta.insert_type(TypeDescriptor {
        id: 14,
        name: "jdk.types.Symbol".to_string(),
        super_type: None,
        simple_type: true,
        fields: vec![FieldDescriptor {
            name: "string".to_string(),
            type_id: 9,
            is_constant_pool: false,
            dimension: 0,
            annotations: Vec::new(),
        }],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 100,
        name: "example.MetaTest".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            FieldDescriptor {
                name: "delay".to_string(),
                type_id: 6,
                is_constant_pool: false,
                dimension: 0,
                annotations: vec![
                    unknown_ann.clone(),
                    make_annotation(52, "Line1\nLine2\r\t\"quoted\"\\slash"),
                    make_annotation(55, "NANOSECONDS"),
                    empty_ann,
                    named_ann,
                ],
            },
            FieldDescriptor {
                name: "sym".to_string(),
                type_id: 14,
                is_constant_pool: true,
                dimension: 0,
                annotations: Vec::new(),
            },
            FieldDescriptor {
                name: "items".to_string(),
                type_id: 5,
                is_constant_pool: false,
                dimension: 1,
                annotations: Vec::new(),
            },
        ],
        settings: vec![
            SettingDescriptor {
                name: "threshold".to_string(),
                type_id: 9,
                default_value: Some("10 ms".to_string()),
                annotations: vec![make_annotation(51, "Threshold")],
            },
            SettingDescriptor {
                name: "enabled".to_string(),
                type_id: 9,
                default_value: None,
                annotations: Vec::new(),
            },
        ],
        annotations: vec![unknown_ann, make_annotation(52, "Event desc")],
    });

    // Round-trip via to_binary in LIB instantiation
    for compressed in [true, false] {
        let bin = meta.to_binary(compressed);
        let parsed = Metadata::parse(&bin, compressed).expect("round-trip");
        let td = parsed.get_by_name("example.MetaTest").expect("type");
        assert_eq!(td.description(&parsed), Some("Event desc"));
        let delay = td.field("delay").expect("delay");
        assert_eq!(
            delay.description(&parsed),
            Some("Line1\nLine2\r\t\"quoted\"\\slash")
        );
        assert_eq!(
            delay.content_type(&parsed),
            Some(ContentType::TimespanNanos)
        );
    }

    // format_metadata covers unknown annotation, empty @Unsigned, @CustomAnn(key = "val"), int[], escaping
    let formatted = format_metadata(&meta, &EventFilter::default());
    assert!(formatted.contains("@Unsigned"));
    assert!(formatted.contains("@CustomAnn(key = \"val\")"));
    assert!(formatted.contains("int[] items;"));
    assert!(formatted.contains("Line1\\nLine2\\r\\t\\\"quoted\\\"\\\\slash"));

    // Binary metadata parser edge cases: unknown attrs, incomplete class/field/setting/annotation,
    // unknown class child, non-annotation child, and extension skipping
    let weird_tree = TestMetaElem {
        name: "root",
        attrs: vec![("extra", "1")],
        children: vec![
            TestMetaElem {
                name: "region",
                attrs: vec![("locale", "en_US"), ("extra", "1")],
                children: Vec::new(),
            },
            TestMetaElem {
                name: "class",
                attrs: vec![("extra", "1")], // missing id & name
                children: Vec::new(),
            },
            TestMetaElem {
                name: "class",
                attrs: vec![("id", "7"), ("name", "example.Weird"), ("extra", "1")],
                children: vec![
                    TestMetaElem {
                        name: "field",
                        attrs: vec![("name", "no_class")],
                        children: Vec::new(),
                    },
                    TestMetaElem {
                        name: "setting",
                        attrs: vec![("name", "no_class")],
                        children: Vec::new(),
                    },
                    TestMetaElem {
                        name: "annotation",
                        attrs: vec![("value", "no_class")],
                        children: Vec::new(),
                    },
                    TestMetaElem {
                        name: "unknownChild",
                        attrs: Vec::new(),
                        children: Vec::new(),
                    },
                    TestMetaElem {
                        name: "field",
                        attrs: vec![("name", "ok"), ("class", "6")],
                        children: vec![
                            TestMetaElem {
                                name: "notAnnotation",
                                attrs: Vec::new(),
                                children: Vec::new(),
                            },
                            TestMetaElem {
                                name: "annotation",
                                attrs: vec![("class", "51"), ("value", "Ok")],
                                children: vec![TestMetaElem {
                                    name: "ext",
                                    attrs: vec![("k", "v")],
                                    children: vec![TestMetaElem {
                                        name: "sub",
                                        attrs: Vec::new(),
                                        children: Vec::new(),
                                    }],
                                }],
                            },
                        ],
                    },
                ],
            },
        ],
    };
    let parsed_weird =
        Metadata::parse(&encode_test_meta_tree(&weird_tree, true), true).expect("weird ok");
    assert!(parsed_weird.get_by_name("example.Weird").is_some());

    // Depth limits in parse_element, parse_class_child, parse_annotation_child, and skip_element
    let deep_elem = wrap_meta_depth(
        TestMetaElem {
            name: "leaf",
            attrs: Vec::new(),
            children: Vec::new(),
        },
        66,
    );
    assert!(matches!(
        Metadata::parse(&encode_test_meta_tree(&deep_elem, true), true),
        Err(Error::InvalidMetadata(msg)) if msg.contains("element nesting")
    ));

    let deep_class_child = wrap_meta_depth(
        TestMetaElem {
            name: "class",
            attrs: vec![("id", "1"), ("name", "a")],
            children: vec![TestMetaElem {
                name: "field",
                attrs: Vec::new(),
                children: Vec::new(),
            }],
        },
        64,
    );
    assert!(matches!(
        Metadata::parse(&encode_test_meta_tree(&deep_class_child, true), true),
        Err(Error::InvalidMetadata(msg)) if msg.contains("class child nesting")
    ));

    let deep_ann_child = wrap_meta_depth(
        TestMetaElem {
            name: "class",
            attrs: vec![("id", "1"), ("name", "a")],
            children: vec![TestMetaElem {
                name: "field",
                attrs: vec![("name", "f"), ("class", "6")],
                children: vec![TestMetaElem {
                    name: "annotation",
                    attrs: vec![("class", "51")],
                    children: Vec::new(),
                }],
            }],
        },
        63,
    );
    assert!(matches!(
        Metadata::parse(&encode_test_meta_tree(&deep_ann_child, true), true),
        Err(Error::InvalidMetadata(msg)) if msg.contains("annotation nesting")
    ));

    // skip_element at depth > MAX_METADATA_DEPTH returns Ok(()) cleanly
    let deep_skip = wrap_meta_depth(
        TestMetaElem {
            name: "class",
            attrs: vec![("id", "1"), ("name", "a")],
            children: vec![TestMetaElem {
                name: "field",
                attrs: vec![("name", "f"), ("class", "6")],
                children: vec![TestMetaElem {
                    name: "annotation",
                    attrs: vec![("class", "51")],
                    children: vec![TestMetaElem {
                        name: "ext",
                        attrs: Vec::new(),
                        children: Vec::new(),
                    }],
                }],
            }],
        },
        62,
    );
    assert!(Metadata::parse(&encode_test_meta_tree(&deep_skip, true), true).is_ok());
}

#[expect(
    clippy::too_many_lines,
    reason = "covers JFC conditions, merge, control resolution, and XML parser errors"
)]
#[test]
fn jfc_conditions_merge_settings_and_xml_errors() {
    // ConditionExpr::evaluate directly (equal, notEqual, And, Or, Not, missing)
    let mut env = HashMap::new();
    env.insert("mode".to_string(), "high".to_string());
    let eq = ConditionExpr::Test {
        name: "mode".to_string(),
        operator: "equal".to_string(),
        value: "high".to_string(),
    };
    let neq = ConditionExpr::Test {
        name: "mode".to_string(),
        operator: "notEqual".to_string(),
        value: "low".to_string(),
    };
    let missing = ConditionExpr::Test {
        name: "absent".to_string(),
        operator: "equal".to_string(),
        value: "x".to_string(),
    };
    assert!(eq.evaluate(&env));
    assert!(neq.evaluate(&env));
    assert!(!missing.evaluate(&env));
    assert!(ConditionExpr::And(vec![eq.clone(), neq]).evaluate(&env));
    assert!(ConditionExpr::Or(vec![missing, eq.clone()]).evaluate(&env));
    assert!(!ConditionExpr::Not(Box::new(eq)).evaluate(&env));

    // Configuration::default and normalize_timespan edge cases
    assert_eq!(Configuration::default(), Configuration::empty());
    assert_eq!(normalize_timespan("12345"), "12345");
    assert_eq!(normalize_timespan("abc"), "abc");
    assert_eq!(normalize_timespan("10foo"), "10foo");

    // Configuration::merge overriding existing non-condition control, appending new control & condition
    let mut base = built_in_default_jfc();
    let other_xml = r#"<configuration version="2.0" label="Other">
        <control>
            <flag name="class-loading" label="Class Loading Override">true</flag>
            <flag name="extra-flag" label="Extra">false</flag>
            <condition name="gc-enabled-all" true="true" false="false">
                <test name="gc" operator="equal" value="high"/>
            </condition>
        </control>
    </configuration>"#;
    let other = Configuration::parse_xml(other_xml).expect("other");
    base.merge(other);
    assert!(base.controls.iter().any(|c| matches!(
        c,
        ControlElement::Flag { name, value: true, .. } if name == "class-loading"
    )));
    assert!(base.controls.iter().any(|c| matches!(
        c,
        ControlElement::Flag { name, .. } if name == "extra-flag"
    )));

    // set_option on non-timespan Text control
    assert!(
        base.set_option("method-timing", "java.lang.String::length")
            .is_ok()
    );

    // set_event_setting full LIB coverage: simple-name lookup, missing setting error, add & update
    let (ev_name, _, old, new_val) = base
        .set_event_setting("ThreadStart", "enabled", "false", false)
        .expect("simple name lookup");
    assert_eq!(ev_name, "jdk.ThreadStart");
    assert_eq!(old.as_deref(), Some("true"));
    assert_eq!(new_val, "false");
    assert!(
        base.set_event_setting("jdk.ThreadStart", "nonexistent", "1", false)
            .is_err()
    );
    assert!(
        base.set_event_setting("com.example.NoSuch", "enabled", "true", false)
            .is_err()
    );
    assert!(
        base.set_event_setting("com.example.New", "threshold", "5ms", true)
            .is_ok()
    );

    // resolve_control edge cases: cyclic condition, selection fallback to first option, undefined test var
    let edge_ctrl_xml = r#"<configuration version="2.0" label="Edge">
        <unknown>ignored</unknown>
        <event name="example.E">
            <setting/>
            <setting name="cyc" control="c1">init</setting>
            <setting name="sel" control="s1">init</setting>
            <setting name="undef" control="c_undef">init</setting>
            <setting name="note"><!-- comment -->text</setting>
        </event>
        <control>
            <unknownStart></unknownStart>
            <unknownEmpty/>
            <flag name="emptyFlagNoLabel"/>
            <flag/>
            <text name="emptyTextNoLabel"/>
            <text/>
            <flag name="flagNoLabel">true</flag>
            <selection name="s1" default="missing">
                <option name="first">fallback_val</option>
            </selection>
            <condition name="c1" true="1">
                <test name="c1" operator="equal" value="1"/>
            </condition>
            <condition name="c_undef" true="yes" false="no">
                <test name="no_such_ctrl" operator="equal" value="1"/>
            </condition>
            <condition name="c_empty" false="no"></condition>
            <condition name="c_multi" true="yes">
                <test name="flagNoLabel" value="true"></test>
                <test name="s1" operator="notEqual" value="other"/>
                <not></not>
                <ignoredTag></ignoredTag>
            </condition>
        </control>
    </configuration>"#;
    let mut edge_cfg = Configuration::parse_xml(edge_ctrl_xml).expect("edge xml");
    let _ = edge_cfg.apply_controls();
    let edge_ev = edge_cfg.events.get("example.E").expect("example.E");
    assert_eq!(
        edge_ev.settings.get("sel").map(|s| s.value.as_str()),
        Some("fallback_val")
    );
    assert_eq!(
        edge_ev.settings.get("note").map(|s| s.value.as_str()),
        Some("text")
    );
    // Serialize empty condition without true_value or expr
    let serialized = edge_cfg.to_xml();
    assert!(serialized.contains("<condition name=\"c_empty\" false=\"no\">"));
    let _ = SettingValue {
        value: String::new(),
        control: None,
    };

    // XML error paths across all JFC block parsers
    let deep_not = format!(
        "<configuration version=\"2.0\"><control><condition name=\"c\" true=\"1\">{0}<test name=\"x\" value=\"y\"/>{1}</condition></control></configuration>",
        "<not>".repeat(70),
        "</not>".repeat(70)
    );
    let invalid_xmls = [
        "<configuration version=\"2.0\"></wrong>",
        "<configuration version=\"2.0\"><event></event></configuration>",
        "<configuration version=\"2.0\"><event name=\"e\"><setting>v</setting></event></configuration>",
        "<configuration version=\"2.0\"><event name=\"e\"></wrong></configuration>",
        "<configuration version=\"2.0\"><control></wrong></configuration>",
        "<configuration version=\"2.0\"><control><selection></selection></control></configuration>",
        "<configuration version=\"2.0\"><control><selection name=\"s\"></wrong></control></configuration>",
        "<configuration version=\"2.0\"><control><selection name=\"s\">",
        "<configuration version=\"2.0\"><control><flag>true</flag></control></configuration>",
        "<configuration version=\"2.0\"><control><text>hi</text></control></configuration>",
        "<configuration version=\"2.0\"><event name=\"e\"><setting name=\"s\"></wrong></event></configuration>",
        "<configuration version=\"2.0\"><control><condition></condition></control></configuration>",
        "<configuration version=\"2.0\"><control><condition name=\"c\"></wrong></control></configuration>",
        deep_not.as_str(),
    ];
    for xml in invalid_xmls {
        assert!(
            Configuration::parse_xml(xml).is_err(),
            "expected error for: {xml}"
        );
    }
}

#[test]
fn operations_and_leb128_edge_cases() {
    let tmp = create_tempdir().expect("tempdir");

    // summarize with unknown record type_id -> "type#999"
    let meta = make_minimal_primitives_metadata();
    let mut body = encode_metadata_record(&meta, true);
    let mut raw_ev = Vec::new();
    write_i64(&mut raw_ev, 999, true);
    write_i64(&mut raw_ev, 0, true);
    write_sized_record(&mut body, &raw_ev, true);
    let rec = Recording::from_bytes(&finalize_chunk(&body, CHUNK_HEADER_SIZE as u64, 0, true, 0))
        .expect("rec");
    let summary = summarize(&rec).expect("summary");
    assert!(summary.event_types.iter().any(|e| e.name == "type#999"));

    // disassemble edge cases: max_chunks=0, max_size=0, default (None, None), oversized max_size
    let c1 = build_synthetic_chunk(true, 100, 1);
    let c2 = build_synthetic_chunk(true, 200, 1);
    let two_chunk_path = tmp.path().join("two.jfr");
    std::fs::write(&two_chunk_path, [c1.as_slice(), c2.as_slice()].concat()).expect("write");

    assert!(matches!(
        disassemble(
            &two_chunk_path,
            &DisassembleOptions {
                output_dir: tmp.path().join("d1"),
                max_chunks: Some(0),
                max_size: None,
            },
        ),
        Err(Error::InvalidArgument(msg)) if msg.contains("at least 1")
    ));
    assert!(matches!(
        disassemble(
            &two_chunk_path,
            &DisassembleOptions {
                output_dir: tmp.path().join("d2"),
                max_chunks: None,
                max_size: Some(0),
            },
        ),
        Err(Error::InvalidArgument(msg)) if msg.contains("greater than 0")
    ));
    assert!(matches!(
        disassemble(
            &two_chunk_path,
            &DisassembleOptions {
                output_dir: tmp.path().join("d3"),
                max_chunks: None,
                max_size: None,
            },
        ),
        Err(Error::InvalidArgument(msg)) if msg.contains("doesn't exceed max chunks (5)")
    ));
    assert!(matches!(
        disassemble(
            &two_chunk_path,
            &DisassembleOptions {
                output_dir: tmp.path().join("d4"),
                max_chunks: None,
                max_size: Some(10_000_000),
            },
        ),
        Err(Error::InvalidArgument(msg)) if msg.contains("does not exceed disassemble limits")
    ));

    // parse_byte_size & default_scrub_output_path in LIB
    assert!(parse_byte_size("MB").is_err());
    assert!(parse_byte_size("99999999999999999GB").is_err());
    assert_eq!(
        default_scrub_output_path(Path::new("/tmp/recording")),
        PathBuf::from("/tmp/recording-scrubbed.jfr")
    );

    // assemble Io error (non-AlreadyExists) when writing into a read-only directory on Unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let repo = tmp.path().join("ro_repo");
        let ro_out_dir = tmp.path().join("ro_dir");
        std::fs::create_dir_all(&repo).expect("repo");
        std::fs::create_dir_all(&ro_out_dir).expect("ro_dir");
        std::fs::write(repo.join("c.jfr"), &c1).expect("chunk");
        std::fs::set_permissions(&ro_out_dir, std::fs::Permissions::from_mode(0o555))
            .expect("chmod 555");
        let res = assemble(&repo, &ro_out_dir.join("out.jfr"));
        std::fs::set_permissions(&ro_out_dir, std::fs::Permissions::from_mode(0o755))
            .expect("chmod 755");
        if res.is_err() {
            assert!(matches!(res, Err(Error::Io(_))));
        }
    }

    // leb128 LIB: write_sized_record boundary requiring size_len adjustment (16_382) & read_bytes overflow
    let body_16382 = vec![0xABu8; 16_382];
    let mut encoded = Vec::new();
    write_sized_record(&mut encoded, &body_16382, true);
    let mut reader = BinaryReader::new(&encoded);
    assert_eq!(
        usize::try_from(reader.read_u32(true).expect("size")).expect("usize"),
        encoded.len()
    );
    assert!(matches!(
        reader.read_bytes(usize::MAX),
        Err(Error::InvalidFormat(msg)) if msg.contains("length overflow")
    ));
}

#[expect(
    clippy::too_many_lines,
    reason = "constructs synthetic recordings covering remaining view rendering and formatting paths"
)]
#[test]
fn views_render_formatting_and_empty_edge_cases() {
    // 1. Chunk with ZERO event types -> exercises empty branches across views & types "(none)"
    let empty_meta = make_minimal_primitives_metadata();
    let empty_rec = Recording::from_bytes(&finalize_chunk(
        &encode_metadata_record(&empty_meta, true),
        CHUNK_HEADER_SIZE as u64,
        0,
        true,
        1_700_000_000_000_000_000,
    ))
    .expect("empty rec");
    let opts = ViewOptions::default();
    let types_out = render_view(&empty_rec, "types", &opts).expect("types");
    assert!(types_out.contains("(none)"));
    for view in [
        "jvm-information",
        "system-information",
        "gc-configuration",
        "allocation-by-class",
        "thread-allocation",
        "environment-variables",
        "jvm-flags",
        "latencies-by-type",
        "gc",
    ] {
        let out = render_view(&empty_rec, view, &opts).expect(view);
        assert!(out.contains("No events found."), "{view}: {out}");
    }

    // 2. Chunk with ONLY VirtualizationInformation (no OS/CPU/PhysicalMemory) & 0-weight allocation
    let mut virt_meta = make_minimal_primitives_metadata();
    let fld = |name: &str, type_id: i64, dim: u32, anns: Vec<Annotation>| FieldDescriptor {
        name: name.to_string(),
        type_id,
        is_constant_pool: false,
        dimension: dim,
        annotations: anns,
    };
    virt_meta.insert_type(TypeDescriptor {
        id: 100,
        name: "jdk.VirtualizationInformation".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("name", 9, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    virt_meta.insert_type(TypeDescriptor {
        id: 101,
        name: "jdk.ObjectAllocationSample".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("weight", 6, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    let mut vbody = encode_metadata_record(&virt_meta, true);
    let mut ev1 = Vec::new();
    write_i64(&mut ev1, 100, true);
    write_string(&mut ev1, Some("KVM"), true);
    write_sized_record(&mut vbody, &ev1, true);
    let mut ev2 = Vec::new();
    write_i64(&mut ev2, 101, true);
    write_i64(&mut ev2, 0, true);
    write_sized_record(&mut vbody, &ev2, true);
    let virt_rec = Recording::from_bytes(&finalize_chunk(
        &vbody,
        CHUNK_HEADER_SIZE as u64,
        0,
        true,
        1_700_000_000_000_000_000,
    ))
    .expect("virt rec");
    let sys_out = render_view(&virt_rec, "system-information", &opts).expect("sys");
    assert!(sys_out.contains("KVM"));
    let zero_alloc = render_view(&virt_rec, "allocation-by-class", &opts).expect("zero alloc");
    assert!(zero_alloc.contains("0.00%"));

    // 3. Rich synthetic chunk covering all remaining view/render.rs, view/formatting.rs, view.rs paths
    let mut meta = make_minimal_primitives_metadata();
    meta.insert_type(TypeDescriptor {
        id: 11,
        name: "java.lang.Class".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![fld("name", 9, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 13,
        name: "jdk.types.Method".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("type", 11, 0, vec![]),
            fld("name", 9, 0, vec![]),
            fld("descriptor", 9, 0, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 22,
        name: "jdk.types.StackFrame".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![
            fld("method", 13, 0, vec![]),
            fld("lineNumber", 5, 0, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 12,
        name: "jdk.types.StackTrace".to_string(),
        super_type: None,
        simple_type: false,
        fields: vec![fld("truncated", 1, 0, vec![]), fld("frames", 22, 1, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });

    // Event types (count not divisible by 3 -> exercises render_types_view L187)
    meta.insert_type(TypeDescriptor {
        id: 100,
        name: "jdk.CPUTimeStampCounter".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("fastTimeEnabled", 1, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 101,
        name: "jdk.InitialEnvironmentVariable".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("key", 9, 0, vec![]), fld("value", 9, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 102,
        name: "jdk.Deoptimization".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("reason", 9, 0, vec![]), fld("method", 13, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 103,
        name: "jdk.Deoptimization".to_string(), // second schema variant? Use separate id -> wait id_by_name overwrites, fine, use distinct id for float reason below!
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("reason", 7, 0, vec![])], // float reason & no method -> hits closure@104 & formatting L273
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 104,
        name: "jdk.JavaExceptionThrow".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("thrownClass", 11, 0, vec![]),
            fld("message", 9, 0, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 105,
        name: "jdk.JVMInformation".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("jvmName", 9, 0, vec![])], // missing jvmStartTime & pid -> hits closures 233, 239
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 106,
        name: "jdk.ExecutionSample".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("stackTrace", 12, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 107,
        name: "jdk.ObjectAllocationInNewTLAB".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("objectClass", 11, 0, vec![]),
            fld("tlabSize", 6, 0, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 108,
        name: "jdk.ObjectAllocationInNewTLAB".to_string(), // no tlabSize -> falls back to allocationSize
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("objectClass", 11, 0, vec![]),
            fld("allocationSize", 6, 0, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 109,
        name: "jdk.GCConfiguration".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("youngCollector", 9, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 110,
        name: "example.EmptyFields".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: Vec::new(),
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 111,
        name: "example.ManyCols".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: (0..10)
            .map(|n| fld(&format!("col{n}"), 9, 0, vec![]))
            .collect(),
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 112,
        name: "example.CellTypes".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            fld("startTime", 9, 0, vec![]), // non-i64 startTime -> start_time_nanos is None ("N/A")
            fld("tsMin", 6, 0, vec![make_annotation(54, "TICKS")]),
            fld("tsVal", 6, 0, vec![make_annotation(54, "TICKS")]),
            fld("tsBad", 9, 0, vec![make_annotation(54, "TICKS")]),
            fld(
                "tsMsBad",
                9,
                0,
                vec![make_annotation(54, "MILLISECONDS_SINCE_EPOCH")],
            ),
            fld("minInt", 5, 0, vec![]),
            fld("surrogate", 3, 0, vec![]),
            fld("unnamedCls", 11, 0, vec![]),
            fld("meth", 13, 0, vec![]),
            fld("arr", 5, 1, vec![]),
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 113,
        name: "example.Unused".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("x", 5, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });

    let mut body = encode_metadata_record(&meta, true);

    // 100: CPUTimeStampCounter
    let mut b = Vec::new();
    write_i64(&mut b, 100, true);
    b.push(1);
    write_sized_record(&mut body, &b, true);

    // 101: InitialEnvironmentVariable
    b.clear();
    write_i64(&mut b, 101, true);
    write_string(&mut b, Some("HOME"), true);
    write_string(&mut b, Some("/root"), true);
    write_sized_record(&mut body, &b, true);

    // 102: 2x Deoptimization (distinct reasons for tie-breaker, one with method, one with Null reason)
    for (reason, cls, mname) in [
        (Some("unstable_if"), "a/Foo", "bar"),
        (None, "b/Baz", "qux"),
    ] {
        b.clear();
        write_i64(&mut b, 102, true);
        write_string(&mut b, reason, true);
        write_string(&mut b, Some(cls), true);
        write_string(&mut b, Some(mname), true);
        write_string(&mut b, Some("()V"), true);
        write_sized_record(&mut body, &b, true);
    }

    // 103: Deoptimization with float reason & no method
    b.clear();
    write_i64(&mut b, 103, true);
    b.extend_from_slice(&1.5f32.to_be_bytes());
    write_sized_record(&mut body, &b, true);

    // 104: JavaExceptionThrow: one with empty message and null class name, one with message
    b.clear();
    write_i64(&mut b, 104, true);
    write_string(&mut b, None, true);
    write_string(&mut b, Some(""), true);
    write_sized_record(&mut body, &b, true);

    b.clear();
    write_i64(&mut b, 104, true);
    write_string(&mut b, Some("java/lang/IllegalStateException"), true);
    write_string(&mut b, Some("boom"), true);
    write_sized_record(&mut body, &b, true);

    // 105: JVMInformation without jvmStartTime / pid
    b.clear();
    write_i64(&mut b, 105, true);
    write_string(&mut b, Some("Ristretto"), true);
    write_sized_record(&mut body, &b, true);

    // 106: ExecutionSample: 2 distinct methods (count=1 tie-breaker) + 1 empty stack trace (top_frame_label N/A)
    for (cls, mname) in [("a/Alpha", "run"), ("b/Beta", "run")] {
        b.clear();
        write_i64(&mut b, 106, true);
        b.push(0); // truncated = false
        write_u32(&mut b, 1, true); // 1 frame
        write_string(&mut b, Some(cls), true);
        write_string(&mut b, Some(mname), true);
        write_string(&mut b, Some("()V"), true);
        write_i32(&mut b, 1, true);
        write_sized_record(&mut body, &b, true);
    }
    b.clear();
    write_i64(&mut b, 106, true);
    b.push(0);
    write_u32(&mut b, 0, true); // 0 frames -> top_frame_label "N/A"
    write_sized_record(&mut body, &b, true);

    // 107 & 108: ObjectAllocationInNewTLAB with equal sizes (tie-breaker + allocationSize fallback)
    b.clear();
    write_i64(&mut b, 107, true);
    write_string(&mut b, Some("a/First"), true);
    write_i64(&mut b, 4096, true);
    write_sized_record(&mut body, &b, true);

    b.clear();
    write_i64(&mut b, 108, true);
    write_string(&mut b, Some("b/Second"), true);
    write_i64(&mut b, 4096, true);
    write_sized_record(&mut body, &b, true);

    // 109: GCConfiguration with empty string value -> wrap_text("")
    b.clear();
    write_i64(&mut b, 109, true);
    write_string(&mut b, Some(""), true);
    write_sized_record(&mut body, &b, true);

    // 110: EmptyFields
    b.clear();
    write_i64(&mut b, 110, true);
    write_sized_record(&mut body, &b, true);

    // 111: ManyCols
    b.clear();
    write_i64(&mut b, 111, true);
    for _ in 0..10 {
        write_string(&mut b, Some("longvalue"), true);
    }
    write_sized_record(&mut body, &b, true);

    // 112: CellTypes
    b.clear();
    write_i64(&mut b, 112, true);
    write_string(&mut b, Some("not-i64"), true);
    write_i64(&mut b, i64::MIN, true);
    write_i64(&mut b, 1_000_000_000, true);
    write_string(&mut b, Some("x"), true);
    write_string(&mut b, Some("y"), true);
    write_i32(&mut b, i32::MIN, true);
    write_u64(&mut b, 0xD800, true);
    write_string(&mut b, None, true);
    write_string(&mut b, Some("java/lang/Object"), true);
    write_string(&mut b, Some("hashCode"), true);
    write_string(&mut b, Some("()I"), true);
    write_u32(&mut b, 2, true);
    write_i32(&mut b, 1, true);
    write_i32(&mut b, 2, true);
    write_sized_record(&mut body, &b, true);

    let rich_rec = Recording::from_bytes(&finalize_chunk(
        &body,
        CHUNK_HEADER_SIZE as u64,
        0,
        true,
        1_700_000_000_000_000_000,
    ))
    .expect("rich rec");

    assert!(
        render_view(&rich_rec, "cpu-tsc", &opts)
            .expect("cpu-tsc")
            .contains("true")
    );
    assert!(
        render_view(&rich_rec, "environment-variables", &opts)
            .expect("env")
            .contains("HOME")
    );
    assert!(
        render_view(&rich_rec, "deoptimizations-by-reason", &opts)
            .expect("deopt-reason")
            .contains("unstable_if")
    );
    let deopt_site = render_view(&rich_rec, "deoptimizations-by-site", &opts).expect("deopt-site");
    assert!(deopt_site.contains("a.Foo.bar"));
    assert!(deopt_site.contains("N/A"));
    assert!(
        render_view(&rich_rec, "exception-by-type", &opts)
            .expect("exc-type")
            .contains("IllegalStateException")
    );
    assert!(
        render_view(&rich_rec, "exception-by-message", &opts)
            .expect("exc-msg")
            .contains("boom")
    );
    assert!(
        render_view(&rich_rec, "jvm-information", &opts)
            .expect("jvm-info")
            .contains("Ristretto")
    );
    assert!(
        render_view(&rich_rec, "hot-methods", &opts)
            .expect("hot-methods")
            .contains("a.Alpha.run()")
    );
    let alloc_out = render_view(&rich_rec, "allocation-by-class", &opts).expect("alloc");
    assert!(alloc_out.contains("a.First"));
    assert!(alloc_out.contains("b.Second"));
    assert!(
        render_view(&rich_rec, "gc-configuration", &opts)
            .expect("gc-cfg")
            .contains("youngCollector:")
    );
    assert!(
        render_view(&rich_rec, "example.EmptyFields", &opts)
            .expect("empty-fields")
            .contains("No events found.")
    );
    let narrow_opts = ViewOptions {
        width: Some(20),
        ..ViewOptions::default()
    };
    assert!(
        render_view(&rich_rec, "example.ManyCols", &narrow_opts)
            .expect("many-cols")
            .contains("...")
    );
    let wide_opts = ViewOptions {
        width: Some(250),
        ..ViewOptions::default()
    };
    let cells_out = render_view(&rich_rec, "example.CellTypes", &wide_opts).expect("cells");
    assert!(cells_out.contains("java.lang.Object.hashCode"));
    assert!(cells_out.contains("[2 items]"));
    assert!(cells_out.contains("\\ud800"));
    assert!(
        render_view(&rich_rec, "example.Unused", &opts)
            .expect("unused")
            .contains("No events found.")
    );
    let types_grid = render_view(&rich_rec, "types", &opts).expect("types grid");
    assert!(types_grid.contains("CellTypes (1)"));
    let all_ev = render_view(&rich_rec, "all-events", &opts).expect("all-events");
    assert!(all_ev.contains("example.CellTypes"));

    // 4. Multi-chunk evolving event schema -> chunk 1 event missing field added in chunk 2 (render.rs L873)
    let mut m1 = make_minimal_primitives_metadata();
    m1.insert_type(TypeDescriptor {
        id: 100,
        name: "example.Evolving".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("a", 5, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    let mut b1 = encode_metadata_record(&m1, true);
    let mut e1 = Vec::new();
    write_i64(&mut e1, 100, true);
    write_i32(&mut e1, 1, true);
    write_sized_record(&mut b1, &e1, true);
    let c1 = finalize_chunk(&b1, CHUNK_HEADER_SIZE as u64, 0, true, 100);

    let mut m2 = make_minimal_primitives_metadata();
    m2.insert_type(TypeDescriptor {
        id: 100,
        name: "example.Evolving".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![fld("a", 5, 0, vec![]), fld("b", 5, 0, vec![])],
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    let mut b2 = encode_metadata_record(&m2, true);
    let mut e2 = Vec::new();
    write_i64(&mut e2, 100, true);
    write_i32(&mut e2, 2, true);
    write_i32(&mut e2, 3, true);
    write_sized_record(&mut b2, &e2, true);
    let c2 = finalize_chunk(&b2, CHUNK_HEADER_SIZE as u64, 0, true, 200);

    let evolving_rec = Recording::from_bytes(&[c1, c2].concat()).expect("evolving");
    let evolving_out = render_view(&evolving_rec, "example.Evolving", &opts).expect("evolving out");
    assert!(evolving_out.contains('a'));
    assert!(evolving_out.contains('b'));
}
