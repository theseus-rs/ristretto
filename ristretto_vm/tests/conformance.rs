// Match the VM's trait solver depth for Send checks on nested futures.
#![recursion_limit = "256"]
#![cfg_attr(target_family = "wasm", allow(unused_imports, dead_code))]
#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::expect_used,
        clippy::panic_in_result_fn,
        clippy::unwrap_in_result,
        reason = "conformance harness uses setup expects and assertions in Result-returning integration tests"
    )
)]

#[cfg(not(target_family = "wasm"))]
#[path = "conformance_support/cache.rs"]
mod cache;
#[cfg(not(target_family = "wasm"))]
mod common;
#[cfg(not(target_family = "wasm"))]
#[path = "conformance_support/display.rs"]
mod display;
#[cfg(not(target_family = "wasm"))]
#[path = "conformance_support/native.rs"]
mod native;
#[cfg(not(target_family = "wasm"))]
#[path = "conformance_support/tools.rs"]
mod tools;

#[cfg(not(target_family = "wasm"))]
use common::{java, process, toml};
#[cfg(not(target_family = "wasm"))]
use rayon::ThreadPoolBuilder;
#[cfg(not(target_family = "wasm"))]
use rayon::prelude::*;
use regex::Regex;
#[cfg(not(target_family = "wasm"))]
use ristretto_gc::GarbageCollector;
use ristretto_vm::Error::InternalError;
use ristretto_vm::{
    AssertionConfiguration, ClassPath, ConfigurationBuilder, JavaAgent, MainModule, ModuleExport,
    ModuleOpens, ModuleRead, Result, ShareMode, VM, VerifyMode,
};
#[cfg(not(target_family = "wasm"))]
use serde::{Deserialize, Serialize};
#[cfg(not(target_family = "wasm"))]
use std::collections::{BTreeMap, BTreeSet, HashMap};
#[cfg(not(target_family = "wasm"))]
use std::fs;
use std::num::NonZero;
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
#[cfg(not(target_family = "wasm"))]
use tokio::sync;
use tracing::metadata::LevelFilter;
use tracing::{error, info, trace, warn};
use tracing_subscriber::{EnvFilter, fmt};

const TEST_CLASS_NAME: &str = "Test";
const TEST_THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;
const ISOLATED_ENV_KEY: &str = "RISTRETTO_CONFORMANCE_ISOLATED_REQUEST";
const ISOLATED_STDOUT_KEY: &str = "RISTRETTO_CONFORMANCE_ISOLATED_STDOUT";

#[cfg(not(target_family = "wasm"))]
const BUILTIN_SETS: &[(&str, &[&str])] = &[
    ("all", &["8", "11", "17", "21", "25"]),
    ("jdk11_plus", &["11", "17", "21", "25"]),
    ("jdk17_plus", &["17", "21", "25"]),
    ("jdk21_plus", &["21", "25"]),
    ("jdk25", &["25"]),
];

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OracleMode {
    Differential,
    Spec,
    ExitCode,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Engine {
    Int,
    Jit,
    Cli,
}

#[cfg(not(target_family = "wasm"))]
impl Engine {
    fn as_str(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Jit => "jit",
            Self::Cli => "cli",
        }
    }

    fn is_interpreted(self) -> bool {
        matches!(self, Self::Int)
    }
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug)]
struct XfailRule {
    java: BTreeSet<String>,
    engines: BTreeSet<Engine>,
    reason: String,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompilerMode {
    OpenJdk,
    Ristretto,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "catalog case flags mirror independent boolean TOML options"
)]
struct ConformanceCase {
    id: String,
    suite: String,
    fixture_rel: String,
    source_dir: PathBuf,
    class_dir: PathBuf,
    global_support_dir: PathBuf,
    suite_support_dir: Option<PathBuf>,
    ref_class_dir: PathBuf,
    ref_global_support_dir: PathBuf,
    ref_suite_support_dir: Option<PathBuf>,
    java_version: String,
    java_release: Option<String>,
    java_home: PathBuf,
    cds_archive: Option<PathBuf>,
    cache_reference: Option<bool>,
    javac_args: Vec<String>,
    jvm_args: Vec<String>,
    main_module: Option<String>,
    system_properties: Vec<(String, String)>,
    argument_sets: Vec<Vec<String>>,
    oracle: OracleMode,
    isolated: bool,
    contended: bool,
    headful: bool,
    skip_compile: bool,
    match_engine: bool,
    native_libs: Vec<String>,
    tool: Option<String>,
    tool_args: Vec<String>,
    tool_stdin: Option<String>,
    pipeline: Vec<tools::PipelineStep>,
    stdin: Option<String>,
    expect_exit_code: Option<i32>,
    stdout_contains: Vec<String>,
    stderr_contains: Vec<String>,
    stdout_excludes: Vec<String>,
    expect_files: Vec<String>,
    timeout: Duration,
    xfails: Vec<XfailRule>,
}

#[cfg(not(target_family = "wasm"))]
impl ConformanceCase {
    fn display_name(&self) -> String {
        format!("{}@java{}", self.id, self.java_version)
    }

    fn xfail_reason(&self, engine: Engine) -> Option<&str> {
        self.xfails
            .iter()
            .find(|rule| rule.java.contains(&self.java_version) && rule.engines.contains(&engine))
            .map(|rule| rule.reason.as_str())
    }
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Pass,
    Fail,
    Xfail,
    Xpass,
    Skip,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ResultRecord {
    id: String,
    suite: String,
    fixture: String,
    java: String,
    engine: String,
    outcome: Outcome,
    duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnostic: Option<String>,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Serialize, Deserialize)]
struct ConformanceReport {
    records: Vec<ResultRecord>,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Serialize, Deserialize)]
struct IsolatedRequest {
    class_paths: Vec<PathBuf>,
    module_path: Option<PathBuf>,
    main_module: Option<String>,
    source_dir: PathBuf,
    java_home: PathBuf,
    java_version: String,
    cds_archive: Option<PathBuf>,
    jvm_args: Vec<String>,
    system_properties: Vec<(String, String)>,
    arguments: Vec<String>,
    headful: bool,
    interpreted: bool,
    worker_threads: usize,
}

