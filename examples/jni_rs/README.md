# Bidirectional `jni-rs` Example (`jni_rs`)

Demonstrates bidirectional JNI interoperability between Rust (using the
[`jni`](https://crates.io/crates/jni) crate) and an embedded [`ristretto_vm`](../../ristretto_vm)
JVM without requiring a system `libjvm`:

1. **Rust → Ristretto via `jni::JavaVM::from_raw`**: Obtains Ristretto's C-ABI `JavaVM*` via
   `VM::java_vm_ptr()`, wraps it in `jni::JavaVM`, attaches the current thread (and a background
   OS thread), constructs a Java object, reads and mutates fields, and invokes Java methods.
2. **Java → Rust `jni-rs` `cdylib` (`jni_native`)**: Compiles [`JniDemo.java`](JniDemo.java) with
   [`ristretto_javac`](../../ristretto_javac), loads the companion [`jni_native`](../jni_native/README.md)
   Rust shared library via `System.load(...)`, and invokes native methods written with `jni-rs`
   (strings, `int[]` arrays, Java callbacks, and exception throwing).

## Running the Example

From the workspace root:

```shell
cargo run --release -p jni_rs
```

## Expected Output

```text
[rust->jvm] java.vm.name = ristretto ...
[rust->jvm] JniDemo.transform(10) after count update = 38
[rust->jvm] background thread = Thread-...
GREET:Hello from Rust jni-rs cdylib, Ristretto!
SUM:30
CALLBACK:40
POSITIVE:42
NEGATIVE:negative value: -5
```

## Running the Tests

```shell
cargo test --profile release-tests -p jni_rs
```

> **WebAssembly note:** On `wasm` targets, `jni_rs` compiles to a no-op stub because dynamic JNI
> shared libraries and C-ABI `JavaVM*` interop target native hosts.
