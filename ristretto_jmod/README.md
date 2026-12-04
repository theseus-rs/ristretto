# Ristretto jmod

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jmod.svg)](https://crates.io/crates/ristretto_jmod)
[![License](https://img.shields.io/crates/l/ristretto_jmod)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jmod` provides a pure-Rust, Java compliant `jmod` archive library and an
OpenJDK-compatible `jmod` command-line tool for creating, listing, describing, extracting, and
hashing `.jmod` module archives.

## CLI

```shell
cargo install ristretto_jmod
jmod list java.logging.jmod
jmod describe java.logging.jmod
jmod create --class-path build/classes --main-class com.example.Main my.module.jmod
jmod extract --dir out my.module.jmod
jmod hash --module-path jmods --hash-modules 'com\.example\..*'
```

Supports all OpenJDK `jmod` operation modes (`create`, `extract`, `list`, `describe`, `hash`)
and options including `--class-path`, `--cmds`, `--config`, `--header-files`, `--legal-notices`,
`--libs`, `--man-pages`, `--main-class`, `--module-version`, `--target-platform`,
`--do-not-resolve-by-default`, `--warn-if-resolved`, `--exclude`, `--compress=zip-0..zip-9`,
`--date`, `--dir`, `--hash-modules`, `--module-path`/`-p`, `--dry-run`, `--help`, `--help-extra`,
`--version`, and `@argfile`.

## Library

```rust,no_run
use ristretto_jmod::{JmodArchive, JmodSection};

let mut archive = JmodArchive::open("java.logging.jmod")?;
let description = archive.module_description()?;
println!("{}", description.describe());

for entry in archive.section_entries(JmodSection::Classes)? {
    println!("{}", entry.full_name());
}
# Ok::<(), ristretto_jmod::Error>(())
```
