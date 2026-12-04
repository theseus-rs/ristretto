# Ristretto jshell

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jshell.svg)](https://crates.io/crates/ristretto_jshell)
[![License](https://img.shields.io/crates/l/ristretto_jshell)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jshell` provides a Java compliant `jshell` interactive REPL both as a reusable Rust
library and as an OpenJDK-compatible `jshell` command-line program hosted on the Ristretto virtual
machine.

## CLI

```shell
cargo install ristretto_jshell
jshell
```

Supports standard OpenJDK `jshell` options including `--class-path`, `--module-path`,
`--add-modules`, `--add-exports`, `--enable-native-access`, `--enable-preview`, `--startup`,
`--no-startup`, `--feedback` (`normal`, `concise`, `verbose`, `silent`), `-q`, `-s`, `-v`,
`-C<flag>`, `-R<flag>`, `-J<vm-option>`, `--execution`, `--version`, `--show-version`, `--help`,
and `--help-extra` / `-X`. By default snippets execute in-process with `--execution local`.

## Library

```rust,no_run
use ristretto_jshell::{FeedbackMode, JShell, JShellError, JShellOptions};

#[tokio::main]
async fn main() -> Result<(), JShellError> {
    let jshell = JShell::default().await?;
    let options = JShellOptions::new()
        .with_feedback(FeedbackMode::Concise)
        .with_no_startup(true);
    let output = jshell.eval_script("int x = 42;\nx * 2\n/exit\n", &options).await?;
    println!("{}", output.stdout);
    jshell.shutdown().await?;
    Ok(())
}
```
