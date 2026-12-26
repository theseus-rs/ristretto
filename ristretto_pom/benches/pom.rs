//! Criterion benchmarks for `ristretto_pom` parsing and serialization of realistic Maven POMs.
#![expect(
    clippy::expect_used,
    reason = "benchmarks must fail fast rather than timing invalid POM XML"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use ristretto_pom::Project;
use std::fmt::Write as _;
use std::hint::black_box;
use std::io::Cursor;
use std::time::Duration;

fn build_complex_pom_xml(dependency_count: usize) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <parent>
    <groupId>org.example.platform</groupId>
    <artifactId>platform-parent</artifactId>
    <version>3.4.0</version>
  </parent>
  <groupId>org.example.service</groupId>
  <artifactId>order-service</artifactId>
  <version>1.12.0</version>
  <packaging>jar</packaging>
  <properties>
    <java.version>25</java.version>
    <jackson.version>2.18.2</jackson.version>
    <netty.version>4.1.116.Final</netty.version>
  </properties>
  <dependencies>
"#,
    );
    for i in 0..dependency_count {
        let _ = writeln!(
            xml,
            "    <dependency>\n\
             \x20     <groupId>org.example.lib{}</groupId>\n\
             \x20     <artifactId>module-{i}</artifactId>\n\
             \x20     <version>2.{}.0</version>\n\
             \x20     <scope>{}</scope>\n\
             \x20     <exclusions>\n\
             \x20       <exclusion>\n\
             \x20         <groupId>commons-logging</groupId>\n\
             \x20         <artifactId>commons-logging</artifactId>\n\
             \x20       </exclusion>\n\
             \x20     </exclusions>\n\
             \x20   </dependency>",
            i % 10,
            i % 20,
            if i % 5 == 0 { "test" } else { "compile" }
        );
    }
    xml.push_str(
        "  </dependencies>
  <build>
    <plugins>
      <plugin>
        <groupId>org.apache.maven.plugins</groupId>
        <artifactId>maven-compiler-plugin</artifactId>
        <version>3.13.0</version>
      </plugin>
    </plugins>
  </build>
</project>
",
    );
    xml
}

fn bench_pom(criterion: &mut Criterion) {
    let xml = build_complex_pom_xml(50);
    let parsed = Project::from_reader(Cursor::new(xml.as_bytes())).expect("parse complex pom");

    let mut group = criterion.benchmark_group("ristretto_pom");
    group.bench_function("parse_50_deps_pom", |b| {
        b.iter(|| {
            let project =
                Project::from_reader(Cursor::new(black_box(xml.as_bytes()))).expect("parse");
            black_box(project)
        });
    });
    group.bench_function("serialize_50_deps_pom", |b| {
        b.iter(|| {
            let mut out = Vec::with_capacity(xml.len());
            black_box(&parsed).to_writer(&mut out).expect("serialize");
            black_box(out.len())
        });
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(30)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_pom
}
criterion_main!(benches);
