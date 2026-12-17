# Compiler Performance Benchmarks

This directory contains the head-to-head comparison harness between the pure-Rust Ristretto Java
compiler (`ristretto_compiler` / `ristretto_javac`) and native host OpenJDK 25 `javac`.

## Targets

- **Single-file (`HelloWorld.java`)**: at least **10x faster** than native OpenJDK 25 `javac`
  (cold CLI invocation, including process startup, JDK classpath resolution, compilation, and
  `.class` emission).
- **Full JDK 25 runtime source corpus (all 70 runtime modules in `lib/src.zip` matching
  `jmods/*.jmod`, ~15,031 files / ~5.09M LOC)**: at least **2x faster** than native OpenJDK 25
  `javac` compiling the exact same multi-module source tree via
  `--module-source-path <src> -d <out> @sources.txt`.

## Running the OpenJDK Comparison

```bash
python benchmarks/compiler/run_openjdk_comparison.py
```

Options:

- `--skip-build`: reuse an already-built `target/release/javac` binary.
- `--hello-runs N`: number of timed runs for `HelloWorld.java` (default `10`).
- `--corpus-warmup N`: number of warmup runs for the full JDK 25 runtime corpus (default `0`).
- `--corpus-runs N`: number of timed runs for the full JDK 25 runtime corpus (default `1`).
- `--json PATH`: write structured benchmark results to a JSON file.

## Running Criterion Microbenchmarks

```bash
cargo bench -p ristretto_compiler
```