#[cfg(not(target_family = "wasm"))]
fn conformance_gc_stress_enabled() -> bool {
    std::env::var("CONFORMANCE_GC_STRESS").is_ok_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[cfg(not(target_family = "wasm"))]
fn build_conformance_gc(jvm_args: &[String]) -> Arc<GarbageCollector> {
    let mut max_heap_bytes = usize::MAX;
    let mut initial_heap_bytes = 0usize;
    for arg in jvm_args {
        if let Some(spec) = arg.strip_prefix("-Xmx")
            && let Ok(bytes) = ristretto_vm::parse_memory_size(spec)
        {
            max_heap_bytes = if bytes == 0 { usize::MAX } else { bytes };
        } else if let Some(spec) = arg.strip_prefix("-Xms")
            && let Ok(bytes) = ristretto_vm::parse_memory_size(spec)
        {
            initial_heap_bytes = bytes;
        }
    }
    let mut builder = ristretto_gc::ConfigurationBuilder::new()
        .threads(1)
        .max_heap_bytes(max_heap_bytes)
        .initial_heap_bytes(initial_heap_bytes);
    if conformance_gc_stress_enabled() {
        builder = builder
            .verify_heap(true)
            .allocation_threshold(64 * 1024)
            .promotion_age(1)
            .full_collection_interval(1);
    }
    GarbageCollector::with_config(builder.build())
}

#[cfg(not(target_family = "wasm"))]
fn apply_memory_arg(builder: ConfigurationBuilder, arg: &str) -> ConfigurationBuilder {
    if let Some(spec) = arg.strip_prefix("-Xmx")
        && let Ok(bytes) = ristretto_vm::parse_memory_size(spec)
    {
        return builder.max_heap_size(bytes);
    }
    if let Some(spec) = arg.strip_prefix("-Xms")
        && let Ok(bytes) = ristretto_vm::parse_memory_size(spec)
    {
        return builder.initial_heap_size(bytes);
    }
    if let Some(spec) = arg.strip_prefix("-Xss")
        && let Ok(bytes) = ristretto_vm::parse_memory_size(spec)
        && bytes > 0
    {
        return builder.max_java_stack_size(bytes);
    }
    if let Some(spec) = arg.strip_prefix("-XX:MaxMetaspaceSize=")
        && let Ok(bytes) = ristretto_vm::parse_memory_size(spec)
    {
        return builder.max_metaspace_size(bytes);
    }
    builder
}

#[cfg(not(target_family = "wasm"))]
fn apply_jvm_args(
    mut builder: ConfigurationBuilder,
    jvm_args: &[String],
    system_properties: &[(String, String)],
) -> ConfigurationBuilder {
    let mut assertions = AssertionConfiguration::new();
    let mut runtime_arguments = Vec::with_capacity(jvm_args.len() + system_properties.len());
    let mut idx = 0;
    while let Some(arg) = jvm_args.get(idx).map(String::as_str) {
        runtime_arguments.push(arg.to_string());
        let next_value = |i: &mut usize, runtime_arguments: &mut Vec<String>| -> Option<&str> {
            let next = jvm_args.get(*i + 1).map(String::as_str)?;
            *i += 1;
            runtime_arguments.push(next.to_string());
            Some(next)
        };
        if assertions.apply_cli_flag(arg) {
            idx += 1;
            continue;
        }
        match arg {
            "--enable-preview" => builder = builder.preview_features(),
            "--finalization=disabled" => builder = builder.finalization_enabled(false),
            "--finalization=enabled" => builder = builder.finalization_enabled(true),
            "-Xverify:all" => builder = builder.verify_mode(VerifyMode::All),
            "-Xverify:remote" => builder = builder.verify_mode(VerifyMode::Remote),
            "-Xverify:none" => builder = builder.verify_mode(VerifyMode::None),
            "--add-opens" => {
                if let Some(spec) = next_value(&mut idx, &mut runtime_arguments) {
                    builder = apply_add_opens(builder, spec);
                }
            }
            "--add-exports" => {
                if let Some(spec) = next_value(&mut idx, &mut runtime_arguments) {
                    builder = apply_add_exports(builder, spec);
                }
            }
            "--add-reads" => {
                if let Some(spec) = next_value(&mut idx, &mut runtime_arguments) {
                    builder = apply_add_reads(builder, spec);
                }
            }
            "--add-modules" => {
                if let Some(spec) = next_value(&mut idx, &mut runtime_arguments) {
                    for module in spec.split(',') {
                        builder = builder.add_module(module);
                    }
                }
            }
            "--limit-modules" => {
                if let Some(spec) = next_value(&mut idx, &mut runtime_arguments) {
                    for module in spec.split(',') {
                        builder = builder.limit_module(module);
                    }
                }
            }
            _ => {
                if let Some(prop) = arg.strip_prefix("-D") {
                    let (key, value) = prop.split_once('=').unwrap_or((prop, ""));
                    if !key.is_empty() {
                        builder = builder.add_system_property(key, value);
                    }
                } else if let Some(spec) = arg.strip_prefix("--add-opens=") {
                    builder = apply_add_opens(builder, spec);
                } else if let Some(spec) = arg.strip_prefix("--add-exports=") {
                    builder = apply_add_exports(builder, spec);
                } else if let Some(spec) = arg.strip_prefix("--add-reads=") {
                    builder = apply_add_reads(builder, spec);
                } else if let Some(spec) = arg.strip_prefix("--add-modules=") {
                    for module in spec.split(',') {
                        builder = builder.add_module(module);
                    }
                } else if let Some(spec) = arg.strip_prefix("--limit-modules=") {
                    for module in spec.split(',') {
                        builder = builder.limit_module(module);
                    }
                } else if let Some(spec) = arg.strip_prefix("-javaagent:") {
                    let (jar_path, options) = match spec.split_once('=') {
                        Some((jar, opts)) => (jar, Some(opts.to_string())),
                        None => (spec, None),
                    };
                    if !jar_path.is_empty() {
                        builder = builder
                            .add_java_agent(JavaAgent::new(PathBuf::from(jar_path), options));
                    }
                } else {
                    builder = apply_memory_arg(builder, arg);
                }
            }
        }
        idx += 1;
    }
    for (k, v) in system_properties {
        runtime_arguments.push(format!("-D{k}={v}"));
    }
    builder
        .assertion_configuration(assertions)
        .runtime_arguments(runtime_arguments)
}

#[cfg(not(target_family = "wasm"))]
fn apply_add_opens(mut builder: ConfigurationBuilder, spec: &str) -> ConfigurationBuilder {
    if let Some((source, targets)) = spec.split_once('=')
        && let Some((module, package)) = source.split_once('/')
    {
        for target in targets.split(',') {
            builder = builder.add_opens(ModuleOpens::new(module, package, target));
        }
    }
    builder
}

#[cfg(not(target_family = "wasm"))]
fn apply_add_exports(mut builder: ConfigurationBuilder, spec: &str) -> ConfigurationBuilder {
    if let Some((source, targets)) = spec.split_once('=')
        && let Some((module, package)) = source.split_once('/')
    {
        for target in targets.split(',') {
            builder = builder.add_export(ModuleExport::new(module, package, target));
        }
    }
    builder
}

#[cfg(not(target_family = "wasm"))]
fn apply_add_reads(mut builder: ConfigurationBuilder, spec: &str) -> ConfigurationBuilder {
    if let Some((source, targets)) = spec.split_once('=') {
        for target in targets.split(',') {
            builder = builder.add_read(ModuleRead::new(source, target));
        }
    }
    builder
}

#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
struct ReferenceOutcome {
    duration: Duration,
    runs: Vec<ReferenceRun>,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
struct ReferenceRun {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
struct HarnessConfig {
    filter: Regex,
    suite_prefix: Option<String>,
    java_filter: Option<BTreeSet<String>>,
    engines: Vec<Engine>,
    javac_mode: CompilerMode,
    ristretto_javac_bin: Option<PathBuf>,
    shard: Option<(usize, usize)>,
    weights_path: Option<PathBuf>,
    cds_dir: PathBuf,
    ref_cache_dir: Option<PathBuf>,
    ref_cache_updates: Option<PathBuf>,
    ref_cache_refresh: bool,
    report_path: PathBuf,
    num_threads: usize,
    timeout_scale: u64,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
struct ReferenceContext<'a> {
    workspace_dir: &'a Path,
    cache: cache::ReferenceCache,
    jdk_identities: HashMap<String, String>,
    global_support_hash: String,
    suite_support_hashes: HashMap<String, String>,
}

#[cfg(not(target_family = "wasm"))]
impl HarnessConfig {
    #[expect(
        clippy::too_many_lines,
        reason = "parses all conformance harness environment variables in one place"
    )]
    fn from_env(workspace_dir: &Path) -> Result<Self> {
        let pattern = std::env::var("CONFORMANCE_FILTER")
            .or_else(|_| std::env::var("TEST_FILTER"))
            .unwrap_or_else(|_| ".*".to_string());
        let filter = Regex::new(&pattern).map_err(|e| InternalError(e.to_string()))?;

        let suite_prefix = std::env::var("CONFORMANCE_SUITE")
            .ok()
            .filter(|s| !s.trim().is_empty());

        let java_filter = std::env::var("CONFORMANCE_JAVA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|raw| {
                raw.split(',')
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .collect::<BTreeSet<_>>()
            });

        let engines = match std::env::var("CONFORMANCE_ENGINE")
            .unwrap_or_else(|_| "all".to_string())
            .to_ascii_lowercase()
            .as_str()
        {
            "int" => vec![Engine::Int],
            "jit" => vec![Engine::Jit],
            "cli" => vec![Engine::Cli],
            "vm" => vec![Engine::Int, Engine::Jit],
            "all" | "" => vec![Engine::Int, Engine::Jit, Engine::Cli],
            other => {
                return Err(InternalError(format!(
                    "invalid CONFORMANCE_ENGINE '{other}', expected int, jit, vm, cli, or all"
                )));
            }
        };

        let (javac_mode, ristretto_javac_bin) = parse_compiler_mode(workspace_dir)?;

        let shard = match std::env::var("CONFORMANCE_SHARD") {
            Ok(raw) if !raw.trim().is_empty() => {
                let (idx_s, total_s) = raw.split_once('/').ok_or_else(|| {
                    InternalError(format!("CONFORMANCE_SHARD must be i/n, got '{raw}'"))
                })?;
                let idx = idx_s
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| InternalError(e.to_string()))?;
                let total = total_s
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| InternalError(e.to_string()))?;
                if idx == 0 || total == 0 || idx > total {
                    return Err(InternalError(format!(
                        "CONFORMANCE_SHARD out of range: {idx}/{total}"
                    )));
                }
                Some((idx, total))
            }
            _ => None,
        };

        let report_path = std::env::var_os("CONFORMANCE_REPORT").map_or_else(
            || workspace_dir.join("target/conformance/results.json"),
            |p| workspace_dir.join(PathBuf::from(p)),
        );

        let weights_path = std::env::var_os("CONFORMANCE_WEIGHTS")
            .filter(|v| !v.is_empty())
            .map(|p| workspace_dir.join(PathBuf::from(p)))
            .or_else(|| {
                let default = workspace_dir.join("target/conformance/timings.json");
                default.exists().then_some(default)
            });

        let cds_dir = std::env::var_os("CONFORMANCE_CDS_DIR")
            .filter(|v| !v.is_empty())
            .map_or_else(
                || {
                    workspace_dir
                        .join("target/conformance")
                        .join(format!(
                            "{}-{}",
                            std::env::consts::OS,
                            std::env::consts::ARCH
                        ))
                        .join("cds")
                },
                |p| workspace_dir.join(PathBuf::from(p)),
            );

        let ref_cache_dir = match std::env::var("CONFORMANCE_REF_CACHE_DIR") {
            Ok(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty()
                    || matches!(
                        trimmed.to_ascii_lowercase().as_str(),
                        "0" | "off" | "none" | "false" | "disabled"
                    )
                {
                    None
                } else {
                    Some(workspace_dir.join(PathBuf::from(trimmed)))
                }
            }
            Err(_) => Some(workspace_dir.join("target/conformance/ref-cache")),
        };

        let ref_cache_updates = std::env::var_os("CONFORMANCE_REF_CACHE_UPDATES")
            .filter(|v| !v.is_empty())
            .map(|p| workspace_dir.join(PathBuf::from(p)));

        let ref_cache_refresh = std::env::var("CONFORMANCE_REF_CACHE_REFRESH")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

        let available_threads = std::thread::available_parallelism().map_or(1, NonZero::get);
        let default_threads = if cfg!(target_os = "windows") {
            1
        } else {
            (available_threads / 4).max(1)
        };
        let num_threads = std::env::var("CONFORMANCE_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0)
            .map_or(default_threads, |v| v.min(available_threads));

        let timeout_scale = std::env::var("CONFORMANCE_TIMEOUT_SCALE")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(1);

        Ok(Self {
            filter,
            suite_prefix,
            java_filter,
            engines,
            javac_mode,
            ristretto_javac_bin,
            shard,
            weights_path,
            cds_dir,
            ref_cache_dir,
            ref_cache_updates,
            ref_cache_refresh,
            report_path,
            num_threads,
            timeout_scale,
        })
    }
}

#[cfg(not(target_family = "wasm"))]
fn parse_compiler_mode(workspace_dir: &Path) -> Result<(CompilerMode, Option<PathBuf>)> {
    let javac_mode = match std::env::var("CONFORMANCE_JAVAC")
        .unwrap_or_else(|_| "openjdk".to_string())
        .to_ascii_lowercase()
        .as_str()
    {
        "openjdk" | "jdk" | "" => CompilerMode::OpenJdk,
        "ristretto" => CompilerMode::Ristretto,
        other => {
            return Err(InternalError(format!(
                "invalid CONFORMANCE_JAVAC '{other}', expected openjdk or ristretto"
            )));
        }
    };
    let ristretto_javac_bin = if javac_mode == CompilerMode::Ristretto {
        Some(tools::resolve_ristretto_tool(workspace_dir, "javac")?)
    } else {
        None
    };
    Ok((javac_mode, ristretto_javac_bin))
}

