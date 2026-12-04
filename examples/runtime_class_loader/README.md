# Runtime Class Loader Example

Demonstrates loading standard Java runtime classes from an [AWS Corretto](https://github.com/corretto)
distribution using [`ristretto_classloader`](../../ristretto_classloader).

## What It Demonstrates

- Bootstrapping a runtime `ClassLoader` for a specific Java major version with
  `runtime::version_class_loader("21")`
- Loading a JDK standard library class (`java.util.HashMap`) with `JavaStr::try_from_str` and
  `ClassLoader::load`
- Printing the resolved full Java version string and the loaded `Class` metadata

## Running the Example

From the workspace root:

```shell
cargo run -p runtime_class_loader
```

Or from this directory:

```shell
cd examples/runtime_class_loader
cargo run
```

## Expected Output

The exact patch version reflects the latest AWS Corretto 21 release resolved for your platform:

```text
Loading java.util.HashMap from Java version 21.0.x.x.x
Class { class_loader: Some((Weak)), name: "java/util/HashMap", name_str: "java/util/HashMap", ... }
```

## Running the Tests

The test is marked `#[ignore = "requires network access"]` because it may download the Java 21
runtime when not already cached or provided via `RISTRETTO_JDK_*`:

```shell
cargo test -p runtime_class_loader -- --ignored
```
