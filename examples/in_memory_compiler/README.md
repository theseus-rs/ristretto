# In-Memory Java Compiler Example

Demonstrates compiling a Java source string completely in memory and executing the generated
bytecode in an embedded JVM without writing any `.java` or `.class` files to disk, using
[`ristretto_vm`](../../ristretto_vm).

## What It Demonstrates

- Compiling an inline Java source string with `Compiler::compile_source` into `CompiledClasses`
- Creating an in-memory class path entry with `Memory::new`
- Loading every generated class file directly into memory via `CompiledClasses::load_into`
- Configuring a `VM` with `ClassPath::new(vec![ClassPathEntry::Memory(memory)])`
- Executing the compiled `InMemoryHello.main` method and verifying redirected `stdout` in tests

## Running the Example

From the workspace root:

```shell
cargo run --release -p in_memory_compiler
```

Or from this directory:

```shell
cd examples/in_memory_compiler
cargo run --release
```

> **Tip:** Using `--release` (or `--profile release-tests`) is recommended when invoking the
> embedded JDK compiler for faster execution and lower stack usage.

## Expected Output

```text
Hello from an in-memory class!
```

## Running the Tests

The integration test (enabled on non-WASM targets) redirects JVM `stdout` to an in-memory buffer
and verifies the compiled class output:

```shell
cargo test --profile release-tests -p in_memory_compiler
```