#[cfg(not(target_family = "wasm"))]
fn compile_self_hosting_artifacts(
    workspace_dir: &Path,
    config: &HarnessConfig,
    java_homes: &HashMap<String, PathBuf>,
    all_cases: &[ConformanceCase],
) -> Result<HashMap<(String, String), String>> {
    let Some(javac_bin) = config.ristretto_javac_bin.as_deref() else {
        return Ok(HashMap::new());
    };
    let ristretto_output_root = workspace_dir
        .join("target")
        .join("conformance")
        .join(format!(
            "{}-{}-javac-ristretto",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
    info!(
        "Self-hosting mode: compiling conformance suite with Ristretto javac ({})",
        javac_bin.display()
    );
    compile_support_and_cases(
        workspace_dir,
        &ristretto_output_root,
        java_homes,
        all_cases,
        Some(javac_bin),
        false,
    )
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn conformance_tests() -> Result<()> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_dir = cargo_manifest
        .parent()
        .ok_or_else(|| InternalError("crate directory has no parent".to_string()))?;
    let config = HarnessConfig::from_env(workspace_dir)?;

    initialize_tracing();

    let (mut all_cases, java_homes) = load_conformance_cases(workspace_dir, &config)?;
    info!(
        "Loaded {} conformance case/JDK runs across {} JDK(s)",
        all_cases.len(),
        java_homes.len()
    );

    let cds_archives = prepare_cds_archives(&config.cds_dir, &java_homes);
    for case in &mut all_cases {
        case.cds_archive = cds_archives.get(&case.java_version).cloned();
    }

    let output_root = workspace_dir
        .join("target")
        .join("conformance")
        .join(format!(
            "{}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));

    // Always compile OpenJDK reference classfiles so differential oracles compare against
    // ground-truth OpenJDK bytecode, even in self-hosting `CONFORMANCE_JAVAC=ristretto` mode.
    compile_support_and_cases(
        workspace_dir,
        &output_root,
        &java_homes,
        &all_cases,
        None,
        true,
    )?;

    let ristretto_compile_errors =
        compile_self_hosting_artifacts(workspace_dir, &config, &java_homes, &all_cases)?;

    let ref_ctx = build_reference_context(workspace_dir, &config, &java_homes, &all_cases);

    let passed = AtomicUsize::new(0);
    let xfailed = AtomicUsize::new(0);
    let skipped = AtomicUsize::new(0);
    let records: Arc<Mutex<Vec<ResultRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let failures: Arc<Mutex<Vec<ResultRecord>>> = Arc::new(Mutex::new(Vec::new()));

    info!(
        "Running conformance tests with {} thread(s)",
        config.num_threads
    );
    let pool = ThreadPoolBuilder::new()
        .num_threads(config.num_threads)
        .build()
        .map_err(|e| InternalError(e.to_string()))?;

    pool.install(|| {
        all_cases.par_iter().for_each(|case| {
            let compile_error = ristretto_compile_errors
                .get(&(case.id.clone(), case.java_version.clone()))
                .map(String::as_str);
            run_conformance_case(
                workspace_dir,
                case,
                &config.engines,
                config.javac_mode,
                compile_error,
                &ref_ctx,
                &passed,
                &xfailed,
                &skipped,
                &records,
                &failures,
            );
        });
    });

    ref_ctx.cache.flush();

    let mut all_records = std::mem::take(&mut *records.lock().expect("records lock"));
    all_records.sort_by(|a, b| {
        a.id.cmp(&b.id)
            .then_with(|| a.java.cmp(&b.java))
            .then_with(|| a.engine.cmp(&b.engine))
    });
    write_report(&config.report_path, &all_records)?;

    let failed_records = std::mem::take(&mut *failures.lock().expect("failures lock"));
    let passed_count = passed.load(Ordering::Relaxed);
    let xfail_count = xfailed.load(Ordering::Relaxed);
    let skip_count = skipped.load(Ordering::Relaxed);
    let fail_count = failed_records.len();

    info!(
        "Conformance summary: {passed_count} passed, {xfail_count} xfailed, {skip_count} skipped, {fail_count} failed/xpassed"
    );
    log_conformance_failures(&failed_records);
    assert_eq!(fail_count, 0, "{fail_count} conformance check(s) failed");
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn log_conformance_failures(failed_records: &[ResultRecord]) {
    let fail_count = failed_records.len();
    if fail_count == 0 {
        return;
    }
    error!("=== Conformance failures / unexpected passes ===");
    for (i, rec) in failed_records.iter().enumerate() {
        error!(
            "[{}/{}] ({:?}, {}) {}@java{}: {}",
            i + 1,
            fail_count,
            rec.outcome,
            rec.engine,
            rec.id,
            rec.java,
            rec.diagnostic.as_deref().unwrap_or("(no diagnostic)")
        );
    }
    error!("=== End of conformance failures ({fail_count} total) ===");
}

/// Isolated worker process invoked by `conformance_tests` when a case sets `isolated = true`.
#[cfg(not(target_family = "wasm"))]
#[test]
#[ignore = "internal subprocess worker for isolated conformance cases"]
fn conformance_isolated_worker() {
    let Ok(raw) = std::env::var(ISOLATED_ENV_KEY) else {
        return;
    };
    let request: IsolatedRequest =
        serde_json::from_str(&raw).expect("valid isolated conformance request");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(request.worker_threads)
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let code = runtime.block_on(async move {
        let cp_refs: Vec<&Path> = request.class_paths.iter().map(PathBuf::as_path).collect();
        let class_path = ClassPath::from(&cp_refs);
        let gc = build_conformance_gc(&request.jvm_args);
        let user_dir = strip_verbatim(&request.source_dir);
        let stdout_path = std::env::var_os(ISOLATED_STDOUT_KEY).expect("isolated Java stdout path");
        let stdout = fs::File::create(stdout_path).expect("open isolated Java stdout");
        let mut builder = ConfigurationBuilder::new()
            .class_path(class_path)
            .java_home(request.java_home.clone())
            .garbage_collector(gc)
            .add_system_property("user.dir", user_dir)
            .stdout(Arc::new(sync::Mutex::new(stdout)))
            .interpreted(request.interpreted);
        // AppKit requires the main thread, which belongs to the Rust test harness.
        // Exercise the same AWT peers as the GUI integration suite on macOS.
        #[cfg(all(feature = "gui-core", target_os = "macos"))]
        if request.headful {
            builder = builder.display_backend(Arc::new(ristretto_vm::VirtualDisplayBackend::new(
                1280, 720,
            )));
        }
        if let Some(cds_archive) = &request.cds_archive {
            builder = builder
                .class_data_archive(cds_archive.clone())
                .share_mode(ShareMode::Auto);
        }
        if let Some(module_path) = &request.module_path {
            builder = builder.add_module_path(module_path);
        }
        if let Some(main_module) = &request.main_module {
            builder = builder.main_module(MainModule::parse(main_module));
        } else {
            builder = builder.main_class(TEST_CLASS_NAME);
        }
        builder = apply_jvm_args(builder, &request.jvm_args, &request.system_properties);
        if !request.interpreted {
            builder = builder.batch_compilation(false);
        }
        for (k, v) in &request.system_properties {
            builder = builder.add_system_property(k, v);
        }
        let configuration = match builder.build() {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("{err}");
                return 1;
            }
        };
        let vm = match VM::new(configuration).await {
            Ok(vm) => vm,
            Err(err) => {
                eprintln!("{err}");
                return 1;
            }
        };
        let res = vm.invoke_main(&request.arguments).await;
        let _ = vm.wait_for_non_daemon_threads().await;
        match res {
            Ok(_) => vm.exit_code().unwrap_or(0),
            Err(ristretto_vm::Error::Exit(code)) => code,
            Err(err) => {
                eprintln!("{err}");
                1
            }
        }
    });
    runtime.shutdown_timeout(Duration::from_secs(5));
    if code != 0 {
        #[expect(
            clippy::exit,
            reason = "isolated conformance child runner propagates non-zero Java exit code"
        )]
        std::process::exit(code);
    }
}

#[cfg(not(target_family = "wasm"))]
fn initialize_tracing() {
    let format = fmt::format()
        .with_level(true)
        .with_target(false)
        .with_thread_names(true)
        .with_timer(fmt::time::uptime())
        .compact();

    let filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::INFO.into())
        .from_env_lossy()
        .add_directive("cranelift=warn".parse().expect("directive"))
        .add_directive("ristretto_classloader=warn".parse().expect("directive"))
        .add_directive("ristretto_vm=error".parse().expect("directive"));
    let _ = fmt()
        .with_env_filter(filter)
        .fmt_fields(fmt::format::DefaultFields::new())
        .event_format(format)
        .try_init();
}

#[cfg(not(target_family = "wasm"))]
fn case_dir_name(id_prefix: &str, id: &str) -> String {
    let suffix = id.strip_prefix(id_prefix).unwrap_or(id);
    let normalized: String = suffix
        .chars()
        .map(|c| match c {
            '.' | '-' => '_',
            _ => c.to_ascii_lowercase(),
        })
        .collect();
    if normalized
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
    {
        format!("s{normalized}")
    } else {
        normalized
    }
}

#[cfg(not(target_family = "wasm"))]
fn expand_selector(
    value: &toml::Value,
    sets: &BTreeMap<String, Vec<String>>,
    parents: &[String],
) -> Result<Vec<String>> {
    let items: Vec<&str> = match value {
        toml::Value::String(s) => vec![s.as_str()],
        toml::Value::Array(arr) => arr
            .iter()
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| InternalError(format!("expected string in selector: {v:?}")))
            })
            .collect::<Result<Vec<_>>>()?,
        other => {
            return Err(InternalError(format!(
                "expected string or array selector, got {other:?}"
            )));
        }
    };
    let mut expanded = Vec::new();
    for item in items {
        if let Some(set_name) = item.strip_prefix('$') {
            if parents.iter().any(|p| p == set_name) {
                return Err(InternalError(format!("cyclic set reference ${set_name}")));
            }
            let Some(members) = sets.get(set_name) else {
                return Err(InternalError(format!("unknown set '${set_name}'")));
            };
            let mut next_parents = parents.to_vec();
            next_parents.push(set_name.to_string());
            let arr = toml::Value::Array(
                members
                    .iter()
                    .map(|m| toml::Value::String(m.clone()))
                    .collect(),
            );
            expanded.extend(expand_selector(&arr, sets, &next_parents)?);
        } else {
            expanded.push(item.to_string());
        }
    }
    Ok(expanded)
}

#[cfg(not(target_family = "wasm"))]
fn build_sets(root: &BTreeMap<String, toml::Value>) -> Result<BTreeMap<String, Vec<String>>> {
    let mut sets: BTreeMap<String, Vec<String>> = BUILTIN_SETS
        .iter()
        .map(|(k, v)| {
            (
                (*k).to_string(),
                v.iter().map(|s| (*s).to_string()).collect(),
            )
        })
        .collect();
    if let Some(table) = root.get("sets").and_then(toml::Value::as_table) {
        for (name, val) in table {
            let raw: Vec<String> = match val {
                toml::Value::String(s) => vec![s.clone()],
                toml::Value::Array(arr) => arr
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .ok_or_else(|| InternalError(format!("non-string in set {name}")))
                    })
                    .collect::<Result<Vec<_>>>()?,
                _ => return Err(InternalError(format!("invalid set definition for {name}"))),
            };
            sets.insert(name.clone(), raw);
        }
    }
    Ok(sets)
}

#[cfg(not(target_family = "wasm"))]
fn argument_sets(specification: &str) -> Vec<Vec<String>> {
    let mut sets = Vec::new();
    for invocation in specification.split(';') {
        let mut combinations = vec![Vec::new()];
        for argument in invocation.split_whitespace() {
            let mut next = Vec::new();
            for prefix in &combinations {
                for value in argument.split(',') {
                    let mut arguments = prefix.clone();
                    arguments.push(value.to_string());
                    next.push(arguments);
                }
            }
            combinations = next;
        }
        sets.extend(combinations);
    }
    sets
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::struct_excessive_bools,
    reason = "catalog case flags mirror independent boolean TOML options"
)]
struct RawCaseSpec {
    id: String,
    suite: String,
    fixture_rel: String,
    source_dir: PathBuf,
    java_version: String,
    java_release: Option<String>,
    cache_reference: Option<bool>,
    javac_args: Vec<String>,
    jvm_args: Vec<String>,
    main_module: Option<String>,
    system_properties: Vec<(String, String)>,
    argument_sets: Vec<Vec<String>>,
    oracle: OracleMode,
    isolated: bool,
    contended: bool,
    headful: bool,
    skip_compile: bool,
    match_engine: bool,
    native_libs: Vec<String>,
    tool: Option<String>,
    tool_args: Vec<String>,
    tool_stdin: Option<String>,
    pipeline: Vec<tools::PipelineStep>,
    stdin: Option<String>,
    expect_exit_code: Option<i32>,
    stdout_contains: Vec<String>,
    stderr_contains: Vec<String>,
    stdout_excludes: Vec<String>,
    expect_files: Vec<String>,
    timeout: Duration,
    xfails: Vec<XfailRule>,
    has_suite_support: bool,
}

