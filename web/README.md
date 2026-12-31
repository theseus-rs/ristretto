# JVM languages in the browser

[Open the playground](https://theseus-rs.github.io/ristretto/playground/),
[open JShell](https://theseus-rs.github.io/ristretto/jshell/),
[open Desktop](https://theseus-rs.github.io/ristretto/desktop/) (AWT, Swing, SwingSet, Applets +
LiveConnect, and JNLP / Java Web Start), or
[play DOOM](https://theseus-rs.github.io/ristretto/doom/) (Shareware DOOM v1.9 inside the JPC x86
emulator). The dropdown beside **ristretto /**
switches between pages. Everything runs entirely on your device using Ristretto WebAssembly and
a reduced Corretto JDK, with no execution server.

Choose Java, Kotlin, Groovy, Scala, or Clojure using **Language**. Java supports
JDK 8, 11, 17, 21, and 25; Scala offers 2.13 and 3. The other languages use Java 25 automatically,
while hiding the Java version selector and preserving your Java version choice. Kotlin, Groovy, Scala, and Clojure accept scripts with
top-level statements. Each language and Scala generation retains its own draft and examples.
Java 25 examples use JEP 512 compact source files with `void main()` and `IO.println()`.
Switching Java versions adapts unedited examples and preserves custom code.

**Compile** and **Run** both compile Java and populate the **Bytecode** tab with `javap` disassembly for every generated class. Use the `+` tab above the Java editor to compile multiple Java files together. Repeat Java compilations reuse a warm in-browser `javac` session for the active JDK. While editing Java, a dedicated background **Ristretto LSP** WebAssembly worker provides live diagnostics & quick fixes (**Problems** tab + inline squiggles), autocomplete with auto-imports, hover signatures & Javadoc, signature help, Cmd/Ctrl+click & F12 go-to-definition, F2 multi-file rename, semantic tokens, inlay hints, clickable Run/reference Code Lenses, symbol breadcrumbs & **Outline** (symbols, references, call/type hierarchy), folding, and Shift+Alt+F formatting. **Check** compiles Kotlin, Groovy, and Scala scripts without running
the script body. Clojure Check validates reader syntax only, with reader evaluation disabled;
name resolution and evaluation happen during **Run**. Run starts a fresh program without a separate Check step. Cmd+Enter
and Ctrl+Enter run from the editor. JShell displays elapsed time while submissions are running.

Use **Share** to copy a self-contained URL (`#code=...`, compressed client-side into the URL fragment so code is never sent to a server) or an embeddable `<iframe>` snippet (`?embed=1`, with optional `?autorun=1`).

## Build and test

Requirements: the repository's Rust toolchain and Node.js 24 or newer. The JDK installer downloads
the Linux Corretto JDKs pinned with SHA-256 in `jdks.json`. On macOS, also install matching native
JDKs so `jlink` can process the Linux modules. `build:runtime` also downloads compiler and
library JARs pinned in `languages.json`, verifies their hashes, and builds the script bridges
using the native Java 25 toolchain. JARs are cached in `~/.ristretto/languages`; set
`PLAYGROUND_LANGUAGE_CACHE` to override this directory.

The generated `runtime/THIRD_PARTY_LICENSES.txt` includes Cargo and npm dependency
notices, JDK and language notices, and the checked-in Rust/WASI toolchain notices.
When upgrading Rust, refresh [the toolchain notices](licenses/README.md) alongside
`rust-toolchain.toml`; the build rejects notices for a different compiler revision.

```sh
rustup target add wasm32-wasip3
cd web
npm ci
npm run install:jdks
# Optional: PLAYGROUND_JDK_ROOT defaults to ~/.ristretto/linux-x64.
# On macOS, PLAYGROUND_JLINK_11 (and _17, _21, _25) can override each native jlink.
npm run build:runtime
npm run build
npx playwright install --with-deps chromium firefox webkit
npm run test:unit
npm run test:shell
npm run test:languages
npm test
npm run preview
```

Open `http://127.0.0.1:4173/ristretto/playground/`,
`http://127.0.0.1:4173/ristretto/jshell/`,
`http://127.0.0.1:4173/ristretto/desktop/`, or
`http://127.0.0.1:4173/ristretto/doom/`. For frontend development, use `npm run dev` after
building the runtime. Rebuild the runtime after Rust or Java bridge changes. Run
`npm run format:check` to check formatting.

Additional checks:

- Set `PLAYGROUND_BASE_URL` to the Java playground URL to test an existing server or deployed site.
- Run `node scripts/smoke-wasi.mjs` from `web` to check all five Java runtimes with Wasmtime.
- Run `npm run test:shell` to check persistent state, mutations, multiline input, commands,
  completion, and error recovery on all four supported JDKs using the browser's component host.
  Append `-- 11`, for example, to check just that runtime.
- Run `cargo test -p ristretto_playground --test protocol` to test the native runner's JSON
  protocol, diagnostics, exceptions, Unicode output, closed stdin, and output limit.

## Runtime and limits

- The first action downloads the selected JDK, any language archives (for example, Kotlin's
  compiler archive and shared `jdk-25-api.zip`), and a shared WebAssembly engine. Each archive is
  verified with SHA-256 and cached independently in memory and browser storage when available, so
  shared archives survive compiler upgrades and offline reuse. Reloading the site still requires a
  connection.
- Files exist only in memory under `/jdk`, `/languages` (merging all archives configured for the
  selected language), `/workspace`, and `/tmp`. Programs cannot access host
  files or environment variables. Java allocations are reclaimed cooperatively during browser and
  WASI runs by Ristretto's Generational Immix GC (driven via `gc.step()` without requiring
  background threads or shared WebAssembly memory).
- Runtime loading is limited to 120 seconds. Script checking and execution have a 15 minute limit;
  Java compilation and each JShell submission have a 10 minute limit. Script Run includes any compilation required to execute the source, without a separate Check step. Java program execution has a 30 second limit. Combined stdout and stderr are
  limited to 1 MiB per request. Exceeding a limit ends the worker and its session.
- Compilation is interpreted and typically takes tens of seconds in Chromium and WebKit, or
  several minutes in Firefox.
- Multi-file script projects, dependency directives, external dependencies, interactive standard input, GUI, networking, and subprocesses are
  unavailable. Standard input returns EOF; program arguments are empty. Some Java APIs are not
  yet implemented.
- Nonzero `System.exit` values are reported as failures with their exit code (`Java exited unsuccessfully (code N).`).
