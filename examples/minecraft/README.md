# Minecraft Java Edition

Downloads and runs official **Minecraft: Java Edition** (pinned to **`1.21.11`** by default,
Java 21, LWJGL 3) inside an embedded Ristretto JVM using Mojang's native GLFW, OpenGL, OpenAL,
jemalloc, STB, and FreeType shared libraries over JNI.

## Quick Run

Launch official Minecraft **`--demo`** mode (no Microsoft account required):

```shell
cargo run --release -p minecraft
```

Launch with a custom window size or different release version:

```shell
cargo run --release -p minecraft -- --width 1280 --height 720
cargo run --release -p minecraft -- --version 1.21.11 --memory 4G
```

Sign in with a Microsoft account (device-code OAuth) for full singleplayer/multiplayer play
(requires an Azure AD application client ID with Xbox Live / Minecraft Services permissions):

```shell
cargo run --release -p minecraft -- --login --msa-client-id <AZURE_CLIENT_ID>
# or set RISTRETTO_MC_CLIENT_ID=<AZURE_CLIENT_ID>
```

Jump straight into a world or server via Quick Play:

```shell
cargo run --release -p minecraft -- --quick-play-singleplayer "MyWorld"
cargo run --release -p minecraft -- --quick-play-multiplayer "play.example.com"
```

Clear cached credentials:

```shell
cargo run --release -p minecraft -- --logout
```

> **Note:** Always run with `--release` so Ristretto's Cranelift JIT and GC run at full speed.

## CLI Options

| Flag | Description |
|---|---|
| `--version <ID>` | Minecraft version ID from Mojang's manifest (default: `1.21.11`) |
| `--game-dir <DIR>` | Cache and game directory (default: `~/.ristretto/minecraft` or `$RISTRETTO_MINECRAFT_DIR`) |
| `--memory <SIZE>` | Maximum JVM heap size, e.g. `2G`, `4096M` (default: `2G`) |
| `--width <PX>` / `--height <PX>` | Initial window dimensions in pixels |
| `--demo` | Force official Minecraft demo mode (default when not signed in) |
| `--login` | Sign in via Microsoft OAuth 2.0 device-code flow (tokens stored in OS keychain, `0600` JSON fallback) |
| `--logout` | Remove cached credentials from OS keychain and fallback `auth.json` |
| `--msa-client-id <ID>` | Azure AD app client ID for `--login` (or `$RISTRETTO_MC_CLIENT_ID`) |
| `--quick-play-singleplayer <WORLD>` | Load a singleplayer world folder directly on startup |
| `--quick-play-multiplayer <ADDR>` | Join a multiplayer server (`host[:port]`) directly on startup |
| `--download-only` | Download and SHA-1 verify all game artifacts without launching |
| `--offline` | Launch from local cache without network requests |
| `--interpreted` | Disable Cranelift JIT and run the JVM in interpreted mode |
| `--check-jni` | Enable `-Xcheck:jni` runtime JNI validation |

## First-Run Caching & Runtime

No Mojang binaries, libraries, or game assets are committed to the Ristretto repository. On first
run, this example:

1. Fetches Mojang's official `version_manifest_v2.json` and the requested `<version>.json`.
2. Concurrently downloads and SHA-1 verifies `client.jar`, OS/architecture-filtered libraries
   (including LWJGL 3 native JARs), and all game asset objects (~465 MiB total for `1.21.11`) into
   `~/.ristretto/minecraft/` (override with `RISTRETTO_MINECRAFT_DIR` or `--game-dir`).
3. Extracts native shared libraries into `~/.ristretto/minecraft/natives/<version>/`.
4. Automatically resolves the Amazon Corretto JDK matching the manifest's `javaVersion`
   (Java 21 for `1.21.11`) via `ristretto_classloader::runtime` (honoring
   `RISTRETTO_JDK_21_HOME`, `RISTRETTO_JDKS_DIR`, and `RISTRETTO_JDK_HOME`).
5. Runs Tokio's `block_on` directly on OS thread 0 (mirroring `java -XstartOnFirstThread` on
   macOS) so GLFW/Cocoa owns the native first thread cleanly.

Subsequent launches verify local cache integrity and start immediately.

## Tests

Run pure-Rust unit tests (manifest parsing, OS/arch rules, Maven path mapping, ProGuard
`client_mappings` parsing, CLI options, auth fallback storage):

```shell
cargo test -p minecraft
```

Run the network-dependent integration test (downloads `1.21.11` and Mojang's published
`client_mappings`, launches Minecraft in `--demo` mode, waits until `TitleScreen` is active, and
invokes `Minecraft.stop()` for a clean shutdown):

```shell
cargo test --profile release-tests -p minecraft -- --ignored --nocapture
```

## WebAssembly Compatibility

This example compiles to a no-op stub on `wasm32-unknown-unknown` and `wasm32-wasip3` because
native LWJGL 3 / GLFW / OpenGL / OpenAL shared libraries require a native desktop host with
dynamic JNI support.

## Licensing & Third-Party Software

- **Ristretto example Rust code (`examples/minecraft/src/`):** Dual-licensed `MIT OR Apache-2.0`
  (unpublished workspace example; downloads upstream files locally on demand).
- **Downloaded upstream software (fetched locally at runtime, not redistributed by Ristretto):**
  - **Minecraft: Java Edition** (`client.jar`, game assets, `client_mappings`): Proprietary
    software by Mojang AB / Microsoft Corporation, subject to the
    [Minecraft EULA](https://www.minecraft.net/en-us/eula). Default launches use Mojang's
    official free `--demo` mode; full play requires a licensed Microsoft account via `--login`.
  - **LWJGL 3** and third-party Java libraries declared in Mojang's manifest: Licensed under their
    respective open-source licenses (BSD-3-Clause, Apache-2.0, MIT, LGPL, etc.).
