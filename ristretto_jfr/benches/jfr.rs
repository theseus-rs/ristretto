//! Criterion benchmarks for `ristretto_jfr` `.jfc` XML parsing/serialization and binary v2 chunk
//! decoding/summarization.
#![expect(
    clippy::expect_used,
    reason = "benchmarks must fail fast rather than timing invalid JFR data"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use indexmap::IndexMap;
use ristretto_jfr::leb128::{write_i32, write_i64, write_sized_record, write_string};
use ristretto_jfr::{
    Annotation, CHUNK_HEADER_SIZE, ChunkHeader, Configuration, FEATURE_COMPRESSED_INTEGERS,
    FEATURE_FINAL_CHUNK, FILE_STATE_COMPLETE, FieldDescriptor, Metadata, Recording, Region,
    TypeDescriptor, built_in_profile_jfc, summarize,
};
use std::hint::black_box;
use std::time::Duration;

#[expect(
    clippy::too_many_lines,
    reason = "constructs a complete self-contained JFR v2 recording fixture"
)]
fn build_synthetic_jfr_recording(event_count: usize) -> Vec<u8> {
    let compressed = true;
    let mut meta = Metadata {
        region: Region {
            locale: "en_US".to_string(),
            gmt_offset_ms: 0,
            dst_ms: 0,
        },
        ..Metadata::default()
    };
    let mut label_ann = IndexMap::new();
    label_ann.insert("value".to_string(), "Start Time".to_string());

    for (id, name) in [(5, "int"), (6, "long"), (9, "java.lang.String")] {
        meta.insert_type(TypeDescriptor {
            id,
            name: name.to_string(),
            super_type: None,
            simple_type: false,
            fields: Vec::new(),
            settings: Vec::new(),
            annotations: Vec::new(),
        });
    }
    meta.insert_type(TypeDescriptor {
        id: 51,
        name: "jdk.jfr.Label".to_string(),
        super_type: None,
        simple_type: false,
        fields: Vec::new(),
        settings: Vec::new(),
        annotations: Vec::new(),
    });
    meta.insert_type(TypeDescriptor {
        id: 100,
        name: "jdk.BenchEvent".to_string(),
        super_type: Some("jdk.jfr.Event".to_string()),
        simple_type: false,
        fields: vec![
            FieldDescriptor {
                name: "startTime".to_string(),
                type_id: 6,
                is_constant_pool: false,
                dimension: 0,
                annotations: vec![Annotation {
                    type_id: 51,
                    values: label_ann,
                }],
            },
            FieldDescriptor {
                name: "seq".to_string(),
                type_id: 5,
                is_constant_pool: false,
                dimension: 0,
                annotations: Vec::new(),
            },
            FieldDescriptor {
                name: "message".to_string(),
                type_id: 9,
                is_constant_pool: false,
                dimension: 0,
                annotations: Vec::new(),
            },
        ],
        settings: Vec::new(),
        annotations: Vec::new(),
    });

    let mut chunk = vec![0u8; CHUNK_HEADER_SIZE];
    for i in 0..event_count {
        let mut rec = Vec::new();
        write_i64(&mut rec, 100, compressed);
        write_i64(
            &mut rec,
            1_000_000 + i64::try_from(i).unwrap_or(0),
            compressed,
        );
        write_i32(&mut rec, i32::try_from(i).unwrap_or(0), compressed);
        write_string(&mut rec, Some("bench-event-payload"), compressed);
        write_sized_record(&mut chunk, &rec, compressed);
    }

    let meta_offset = chunk.len() as u64;
    let raw_meta = meta.to_binary(compressed);
    let mut meta_body = Vec::with_capacity(32 + raw_meta.len());
    write_i64(&mut meta_body, 0, compressed);
    write_i64(&mut meta_body, 8_000_000, compressed);
    write_i64(&mut meta_body, 0, compressed);
    write_i64(&mut meta_body, 1, compressed);
    meta_body.extend_from_slice(&raw_meta);
    write_sized_record(&mut chunk, &meta_body, compressed);

    let header = ChunkHeader {
        major_version: 2,
        minor_version: 1,
        chunk_size: chunk.len() as u64,
        constant_pool_offset: 0,
        metadata_offset: meta_offset,
        start_nanos: 1_700_000_000_000_000_000,
        duration_nanos: 1_000_000_000,
        start_ticks: 0,
        ticks_per_second: 1_000_000_000,
        file_state: FILE_STATE_COMPLETE,
        features: FEATURE_COMPRESSED_INTEGERS | FEATURE_FINAL_CHUNK,
    };
    if let Some(slot) = chunk.get_mut(..CHUNK_HEADER_SIZE) {
        slot.copy_from_slice(&header.encode());
    }
    chunk
}

fn bench_jfr(criterion: &mut Criterion) {
    let profile_jfc = built_in_profile_jfc();
    let profile_xml = profile_jfc.to_xml();
    let recording_bytes = build_synthetic_jfr_recording(2_000);

    let mut group = criterion.benchmark_group("ristretto_jfr");
    group.bench_function("jfc_parse_profile_xml", |b| {
        b.iter(|| {
            let cfg = Configuration::parse_xml(black_box(&profile_xml)).expect("parse jfc");
            black_box(cfg.events.len())
        });
    });
    group.bench_function("jfc_serialize_profile_xml", |b| {
        b.iter(|| black_box(black_box(&profile_jfc).to_xml().len()));
    });
    group.bench_function("recording_parse_2000_events", |b| {
        b.iter(|| {
            let rec = Recording::from_bytes(black_box(&recording_bytes)).expect("parse jfr");
            black_box(rec.events().expect("events").len())
        });
    });
    group.bench_function("recording_summarize_2000_events", |b| {
        let rec = Recording::from_bytes(&recording_bytes).expect("parse jfr");
        b.iter(|| {
            let summary = summarize(black_box(&rec)).expect("summary");
            black_box(summary.event_types.len())
        });
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_jfr
}
criterion_main!(benches);
