# Ristretto LSP (`ristretto_lsp`)

Pure-Rust Java 1.0–25 Language Server Protocol (LSP 3.17) library and CLI (`ristretto-lsp`)
powered by [`ristretto_compiler`](../ristretto_compiler).

## Features

- **Incremental diagnostics & quick fixes:** `textDocument/publishDiagnostics`, pull diagnostics
  (`textDocument/diagnostic`), structured compiler fix suggestions, auto-import missing classes,
  and `source.organizeImports`.
- **Navigation & refactoring:** go-to-definition, type definition, implementation, find references,
  document highlights, document & workspace symbols, and multi-file rename (`prepareRename` +
  `rename`).
- **Editing intelligence:** hover signatures & Javadoc extraction, member/scope/import completions
  (with partial prefixes and auto-import edits), signature help, semantic tokens, inlay hints
  (inferred `var` types and parameter names), code lenses (`▶ Run` and reference counts), folding
  ranges, call hierarchy, type hierarchy, and token-preserving 4-space Java formatting.
- **Native & WebAssembly:** runs as a native `stdio` / `--tcp` LSP server with Maven `pom.xml`
  discovery (`ristretto_pom`, offline `~/.m2/repository` lookup by default, opt-in
  `--resolve-dependencies` via `ristretto_resolver`), and embeds cleanly into `wasm32-wasip3` for
  the Ristretto Java Web Playground.

## CLI Usage

```shell
cargo install ristretto_lsp
ristretto-lsp --stdio
```

Optional flags:

- `--tcp <HOST:PORT>` — listen over TCP instead of stdio
- `--java-home <PATH>` — explicit JDK installation directory
- `--release <VERSION>` — target Java version (`8`–`25`)
- `-c, --classpath <PATH>` — additional classpath JAR or directory (repeatable)
- `--sourcepath <PATH>` — additional source root directory (repeatable)
- `--resolve-dependencies` — allow fetching missing Maven `pom.xml` artifacts via `ristretto_resolver`
