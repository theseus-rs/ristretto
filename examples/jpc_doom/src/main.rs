//! Ristretto JPC x86 PC Emulator example for `FreeDOS` and Shareware DOOM v1.9.
//!
//! ```text
//! cargo run --release -p jpc_doom              # Boot FreeDOS & play Shareware DOOM v1.9 with audio
//! cargo run --release -p jpc_doom -- --freedos # Boot modern FreeDOS 1.4 (clean C: drive, no games)
//! ```

#![forbid(unsafe_code)]

#[cfg(not(target_family = "wasm"))]
mod assets;
#[cfg(not(target_family = "wasm"))]
mod fat16;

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
    let vm = start_jpc(Some(display_backend), args).await?;
    vm.wait_for_non_daemon_threads().await?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn launch_headless(args: &[String]) -> ristretto_vm::Result<()> {
    let _vm = start_jpc(None, args).await?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn start_jpc(
    display_backend: Option<std::sync::Arc<dyn ristretto_types::DisplayBackend>>,
    args: &[String],
) -> ristretto_vm::Result<std::sync::Arc<ristretto_vm::VM>> {
    use ristretto_vm::{ConfigurationBuilder, Error, VM};

    let (java_home, _, _) = ristretto_classloader::runtime::version_class_loader(
        ristretto_classloader::DEFAULT_JAVA_VERSION,
    )
    .await?;
    let jar_path = assets::ensure_jpc_jar(&java_home)
        .await
        .map_err(Error::InternalError)?;

    let mut builder = ConfigurationBuilder::new()
        .java_home(java_home)
        .jar(jar_path);
    if let Some(backend) = display_backend {
        builder = builder.display_backend(backend);
    } else {
        builder = builder.add_system_property("java.awt.headless", "true");
    }

    let config = builder.build()?;
    let vm = VM::new(config).await?;
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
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
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    struct FrameMetrics {
        toolbar_dark: usize,
        vga_non_black: usize,
        vga_doom_pixels: usize,
        distinct_colors: usize,
    }

    fn analyze_jpc_frame(width: u32, height: u32, pixels: &[u32]) -> FrameMetrics {
        let width_us = width as usize;
        let height_us = height as usize;
        let mut toolbar_dark = 0usize;
        let mut vga_non_black = 0usize;
        let mut vga_doom_pixels = 0usize;
        let mut colors = HashSet::new();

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
                if rgb == 0 || rgb == 0x00EE_EEEE {
                    continue;
                }
                vga_non_black += 1;
                let red = (rgb >> 16) & 0xFF;
                let green = (rgb >> 8) & 0xFF;
                let blue = rgb & 0xFF;
                if red > 30 || green > 30 || blue > 30 {
                    vga_doom_pixels += 1;
                }
                if colors.len() < 64 {
                    colors.insert(rgb);
                }
            }
        }
        FrameMetrics {
            toolbar_dark,
            vga_non_black,
            vga_doom_pixels,
            distinct_colors: colors.len(),
        }
    }

    fn maybe_write_ppm_snapshot(w: u32, h: u32, pixels: &[u32]) {
        let Ok(path) = std::env::var("JPC_GUI_SNAPSHOT") else {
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
    async fn jpc_boots_freedos14() -> ristretto_vm::Result<()> {
        let args = vec!["--headless-test".to_string(), "--freedos".to_string()];
        let _vm = start_jpc(None, &args).await?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires network access"]
    async fn jpc_boots_freedos_and_launches_shareware_doom() -> ristretto_vm::Result<()> {
        let args = vec!["--headless-test".to_string()];
        let _vm = start_jpc(None, &args).await?;
        Ok(())
    }

    #[derive(Debug, Default)]
    struct CapturingAudioBridge {
        total_samples: std::sync::atomic::AtomicUsize,
        audible_samples: std::sync::atomic::AtomicUsize,
        sample_rate: std::sync::atomic::AtomicU32,
        channels: std::sync::atomic::AtomicU16,
        midi_messages: std::sync::atomic::AtomicUsize,
        peak_milli: std::sync::atomic::AtomicU32,
    }

    impl ristretto_types::AudioBridge for CapturingAudioBridge {
        fn write_pcm(&self, _stream_id: i64, sample_rate: u32, channels: u16, samples_f32: &[f32]) {
            use std::sync::atomic::Ordering;
            self.sample_rate.store(sample_rate, Ordering::Relaxed);
            self.channels.store(channels, Ordering::Relaxed);
            self.total_samples
                .fetch_add(samples_f32.len(), Ordering::Relaxed);
            let mut audible = 0usize;
            let mut peak = 0.0f32;
            for &sample in samples_f32 {
                let abs = sample.abs();
                if abs > 0.001 {
                    audible += 1;
                }
                if abs > peak {
                    peak = abs;
                }
            }
            if audible > 0 {
                self.audible_samples.fetch_add(audible, Ordering::Relaxed);
            }
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let peak_m = (peak.clamp(0.0, 1.0) * 1000.0) as u32;
            self.peak_milli.fetch_max(peak_m, Ordering::Relaxed);
        }

        fn close_stream(&self, _stream_id: i64) {}

        fn send_midi(&self, _message: &[u8]) {
            self.midi_messages
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires network access"]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "integration test uses assertions in Result-returning test"
    )]
    async fn jpc_gui_renders_freedos_and_doom() -> ristretto_vm::Result<()> {
        use std::sync::atomic::Ordering;

        let backend = Arc::new(VirtualDisplayBackend::new(1024, 768));
        let audio = Arc::new(CapturingAudioBridge::default());
        backend.set_audio_bridge(audio.clone());
        let args: Vec<String> = Vec::new();
        let vm = start_jpc(Some(backend.clone()), &args).await?;

        let mut best_wid = None;
        let mut best_vga_non_black = 0usize;
        let mut best_total_painted = 0usize;
        let mut rendered_wid = None;

        for _ in 0..300 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            for wid in backend.window_list() {
                if !backend.is_window_visible(wid) {
                    continue;
                }
                let painted = backend.window_painted_pixel_count(wid);
                let Some((w, h, pixels)) = backend.snapshot_window(wid) else {
                    continue;
                };
                let metrics = analyze_jpc_frame(w, h, &pixels);
                if metrics.vga_non_black > best_vga_non_black {
                    best_vga_non_black = metrics.vga_non_black;
                    best_total_painted = painted;
                    best_wid = Some(wid);
                }
                if metrics.toolbar_dark > 2000
                    && metrics.vga_doom_pixels > 50_000
                    && metrics.distinct_colors >= 16
                {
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
            // Press Enter to open DOOM's menu (triggers a Sound Blaster pistol SFX) and let title
            // music / SFX stream for a couple seconds.
            backend.push_event(ristretto_types::DisplayEvent::KeyPressed {
                window: wid,
                key_code: 0x0A, // VK_ENTER
                key_location: 1,
                key_char: Some('\n'),
                raw_code: 0,
                modifiers: ristretto_types::Modifiers::empty(),
                timestamp_ms: 1,
            });
            backend.push_event(ristretto_types::DisplayEvent::KeyReleased {
                window: wid,
                key_code: 0x0A,
                key_location: 1,
                key_char: Some('\n'),
                raw_code: 0,
                modifiers: ristretto_types::Modifiers::empty(),
                timestamp_ms: 2,
            });
            for _ in 0..25 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if audio.audible_samples.load(Ordering::Relaxed) > 1000 {
                    break;
                }
            }
            let total_samples = audio.total_samples.load(Ordering::Relaxed);
            let audible_samples = audio.audible_samples.load(Ordering::Relaxed);
            let sample_rate = audio.sample_rate.load(Ordering::Relaxed);
            let channels = audio.channels.load(Ordering::Relaxed);
            let peak_milli = audio.peak_milli.load(Ordering::Relaxed);
            let midi_messages = audio.midi_messages.load(Ordering::Relaxed);

            backend.push_event(ristretto_types::DisplayEvent::WindowCloseRequested { window: wid });
            let wait_res =
                tokio::time::timeout(Duration::from_secs(10), vm.wait_for_non_daemon_threads())
                    .await;
            if wait_res.is_err() {
                let _ = vm.shutdown(0).await;
                panic!("JPC did not exit cleanly after window close within 10s");
            }
            assert!(
                audible_samples > 1000,
                "expected DOOM to emit audible PCM audio (> 1000 non-silent samples), got total={total_samples}, audible={audible_samples}, peak_milli={peak_milli}, rate={sample_rate}, channels={channels}, midi={midi_messages}"
            );
            return Ok(());
        }

        let _ = vm.shutdown(0).await;
        if let Some(wid) = best_wid
            && let Some((w, h, pixels)) = backend.snapshot_window(wid)
        {
            maybe_write_ppm_snapshot(w, h, &pixels);
        }

        panic!(
            "expected JPC GUI to render DOOM VGA frame (> 50000 bright pixels), got vga_non_black={best_vga_non_black}, total_painted={best_total_painted}"
        );
    }
}
