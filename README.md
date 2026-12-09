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
and JDK toolchain (`java`, `javac`, `javadoc`, `javap`, `jar`, `jarsigner`, `jdb`, `jdeprscan`,
`jdeps`, `jfr`, `jimage`, `jlink`, `jmod`, `jnativescan`, `jshell`, `keytool`, `serialver`)
written in Rust**—supporting **Java 8, 11, 17, 21, and 25**, a **zero-STW generational Immix
garbage collector**, a **Cranelift fast-path JIT**, and **client-side
WebAssembly (`wasm32-wasip3`)** execution.

> **Try it in your browser (zero server, 100% client-side WebAssembly):**
> [JVM Playground](https://theseus-rs.github.io/ristretto/playground/) (Java 8–25, Kotlin, Groovy,
> Scala 2 & 3, Clojure) · [Interactive JShell](https://theseus-rs.github.io/ristretto/jshell/) ·
> [CLI & Docs](https://theseus-rs.github.io/ristretto/)

## Why Ristretto?

- **Embeddable & Async-Native in Rust:** Embed a JVM directly inside a Rust/Tokio application without
  mandatory JNI C-ABI scaffolding—or bridge existing native C/C++/Rust libraries via full JNI
  (`ristretto_vm::jni`, `jni-rs`, and the Invocation API). Redirect `stdin`/`stdout`/`stderr`,
  compile Java source in memory, parse Maven POMs (`ristretto_pom`), and resolve dependency graphs
  asynchronously (`ristretto_resolver`).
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
| **In-Process Rust / Tokio Embedding**            | Native (`ristretto_vm` crate) + full JNI   | Via C JNI                             | Via C JNI / Native Image  | No                         |
| **Client-Side Browser / WASI (`wasm32-wasip3`)** | Yes (Java, Kotlin, Groovy, Scala, Clojure) | No                                    | Experimental (Web Image)  | Yes (browser)              |
| **GC Pause Model**                               | Zero-STW generational Immix                | Serial, Parallel, G1, ZGC, Shenandoah | HotSpot GCs / Serial (NI) | Browser JS GC              |
| **Mature Ecosystem & Peak C2 Throughput**        | Growing (1,609 conformance tests)          | Industry standard                     | Industry standard         | Broad browser Java         |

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

| Workload (`GcBench.java`)                 |                  Ristretto Immix JIT |       OpenJDK 25 G1 | OpenJDK 25 ZGC (Gen) | Highlight                                                                             |
|-------------------------------------------|-------------------------------------:|--------------------:|---------------------:|---------------------------------------------------------------------------------------|
| `allocation` @ 10M/s (p99.9 / p99.99)     |                 **161.0 / 776.0 µs** | 1,824.0 / 3,648.0 µs |     173.0 / 483.0 µs | **11.3×** lower p99.9 than G1, **1.07×** lower than ZGC                               |
| `mixed` @ 5M/s (p99.9 / p99.99)           |                  **54.0 / 302.0 µs** |   955.0 / 2,208.0 µs |   235.0 / 1,216.0 µs | **17.7×** lower p99.9 than G1, **4.35×** lower than ZGC                               |
| `reference-array` @ 350k/s (p99.9/p99.99) |                  **26.0 / 157.0 µs** | 2,304.0 / 4,800.0 µs |   814.0 / 1,936.0 µs | **88.6×** lower p99.9 than G1, **31.3×** lower than ZGC                               |
| `mixed` saturation throughput             |                     **12.10M ops/s** |         12.46M ops/s |         15.32M ops/s | **97.1%** of G1, **7.6×** Shenandoah                                                  |
| `reference-array` saturation throughput   |                     **955.4k ops/s** |          1.53M ops/s |          0.82M ops/s | **116.8%** of ZGC, **8.4×** Shenandoah                                                |
| `control` peak RSS (baseline)             |                             82.5 MiB |         **42.0 MiB** |             43.7 MiB | Whole-process RSS (VM, JIT, metadata, 64 MiB heap)                                    |
| `allocation` peak RSS (saturation)        |                            111.5 MiB |         **83.0 MiB** |            108.3 MiB | 1.03× ZGC, 1.34× G1                                                                   |
| `roots` peak RSS (saturation)             |                            112.1 MiB |         **83.5 MiB** |             97.0 MiB | 1.16× ZGC, 1.34× G1                                                                   |
| `mixed` peak RSS (saturation)             |                            123.7 MiB |         **95.1 MiB** |            108.2 MiB | 1.14× ZGC, 1.30× G1                                                                   |
| `reference-array` peak RSS (saturation)   |                            109.9 MiB |         **81.8 MiB** |            108.3 MiB | 1.01× ZGC, 1.34× G1                                                                   |
| Max mutator stall vs. HotSpot GC STW*     | **0.17–0.18 ms** (`service_max_us`)  |  0.73–2.35 ms (STW)  |   0.02–0.03 ms (STW) | No global STW rendezvous by design; **0.44 ms** max sched response on `reference-array` |
| WASM/WASI (`wasm32-wasip3`, 0 GC threads) | **131.0 µs** (`allocation` p99.9)    |                    — |                    — | **30/30** passed (`0` unfinished), **84.6–91.3 MiB** RSS (Wasmtime 51.0.0)            |

*\* Methodology note: HotSpot rows report `-Xlog:gc*` GC-phase global STW pauses (omitting safepoint
rendezvous), whereas Ristretto has no global STW rendezvous and instead incurs per-mutator stalls
(`handshake_self_scan`, `allocation_assist`, `make_room_recovery`, measured via
`--features pause-recorder`). The four core allocating workloads run a single mutator with `<7%`
retained live set (`reference-array` writes 2 of 4,097 slots, favoring selective card-tracked
re-zeroing) and trade `~1.3×` G1 peak RSS for low nursery tail latency; `GcBench.java` also includes
`multi-thread` and `fragmentation` (~32% live set, dense arrays) stress workloads.*

See [benchmarks/gc/PERFORMANCE.md](benchmarks/gc/PERFORMANCE.md) for the complete dataset, all six
OpenJDK 25 collectors, WASI/Wasmtime benchmarks, peak RSS, and full reproduction instructions.

## Specification Conformance (Java 8–25)

Ristretto is verified against an executable, specification-anchored differential conformance suite
comparing both the **interpreter** and **JIT** directly against matching OpenJDK LTS releases (**Java 8, 11, 17, 21, and
25**):

| Conformance Layer             | Suites |     Cases | Scope                                                                                                                                                                                                                                                               |
|-------------------------------|-------:|----------:|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| **JVMS (Chapters 1–7 & JIT)** |      8 | **1,027** | Class file parsing & verification, linking, loading, all opcodes & instructions, JIT runtime                                                                                                                                                                        |
| **JLS**                       |      7 |   **110** | Execution, expressions & statements, finalization, Java Memory Model, generics & types, lambdas/method refs, records/sealed/pattern matching                                                                                                                        |
| **Core SE APIs**              |     24 |   **322** | `java.lang`, `java.math`, `java.util`, Concurrency, `VarHandle`, `MethodHandle`, Reflection, Foreign Function & Memory (FFM), Vector API, I/O, NIO, Net, `SecurityManager`, Security/Crypto, Intrinsics                                                             |
| **Standard Modules & JPMS**   |     15 |    **80** | JPMS, `java.beans`, `java.compiler`, `java.desktop` (headless & sound), `java.instrument`, `jdk.jfr`, `java.management`, `java.logging`, `java.naming`, `java.rmi`, `java.scripting`, `java.sql`, `java.xml`, `java.net.http`                                       |
| **JNI (Java 8–25)**           |      5 |    **20** | `JNI_OnLoad`/`JNI_OnUnload`, symbol mangling, `RegisterNatives`, JEP 472 native access, classes/objects/reflection, fields/methods/ABI, UTF-16/MUTF-8 strings, arrays/critical pinning, references/exceptions/monitors/NIO direct buffers, native OS threads, `GetModule`, `IsVirtualThread`, `GetStringUTFLengthAsLong` |
| **JDK CLI Tools**             |     16 |    **50** | `jar`, `jarsigner`, `javac`, `javadoc`, `javap`, `jdb`, `jdeprscan`, `jdeps`, `jfr`, `jimage`, `jlink`, `jmod`, `jnativescan`, `jshell`, `keytool`, `serialver`                                                                                                       |
| **Total**                     | **75** | **1,609** | Verified across JDK 8, 11, 17, 21, and 25 (`int`, `jit`, and `cli`)                                                                                                                                                                                                 |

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
writing, class loading, embedded JVM execution, file and in-memory Java compilation, bidirectional
`jni-rs` interop, SQLite JDBC CRUD via JNI, Maven dependency resolution, a Spring Boot + embedded
PostgreSQL showcase, and `javax.sound` audio/MIDI playback.

## Features

- Standard runtime classes backed by LTS versions of [AWS Corretto](https://github.com/corretto)
  (Java 8, 11, 17, 21, and 25).
- Flexible class loading from directories, JARs, JMODs, JImage files, in-memory buffers, and URLs.
- Built-in support for reading, writing, and strictly verifying Java bytecode (`ristretto_classfile`).
- JDK-compatible CLIs and reusable Rust libraries:
    - `java` runtime (`ristretto_java`), `javac` compiler (`ristretto_javac`, file or in-memory),
      `javadoc` API docs (`ristretto_javadoc`), `javap` disassembler (`ristretto_javap`), and
      `jshell` REPL (`ristretto_jshell`).
    - `jdb` debugger (`ristretto_jdb`) with JDWP/JVMTI support, `jfr` Flight Recorder CLI
      (`ristretto_jfr`), `jdeps` bytecode dependency analyzer (`ristretto_jdeps`), `jdeprscan`
      deprecated API scanner (`ristretto_jdeprscan`), `jnativescan` native-access scanner
      (`ristretto_jnativescan`), and `serialver` `serialVersionUID` inspector (`ristretto_serialver`).
    - `jar` (`ristretto_jar`), `jarsigner` JAR signer and verifier (`ristretto_jarsigner`),
      `keytool` key and certificate manager (`ristretto_keytool`), `jmod` (`ristretto_jmod`),
      `jimage` (`ristretto_jimage`), and `jlink` custom runtime image linker (`ristretto_jlink`).
- Interpreter support for all Java bytecodes including `invokedynamic`, JPMS modules, `VarHandle`,
  `MethodHandle`, and Foreign Function & Memory (FFM).
- Full `SecurityManager`, `AccessController`, dynamic `ProtectionDomain`, `Policy`, and signed JAR
  verification support matching OpenJDK per-version semantics across Java 8–25 (`-Djava.security.manager`,
  `-Djava.security.policy`, [JEP 411](https://openjdk.org/jeps/411) `allow`/`disallow` & deprecation
  warnings on Java 17/21, and [JEP 486](https://openjdk.org/jeps/486) permanent disablement on Java 25).
- Full **Java Native Interface (JNI)** support across Java 8–25 (`ristretto_vm::jni`): all 236
  `JNINativeInterface_` functions (`GetModule`, `IsVirtualThread`, `GetStringUTFLengthAsLong`),
  Invocation API (`VM::java_vm_ptr()`, Rust-namespaced entry points, and opt-in `jni-c-api` C
  symbols), unified JNI+JVMTI `JavaVM*`, `-Xcheck:jni`, JEP 178 static native libraries, and
  JEP 472 native access controls (`--enable-native-access`, `--illegal-native-access`)—compatible
  with third-party native libraries such as `sqlite-jdbc` and Rust's `jni` crate.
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
- **WebAssembly (`wasm32-wasip3`) targets:** Host-only capabilities such as dynamic JNI native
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
