//! Ristretto `SwingSet` showcase launcher (Desktop Swing, `AppletViewer`, and JNLP Web Start).
//!
//! ```text
//! cargo run --release -p swingset              # Native Swing desktop window
//! cargo run --release -p swingset -- --applet  # Classic AppletViewer (JApplet)
//! cargo run --release -p swingset -- --jnlp    # Java Web Start (JNLP)
//! ```

#![forbid(unsafe_code)]

use ristretto_appletviewer::{AppletLaunchOptions, AppletViewer};
use ristretto_classloader::{ClassPath, ClassPathEntry, Memory};
use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit, SourceVersion, TargetVersion};
use ristretto_javaws::{JavaWebStart, JavaWsLaunchOptions, JavaWsSession};
use ristretto_types::DisplayBackend;
use ristretto_vm::{ConfigurationBuilder, Error, Result, VM};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SWINGSET_JAVA: &str = include_str!("../java/org/ristretto/swingset/RistrettoSwingSet.java");
const SWINGSET_APPLET_JAVA: &str =
    include_str!("../java/org/ristretto/swingset/RistrettoSwingSetApplet.java");

fn main() -> Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        ristretto_vm::run_with_gui(|backend| launch(Some(backend)))
    }
    #[cfg(target_family = "wasm")]
    {
        launch(None)
    }
}

#[cfg(target_family = "wasm")]
#[tokio::main(flavor = "current_thread")]
async fn launch(display_backend: Option<Arc<dyn DisplayBackend>>) -> Result<()> {
    run_app(display_backend).await
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn launch(display_backend: Option<Arc<dyn DisplayBackend>>) -> Result<()> {
    run_app(display_backend).await
}

#[cfg(not(target_family = "wasm"))]
fn swingset_cache_dir(java_home: &Path) -> PathBuf {
    // Stable FNV-1a 64-bit hash over cache schema version, java_home, and embedded Java sources.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in [
        b"ristretto-swingset-cache-v1".as_slice(),
        java_home.to_string_lossy().as_bytes(),
        SWINGSET_JAVA.as_bytes(),
        SWINGSET_APPLET_JAVA.as_bytes(),
    ] {
        for &byte in chunk {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xFF;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    std::env::temp_dir()
        .join("ristretto-swingset-cache")
        .join(format!("{hash:016x}"))
}

#[cfg(not(target_family = "wasm"))]
async fn try_load_cached_swingset(cache_dir: &Path) -> Option<ClassPathEntry> {
    if !cache_dir.join(".ready").is_file() {
        return None;
    }
    let mut class_files: Vec<PathBuf> = std::fs::read_dir(cache_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
        })
        .collect();
    if class_files.is_empty() {
        return None;
    }
    class_files.sort();
    let mem = Memory::new("ristretto-swingset");
    for path in class_files {
        let bytes = std::fs::read(path).ok()?;
        mem.add_class(&bytes).await.ok()?;
    }
    Some(ClassPathEntry::Memory(mem))
}

#[cfg(not(target_family = "wasm"))]
fn store_cached_swingset(cache_dir: &Path, classes: &[(String, Vec<u8>)]) {
    if let Some(parent) = cache_dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let staging = cache_dir.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    if std::fs::create_dir_all(&staging).is_err() {
        return;
    }
    for (idx, (_name, bytes)) in classes.iter().enumerate() {
        if std::fs::write(staging.join(format!("c{idx:03}.class")), bytes).is_err() {
            let _ = std::fs::remove_dir_all(&staging);
            return;
        }
    }
    if std::fs::write(staging.join(".ready"), b"ok").is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        return;
    }
    if std::fs::rename(&staging, cache_dir).is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
}

