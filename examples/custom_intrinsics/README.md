# Custom Native Intrinsics Example

Demonstrates registering custom Rust implementations for Java `native` methods at VM configuration
time—without JNI shared libraries or build-time code generation—using
[`ristretto_vm`](../../ristretto_vm) and [`ristretto_javac`](../../ristretto_javac). This pattern
works identically on native targets and WebAssembly (`wasm32-wasip3`).

## What It Demonstrates

- Compiling an inline Java class with `native` methods completely in memory
- Registering synchronous custom intrinsics with `ConfigurationBuilder::add_sync_intrinsic`
- Capturing a host sequence counter in a synchronous closure
- Registering an `async fn` directly via `ConfigurationBuilder::add_async_intrinsic` (no manual
  `Box::pin`)
- Sharing typed per-VM host state through `ConfigurationBuilder::add_resource` and
  `VM::resource_manager()`

## Safety Guarantees

- Custom intrinsics can **only** bind to methods declared `native` in Java bytecode; targeting a
  non-native method fails with `java.lang.LinkageError`.
- Reimplementing an existing built-in intrinsic active in the VM's Java release or registering
  duplicate custom signatures fails with `Error::ConfigurationError`.

## Running the Example

From the workspace root:

```shell
cargo run --release -p custom_intrinsics
```

Or from this directory:

```shell
cd examples/custom_intrinsics
cargo run --release
```

> **Tip:** Using `--release` (or `--profile release-tests`) is recommended when invoking the
> embedded JDK compiler for faster execution and lower stack usage.

## Expected Output

```text
seq=1,2 sensor=drive-motor power=0.75
```

## Running the Tests

The integration test (enabled on non-WASM targets) redirects JVM `stdout` to an in-memory buffer
and verifies both the printed output and the final host-side `RobotState`:

```shell
cargo test --profile release-tests -p custom_intrinsics
```
