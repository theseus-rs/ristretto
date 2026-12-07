<p align="center"><img width="250" height="250" src="images/logo.svg" alt="Ristretto logo"></p>

# Ristretto

[![ci](https://github.com/theseus-rs/ristretto/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/theseus-rs/ristretto/actions/workflows/ci.yml)
[![Documentation](https://docs.rs/ristretto_classfile/badge.svg)](https://docs.rs/ristretto_classfile)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs-ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_vm.svg)](https://crates.io/crates/ristretto_vm)
[![License](https://img.shields.io/crates/l/ristretto_classfile)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

**An embeddable, memory-safe [Java Virtual Machine](https://docs.oracle.com/javase/specs/jvms/se25/html/)
and JDK toolchain (`java`, `javac`, `javadoc`, `javap`, `jar`, `jdb`, `jdeps`, `jfr`, `jimage`,
`jlink`, `jmod`, `jshell`) written in Rust**—supporting **Java 8, 11, 17, 21, and 25**, a **zero-STW generational Immix
garbage collector**, a **Cranelift fast-path JIT**, and **client-side
WebAssembly (`wasm32-wasip3`)** execution.

> **Try it in your browser (zero server, 100% client-side WebAssembly):**
> [JVM Playground](https://theseus-rs.github.io/ristretto/playground/) (Java 8–25, Kotlin, Groovy,
> Scala 2 & 3, Clojure) · [Interactive JShell](https://theseus-rs.github.io/ristretto/jshell/) ·
> [CLI & Docs](https://theseus-rs.github.io/ristretto/)

## Why Ristretto?

- **Embeddable & Async-Native in Rust:** Embed a JVM directly inside a Rust/Tokio application without
  JNI C-ABI scaffolding. Redirect `stdin`/`stdout`/`stderr`, compile Java source in memory, parse
  Maven POMs (`ristretto_pom`), and resolve dependency graphs asynchronously (`ristretto_resolver`).
- **Zero-Server Browser & Edge WASM Runtime:** Compiles to `wasm32-wasip3` under permissive
  MIT/Apache-2.0 licensing, running full JVM languages (Java, Kotlin, Groovy, Scala, Clojure) in the
  browser or WASI sandboxes with no backend execution server.
- **Zero-STW Generational Immix GC + Cranelift JIT:** Flat packed object/array layout, inline TLAB
  allocation, parallel mark/sweep with zero global stop-the-world pauses, and Cranelift JIT
  compilation for `x86_64`, `aarch64`, and `riscv64`.

### How Ristretto Compares

| Capability                                       | Ristretto                                  | OpenJDK / HotSpot                     | GraalVM                   | CheerpJ                    |
|--------------------------------------------------|--------------------------------------------|---------------------------------------|---------------------------|----------------------------|
| **Implementation & License**                     | Rust (MIT / Apache-2.0)                    | C++ (GPLv2+CE)                        | C++ / Java (GFTC / GPLv2) | Closed-source / commercial |
| **In-Process Rust / Tokio Embedding**            | Native (`ristretto_vm` crate)              | Via C JNI                             | Via C JNI / Native Image  | No                         |
| **Client-Side Browser / WASI (`wasm32-wasip3`)** | Yes (Java, Kotlin, Groovy, Scala, Clojure) | No                                    | Experimental (Web Image)  | Yes (browser)              |
| **GC Pause Model**                               | Zero-STW generational Immix                | Serial, Parallel, G1, ZGC, Shenandoah | HotSpot GCs / Serial (NI) | Browser JS GC              |
| **Mature Ecosystem & Peak C2 Throughput**        | Growing (1,575 conformance tests)          | Industry standard                     | Industry standard         | Broad browser Java         |

## Performance Highlights

Measured end-to-end on a 64 MiB bounded heap (`-Xms64m -Xmx64m`, 2 pinned CPUs) comparing **Ristretto's unified zero-STW
Generational Immix GC + Fast-Path Cranelift JIT** against **all six
reclaiming OpenJDK 25 HotSpot GCs** (`Serial`, `Parallel`, `G1`, `Generational ZGC`, `Shenandoah`,
and `Generational Shenandoah`).

<p align="center">
  <img src="benchmarks/gc/results/graphs/throughput_vs_latency_tradeoff.svg" alt="Ristretto vs OpenJDK 25 GC throughput vs tail-latency tradeoff">
</p>

<p align="center">
  <img src="benchmarks/gc/results/graphs/latency_p999_scheduled.svg" alt="Ristretto vs OpenJDK 25 GC scheduled-arrival p99.9 latency">
</p>

<p align="center">
  <img src="benchmarks/gc/results/graphs/memory_peak_rss.svg" alt="Ristretto vs OpenJDK 25 GC whole-process peak RSS memory">
</p>

| Workload (`GcBench.java`)                 |              Ristretto Immix JIT |      OpenJDK 25 G1 | OpenJDK 25 ZGC (Gen) | Highlight                                                  |
|-------------------------------------------|---------------------------------:|-------------------:|---------------------:|------------------------------------------------------------|
| `allocation` @ 10M/s (p99.9 / p99.99)     |              **24.0 / 213.0 µs** |   523.0 / 825.0 µs |     169.0 / 516.0 µs | **7.0×** lower p99.9 than ZGC, **21.8×** lower than G1     |
| `roots` @ 5M/s (p99.9 / p99.99)           |             **111.0 / 355.0 µs** | 960.0 / 1,328.0 µs |   911.0 / 1,840.0 µs | **8.2×** lower p99.9 than ZGC, **8.6×** lower than G1      |
| `mixed` saturation throughput             |                 **14.33M ops/s** |       11.43M ops/s |         13.62M ops/s | **125.3%** of G1, **105.2%** of ZGC                        |
| `reference-array` saturation throughput   |                  **1.84M ops/s** |        1.43M ops/s |          0.81M ops/s | **128.7%** of G1, **228.3%** of ZGC                        |
| `control` peak RSS (baseline)             |                         78.8 MiB |       **42.0 MiB** |             43.0 MiB | Whole-process RSS (VM, JIT, metadata, 64 MiB heap)         |
| `allocation` peak RSS (saturation)        |                        101.7 MiB |       **82.9 MiB** |            108.5 MiB | **6.2%** lower than ZGC, 1.23× G1                          |
| `roots` peak RSS (saturation)             |                        134.6 MiB |       **83.3 MiB** |            108.8 MiB | 1.24× ZGC, 1.62× G1                                        |
| `mixed` peak RSS (saturation)             |                        138.4 MiB |       **95.1 MiB** |            108.6 MiB | 1.27× ZGC, 1.46× G1                                        |
| `reference-array` peak RSS (saturation)    |                           149.4 MiB |          **81.8 MiB** |               108.5 MiB | 1.38× ZGC, 1.83× G1 (`2×` arena commit headroom)                                        |
| Max mutator stall vs. HotSpot GC STW*      | **0.28–5.06 ms** (`service_max_us`) |  2.78–8.33 ms (STW)   |    0.01–0.03 ms (STW)   | No global STW rendezvous by design; **5.69 ms** max sched response on `reference-array` |
| WASM/WASI (`wasm32-wasip3`, 0 GC threads)  |    **140–541 µs** (scheduled p99.9) |                     — |                       — | **30/30** passed, 0 unfinished, **99.0–145.8 MiB** RSS (Wasmtime 48.0.11, M3 Max)       |

*\* Methodology note: HotSpot rows report `-Xlog:gc*` GC-phase global STW pauses (omitting safepoint
rendezvous), whereas Ristretto has no global STW rendezvous and instead incurs per-mutator stalls
(`handshake_self_scan`, `allocation_assist`, `make_room_recovery`, measured via
`--features pause-recorder`). The four core allocating workloads run a single mutator with `<7%`
retained live set (`reference-array` writes 2 of 4,097 slots, favoring selective card-tracked
re-zeroing) and trade `~1.2–1.8×` G1 peak RSS (`2×` arena commit headroom) for low nursery tail
latency; `GcBench.java` also includes `multi-thread` and `fragmentation` (~32% live set, dense
arrays) stress workloads.*

See [benchmarks/gc/PERFORMANCE.md](benchmarks/gc/PERFORMANCE.md) for the complete dataset, all six
OpenJDK 25 collectors, WASI/Wasmtime benchmarks, peak RSS, and full reproduction instructions.

## Specification Conformance (Java 8–25)

Ristretto is verified against an executable, specification-anchored differential conformance suite
comparing both the **interpreter** and **JIT** directly against matching OpenJDK LTS releases (**Java 8, 11, 17, 21, and
25**):

| Conformance Layer                    | Suites |     Cases | Scope                                                                                                                                                                                                                      |
|--------------------------------------|-------:|----------:|----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| **JVMS (Chapters 1–7 & Runtime)**    |      8 | **1,027** | Class file parsing & verification, linking, loading, all opcodes & instructions, JIT runtime                                                                                                                               |
| **JLS**                              |      7 |   **110** | Execution, expressions & statements, finalization, Java Memory Model, generics & types, lambdas/method refs, records/sealed/pattern matching                                                                               |
| **Core SE APIs**                     |     24 |   **321** | `java.lang`, `java.math`, `java.util`, Concurrency, `VarHandle`, `MethodHandle`, Reflection, Foreign Function & Memory (FFM), Vector API, I/O, NIO, Net, `SecurityManager`, Security/Crypto, Intrinsics                      |
| **Headless Standard Modules & JPMS** |     16 |    **83** | JPMS, `java.compiler`, `java.desktop` (headless, beans, sound), `java.instrument`, `jdk.jfr`, `java.management`, `java.logging`, `java.naming`, `java.rmi`, `java.scripting`, `java.sql`, `java.xml`, `java.net.http`, JNI |
| **JDK CLI Tools**                    |     11 |    **34** | `jar`, `javac`, `javadoc`, `javap`, `jdb`, `jdeps`, `jfr`, `jimage`, `jlink`, `jmod`, `jshell`                                                                                                                             |
| **Total**                            | **66** | **1,575** | Verified across JDK 8, 11, 17, 21, and 25                                                                                                                                                                                  |

See [docs/conformance/README.md](docs/conformance/README.md) to run the conformance harness or
generate the per-suite scorecard (`python3 docs/conformance/matrix.py --scorecard`).

## Getting Started

Try the [JVM playground](https://theseus-rs.github.io/ristretto/playground/) to compile and run
Java, Kotlin, Groovy, Scala, and Clojure entirely in your browser, without installing a JDK.
[JShell](https://theseus-rs.github.io/ristretto/jshell/) evaluates Java snippets, expressions, and
methods in a persistent interactive session.

The Ristretto `java` runtime can be installed using the following methods:

### Linux / MacOS

```shell
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/theseus-rs/ristretto/releases/latest/download/ristretto_java-installer.sh | sh
```

### Windows

```shell
irm https://github.com/theseus-rs/ristretto/releases/latest/download/ristretto_java-installer.ps1 | iex
```

For more information, and additional installation instructions (cargo, homebrew, msi), visit the
[ristretto](https://theseus-rs.github.io/ristretto/ristretto_java/) site.

Run a compiled `HelloWorld.class` in the current directory using its class name (without `.class`):

```shell
java -cp . HelloWorld
```

### Embedding the JVM in Rust

Add the dependencies:

```shell
cargo add ristretto_vm
cargo add tokio
```

Place `HelloWorld.class` in the current directory and use this in `src/main.rs`:

```rust
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};

#[tokio::main]
async fn main() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&["."]))
        .main_class("HelloWorld")
        .build()?;

    let vm = VM::new(configuration).await?;
    vm.invoke_main::<&str>(&[]).await?;
    Ok(())
}
```

Run the application with `cargo run`.

### Java Compiler (`javac`) CLI & Rust API

The `javac` compiler is available as both a CLI and a reusable Rust library (`ristretto_javac`):

```shell
cargo install ristretto_javac
javac -d classes HelloWorld.java
```

Rust applications can also embed and reuse the compiler:

```rust
use ristretto_javac::{Compiler, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let compiler = Compiler::default().await?;
    compiler.compile(&["-d", "classes", "HelloWorld.java"]).await?;
    compiler.shutdown().await?;
    Ok(())
}
```

### Class File Disassembler (`javap`) CLI & Rust API

The `javap` disassembler is available as a separate Cargo package:

```shell
cargo install ristretto_javap
javap -v -p HelloWorld.class
```

Rust applications can also disassemble `.class` bytes directly:

```rust
use ristretto_javap::{Options, Visibility, format_bytes};

let bytes = std::fs::read("HelloWorld.class")?;
let options = Options::verbose().with_visibility(Visibility::Private);
let disassembly = format_bytes(&bytes, &options)?;
println!("{disassembly}");
```

### More Examples

See [`examples/`](examples/README.md) for runnable Rust examples covering class file reading and
writing, class loading, embedded JVM execution, file and in-memory Java compilation, Maven
dependency resolution, a Spring Boot + embedded PostgreSQL showcase, and `javax.sound` audio/MIDI
playback.

## Features

- Standard runtime classes backed by LTS versions of [AWS Corretto](https://github.com/corretto)
  (Java 8, 11, 17, 21, and 25).
- Flexible class loading from directories, JARs, JMODs, JImage files, in-memory buffers, and URLs.
- Built-in support for reading, writing, and strictly verifying Java bytecode (`ristretto_classfile`).
- JDK-compatible CLIs and reusable Rust libraries:
    - `java` runtime (`ristretto_java`), `javac` compiler (`ristretto_javac`, file or in-memory),
      `javadoc` API docs (`ristretto_javadoc`), `javap` disassembler (`ristretto_javap`), and
      `jshell` REPL (`ristretto_jshell`).
    - `jdb` debugger (`ristretto_jdb`) with JDWP/JVMTI support, `jfr` Flight Recorder CLI (`ristretto_jfr`), and `jdeps`
      bytecode dependency analyzer (`ristretto_jdeps`).
    - `jar` (`ristretto_jar`), `jmod` (`ristretto_jmod`), `jimage` (`ristretto_jimage`), and
      `jlink` custom runtime image linker (`ristretto_jlink`).
- Interpreter support for all Java bytecodes including `invokedynamic`, JPMS modules, `VarHandle`,
  `MethodHandle`, and Foreign Function & Memory (FFM).
- Full `SecurityManager`, `AccessController`, dynamic `ProtectionDomain`, `Policy`, and signed JAR
  verification support matching OpenJDK per-version semantics across Java 8–25 (`-Djava.security.manager`,
  `-Djava.security.policy`, [JEP 411](https://openjdk.org/jeps/411) `allow`/`disallow` & deprecation
  warnings on Java 17/21, and [JEP 486](https://openjdk.org/jeps/486) permanent disablement on Java 25).
- Fully asynchronous, non-blocking execution using Rust async/await for:
    - `java.lang.Process`
    - `java.lang.Thread`
    - `java.io` & `java.nio`
    - `java.net`
- A unified, zero-STW generational Immix garbage collector with parallel mark/sweep (`ristretto_gc`).
- Parallel Cranelift Just-In-Time (JIT) compilation for `x86_64`, `aarch64`, and `riscv64`
  with inline TLAB allocation and bytecode inlining (`ristretto_jit`).
- WebAssembly (`wasm32-wasip3`) compilation support for client-side browser and edge deployments.
- Native Maven POM (Project Object Model) parsing (`ristretto_pom`).
- Asynchronous JVM dependency resolution with graph introspection and extensible artifact storage
  (`ristretto_resolver`).

## Limitations

### Runtime Native Methods

Ristretto provides Rust implementations for all core and headless JDK native subsystems across
Java 8–25 (including `java.base`, I/O, NIO, networking, FFM, JMX, JFR, instrumentation, Attach/JDI,
OS security providers, `javax.sound`, and headless Java2D/fonts/ImageIO/LCMS). Calling an
unsupported native method throws `java.lang.UnsatisfiedLinkError`. The unsupported subsystems are:

- **Headed desktop & GUI (`java.desktop`):** Native AWT/Swing windowing peers (X11, Win32, macOS
  Cocoa), hardware-accelerated and window-system Java2D pipelines (OpenGL, Metal, Direct3D, GDI,
  X11, XRender, Quartz), native Swing Look & Feels (GTK, Aqua) and Windows Accessibility, macOS
  desktop integration (`com.apple.eawt` / `com.apple.eio`), and native Win32/Cocoa printing and
  print dialogs. *(Headless Java2D software rendering, font shaping/rasterization, ICC color
  management, ImageIO, `javax.sound`, and Unix/macOS CUPS printing are supported.)*
- **JVMCI / HotSpot compiler internals:** `jdk.vm.ci.runtime.JVMCI` (Ristretto uses Cranelift
  rather than HotSpot/Graal JVMCI).
- **Third-party JNI native libraries:** Arbitrary C-ABI JNI `native` methods are not supported (use Java's Foreign
  Function & Memory API for native interop; native JVMTI agents are supported).
- **WebAssembly (`wasm32-wasip3`) targets:** Host-only capabilities such as dynamic native
  libraries/FFM, child processes, and OS-native security/printing backends are unavailable under
  WASI.

## License

Licensed under either of

- Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or
  https://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or https://opensource.org/licenses/MIT)

## Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the
work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.