async fn compile_swingset_classes(java_home: &Path) -> Result<ClassPathEntry> {
    #[cfg(not(target_family = "wasm"))]
    let cache_dir = swingset_cache_dir(java_home);
    #[cfg(not(target_family = "wasm"))]
    if let Some(cached) = try_load_cached_swingset(&cache_dir).await {
        return Ok(cached);
    }

    let mut options = CompilerOptions {
        java_home: Some(java_home.to_path_buf()),
        source_version: SourceVersion::Java8,
        target_version: TargetVersion(SourceVersion::Java8),
        use_default_class_path: false,
        nowarn: true,
        ..CompilerOptions::default()
    };
    options.lint.none = true;
    let compiler = Compiler::new(options).map_err(|e| Error::InternalError(e.to_string()))?;
    let units = [
        SourceUnit::from_class_name("org/ristretto/swingset/RistrettoSwingSet", SWINGSET_JAVA),
        SourceUnit::from_class_name(
            "org/ristretto/swingset/RistrettoSwingSetApplet",
            SWINGSET_APPLET_JAVA,
        ),
    ];
    let output = compiler
        .compile_sources(&units)
        .map_err(|e| Error::InternalError(e.to_string()))?;

    #[cfg(not(target_family = "wasm"))]
    let classes: Vec<(String, Vec<u8>)> = output.classes.into_iter().collect();
    #[cfg(not(target_family = "wasm"))]
    store_cached_swingset(&cache_dir, &classes);

    #[cfg(target_family = "wasm")]
    let classes = output.classes;

    let mem = Memory::new("ristretto-swingset");
    for (_name, bytes) in classes {
        mem.add_class(&bytes).await?;
    }
    Ok(ClassPathEntry::Memory(mem))
}

#[cfg(not(target_family = "wasm"))]
async fn resolve_default_java_home() -> Result<PathBuf> {
    let (home, _, _) = ristretto_classloader::runtime::version_class_loader(
        ristretto_classloader::DEFAULT_JAVA_VERSION,
    )
    .await?;
    Ok(home)
}

#[cfg(target_family = "wasm")]
fn resolve_default_java_home() -> std::future::Ready<Result<PathBuf>> {
    std::future::ready(Ok(PathBuf::from("/jdk")))
}

enum ActiveSession {
    Applet(AppletViewer),
    Jnlp(Box<JavaWsSession>),
    Desktop(Arc<VM>),
}

