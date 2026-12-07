# Ristretto keytool

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_keytool.svg)](https://crates.io/crates/ristretto_keytool)
[![License](https://img.shields.io/crates/l/ristretto_keytool)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_keytool` provides a Java compliant `keytool` key and certificate management tool backed
by `OpenJDK`'s `keytool` (`sun.security.tools.keytool.Main`) hosted inside the Ristretto virtual
machine, available both as a reusable Rust library and as an `OpenJDK`-compatible `keytool` CLI.

## CLI

```shell
cargo install ristretto_keytool
keytool -genkeypair -alias server -keyalg RSA -keysize 2048 \
    -dname "CN=example.com, O=Example" -keystore keystore.p12 \
    -storetype PKCS12 -storepass changeit -validity 365
keytool -list -v -keystore keystore.p12 -storepass changeit
```

Supports standard `OpenJDK` `keytool` commands and options (`-genkeypair`, `-list`, `-exportcert`,
`-importcert`, `-certreq`, `-gencert`, `-delete`, `-changealias`, `-storepasswd`, `-keypasswd`,
`-importkeystore`, `-genseckey`, `-printcert`, `-printcertreq`, `-printcrl`, `-showinfo`,
`-version`, `-conf <url>`, and `-J<vm-option>` launcher flags), plus `JAVA_VERSION` and `CLASSPATH`
environment variables across Java 8, 11, 17, 21, and 25.

## Library

```rust,no_run
use ristretto_keytool::{KeyTool, KeyToolError, KeyToolOptions};

#[tokio::main]
async fn main() -> Result<(), KeyToolError> {
    let keytool = KeyTool::default().await?;
    let options = KeyToolOptions::genkeypair()
        .alias("server")
        .keyalg("RSA")
        .keysize(2048)
        .dname("CN=example.com, O=Example")
        .keystore("keystore.p12")
        .storetype("PKCS12")
        .storepass("changeit")
        .validity(365);
    keytool.execute_with_options(&options).await?;
    keytool.shutdown().await?;
    Ok(())
}
```

Pass a `ristretto_vm::Configuration` to `KeyTool::new` to select a Java home or version, redirect
standard output and error streams, or customize VM behavior. On Java 22+, a single `KeyTool`
instance can be reused across multiple successful and failing invocations without terminating the
underlying VM, and `KeyToolError` preserves `OpenJDK`'s standard `keytool` exit codes.
