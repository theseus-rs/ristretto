# Ristretto VM

[![Documentation](https://docs.rs/ristretto_vm/badge.svg)](https://docs.rs/ristretto_vm)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_vm.svg)](https://crates.io/crates/ristretto_vm)
[![License](https://img.shields.io/crates/l/ristretto_vm)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

Ristretto VM is a [Java Virtual Machine](https://docs.oracle.com/javase/specs/jvms/se25/html/index.html)
implementation written in pure Rust. It executes Java bytecode by interpreting class files loaded
through the Ristretto classloader.

### Features

- Standard runtime classes backed by LTS versions of [AWS Corretto](https://github.com/corretto).
- Flexible class loading from directories, JARs, JMODs, JImage files, and URLs.
- Built-in support for reading, writing, and strictly verifying Java bytecode.
- Interpreter support for all Java byte codes including invokedynamic, Foreign Function & Memory
  (FFM), and full Java Native Interface (JNI) across Java 8–25 (Invocation API, `-Xcheck:jni`,
  unified JNI+JVMTI `JavaVM*`, JEP 178 static libraries, and JEP 472 native access controls).
- Fully asynchronous, non-blocking execution using Rust async/await for:
    - java.lang.Thread
    - java.io & java.nio
    - java.net
- A unified Generational Immix garbage collector with zero-STW concurrent mark-sweep.
- Fast-path Cranelift Just-In-Time (JIT) compilation for `x86_64`, `aarch64`, and `riscv64`
  architectures with inline TLAB allocation, write barriers, inline caches, and bounded callee
  inlining.
- WebAssembly (WASM) compilation support for single-threaded edge and browser deployments.

## Examples

```rust,no_run
use ristretto_vm::{ClassPath, ConfigurationBuilder, VM};

#[tokio::main]
async fn main() -> ristretto_vm::Result<()> {
    // Create a VM configuration
    let configuration = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&["/path/to/classes"]))
        .main_class("HelloWorld")
        .build()?;

    // Create the VM instance
    let vm = VM::new(configuration).await?;

    // Execute main method of HelloWorld
    let _ = vm.invoke_main(&[] as &[&str]).await?;
    Ok(())
}
```

For Java source compilation (file-oriented and in-memory), see [`ristretto_javac`](../ristretto_javac).

## Feature flags

`ristretto_vm` uses feature flags to address compile time and binary size uses.

The following features are available:

| Name                     | Description                                                                        | Default? |
|--------------------------|------------------------------------------------------------------------------------|----------|
| `audio`                  | Enables `javax.sound` support                                                      | Yes      |
| `execution-measurement`  | Combines `execution-profile` and `pause-recorder` for bounded measurement windows  | No       |
| `execution-profile`      | Enables opt-in JIT/interpreter method execution profiling                          | No       |
| `jni-c-api`              | Exports standard C-ABI `JNI_CreateJavaVM`, `JNI_GetCreatedJavaVMs`, and `JNI_GetDefaultJavaVMInitArgs` symbols | No       |
| `pause-recorder`         | Enables cross-platform bounded mutator stall telemetry recorder                    | No       |
| `startup-trace`          | Enables startup tracing                                                            | No       |
| `tls-native-tls`         | Enables Native TLS support                                                         | No       |
| `tls-rustls-aws-lc-rs`   | Enables Rustls with the AWS-LC crypto provider                                     | No       |
| `tls-rustls-ring`        | Enables Rustls with the Ring crypto provider                                       | Yes      |
| `url`                    | Enables URL class path entries                                                     | No       |

The TLS backend features are alternatives. To select a non-default backend without compiling Ring,
disable default features and enable `tls-native-tls` or `tls-rustls-aws-lc-rs`, together with any
other required features such as `audio`.
