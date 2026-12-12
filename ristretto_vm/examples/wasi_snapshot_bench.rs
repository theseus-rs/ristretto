//! WASI Wizer pre-initialization snapshot runner (`--features wasi-snapshot`).
//!
//! Exports `wizer.initialize` so `wasmtime wizer` (or standalone `wizer`) can pre-boot the
//! Ristretto VM, bootstrap class loader, JPMS module graph, and `System.initPhase1..3` into
//! WebAssembly linear memory at build time. Instantiated snapshots skip `VM::new()` entirely and
//! jump straight into `vm.invoke_class_main(main_class, &main_args)`.
//!
//! Arguments (identical to `standard_bench`):
//!   `JDK_HOME CLASSPATH HEAP_MIB WORKERS jit|int MAIN_CLASS [MAIN_ARGS...]`
#![cfg_attr(
    target_family = "wasm",
    expect(
        unsafe_code,
        reason = "Wizer requires an exported C-ABI `wizer.initialize` symbol"
    )
)]
#![expect(clippy::print_stdout, reason = "benchmark machine-readable output")]

use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, ShareMode, VM};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

struct SnapshotState {
    vm: Arc<VM>,
    gc: Arc<GarbageCollector>,
}

static PREINIT_STATE: OnceLock<SnapshotState> = OnceLock::new();

fn build_runtime() -> Result<tokio::runtime::Runtime, std::io::Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

fn initialize_snapshot_vm() {
    if PREINIT_STATE.get().is_some() {
        return;
    }
    let home = std::env::var("RISTRETTO_SNAPSHOT_JDK").unwrap_or_else(|_| "/jdk".to_owned());
    let classes =
        std::env::var("RISTRETTO_SNAPSHOT_CLASSPATH").unwrap_or_else(|_| "/classes".to_owned());
    let heap_mib: usize = std::env::var("RISTRETTO_SNAPSHOT_HEAP_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256);
    let cds_archive = std::env::var_os("RISTRETTO_CDS_ARCHIVE").map(PathBuf::from);

    let Ok(runtime) = build_runtime() else {
        return;
    };
    let result: Result<SnapshotState, Box<dyn std::error::Error>> = runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(heap_mib.saturating_mul(1024 * 1024))
                .threads(0)
                .predictive_collection(true)
                .build(),
        );
        let mut builder = ConfigurationBuilder::new()
            .java_home(PathBuf::from(home))
            .class_path(ClassPath::from(&[PathBuf::from(classes)]))
            .interpreted(true)
            .garbage_collector(gc.clone());
        if let Some(archive_path) = cds_archive {
            builder = builder
                .class_data_archive(archive_path)
                .share_mode(ShareMode::Auto);
        }
        let vm = VM::new(builder.build()?).await?;
        gc.stop()?;
        Ok(SnapshotState { vm, gc })
    });

    if let Ok(state) = result {
        let _ = PREINIT_STATE.set(state);
    }
}

/// Wizer snapshot initialization hook invoked at build time to capture a booted JVM in Wasm
/// linear memory.
#[cfg(target_family = "wasm")]
#[unsafe(export_name = "wizer.initialize")]
pub extern "C" fn wizer_initialize() {
    initialize_snapshot_vm();
}

/// Alternate underscore-separated Wizer entry point matching `wasmtime wizer`'s default naming.
#[cfg(target_family = "wasm")]
#[unsafe(export_name = "wizer-initialize")]
pub extern "C" fn wizer_initialize_hyphen() {
    initialize_snapshot_vm();
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Allow explicit in-process snapshot simulation on native hosts for testing.
    if std::env::var_os("RISTRETTO_SNAPSHOT_PREINIT").is_some() {
        initialize_snapshot_vm();
    }
    let runtime = build_runtime()?;
    let result = runtime.block_on(run());
    drop(runtime);
    result
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [home, classes, heap, workers, mode, main_class, rest @ ..] = args.as_slice() else {
        return Err(
            "expected: JDK_HOME CLASSPATH HEAP_MIB WORKERS jit|int MAIN_CLASS [MAIN_ARGS...]"
                .into(),
        );
    };
    let heap = heap
        .parse::<usize>()?
        .checked_mul(1024 * 1024)
        .ok_or("heap overflow")?;
    let workers = workers.parse::<usize>()?;
    let main_args: Vec<&str> = rest.iter().map(String::as_str).collect();
    if mode != "int" {
        return Err("wasi_snapshot_bench runs in interpreted ('int') mode".into());
    }

    let (vm, gc, snapshotted) = if let Some(state) = PREINIT_STATE.get() {
        (Arc::clone(&state.vm), Arc::clone(&state.gc), true)
    } else {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(heap)
                .threads(workers)
                .predictive_collection(true)
                .build(),
        );
        let mut builder = ConfigurationBuilder::new()
            .java_home(PathBuf::from(home))
            .class_path(ClassPath::from(&[PathBuf::from(classes)]))
            .main_class(main_class)
            .interpreted(true)
            .garbage_collector(gc.clone());
        if let Some(archive_path) = std::env::var_os("RISTRETTO_CDS_ARCHIVE").map(PathBuf::from) {
            builder = builder
                .class_data_archive(archive_path)
                .share_mode(ShareMode::Auto);
        }
        let vm = VM::new(builder.build()?).await?;
        if workers == 0 {
            gc.stop()?;
        }
        (vm, gc, false)
    };

    let context = gc.register_context();
    let result = Box::pin(context.scope(vm.invoke_class_main(main_class, &main_args))).await;
    result?;

    let statistics = gc.statistics()?;
    println!(
        "RISTRETTO_GC {{\"live_objects\":{},\"managed_bytes\":{},\"workers\":{},\"jit_enabled\":false,\"snapshotted\":{},\"collections_completed\":{}}}",
        statistics.live_objects,
        statistics.bytes_managed,
        workers,
        snapshotted,
        statistics.collections_completed
    );

    vm.wait_for_non_daemon_threads().await?;
    Ok(())
}
