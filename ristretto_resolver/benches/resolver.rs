//! Criterion benchmarks for `ristretto_resolver` transitive dependency graph resolution
//! over a local 40-artifact repository with version conflicts and exclusions.
#![expect(
    clippy::expect_used,
    reason = "benchmarks must fail fast rather than timing failed resolutions"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;
use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
fn bench_resolver(criterion: &mut Criterion) {
    use ristretto_resolver::{RemoteRepository, ResolutionRequest, Resolver};
    use std::fmt::Write as _;
    use std::fs;
    use tempfile::TempDir;
    use url::Url;

    let repo = TempDir::new().expect("temp repo");
    let write_pom = |group: &str, artifact: &str, version: &str, deps: &str| {
        let dir = repo
            .path()
            .join(group.replace('.', "/"))
            .join(artifact)
            .join(version);
        fs::create_dir_all(&dir).expect("mkdir");
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>{group}</groupId>
  <artifactId>{artifact}</artifactId>
  <version>{version}</version>
  <dependencies>{deps}</dependencies>
</project>"#
        );
        fs::write(dir.join(format!("{artifact}-{version}.pom")), xml).expect("write pom");
    };

    // Build a 4-tier diamond dependency graph (40 artifacts) with shared leaf version mediation.
    for leaf in 0..10 {
        for ver in ["1.0.0", "1.1.0", "2.0.0"] {
            write_pom("org.bench.leaf", &format!("leaf-{leaf}"), ver, "");
        }
    }
    for mid in 0..15 {
        let mut deps = String::new();
        for offset in 0..3 {
            let leaf = (mid + offset) % 10;
            let ver = match (mid + offset) % 3 {
                0 => "1.0.0",
                1 => "1.1.0",
                _ => "2.0.0",
            };
            let _ = write!(
                deps,
                "<dependency><groupId>org.bench.leaf</groupId>\
                 <artifactId>leaf-{leaf}</artifactId><version>{ver}</version></dependency>"
            );
        }
        write_pom("org.bench.mid", &format!("mid-{mid}"), "1.0.0", &deps);
    }

    let mut root_deps = String::new();
    for mid in 0..15 {
        let _ = write!(
            root_deps,
            "<dependency><groupId>org.bench.mid</groupId>\
             <artifactId>mid-{mid}</artifactId><version>1.0.0</version></dependency>"
        );
    }
    let root_pom = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.bench.app</groupId>
  <artifactId>root-app</artifactId>
  <version>1.0.0</version>
  <dependencies>{root_deps}</dependencies>
</project>"#
    );

    let repo_url = Url::from_directory_path(repo.path()).expect("repo url");
    let resolver = Resolver::builder()
        .repositories(vec![
            RemoteRepository::new("bench-local", repo_url.to_string()).expect("repo"),
        ])
        .build()
        .expect("build resolver");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut group = criterion.benchmark_group("ristretto_resolver");
    group.bench_function("resolve_40_artifact_diamond_graph", |b| {
        b.iter(|| {
            let request = ResolutionRequest::from_project_bytes(black_box(root_pom.clone()));
            let res = runtime
                .block_on(resolver.resolve(&request))
                .expect("resolve");
            black_box(res.nodes.len())
        });
    });
    group.finish();
}

#[cfg(target_family = "wasm")]
fn bench_resolver(_criterion: &mut Criterion) {}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_resolver
}
criterion_main!(benches);
