# Rust `jni-rs` Native Library (`jni_native`)

Companion `cdylib` crate written with [`jni`](https://crates.io/crates/jni) (`jni-rs`) and loaded
by Java code running inside Ristretto via `System.load(...)` in the [`jni_rs`](../jni_rs/README.md)
example.

## Exported JNI Functions

- `JNI_OnLoad` (negotiates `JNI_VERSION_1_8`)
- `Java_JniDemo_greet` — reads a Java `String` and returns a formatted greeting `String`
- `Java_JniDemo_sumArray` — reads a Java `int[]` region and returns the sum
- `Java_JniDemo_invokeCallback` — calls back into `JniDemo.transform(int)` from Rust
- `Java_JniDemo_throwIfNegative` — throws `java.lang.IllegalArgumentException` on negative input

## Building

Cargo builds `jni_native` automatically when running or testing the [`jni_rs`](../jni_rs/README.md)
example:

```shell
cargo run --release -p jni_rs
```