async fn run_app(display_backend: Option<Arc<dyn DisplayBackend>>) -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let applet_mode = args.iter().any(|a| a == "--applet");
    let jnlp_mode = args.iter().any(|a| a == "--jnlp");

    let java_home = resolve_default_java_home().await?;
    let swingset_cp = compile_swingset_classes(&java_home).await?;
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let _session = if applet_mode {
        let html_path = manifest_dir.join("swingset.html");
        let opts = AppletLaunchOptions {
            java_home: Some(java_home),
            memory_class_path: vec![swingset_cp],
            display_backend,
            exit_on_last_close: true,
            ..AppletLaunchOptions::default()
        };
        let viewer = AppletViewer::launch_html_file(&html_path, opts)
            .await
            .map_err(|e| Error::InternalError(e.to_string()))?;
        ActiveSession::Applet(viewer)
    } else if jnlp_mode {
        let jnlp_path = manifest_dir.join("swingset.jnlp");
        let opts = JavaWsLaunchOptions {
            java_home: Some(java_home),
            memory_class_path: vec![swingset_cp],
            display_backend,
            ..JavaWsLaunchOptions::default()
        };
        let session = JavaWebStart::launch_file(&jnlp_path, opts)
            .await
            .map_err(|e| Error::InternalError(e.to_string()))?;
        ActiveSession::Jnlp(Box::new(session))
    } else {
        let mut builder = ConfigurationBuilder::new()
            .java_home(java_home)
            .class_path(ClassPath::new(vec![swingset_cp]))
            .main_class("org.ristretto.swingset.RistrettoSwingSet");
        if let Some(backend) = display_backend {
            builder = builder.display_backend(backend);
        }
        let config = builder.build()?;
        let vm = VM::new(config).await?;
        let _ = vm.invoke_main(&[] as &[&str]).await?;
        ActiveSession::Desktop(vm)
    };

    std::future::pending::<()>().await;
    Ok(())
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use ristretto_vm::{Value, VirtualDisplayBackend};
    use std::time::Duration;

    async fn wait_for_swingset_ready(
        vm: &VM,
        backend: &VirtualDisplayBackend,
    ) -> Result<(Value, usize)> {
        // On QEMU the event thread can still be building the frame after
        // 30 seconds. Allow startup and painting to share one deadline.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        let instance = loop {
            let inst = vm
                .try_invoke(
                    "org/ristretto/swingset/RistrettoSwingSet",
                    "getActiveInstance()Lorg/ristretto/swingset/RistrettoSwingSet;",
                    &[] as &[Value],
                )
                .await?;
            if !inst.is_null() || tokio::time::Instant::now() >= deadline {
                break inst;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };

        let painted = loop {
            let painted: usize = backend
                .window_list()
                .iter()
                .map(|&wid| backend.window_painted_pixel_count(wid))
                .sum();
            if painted > 2000 || tokio::time::Instant::now() >= deadline {
                break painted;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        Ok((instance, painted))
    }

    #[tokio::test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "integration test uses assertions in Result-returning test"
    )]
    async fn swingset_renders_tabs_clicks_and_switches_laf() -> Result<()> {
        let java_home = resolve_default_java_home().await?;
        let swingset_cp = compile_swingset_classes(&java_home).await?;
        let backend = Arc::new(VirtualDisplayBackend::new(1280, 800));
        let config = ConfigurationBuilder::new()
            .java_home(java_home)
            .class_path(ClassPath::new(vec![swingset_cp]))
            .display_backend(backend.clone())
            .build()?;
        let vm = VM::new(config).await?;

        // Launch SwingSet without calling System.exit on close
        vm.invoke(
            "org/ristretto/swingset/RistrettoSwingSet",
            "main([Ljava/lang/String;)V",
            &[Value::Object(None)],
        )
        .await?;

        let (instance, painted) = wait_for_swingset_ready(&vm, &backend).await?;
        assert!(!instance.is_null(), "SwingSet failed to initialize");
        assert!(
            painted > 2000,
            "expected SwingSet to paint > 2000 pixels, got {painted}"
        );
        let visible_window_count = backend
            .window_list()
            .into_iter()
            .filter(|&wid| backend.is_window_visible(wid))
            .count();
        assert_eq!(
            visible_window_count, 1,
            "expected exactly 1 visible SwingSet window (hidden internal X11 windows must not appear)"
        );

        let tab_count = vm
            .try_invoke(
                "org/ristretto/swingset/RistrettoSwingSet",
                "getTabCount()I",
                std::slice::from_ref(&instance),
            )
            .await?
            .as_i32()?;
        assert_eq!(tab_count, 12);

        // Switch tabs and verify title updates
        vm.invoke(
            "org/ristretto/swingset/RistrettoSwingSet",
            "selectTab(I)V",
            &[instance.clone(), Value::Int(3)],
        )
        .await?;
        let tab_title = vm
            .try_invoke(
                "org/ristretto/swingset/RistrettoSwingSet",
                "getActiveTabTitle()Ljava/lang/String;",
                std::slice::from_ref(&instance),
            )
            .await?
            .as_string()?;
        assert_eq!(tab_title, "Tree & Java2D");

        // Click demo button and verify click count increments
        vm.invoke(
            "org/ristretto/swingset/RistrettoSwingSet",
            "clickDemoButton()V",
            std::slice::from_ref(&instance),
        )
        .await?;
        let clicks = vm
            .try_invoke(
                "org/ristretto/swingset/RistrettoSwingSet",
                "getButtonClickCount()I",
                std::slice::from_ref(&instance),
            )
            .await?
            .as_i32()?;
        assert_eq!(clicks, 1);

        // Switch Look & Feel to Nimbus
        let nimbus = vm
            .to_object(&"javax.swing.plaf.nimbus.NimbusLookAndFeel")
            .await?;
        let switched = vm
            .try_invoke(
                "org/ristretto/swingset/RistrettoSwingSet",
                "switchLookAndFeel(Ljava/lang/String;)Z",
                &[instance.clone(), nimbus],
            )
            .await?
            .as_bool()?;
        assert!(switched, "expected Nimbus Look & Feel switch to succeed");

        vm.invoke(
            "org/ristretto/swingset/RistrettoSwingSet",
            "disposeFrame()V",
            std::slice::from_ref(&instance),
        )
        .await?;
        Ok(())
    }
}
