#![cfg_attr(target_family = "wasm", allow(unused_imports, dead_code))]
#![expect(
    clippy::expect_used,
    reason = "compatibility harness uses fixture setup expects"
)]
#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::panic_in_result_fn,
        clippy::unwrap_in_result,
        reason = "compatibility harness uses assertions and setup expects in Result-returning tests"
    )
)]

#[cfg(not(target_family = "wasm"))]
mod common;

#[cfg(not(target_family = "wasm"))]
use common::java;
#[cfg(not(target_family = "wasm"))]
use rayon::ThreadPoolBuilder;
#[cfg(not(target_family = "wasm"))]
use rayon::prelude::*;
use regex::Regex;
use ristretto_classloader::DEFAULT_JAVA_VERSION;
use ristretto_gc::GarbageCollector;
use ristretto_vm::Error::InternalError;
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
#[cfg(not(target_family = "wasm"))]
use std::{collections::HashMap, fs};
use tokio::sync;
use tracing::metadata::LevelFilter;
use tracing::{debug, error, info, trace, warn};
use tracing_subscriber::{EnvFilter, fmt};

/// Regex to filter which tests to run. Defaults to matching all tests.
/// Set the `TEST_FILTER` environment variable to a regex pattern to filter tests.
static TEST_FILTER: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = std::env::var("TEST_FILTER").unwrap_or_else(|_| ".*".to_string());
    Regex::new(&pattern).expect("valid regex")
});
const TEST_CLASS_NAME: &str = "Test";
const TEST_FILE: &str = "Test.java";
const IGNORE_FILE: &str = "ignore.txt";
const RUNTIME_PROPERTIES_FILE: &str = "runtime.properties";
const TEST_TIMEOUT_PREFIX: &str = "Test timed out after ";
const TEST_THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;

/// A single failure observed while running the compatibility test suite.
#[derive(Debug, Clone)]
struct Failure {
    test_name: String,
    test_type: String,
    message: String,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone)]
struct TestCase {
    relative_dir: PathBuf,
    source_dir: PathBuf,
    class_dir: PathBuf,
    java_version: String,
    java_release: Option<String>,
    java_home: PathBuf,
    system_properties: Vec<(String, String)>,
    /// Each argument list runs in a fresh JVM with its own timeout.
    argument_sets: Vec<Vec<String>>,
}

