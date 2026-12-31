//! Ristretto JPC x86 PC Emulator example for `FreeDOS` and Shareware DOOM v1.9.
//!
//! ```text
//! cargo run --release -p jpc_doom              # Boot FreeDOS & play Shareware DOOM v1.9 with audio
//! cargo run --release -p jpc_doom -- --freedos # Boot modern FreeDOS 1.4 (clean C: drive, no games)
//! ```

#![forbid(unsafe_code)]

#[cfg(all(
    feature = "mimalloc",
    not(miri),
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "powerpc64"
    ),
    any(
        all(target_os = "windows", target_env = "msvc"),
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    )
))]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(all(not(target_family = "wasm"), feature = "download"))]
mod assets;
#[cfg(all(not(target_family = "wasm"), feature = "download"))]
mod fat16;

#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(not(target_family = "wasm"))]
fn main() -> ristretto_vm::Result<()> {
    ristretto_vm::tune_native_allocator();
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    {
        // musl reports only the currently mapped portion of the initial thread's stack.
        // Run the launcher on a spawned thread with known bounds for stack checks.
        let main_stack = if cfg!(target_arch = "mips") {
            2 * 1024 * 1024
        } else if cfg!(target_arch = "powerpc64") {
            4 * 1024 * 1024
        } else {
            8 * 1024 * 1024
        };
        std::thread::Builder::new()
            .name("jpc-main".to_owned())
            .stack_size(main_stack)
            .spawn(move || run_launcher(args))?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
    #[cfg(not(all(target_os = "linux", target_env = "musl")))]
    run_launcher(args)
}

#[cfg(not(target_family = "wasm"))]
#[cfg_attr(
    not(feature = "gui-core"),
    expect(
        clippy::needless_pass_by_value,
        reason = "args is moved into the 'static run_with_gui closure when gui-core is enabled"
    )
)]
fn run_launcher(args: Vec<String>) -> ristretto_vm::Result<()> {
    #[cfg(feature = "gui-core")]
    if !args.iter().any(|a| a == "--headless-test") {
        return ristretto_vm::run_with_gui(move |backend| launch_gui(backend, &args));
    }
    launch_headless(&args)
}

#[cfg(not(target_family = "wasm"))]
fn build_tokio_runtime() -> ristretto_vm::Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none()
        && std::thread::available_parallelism().is_ok_and(|n| n.get() < 2)
    {
        builder.worker_threads(2);
    }
    let stack_size = if cfg!(target_arch = "mips") {
        2 * 1024 * 1024
    } else if cfg!(target_arch = "powerpc64") {
        4 * 1024 * 1024
    } else {
        8 * 1024 * 1024
    };
    Ok(builder.thread_stack_size(stack_size).enable_all().build()?)
}

#[cfg(all(not(target_family = "wasm"), feature = "gui-core"))]
fn launch_gui(
    display_backend: std::sync::Arc<dyn ristretto_types::DisplayBackend>,
    args: &[String],
) -> ristretto_vm::Result<()> {
    let runtime = build_tokio_runtime()?;
    runtime.block_on(async move {
        let vm = start_jpc(Some(display_backend), args).await?;
        vm.wait_for_non_daemon_threads().await?;
        Ok(())
    })
}

#[cfg(not(target_family = "wasm"))]
fn launch_headless(args: &[String]) -> ristretto_vm::Result<()> {
    let runtime = build_tokio_runtime()?;
    runtime.block_on(async move {
        let _vm = start_jpc(None, args).await?;
        Ok(())
    })
}

#[cfg(not(target_family = "wasm"))]
struct HostCliOptions {
    java_home: Option<std::path::PathBuf>,
    jar_path: Option<std::path::PathBuf>,
    xmx_mib: Option<usize>,
    java_args: Vec<String>,
}

