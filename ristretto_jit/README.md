# Ristretto JIT

[![Documentation](https://docs.rs/ristretto_jit/badge.svg)](https://docs.rs/ristretto_jit)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jit.svg)](https://crates.io/crates/ristretto_jit)
[![License](https://img.shields.io/crates/l/ristretto_jit)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

Ristretto JIT provides a Cranelift-backed Just-In-Time compiler (`FastCompiler`) for the Ristretto
VM. It lowers JVM bytecode directly against the flat Generational Immix heap layout so hot Java
methods execute natively on the host machine without interpreter dispatch overhead.

## Features

- **Static and instance methods**: Compiles static methods, instance methods, and constructors
  (`<init>`) with direct native JIT-to-JIT calls.
- **Inline TLAB bump allocation**: Fast-path object and array allocation (`new`, `newarray`,
  `anewarray`) directly into thread-local Immix allocation buffers.
- **GC write barriers & safepoints**: Flat card-marking generational write barriers, 1-byte guarded
  SATB pre-write barriers, and single-load loop-backedge safepoint polls for zero-STW concurrent
  garbage collection.
- **Precise root maps & call-frame metadata**: Stack-allocated `FastShadowFrame` root maps for exact
  GC root scanning, paired with lightweight frame metadata (declaring class, method, bytecode
  offset, and inline frame ID) for exact stack traces and `StackWalker` / `@CallerSensitive`
  resolution.
- **Inline caches & inlining**: Per-site inline caches (`AllocIc`, `FieldIc`, `StaticIc`,
  `TypeCheckIc`, 4-way polymorphic `CallIc`, `IndyIc`) and bounded callee inlining.
- **Language fast paths**: Native `invokedynamic` (lambdas, `StringConcatFactory`, direct
  `ConstantCallSite` targets, and dynamic `MutableCallSite`/`VolatileCallSite` fallback) and
  `synchronized` methods / `monitorenter` / `monitorexit` with fast uncontended monitor acquisition.
- **Structured exceptions**: Native exception dispatch and handler matching across compiled frames.

## Platform Support

Native JIT compilation is enabled on 64-bit little-endian platforms supported by Cranelift:

- `x86_64` (Intel/AMD 64-bit: Linux, macOS, Windows, BSD)
- `aarch64` (ARM 64-bit: Linux, macOS, Windows, BSD)
- `riscv64` (RISC-V 64-bit: Linux)

Other platforms (including WebAssembly, 32-bit targets, and big-endian architectures) execute
cleanly on the Ristretto VM interpreter.

## Exclusions

Methods containing any of the following remain interpreted:

- Legacy `jsr` / `jsr_w` / `ret` / `ret_w` subroutines
- `native` or `abstract` methods, or methods exceeding `CALL_ARGUMENT_CAPACITY` (255) parameters
