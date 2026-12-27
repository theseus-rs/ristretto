//! Criterion benchmarks for `ristretto_jar` creation, listing, validation, and index generation.
#![expect(
    clippy::expect_used,
    reason = "benchmarks must fail fast rather than timing invalid archives"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use ristretto_jar::{JarBuilder, generate_index_bytes, list_jar_bytes, validate_jar_bytes};
use std::hint::black_box;
use std::time::Duration;

fn build_sample_jar(entries: usize) -> Vec<u8> {
    let mut builder = JarBuilder::new().main_class("com.example.App");
    let payload = vec![0xCAu8, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69];
    for i in 0..entries {
        let name = format!("com/example/pkg{}/Class{i}.class", i % 16);
        builder = builder.add_bytes(name, payload.as_slice());
    }
    builder.finish_bytes().expect("finish jar")
}

fn bench_jar(criterion: &mut Criterion) {
    let jar_bytes = build_sample_jar(200);
    let mut group = criterion.benchmark_group("ristretto_jar");

    group.bench_function("create_200_entries", |b| {
        b.iter(|| black_box(build_sample_jar(black_box(200)).len()));
    });
    group.bench_function("list_200_entries", |b| {
        b.iter(|| black_box(list_jar_bytes(black_box(&jar_bytes)).expect("list").len()));
    });
    group.bench_function("validate_200_entries", |b| {
        b.iter(|| {
            let report = validate_jar_bytes(black_box(&jar_bytes)).expect("validate");
            black_box(report.is_valid())
        });
    });
    group.bench_function("generate_index_200_entries", |b| {
        b.iter(|| {
            let idx = generate_index_bytes("app.jar", black_box(jar_bytes.as_slice()), &[])
                .expect("index");
            black_box(idx.len())
        });
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(25)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_jar
}
criterion_main!(benches);
