# Ristretto javadoc

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_javadoc.svg)](https://crates.io/crates/ristretto_javadoc)
[![License](https://img.shields.io/crates/l/ristretto_javadoc)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_javadoc` provides a Java compliant `javadoc` API documentation generator backed by
`OpenJDK`'s `javadoc` tool hosted inside the Ristretto virtual machine, available both as a
reusable Rust library and as an `OpenJDK`-compatible `javadoc` CLI.

## CLI

```shell
cargo install ristretto_javadoc
javadoc -d docs/api -doctitle "My API" src/HelloWorld.java
```

Supports standard `OpenJDK` `javadoc` options (HTML5 output, visibility flags `-public` /
`-protected` / `-package` / `-private`, `-sourcepath`, `-classpath`, `--module-path`, `-doctitle`,
`-windowtitle`, `-header`, `-footer`, `-author`, `-version`, `-link`, `-Xdoclint`, `-quiet`,
`@argfile`, and `-J<vm-option>` launcher flags), plus `JAVA_VERSION` and `CLASSPATH` environment
variables (including Java 8 `tools.jar` support).

## Library

```rust,no_run
use ristretto_javadoc::{Javadoc, JavadocError, JavadocOptions, Visibility};

#[tokio::main]
async fn main() -> Result<(), JavadocError> {
    let javadoc = Javadoc::default().await?;
    let options = JavadocOptions::new()
        .output_directory("docs/api")
        .visibility(Visibility::Public)
        .doc_title("My API")
        .source_file("HelloWorld.java");
    javadoc.generate_with_options(&options).await?;
    javadoc.shutdown().await?;
    Ok(())
}
```

Pass a `ristretto_vm::Configuration` to `Javadoc::new` to select a Java home or version, redirect
standard output and error streams, or customize VM behavior. A single `Javadoc` instance can be
reused across multiple invocations, and `JavadocError` preserves `OpenJDK`'s standard `javadoc`
exit codes (`0`..`4`).
