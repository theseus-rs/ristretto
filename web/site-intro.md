## An Embeddable, Memory-Safe JVM in Rust

Ristretto is an embeddable Java Virtual Machine, `javac` compiler, and `javap` bytecode
disassembler written in Rust, supporting **Java 8, 11, 17, 21, and 25** with a **zero-STW
generational Immix GC**, a **Cranelift fast-path JIT**, and **client-side WebAssembly
(`wasm32-wasip3`)** execution.

### Try JVM Languages in Your Browser

[Open the playground](https://theseus-rs.github.io/ristretto/playground/) to compile and run Java
(8, 11, 17, 21, and 25), Kotlin, Groovy, Scala 2 and 3, and Clojure entirely on your device using
Ristretto WebAssembly—no installation and no execution server required.

[Open JShell](https://theseus-rs.github.io/ristretto/jshell/) to evaluate expressions, define
variables and methods, and experiment with Java in a persistent interactive session. Switch between
both pages with the dropdown beside the Ristretto name.

### Why Ristretto?

- **Embeddable & Async-Native:** Run JVM bytecode and `javac` directly inside Rust/Tokio
  applications with virtualized I/O, in-memory compilation, Maven POM parsing, and dependency
  resolution.
- **Zero-Server Browser & Edge WASM:** Permissively licensed (MIT / Apache-2.0) `wasm32-wasip3`
  execution for browser playgrounds, interactive documentation, and sandboxed edge workloads.
- **Zero-STW Immix GC + Cranelift JIT:** Flat packed heap layout, inline TLAB allocation, and
  parallel mark/sweep with zero global stop-the-world pauses across `x86_64`, `aarch64`, and
  `riscv64`.

### Performance & Conformance Snapshot

Benchmarked on a 64 MiB bounded heap against all six reclaiming OpenJDK 25 HotSpot GCs
([full benchmark report](https://github.com/theseus-rs/ristretto/blob/main/benchmarks/gc/PERFORMANCE.md)):

| Metric                                  |       Ristretto Immix JIT |      OpenJDK 25 G1 | OpenJDK 25 ZGC (Gen) |
| --------------------------------------- | ------------------------: | -----------------: | -------------------: |
| `allocation` @ 10M/s (p99.9 / p99.99)   |       **24.0 / 213.0 µs** |   523.0 / 825.0 µs |     169.0 / 516.0 µs |
| `roots` @ 5M/s (p99.9 / p99.99)         |      **111.0 / 355.0 µs** | 960.0 / 1,328.0 µs |   911.0 / 1,840.0 µs |
| `mixed` saturation throughput           |          **14.33M ops/s** |       11.43M ops/s |         13.62M ops/s |
| `reference-array` saturation throughput |           **1.84M ops/s** |        1.43M ops/s |          0.81M ops/s |
| Global stop-the-world pauses            | **0** (across 57,841 GCs) |                  — |                    — |

Verified by **1,302 specification-anchored differential conformance cases** across **38 suites**
(JVMS Chapters 1–7, JLS, Core SE APIs, and Headless Standard Modules / JPMS) comparing both
interpreter and JIT against OpenJDK 8, 11, 17, 21, and 25
([conformance suite](https://github.com/theseus-rs/ristretto/blob/main/docs/conformance/README.md)).

### Install the CLI

- **Ristretto `java` runtime:** See [ristretto_java](https://theseus-rs.github.io/ristretto/ristretto_java/)
  for shell, PowerShell, Homebrew, MSI, and Cargo installers.
- **Ristretto `javac` compiler:** See [ristretto_javac](https://theseus-rs.github.io/ristretto/ristretto_javac/)
  for CLI installation and Rust embedding instructions.
- **Ristretto `jar` archive tool:** See [ristretto_jar](https://theseus-rs.github.io/ristretto/ristretto_jar/)
  for creating, inspecting, validating, and extracting JAR files from the CLI or Rust.
- **Ristretto `jarsigner` tool:** See [ristretto_jarsigner](https://theseus-rs.github.io/ristretto/ristretto_jarsigner/)
  for JAR signing and signature verification from the CLI or Rust.
- **Ristretto `javadoc` generator:** See [ristretto_javadoc](https://theseus-rs.github.io/ristretto/ristretto_javadoc/)
  for HTML API documentation CLI and library usage.
- **Ristretto `javap` disassembler:** See [ristretto_javap](https://theseus-rs.github.io/ristretto/ristretto_javap/)
  for class file disassembly CLI installation and Rust library usage.
- **Ristretto `jdb` debugger:** See [ristretto_jdb](https://theseus-rs.github.io/ristretto/ristretto_jdb/)
  for Java compliant JDWP debugging CLI installation and Rust library usage.
- **Ristretto `jdeprscan` deprecation scanner:** See [ristretto_jdeprscan](https://theseus-rs.github.io/ristretto/ristretto_jdeprscan/)
  for scanning Java bytecode for deprecated API usages via CLI or Rust library.
- **Ristretto `jdeps` dependency analyzer:** See [ristretto_jdeps](https://theseus-rs.github.io/ristretto/ristretto_jdeps/)
  for CLI installation and static bytecode dependency analysis APIs.
- **Ristretto `jfr` recording tool:** See [ristretto_jfr](https://theseus-rs.github.io/ristretto/ristretto_jfr/)
  for inspecting, filtering, viewing, scrubbing, and configuring Java Flight Recorder recordings.
- **Ristretto `jimage` tool:** See [ristretto_jimage](https://theseus-rs.github.io/ristretto/ristretto_jimage/)
  for inspecting, listing, extracting, verifying, and creating JDK `lib/modules` JImage files.
- **Ristretto `jlink` tool:** See [ristretto_jlink](https://theseus-rs.github.io/ristretto/ristretto_jlink/)
  for assembling custom Java runtime images as a CLI or pure-Rust library.
- **Ristretto `jmod` tool:** See [ristretto_jmod](https://theseus-rs.github.io/ristretto/ristretto_jmod/)
  for CLI installation and Rust library usage.
- **Ristretto `jnativescan` scanner:** See [ristretto_jnativescan](https://theseus-rs.github.io/ristretto/ristretto_jnativescan/)
  for detecting `native` method declarations and restricted JDK method calls from the CLI or Rust.
- **Ristretto `jshell` REPL:** See [ristretto_jshell](https://theseus-rs.github.io/ristretto/ristretto_jshell/)
  for CLI installation and Rust embedding instructions.
- **Ristretto `keytool` utility:** See [ristretto_keytool](https://theseus-rs.github.io/ristretto/ristretto_keytool/)
  for key and certificate management CLI installation and Rust library usage.
- **Ristretto `serialver` tool:** See [ristretto_serialver](https://theseus-rs.github.io/ristretto/ristretto_serialver/)
  for `serialVersionUID` inspection CLI installation and Rust library usage.
- **Source & Rust crates:** Browse the repository on
  [GitHub](https://github.com/theseus-rs/ristretto) or embed
  [`ristretto_vm`](https://crates.io/crates/ristretto_vm) directly in Cargo projects.
