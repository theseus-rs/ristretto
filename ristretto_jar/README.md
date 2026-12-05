# Ristretto jar

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jar.svg)](https://crates.io/crates/ristretto_jar)
[![License](https://img.shields.io/crates/l/ristretto_jar)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jar` provides a pure-Rust, Java compliant `jar` archive library (including
WebAssembly `wasm32-wasip2` support) and an OpenJDK-compatible `jar` command-line program.

## CLI

```shell
cargo install ristretto_jar
jar --create --file app.jar --main-class com.example.Main -C classes .
```

Supports OpenJDK `jar` modes and modifiers:

- Modes: `-c`/`--create`, `-t`/`--list`, `-x`/`--extract`, `-u`/`--update`,
  `-i`/`--generate-index`, `-d`/`--describe-module`, `--validate`.
- Modifiers: `-f`/`--file` (or stdin/stdout streaming), `-v`/`--verbose`,
  `-e`/`--main-class`, `-m`/`--manifest`, `-M`/`--no-manifest`, `-0`/`--no-compress`,
  `-P`, `-C`, `--dir`, `-k`/`--keep-old-files`, `--release`, `--date`,
  `--module-version`, `--hash-modules`, `-p`/`--module-path`,
  `--do-not-resolve-by-default`, `--warn-if-resolved`, `@argfile`, and legacy
  compatibility mode (`jar cvf`, `jar tf`, `jar xf`, `jar cvfe`, `jar cvfm`).

## Library

```rust,no_run
use ristretto_jar::{JarBuilder, list_jar_bytes, validate_jar_bytes};

let jar_bytes = JarBuilder::new()
    .main_class("com.example.Main")
    .add_bytes("com/example/Main.class", b"\xca\xfe\xba\xbe")
    .finish_bytes()?;

let entries = list_jar_bytes(&jar_bytes)?;
assert!(entries.iter().any(|entry| entry.name == "META-INF/MANIFEST.MF"));
# Ok::<(), ristretto_jar::Error>(())
```