#[cfg(not(target_family = "wasm"))]
fn parse_host_cli(args: &[String]) -> ristretto_vm::Result<HostCliOptions> {
    use ristretto_vm::Error;

    let mut java_home = std::env::var_os("JAVA_HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("RISTRETTO_JDK_HOME").filter(|v| !v.is_empty()))
        .map(std::path::PathBuf::from);
    let mut jar_path = std::env::var_os("RISTRETTO_JPC_JAR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let mut xmx_mib: Option<usize> = if cfg!(target_arch = "mips") {
        Some(32)
    } else if cfg!(target_arch = "powerpc64") {
        Some(96)
    } else {
        None
    };
    let mut java_args = Vec::with_capacity(args.len());
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--java-home" => {
                let Some(val) = iter.next().filter(|v| !v.is_empty()) else {
                    return Err(Error::InternalError(
                        "--java-home requires a path argument".to_owned(),
                    ));
                };
                java_home = Some(std::path::PathBuf::from(val));
            }
            "--jar" | "--jpc-jar" => {
                let Some(val) = iter.next().filter(|v| !v.is_empty()) else {
                    return Err(Error::InternalError(format!(
                        "{arg} requires a path argument"
                    )));
                };
                jar_path = Some(std::path::PathBuf::from(val));
            }
            "--xmx" => {
                let Some(val) = iter.next() else {
                    return Err(Error::InternalError(
                        "--xmx requires an integer MiB argument (>= 12)".to_owned(),
                    ));
                };
                let Ok(mib) = val.parse::<usize>() else {
                    return Err(Error::InternalError(format!(
                        "invalid --xmx value '{val}': expected integer MiB >= 12"
                    )));
                };
                if mib < 12 {
                    return Err(Error::InternalError(format!(
                        "invalid --xmx value '{val}': minimum heap size is 12 MiB"
                    )));
                }
                xmx_mib = Some(mib);
            }
            other => {
                java_args.push(other.to_owned());
            }
        }
    }
    Ok(HostCliOptions {
        java_home,
        jar_path,
        xmx_mib,
        java_args,
    })
}

#[cfg(all(not(target_family = "wasm"), not(feature = "download")))]
fn find_cached_jpc_jar() -> Option<std::path::PathBuf> {
    let cache_dir = std::env::var("RISTRETTO_JPC_CACHE_DIR")
        .ok()
        .filter(|dir| !dir.trim().is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".ristretto").join("jpc")))?;
    let entries = std::fs::read_dir(cache_dir).ok()?;
    let mut jars: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("jpc-doom"))
                && p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        })
        .collect();
    jars.sort();
    jars.pop()
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreextractMode {
    Doom,
    FreeDos,
    Linux,
}

/// Streams bundled DOS/DOOM disk images out of `jar_path` directly to `disk_dir` using an 8 KiB
/// copy buffer before booting the JVM when file-backed disks are active.
///
/// Avoids decompressing 16 MiB disk images into temporary Rust `Vec<u8>` + Java `byte[]` buffers
/// through `ClassLoader.getResourceAsStream` on low-RAM targets such as `PlayStation` 2 and
/// `PlayStation` 3 Linux.
#[cfg(not(target_family = "wasm"))]
fn preextract_file_backed_disks(jar_path: &std::path::Path, java_args: &[String]) {
    preextract_file_backed_disks_with_default(
        jar_path,
        java_args,
        cfg!(any(target_arch = "powerpc64", target_arch = "mips")),
    );
}

