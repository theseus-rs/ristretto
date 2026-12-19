//! Ristretto JPC x86 PC Emulator example running modern Tiny Core Linux 16.2 (`Linux` 6.12.11).
//!
//! ```text
//! cargo run --release -p jpc_linux
//! cargo run --release -p jpc_linux -- --headless-test
//! ```

#![forbid(unsafe_code)]

#[cfg(not(target_family = "wasm"))]
mod assets;
#[cfg(not(target_family = "wasm"))]
mod iso9660;

#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(not(target_family = "wasm"))]
fn main() -> ristretto_vm::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--headless-test") {
        launch_headless(&args)
    } else {
        ristretto_vm::run_with_gui(move |backend| launch_gui(backend, &args))
    }
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn launch_gui(
    display_backend: std::sync::Arc<dyn ristretto_types::DisplayBackend>,
    args: &[String],
) -> ristretto_vm::Result<()> {
    let vm = start_jpc_linux(Some(display_backend), args).await?;
    vm.wait_for_non_daemon_threads().await?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn launch_headless(args: &[String]) -> ristretto_vm::Result<()> {
    let _vm = start_jpc_linux(None, args).await?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn start_jpc_linux(
    display_backend: Option<std::sync::Arc<dyn ristretto_types::DisplayBackend>>,
    args: &[String],
) -> ristretto_vm::Result<std::sync::Arc<ristretto_vm::VM>> {
    use ristretto_vm::{ConfigurationBuilder, Error, VM};

    let (java_home, _, _) = ristretto_classloader::runtime::version_class_loader(
        ristretto_classloader::DEFAULT_JAVA_VERSION,
    )
    .await?;
    let linux_assets = assets::ensure_jpc_linux_assets(&java_home)
        .await
        .map_err(Error::InternalError)?;

    let mut builder = ConfigurationBuilder::new()
        .java_home(java_home)
        .jar(linux_assets.jar_path);
    if let Some(backend) = display_backend {
        builder = builder.display_backend(backend);
    } else {
        builder = builder.add_system_property("java.awt.headless", "true");
    }

    let config = builder.build()?;
    let vm = VM::new(config).await?;

    let mut full_args = Vec::with_capacity(args.len() + 2);
    if !args.iter().any(|a| a == "--iso") {
        full_args.push("--iso".to_string());
        full_args.push(linux_assets.iso_path.to_string_lossy().into_owned());
    }
    full_args.extend(args.iter().cloned());

    let arg_refs: Vec<&str> = full_args.iter().map(String::as_str).collect();
    match vm.invoke_main(&arg_refs).await {
        Ok(_) | Err(Error::Exit(0)) => Ok(vm),
        Err(err) => Err(err),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use ristretto_types::DisplayBackend;
    use ristretto_vm::VirtualDisplayBackend;
    use std::sync::Arc;
    use std::time::Duration;

    struct FrameMetrics {
        toolbar_dark: usize,
        vga_text_pixels: usize,
    }

    fn analyze_linux_frame(width: u32, height: u32, pixels: &[u32]) -> FrameMetrics {
        let width_us = width as usize;
        let height_us = height as usize;
        let mut toolbar_dark = 0usize;
        let mut vga_text_pixels = 0usize;

        for row_y in 0..36.min(height_us) {
            if let Some(row) = pixels.get(row_y * width_us..(row_y + 1) * width_us) {
                toolbar_dark += row
                    .iter()
                    .filter(|&&px| (px & 0x00FF_FFFF) == 0x001E_293B)
                    .count();
            }
        }
        for row_y in 48.min(height_us)..height_us {
            let Some(row) = pixels.get(row_y * width_us..(row_y + 1) * width_us) else {
                continue;
            };
            for &px in row {
                let rgb = px & 0x00FF_FFFF;
                if rgb != 0 && rgb != 0x00EE_EEEE {
                    vga_text_pixels += 1;
                }
            }
        }
        FrameMetrics {
            toolbar_dark,
            vga_text_pixels,
        }
    }

    fn maybe_write_ppm_snapshot(w: u32, h: u32, pixels: &[u32]) {
        let Ok(path) = std::env::var("JPC_LINUX_GUI_SNAPSHOT") else {
            return;
        };
        if path.is_empty() {
            return;
        }
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        ppm.reserve(pixels.len() * 3);
        for &px in pixels {
            ppm.push(((px >> 16) & 0xFF) as u8);
            ppm.push(((px >> 8) & 0xFF) as u8);
            ppm.push((px & 0xFF) as u8);
        }
        let _ = std::fs::write(&path, ppm);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires network access"]
    async fn jpc_boots_tinycore_linux_6_12() -> ristretto_vm::Result<()> {
        let mut args = vec!["--headless-test".to_string()];
        if let Ok(path) = std::env::var("JPC_LINUX_HEADLESS_SCREENSHOT")
            && !path.is_empty()
        {
            args.push("--screenshot".to_string());
            args.push(path);
        }
        let _vm = start_jpc_linux(None, &args).await?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires network access"]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "integration test uses assertions in Result-returning test"
    )]
    async fn jpc_gui_renders_tinycore_linux_6_12() -> ristretto_vm::Result<()> {
        let backend = Arc::new(VirtualDisplayBackend::new(1024, 768));
        let args: Vec<String> = Vec::new();
        let vm = start_jpc_linux(Some(backend.clone()), &args).await?;

        let mut best_wid = None;
        let mut best_vga_text = 0usize;
        let mut rendered_wid = None;

        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            for wid in backend.window_list() {
                if !backend.is_window_visible(wid) {
                    continue;
                }
                let Some((w, h, pixels)) = backend.snapshot_window(wid) else {
                    continue;
                };
                let metrics = analyze_linux_frame(w, h, &pixels);
                if metrics.vga_text_pixels > best_vga_text {
                    best_vga_text = metrics.vga_text_pixels;
                    best_wid = Some(wid);
                }
                if metrics.toolbar_dark > 2000 && metrics.vga_text_pixels > 4_000 {
                    maybe_write_ppm_snapshot(w, h, &pixels);
                    rendered_wid = Some(wid);
                    break;
                }
            }
            if rendered_wid.is_some() {
                break;
            }
        }

        if let Some(wid) = rendered_wid {
            backend.push_event(ristretto_types::DisplayEvent::WindowCloseRequested { window: wid });
            let wait_res =
                tokio::time::timeout(Duration::from_secs(10), vm.wait_for_non_daemon_threads())
                    .await;
            if wait_res.is_err() {
                let _ = vm.shutdown(0).await;
                panic!("JPC Linux did not exit cleanly after window close within 10s");
            }
            return Ok(());
        }

        let _ = vm.shutdown(0).await;
        if let Some(wid) = best_wid
            && let Some((w, h, pixels)) = backend.snapshot_window(wid)
        {
            maybe_write_ppm_snapshot(w, h, &pixels);
        }

        panic!(
            "expected JPC Linux GUI to render VGA console (> 4000 non-black pixels), got {best_vga_text}"
        );
    }
}
