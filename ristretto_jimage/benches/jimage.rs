//! Criterion benchmarks for `ristretto_jimage` writing, opening, lookup, and package indexing.
#![expect(
    clippy::expect_used,
    reason = "benchmarks must fail fast rather than timing invalid jimage data"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use ristretto_jimage::{Compression, Endian, Image, ImageWriter};
use std::hint::black_box;
use std::time::Duration;

fn build_sample_jimage(entries: usize, compression: Compression) -> Vec<u8> {
    let mut writer = ImageWriter::new()
        .endian(Endian::Little)
        .compression(compression);
    let payload = vec![0x42u8; 512];
    for i in 0..entries {
        let name = format!("/mod{}/pkg{}/Class{i}.class", i % 8, i % 32);
        writer
            .add_resource(&name, payload.clone())
            .expect("add resource");
    }
    writer.to_bytes().expect("write jimage")
}

fn bench_jimage(criterion: &mut Criterion) {
    let uncompressed = build_sample_jimage(400, Compression::None);
    let image = Image::from_bytes(uncompressed.clone()).expect("open jimage");

    let mut group = criterion.benchmark_group("ristretto_jimage");
    group.bench_function("write_400_uncompressed", |b| {
        b.iter(|| black_box(build_sample_jimage(400, Compression::None).len()));
    });
    group.bench_function("write_400_zip_compressed", |b| {
        b.iter(|| black_box(build_sample_jimage(400, Compression::ZIP_DEFAULT).len()));
    });
    group.bench_function("open_from_bytes", |b| {
        b.iter(|| {
            let img = Image::from_bytes(black_box(uncompressed.clone())).expect("open");
            black_box(img.info().resource_count())
        });
    });
    group.bench_function("lookup_resource", |b| {
        b.iter(|| {
            let res = image
                .get_resource(black_box("/mod3/pkg11/Class139.class"))
                .expect("lookup");
            black_box(res.data().len())
        });
    });
    group.bench_function("package_modules_index", |b| {
        b.iter(|| black_box(image.package_modules().expect("package_modules").1.len()));
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_jimage
}
criterion_main!(benches);
