# Ristretto jnativescan

[![Documentation](https://docs.rs/ristretto_jnativescan/badge.svg)](https://docs.rs/ristretto_jnativescan)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jnativescan.svg)](https://crates.io/crates/ristretto_jnativescan)
[![License](https://img.shields.io/crates/l/ristretto_jnativescan)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jnativescan` provides a pure-Rust, Java compliant `jnativescan` static bytecode scanner
for detecting `native` method declarations and calls to restricted JDK methods (JNI and Foreign
Function & Memory APIs) both as a reusable, WebAssembly-compatible Rust library and as an
OpenJDK 25-compatible `jnativescan` command-line program.

## CLI

```shell
cargo install ristretto_jnativescan
jnativescan --class-path app.jar
jnativescan --class-path app.jar --release 25 --print-native-access
jnativescan --module-path mods --add-modules com.example.app
jnativescan --module-path mods --add-modules ALL-MODULE-PATH --print-native-access
```

Supports all standard OpenJDK 25 `jnativescan` options: `-?`/`-h`/`--help`, `--version`,
`--class-path <Path>` (JARs, directories, multi-release JARs, and manifest `Class-Path`),
`--module-path <Path>` (modular JARs, exploded modules, and automatic modules),
`--add-modules <String>` (including `ALL-MODULE-PATH`), `--release <Version>`,
`--print-native-access`, and `@argfile` expansion.

## Library

```rust,no_run
use ristretto_jnativescan::{ScanOptions, format_report, scan_bytes};

let bytes = std::fs::read("NativeDemo.class")?;
let options = ScanOptions::default();
let report = scan_bytes(&bytes, &options)?;
println!("{}", format_report(&report));
# Ok::<(), ristretto_jnativescan::Error>(())
```
