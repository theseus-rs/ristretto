# Ristretto CLI

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_java.svg)](https://crates.io/crates/ristretto_java)
[![License](https://img.shields.io/crates/l/ristretto_java)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

## Getting Started

Command line interface for the Ristretto [JVM](https://docs.oracle.com/javase/specs/jvms/se25/html/index.html).

## Usage & Options

```shell
# Run a compiled class
java -cp . HelloWorld

# Run an executable JAR
java -jar app.jar

# Launch a Java source file directly (JEP 330)
java --source 25 HelloWorld.java

# Run a modular application
java -p mods -m my.module/com.example.Main
```

Supported options:

| Option                                                               | Description                                                                   |
|----------------------------------------------------------------------|-------------------------------------------------------------------------------|
| `-cp`, `--cp`, `-classpath`, `--classpath`, `-class-path`, `--class-path <PATH>` | Class search path of directories and zip/JAR files                            |
| `-jar`, `--jar <JAR>`                                                | Execute a JAR file                                                            |
| `--source <RELEASE>`                                                 | Launch a `.java` source file using the specified Java release                 |
| `-m`, `--module <MODULE[/MAINCLASS]>`                                | Execute a module and optional main class                                      |
| `-p`, `--module-path <PATH>`                                         | Module path for modular JARs                                                  |
| `--upgrade-module-path <PATH>`                                       | Upgrade module path                                                           |
| `--add-modules <MODULE[,...]>`                                       | Additional root modules (`ALL-DEFAULT`, `ALL-SYSTEM`, or module names)        |
| `--limit-modules <MODULE[,...]>`                                     | Limit observable modules                                                      |
| `--add-reads <SOURCE=TARGET,...>`                                    | Add module read edges                                                         |
| `--add-exports <SOURCE/PACKAGE=TARGET,...>`                          | Export a package to target modules                                            |
| `--add-opens <SOURCE/PACKAGE=TARGET,...>`                            | Open a package for deep reflection                                            |
| `--patch-module <MODULE=PATH>`                                       | Override or augment a module with classes and resources                       |
| `--enable-preview`                                                   | Allow classes to depend on preview features of the active release             |
| `--finalization=enabled\|disabled`                                   | Enable or disable object finalization (JEP 421; defaults to `enabled`)        |
| `-D<name>[=<value>]`                                                 | Define a system property (empty string when `=<value>` is omitted)            |
| `-Xint`                                    | Interpreted mode execution only                                               |
| `-Xbatch`                                  | Disable background JIT compilation                                            |
| `-Xverify[:all\|remote\|none]`             | Set bytecode verifier mode (`all`, `remote` [default], or `none`)             |
| `-version`, `--version`                    | Print version information                                                     |
| `-h`, `-help`, `--help`, `-X`              | Print standard or extra (`-X`) option help                                    |

Set the `JAVA_VERSION` environment variable (for example `JAVA_VERSION=21`) to select a specific
AWS Corretto runtime version.

## Feature flags

`ristretto_java` uses feature flags to address compile time and binary size uses.

The following features are available:

| Name                       | Description                                    | Default? |
|----------------------------|------------------------------------------------|----------|
| `audio`                    | Enables `javax.sound` support                  | Yes      |
| `startup-trace`            | Enables startup tracing                        | No       |
| `tls-native-tls`           | Enables Native TLS support                     | No       |
| `tls-rustls-aws-lc-rs`     | Enables Rustls with the AWS-LC crypto provider | Yes      |
| `tls-rustls-ring`          | Enables Rustls with the Ring crypto provider   | No       |
| `url`                      | Enables URL class path entries                 | No       |

The TLS backend features are alternatives. To select a non-default backend without compiling AWS-LC,
disable default features and enable `tls-native-tls` or `tls-rustls-ring`, together with any
other required features such as `audio` and `gui`.
