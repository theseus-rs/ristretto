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
and JDK toolchain (`appletviewer`, `java`, `javac`, `javadoc`, `javap`, `javaws`, `jar`, `jarsigner`,
`jdb`, `jdeprscan`, `jdeps`, `jfr`, `jimage`, `jlink`, `jmod`, `jnativescan`, `jshell`, `keytool`,
`ristretto-lsp`, `serialver`) written in Rust**—supporting **Java 8, 11, 17, 21, and 25**, **headful AWT, Swing,
Java2D, Applets, and JNLP**, a **zero-STW generational Immix garbage collector**, a **Cranelift
fast-path JIT**, and **client-side WebAssembly (`wasm32-wasip3`)** execution.

> **Try it in your browser (zero server, 100% client-side WebAssembly):**
> [JVM Playground](https://theseus-rs.github.io/ristretto/playground/) (Java 8–25, Kotlin, Groovy,
> Scala 2 & 3, Clojure) · [Interactive JShell](https://theseus-rs.github.io/ristretto/jshell/) ·
> [Browser Desktop](https://theseus-rs.github.io/ristretto/desktop/) (AWT, Swing, SwingSet, Applets &amp; JNLP) ·
> [DOOM](https://theseus-rs.github.io/ristretto/doom/) (JPC x86 Emulator) ·
> [CLI & Docs](https://theseus-rs.github.io/ristretto/)

## Why Ristretto?

- **Embeddable & Async-Native in Rust:** Embed a JVM directly inside a Rust/Tokio application without
  mandatory JNI C-ABI scaffolding—or bridge existing native C/C++/Rust libraries via full JNI (`ristretto_vm::jni`,
  `jni-rs`, and the Invocation API). Redirect `stdin`/`stdout`/`stderr`,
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
| **Mature Ecosystem & Peak C2 Throughput**        | Growing (1,957 conformance tests)          | Industry standard                     | Industry standard         | Broad browser Java         |

## Performance Highlights

### Garbage Collector Benchmarks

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

*Methodology note: Ristretto has no global STW rendezvous by design, instead incurring bounded
per-mutator stalls (`handshake_self_scan`, `allocation_assist`, `make_room_recovery`, measured via
`--features pause-recorder`). The four core allocating workloads run a single mutator with `<7%`
retained live set (`reference-array` writes 2 of 4,097 slots, favoring selective card-tracked
re-zeroing) and trade higher peak RSS for low nursery tail latency; `GcBench.java` also includes
`multi-thread` and `fragmentation` (~32% live set, dense arrays) stress workloads.*

See [benchmarks/gc/PERFORMANCE.md](benchmarks/gc/PERFORMANCE.md) for the complete data tables, all
six OpenJDK 25 collectors, WASI/Wasmtime benchmarks, peak RSS, and full reproduction instructions.

### Standard Compute & OOP Benchmarks (AWFY + SciMark 2.0)

Measured on **19 unmodified standard JVM benchmarks** (**Are We Fast Yet** 14 + **NIST SciMark 2.0** 5)
comparing Ristretto's Cranelift Fast-Path JIT against **OpenJDK 25 C2 (default)** and **OpenJDK 25 C1**
(`-XX:TieredStopAtLevel=1`), plus WASI (`wasm32-wasip3`) and Native Interpreted vs. OpenJDK `-Xint` (`342/342`
runs passed, `0` failures).

<p align="center">
  <img src="benchmarks/standard/results/graphs/normalized_vs_c2.svg" alt="Ristretto vs OpenJDK 25 C2 and C1 normalized performance across AWFY and SciMark 2.0">
</p>

See [benchmarks/standard/PERFORMANCE.md](benchmarks/standard/PERFORMANCE.md) for the complete data
tables across all 19 benchmarks, warmup curves, peak RSS, JIT execution telemetry, and WASI
comparisons.

### Cold Startup & First-Iteration Latency

Measured across cold JVM launches comparing Ristretto (JIT, JIT + CDS, Interp + CDS, WASI, and WASI
AOT + CDS) against OpenJDK 25 (`C2`, `C1`, and `-Xint`) — kept separate from the steady-state
compute geometric mean above.

<p align="center">
  <img src="benchmarks/standard/results/graphs/startup_comparison.svg" alt="Ristretto vs OpenJDK 25 cold JVM startup and first-iteration latency">
</p>

### Application & Subsystem Benchmarks (Per-Suite Overview)

Real-world application suites (**[DaCapo 23.11 Chopin](benchmarks/dacapo/README.md)**, 9 workloads,
and **[Renaissance 0.16](benchmarks/renaissance/README.md)**, 7 workloads) alongside AWFY Micro,
AWFY Macro, and SciMark 2.0 on the same host (`Intel Core i9-14900`, OpenJDK 25), with each suite
reporting its own independent geometric mean rather than pooling heterogeneous suites together.

<p align="center">
  <img src="benchmarks/results/graphs/suite_overview.svg" alt="Per-suite geometric mean overview comparing Ristretto Immix JIT against OpenJDK 25 C2 and C1 across AWFY Micro, AWFY Macro, SciMark 2.0, DaCapo, and Renaissance">
</p>

See [benchmarks/PERFORMANCE.md](benchmarks/PERFORMANCE.md) for the DaCapo and Renaissance workload
tables, normalized charts, and peak RSS comparisons, and
[benchmarks/jmh/README.md](benchmarks/jmh/README.md) for the Java LTS JMH subsystem suite
(`benchmarks/plot_app_suites.py`).

## Getting Started

Try the [JVM playground](https://theseus-rs.github.io/ristretto/playground/) to compile and run
Java, Kotlin, Groovy, Scala, and Clojure entirely in your browser, without installing a JDK.
[JShell](https://theseus-rs.github.io/ristretto/jshell/) evaluates Java snippets, expressions, and
methods in a persistent interactive session,
[Browser Desktop](https://theseus-rs.github.io/ristretto/desktop/) runs interactive AWT, Swing,
SwingSet, Applets (with LiveConnect `JSObject`), and JNLP Web Start apps directly on HTML5 Canvas,
and [DOOM](https://theseus-rs.github.io/ristretto/doom/) plays Shareware DOOM v1.9 inside the
pure-Java JPC x86 emulator on Ristretto WebAssembly.

The complete Ristretto JDK toolchain (all 20 CLI tools) can be installed with a single command:

### Homebrew (macOS / Linux)

```shell
brew install theseus-rs/tap/ristretto
```

*(Once published to Homebrew Core, `brew install ristretto` will also be available. On macOS,
`ristretto` is keg-only to avoid shadowing `/usr/bin/java`; prepend
`$(brew --prefix ristretto)/bin` to `PATH`.)*

### Linux / macOS

```shell
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/theseus-rs/ristretto/releases/latest/download/ristretto-installer.sh | sh
```

### Windows

```powershell
irm https://github.com/theseus-rs/ristretto/releases/latest/download/ristretto-installer.ps1 | iex
```

Standalone `java` installers (`ristretto_java-installer.sh`, `ristretto_java-installer.ps1`, MSI),
prebuilt archives for 59 targets, and per-crate `cargo install ristretto_<tool>` instructions are
available on the [ristretto](https://theseus-rs.github.io/ristretto/) site and
[GitHub Releases](https://github.com/theseus-rs/ristretto/releases/latest).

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

The `javac` compiler is available as both a CLI and a reusable Rust library (`ristretto_javac`),
powered by the pure-Rust Java 1.0–25 [`ristretto_compiler`](ristretto_compiler) engine by default (with optional classic
or annotated diagnostics and automatic OpenJDK fallback for annotation
processors, plugins, and `--enable-preview`):

```shell
cargo install ristretto_javac
javac -d classes HelloWorld.java
```

Rust applications can embed and reuse `ristretto_javac` (or depend directly on
[`ristretto_compiler`](ristretto_compiler) for zero-JVM compilation and incremental LSP analysis):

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

let bytes = std::fs::read("HelloWorld.class") ?;
let options = Options::verbose().with_visibility(Visibility::Private);
let disassembly = format_bytes( & bytes, & options) ?;
println!("{disassembly}");
```

### More Examples

See [`examples/`](examples/README.md) for runnable Rust examples covering class file reading and
writing, class loading, embedded JVM execution, file and in-memory Java compilation, bidirectional
`jni-rs` interop, SQLite JDBC CRUD via JNI, Maven dependency resolution, a Spring Boot + embedded
PostgreSQL showcase, `javax.sound` audio/MIDI playback, and the clean-room
[`swingset`](examples/swingset/README.md) showcase (Desktop Swing, `--applet`, and `--jnlp` modes).

## Features

- Standard runtime classes backed by LTS versions of [AWS Corretto](https://github.com/corretto)
  (Java 8, 11, 17, 21, and 25).
- Flexible class loading from directories, JARs, JMODs, JImage files, in-memory buffers, and URLs.
- Built-in support for reading, writing, and strictly verifying Java bytecode (`ristretto_classfile`).
- Pure-Rust Java 1.0–25 compiler and incremental LSP analysis library targeting JVM bytecode with
  classic or annotated diagnostics (`ristretto_compiler`), plus a full LSP 3.17 language server
  library and CLI (`ristretto_lsp` / `ristretto-lsp`).
- JDK-compatible CLIs and reusable Rust libraries:
    - `java` runtime (`ristretto_java`), `javac` compiler (`ristretto_javac`, backed by
      `ristretto_compiler` with optional OpenJDK fallback, file or in-memory),
      `javadoc` API docs (`ristretto_javadoc`), `javap` disassembler (`ristretto_javap`), and
      `jshell` REPL (`ristretto_jshell`).
    - `jdb` debugger (`ristretto_jdb`) with JDWP/JVMTI support, `jfr` Flight Recorder CLI (`ristretto_jfr`), `jdeps`
      bytecode dependency analyzer (`ristretto_jdeps`), `jdeprscan`
      deprecated API scanner (`ristretto_jdeprscan`), `jnativescan` native-access scanner (`ristretto_jnativescan`), and
      `serialver` `serialVersionUID` inspector (`ristretto_serialver`).
    - `jar` (`ristretto_jar`), `jarsigner` JAR signer and verifier (`ristretto_jarsigner`),
      `keytool` key and certificate manager (`ristretto_keytool`), `jmod` (`ristretto_jmod`),
      `jimage` (`ristretto_jimage`), and `jlink` custom runtime image linker (`ristretto_jlink`).
    - `appletviewer` (`ristretto_appletviewer`) for AWT/Swing applets (`<applet>`/`<object>`/`<embed>`,
      LiveConnect `netscape.javascript.JSObject`, sandboxed execution) and `javaws` (`ristretto_javaws`)
      for JSR-56 Java Web Start (`.jnlp` parser, local cache, offline mode, and all 10 `javax.jnlp.*`
      services).
- Headful **AWT, Swing, and Java2D** across Java 8–25 via a pure-Rust `DisplayBackend` (`ristretto_gui`)
  with native `winit` + `wgpu` window presentation on Linux, macOS, and Windows, an offscreen virtual
  framebuffer for headless testing, and a non-blocking WASI host bridge for browser HTML5 Canvas + Web Audio.
- Interpreter support for all Java bytecodes including `invokedynamic`, JPMS modules, `VarHandle`,
  `MethodHandle`, and Foreign Function & Memory (FFM).
- Full `SecurityManager`, `AccessController`, dynamic `ProtectionDomain`, `Policy`, and signed JAR
  verification support matching OpenJDK per-version semantics across Java 8–25 (`-Djava.security.manager`,
  `-Djava.security.policy`, [JEP 411](https://openjdk.org/jeps/411) `allow`/`disallow` & deprecation
  warnings on Java 17/21, and [JEP 486](https://openjdk.org/jeps/486) permanent disablement on Java 25).
- Full **Java Native Interface (JNI)** support across Java 8–25 (`ristretto_vm::jni`): all 236
  `JNINativeInterface_` slots (232 JNI functions + 4 reserved slots, including `GetModule`,
  `IsVirtualThread`, and `GetStringUTFLengthAsLong`),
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

Ristretto provides Rust implementations for all core and desktop JDK native subsystems across
Java 8–25 (including `java.base`, I/O, NIO, networking, FFM, JMX, JFR, instrumentation, Attach/JDI,
OS security providers, `javax.sound`, and headful/headless `java.desktop` AWT, Swing, Java2D,
fonts/shaping, ImageIO, and LCMS). Calling an unsupported native method throws
`java.lang.UnsatisfiedLinkError`. The remaining limitations are:

- **Hardware-specific Java2D pipelines:** Window-system and offscreen Java2D rendering uses
  Ristretto's pure-Rust software rasterizer presented via `wgpu` (native) or HTML5 Canvas (browser)
  rather than legacy OpenGL/Metal/Direct3D/XRender/GDI native driver pipelines, and OS-native
  accessibility bridges (`JAWT`/screen readers) are not bridged to platform assistive frameworks.
- **JVMCI / HotSpot compiler internals:** `jdk.vm.ci.runtime.JVMCI` (Ristretto uses Cranelift
  rather than HotSpot/Graal JVMCI).
- **JNI native downcalls & Invocation API hooks:** Dynamic JNI native method dispatch targets
  `x86_64` and `aarch64` hosts (Linux, macOS, Windows); architectures without native downcall
  trampolines (such as `riscv64` and `s390x`) do not support dynamic JNI downcalls. Invocation API
  `vfprintf`, `exit`, and `abort` VM option hooks are accepted as no-ops.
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
