# Ristretto jarsigner

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jarsigner.svg)](https://crates.io/crates/ristretto_jarsigner)
[![License](https://img.shields.io/crates/l/ristretto_jarsigner)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jarsigner` provides a Java compliant `jarsigner` JAR signing and verification tool
backed by `OpenJDK`'s `jarsigner` hosted inside the Ristretto virtual machine, available both as a
reusable async Rust library and as an `OpenJDK`-compatible `jarsigner` CLI.

## CLI

```shell
cargo install ristretto_jarsigner
jarsigner -keystore keystore.p12 -storepass changeit app.jar mykey
jarsigner -verify -verbose -certs app.jar
```

Supports standard `OpenJDK` `jarsigner` options (`-keystore`, `-storepass`, `-storetype`,
`-keypass`, `-certchain`, `-sigfile`, `-signedjar`, `-digestalg`, `-sigalg`, `-verify`, `-version`,
`-verbose[:all|grouped|summary]`, `-certs`, `-revCheck`, `-tsa`, `-tsacert`, `-tsapolicyid`,
`-tsadigestalg`, `-internalsf`, `-sectionsonly`, `-protected`, `-providerName`, `-addprovider`,
`-providerClass`, `-providerArg`, `-providerPath`, `-strict`, `-conf`, `-help` / `-?` / `-h` /
`--help`, and `-J<vm-option>` launcher flags), plus `JAVA_VERSION` and `CLASSPATH` environment
variables (including Java 8 `tools.jar` support).

## Library

```rust,no_run
use ristretto_jarsigner::{JarSigner, JarSignerError, SignOptions, VerifyOptions};

#[tokio::main]
async fn main() -> Result<(), JarSignerError> {
    let jarsigner = JarSigner::default().await?;

    let sign = SignOptions::new("app.jar", "mykey")
        .keystore("keystore.p12")
        .store_pass("changeit")
        .signed_jar("app-signed.jar");
    jarsigner.sign(&sign).await?;

    let verify = VerifyOptions::new("app-signed.jar")
        .keystore("keystore.p12")
        .store_pass("changeit")
        .verbose(true)
        .strict(true)
        .alias("mykey");
    jarsigner.verify(&verify).await?;

    jarsigner.shutdown().await?;
    Ok(())
}
```

Pass a `ristretto_vm::Configuration` to `JarSigner::new` to select a Java home or version, redirect
standard output and error streams, or customize VM behavior. A single `JarSigner` instance can be
reused across multiple signing and verification invocations, and `JarSignerError` preserves
`OpenJDK`'s exact `jarsigner` exit codes (including `-strict` warning bitmasks).
