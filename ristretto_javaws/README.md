# Ristretto Java Web Start (`ristretto_javaws`)

A Java Web Start (JNLP / JSR-56) launcher, cache, `javax.jnlp.*` service runtime, and CLI
(`javaws`) for the Ristretto JVM.

## Features

- Parses JNLP descriptors (`<jnlp>`, `<information>`, `<security>`, `<resources>`,
  `<application-desc>`, `<applet-desc>`, `<component-desc>`, `<installer-desc>`).
- Maintains a local JNLP application cache and compiles clean-room `javax.jnlp.*` runtime services.
- Enforces VM-level sandboxing by default with interactive trust prompts for signed/all-permissions
  descriptors.
- Runs natively with `winit` + `wgpu` or headlessly/in-browser via `ristretto_gui`.

## CLI Usage

```shell
cargo install ristretto_javaws
javaws path/to/app.jnlp
```

Optional flags:

- `-offline` — launch from the local cache without network access
- `-Xnosplash` — disable splash screens
- `-Xclearcache` / `-uninstall` — clear the local JNLP cache
- `-Xtrustall, --no-sandbox` — grant full permissions without prompting
- `--allow-remote` — permit fetching remote JNLP descriptors and JARs
- `-codebase <URL>` — override the descriptor codebase
- `--java-version <VERSION>` — select target Java version
- `-D<key>=<value>` / `-J-D<key>=<value>` — set JVM system properties