#[cfg(not(target_family = "wasm"))]
fn preextract_file_backed_disks_with_default(
    jar_path: &std::path::Path,
    java_args: &[String],
    default_file_backed: bool,
) {
    let mut file_backed = default_file_backed;
    let mut disk_dir = std::env::temp_dir().join("ristretto-jpc-disks");
    let mut mode = PreextractMode::Doom;
    let mut custom_floppy = false;
    let mut custom_hard_disk = false;
    let mut iter = java_args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--file-backed-disks" => file_backed = true,
            "--mem-disks" => file_backed = false,
            "--disk-dir" => {
                if let Some(dir) = iter.next() {
                    disk_dir = std::path::PathBuf::from(dir);
                }
            }
            "--doom" => mode = PreextractMode::Doom,
            "--freedos" => mode = PreextractMode::FreeDos,
            "--linux" => mode = PreextractMode::Linux,
            "--fda" => {
                let _ = iter.next();
                custom_floppy = true;
            }
            "--hda" => {
                let _ = iter.next();
                custom_hard_disk = true;
            }
            "--boot" | "--ips" | "--audio-rate" | "--ram" | "-ram" | "--screenshot" => {
                let _ = iter.next();
            }
            _ => {}
        }
    }
    if !file_backed {
        return;
    }

    let mut entries: Vec<&str> = Vec::with_capacity(2);
    match mode {
        PreextractMode::Linux => {
            if !custom_hard_disk {
                entries.push("resources/images/linux.img");
            }
        }
        PreextractMode::FreeDos => {
            if !custom_floppy {
                entries.push("resources/images/freedos14.img");
            }
            if !custom_hard_disk {
                entries.push("resources/images/freedos-hda.img");
            }
        }
        PreextractMode::Doom => {
            if !custom_floppy {
                entries.push("resources/images/floppy.img");
            }
            if !custom_hard_disk {
                entries.push("resources/images/doom.img");
            }
        }
    }
    if entries.is_empty() {
        return;
    }

    if std::fs::create_dir_all(&disk_dir).is_err() {
        return;
    }
    let Ok(file) = std::fs::File::open(jar_path) else {
        return;
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return;
    };
    let pid = std::process::id();
    for (idx, entry_path) in entries.into_iter().enumerate() {
        let Some(file_name) = std::path::Path::new(entry_path).file_name() else {
            continue;
        };
        let target = disk_dir.join(file_name);
        if target.is_file() && std::fs::metadata(&target).is_ok_and(|m| m.len() > 0) {
            continue;
        }
        let Ok(mut src) = archive.by_name(entry_path) else {
            continue;
        };
        let tmp_name = format!(".{}.tmp-{pid}-{idx}", file_name.to_string_lossy());
        let tmp_path = disk_dir.join(tmp_name);
        let write_ok = (|| -> std::io::Result<()> {
            use std::io::Write as _;
            let mut dst = std::fs::File::create(&tmp_path)?;
            std::io::copy(&mut src, &mut dst)?;
            dst.flush()?;
            Ok(())
        })();
        if write_ok.is_err() || std::fs::rename(&tmp_path, &target).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    feature = "download",
    feature = "tls-rustls-ring"
))]
fn ensure_rustls_ring_provider() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        #[expect(
            deprecated,
            reason = "tls-rustls-ring explicitly selects the ring CryptoProvider"
        )]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
}

