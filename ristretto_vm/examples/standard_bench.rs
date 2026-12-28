//! Execute standard JVM performance suites (AWFY + `SciMark2`) across native JIT, native
//! interpreted, and `wasm32-wasip3` WASI targets with consistent heap, GC, and telemetry settings.
//!
//! Arguments:
//!   `JDK_HOME CLASSPATH HEAP_MIB WORKERS jit|int MAIN_CLASS [MAIN_ARGS...]`
#![forbid(unsafe_code)]
#![expect(clippy::print_stdout, reason = "benchmark machine-readable output")]

use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, VM};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(target_family = "wasm"))]
    let mut runtime = if std::env::args().nth(5).as_deref() == Some("jit") {
        // The synchronous compiled ABI needs block_in_place for async helpers.
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(1);
        builder
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    #[cfg(target_family = "wasm")]
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build()?;
    let result = runtime.block_on(run());
    drop(runtime);
    result
}

#[expect(
    clippy::too_many_lines,
    reason = "single-entry benchmark harness wiring CLI flags, CDS, execution profile, and GC telemetry"
)]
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
    let mode = mode.as_str();
    let main_args: Vec<&str> = rest.iter().map(String::as_str).collect();

    let jit_enabled = match mode {
        "jit" => true,
        "int" => false,
        _ => return Err("mode must be 'jit' or 'int'".into()),
    };
    if cfg!(target_family = "wasm") && workers != 0 {
        return Err("wasm requires zero native workers".into());
    }
    if jit_enabled && cfg!(target_family = "wasm") {
        return Err("JIT mode is native only".into());
    }

    let telemetry_enabled = std::env::var_os("RISTRETTO_GC_TELEMETRY").is_some();
    let gc_configuration = Configuration::builder()
        .max_heap_bytes(heap)
        .threads(workers)
        .predictive_collection(true)
        .diagnostics(telemetry_enabled)
        .build();
    let gc = GarbageCollector::with_config(gc_configuration);
    let cds_dump = std::env::var_os("RISTRETTO_CDS_DUMP").is_some();
    let cds_archive = std::env::var_os("RISTRETTO_CDS_ARCHIVE").map(PathBuf::from);
    let mut config_builder = ConfigurationBuilder::new()
        .java_home(PathBuf::from(home))
        .class_path(ClassPath::from(&[PathBuf::from(classes)]))
        .main_class(main_class)
        .interpreted(!jit_enabled)
        .garbage_collector(gc.clone());
    if let Some(archive_path) = &cds_archive {
        config_builder = config_builder.class_data_archive(archive_path.clone());
        if cds_dump {
            config_builder = config_builder.share_mode(ristretto_vm::ShareMode::Dump);
        } else {
            config_builder = config_builder.share_mode(ristretto_vm::ShareMode::On);
        }
    }
    let configuration = config_builder.build()?;
    let vm = VM::new(configuration).await?;
    if vm.is_jit_enabled() != jit_enabled {
        return Err(
            "requested execution mode is unavailable; refusing a mislabeled comparison".into(),
        );
    }
    if workers == 0 {
        gc.stop()?;
    }

    let context = gc.register_context();
    #[cfg(feature = "execution-profile")]
    let execution_checkpoint =
        vm.execution_profile_checkpoint("standard benchmark main invocation");
    let result = Box::pin(context.scope(vm.invoke_main(&main_args))).await;
    result?;

    if cds_dump && let Some(archive_path) = &cds_archive {
        let stats = vm.dump_class_data_archive(archive_path).await?;
        println!(
            "RISTRETTO_CDS_DUMP {{\"modules\":{},\"packages\":{},\"resolved_modules\":{},\"classes\":{},\"lambda_proxies\":{},\"bytes\":{}}}",
            stats.modules,
            stats.packages,
            stats.resolved_modules,
            stats.classes,
            stats.lambda_proxies,
            stats.bytes
        );
    }

    #[cfg(feature = "execution-profile")]
    println!(
        "RISTRETTO_EXECUTION_INTERVAL {}",
        serde_json::to_string(&vm.execution_profile_since(execution_checkpoint)?)?
    );
    #[cfg(feature = "execution-profile")]
    println!(
        "RISTRETTO_EXECUTION {}",
        serde_json::to_string(&vm.execution_profile())?
    );

    let statistics = gc.statistics()?;
    println!(
        "RISTRETTO_GC {{\"live_objects\":{},\"managed_bytes\":{},\"workers\":{},\"jit_enabled\":{},\"collections_completed\":{}}}",
        statistics.live_objects,
        statistics.bytes_managed,
        workers,
        jit_enabled,
        statistics.collections_completed
    );

    if telemetry_enabled {
        print_gc_telemetry(&gc);
    }

    vm.wait_for_non_daemon_threads().await?;
    Ok(())
}

fn print_gc_telemetry(gc: &GarbageCollector) {
    let diag = gc.diagnostics();
    let cycles = gc.recent_cycles();
    let hist_json = |h: ristretto_gc::LatencyHistogramSnapshot| {
        format!(
            "{{\"count\":{},\"total_ns\":{},\"min_ns\":{},\"p50_ns\":{},\"p95_ns\":{},\"p99_ns\":{},\"p999_ns\":{},\"p9999_ns\":{},\"max_ns\":{}}}",
            h.count,
            h.total_ns,
            h.min_ns,
            h.p50_ns,
            h.p95_ns,
            h.p99_ns,
            h.p999_ns,
            h.p9999_ns,
            h.max_ns,
        )
    };
    println!(
        "RISTRETTO_GC_TELEMETRY {{\"cycles_recorded\":{},\"phase_begin_cycle\":{},\"phase_root_scan\":{},\"phase_marking\":{},\"phase_remark\":{},\"phase_ref_process\":{},\"phase_sweeping\":{},\"phase_finishing\":{},\"young_cycle_total\":{},\"full_cycle_total\":{},\"handshake_round\":{},\"handshake_ttsp\":{},\"tlab_refill\":{},\"mutator_assist\":{},\"allocation_stall\":{},\"barrier_slow_path\":{}}}",
        cycles.len(),
        hist_json(diag.phase_begin_cycle),
        hist_json(diag.phase_root_scan),
        hist_json(diag.phase_marking),
        hist_json(diag.phase_remark),
        hist_json(diag.phase_ref_process),
        hist_json(diag.phase_sweeping),
        hist_json(diag.phase_finishing),
        hist_json(diag.young_cycle_total),
        hist_json(diag.full_cycle_total),
        hist_json(diag.handshake_round),
        hist_json(diag.handshake_ttsp),
        hist_json(diag.tlab_refill),
        hist_json(diag.mutator_assist),
        hist_json(diag.allocation_stall),
        hist_json(diag.barrier_slow_path),
    );
}
