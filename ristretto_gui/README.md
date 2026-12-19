# Ristretto GUI (`ristretto_gui`)

Cross-platform display, windowing, software framebuffer compositor, and native `winit` + `wgpu`
presentation backend for Ristretto AWT/Swing, Applets, and JNLP applications.

## Features

- **`VirtualDisplayBackend`:** Deterministic software framebuffer compositor and event queue for
  headless testing and offscreen rendering.
- **`HostBridgeDisplayBackend`:** Non-blocking display, audio, and LiveConnect JS bridge designed
  for WebAssembly (`wasm32-wasip3`) browser canvas workers.
- **`NativeDisplayBackend`:** Native desktop presentation backend powered by `winit` + `wgpu` with
  clipboard, file dialog, and desktop integration (`native` feature, non-WASM targets).
