//! Execute the shared GC comparison workload with an explicit collector policy.
//! Arguments: JDK home, class directory, heap MiB, workers, stock|stock-counted|baseline|candidate (optional -jit),
//! followed by `GcBench` arguments. Native and WASI use the same entry point.
#![forbid(unsafe_code)]
#![expect(clippy::print_stdout, reason = "benchmark machine-readable output")]

use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, VM};
use std::path::PathBuf;

#[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
#[path = "support/pause_capture.rs"]
mod pause_capture;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    let capture = pause_capture::Capture::new()?;
    #[cfg(not(target_family = "wasm"))]
    let mut runtime = if std::env::args()
        .nth(5)
        .is_some_and(|policy| policy.ends_with("-jit"))
    {
        // The synchronous compiled ABI needs block_in_place for async helpers.
        // Keep executor concurrency explicit; all threads share the process quota.
        // The `multi-thread` workload spawns 3 CPU-bound Java helper threads plus
        // timed `Object.wait`, so give Tokio 4 workers to prevent timer starvation.
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        let worker_threads = if std::env::args()
            .nth(6)
            .is_some_and(|workload| workload == "multi-thread")
        {
            4
        } else {
            1
        };
        builder.worker_threads(worker_threads);
        builder
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    #[cfg(target_family = "wasm")]
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build()?;
    let result = runtime.block_on(run(
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        capture.recorder(),
        #[cfg(all(feature = "execution-measurement", target_has_atomic = "64"))]
        capture.identity(),
    ));
    drop(runtime);
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    capture.finish(result.is_ok())?;
    result
}

#[expect(
    clippy::too_many_lines,
    reason = "explicit benchmark runtime setup and evidence export"
)]
async fn run(
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))] recorder: std::sync::Arc<
        ristretto_gc::pause_recorder::PauseRecorder,
    >,
    #[cfg(all(feature = "execution-measurement", target_has_atomic = "64"))]
    execution_identity: serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [
        home,
        classes,
        heap,
        workers,
        policy,
        workload,
        duration,
        warmup,
        rate,
        seed,
    ] = args.as_slice()
    else {
        return Err("expected: JDK classes heap-MiB workers stock|stock-counted|baseline|candidate (optional -jit) workload duration-ms warmup-ms rate seed".into());
    };
    let heap = heap
        .parse::<usize>()?
        .checked_mul(1024 * 1024)
        .ok_or("heap overflow")?;
    let workers = workers.parse::<usize>()?;
    if cfg!(target_family = "wasm") && workers != 0 {
        return Err("wasm requires zero native workers".into());
    }
    let (policy, jit_enabled) = policy
        .strip_suffix("-jit")
        .map_or((policy.as_str(), false), |policy| (policy, true));
    if jit_enabled && cfg!(target_family = "wasm") {
        return Err("JIT comparison is native only".into());
    }
    let telemetry_enabled = std::env::var_os("RISTRETTO_GC_TELEMETRY").is_some();
    let gc_configuration = match policy {
        "stock" | "stock-counted" => Configuration::builder()
            .max_heap_bytes(heap)
            .threads(workers)
            .diagnostics(telemetry_enabled)
            .build(),
        "baseline" | "candidate" => {
            collector_configuration(heap, workers, policy == "candidate", telemetry_enabled)
        }
        _ => return Err("unknown collector policy".into()),
    };
    let counted = matches!(policy, "stock-counted" | "candidate");
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    let gc_configuration = Configuration {
        pause_recorder: Some(recorder),
        ..gc_configuration
    };
    let gc = GarbageCollector::with_config(gc_configuration);
    let configuration = ConfigurationBuilder::new()
        .java_home(PathBuf::from(home))
        .class_path(ClassPath::from(&[PathBuf::from(classes)]))
        .main_class("GcBench")
        .interpreted(!jit_enabled)
        .garbage_collector(gc.clone())
        .build()?;
    let vm = VM::new(configuration).await?;
    if vm.is_jit_enabled() != jit_enabled {
        return Err(
            "requested execution mode is unavailable; refusing a mislabeled comparison".into(),
        );
    }
    if workers == 0 {
        gc.stop()?;
    }
    #[cfg(all(feature = "execution-measurement", target_has_atomic = "64"))]
    vm.arm_execution_measurement(ristretto_vm::execution_measurement::Limits {
        methods: std::env::var("RISTRETTO_EXECUTION_METHOD_LIMIT")
            .map_or(Ok(4096), |value| value.parse::<usize>())?,
        ..Default::default()
    })?;
    let context = gc.register_context();
    let parameters = [
        workload.as_str(),
        duration.as_str(),
        warmup.as_str(),
        rate.as_str(),
        seed.as_str(),
    ];
    #[cfg(feature = "execution-profile")]
    let execution_checkpoint = vm.execution_profile_checkpoint(
        "main invocation, including main-class loading, warmup and reporting",
    );
    let result = Box::pin(context.scope(vm.invoke_main(&parameters))).await;
    #[cfg(all(feature = "execution-measurement", target_has_atomic = "64"))]
    println!(
        "RISTRETTO_EXECUTION_MEASUREMENT {}",
        serde_json::json!({
            "schema_version":1, "identity":execution_identity, "capture":vm.take_execution_measurement()
        })
    );
    result?;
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
        "RISTRETTO_GC {{\"live_objects\":{},\"managed_bytes\":{},\"workers\":{},\"collector_policy\":\"{}\",\"concurrent_publication\":{},\"candidate\":{},\"jit_enabled\":{},\"collections_completed\":{}}}",
        statistics.live_objects,
        statistics.bytes_managed,
        workers,
        policy,
        counted,
        policy == "candidate",
        jit_enabled,
        statistics.collections_completed
    );
    if telemetry_enabled {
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
    vm.wait_for_non_daemon_threads().await?;
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    gc.stop()?;
    Ok(())
}

fn collector_configuration(
    heap: usize,
    workers: usize,
    candidate: bool,
    diagnostics: bool,
) -> Configuration {
    Configuration::builder()
        .max_heap_bytes(heap)
        .threads(workers)
        .predictive_collection(candidate)
        .diagnostics(diagnostics)
        .build()
}
