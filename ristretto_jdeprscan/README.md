# Ristretto jdeprscan

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jdeprscan.svg)](https://crates.io/crates/ristretto_jdeprscan)
[![License](https://img.shields.io/crates/l/ristretto_jdeprscan)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jdeprscan` provides a Java compliant `jdeprscan` static deprecation scanner both as a
reusable, WebAssembly-compatible Rust library and as an OpenJDK 25-compatible `jdeprscan`
command-line program.

## CLI

```shell
cargo install ristretto_jdeprscan
jdeprscan app.jar
jdeprscan --for-removal --release 21 app.jar
jdeprscan --class-path lib.jar com.example.App$Nested
jdeprscan --list --for-removal --release 25
```

Supports standard OpenJDK 25 `jdeprscan` options including `--class-path`, `--for-removal`,
`--full-version`, `-?`/`-h`/`--help`, `-l`/`--list`, `--release 8..25`, `-v`/`--verbose`,
`--version`, and `-J<vm-option>`.

## Library

```rust,no_run
use ristretto_jdeprscan::{ScanOptions, format_report, scan_bytes};

let bytes = std::fs::read("MyApp.class")?;
let options = ScanOptions::default().with_release(25).with_for_removal(false);
let report = scan_bytes(&bytes, &options)?;
println!("{}", format_report(&report, false));
# Ok::<(), ristretto_jdeprscan::Error>(())
```
