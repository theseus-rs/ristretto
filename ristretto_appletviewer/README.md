# Ristretto AppletViewer (`ristretto_appletviewer`)

A Java `AppletViewer` library and CLI (`appletviewer`) for the Ristretto JVM supporting classic AWT
`java.applet.Applet`, Swing `javax.swing.JApplet`, and LiveConnect (`netscape.javascript.JSObject`)
across Java 8–25.

## Features

- Parses standard HTML `<applet>`, `<object>`, `<embed>`, and `<param>` tags.
- Compiles a clean-room `java.applet.AppletStub` / `AppletContext` / `netscape.javascript.JSObject`
  runtime harness via `ristretto_compiler`.
- Enforces VM-level sandboxing via `SandboxPolicy` by default, with explicit opt-out flags.
- Runs natively with `winit` + `wgpu` or headlessly/in-browser via `ristretto_gui`.

## CLI Usage

```shell
cargo install ristretto_appletviewer
appletviewer path/to/page.html
```

Optional flags:

- `--class <CLASS>` — launch an applet class directly without an HTML wrapper
- `--width <PX>` / `--height <PX>` — override applet dimensions
- `-cp, --class-path <PATH>` — add classpath entries
- `--java-version <VERSION>` — select target Java version
- `--allow-network` — permit codebase network access inside the sandbox
- `-Xtrustall, --no-sandbox` — disable sandbox restrictions
- `-D<key>=<value>` / `-J-D<key>=<value>` — set JVM system properties
