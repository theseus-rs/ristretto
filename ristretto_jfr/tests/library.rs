//! Comprehensive library unit and integration tests for `ristretto_jfr`.

use indexmap::IndexMap;
use ristretto_jfr::leb128::{
    STRING_ENCODING_CHAR_ARRAY, STRING_ENCODING_CONSTANT_POOL, STRING_ENCODING_EMPTY,
    STRING_ENCODING_LATIN1, STRING_ENCODING_NULL, write_i32, write_i64, write_leb_u64,
    write_sized_record, write_string, write_u32, write_u64,
};
use ristretto_jfr::{
    Annotation, CHUNK_HEADER_SIZE, ChunkHeader, Configuration, DisassembleOptions, EventFilter,
    FEATURE_COMPRESSED_INTEGERS, FEATURE_FINAL_CHUNK, FILE_STATE_COMPLETE, FieldDescriptor,
    FilterAction, FilterTarget, Metadata, OutputFormat, PrintOptions, Recording, Region,
    ScrubFilter, TruncateMode, TypeDescriptor, Value, ViewOptions, assemble, available_views,
    built_in_default_jfc, built_in_profile_jfc, disassemble, format_events, format_metadata,
    format_summary, render_view, scrub_bytes, summarize,
};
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
    let single = ristretto_jfr::format_event(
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
    let check = |input: &std::path::Path, message: &str| {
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