#[cfg(not(target_family = "wasm"))]
fn parse_catalog_cases(
    catalog_path: &Path,
    tests_root: &Path,
    config: &HarnessConfig,
    raw_cases: &mut Vec<RawCaseSpec>,
) -> Result<()> {
    let text = fs::read_to_string(catalog_path)?;
    let root = toml::parse(&text)
        .map_err(|e| InternalError(format!("{}: {e}", catalog_path.display())))?;
    let version = root
        .get("version")
        .and_then(toml::Value::as_i64)
        .ok_or_else(|| InternalError(format!("{}: missing version", catalog_path.display())))?;
    if version != 2 {
        return Err(InternalError(format!(
            "{}: unsupported catalog version {version}",
            catalog_path.display()
        )));
    }
    let suite = root
        .get("suite")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| InternalError(format!("{}: missing suite", catalog_path.display())))?
        .to_string();
    if let Some(prefix) = &config.suite_prefix
        && !suite.starts_with(prefix)
    {
        return Ok(());
    }
    let id_prefix = root
        .get("id_prefix")
        .and_then(toml::Value::as_str)
        .unwrap_or("");
    let sets = build_sets(&root)?;
    let Some(cases) = root.get("case").and_then(toml::Value::as_array) else {
        return Ok(());
    };
    let has_suite_support = tests_root.join(&suite).join("_support").is_dir();

    for case in cases {
        parse_single_case(
            case,
            catalog_path,
            tests_root,
            &suite,
            id_prefix,
            &sets,
            has_suite_support,
            config,
            raw_cases,
        )?;
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn parse_oracle(case: &toml::Value, id: &str) -> Result<OracleMode> {
    match case
        .get("oracle")
        .and_then(toml::Value::as_str)
        .unwrap_or("differential")
    {
        "differential" => Ok(OracleMode::Differential),
        "spec" => Ok(OracleMode::Spec),
        "exit_code" => Ok(OracleMode::ExitCode),
        other => Err(InternalError(format!("{id}: unknown oracle '{other}'"))),
    }
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "catalog case expansion context"
)]
fn parse_single_case(
    case: &toml::Value,
    catalog_path: &Path,
    tests_root: &Path,
    suite: &str,
    id_prefix: &str,
    sets: &BTreeMap<String, Vec<String>>,
    has_suite_support: bool,
    config: &HarnessConfig,
    raw_cases: &mut Vec<RawCaseSpec>,
) -> Result<()> {
    if case
        .get("status")
        .and_then(toml::Value::as_str)
        .unwrap_or("implemented")
        != "implemented"
    {
        return Ok(());
    }
    if let Some(os) = case.get("os").and_then(toml::Value::as_str)
        && os != std::env::consts::OS
    {
        return Ok(());
    }
    let id = case
        .get("id")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| InternalError(format!("{}: case missing id", catalog_path.display())))?
        .to_string();
    let dir_name = case_dir_name(id_prefix, &id);
    let fixture_rel = format!("{suite}/{dir_name}");
    let source_dir = tests_root.join(&fixture_rel);

    let java_val = case
        .get("java")
        .ok_or_else(|| InternalError(format!("{id}: missing java")))?;
    let versions = expand_selector(java_val, sets, &[])?;

    let java_release = case
        .get("release")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    let javac_args: Vec<String> = case
        .get("javac_args")
        .and_then(toml::Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        });
    let jvm_args: Vec<String> = case
        .get("jvm_args")
        .and_then(toml::Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        });
    let main_module = case
        .get("main_module")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    let system_properties: Vec<(String, String)> = case
        .get("system_properties")
        .and_then(toml::Value::as_table)
        .map_or_default(|tbl| {
            tbl.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        });
    let arg_sets = argument_sets(
        case.get("test_arguments")
            .and_then(toml::Value::as_str)
            .unwrap_or(""),
    );
    let oracle = parse_oracle(case, &id)?;
    let isolated = case
        .get("isolated")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let contended = case
        .get("contended")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let headful = case
        .get("headful")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let skip_compile = case
        .get("skip_compile")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let match_engine = case
        .get("match_engine")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let cache_reference = case.get("cache_reference").and_then(toml::Value::as_bool);
    let string_array = |key: &str| -> Vec<String> {
        case.get(key)
            .and_then(toml::Value::as_array)
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
    };
    let native_libs = string_array("native_libs");
    let tool = case
        .get("tool")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    let tool_args = string_array("tool_args");
    let tool_stdin = case
        .get("tool_stdin")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    let pipeline = parse_pipeline_steps(case, &id)?;
    let stdin = case
        .get("stdin")
        .and_then(toml::Value::as_str)
        .map(str::to_string);
    let expect_exit_code = case
        .get("expect_exit_code")
        .and_then(toml::Value::as_i64)
        .and_then(|v| i32::try_from(v).ok());
    let stdout_contains = string_array("stdout_contains");
    let stderr_contains = string_array("stderr_contains");
    let stdout_excludes = string_array("stdout_excludes");
    let expect_files = string_array("expect_files");
    let timeout = Duration::from_secs(
        case.get("timeout_secs")
            .and_then(toml::Value::as_i64)
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(120)
            .saturating_mul(config.timeout_scale),
    );
    let xfails = parse_xfails(case, sets, &id, tool.is_some())?;

    for java_version in versions {
        if let Some(filter_set) = &config.java_filter
            && !filter_set.contains(&java_version)
        {
            continue;
        }
        let match_target = format!("{id}@{fixture_rel}@java{java_version}");
        if !config.filter.is_match(&match_target)
            && !config.filter.is_match(&id)
            && !config.filter.is_match(&fixture_rel)
        {
            continue;
        }
        raw_cases.push(RawCaseSpec {
            id: id.clone(),
            suite: suite.to_string(),
            fixture_rel: fixture_rel.clone(),
            source_dir: source_dir.clone(),
            java_version,
            java_release: java_release.clone(),
            cache_reference,
            javac_args: javac_args.clone(),
            jvm_args: jvm_args.clone(),
            main_module: main_module.clone(),
            system_properties: system_properties.clone(),
            argument_sets: arg_sets.clone(),
            oracle,
            isolated,
            contended,
            headful,
            skip_compile,
            match_engine,
            native_libs: native_libs.clone(),
            tool: tool.clone(),
            tool_args: tool_args.clone(),
            tool_stdin: tool_stdin.clone(),
            pipeline: pipeline.clone(),
            stdin: stdin.clone(),
            expect_exit_code,
            stdout_contains: stdout_contains.clone(),
            stderr_contains: stderr_contains.clone(),
            stdout_excludes: stdout_excludes.clone(),
            expect_files: expect_files.clone(),
            timeout,
            xfails: xfails.clone(),
            has_suite_support,
        });
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "catalog discovery, timing-weighted LPT sharding, and case construction"
)]
fn load_conformance_cases(
    workspace_dir: &Path,
    config: &HarnessConfig,
) -> Result<(Vec<ConformanceCase>, HashMap<String, PathBuf>)> {
    let docs_root = workspace_dir.join("docs/conformance");
    let tests_root = workspace_dir.join("tests/conformance");
    let ref_output_root = workspace_dir.join("target/conformance").join(format!(
        "{}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    let output_root = if config.javac_mode == CompilerMode::Ristretto {
        workspace_dir.join("target/conformance").join(format!(
            "{}-{}-javac-ristretto",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    } else {
        ref_output_root.clone()
    };

    let mut catalog_paths = Vec::new();
    for entry in walkdir::WalkDir::new(&docs_root) {
        let entry = entry.map_err(|e| InternalError(e.to_string()))?;
        if !entry.file_type().is_dir() && entry.path().extension().is_some_and(|ext| ext == "toml")
        {
            catalog_paths.push(entry.into_path());
        }
    }
    catalog_paths.sort();

    let mut raw_cases = Vec::new();
    for catalog_path in catalog_paths {
        parse_catalog_cases(&catalog_path, &tests_root, config, &mut raw_cases)?;
    }

    let timing_weights = config
        .weights_path
        .as_deref()
        .map_or_default(cache::load_timing_weights);
    if !timing_weights.is_empty() {
        info!(
            "Loaded {} historical timing weights for duration-balanced sharding",
            timing_weights.len()
        );
    }

    let weights: Vec<u64> = raw_cases
        .iter()
        .map(|item| {
            timing_weights
                .get(&(item.id.clone(), item.java_version.clone()))
                .copied()
                .unwrap_or_else(|| estimated_case_weight_ms(item))
        })
        .collect();

    let selected_indices: Vec<usize> = match config.shard {
        Some((shard_idx, shard_total)) => cache::select_lpt_shard(&weights, shard_idx, shard_total),
        None => (0..raw_cases.len()).collect(),
    };

    let mut raw_slots: Vec<Option<RawCaseSpec>> = raw_cases.into_iter().map(Some).collect();
    let mut java_homes: HashMap<String, PathBuf> = HashMap::new();
    let mut selected = Vec::with_capacity(selected_indices.len());
    for idx in selected_indices {
        let Some(item) = raw_slots.get_mut(idx).and_then(Option::take) else {
            continue;
        };
        let java_home = if let Some(home) = java_homes.get(&item.java_version) {
            home.clone()
        } else {
            let home = java::home(&item.java_version)?;
            java_homes.insert(item.java_version.clone(), home.clone());
            home
        };
        let jdk_out = output_root.join(format!("java{}", item.java_version));
        let global_support_dir = jdk_out.join("_global_support");
        let suite_support_dir = item
            .has_suite_support
            .then(|| jdk_out.join(&item.suite).join("_support"));
        let class_dir = jdk_out.join(&item.fixture_rel);
        let ref_jdk_out = ref_output_root.join(format!("java{}", item.java_version));
        let ref_global_support_dir = ref_jdk_out.join("_global_support");
        let ref_suite_support_dir = item
            .has_suite_support
            .then(|| ref_jdk_out.join(&item.suite).join("_support"));
        let ref_class_dir = ref_jdk_out.join(&item.fixture_rel);
        selected.push(ConformanceCase {
            id: item.id,
            suite: item.suite,
            fixture_rel: item.fixture_rel,
            source_dir: item.source_dir,
            class_dir,
            global_support_dir,
            suite_support_dir,
            ref_class_dir,
            ref_global_support_dir,
            ref_suite_support_dir,
            java_version: item.java_version,
            java_release: item.java_release,
            java_home,
            cds_archive: None,
            cache_reference: item.cache_reference,
            javac_args: item.javac_args,
            jvm_args: item.jvm_args,
            main_module: item.main_module,
            system_properties: item.system_properties,
            argument_sets: item.argument_sets,
            oracle: item.oracle,
            isolated: item.isolated,
            contended: item.contended,
            headful: item.headful,
            skip_compile: item.skip_compile,
            match_engine: item.match_engine,
            native_libs: item.native_libs,
            tool: item.tool,
            tool_args: item.tool_args,
            tool_stdin: item.tool_stdin,
            pipeline: item.pipeline,
            stdin: item.stdin,
            expect_exit_code: item.expect_exit_code,
            stdout_contains: item.stdout_contains,
            stderr_contains: item.stderr_contains,
            stdout_excludes: item.stdout_excludes,
            expect_files: item.expect_files,
            timeout: item.timeout,
            xfails: item.xfails,
        });
    }

    Ok((selected, java_homes))
}

#[cfg(not(target_family = "wasm"))]
fn parse_pipeline_steps(case: &toml::Value, id: &str) -> Result<Vec<tools::PipelineStep>> {
    let Some(arr) = case.get("pipeline").and_then(toml::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut steps = Vec::with_capacity(arr.len());
    for (idx, entry) in arr.iter().enumerate() {
        let tool = entry
            .get("tool")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| InternalError(format!("{id}: pipeline[{idx}] missing tool")))?
            .to_string();
        let str_arr = |key: &str| -> Vec<String> {
            entry
                .get(key)
                .and_then(toml::Value::as_array)
                .map_or_default(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
        };
        let args = str_arr("args");
        let stdin = entry
            .get("stdin")
            .and_then(toml::Value::as_str)
            .map(str::to_string);
        let expect_exit_code = entry
            .get("expect_exit_code")
            .and_then(toml::Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let stdout_contains = str_arr("stdout_contains");
        let stderr_contains = str_arr("stderr_contains");
        let stdout_excludes = str_arr("stdout_excludes");
        let expect_files = str_arr("expect_files");
        let verify_with_openjdk = entry
            .get("verify_with_openjdk")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        let use_openjdk = entry
            .get("use_openjdk")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        steps.push(tools::PipelineStep {
            tool,
            args,
            stdin,
            expect_exit_code,
            stdout_contains,
            stderr_contains,
            stdout_excludes,
            expect_files,
            verify_with_openjdk,
            use_openjdk,
        });
    }
    Ok(steps)
}

#[cfg(not(target_family = "wasm"))]
fn estimated_case_weight_ms(item: &RawCaseSpec) -> u64 {
    let base: u64 = if item.isolated {
        4_000
    } else if item.tool.is_some() {
        1_500
    } else if item.contended {
        1_200
    } else {
        400
    };
    let sets = u64::try_from(item.argument_sets.len().max(1)).unwrap_or(1);
    base.saturating_mul(sets)
}

/// Ensures a valid CDS archive (`.rcds`) exists for each modular JDK in `java_homes` and
/// pre-warms `IMAGE_CACHE` + boot JPMS resolution once up front before parallel execution.
#[cfg(not(target_family = "wasm"))]
fn prepare_cds_archives(
    cds_dir: &Path,
    java_homes: &HashMap<String, PathBuf>,
) -> HashMap<String, PathBuf> {
    let mut archives = HashMap::new();
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    else {
        return archives;
    };
    let mut versions: Vec<(&String, &PathBuf)> = java_homes.iter().collect();
    versions.sort_by(|a, b| a.0.cmp(b.0));

    for (version, java_home) in versions {
        let jimage_path = java_home.join("lib").join("modules");
        if !jimage_path.is_file() {
            continue;
        }
        let archive_path = cds_dir.join(format!("java{version}.rcds"));
        let ready = runtime.block_on(async {
            if archive_path.is_file() {
                let gc = build_conformance_gc(&[]);
                if let Ok(cfg) = ConfigurationBuilder::new()
                    .java_home(java_home.clone())
                    .class_data_archive(archive_path.clone())
                    .share_mode(ShareMode::On)
                    .interpreted(true)
                    .garbage_collector(gc)
                    .build()
                    && VM::new(cfg).await.is_ok()
                {
                    info!(
                        "Preloaded CDS archive for Java {version} from {}",
                        archive_path.display()
                    );
                    return true;
                }
                warn!(
                    "Cached CDS archive for Java {version} is stale/invalid; regenerating {}",
                    archive_path.display()
                );
            }
            let tmp_path = cds_dir.join(format!("java{version}.{}.tmp.rcds", std::process::id()));
            let gc = build_conformance_gc(&[]);
            let Ok(cfg) = ConfigurationBuilder::new()
                .java_home(java_home.clone())
                .class_data_archive(tmp_path.clone())
                .share_mode(ShareMode::Dump)
                .interpreted(true)
                .garbage_collector(gc)
                .build()
            else {
                return false;
            };
            match VM::new(cfg).await {
                Ok(vm) => {
                    drop(vm);
                    if fs::rename(&tmp_path, &archive_path).is_err() && !archive_path.is_file() {
                        let _ = fs::remove_file(&tmp_path);
                        return false;
                    }
                    let _ = fs::remove_file(&tmp_path);
                    info!(
                        "Dumped CDS archive for Java {version} to {}",
                        archive_path.display()
                    );
                    true
                }
                Err(error) => {
                    let _ = fs::remove_file(&tmp_path);
                    warn!("Failed to dump CDS archive for Java {version}: {error}");
                    false
                }
            }
        });
        if ready {
            archives.insert(version.clone(), archive_path);
        }
    }
    runtime.shutdown_timeout(Duration::from_secs(5));
    archives
}

#[cfg(not(target_family = "wasm"))]
fn build_reference_context<'a>(
    workspace_dir: &'a Path,
    config: &HarnessConfig,
    java_homes: &HashMap<String, PathBuf>,
    cases: &[ConformanceCase],
) -> ReferenceContext<'a> {
    let ref_cache = cache::ReferenceCache::load(
        config.ref_cache_dir.clone(),
        config.ref_cache_updates.clone(),
        config.ref_cache_refresh,
    );
    let jdk_identities: HashMap<String, String> = java_homes
        .iter()
        .map(|(ver, home)| (ver.clone(), cache::read_jdk_identity(home, ver)))
        .collect();
    let tests_root = workspace_dir.join("tests/conformance");
    let global_support_hash = cache::hash_directory(&tests_root.join("support"));
    let mut suite_support_hashes = HashMap::new();
    for case in cases {
        if case.suite_support_dir.is_some() && !suite_support_hashes.contains_key(&case.suite) {
            let hash = cache::hash_directory(&tests_root.join(&case.suite).join("_support"));
            suite_support_hashes.insert(case.suite.clone(), hash);
        }
    }
    ReferenceContext {
        workspace_dir,
        cache: ref_cache,
        jdk_identities,
        global_support_hash,
        suite_support_hashes,
    }
}

#[cfg(not(target_family = "wasm"))]
fn parse_xfails(
    case: &toml::Value,
    sets: &BTreeMap<String, Vec<String>>,
    id: &str,
    is_tool: bool,
) -> Result<Vec<XfailRule>> {
    let Some(arr) = case.get("xfail").and_then(toml::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut rules = Vec::with_capacity(arr.len());
    for entry in arr {
        let java_val = entry
            .get("java")
            .ok_or_else(|| InternalError(format!("{id}: xfail missing java")))?;
        let java: BTreeSet<String> = expand_selector(java_val, sets, &[])?.into_iter().collect();
        let engine_val = entry
            .get("engine")
            .ok_or_else(|| InternalError(format!("{id}: xfail missing engine")))?;
        let raw_engines = expand_selector(engine_val, sets, &[])?;
        let mut engines = BTreeSet::new();
        for e in raw_engines {
            match e.as_str() {
                "int" => {
                    engines.insert(Engine::Int);
                }
                "jit" => {
                    engines.insert(Engine::Jit);
                }
                "cli" => {
                    engines.insert(Engine::Cli);
                }
                "all" => {
                    if is_tool {
                        engines.insert(Engine::Cli);
                    } else {
                        engines.insert(Engine::Int);
                        engines.insert(Engine::Jit);
                    }
                }
                other => {
                    return Err(InternalError(format!(
                        "{id}: unknown xfail engine '{other}'"
                    )));
                }
            }
        }
        let reason = entry
            .get("reason")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| InternalError(format!("{id}: xfail missing reason")))?
            .to_string();
        rules.push(XfailRule {
            java,
            engines,
            reason,
        });
    }
    Ok(rules)
}

#[cfg(not(target_family = "wasm"))]
fn latest_java_mtime(dir: &Path) -> Result<Option<SystemTime>> {
    let mut latest: Option<SystemTime> = None;
    for entry in walkdir::WalkDir::new(dir) {
        let entry = entry.map_err(|e| InternalError(e.to_string()))?;
        if !entry.file_type().is_dir()
            && entry
                .path()
                .extension()
                .is_some_and(|ext| matches!(ext.to_str(), Some("java" | "mf" | "c" | "h" | "spec")))
        {
            let mtime = entry
                .metadata()
                .map_err(|e| InternalError(e.to_string()))?
                .modified()?;
            latest = Some(match latest {
                Some(prev) => prev.max(mtime),
                None => mtime,
            });
        }
    }
    Ok(latest)
}

#[cfg(not(target_family = "wasm"))]
fn collect_java_sources(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut sources = Vec::new();
    for entry in walkdir::WalkDir::new(dir) {
        let entry = entry.map_err(|e| InternalError(e.to_string()))?;
        if !entry.file_type().is_dir() && entry.path().extension().is_some_and(|ext| ext == "java")
        {
            sources.push(entry.into_path());
        }
    }
    sources.sort();
    Ok(sources)
}

#[cfg(not(target_family = "wasm"))]
fn is_up_to_date(stamp_file: &Path, dep_mtimes: &[Option<SystemTime>]) -> bool {
    let Ok(meta) = fs::metadata(stamp_file) else {
        return false;
    };
    let Ok(stamp_mtime) = meta.modified() else {
        return false;
    };
    dep_mtimes
        .iter()
        .flatten()
        .all(|&src_mtime| stamp_mtime >= src_mtime)
}

#[cfg(not(target_family = "wasm"))]
fn write_stamp(stamp_file: &Path) -> Result<()> {
    fs::write(stamp_file, b"ok")?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn compile_global_support(
    tests_root: &Path,
    output_root: &Path,
    java_homes: &HashMap<String, PathBuf>,
    ristretto_javac: Option<&Path>,
) -> Result<HashMap<String, Option<SystemTime>>> {
    let global_support_src = tests_root.join("support");
    let mut global_stamps: HashMap<String, Option<SystemTime>> = HashMap::new();
    if !global_support_src.is_dir() {
        return Ok(global_stamps);
    }
    let global_support_mtime = latest_java_mtime(&global_support_src)?;
    let compiler_mtime = ristretto_javac
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    let sources = collect_java_sources(&global_support_src)?;
    for (version, home) in java_homes {
        let out_dir = output_root
            .join(format!("java{version}"))
            .join("_global_support");
        let stamp = out_dir.join(".compiled");
        if !sources.is_empty() && !is_up_to_date(&stamp, &[global_support_mtime, compiler_mtime]) {
            info!(
                "Compiling conformance support library for Java {version} ({})",
                if ristretto_javac.is_some() {
                    "ristretto_javac"
                } else {
                    "openjdk"
                }
            );
            java::compile_sources_with_compiler(
                ristretto_javac,
                version,
                home,
                &global_support_src,
                &out_dir,
                &sources,
                &[],
                &[],
                Some("8"),
                true,
                Duration::from_secs(120),
            )?;
            write_stamp(&stamp)?;
        }
        let stamp_mtime = fs::metadata(&stamp).ok().and_then(|m| m.modified().ok());
        global_stamps.insert(version.clone(), stamp_mtime);
    }
    Ok(global_stamps)
}

#[cfg(not(target_family = "wasm"))]
fn compile_suite_supports(
    tests_root: &Path,
    output_root: &Path,
    java_homes: &HashMap<String, PathBuf>,
    cases: &[ConformanceCase],
    global_stamps: &HashMap<String, Option<SystemTime>>,
    ristretto_javac: Option<&Path>,
) -> Result<HashMap<(String, String), Option<SystemTime>>> {
    let mut suite_support_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for case in cases {
        if case.suite_support_dir.is_some() {
            suite_support_pairs.insert((case.suite.clone(), case.java_version.clone()));
        }
    }
    let compiler_mtime = ristretto_javac
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    let mut suite_stamps: HashMap<(String, String), Option<SystemTime>> = HashMap::new();
    for (suite, version) in suite_support_pairs {
        let Some(home) = java_homes.get(&version) else {
            continue;
        };
        let src_dir = tests_root.join(&suite).join("_support");
        let out_dir = output_root
            .join(format!("java{version}"))
            .join(&suite)
            .join("_support");
        let global_out = output_root
            .join(format!("java{version}"))
            .join("_global_support");
        let src_mtime = latest_java_mtime(&src_dir)?;
        let global_mtime = global_stamps.get(&version).copied().flatten();
        let stamp = out_dir.join(".compiled");
        if !is_up_to_date(&stamp, &[src_mtime, global_mtime, compiler_mtime]) {
            let sources = collect_java_sources(&src_dir)?;
            if !sources.is_empty() {
                info!(
                    "Compiling {suite}/_support for Java {version} ({})",
                    if ristretto_javac.is_some() {
                        "ristretto_javac"
                    } else {
                        "openjdk"
                    }
                );
                let extra_cp = if global_out.is_dir() {
                    vec![global_out]
                } else {
                    Vec::new()
                };
                let use_java8 = version == "8";
                java::compile_sources_with_compiler(
                    ristretto_javac,
                    &version,
                    home,
                    &src_dir,
                    &out_dir,
                    &sources,
                    &extra_cp,
                    &[],
                    None,
                    use_java8,
                    Duration::from_secs(120),
                )?;
                write_stamp(&stamp)?;
            }
        }
        let stamp_mtime = fs::metadata(&stamp).ok().and_then(|m| m.modified().ok());
        suite_stamps.insert((suite, version), stamp_mtime);
    }
    Ok(suite_stamps)
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "single compilation pass supporting OpenJDK and self-hosting ristretto_javac"
)]
fn compile_support_and_cases(
    workspace_dir: &Path,
    output_root: &Path,
    java_homes: &HashMap<String, PathBuf>,
    cases: &[ConformanceCase],
    ristretto_javac: Option<&Path>,
    fail_fast: bool,
) -> Result<HashMap<(String, String), String>> {
    let tests_root = workspace_dir.join("tests/conformance");
    let global_stamps =
        compile_global_support(&tests_root, output_root, java_homes, ristretto_javac)?;
    let suite_stamps = compile_suite_supports(
        &tests_root,
        output_root,
        java_homes,
        cases,
        &global_stamps,
        ristretto_javac,
    )?;

    let compile_errors: Mutex<HashMap<(String, String), String>> = Mutex::new(HashMap::new());
    let use_ref_dirs = ristretto_javac.is_none();
    let compiler_mtime = ristretto_javac
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());

    cases.par_iter().try_for_each(|case| {
        if ristretto_javac.is_some() && case.tool.is_some() {
            return Ok(());
        }
        let class_dir = if use_ref_dirs {
            &case.ref_class_dir
        } else {
            &case.class_dir
        };
        let global_support_dir = if use_ref_dirs {
            &case.ref_global_support_dir
        } else {
            &case.global_support_dir
        };
        let suite_support_dir = if use_ref_dirs {
            &case.ref_suite_support_dir
        } else {
            &case.suite_support_dir
        };

        let src_mtime = latest_java_mtime(&case.source_dir)?;
        let global_mtime = global_stamps.get(&case.java_version).copied().flatten();
        let suite_mtime = suite_stamps
            .get(&(case.suite.clone(), case.java_version.clone()))
            .copied()
            .flatten();
        let stamp = class_dir.join(".compiled");
        if is_up_to_date(
            &stamp,
            &[src_mtime, global_mtime, suite_mtime, compiler_mtime],
        ) {
            trace!(
                "Skipping up-to-date compilation for {}",
                case.display_name()
            );
            return Ok(());
        }
        let mut extra_cp = Vec::new();
        if global_support_dir.is_dir() {
            extra_cp.push(global_support_dir.clone());
        }
        if let Some(suite_cp) = suite_support_dir
            && suite_cp.is_dir()
        {
            extra_cp.push(suite_cp.clone());
        }
        let java8_bytecode = case.java_release.is_none() && case.java_version == "8";
        let module_src_dir = case.source_dir.join("modules");
        let compile_result: Result<()> = (|| {
            if case.skip_compile {
                fs::create_dir_all(class_dir)?;
            } else if case.main_module.is_some() || (case.tool.is_some() && module_src_dir.is_dir())
            {
                let module_out_dir = class_dir.join("modules");
                let sources = collect_java_sources(&module_src_dir)?;
                if !sources.is_empty() {
                    let output = java::compile_modules_with_compiler(
                        ristretto_javac,
                        &case.java_version,
                        &case.java_home,
                        &case.source_dir,
                        &module_src_dir,
                        &module_out_dir,
                        &sources,
                        &case.javac_args,
                        case.java_release.as_deref(),
                        Duration::from_secs(120),
                    )?;
                    trace!("Compiled {}: {}", case.display_name(), output.stdout);
                }
            } else {
                let sources = collect_java_sources(&case.source_dir)?;
                if sources.is_empty() {
                    fs::create_dir_all(class_dir)?;
                } else {
                    let output = java::compile_sources_with_compiler(
                        ristretto_javac,
                        &case.java_version,
                        &case.java_home,
                        &case.source_dir,
                        class_dir,
                        &sources,
                        &extra_cp,
                        &case.javac_args,
                        case.java_release.as_deref(),
                        java8_bytecode,
                        Duration::from_secs(120),
                    )?;
                    trace!("Compiled {}: {}", case.display_name(), output.stdout);
                }
            }
            for native_src in &case.native_libs {
                let src_path = case.source_dir.join(native_src);
                native::compile_native_lib(
                    &case.java_home,
                    &src_path,
                    class_dir,
                    Duration::from_secs(120),
                )?;
            }
            prepare_case_artifacts(case, class_dir)?;
            write_stamp(&stamp)?;
            Ok(())
        })();

        if let Err(err) = compile_result {
            if fail_fast {
                return Err(err);
            }
            let _ = fs::remove_file(&stamp);
            compile_errors.lock().expect("compile_errors lock").insert(
                (case.id.clone(), case.java_version.clone()),
                err.to_string(),
            );
        }
        Ok(())
    })?;
    Ok(compile_errors.into_inner().expect("compile_errors lock"))
}

#[cfg(not(target_family = "wasm"))]
fn prepare_case_artifacts(case: &ConformanceCase, class_dir: &Path) -> Result<()> {
    let agent_manifest = case.source_dir.join("agent_manifest.mf");
    if agent_manifest.is_file() {
        let tmp_jar = class_dir.with_extension("agent.tmp.jar");
        let dest_jar = class_dir.join("agent.jar");
        let _ = fs::remove_file(&dest_jar);
        let _ = fs::remove_file(&tmp_jar);
        let mut jar_cmd = java::command(&case.java_home, "jar");
        jar_cmd
            .arg("cfm")
            .arg(&tmp_jar)
            .arg(&agent_manifest)
            .arg("-C")
            .arg(class_dir)
            .arg(".");
        let jar_out = process::run(&mut jar_cmd, Duration::from_secs(60))?;
        jar_out.require_success()?;
        fs::rename(&tmp_jar, &dest_jar)?;
    }

    let keystore_spec = case.source_dir.join("keystore.spec");
    if keystore_spec.is_file() {
        let dest_ks = class_dir.join("test.jks");
        let _ = fs::remove_file(&dest_ks);
        let mut keytool_cmd = java::command(&case.java_home, "keytool");
        keytool_cmd
            .args([
                "-genkeypair",
                "-alias",
                "testkey",
                "-keyalg",
                "EC",
                "-keysize",
                "256",
                "-dname",
                "CN=Ristretto Test, O=Ristretto, C=US",
                "-validity",
                "365",
                "-storetype",
                "JKS",
                "-storepass",
                "changeit",
                "-keypass",
                "changeit",
                "-keystore",
            ])
            .arg(&dest_ks);
        let kt_out = process::run(&mut keytool_cmd, Duration::from_secs(60))?;
        kt_out.require_success()?;

        let signed_jar_spec = case.source_dir.join("signed_jar.spec");
        if signed_jar_spec.is_file() {
            let agent_jar = class_dir.join("agent.jar");
            let tmp_signed = class_dir.with_extension("signed.tmp.jar");
            let dest_signed = class_dir.join("signed.jar");
            let _ = fs::remove_file(&dest_signed);
            let _ = fs::remove_file(&tmp_signed);
            let mut js_cmd = java::command(&case.java_home, "jarsigner");
            js_cmd
                .arg("-keystore")
                .arg(&dest_ks)
                .args([
                    "-storetype",
                    "JKS",
                    "-storepass",
                    "changeit",
                    "-keypass",
                    "changeit",
                    "-signedjar",
                ])
                .arg(&tmp_signed)
                .arg(&agent_jar)
                .arg("testkey");
            let js_out = process::run(&mut js_cmd, Duration::from_secs(60))?;
            js_out.require_success()?;
            fs::rename(&tmp_signed, &dest_signed)?;
        }
    }

    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "single conformance dispatch handling tool, headful skip, and VM engines"
)]
fn run_conformance_case(
    workspace_dir: &Path,
    case: &ConformanceCase,
    engines: &[Engine],
    javac_mode: CompilerMode,
    compile_error: Option<&str>,
    ref_ctx: &ReferenceContext<'_>,
    passed: &AtomicUsize,
    xfailed: &AtomicUsize,
    skipped: &AtomicUsize,
    records: &Mutex<Vec<ResultRecord>>,
    failures: &Mutex<Vec<ResultRecord>>,
) {
    let name = case.display_name();
    trace!("Running conformance {name}");

    if let Some(tool) = &case.tool {
        if !engines.contains(&Engine::Cli) || javac_mode == CompilerMode::Ristretto {
            return;
        }
        let start = Instant::now();
        let oracle_str = match case.oracle {
            OracleMode::Differential => "differential",
            OracleMode::Spec => "spec",
            OracleMode::ExitCode => "exit_code",
        };
        let run_result = tools::execute_tool_case(&tools::ToolExecution {
            workspace_dir,
            tool,
            java_home: &case.java_home,
            java_version: &case.java_version,
            source_dir: &case.source_dir,
            class_dir: &case.ref_class_dir,
            tool_args: &case.tool_args,
            tool_stdin: case.tool_stdin.as_deref(),
            pipeline: &case.pipeline,
            oracle: oracle_str,
            expect_exit_code: case.expect_exit_code,
            stdout_contains: &case.stdout_contains,
            stderr_contains: &case.stderr_contains,
            stdout_excludes: &case.stdout_excludes,
            expect_files: &case.expect_files,
            timeout: case.timeout,
        });
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        record_outcome(
            case,
            Engine::Cli,
            run_result,
            duration_ms,
            passed,
            xfailed,
            records,
            failures,
        );
        return;
    }

    let vm_engines: Vec<Engine> = engines
        .iter()
        .copied()
        .filter(|e| !matches!(e, Engine::Cli))
        .collect();
    if vm_engines.is_empty() {
        return;
    }

    if let Some(err) = compile_error {
        let msg = format!("[ristretto_javac compile failed] {err}");
        for &engine in &vm_engines {
            record_outcome(
                case,
                engine,
                Err(msg.clone()),
                0,
                passed,
                xfailed,
                records,
                failures,
            );
        }
        return;
    }

    if case.headful && !display::has_graphical_display(&case.java_home) {
        let mut rec_guard = records.lock().expect("records lock");
        for &engine in &vm_engines {
            skipped.fetch_add(1, Ordering::Relaxed);
            warn!(
                "SKIP ({}) {name}: no graphical display available",
                engine.as_str()
            );
            rec_guard.push(ResultRecord {
                id: case.id.clone(),
                suite: case.suite.clone(),
                fixture: case.fixture_rel.clone(),
                java: case.java_version.clone(),
                engine: engine.as_str().to_string(),
                outcome: Outcome::Skip,
                duration_ms: 0,
                diagnostic: Some("no graphical display available".to_string()),
            });
        }
        return;
    }

    let shared_reference = if case.oracle == OracleMode::Spec || case.match_engine {
        Ok(None)
    } else {
        obtain_reference(case, None, true, Some(ref_ctx)).map(Some)
    };

    let shared_reference = match shared_reference {
        Ok(r) => r,
        Err(err) => {
            let msg = format!("Reference OpenJDK execution failed: {err:?}");
            error!("{name}: {msg}");
            let mut rec_guard = records.lock().expect("records lock");
            let mut fail_guard = failures.lock().expect("failures lock");
            for &engine in &vm_engines {
                let rec = ResultRecord {
                    id: case.id.clone(),
                    suite: case.suite.clone(),
                    fixture: case.fixture_rel.clone(),
                    java: case.java_version.clone(),
                    engine: engine.as_str().to_string(),
                    outcome: Outcome::Fail,
                    duration_ms: 0,
                    diagnostic: Some(msg.clone()),
                };
                rec_guard.push(rec.clone());
                fail_guard.push(rec);
            }
            return;
        }
    };

    // In self-hosting `CONFORMANCE_JAVAC=ristretto` mode, verify that the .class files emitted by
    // `ristretto_javac` also execute cleanly on reference OpenJDK and match the OpenJDK-compiled
    // oracle before exercising Ristretto VM engines. `OracleMode::Spec` cases intentionally test
    // VM-specific contracts rather than OpenJDK parity and are verified on Ristretto directly.
    if javac_mode == CompilerMode::Ristretto
        && !case.match_engine
        && case.oracle != OracleMode::Spec
    {
        let openjdk_check =
            verify_ristretto_classes_on_openjdk(case, None, shared_reference.as_ref());
        if let Err(err) = openjdk_check {
            for &engine in &vm_engines {
                record_outcome(
                    case,
                    engine,
                    Err(err.clone()),
                    0,
                    passed,
                    xfailed,
                    records,
                    failures,
                );
            }
            return;
        }
    }

    for &engine in &vm_engines {
        let start = Instant::now();
        let engine_reference = if case.match_engine && case.oracle != OracleMode::Spec {
            match obtain_reference(case, Some(engine), true, None) {
                Ok(r) => Some(r),
                Err(err) => {
                    let msg = format!(
                        "Reference OpenJDK execution failed for engine {}: {err:?}",
                        engine.as_str()
                    );
                    error!("{name}: {msg}");
                    let duration_ms =
                        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    record_outcome(
                        case,
                        engine,
                        Err(msg),
                        duration_ms,
                        passed,
                        xfailed,
                        records,
                        failures,
                    );
                    continue;
                }
            }
        } else {
            None
        };
        let reference = engine_reference.as_ref().or(shared_reference.as_ref());
        if javac_mode == CompilerMode::Ristretto
            && case.match_engine
            && case.oracle != OracleMode::Spec
            && let Err(err) = verify_ristretto_classes_on_openjdk(case, Some(engine), reference)
        {
            let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            record_outcome(
                case,
                engine,
                Err(err),
                duration_ms,
                passed,
                xfailed,
                records,
                failures,
            );
            continue;
        }
        let run_result = execute_ristretto(case, engine, reference);
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        record_outcome(
            case,
            engine,
            run_result,
            duration_ms,
            passed,
            xfailed,
            records,
            failures,
        );
    }
}

#[cfg(not(target_family = "wasm"))]
fn verify_ristretto_classes_on_openjdk(
    case: &ConformanceCase,
    engine: Option<Engine>,
    reference: Option<&ReferenceOutcome>,
) -> std::result::Result<(), String> {
    let actual = obtain_reference(case, engine, false, None)
        .map_err(|err| format!("[ristretto_javac -> OpenJDK execution failed] {err:?}"))?;
    match case.oracle {
        OracleMode::Spec => {}
        OracleMode::Differential => {
            let Some(reference) = reference else {
                return Err("missing OpenJDK reference outcome".to_string());
            };
            for (args, (expected, got)) in case
                .argument_sets
                .iter()
                .zip(reference.runs.iter().zip(&actual.runs))
            {
                if got.exit_code != Some(0) {
                    return Err(format!(
                        "[ristretto_javac -> OpenJDK non-zero exit] {:?} for args {args:?}\nstdout: {}\nstderr: {}",
                        got.exit_code, got.stdout, got.stderr
                    ));
                }
                if expected.stdout != got.stdout {
                    return Err(format!(
                        "[ristretto_javac -> OpenJDK output mismatch] args {args:?}: expected {:?}, actual {:?}",
                        expected.stdout, got.stdout
                    ));
                }
            }
        }
        OracleMode::ExitCode => {
            let Some(reference) = reference else {
                return Err("missing OpenJDK reference outcome".to_string());
            };
            for (args, (expected, got)) in case
                .argument_sets
                .iter()
                .zip(reference.runs.iter().zip(&actual.runs))
            {
                if expected.exit_code != got.exit_code {
                    return Err(format!(
                        "[ristretto_javac -> OpenJDK exit mismatch] args {args:?}: expected {:?}, actual {:?}\nexpected stderr: {}\nactual stderr: {}",
                        expected.exit_code, got.exit_code, expected.stderr, got.stderr
                    ));
                }
                if expected.stdout != got.stdout {
                    return Err(format!(
                        "[ristretto_javac -> OpenJDK stdout mismatch] args {args:?}: expected {:?}, actual {:?}",
                        expected.stdout, got.stdout
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_arguments,
    reason = "outcome recording counters and shared result lists"
)]
fn record_outcome(
    case: &ConformanceCase,
    engine: Engine,
    run_result: std::result::Result<(), String>,
    duration_ms: u64,
    passed: &AtomicUsize,
    xfailed: &AtomicUsize,
    records: &Mutex<Vec<ResultRecord>>,
    failures: &Mutex<Vec<ResultRecord>>,
) {
    let name = case.display_name();
    let xfail_reason = case.xfail_reason(engine);
    let (outcome, diagnostic) = match (run_result, xfail_reason) {
        (Ok(()), None) => {
            passed.fetch_add(1, Ordering::Relaxed);
            info!("Passed ({}) {name} in {duration_ms}ms", engine.as_str());
            (Outcome::Pass, None)
        }
        (Ok(()), Some(reason)) => {
            let msg =
                format!("Unexpected pass (XPASS) — remove stale xfail (reason was: {reason})");
            error!("XPASS ({}) {name}: {msg}", engine.as_str());
            (Outcome::Xpass, Some(msg))
        }
        (Err(err), Some(reason)) => {
            xfailed.fetch_add(1, Ordering::Relaxed);
            warn!("XFAIL ({}) {name} ({reason}): {err}", engine.as_str());
            (Outcome::Xfail, Some(format!("xfail ({reason}): {err}")))
        }
        (Err(err), None) => {
            error!("Failed ({}) {name}: {err}", engine.as_str());
            (Outcome::Fail, Some(err))
        }
    };

    let record = ResultRecord {
        id: case.id.clone(),
        suite: case.suite.clone(),
        fixture: case.fixture_rel.clone(),
        java: case.java_version.clone(),
        engine: engine.as_str().to_string(),
        outcome,
        duration_ms,
        diagnostic,
    };
    records.lock().expect("records lock").push(record.clone());
    if matches!(outcome, Outcome::Fail | Outcome::Xpass) {
        failures.lock().expect("failures lock").push(record);
    }
}

#[cfg(not(target_family = "wasm"))]
fn case_classpaths_for(case: &ConformanceCase, use_ref_dirs: bool) -> Vec<PathBuf> {
    let (class_dir, suite_support_dir, global_support_dir) = if use_ref_dirs {
        (
            &case.ref_class_dir,
            &case.ref_suite_support_dir,
            &case.ref_global_support_dir,
        )
    } else {
        (
            &case.class_dir,
            &case.suite_support_dir,
            &case.global_support_dir,
        )
    };
    let mut cps = vec![class_dir.clone()];
    if let Some(suite_cp) = suite_support_dir
        && suite_cp.is_dir()
    {
        cps.push(suite_cp.clone());
    }
    if global_support_dir.is_dir() {
        cps.push(global_support_dir.clone());
    }
    cps
}

#[cfg(not(target_family = "wasm"))]
fn case_classpaths(case: &ConformanceCase) -> Vec<PathBuf> {
    case_classpaths_for(case, false)
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "conformance TOML template placeholder token substituted before JVM invocation"
)]
fn expand_case_jvm_args_for(case: &ConformanceCase, class_dir: &Path) -> Vec<String> {
    let class_dir = class_dir.to_string_lossy();
    case.jvm_args
        .iter()
        .map(|arg| arg.replace("{class_dir}", &class_dir))
        .collect()
}

#[cfg(not(target_family = "wasm"))]
fn expand_case_jvm_args(case: &ConformanceCase) -> Vec<String> {
    expand_case_jvm_args_for(case, &case.class_dir)
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "conformance TOML template placeholder token substituted before JVM invocation"
)]
fn expand_case_system_properties_for(
    case: &ConformanceCase,
    class_dir: &Path,
) -> Vec<(String, String)> {
    let class_dir = class_dir.to_string_lossy();
    let mut props: Vec<(String, String)> = case
        .system_properties
        .iter()
        .map(|(k, v)| (k.clone(), v.replace("{class_dir}", &class_dir)))
        .collect();
    if !case.native_libs.is_empty() && !props.iter().any(|(k, _)| k == "java.library.path") {
        props.push(("java.library.path".to_string(), class_dir.into_owned()));
    }
    props
}

#[cfg(not(target_family = "wasm"))]
fn expand_case_system_properties(case: &ConformanceCase) -> Vec<(String, String)> {
    expand_case_system_properties_for(case, &case.class_dir)
}

#[cfg(not(target_family = "wasm"))]
fn reference_cache_key_for_case(
    case: &ConformanceCase,
    ref_ctx: &ReferenceContext<'_>,
) -> Option<String> {
    if !ref_ctx.cache.is_enabled()
        || case.cache_reference == Some(false)
        || case.isolated
        || case.headful
        || !case.native_libs.is_empty()
        || case.tool.is_some()
        || !cache::is_source_dir_deterministic(&case.source_dir)
    {
        return None;
    }
    let oracle_str = match case.oracle {
        OracleMode::Differential => "differential",
        OracleMode::Spec => "spec",
        OracleMode::ExitCode => "exit_code",
    };
    let jdk_identity = ref_ctx
        .jdk_identities
        .get(&case.java_version)
        .map_or(case.java_version.as_str(), String::as_str);
    let suite_support_hash = ref_ctx
        .suite_support_hashes
        .get(&case.suite)
        .map_or("", String::as_str);
    Some(cache::compute_reference_cache_key(
        jdk_identity,
        &cache::FixtureHashInput {
            id: &case.id,
            suite: &case.suite,
            java_version: &case.java_version,
            java_release: case.java_release.as_deref(),
            oracle: oracle_str,
            main_module: case.main_module.as_deref(),
            javac_args: &case.javac_args,
            jvm_args: &case.jvm_args,
            system_properties: &case.system_properties,
            argument_sets: &case.argument_sets,
            stdin: case.stdin.as_deref(),
            source_dir: &case.source_dir,
            global_support_hash: &ref_ctx.global_support_hash,
            suite_support_hash,
        },
    ))
}

#[cfg(not(target_family = "wasm"))]
fn build_reference_java_args(
    case: &ConformanceCase,
    engine: Option<Engine>,
    use_ref_dirs: bool,
    class_dir: &Path,
) -> Result<Vec<String>> {
    let cps = case_classpaths_for(case, use_ref_dirs);
    let cp_str = std::env::join_paths(&cps).map_err(|e| InternalError(e.to_string()))?;
    let mut base_args = vec![
        // Before JDK 18 redirected streams use the default charset on Windows.
        "-Dfile.encoding=UTF-8".to_string(),
        "-Dstdout.encoding=UTF-8".to_string(),
        "-Dstderr.encoding=UTF-8".to_string(),
    ];
    if engine == Some(Engine::Int) {
        base_args.push("-Xint".to_string());
    }
    if case.java_version == "8" {
        // HotSpot 8 can print code-cache diagnostics on stdout alongside the fixture output.
        base_args.push("-XX:+DisplayVMOutputToStderr".to_string());
    }
    base_args.extend(expand_case_jvm_args_for(case, class_dir));
    base_args.extend(
        expand_case_system_properties_for(case, class_dir)
            .into_iter()
            .map(|(k, v)| format!("-D{k}={v}")),
    );
    if let Some(main_module) = &case.main_module {
        let module_out_dir = class_dir.join("modules");
        base_args.push("--module-path".to_string());
        base_args.push(module_out_dir.to_string_lossy().into_owned());
        base_args.push("-m".to_string());
        base_args.push(main_module.clone());
    } else {
        base_args.push("-cp".to_string());
        base_args.push(cp_str.to_string_lossy().into_owned());
        base_args.push(TEST_CLASS_NAME.to_string());
    }
    Ok(base_args)
}

#[cfg(not(target_family = "wasm"))]
fn obtain_reference(
    case: &ConformanceCase,
    engine: Option<Engine>,
    use_ref_dirs: bool,
    ref_ctx: Option<&ReferenceContext<'_>>,
) -> Result<ReferenceOutcome> {
    let start = Instant::now();
    let cache_key = if use_ref_dirs && engine.is_none() {
        ref_ctx.and_then(|ctx| {
            let key = reference_cache_key_for_case(case, ctx);
            if key.is_none() && ctx.cache.is_enabled() {
                ctx.cache.record_bypass();
            }
            key
        })
    } else {
        None
    };
    if let (Some(ctx), Some(key)) = (ref_ctx, &cache_key)
        && let Some(cached_runs) = ctx.cache.get(key)
    {
        let runs = cached_runs
            .into_iter()
            .map(|r| ReferenceRun {
                exit_code: r.exit_code,
                stdout: r.stdout,
                stderr: r.stderr,
            })
            .collect();
        return Ok(ReferenceOutcome {
            duration: start.elapsed(),
            runs,
        });
    }

    let class_dir = if use_ref_dirs {
        &case.ref_class_dir
    } else {
        &case.class_dir
    };
    let base_args = build_reference_java_args(case, engine, use_ref_dirs, class_dir)?;

    let mut runs = Vec::with_capacity(case.argument_sets.len());
    for main_args in &case.argument_sets {
        let mut cmd = java::command(&case.java_home, "java");
        cmd.args(&base_args)
            .args(main_args)
            .current_dir(&case.source_dir);
        let output = process::run_with_stdin(
            &mut cmd,
            case.stdin.as_deref().map(str::as_bytes),
            case.timeout,
        )?;
        if case.oracle == OracleMode::Differential {
            output.require_success()?;
        } else if output.timed_out {
            return Err(InternalError(format!(
                "Reference OpenJDK timed out for {}",
                case.display_name()
            )));
        }
        runs.push(ReferenceRun {
            exit_code: output.exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        });
    }

    if let (Some(ref_ctx), Some(key)) = (ref_ctx, cache_key) {
        let cacheable: Vec<cache::CachedReferenceRun> = runs
            .iter()
            .map(|r| cache::CachedReferenceRun {
                exit_code: r.exit_code,
                stdout: r.stdout.clone(),
                stderr: r.stderr.clone(),
            })
            .collect();
        let machine_paths = [
            ref_ctx.workspace_dir,
            case.source_dir.as_path(),
            class_dir.as_path(),
            case.java_home.as_path(),
        ];
        if cache::output_contains_machine_path(&cacheable, &machine_paths) {
            ref_ctx.cache.record_bypass();
        } else {
            ref_ctx.cache.insert(key, cacheable);
        }
    }

    Ok(ReferenceOutcome {
        duration: start.elapsed(),
        runs,
    })
}

#[cfg(not(target_family = "wasm"))]
fn execute_ristretto(
    case: &ConformanceCase,
    engine: Engine,
    reference: Option<&ReferenceOutcome>,
) -> std::result::Result<(), String> {
    let worker_threads = if case.contended { 2 } else { 1 };
    let actual_runs = if case.isolated {
        run_isolated(case, engine, worker_threads)?
    } else {
        run_in_process(case, engine, worker_threads)?
    };

    match case.oracle {
        OracleMode::Spec => {
            for (args, run) in case.argument_sets.iter().zip(&actual_runs) {
                if run.exit_code != Some(0) {
                    return Err(format!(
                        "spec oracle failed (exit {:?}) for args {args:?}\nstdout: {}\nstderr: {}",
                        run.exit_code, run.stdout, run.stderr
                    ));
                }
            }
        }
        OracleMode::Differential => {
            let Some(reference) = reference else {
                return Err("missing reference output for differential oracle".to_string());
            };
            for (args, (expected, actual)) in case
                .argument_sets
                .iter()
                .zip(reference.runs.iter().zip(&actual_runs))
            {
                if actual.exit_code != Some(0) {
                    return Err(format!(
                        "non-zero exit {:?} for args {args:?}\nstdout: {}\nstderr: {}",
                        actual.exit_code, actual.stdout, actual.stderr
                    ));
                }
                if expected.stdout != actual.stdout {
                    return Err(format!(
                        "output mismatch for args {args:?}: expected {:?}, actual {:?}",
                        expected.stdout, actual.stdout
                    ));
                }
            }
            let _ = reference.duration;
        }
        OracleMode::ExitCode => {
            let Some(reference) = reference else {
                return Err("missing reference output for exit_code oracle".to_string());
            };
            for (args, (expected, actual)) in case
                .argument_sets
                .iter()
                .zip(reference.runs.iter().zip(&actual_runs))
            {
                if expected.exit_code != actual.exit_code {
                    return Err(format!(
                        "exit code mismatch for args {args:?}: expected {:?}, actual {:?}\nexpected stderr: {}\nactual stderr: {}",
                        expected.exit_code, actual.exit_code, expected.stderr, actual.stderr
                    ));
                }
                if expected.stdout != actual.stdout {
                    return Err(format!(
                        "stdout mismatch for args {args:?}: expected {:?}, actual {:?}",
                        expected.stdout, actual.stdout
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn run_isolated(
    case: &ConformanceCase,
    engine: Engine,
    worker_threads: usize,
) -> std::result::Result<Vec<ReferenceRun>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let class_paths = case_classpaths(case);
    let mut runs = Vec::with_capacity(case.argument_sets.len());
    for args in &case.argument_sets {
        let req = IsolatedRequest {
            class_paths: class_paths.clone(),
            module_path: case
                .main_module
                .as_ref()
                .map(|_| case.class_dir.join("modules")),
            main_module: case.main_module.clone(),
            source_dir: case.source_dir.clone(),
            java_home: case.java_home.clone(),
            java_version: case.java_version.clone(),
            cds_archive: case.cds_archive.clone(),
            jvm_args: expand_case_jvm_args(case),
            system_properties: expand_case_system_properties(case),
            arguments: args.clone(),
            headful: case.headful,
            interpreted: engine.is_interpreted(),
            worker_threads,
        };
        runs.push(run_isolated_request(
            &exe,
            &req,
            case.stdin.as_deref().map(str::as_bytes),
            case.timeout,
        )?);
    }
    Ok(runs)
}

#[cfg(not(target_family = "wasm"))]
fn run_isolated_request(
    exe: &Path,
    request: &IsolatedRequest,
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> std::result::Result<ReferenceRun, String> {
    // libtest writes progress notices to its stdout. Give Java its own stream before
    // starting the VM so it also captures shutdown hooks and nonzero process exits.
    let stdout_file = tempfile::NamedTempFile::new()
        .map_err(|error| error.to_string())?
        .into_temp_path();
    let payload = serde_json::to_string(request).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.args([
        "--exact",
        "conformance_isolated_worker",
        "--ignored",
        "--nocapture",
    ])
    .env(ISOLATED_ENV_KEY, payload)
    .env(
        ISOLATED_STDOUT_KEY,
        stdout_file
            .canonicalize()
            .map_err(|error| error.to_string())?,
    )
    .current_dir(&request.source_dir);
    let output = process::run_with_stdin(&mut cmd, stdin, timeout).map_err(|e| format!("{e:?}"))?;
    let bytes = fs::read(&stdout_file).map_err(|error| error.to_string())?;
    let stdout = String::from_utf8_lossy(&bytes).into_owned();
    if output.timed_out {
        return Err(format!(
            "isolated test timed out after {}s\nstdout: {}\nstderr: {}",
            timeout.as_secs(),
            stdout,
            output.stderr
        ));
    }
    Ok(ReferenceRun {
        exit_code: output.exit_code,
        stdout,
        stderr: output.stderr,
    })
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn isolated_java_output_survives_nonzero_exit_and_libtest_progress() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("Test.java");
    fs::write(
        &source,
        r#"public class Test {
        public static void main(String[] args) {
            System.out.print(args[0]);
            System.err.print("diagnostic");
            System.exit(7);
        }
    }"#,
    )?;
    let version = "25";
    let jdk = java::home(version)?;
    let timeout = Duration::from_secs(60);
    java::compile(&jdk, dir.path(), dir.path(), None, false, timeout)?;
    let message = "test conformance_isolated_worker has been running for over 60 seconds\r\n\r\ntest conformance_isolated_worker ... ok\nno trailing newline";
    let request = IsolatedRequest {
        class_paths: vec![dir.path().to_path_buf()],
        module_path: None,
        main_module: None,
        source_dir: dir.path().to_path_buf(),
        java_home: jdk,
        java_version: version.into(),
        cds_archive: None,
        jvm_args: vec![],
        system_properties: vec![],
        arguments: vec![message.into()],
        headful: false,
        interpreted: true,
        worker_threads: 1,
    };
    let output = run_isolated_request(&std::env::current_exe()?, &request, None, timeout)
        .map_err(InternalError)?;
    assert_eq!(output.exit_code, Some(7));
    assert_eq!(output.stdout, message);
    assert!(output.stderr.contains("diagnostic"), "{}", output.stderr);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn run_in_process(
    case: &ConformanceCase,
    engine: Engine,
    worker_threads: usize,
) -> std::result::Result<Vec<ReferenceRun>, String> {
    let display_name = case.display_name();
    let case = case.clone();
    let timeout = case.timeout;
    let arg_count = u32::try_from(case.argument_sets.len().max(1)).unwrap_or(u32::MAX);
    let outer_timeout = timeout
        .saturating_mul(arg_count)
        .saturating_add(Duration::from_secs(30));
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::Builder::new()
        .stack_size(TEST_THREAD_STACK_SIZE)
        .spawn(move || {
            let outcome = std::panic::catch_unwind(|| {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(worker_threads)
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                let result = runtime.block_on(async {
                    let mut runs = Vec::with_capacity(case.argument_sets.len());
                    for args in &case.argument_sets {
                        let stdout = Arc::new(sync::Mutex::new(Vec::new()));
                        let stderr = Arc::new(sync::Mutex::new(Vec::new()));
                        let inv = run_vm_invocation(
                            &case,
                            args,
                            engine.is_interpreted(),
                            stdout.clone(),
                            stderr.clone(),
                        );
                        if let Ok(res) = tokio::time::timeout(timeout, inv).await {
                            runs.push(res?);
                        } else {
                            let out = String::from_utf8_lossy(&stdout.lock().await).into_owned();
                            let err = String::from_utf8_lossy(&stderr.lock().await).into_owned();
                            return Err(format!(
                                "Test timed out after {}s (args: {args:?})\nstdout: {out}\nstderr: {err}",
                                timeout.as_secs()
                            ));
                        }
                    }
                    Ok(runs)
                });
                // Bound runtime shutdown so daemon threads blocked in `spawn_blocking`
                // cannot stall `Runtime::drop` indefinitely after main returns or times out.
                runtime.shutdown_timeout(Duration::from_secs(5));
                result
            });
            let _ = tx.send(outcome);
        })
        .expect("spawn conformance thread");

    match rx.recv_timeout(outer_timeout) {
        Ok(join_res) => {
            let _ = handle.join();
            match join_res {
                Ok(res) => res,
                Err(panic_payload) => Err(format!("panic: {panic_payload:?}")),
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "Test thread timed out after {}s ({display_name}, {})",
            outer_timeout.as_secs(),
            engine.as_str()
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => match handle.join() {
            Ok(()) => Err(format!(
                "Test thread exited without reporting a result ({display_name}, {})",
                engine.as_str()
            )),
            Err(panic_payload) => Err(format!("panic: {panic_payload:?}")),
        },
    }
}

#[cfg(not(target_family = "wasm"))]
async fn run_vm_invocation(
    case: &ConformanceCase,
    arguments: &[String],
    interpreted: bool,
    stdout: Arc<sync::Mutex<Vec<u8>>>,
    stderr: Arc<sync::Mutex<Vec<u8>>>,
) -> std::result::Result<ReferenceRun, String> {
    let cps = case_classpaths(case);
    let cp_refs: Vec<&Path> = cps.iter().map(PathBuf::as_path).collect();
    let class_path = ClassPath::from(&cp_refs);

    let expanded_jvm_args = expand_case_jvm_args(case);
    let gc = build_conformance_gc(&expanded_jvm_args);
    let user_dir = strip_verbatim(&case.source_dir);

    let mut builder = ConfigurationBuilder::new()
        .class_path(class_path)
        .java_home(case.java_home.clone())
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .garbage_collector(gc)
        .add_system_property("user.dir", user_dir)
        .interpreted(interpreted);
    if let Some(cds_archive) = &case.cds_archive {
        builder = builder
            .class_data_archive(cds_archive.clone())
            .share_mode(ShareMode::Auto);
    }
    builder = if let Some(data) = &case.stdin {
        builder.stdin(Arc::new(sync::Mutex::new(std::io::Cursor::new(
            data.as_bytes().to_vec(),
        ))))
    } else {
        builder.stdin(Arc::new(sync::Mutex::new(std::io::empty())))
    };
    if let Some(main_module) = &case.main_module {
        builder = builder
            .add_module_path(case.class_dir.join("modules"))
            .main_module(MainModule::parse(main_module));
    } else {
        builder = builder.main_class(TEST_CLASS_NAME);
    }
    let expanded_props = expand_case_system_properties(case);
    builder = apply_jvm_args(builder, &expanded_jvm_args, &expanded_props);
    if !interpreted {
        builder = builder.batch_compilation(false);
    }
    for (k, v) in &expanded_props {
        builder = builder.add_system_property(k, v);
    }
    let configuration = builder.build().map_err(|e| format!("{e:?}"))?;
    let vm = VM::new(configuration).await.map_err(|e| format!("{e:?}"))?;

    let mut exit_code: Option<i32> = Some(0);
    let mut err_text: Option<String> = None;
    match vm.invoke_main(arguments).await {
        Ok(_) | Err(ristretto_vm::Error::Exit(0)) => {}
        Err(ristretto_vm::Error::Exit(code)) => {
            exit_code = Some(code);
        }
        Err(err) => {
            exit_code = Some(1);
            if let ristretto_vm::Error::Throwable(throwable) = &err {
                let _ = vm
                    .invoke(
                        "java.lang.Throwable",
                        "printStackTrace()V",
                        std::slice::from_ref(throwable),
                    )
                    .await;
            }
            err_text = Some(err.to_string());
        }
    }
    let _ = vm.wait_for_non_daemon_threads().await;
    if exit_code == Some(0)
        && let Some(code) = vm.exit_code()
        && code != 0
    {
        exit_code = Some(code);
    }

    let out_str = String::from_utf8_lossy(&stdout.lock().await).into_owned();
    let mut err_str = String::from_utf8_lossy(&stderr.lock().await).into_owned();
    if let Some(extra) = err_text {
        if !err_str.is_empty() && !err_str.ends_with('\n') {
            err_str.push('\n');
        }
        err_str.push_str(&extra);
    }

    Ok(ReferenceRun {
        exit_code,
        stdout: out_str,
        stderr: err_str,
    })
}

#[cfg(not(target_family = "wasm"))]
fn strip_verbatim(path: &Path) -> String {
    let s = path.to_string_lossy();
    let dir = s.strip_prefix(r"\\?\").unwrap_or(&s);
    // Fixture paths in the catalogs use '/', while Windows reports native separators.
    #[cfg(windows)]
    return dir.replace('/', "\\");
    #[cfg(not(windows))]
    dir.to_owned()
}

#[cfg(not(target_family = "wasm"))]
fn write_report(path: &Path, records: &[ResultRecord]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let report = ConformanceReport {
        records: records.to_vec(),
    };
    let json = serde_json::to_string_pretty(&report).map_err(|e| InternalError(e.to_string()))?;
    fs::write(path, json)?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn deterministic_id_mapping_matches_matrix() {
    assert_eq!(case_dir_name("JVMS.", "JVMS.5.3.5"), "s5_3_5");
    assert_eq!(
        case_dir_name("JVMS.", "JVMS.5.3.5.FINAL_METHOD"),
        "s5_3_5_final_method"
    );
    assert_eq!(case_dir_name("JVMS.", "JVMS.6.IADD"), "s6_iadd");
    assert_eq!(
        case_dir_name("VH.", "VH.FIELD_ARRAY.MODES"),
        "field_array_modes"
    );
    assert_eq!(
        case_dir_name("VH.", "JVMS.LDC.VARHANDLE"),
        "jvms_ldc_varhandle"
    );
}

#[cfg(target_family = "wasm")]
#[test]
fn conformance_tests() {
    let _ = (TEST_CLASS_NAME, TEST_THREAD_STACK_SIZE, ISOLATED_ENV_KEY);
    info!("conformance_tests skipped on wasm: subprocess/threading unsupported");
}