#[cfg(not(target_family = "wasm"))]
impl TestCase {
    fn name(&self) -> String {
        let base = self.relative_dir.to_string_lossy().replace('\\', "/");
        if self.source_dir == self.class_dir {
            base
        } else {
            format!("{base}@java{}", self.java_version)
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn compatibility_tests() -> Result<()> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_dir = cargo_manifest
        .parent()
        .ok_or_else(|| InternalError("crate directory has no parent".to_string()))?;
    // CARGO_MANIFEST_DIR is already absolute. Avoid canonicalizing this path on Windows because
    // that produces a verbatim `\\?\` prefix, which older JDK tools reject in command arguments.
    let tests_root_dir = workspace_dir.join("tests");

    initialize_tracing();

    let test_dirs = collect_test_dirs(&tests_root_dir)?;
    let test_cases = build_test_cases(&tests_root_dir, &test_dirs)?;
    compile_tests(&test_cases)?;

    let passed = AtomicUsize::new(0);
    let failures: Arc<Mutex<Vec<Failure>>> = Arc::new(Mutex::new(Vec::new()));

    let available_threads = std::thread::available_parallelism().map_or(1, NonZero::get);
    // Each compatibility case occupies a Rayon worker, a test thread, a Tokio worker, and a GC
    // worker. Account for all four so concurrent VMs do not starve long-running tests.
    // Windows CI runners report substantially more logical processors than they can sustain
    // while several full VMs perform mapped-file and native socket operations. Running those VMs
    // concurrently can starve otherwise healthy cases past their two-minute timeout.
    let default_threads = if cfg!(target_os = "windows") {
        1
    } else {
        (available_threads / 4).max(1)
    };
    let num_threads = std::env::var("RISTRETTO_COMPATIBILITY_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value > 0)
        .map_or(default_threads, |value| value.min(available_threads));
    info!("Running compatibility tests with {num_threads} threads");
    let pool = ThreadPoolBuilder::new()
        .num_threads(num_threads)
        .build()
        .map_err(|error| InternalError(error.to_string()))?;

    pool.install(|| {
        test_cases
            .par_iter()
            .filter(|test_case| !test_case.relative_dir.starts_with("socket"))
            .for_each(|test_case| {
                run_compatibility_test(test_case, &passed, &failures);
            });
    });

    // Socket tests can bind shared ports and depend on tight client/server timing. Run them after
    // the parallel suite so unrelated VMs cannot starve or interfere with their network threads.
    test_cases
        .iter()
        .filter(|test_case| test_case.relative_dir.starts_with("socket"))
        .for_each(|test_case| {
            run_compatibility_test(test_case, &passed, &failures);
        });

    let passed_count = passed.load(Ordering::Relaxed);
    let failures = std::mem::take(&mut *failures.lock().expect("failures lock"));
    let failed_count = failures.len();

    info!("Tests: {}", passed_count + failed_count);
    if failed_count > 0 {
        error!("Tests failed: {failed_count}");
        error!("=== Compatibility test failures ===");
        for (index, failure) in failures.iter().enumerate() {
            error!(
                "[{}/{}] ({}) {}: {}",
                index + 1,
                failed_count,
                failure.test_type,
                failure.test_name,
                failure.message
            );
        }
        error!("=== End of failures ({failed_count} total) ===");
    } else {
        info!("All tests passed");
    }
    assert_eq!(
        failed_count, 0,
        "{failed_count} compatibility test(s) failed"
    );
    Ok(())
}

/// Runs a single compatibility test (both interpreted and JIT) and records the outcome.
#[cfg(not(target_family = "wasm"))]
fn run_compatibility_test(
    test_case: &TestCase,
    passed: &AtomicUsize,
    failures: &Mutex<Vec<Failure>>,
) {
    let test_name = test_case.name();

    if !TEST_FILTER.is_match(&test_name) {
        return;
    }

    // Determine if the test should be ignored
    let ignore_file = test_case.source_dir.join(IGNORE_FILE);
    if ignore_file.exists() {
        debug!("Ignoring test {test_name}");
        return;
    }

    info!("Running test {test_name}");

    let record = |result: Result<(), Failure>| match result {
        Ok(()) => {
            passed.fetch_add(1, Ordering::Relaxed);
        }
        Err(failure) => {
            failures.lock().expect("failures lock").push(failure);
        }
    };

    match expected_output(test_case) {
        Ok((expected_duration, expected_output)) => {
            record(test_vm(
                test_case,
                &test_name,
                true,
                &expected_duration,
                &expected_output,
            ));
            record(test_vm(
                test_case,
                &test_name,
                false,
                &expected_duration,
                &expected_output,
            ));
        }
        Err(error) => {
            let message = format!("Failed to obtain expected output: {error:?}");
            error!("{test_name}: {message}");
            let mut guard = failures.lock().expect("failures lock");
            guard.push(Failure {
                test_name: test_name.clone(),
                test_type: "int".to_string(),
                message: message.clone(),
            });
            guard.push(Failure {
                test_name,
                test_type: "jit".to_string(),
                message,
            });
        }
    }
}

/// Initializes the tracing subscriber for logging.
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
    fmt()
        .with_env_filter(filter)
        .fmt_fields(fmt::format::DefaultFields::new())
        .event_format(format)
        .init();
}

/// Collects directories of all tests to run. A test is a directory that contains a
/// `Test.java` file.
#[cfg(not(target_family = "wasm"))]
fn collect_test_dirs(tests_root_dir: &PathBuf) -> Result<Vec<PathBuf>> {
    let mut test_paths = Vec::new();
    for entry in walkdir::WalkDir::new(tests_root_dir) {
        let entry = entry.map_err(|error| InternalError(error.to_string()))?;
        if entry.file_name() == TEST_FILE
            && let Some(test_dir) = entry.path().parent()
        {
            let test_dir = test_dir.strip_prefix(tests_root_dir).unwrap_or(test_dir);
            if test_dir.starts_with("conformance") {
                continue;
            }
            test_paths.push(test_dir.to_path_buf());
        }
    }
    Ok(test_paths)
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
#[test]
fn fixture_argument_combinations() {
    assert_eq!(argument_sets(""), vec![Vec::<String>::new()]);
    assert_eq!(
        argument_sets("DIRECT;FIND,INVOKE int,long"),
        [
            vec!["DIRECT"],
            vec!["FIND", "int"],
            vec!["FIND", "long"],
            vec!["INVOKE", "int"],
            vec!["INVOKE", "long"],
        ]
    );
}

#[cfg(not(target_family = "wasm"))]
fn build_test_cases(tests_root_dir: &Path, test_dirs: &[PathBuf]) -> Result<Vec<TestCase>> {
    let workspace_dir = tests_root_dir
        .parent()
        .ok_or_else(|| InternalError("tests directory has no parent".to_string()))?;
    let output_root = workspace_dir
        .join("target")
        .join("compatibility")
        .join(format!(
            "{}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
    let mut java_homes: HashMap<String, PathBuf> = HashMap::new();
    let mut cases = Vec::new();
    for relative_dir in test_dirs {
        let source_dir = tests_root_dir.join(relative_dir);
        let properties_file = source_dir.join(RUNTIME_PROPERTIES_FILE);
        if !properties_file.exists() {
            let version = DEFAULT_JAVA_VERSION.to_string();
            let home = if let Some(home) = java_homes.get(&version) {
                home.clone()
            } else {
                let home = java::home(&version)?;
                java_homes.insert(version.clone(), home.clone());
                home
            };
            cases.push(TestCase {
                relative_dir: relative_dir.clone(),
                source_dir: source_dir.clone(),
                class_dir: source_dir,
                java_version: version,
                java_release: None,
                java_home: home,
                system_properties: Vec::new(),
                argument_sets: vec![Vec::new()],
            });
            continue;
        }
        let properties = java::runtime_properties(&properties_file)?;
        //  Skip platform specific fixtures before runtime setup and compilation
        if let Some(os) = properties.get("os")
            && os != std::env::consts::OS
        {
            info!("Skipping test {}: requires {os}", relative_dir.display());
            continue;
        }
        let versions = properties
            .get("java.versions")
            .ok_or_else(|| {
                InternalError(format!(
                    "{} must define java.versions",
                    properties_file.display()
                ))
            })?
            .split(',')
            .map(str::trim)
            .filter(|version| !version.is_empty());
        let system_properties = properties
            .iter()
            .filter_map(|(key, value)| {
                key.strip_prefix("system.")
                    .map(|key| (key.to_string(), value.clone()))
            })
            .collect::<Vec<_>>();
        let argument_sets =
            argument_sets(properties.get("test.arguments").map_or("", String::as_str));
        for version in versions {
            let home = if let Some(home) = java_homes.get(version) {
                home.clone()
            } else {
                let home = java::home(version)?;
                java_homes.insert(version.to_string(), home.clone());
                home
            };
            cases.push(TestCase {
                relative_dir: relative_dir.clone(),
                source_dir: source_dir.clone(),
                class_dir: output_root.join(version).join(relative_dir),
                java_version: version.to_string(),
                java_release: properties.get("java.release").cloned(),
                java_home: home,
                system_properties: system_properties.clone(),
                argument_sets: argument_sets.clone(),
            });
        }
    }
    Ok(cases)
}

/// Compiles the tests in the test directories.
#[cfg(not(target_family = "wasm"))]
fn compile_tests(test_cases: &[TestCase]) -> Result<()> {
    test_cases.par_iter().try_for_each(compile_test)?;
    Ok(())
}

/// Compiles a test directory by running `javac` on the `Test.java` file.
#[cfg(not(target_family = "wasm"))]
fn compile_test(test_case: &TestCase) -> Result<()> {
    let test_name = test_case.name();
    let source_dir = &test_case.source_dir;
    let class_dir = &test_case.class_dir;
    fs::create_dir_all(class_dir)?;

    // Check the data of the .class file to see if it is newer than the .java file and skip
    // compilation if it is.
    let class_file = class_dir.join(format!("{TEST_CLASS_NAME}.class"));
    if test_case.source_dir == test_case.class_dir && class_file.exists() {
        let java_file = source_dir.join(TEST_FILE);
        let java_file_modified = java_file.metadata()?.modified()?;
        let class_file_modified = class_file.metadata()?.modified()?;
        if class_file_modified >= java_file_modified {
            trace!("Skipping compilation for {test_name} as .class file is up to date.");
            return Ok(());
        }
    }

    let output = java::compile(
        &test_case.java_home,
        source_dir,
        class_dir,
        test_case.java_release.as_deref(),
        test_case.source_dir != test_case.class_dir,
        Duration::from_secs(120),
    )?;
    info!("Compiling test {test_name}: {}", output.stdout);
    Ok(())
}

/// Obtains the reference output in a bounded `OpenJDK` subprocess.
#[cfg(not(target_family = "wasm"))]
fn expected_output(test_case: &TestCase) -> Result<(Duration, Vec<String>)> {
    let start_time = Instant::now();
    let mut arguments = vec![
        "-Dstdout.encoding=UTF-8".to_string(),
        "-Dstderr.encoding=UTF-8".to_string(),
    ];
    arguments.extend(
        test_case
            .system_properties
            .iter()
            .map(|(key, value)| format!("-D{key}={value}")),
    );
    arguments.extend([
        "-cp".to_string(),
        test_case.class_dir.to_string_lossy().into_owned(),
        TEST_CLASS_NAME.to_string(),
    ]);
    let mut outputs = Vec::with_capacity(test_case.argument_sets.len());
    for main_args in &test_case.argument_sets {
        let mut java = java::command(&test_case.java_home, "java");
        java.args(&arguments)
            .args(main_args)
            .current_dir(&test_case.source_dir);
        let output = common::process::run(&mut java, Duration::from_secs(120))?;
        output.require_success()?;
        outputs.push(output.stdout);
    }
    Ok((start_time.elapsed(), outputs))
}

/// Tests the VM by running the `Test` class in the specified test directory.
#[cfg(not(target_family = "wasm"))]
fn test_vm(
    test_case: &TestCase,
    test_name: &str,
    interpreted: bool,
    expected_duration: &Duration,
    expected_output: &[String],
) -> Result<(), Failure> {
    let test_type = if interpreted { "int" } else { "jit" };
    let is_socket_test = test_name.starts_with("socket/");
    let test_timeout = if is_socket_test {
        // Socket cases normally finish in seconds. A longer wait only delays recovery from a
        // client/server scheduling deadlock.
        Duration::from_secs(30)
    } else {
        Duration::from_mins(2)
    };
    let worker_threads = if is_socket_test { 2 } else { 1 };
    let max_attempts = if is_socket_test { 3 } else { 1 };
    let mut result = run_vm_once(test_case, interpreted, test_timeout, worker_threads);
    for attempt in 2..=max_attempts {
        let should_retry =
            matches!(&result, Ok(Err(error)) if is_retryable_socket_timeout(test_name, error));
        if !should_retry {
            break;
        }
        warn!("Retrying ({test_type}) {test_name} after timeout ({attempt}/{max_attempts})");
        result = run_vm_once(test_case, interpreted, test_timeout, worker_threads);
    }

    let make_failure = |message: String| Failure {
        test_name: test_name.to_string(),
        test_type: test_type.to_string(),
        message,
    };

    match result {
        Ok(Ok((duration, output))) => {
            if let Some((arguments, (expected, actual))) = test_case
                .argument_sets
                .iter()
                .zip(expected_output.iter().zip(&output))
                .find(|(_, (expected, actual))| expected != actual)
            {
                let error_message = format!(
                    "Output mismatch for arguments {arguments:?}: expected {expected}, actual {actual}"
                );
                error!("Failed ({test_type}) {test_name}: {error_message}");
                Err(make_failure(error_message))
            } else {
                info!(
                    "Passed ({test_type}) {test_name} in {duration:.2?} (target: {expected_duration:.2?})"
                );
                Ok(())
            }
        }
        Ok(Err(error)) => {
            let error_message = match error {
                ristretto_vm::Error::Throwable(_) => "Java invocation failed".to_string(),
                error => format!("{error:?}"),
            };
            error!("Failed ({test_type}) {test_name}: {error_message}");
            Err(make_failure(error_message))
        }
        Err(error) => {
            error!("Panic ({test_type}) {test_name}: {error:?}");
            Err(make_failure(format!("panic: {error:?}")))
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn run_vm_once(
    test_case: &TestCase,
    interpreted: bool,
    test_timeout: Duration,
    worker_threads: usize,
) -> std::thread::Result<Result<(Duration, Vec<String>)>> {
    let test_case = test_case.clone();
    let timeout_message = format!("{TEST_TIMEOUT_PREFIX}{} seconds", test_timeout.as_secs());

    std::thread::Builder::new()
        // Debug builds of the VM can require more than Rust's default native stack while polling
        // deeply nested interpreter futures (for example, nested record bootstrap methods).
        .stack_size(TEST_THREAD_STACK_SIZE)
        .spawn(move || {
            std::panic::catch_unwind(|| {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    // Rayon already runs multiple compatibility tests in parallel. A single worker
                    // avoids multiplying the runner's thread count for most VMs, while socket cases
                    // need a second worker so their Java server and client threads can make
                    // progress independently.
                    .worker_threads(worker_threads)
                    .enable_all()
                    .build()
                    .map_err(|error| InternalError(error.to_string()))?;
                runtime.block_on(async {
                    let start = Instant::now();
                    let mut outputs = Vec::with_capacity(test_case.argument_sets.len());
                    for arguments in &test_case.argument_sets {
                        let stdout = Arc::new(sync::Mutex::new(Vec::new()));
                        let stderr = Arc::new(sync::Mutex::new(Vec::new()));
                        let invocation = run_test(
                            &test_case, arguments, interpreted, stdout.clone(), stderr.clone(),
                        );
                        match tokio::time::timeout(test_timeout, invocation).await {
                            Ok(output) => outputs.push(output?),
                            Err(_elapsed) => {
                                let stdout = stdout.lock().await;
                                let stdout = String::from_utf8_lossy(&stdout);
                                let stderr = stderr.lock().await;
                                let stderr = String::from_utf8_lossy(&stderr);
                                return Err(InternalError(format!(
                                    "{timeout_message} (arguments: {arguments:?})\nstdout: {stdout}\nstderr: {stderr}"
                                )));
                            }
                        }
                    }
                    Ok((start.elapsed(), outputs))
                })
            })
        })
        .expect("spawn test thread")
        .join()
        .expect("Test thread panicked")
}

#[cfg(not(target_family = "wasm"))]
fn is_retryable_socket_timeout(test_name: &str, error: &ristretto_vm::Error) -> bool {
    test_name.starts_with("socket/")
        && matches!(error, InternalError(message) if message.starts_with(TEST_TIMEOUT_PREFIX))
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn socket_timeout_retry_policy() {
    let timeout = InternalError(format!("{TEST_TIMEOUT_PREFIX}30 seconds"));
    assert!(is_retryable_socket_timeout("socket/tcp_streams", &timeout));
    assert!(!is_retryable_socket_timeout("module/services", &timeout));
    assert!(!is_retryable_socket_timeout(
        "socket/tcp_streams",
        &InternalError("different failure".to_string())
    ));
}

/// Runs the test by creating a VM and invoking the `Test` class.
#[cfg(not(target_family = "wasm"))]
async fn run_test(
    test_case: &TestCase,
    arguments: &[String],
    interpreted: bool,
    stdout: Arc<sync::Mutex<Vec<u8>>>,
    stderr: Arc<sync::Mutex<Vec<u8>>>,
) -> Result<String> {
    let class_path = ClassPath::from(&[test_case.class_dir.as_path()]);

    // Create a garbage collector configured to use only one thread
    let gc_config = ristretto_gc::ConfigurationBuilder::new().threads(1).build();
    let garbage_collector = GarbageCollector::with_config(gc_config);
    let user_dir = {
        let s = test_case.source_dir.to_string_lossy().to_string();
        s.strip_prefix(r"\\?\")
            .map_or_else(|| s.clone(), str::to_string)
    };
    let mut configuration_builder = ConfigurationBuilder::new()
        .class_path(class_path)
        .java_version(&test_case.java_version)
        .main_class(TEST_CLASS_NAME)
        .stdin(Arc::new(sync::Mutex::new(std::io::empty())))
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .garbage_collector(garbage_collector)
        .add_system_property("user.dir", user_dir);
    for (key, value) in &test_case.system_properties {
        configuration_builder = configuration_builder.add_system_property(key, value);
    }

    configuration_builder = configuration_builder.interpreted(interpreted);
    if !interpreted {
        // Disable batch compilation for JIT tests so that we can test the JIT compilation
        configuration_builder = configuration_builder.batch_compilation(false);
    }

    let configuration = configuration_builder.build()?;
    let vm = VM::new(configuration).await?;
    // A thrown Java object is only rooted by the VM while it is executing. Do not retain or
    // format that unrooted GC reference across the thread-shutdown await.
    let mut invocation_error = match vm.invoke_main(arguments).await {
        Ok(_) | Err(ristretto_vm::Error::Exit(0)) => None,
        Err(ristretto_vm::Error::Throwable(thrown)) => {
            let object = thrown.as_object_ref()?;
            let class = object.class();
            let message = object
                .value("detailMessage")
                .ok()
                .and_then(|value| value.as_string().ok());
            Some(message.map_or_else(
                || class.name().to_string(),
                |message| format!("{}: {message}", class.name()),
            ))
        }
        Err(error) => Some(error.to_string()),
    };

    // Wait for all spawned threads to complete before collecting output
    let _ = vm.wait_for_non_daemon_threads().await;
    if invocation_error.is_none()
        && let Some(code) = vm.exit_code()
        && code != 0
    {
        invocation_error = Some(ristretto_vm::Error::Exit(code).to_string());
    }

    let stdout_lock = stdout.lock().await;
    let stdout = String::from_utf8_lossy(&stdout_lock).to_string();
    let stderr_lock = stderr.lock().await;
    let stderr = String::from_utf8_lossy(&stderr_lock).to_string();
    if let Some(error) = invocation_error {
        return Err(InternalError(format!(
            "main invocation failed: {error}\nstdout: {stdout}\nstderr: {stderr}"
        )));
    }
    Ok(stdout)
}

#[cfg(target_family = "wasm")]
#[test]
fn compatibility_tests() {
    // The compatibility suite drives `javac`/`java` via std::process::Command and
    // dispatches per-test work through rayon's thread pool. Neither subprocess
    // creation nor multi-threaded execution is supported by wasmtime/WASI today,
    // so on wasm we simply exercise the imports and exit successfully.
    let _ = (
        TEST_CLASS_NAME,
        TEST_FILE,
        IGNORE_FILE,
        &*TEST_FILTER,
        DEFAULT_JAVA_VERSION,
    );
    info!("compatibility_tests skipped on wasm: subprocess/threading unsupported");
}