#[cfg(not(target_family = "wasm"))]
async fn start_jpc(
    display_backend: Option<std::sync::Arc<dyn ristretto_types::DisplayBackend>>,
    args: &[String],
) -> ristretto_vm::Result<std::sync::Arc<ristretto_vm::VM>> {
    use ristretto_vm::{ConfigurationBuilder, Error, VM};

    let cli = parse_host_cli(args)?;

    #[cfg(all(feature = "download", feature = "tls-rustls-ring"))]
    ensure_rustls_ring_provider();

    #[cfg(feature = "download")]
    let java_home = if let Some(explicit) = cli.java_home {
        explicit
    } else {
        let (home, _, _) = ristretto_classloader::runtime::version_class_loader(
            ristretto_classloader::DEFAULT_JAVA_VERSION,
        )
        .await?;
        home
    };
    #[cfg(not(feature = "download"))]
    let Some(java_home) = cli.java_home else {
        return Err(Error::InternalError(
            "offline jpc_doom build requires --java-home <path>, JAVA_HOME, or RISTRETTO_JDK_HOME"
                .to_owned(),
        ));
    };

    let jar_path = if let Some(explicit) = cli.jar_path {
        explicit
    } else {
        #[cfg(feature = "download")]
        {
            assets::ensure_jpc_jar(&java_home)
                .await
                .map_err(Error::InternalError)?
        }
        #[cfg(not(feature = "download"))]
        {
            find_cached_jpc_jar().ok_or_else(|| {
                Error::InternalError(
                    "offline jpc_doom build requires --jar <path> or RISTRETTO_JPC_JAR".to_owned(),
                )
            })?
        }
    };

    preextract_file_backed_disks(&jar_path, &cli.java_args);

    let mut builder = ConfigurationBuilder::new()
        .java_home(java_home)
        .jar(jar_path);
    if let Some(xmx_mib) = cli.xmx_mib {
        let max_bytes = xmx_mib.saturating_mul(1024 * 1024);
        builder = builder.max_heap_size(max_bytes);
    }
    if let Some(backend) = display_backend {
        builder = builder.display_backend(backend);
    } else {
        builder = builder.add_system_property("java.awt.headless", "true");
    }

    let config = builder.build()?;
    let vm = VM::new(config).await?;
    let arg_refs: Vec<&str> = cli.java_args.iter().map(String::as_str).collect();
    match vm.invoke_main(&arg_refs).await {
        Ok(_) | Err(Error::Exit(0)) => Ok(vm),
        Err(err) => Err(err),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod host_cli_tests {
    use super::*;
    use std::io::Write as _;
    use zip::write::SimpleFileOptions;

    #[test]
    fn parse_host_cli_accepts_jar_aliases_and_validates_xmx() {
        let args = vec![
            "--java-home".to_owned(),
            "/opt/jdk25".to_owned(),
            "--jpc-jar".to_owned(),
            "/opt/jpc-doom.jar".to_owned(),
            "--xmx".to_owned(),
            "96".to_owned(),
            "--headless-test".to_owned(),
            "--doom".to_owned(),
        ];
        let parsed = parse_host_cli(&args).expect("valid args");
        assert_eq!(
            parsed.java_home,
            Some(std::path::PathBuf::from("/opt/jdk25"))
        );
        assert_eq!(
            parsed.jar_path,
            Some(std::path::PathBuf::from("/opt/jpc-doom.jar"))
        );
        assert_eq!(parsed.xmx_mib, Some(96));
        assert_eq!(parsed.java_args, vec!["--headless-test", "--doom"]);

        let low_ram = parse_host_cli(&["--xmx".to_owned(), "12".to_owned()]).expect("12 MiB valid");
        assert_eq!(low_ram.xmx_mib, Some(12));
        assert!(parse_host_cli(&["--xmx".to_owned(), "11".to_owned()]).is_err());
        assert!(parse_host_cli(&["--xmx".to_owned(), "8".to_owned()]).is_err());
        assert!(parse_host_cli(&["--xmx".to_owned(), "96m".to_owned()]).is_err());
        assert!(parse_host_cli(&["--xmx".to_owned()]).is_err());
        assert!(parse_host_cli(&["--java-home".to_owned()]).is_err());
        assert!(parse_host_cli(&["--jar".to_owned()]).is_err());
    }

    #[test]
    fn preextract_respects_defaults_overrides_and_atomic_rename() {
        let root = std::env::temp_dir().join(format!("jpc-doom-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp test dir");
        let jar_path = root.join("test.jar");
        {
            let file = std::fs::File::create(&jar_path).expect("create jar");
            let mut writer = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            for (name, body) in [
                ("resources/images/floppy.img", b"floppy-bytes".as_slice()),
                ("resources/images/doom.img", b"doom-bytes".as_slice()),
                ("resources/images/freedos14.img", b"fd14-bytes".as_slice()),
                (
                    "resources/images/freedos-hda.img",
                    b"fdhda-bytes".as_slice(),
                ),
            ] {
                writer.start_file(name, opts).expect("start zip entry");
                writer.write_all(body).expect("write zip entry");
            }
            writer.finish().expect("finish jar");
        }

        // Default true (powerpc64) + --mem-disks suppresses extraction.
        let dir_mem = root.join("mem");
        let args_mem = vec![
            "--disk-dir".to_owned(),
            dir_mem.to_string_lossy().into_owned(),
            "--mem-disks".to_owned(),
        ];
        preextract_file_backed_disks_with_default(&jar_path, &args_mem, true);
        assert!(!dir_mem.exists());

        // Default true without explicit --file-backed-disks + last-flag-wins (--freedos --doom).
        let dir_doom = root.join("doom");
        let args_doom = vec![
            "--disk-dir".to_owned(),
            dir_doom.to_string_lossy().into_owned(),
            "--freedos".to_owned(),
            "--doom".to_owned(),
        ];
        preextract_file_backed_disks_with_default(&jar_path, &args_doom, true);
        assert_eq!(
            std::fs::read(dir_doom.join("floppy.img")).expect("floppy"),
            b"floppy-bytes"
        );
        assert_eq!(
            std::fs::read(dir_doom.join("doom.img")).expect("doom"),
            b"doom-bytes"
        );
        assert!(!dir_doom.join("freedos14.img").exists());
        let leftover_tmps: Vec<_> = std::fs::read_dir(&dir_doom)
            .expect("read dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftover_tmps.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(all(feature = "download", feature = "tls-rustls-ring"))]
    #[test]
    fn reqwest_client_builds_under_tls_rustls_ring() {
        ensure_rustls_ring_provider();
        let client = reqwest::Client::builder()
            .user_agent("ristretto-jpc-example-test")
            .build();
        assert!(client.is_ok(), "expected reqwest client to build with ring");
    }
}

#[cfg(all(test, not(target_family = "wasm"), feature = "gui-core"))]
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

    fn hash_vga_region(width: u32, height: u32, pixels: &[u32]) -> u32 {
        let w = width as usize;
        let h = height as usize;
        let start = 48.min(h).saturating_mul(w);
        let Some(vga) = pixels.get(start..) else {
            return 0;
        };
        if vga.is_empty() {
            return 0;
        }
        let step = (vga.len() / 512).max(1);
        let mut hash = 2_166_136_261u32;
        for &px in vga.iter().step_by(step) {
            hash = (hash ^ (px & 0x00FF_FFFF)).wrapping_mul(16_777_619);
        }
        hash
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires network access"]
    #[expect(
        clippy::panic_in_result_fn,
        clippy::cast_precision_loss,
        clippy::too_many_lines,
        reason = "benchmark integration test logs per-second FPS and MHz telemetry"
    )]
    async fn jpc_gui_doom_sustains_35fps() -> ristretto_vm::Result<()> {
        use ristretto_types::VM as _;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        let backend = Arc::new(VirtualDisplayBackend::new(1024, 768));
        let audio = Arc::new(CapturingAudioBridge::default());
        backend.set_audio_bridge(audio);

        let recording = Arc::new(AtomicBool::new(false));
        let frame_events: Arc<Mutex<Vec<(Instant, u32)>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let backend_cb = Arc::clone(&backend);
            let recording_cb = Arc::clone(&recording);
            let events_cb = Arc::clone(&frame_events);
            backend.set_flush_callback(Arc::new(move |win| {
                if !recording_cb.load(Ordering::Relaxed) {
                    return;
                }
                let Some(wid) = win else {
                    return;
                };
                let mut hash = 0u32;
                let mut ok = false;
                backend_cb.with_surface(wid, &mut |pixels, w, h| {
                    if w >= 300 && h >= 200 {
                        hash = hash_vga_region(w, h, pixels);
                        ok = true;
                    }
                });
                if ok && let Ok(mut guard) = events_cb.lock() {
                    guard.push((Instant::now(), hash));
                }
            }));
        }

        let args: Vec<String> = Vec::new();
        let vm = start_jpc(Some(backend.clone()), &args).await?;

        let mut rendered_wid = None;
        for _ in 0..300 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            for wid in backend.window_list() {
                if !backend.is_window_visible(wid) {
                    continue;
                }
                let Some((w, h, pixels)) = backend.snapshot_window(wid) else {
                    continue;
                };
                let metrics = analyze_jpc_frame(w, h, &pixels);
                if metrics.toolbar_dark > 2000
                    && metrics.vga_doom_pixels > 50_000
                    && metrics.distinct_colors >= 16
                {
                    rendered_wid = Some(wid);
                    break;
                }
            }
            if rendered_wid.is_some() {
                break;
            }
        }
        let Some(wid) = rendered_wid else {
            let _ = vm.shutdown(0).await;
            panic!("DOOM did not reach VGA graphics mode");
        };

        // Enter E1M1 gameplay (same 4x Enter sequence as browser benchmark).
        tokio::time::sleep(Duration::from_millis(2000)).await;
        for step in 0..4i64 {
            backend.push_event(ristretto_types::DisplayEvent::KeyPressed {
                window: wid,
                key_code: 0x0A,
                key_location: 1,
                key_char: Some('\n'),
                raw_code: 0,
                modifiers: ristretto_types::Modifiers::empty(),
                timestamp_ms: step * 10 + 1,
            });
            backend.push_event(ristretto_types::DisplayEvent::KeyReleased {
                window: wid,
                key_code: 0x0A,
                key_location: 1,
                key_char: Some('\n'),
                raw_code: 0,
                modifiers: ristretto_types::Modifiers::empty(),
                timestamp_ms: step * 10 + 2,
            });
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        // Warm up steady state.
        tokio::time::sleep(Duration::from_secs(5)).await;

        // Hold Right Arrow so every single DOOM tic produces a distinct rotated frame, and let
        // the key press reach DOS/DOOM before starting pixel-hash frame recording.
        backend.push_event(ristretto_types::DisplayEvent::KeyPressed {
            window: wid,
            key_code: 0x27, // VK_RIGHT
            key_location: 1,
            key_char: None,
            raw_code: 0,
            modifiers: ristretto_types::Modifiers::empty(),
            timestamp_ms: 100,
        });
        tokio::time::sleep(Duration::from_millis(250)).await;
        recording.store(true, Ordering::Relaxed);
        let measure_start = Instant::now();
        let mut prev_idx = 0usize;
        let mut last_hash = 0u32;
        let mut has_last_hash = false;
        let mut total_flushes = 0usize;
        let mut total_distinct = 0usize;
        let mut total_over40 = 0usize;
        let mut min_sec_distinct = usize::MAX;
        let mut mhz_samples = Vec::new();
        let mut distinct_times_s = Vec::with_capacity(400);
        let mut first_distinct_t: Option<Instant> = None;
        let mut last_distinct_t: Option<Instant> = None;
        let mut prev_distinct_t: Option<Instant> = None;
        let mut prev_compiled = vm.metrics().total_compiles.load(Ordering::Relaxed);
        let mut prev_jit_ms = vm.metrics().total_compile_time_ms();
        let _ = vm.garbage_collector().drain_completed_cycles();

        for sec in 1..=10u64 {
            let target = measure_start + Duration::from_secs(sec);
            let now = Instant::now();
            if target > now {
                tokio::time::sleep(target - now).await;
            }
            let title = backend
                .all_window_snapshots()
                .into_iter()
                .find(|w| w.id == wid)
                .map_or_default(|w| w.title);
            if let Some(mhz_str) = title
                .rsplit("— ")
                .next()
                .and_then(|s| s.strip_suffix(" MHz"))
                && let Ok(mhz) = mhz_str.trim().parse::<f64>()
            {
                mhz_samples.push(mhz);
            }
            let slice: Vec<(Instant, u32)> = {
                let guard = frame_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let out = guard.get(prev_idx..).unwrap_or_default().to_vec();
                prev_idx = guard.len();
                out
            };
            let mut distinct = 0usize;
            let mut dts_ms = Vec::new();
            for (t, h) in &slice {
                if !has_last_hash || *h != last_hash {
                    distinct += 1;
                    last_hash = *h;
                    has_last_hash = true;
                    if first_distinct_t.is_none() {
                        first_distinct_t = Some(*t);
                    }
                    last_distinct_t = Some(*t);
                    distinct_times_s.push(t.saturating_duration_since(measure_start).as_secs_f64());
                    if let Some(prev_t) = prev_distinct_t {
                        let dt = t.saturating_duration_since(prev_t).as_secs_f64() * 1000.0;
                        if dt > 40.0 {
                            eprintln!(
                                "[native_gui_doom] STALL at t={:.3}s: dt={dt:.2}ms",
                                t.saturating_duration_since(measure_start).as_secs_f64()
                            );
                        }
                        dts_ms.push(dt);
                    }
                    prev_distinct_t = Some(*t);
                }
            }
            dts_ms.sort_by(f64::total_cmp);
            let med_dt = dts_ms.get(dts_ms.len() / 2).copied().unwrap_or(0.0);
            let max_dt = dts_ms.last().copied().unwrap_or(0.0);
            let over40 = dts_ms.iter().filter(|&&d| d > 40.0).count();
            total_flushes += slice.len();
            total_distinct += distinct;
            total_over40 += over40;
            min_sec_distinct = min_sec_distinct.min(distinct);
            let cur_compiled = vm.metrics().total_compiles.load(Ordering::Relaxed);
            let delta_compiled = cur_compiled.saturating_sub(prev_compiled);
            prev_compiled = cur_compiled;
            let cur_jit_ms = vm.metrics().total_compile_time_ms();
            let delta_jit_ms = cur_jit_ms.saturating_sub(prev_jit_ms);
            prev_jit_ms = cur_jit_ms;
            let gc_cycles = vm.garbage_collector().drain_completed_cycles();
            eprintln!(
                "[native_gui_doom] sec {sec}: title=\"{title}\" flushes={}/s distinct={distinct}/s dt(med={med_dt:.1}ms max={max_dt:.1}ms >40ms={over40}) comp=+{delta_compiled} jit_ms=+{delta_jit_ms} gc=+{}",
                slice.len(),
                gc_cycles.len(),
            );
        }
        let elapsed_s = measure_start.elapsed().as_secs_f64();
        recording.store(false, Ordering::Relaxed);
        backend.push_event(ristretto_types::DisplayEvent::KeyReleased {
            window: wid,
            key_code: 0x27,
            key_location: 1,
            key_char: None,
            raw_code: 0,
            modifiers: ristretto_types::Modifiers::empty(),
            timestamp_ms: 200,
        });
        backend.push_event(ristretto_types::DisplayEvent::WindowCloseRequested { window: wid });
        let _ =
            tokio::time::timeout(Duration::from_secs(10), vm.wait_for_non_daemon_threads()).await;
        let _ = vm.shutdown(0).await;

        let span_s = match (first_distinct_t, last_distinct_t) {
            (Some(a), Some(b)) => b.saturating_duration_since(a).as_secs_f64(),
            _ => 0.0,
        };
        let true_fps = if span_s > 0.0 && total_distinct >= 2 {
            (total_distinct - 1) as f64 / span_s
        } else {
            0.0
        };
        let ols_fps = if distinct_times_s.len() >= 2 {
            let n = distinct_times_s.len() as f64;
            let mean_i = (n - 1.0) * 0.5;
            let mean_t = distinct_times_s.iter().sum::<f64>() / n;
            let mut num = 0.0;
            let mut den = 0.0;
            for (idx, &t_s) in distinct_times_s.iter().enumerate() {
                let di = idx as f64 - mean_i;
                num = di.mul_add(t_s - mean_t, num);
                den = di.mul_add(di, den);
            }
            if num > 0.0 { den / num } else { 0.0 }
        } else {
            0.0
        };
        let avg_fps = total_distinct as f64 / elapsed_s;
        let avg_mhz = if mhz_samples.is_empty() {
            0.0
        } else {
            mhz_samples.iter().sum::<f64>() / mhz_samples.len() as f64
        };
        let first_ms = first_distinct_t.map_or(0.0, |t| {
            t.saturating_duration_since(measure_start).as_secs_f64() * 1000.0
        });
        let last_ms = last_distinct_t.map_or(0.0, |t| {
            t.saturating_duration_since(measure_start).as_secs_f64() * 1000.0
        });
        eprintln!(
            "[native_gui_doom] SUMMARY: elapsed={elapsed_s:.3}s span={span_s:.6}s (first={first_ms:.1}ms last={last_ms:.1}ms) avgMhz={avg_mhz:.2} MHz totalFlushes={total_flushes} totalDistinct={total_distinct} avgDistinct={avg_fps:.2} fps olsFps={ols_fps:.4} fps trueFps={true_fps:.4} fps minSec={min_sec_distinct} fps over40={total_over40}",
        );
        assert!(
            avg_mhz > 60.0,
            "expected native GUI DOOM > 60.0 MHz, got {avg_mhz:.2} MHz"
        );
        // DOOM's PIT runs at 1_193_182 / 34_090 = 35.0009 Hz; over an unanchored 10.000 s window
        // on a 12.000 ms VGA polling grid, zero-drop 35.00 fps produces either 349 or 350 distinct
        // frames depending on initial phase alignment within the first 28.57 ms frame interval.
        let true_fps_rounded = (true_fps * 100.0).round() / 100.0;
        assert!(
            total_distinct >= 349 && true_fps_rounded >= 35.0 && total_over40 == 0,
            "expected native GUI DOOM >= 35.00 fps with >=349 distinct frames and 0 stalls, got trueFps={true_fps:.4} (rounded={true_fps_rounded:.2}) olsFps={ols_fps:.4} totalDistinct={total_distinct} minSec={min_sec_distinct} over40={total_over40}"
        );
        Ok(())
    }
}
