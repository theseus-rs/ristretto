# Ristretto Examples

Runnable workspace examples demonstrating how to use Ristretto's crates for class file inspection
and generation, class loading, embedded JVM execution, Java compilation, Maven dependency
resolution, an end-to-end Spring Boot + PostgreSQL showcase, and `javax.sound` audio/MIDI playback.

## Examples

### Class Files & Bytecode (`ristretto_classfile`)

| Example | Description | Quick Run |
|---|---|---|
| [`read_class`](read_class/README.md) | Parse, verify, and disassemble a `.class` file | `cargo run -p read_class -- examples/read_class/classes/HelloWorld.class` |
| [`write_class`](write_class/README.md) | Programmatically assemble, verify, and write a Java 21 `HelloWorld.class` | `cd examples/write_class && cargo run` |

### Class Loading (`ristretto_classloader`)

| Example | Description | Quick Run |
|---|---|---|
| [`class_loader`](class_loader/README.md) | Load a compiled class from a local directory class path | `cd examples/class_loader && cargo run` |
| [`runtime_class_loader`](runtime_class_loader/README.md) | Load `java.util.HashMap` from an AWS Corretto Java 21 runtime | `cargo run -p runtime_class_loader` |

### Embedded JVM & Java Compiler (`ristretto_vm` + `ristretto_javac`)

| Example | Description | Quick Run |
|---|---|---|
| [`embedded_jvm`](embedded_jvm/README.md) | Embed a JVM in Rust and execute `HelloWorld.main` | `cargo run -p embedded_jvm` |
| [`compiler`](compiler/README.md) | Compile `HelloWorld.java` with `javac` flags and execute it in a VM | `cargo run --release -p compiler` |
| [`in_memory_compiler`](in_memory_compiler/README.md) | Compile a Java source string and execute it entirely in memory | `cargo run --release -p in_memory_compiler` |
| [`custom_intrinsics`](custom_intrinsics/README.md) | Register custom sync/async Rust native method implementations and shared `ResourceManager` state without JNI | `cargo run --release -p custom_intrinsics` |
| [`jni_rs`](jni_rs/README.md) (+ [`jni_native`](jni_native/README.md)) | Bidirectional JNI interop with `jni-rs`: embed Ristretto via `JavaVM::from_raw` and load a Rust `cdylib` via `System.load` | `cargo run --release -p jni_rs` |
| [`sqlite_jdbc`](sqlite_jdbc/README.md) | Resolve `org.xerial:sqlite-jdbc` via `ristretto_resolver` and run in-memory SQLite CRUD via JDBC + JNI | `cargo run --release -p sqlite_jdbc` |
| [`spring_boot`](spring_boot/README.md) | Run a Spring Boot 4.2.0 REST CRUD API + Java `HttpClient` in two isolated Ristretto VMs backed by embedded PostgreSQL 19.0.0 | `cargo run --release -p spring_boot` |

### GUI, Audio & MIDI (`ristretto_vm` + `java.desktop`)

| Example | Description | Quick Run |
|---|---|---|
| [`swingset`](swingset/README.md) | Clean-room Ristretto SwingSet showcase supporting Desktop Swing, AppletViewer (`--applet`), and JNLP Web Start (`--jnlp`) | `cargo run --release -p swingset` |
| [`jpc_doom`](jpc_doom/README.md) | Pure-Java JPC x86 PC emulator booting FreeDOS and launching Shareware DOOM v1.9 with Sound Blaster / AdLib audio (`--freedos` for clean FreeDOS 1.4) | `cargo run --release -p jpc_doom` |
| [`jpc_linux`](jpc_linux/README.md) | Pure-Java JPC x86 PC emulator booting modern Tiny Core Linux 16.2 (Linux 6.12.11) into an interactive shell | `cargo run --release -p jpc_linux` |
| [`minecraft`](minecraft/README.md) | Download and play official Minecraft: Java Edition (`1.21.11`, Java 21, LWJGL 3 over JNI) in `--demo` mode or via optional Microsoft `--login` | `cargo run --release -p minecraft` |
| [`sound_midi`](sound_midi/README.md) | Play a MIDI file (`entertainer.mid`) via `javax.sound.midi` | `cargo run -p sound_midi` |
| [`sound_wav`](sound_wav/README.md) | Play a WAV file (`test.wav`) via `javax.sound.sampled` | `cargo run -p sound_wav` |

