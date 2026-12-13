# Ristretto Compiler

[![Documentation](https://docs.rs/ristretto_compiler/badge.svg)](https://docs.rs/ristretto_compiler)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs-ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_compiler.svg)](https://crates.io/crates/ristretto_compiler)
[![License](https://img.shields.io/crates/l/ristretto_compiler)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

A pure-Rust, high-performance Java 1.0–25 compiler and incremental analysis library targeting
standard JVM bytecode via [`ristretto_classfile`](../ristretto_classfile).

For a drop-in `javac` CLI and high-level async library with automatic JDK runtime management and
optional OpenJDK fallback, see [`ristretto_javac`](../ristretto_javac).

## Features

- Pure Rust (`#![forbid(unsafe_code)]`), WebAssembly (`wasm32-wasip3`) compatible, zero JVM
  dependency.
- Java 1.0–25 language and bytecode generation support, including `--release` historical API
  checking via `lib/ct.sym`, JPMS modules, records, sealed classes, pattern matching, switch
  expressions, text blocks, lambdas/method references, JEP 511 module imports, JEP 512 compact
  source files, and JEP 513 flexible constructor bodies.
- `ErrorFormat::Classic` diagnostics by default, with `ErrorFormat::Annotated` for labeled spans,
  diagnostic codes, ANSI color control (`ColorMode`), and suggested fixes.
- LSP-ready incremental `Workspace` and `Analysis` query APIs (`diagnostics`, `definition_at`,
  `type_at`, `hover_at`, `completions_at`, `references`, `document_symbols`, `semantic_tokens`,
  `code_actions_at`) backed by a pluggable `VirtualFileSystem`.
- Multi-threaded compilation pipeline via `rayon` on native targets.

## Usage

### Compile Java source in memory

```rust,no_run
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, ErrorFormat, Result, SourceUnit,
};

fn main() -> Result<()> {
    let options = CompilerOptions {
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Auto,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::new(options)?;
    let source = SourceUnit::from_class_name(
        "HelloWorld",
        "public class HelloWorld { public static void main(String[] args) {} }",
    );
    let output = compiler.compile_sources(&[source])?;
    assert!(output.classes.contains_key("HelloWorld"));
    Ok(())
}
```

### Compile files using `javac` flags

```rust,no_run
use ristretto_compiler::{Compiler, CompilerOptions, Result};

fn main() -> Result<()> {
    let options = CompilerOptions::parse_javac_args(&[
        "--release",
        "21",
        "--error-format",
        "annotated",
        "-d",
        "classes",
        "HelloWorld.java",
    ])?;
    let compiler = Compiler::new(options)?;
    compiler.compile_files()?;
    Ok(())
}
```

### Incremental analysis (`Workspace` / LSP queries)

```rust,no_run
use ristretto_compiler::{CompilerOptions, MemoryFileSystem, Result, Workspace};
use std::path::Path;
use std::sync::Arc;

fn main() -> Result<()> {
    let vfs = Arc::new(MemoryFileSystem::new());
    let mut workspace = Workspace::new(CompilerOptions::default(), vfs)?;
    let source = "public class Main { void run() { String s = \"hi\"; s. } }";
    workspace.set_file("Main.java", source);

    let analysis = workspace.analysis();
    if let Some(file_id) = analysis.file_id(Path::new("Main.java")) {
        let dot = u32::try_from(source.find("s.").unwrap_or(0) + 2).unwrap_or(0);
        let completions = analysis.completions_at(file_id, dot);
        let diagnostics = analysis.diagnostics(file_id);
        println!("{} completions, {} diagnostics", completions.len(), diagnostics.len());
    }
    Ok(())
}
```

## Limitations

When using `ristretto_compiler` standalone (outside `ristretto_javac` with the `openjdk` fallback
feature):

- **Annotation processing (JSR 269):** Invocations requesting annotation processors (`-processor`,
  `-processorpath`, `-proc:only`, `-proc:full`) require attaching an `AnnotationProcessorHost` via
  `Compiler::with_annotation_host` (or using `ristretto_javac` with the `openjdk` feature);
  otherwise compilation returns `Error::AnnotationProcessingRequired`.
- **Preview features, compiler plugins, and OpenJDK-only tools:** `--enable-preview`, `-Xplugin`,
  DocLint checks (other than `-Xdoclint:none`), module selection (`-m` / `--module`), and
  `-Xpkginfo` policies are not executed standalone (`ristretto_javac` automatically delegates these
  to its OpenJDK backend when enabled).
- **Source character encodings (`-encoding`):** Supports 7 built-in Java charsets (`UTF-8`,
  `US-ASCII`, `ISO-8859-1`, `UTF-16`, `UTF-16BE`, `UTF-16LE`, and `windows-1252` / `Cp1252`).
  Other charset names return `Error::InvalidOption`.
- **Platform JDK classes:** Compiling against standard library classes requires an accessible JDK
  (`CompilerOptions::java_home`, `JAVA_HOME`, `~/.ristretto`, or `/jdk` on WASI) or an explicit
  boot classpath / `ClassPathIndex`.
- **Global symbol interning:** Interned `Symbol` strings are retained for the process lifetime for
  lock-free `O(1)` lookup, so long-lived hosts should avoid calling `Symbol::intern` on transient
  tokens directly.
