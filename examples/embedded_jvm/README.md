# Embedded JVM Example

Demonstrates embedding and executing a Java class inside a Rust application using
[`ristretto_vm`](../../ristretto_vm).

## What It Demonstrates

- Configuring an embedded JVM with `ConfigurationBuilder`
- Resolving a class path from `CARGO_MANIFEST_DIR` with `ClassPath::from`
- Selecting the entry-point class with `ConfigurationBuilder::main_class`
- Initializing a `VM` asynchronously (`VM::new`) and invoking its `main(String[])` method
  (`VM::invoke_main`)
- Redirecting JVM `stdout` to an in-memory buffer (`ConfigurationBuilder::stdout`) for testing
- Supporting both native (`#[tokio::main]`) and WebAssembly
  (`#[tokio::main(flavor = "current_thread")]`) Tokio entry points

## Files

- [`src/main.rs`](src/main.rs) — Configures the VM and invokes `HelloWorld.main`
- [`HelloWorld.class`](HelloWorld.class) — Precompiled Java 21 `HelloWorld` class file

## Running the Example

From the workspace root:

```shell
cargo run -p embedded_jvm
```

Or from this directory:

```shell
cd examples/embedded_jvm
cargo run
```

## Expected Output

```text
Hello, World!
```

## Running the Tests

The unit test redirects JVM `stdout` to an in-memory `Cursor<Vec<u8>>` and verifies the output:

```shell
cargo test -p embedded_jvm
```
