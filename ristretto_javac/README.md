# Ristretto javac

[![Documentation](https://docs.rs/ristretto_javac/badge.svg)](https://docs.rs/ristretto_javac)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_javac.svg)](https://crates.io/crates/ristretto_javac)
[![License](https://img.shields.io/crates/l/ristretto_javac)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_javac` provides a `javac` compiler both as a reusable Rust library and as a command-line
program backed by the JDK compiler hosted inside [`ristretto_vm`](../ristretto_vm).

## CLI

```shell
cargo install ristretto_javac
javac -d classes HelloWorld.java
```

## Library

Compile files or Java source strings directly from Rust:

```rust,no_run
use ristretto_javac::{Compiler, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let compiler = Compiler::default().await?;
    compiler.compile(&["-d", "classes", "HelloWorld.java"]).await?;
    compiler.shutdown().await?;
    Ok(())
}
```

Or compile in memory using the one-shot helper or `Compiler::builder()`:

```rust,no_run
#[tokio::main]
async fn main() -> ristretto_javac::Result<()> {
    let classes = ristretto_javac::compile_source("Hello", "public class Hello {}").await?;
    let _class_path = classes.to_class_path("in-memory").await?;
    Ok(())
}
```

Use `Compiler::builder()` or pass a `Configuration` to `Compiler::new` to select a Java home or
version, redirect compiler streams, or customize VM behavior. `Error` preserves standard `javac`
failure categories and exit codes.
