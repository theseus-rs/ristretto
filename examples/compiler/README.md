# Java Compiler Example

Demonstrates compiling a `.java` source file on disk and running the resulting `.class` file inside
an embedded JVM using [`ristretto_javac`](../../ristretto_javac) and [`ristretto_vm`](../../ristretto_vm).

## What It Demonstrates

- Creating an embedded JDK compiler instance with `Compiler::default`
- Passing standard `javac` CLI arguments (`-d <output_dir> <source_file>`) to `Compiler::compile`
- Writing compiled bytecode into a temporary output directory (`tempfile::tempdir`)
- Booting a `VM` configured with the compiled directory on its `ClassPath` and executing
  `HelloWorld.main`
- Redirecting JVM `stdout` in tests to assert compiled program output

## Files

- [`src/main.rs`](src/main.rs) — Compiles `HelloWorld.java` to a temporary directory and runs it in
  a `VM`
- [`HelloWorld.java`](HelloWorld.java) — Sample Java source file that prints
  `Hello from Ristretto!`

## Running the Example

From the workspace root:

```shell
cargo run --release -p compiler
```

Or from this directory:

```shell
cd examples/compiler
cargo run --release
```

> **Tip:** Using `--release` (or `--profile release-tests`) is recommended when running `javac`
> inside the VM for significantly faster compilation and lower stack usage.

## Expected Output

```text
Hello from Ristretto!
```

## Running the Tests

The integration test (enabled on non-WASM targets) captures JVM `stdout` and asserts that compiling
and executing `HelloWorld.java` produces `Hello from Ristretto!`:

```shell
cargo test --profile release-tests -p compiler
```
