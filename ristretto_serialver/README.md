# Ristretto serialver

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_serialver.svg)](https://crates.io/crates/ristretto_serialver)
[![License](https://img.shields.io/crates/l/ristretto_serialver)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_serialver` provides a Java Object Serialization Specification §4.6 compliant `serialver`
implementation both as a reusable, WebAssembly-compatible Rust library and as an `OpenJDK` 25
compatible `serialver` command-line program.

## CLI

```shell
cargo install ristretto_serialver
serialver java.lang.String
serialver -classpath app.jar com.example.Customer
serialver -classpath build/classes com.example.Outer.Inner
```

Supports standard `OpenJDK` 25 `serialver` invocation (`serialver [-classpath classpath] [classname...]`),
`-J<vm-option>` passthrough flags, `CLASSPATH` environment variable fallback, wildcard JAR
classpath entries, nested-class `.` to `$` resolution, array descriptors (`[I`, `[Ljava.lang.String;`),
and automatic JDK runtime discovery (`lib/modules` JImage and `rt.jar`).

## Library

```rust,no_run
use ristretto_serialver::{format_output, serial_version_uid_from_bytes};

let bytes = std::fs::read("Customer.class")?;
let uid = serial_version_uid_from_bytes(&bytes)?;
println!("{}", format_output("com.example.Customer", uid));
# Ok::<(), ristretto_serialver::Error>(())
```
