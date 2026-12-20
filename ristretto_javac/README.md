# Ristretto javac

[![Documentation](https://docs.rs/ristretto_javac/badge.svg)](https://docs.rs/ristretto_javac)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_javac.svg)](https://crates.io/crates/ristretto_javac)
[![License](https://img.shields.io/crates/l/ristretto_javac)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_javac` provides a `javac` compiler both as a reusable Rust library and as a command-line
program supporting two selectable compiler backends:

- **Ristretto (`ristretto` feature, default backend)** — the pure-Rust
  [`ristretto_compiler`](../ristretto_compiler) engine with zero JVM startup overhead and optional
  classic or annotated diagnostics. When the `openjdk` feature is also enabled, invocations
  requesting Java annotation processors (`-processor`, `-processorpath`, `-proc:only`,
  `-proc:full`), `-Xplugin`, or `--enable-preview` automatically fall back to the OpenJDK backend.
  On JDK 14 and later, a registered `com.sun.source.util.Plugin` provider also triggers fallback
  so OpenJDK can evaluate `autoStart()`, even with `-proc:none`.
  OpenJDK also handles module selection (`-m` or `--module`), `-Xpkginfo` policies, and enabled
  DocLint checks. The native backend accepts `-Xdoclint:none` directly.
- **OpenJDK (`openjdk` feature)** — OpenJDK's `com.sun.tools.javac.Main` hosted inside
  [`ristretto_vm`](../ristretto_vm).

Both compiler backend features are enabled by default.

## Cargo Features

| Feature | Default | Description |
| --- | :---: | --- |
| `ristretto` | Yes | Enables the pure-Rust `ristretto_compiler` backend (`CompilerBackend::Ristretto`, default when enabled) and `ErrorFormat` / `ColorMode` diagnostic options. |
| `openjdk` | Yes | Enables the OpenJDK `javac` backend hosted in `ristretto_vm` (`CompilerBackend::OpenJdk`), VM configuration (`Configuration`, `Compiler::new`, `Compiler::vm`), and automatic fallback for annotation processors, plugins, and `--enable-preview`. |
| `tls-rustls-aws-lc-rs` | Yes | HTTPS runtime downloads using `rustls` with `aws-lc-rs`. |
| `tls-rustls-ring` | No | HTTPS runtime downloads using `rustls` with the `ring` provider. |
| `tls-native-tls` | No | HTTPS runtime downloads using the platform native TLS stack. |
| `url` | No | Support loading class path entries from HTTP(S) URLs. |

At least one of `ristretto` or `openjdk` must be enabled; compiling with neither enabled produces a
compile-time error.

### Selecting a single compiler backend

To depend only on the pure-Rust compiler without compiling or linking `ristretto_vm`:

```toml
[dependencies]
ristretto_javac = { version = "0.37.0", default-features = false, features = ["ristretto", "tls-rustls-aws-lc-rs"] }
```

To depend only on the OpenJDK compiler hosted in `ristretto_vm` without compiling
`ristretto_compiler`:

```toml
[dependencies]
ristretto_javac = { version = "0.37.0", default-features = false, features = ["openjdk", "tls-rustls-aws-lc-rs"] }
```

## CLI

```shell
cargo install ristretto_javac
javac -d classes HelloWorld.java
```

The default `classic` diagnostic format reports the file, line, message and a caret.
Choose `annotated` for error codes, labeled source spans and suggested fixes.
Set the format with `--error-format` or `RISTRETTO_ERROR_FORMAT`. A command-line
setting takes precedence over the environment variable.

With JDK 9 or later, the CLI and `Compiler::compile` prepend options from
`JDK_JAVAC_OPTIONS`. In-memory compilation uses the options passed to the API.

```shell
# Use the pure-Rust Ristretto compiler with annotated diagnostics
javac --backend=ristretto --error-format=annotated -d classes HelloWorld.java

# Use the OpenJDK compiler hosted inside ristretto_vm
javac --backend=openjdk -d classes HelloWorld.java

# Equivalent environment variables
RISTRETTO_JAVAC_BACKEND=openjdk javac -d classes HelloWorld.java
RISTRETTO_ERROR_FORMAT=annotated javac -d classes HelloWorld.java
```

Install the CLI with only the pure-Rust compiler (no JVM dependency):

```shell
cargo install ristretto_javac --no-default-features --features ristretto,tls-rustls-aws-lc-rs
```

Install the CLI with only the OpenJDK backend:

```shell
cargo install ristretto_javac --no-default-features --features openjdk,tls-rustls-aws-lc-rs
```

## Library

Set `Compiler::builder().add_system_property("user.dir", project_directory)` to resolve
relative inputs, search paths, argument files and outputs within a project. Each compiler
uses its own directory without changing the process working directory.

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

Or compile in memory using the one-shot helper:

```rust,no_run
#[tokio::main]
async fn main() -> ristretto_javac::Result<()> {
    let classes = ristretto_javac::compile_source("Hello", "public class Hello {}").await?;
    let _class_path = classes.to_class_path("in-memory").await?;
    Ok(())
}
```

Configure the backend, diagnostic format, Java home/version, or streams with `Compiler::builder()`:

```rust,no_run
use ristretto_javac::{Compiler, CompilerBackend, ErrorFormat, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let compiler = Compiler::builder()
        .backend(CompilerBackend::Ristretto)
        .error_format(ErrorFormat::Annotated)
        .java_version("25")
        .build()
        .await?;
    compiler.compile(&["-d", "classes", "HelloWorld.java"]).await?;
    compiler.shutdown().await?;
    Ok(())
}
```

When the `openjdk` feature is enabled, you can also pass a pre-built `Configuration` to
`Compiler::new` or `CompilerBuilder::configuration` to customize VM behavior.
`Compiler::try_vm()` borrows the VM if it has already started. On native platforms,
`Compiler::vm()` starts the shared fallback VM on first use if necessary and waits for it.
Select `CompilerBackend::OpenJdk` at construction to handle startup errors through the builder
or to use `vm()` on WebAssembly.

`Error` preserves standard `javac` failure categories and exit codes.
