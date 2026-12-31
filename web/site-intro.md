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
variables and methods, and experiment with Java in a persistent interactive session.

[Open Desktop](https://theseus-rs.github.io/ristretto/desktop/) to run full AWT, Swing (including
the SwingSet showcase), Applets (with `netscape.javascript.JSObject` LiveConnect), and JNLP / Java
Web Start applications directly on an interactive browser canvas.

[Play DOOM](https://theseus-rs.github.io/ristretto/doom/) to run Shareware DOOM v1.9 inside the
pure-Java JPC x86 PC emulator on Ristretto WebAssembly with Wasm JIT and Web Audio. Switch between
all four pages with the dropdown beside the Ristretto name.

### Why Ristretto?

- **Embeddable & Async-Native:** Run JVM bytecode and `javac` directly inside Rust/Tokio
  applications with virtualized I/O, in-memory compilation, Maven POM parsing, and dependency
  resolution.
- **Zero-Server Browser & Edge WASM:** Permissively licensed (MIT / Apache-2.0) `wasm32-wasip3`
  execution for browser playgrounds, interactive documentation, and sandboxed edge workloads.
- **Zero-STW Immix GC + Cranelift JIT:** Flat packed heap layout, inline TLAB allocation, and
  parallel mark/sweep with zero global stop-the-world pauses across `x86_64`, `aarch64`, and
  `riscv64`.

### Performance & Conformance

Benchmarked on a 64 MiB bounded heap against all six reclaiming OpenJDK 25 HotSpot GCs
([GC benchmark report](https://github.com/theseus-rs/ristretto/blob/main/benchmarks/gc/PERFORMANCE.md))
and across 19 standard compute and OOP workloads from Are We Fast Yet and NIST SciMark 2.0
([standard benchmark report](https://github.com/theseus-rs/ristretto/blob/main/benchmarks/standard/PERFORMANCE.md)).

Verified by **1,957 specification-anchored differential conformance cases** across **86 suites**
(JVMS Chapters 1–7 & JIT, JLS, Core SE APIs, Standard Modules / JPMS, JNI, and JDK CLI Tools)
comparing both interpreter and JIT against OpenJDK 8, 11, 17, 21, and 25
([conformance suite](https://github.com/theseus-rs/ristretto/blob/main/docs/conformance/README.md)).

### Install the CLI

Install the entire Ristretto JDK toolchain (all 20 CLI tools) at once:

- **Homebrew (macOS / Linux):** `brew install theseus-rs/tap/ristretto` (or `brew install ristretto` once published to Homebrew Core)
- **Linux / macOS shell installer:** `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/theseus-rs/ristretto/releases/latest/download/ristretto-installer.sh | sh`
- **Windows PowerShell installer:** `irm https://github.com/theseus-rs/ristretto/releases/latest/download/ristretto-installer.ps1 | iex`

Or browse individual CLI tools and Rust embedding libraries:

- **Ristretto `appletviewer` tool:** See [ristretto_appletviewer](https://theseus-rs.github.io/ristretto/ristretto_appletviewer/)
  for running AWT/Swing applets from the CLI or Rust.
- **Ristretto `java` runtime:** See [ristretto_java](https://theseus-rs.github.io/ristretto/ristretto_java/)
  for standalone shell, PowerShell, MSI, and Cargo installers.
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
- **Ristretto `javaws` Web Start launcher:** See [ristretto_javaws](https://theseus-rs.github.io/ristretto/ristretto_javaws/)
  for launching JNLP / Java Web Start applications from the CLI or Rust.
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
- **Ristretto `ristretto-lsp` language server:** See [ristretto_lsp](https://theseus-rs.github.io/ristretto/ristretto_lsp/)
  for pure-Rust Java LSP 3.17 CLI installation and incremental analysis library usage.
- **Ristretto `serialver` tool:** See [ristretto_serialver](https://theseus-rs.github.io/ristretto/ristretto_serialver/)
  for `serialVersionUID` inspection CLI installation and Rust library usage.
- **Source & Rust crates:** Browse the repository on
  [GitHub](https://github.com/theseus-rs/ristretto) or embed
  [`ristretto_vm`](https://crates.io/crates/ristretto_vm) directly in Cargo projects.
