# Ristretto javap

[![Documentation](https://docs.rs/ristretto_javap/badge.svg)](https://docs.rs/ristretto_javap)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_javap.svg)](https://crates.io/crates/ristretto_javap)
[![License](https://img.shields.io/crates/l/ristretto_javap)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_javap` provides a Java 25 compliant `javap` class file disassembler both as a reusable
Rust library and as an OpenJDK-compatible `javap` command-line program.

## CLI

```shell
cargo install ristretto_javap
javap -v -p HelloWorld.class
```

Supports standard OpenJDK 25 `javap` options including `-v`/`-verbose`, `-c`, `-l`, `-s`,
`-sysinfo`, `-verify`, `-constants`, `-public`, `-protected`, `-package`, `-p`/`-private`,
`-cp`/`-classpath`/`--class-path`, `-bootclasspath`, `--module`/`-m`, `--module-path`, `--system`,
`--multi-release`, `-J<vm-option>`, `@argfile`, and `file:` / `jar:file:` / `jrt:` targets.

## Library

```rust,no_run
use ristretto_javap::{Options, Visibility, format_bytes};

let bytes = std::fs::read("HelloWorld.class")?;
let options = Options::verbose().with_visibility(Visibility::Private);
let disassembly = format_bytes(&bytes, &options)?;
println!("{disassembly}");
# Ok::<(), ristretto_javap::Error>(())
```
