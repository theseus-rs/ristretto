# Class Loader Example

Demonstrates loading a compiled Java class from a local directory class path using
[`ristretto_classloader`](../../ristretto_classloader).

## What It Demonstrates

- Constructing a `ClassPath` pointing to a directory (`ClassPath::from(&["classes"])`)
- Creating a named `ClassLoader` (`ClassLoader::new`)
- Converting a class name to a JVM-modified UTF-8 `JavaStr` (`JavaStr::try_from_str`)
- Asynchronously loading a `Class` (`class_loader.load(...)`) on a Tokio runtime and inspecting
  its debug representation

## Files

- [`src/main.rs`](src/main.rs) — Loads `HelloWorld` from the `classes` directory and prints it
- [`classes/HelloWorld.class`](classes/HelloWorld.class) — Sample Java 21 `HelloWorld` class file

## Running the Example

Because the example uses a relative class path (`"classes"`), run it from this directory so it loads
[`classes/HelloWorld.class`](classes/HelloWorld.class):

```shell
cd examples/class_loader
cargo run
```

> **Note:** Running `cargo run -p class_loader` from the repository root resolves `"classes"`
> relative to the workspace root rather than `examples/class_loader/classes`.

## Expected Output

The example prints the Rust `Debug` representation of the loaded `Class` (truncated below for
brevity):

```text
Class { class_loader: Some((Weak)), name: "HelloWorld", name_str: "HelloWorld", hidden: false, ... }
```

## Running the Tests

Cargo executes tests with the package directory as the working directory:

```shell
cargo test -p class_loader
```