### Dependency Resolution (`ristretto_resolver`)

| Example | Description | Quick Run |
|---|---|---|
| [`resolver`](resolver/README.md) | Resolve a Maven dependency tree (Spring Boot) and optionally download JARs | `cargo run -p resolver` |

## Running the Examples

All examples are members of the root Cargo workspace and can be run with `cargo run -p <name>` or
from inside each example's directory with `cargo run`.

Keep these notes in mind:

- **Working directory:** [`class_loader`](class_loader/README.md) resolves `"classes"` relative to
  the current working directory, and [`write_class`](write_class/README.md) writes
  `HelloWorld.class` into the current working directory. Run both from inside their own directory
  so paths resolve cleanly (and generated files stay ignored by `.gitignore`).
- **Compiler performance:** [`compiler`](compiler/README.md),
  [`custom_intrinsics`](custom_intrinsics/README.md),
  [`in_memory_compiler`](in_memory_compiler/README.md),
  [`jni_rs`](jni_rs/README.md),
  [`sqlite_jdbc`](sqlite_jdbc/README.md), and
  [`spring_boot`](spring_boot/README.md) run the JDK `javac` compiler inside the embedded JVM; pass
  `--release` (or `--profile release-tests`) for faster execution and lower stack usage.
- **Audio hardware:** [`sound_midi`](sound_midi/README.md) and [`sound_wav`](sound_wav/README.md)
  require `ristretto_vm`'s `audio` feature (enabled by default) and host audio/MIDI support.

## Running Example Tests

Run all non-network example tests:

```shell
cargo test --profile release-tests \
  -p class_loader \
  -p compiler \
  -p custom_intrinsics \
  -p embedded_jvm \
  -p in_memory_compiler \
  -p jni_rs \
  -p minecraft \
  -p read_class \
  -p spring_boot \
  -p write_class
```

Run the network-dependent tests (`runtime_class_loader`, `resolver`, `sqlite_jdbc`, `spring_boot`, `jpc_doom`, `jpc_linux`, and `minecraft`), which are marked
`#[ignore = "requires network access"]`:

```shell
cargo test --profile release-tests -p runtime_class_loader -p resolver -p sqlite_jdbc -p spring_boot -p jpc_doom -p jpc_linux -p minecraft -- --ignored
```

## Runtime Caching and Pre-Installed JDKs

Examples backed by `ristretto_classloader::runtime` or `ristretto_vm` automatically download and
extract the required [AWS Corretto](https://github.com/corretto) distribution on first run
(Java 25 by default; Java 21 for [`runtime_class_loader`](runtime_class_loader/README.md)):

- **Unix (Linux / macOS):** `$HOME/.ristretto/<os>-<arch>/<version>`
- **Windows:** `%USERPROFILE%\.ristretto\<os>-<arch>\<version>`

To use a pre-installed local JDK instead of downloading over the network, set one of these
environment variables (checked in order):

1. `RISTRETTO_JDK_<MAJOR>_HOME` (for example, `RISTRETTO_JDK_25_HOME` or `RISTRETTO_JDK_21_HOME`)
2. `RISTRETTO_JDKS_DIR` (directory containing `<version>` subdirectories)
3. `RISTRETTO_JDK_HOME` (fallback path to any JDK home)

## WebAssembly Compatibility

All example crates compile under workspace checks for both native targets and WebAssembly
(`wasm32-unknown-unknown` and `wasm32-wasip3`). The `ristretto_vm` examples automatically switch to
a single-threaded Tokio runtime (`#[tokio::main(flavor = "current_thread")]`) on `wasm` targets.
[`resolver`](resolver/README.md), [`jni_native`](jni_native/README.md), [`jni_rs`](jni_rs/README.md), [`sqlite_jdbc`](sqlite_jdbc/README.md), [`spring_boot`](spring_boot/README.md), [`jpc_doom`](jpc_doom/README.md), [`jpc_linux`](jpc_linux/README.md), and [`minecraft`](minecraft/README.md) compile to no-op stubs on `wasm` because dynamic JNI shared libraries target native hosts and `ristretto_resolver`
expects callers on WebAssembly to register a custom `Transport` (and `postgresql_embedded` / JPC asset downloads target native hosts; JPC is also built into the browser desktop).
