//! Ristretto CLI entry point.

// The launcher resolves the VM thread/frame Send and Sync bounds at its call sites.
#![recursion_limit = "256"]
#![forbid(unsafe_code)]
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI prints version and error diagnostics"
)]
#![cfg_attr(
    test,
    expect(
        clippy::panic_in_result_fn,
        reason = "CLI unit tests use assertions in Result-returning async tests"
    )
)]

mod argument;
mod logging;
mod module;
mod source;
mod version;

#[cfg(all(
    feature = "mimalloc",
    not(miri),
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        all(target_os = "windows", target_env = "msvc"),
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    )
))]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use argument::Arguments;
use clap::CommandFactory;
use ristretto_gc::GarbageCollector;
use ristretto_vm::Error::{InternalError, Throwable};
use ristretto_vm::{
    ClassPath, ConfigurationBuilder, Error, Result, VM, Value, VerifyMode, startup_trace,
};
use std::env;
use std::env::consts::{ARCH, OS};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::debug;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> Result<()> {
    ristretto_vm::tune_native_allocator();
    startup_trace!("[cli] entry point");
    let cli = Arguments::parse();
    startup_trace!("[cli] argument parse");
    // Handle quick informational flags synchronously without creating a Tokio runtime or GUI host.
    if handle_info_flags(&cli)? {
        return Ok(());
    }

    #[cfg(all(target_os = "macos", feature = "gui"))]
    {
        if cli.x_options.start_on_first_thread {
            // Run `main()` directly on OS thread 0 so native frameworks such as GLFW/AppKit can
            // own the first thread without `winit` event-loop contention.
            return launch(cli, None);
        }
        // macOS AppKit requires `winit::EventLoop` on the main thread if a headful window opens.
        ristretto_vm::run_with_gui(move |backend| launch(cli, Some(backend)))
    }
    #[cfg(not(all(target_os = "macos", feature = "gui")))]
    {
        #[cfg(all(target_os = "linux", target_env = "musl"))]
        {
            if cli.x_options.start_on_first_thread {
                return launch(cli, None);
            }
            // musl reports only the currently mapped part of the initial thread's stack.
            // A spawned thread has known bounds for the VM's native stack checks.
            std::thread::Builder::new()
                .name("main".to_owned())
                .stack_size(8 * 1024 * 1024)
                .spawn(move || launch(cli, None))?
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        }
        #[cfg(not(all(target_os = "linux", target_env = "musl")))]
        launch(cli, None)
    }
}

fn handle_info_flags(cli: &Arguments) -> Result<bool> {
    if cli.help {
        Arguments::command().print_help()?;
        return Ok(true);
    }

    if cli.x_options.x_help {
        argument::print_x_help(std::io::stderr().lock())?;
        return Ok(true);
    }

    if cli.x_options.help_extra {
        argument::print_x_help(std::io::stdout().lock())?;
        return Ok(true);
    }

    if cli.version {
        let version = version::full();
        println!("{version}");
        return Ok(true);
    }

    Ok(false)
}

#[expect(
    clippy::exit,
    reason = "CLI launcher terminates with the JVM exit code"
)]
fn launch(
    cli: Arguments,
    display_backend: Option<Arc<dyn ristretto_vm::DisplayBackend>>,
) -> Result<()> {
    logging::initialize()?;
    startup_trace!("[cli] logging initialize");

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        not(target_os = "dragonfly"),
        not(any(target_arch = "mips", target_arch = "mips64"))
    ))]
    let runtime = {
        // Multi-threaded Tokio scheduling with an 8 MiB worker stack is required for both JIT
        // (`block_in_place` / non-yielding JIT loops) and `-Xint` (blocking JNI/FFM calls,
        // upcalls, and parallel interpreted Java threads), with at least 2 workers on
        // single-core hosts unless overridden via `TOKIO_WORKER_THREADS`.
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        if env::var_os("TOKIO_WORKER_THREADS").is_none()
            && std::thread::available_parallelism().is_ok_and(|n| n.get() < 2)
        {
            builder.worker_threads(2);
        }
        builder
            .thread_stack_size(8 * 1024 * 1024)
            .enable_all()
            .build()?
    };
    #[cfg(any(
        target_family = "wasm",
        target_endian = "big",
        target_os = "dragonfly",
        target_arch = "mips",
        target_arch = "mips64"
    ))]
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let mut vm_holder = None;
    let outcome = runtime.block_on(common_main_with_display(
        cli,
        &mut vm_holder,
        display_backend,
    ));
    match outcome {
        Ok(()) => {
            startup_trace!("[cli] main executed");
            // When all Java shutdown hooks and non-daemon threads have completed and no native
            // agents, debuggers, dynamic JNI libraries, active GUI event loops, or Attach API
            // listeners need teardown callbacks, flush standard streams and exit directly
            // (matching HotSpot's `os::exit(0)`) instead of walking hundreds of loaded classes
            // and heap structures just before the OS reclaims memory.
            #[cfg(not(target_family = "wasm"))]
            if vm_holder
                .as_ref()
                .is_some_and(|vm| !vm.needs_graceful_drop())
            {
                let _ = std::io::stdout().flush();
                let _ = std::io::stderr().flush();
                std::process::exit(0);
            }
            drop(vm_holder);
            drop(runtime);
        }
        Err(Error::Exit(code)) => {
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            std::process::exit(code);
        }
        Err(_) => {
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            std::process::exit(1);
        }
    }
    Ok(())
}

fn launcher_class_path(value: &std::ffi::OsStr) -> ClassPath {
    #[cfg(target_os = "wasi")]
    let entries = {
        // WASI command arguments are Unicode strings. Its Rust standard library
        // has no split_paths implementation, even for a single preopened directory.
        value
            .to_string_lossy()
            .split(':')
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    };
    #[cfg(not(target_os = "wasi"))]
    let entries = env::split_paths(value).collect::<Vec<_>>();
    ClassPath::from(&entries)
}

fn configure_memory_and_gc(
    cli: &Arguments,
    mut configuration_builder: ConfigurationBuilder,
) -> ConfigurationBuilder {
    let max_heap_bytes = match cli.max_heap_size {
        Some(0) | None => usize::MAX,
        Some(bytes) => bytes,
    };
    let initial_heap_bytes = cli.initial_heap_size.unwrap_or(0);
    configuration_builder = configuration_builder
        .max_heap_size(max_heap_bytes)
        .initial_heap_size(initial_heap_bytes);
    if let Some(stack_size) = cli.stack_size
        && stack_size > 0
    {
        configuration_builder = configuration_builder.max_java_stack_size(stack_size);
    }
    if let Some(max_metaspace_size) = cli.max_metaspace_size {
        configuration_builder = configuration_builder.max_metaspace_size(max_metaspace_size);
    }
    let gc_config = ristretto_gc::ConfigurationBuilder::new()
        .max_heap_bytes(max_heap_bytes)
        .initial_heap_bytes(initial_heap_bytes)
        .build();
    let garbage_collector = GarbageCollector::with_config(gc_config);
    configuration_builder.garbage_collector(garbage_collector)
}

#[cfg(test)]
async fn common_main(cli: Arguments, vm_holder: &mut Option<Arc<VM>>) -> Result<()> {
    common_main_with_display(cli, vm_holder, None).await
}

async fn common_main_with_display(
    mut cli: Arguments,
    vm_holder: &mut Option<Arc<VM>>,
    display_backend: Option<Arc<dyn ristretto_vm::DisplayBackend>>,
) -> Result<()> {
    if handle_info_flags(&cli)? {
        return Ok(());
    }

    debug!("ristretto/{VERSION}/{OS}/{ARCH}");
    let mut configuration_builder = ConfigurationBuilder::new();
    if let Some(backend) = display_backend {
        configuration_builder = configuration_builder.display_backend(backend);
    }
    if let Some(class_path) = &cli.classpath {
        configuration_builder = configuration_builder.class_path(launcher_class_path(class_path));
    }

    if let Ok(java_version) = env::var("JAVA_VERSION") {
        configuration_builder = configuration_builder.java_version(java_version);
    }

    let source_file = source::file(&cli);
    let source_arguments = source::compiler_arguments(&cli);
    if let Some(source_version) = &cli.source {
        configuration_builder =
            configuration_builder.add_system_property("jdk.internal.javac.source", source_version);
    }

    if let Some(main_class) = &cli.mainclass
        && source_file.is_none()
    {
        configuration_builder = configuration_builder.main_class(main_class);
    } else if let Some(jar) = &cli.jar {
        configuration_builder = configuration_builder.jar(PathBuf::from(jar));
    }

    configuration_builder = configure_memory_and_gc(&cli, configuration_builder);

    if let Some(properties) = &cli.properties {
        for property in properties {
            let (key, value) = parse_system_property(property)?;
            configuration_builder = configuration_builder.add_system_property(key, value);
        }
    }

    configuration_builder =
        configuration_builder.batch_compilation(cli.x_options.batch_compilation);
    configuration_builder = configuration_builder
        .interpreted(cli.x_options.interpreted)
        .check_jni(cli.x_options.check_jni);

    let verify_mode = match cli.x_options.verify {
        argument::VerifyMode::All => VerifyMode::All,
        argument::VerifyMode::Remote => VerifyMode::Remote,
        argument::VerifyMode::None => VerifyMode::None,
    };
    configuration_builder = configuration_builder.verify_mode(verify_mode);

    if cli.enable_preview {
        configuration_builder = configuration_builder.preview_features();
    }

    configuration_builder = configuration_builder
        .finalization_enabled(cli.finalization == argument::FinalizationMode::Enabled);

    if let Some(jdwp) = cli.jdwp.clone() {
        configuration_builder = configuration_builder.jdwp(jdwp);
    }

    configuration_builder = configuration_builder
        .assertion_configuration(cli.assertions.clone())
        .java_agents(cli.java_agents.clone())
        .native_agents(cli.native_agents.clone())
        .runtime_arguments(cli.vm_args.clone());

    if let Some(archive_file) = &cli.shared_archive_file {
        configuration_builder = configuration_builder.class_data_archive(archive_file.clone());
    }
    if let Some(share_mode) = cli.share_mode() {
        configuration_builder = configuration_builder.share_mode(share_mode);
    } else if cli.shared_archive_file.is_none() {
        #[cfg(not(target_family = "wasm"))]
        {
            // Match HotSpot's default `-Xshare:auto` behavior when no explicit share mode was
            // requested: reuse the per-JDK cached RCDS archive when available and fall back
            // transparently to standard cold startup otherwise.
            configuration_builder = configuration_builder.share_mode(ristretto_vm::ShareMode::Auto);
        }
    }

    configuration_builder = module::apply_module_configuration(&mut cli, configuration_builder);

    let configuration = configuration_builder.build()?;
    startup_trace!("[cli] vm configuration");

    let vm = match VM::new(configuration).await {
        Ok(vm) => vm,
        Err(error) => {
            return process_error(error);
        }
    };
    *vm_holder = Some(vm.clone());
    startup_trace!("[cli] vm created");

    if cli.share_mode() == Some(ristretto_vm::ShareMode::Dump)
        && cli.mainclass.is_none()
        && cli.jar.is_none()
        && cli.module.is_none()
    {
        return Ok(());
    }

    let parameters = cli.parameters.take().unwrap_or_default();
    let result = execute_vm(&vm, source_file.as_deref(), &parameters, &source_arguments).await;
    if result.is_ok() {
        maybe_dump_cds_after_main(&vm, &cli).await?;
    }
    result
}

async fn maybe_dump_cds_after_main(vm: &VM, cli: &Arguments) -> Result<()> {
    if cli.share_mode() == Some(ristretto_vm::ShareMode::Dump) {
        if let Some(archive_file) = &cli.shared_archive_file {
            let _ = vm.dump_class_data_archive(archive_file).await?;
        } else {
            let _ = vm.dump_default_class_data_archive().await?;
        }
        return Ok(());
    }
    #[cfg(not(target_family = "wasm"))]
    if cli.shared_archive_file.is_none()
        && matches!(cli.share_mode(), None | Some(ristretto_vm::ShareMode::Auto))
        && !vm.is_cds_archive_active()
        && vm.is_standard_cds_dumpable()
        && env::var_os("RISTRETTO_CDS_AUTO_DUMP").as_deref() != Some(std::ffi::OsStr::new("0"))
        && vm
            .default_class_data_archive_path()
            .is_some_and(|path| !path.exists())
    {
        let _ = vm.dump_default_class_data_archive().await;
    }
    Ok(())
}

async fn execute_vm(
    vm: &VM,
    source_file: Option<&str>,
    parameters: &[String],
    source_arguments: &[String],
) -> Result<()> {
    #[cfg(not(target_family = "wasm"))]
    let mut shutdown_signal = ShutdownSignal::new();

    let execution_future = async {
        if let Some(source_file) = source_file {
            vm.invoke_source(
                std::path::Path::new(source_file),
                parameters,
                source_arguments,
            )
            .await
        } else {
            vm.invoke_main(parameters).await.map(|_| ())
        }
    };

    #[cfg(not(target_family = "wasm"))]
    let execution = tokio::select! {
        execution = execution_future => execution,
        signal_code = shutdown_signal.recv() => {
            return run_signal_shutdown(vm, &mut shutdown_signal, signal_code).await;
        }
    };
    #[cfg(target_family = "wasm")]
    let execution = execution_future.await;

    let result = match execution {
        Ok(()) => Ok(()),
        Err(Error::Exit(code)) => Err(Error::Exit(code)),
        Err(Throwable(throwable)) => dispatch_uncaught_exception(vm, throwable).await,
        Err(error) => {
            eprintln!("{error}");
            Err(error)
        }
    };

    // Wait for all non-daemon threads to complete before exiting.
    // This matches JVM behavior where the VM waits for all non-daemon threads,
    // while SIGINT/SIGTERM triggers registered Java shutdown hooks.
    #[cfg(not(target_family = "wasm"))]
    {
        tokio::select! {
            wait_result = vm.wait_for_non_daemon_threads() => {
                if let Err(error) = wait_result {
                    eprintln!("Error waiting for threads: {error}");
                }
            }
            signal_code = shutdown_signal.recv() => {
                return run_signal_shutdown(vm, &mut shutdown_signal, signal_code).await;
            }
        }
    }
    #[cfg(target_family = "wasm")]
    if let Err(error) = vm.wait_for_non_daemon_threads().await {
        eprintln!("Error waiting for threads: {error}");
    }

    if result.is_ok()
        && let Some(code) = vm.exit_code()
    {
        return Err(Error::Exit(code));
    }

    result
}

#[cfg(not(target_family = "wasm"))]
struct ShutdownSignal {
    #[cfg(unix)]
    sigterm: Option<tokio::signal::unix::Signal>,
}

#[cfg(not(target_family = "wasm"))]
impl ShutdownSignal {
    fn new() -> Self {
        #[cfg(unix)]
        let sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        Self {
            #[cfg(unix)]
            sigterm,
        }
    }

    #[cfg_attr(
        not(unix),
        expect(
            clippy::needless_pass_by_ref_mut,
            reason = "Unix SIGTERM listener mutably borrows the Signal stream"
        )
    )]
    async fn recv(&mut self) -> i32 {
        #[cfg(unix)]
        if let Some(sigterm) = &mut self.sigterm {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => 130,
                _ = sigterm.recv() => 143,
            }
        } else {
            let _ = tokio::signal::ctrl_c().await;
            130
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            130
        }
    }
}

#[cfg(not(target_family = "wasm"))]
async fn run_signal_shutdown(
    vm: &VM,
    shutdown_signal: &mut ShutdownSignal,
    signal_code: i32,
) -> Result<()> {
    tokio::select! {
        shutdown_result = vm.shutdown(signal_code) => shutdown_result,
        second_code = shutdown_signal.recv() => Err(Error::Exit(second_code)),
    }
}

fn parse_system_property(property: &str) -> Result<(&str, &str)> {
    let (key, value) = match property.split_once('=') {
        Some((key, value)) => (key, value),
        None => (property, ""),
    };
    if key.is_empty() {
        return Err(InternalError(format!(
            "Invalid system property: -D{property}"
        )));
    }
    Ok((key, value))
}

async fn dispatch_uncaught_exception(vm: &VM, throwable: Value) -> Result<()> {
    let thread = vm
        .try_invoke(
            "java/lang/Thread",
            "currentThread()Ljava/lang/Thread;",
            &[] as &[Value],
        )
        .await?;
    match vm
        .invoke(
            "java/lang/Thread",
            "dispatchUncaughtException(Ljava/lang/Throwable;)V",
            &[thread.clone(), throwable.clone()],
        )
        .await
    {
        Ok(_) => {}
        Err(Throwable(handler_error)) => {
            let class = handler_error
                .as_object_ref()?
                .class()
                .name()
                .replace('/', ".");
            let name = vm
                .try_invoke("java/lang/Thread", "getName()Ljava/lang/String;", &[thread])
                .await?
                .as_string()?;
            eprintln!(
                "\nException: {class} thrown from the UncaughtExceptionHandler in thread \"{name}\""
            );
        }
        Err(error @ Error::Exit(_)) => return Err(error),
        Err(error) => {
            eprintln!("{error}");
            return Err(error);
        }
    }
    Err(Throwable(throwable))
}

fn process_error(error: Error) -> Result<()> {
    let Throwable(throwable) = &error else {
        eprintln!("{error}");
        return Err(error);
    };

    let mut current_throwable = throwable.clone();
    let mut first_throwable = true;

    loop {
        let (class_name, message, stack_trace, cause) = {
            let throwable_object = current_throwable.as_object_ref()?;
            let class = throwable_object.class();
            let class_name = class.name().to_string();
            let message = throwable_object
                .value("detailMessage")
                .and_then(|value| value.as_string())?;
            let stack_trace: Vec<Value> = throwable_object.value("backtrace")?.try_into()?;
            let cause = throwable_object.value("cause")?;
            (class_name, message, stack_trace, cause)
        };

        let prelude = if first_throwable {
            first_throwable = false;
            "Exception"
        } else {
            "Caused by"
        };
        eprintln!("{prelude} {class_name}: {message}");

        for stack_trace_element in stack_trace {
            let Value::Object(Some(reference)) = stack_trace_element else {
                continue;
            };
            let guard = reference.as_reference()?;
            let stack_trace_element = guard.as_object_ref()?;
            let class = stack_trace_element.value("declaringClass")?.as_string()?;
            let method = stack_trace_element.value("methodName")?.as_string()?;

            let mut source = String::new();
            let file = stack_trace_element.value("fileName")?;
            if let Value::Object(Some(_)) = &file {
                source = file.as_string()?;
            }
            let line = stack_trace_element.value("lineNumber")?.as_i32()?;
            if line > 0 {
                if source.is_empty() {
                    source = line.to_string();
                } else {
                    source = format!("{source}:{line}");
                }
            }
            if source.is_empty() {
                eprintln!("    at {class}.{method}");
            } else {
                eprintln!("    at {class}.{method}({source})");
            }
        }

        if cause.is_null() {
            break;
        }

        let Value::Object(Some(current_gc)) = &current_throwable else {
            break;
        };
        let Value::Object(Some(cause_gc)) = &cause else {
            break;
        };
        if cause_gc.ptr_eq(current_gc) {
            break;
        }
        current_throwable = cause;
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[tokio::test]
    async fn test_common_main_no_parameters_error() -> Result<()> {
        let parameters: Vec<String> = Vec::new();
        let cli = Arguments::parse_from(parameters);
        let mut vm_holder = None;
        let result = common_main(cli, &mut vm_holder).await;
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn test_parse_system_property_key_value() -> Result<()> {
        assert_eq!(parse_system_property("foo=bar")?, ("foo", "bar"));
        assert_eq!(parse_system_property("foo=a=b")?, ("foo", "a=b"));
        assert_eq!(parse_system_property("foo=")?, ("foo", ""));
        Ok(())
    }

    #[test]
    fn test_parse_system_property_key_only() -> Result<()> {
        assert_eq!(parse_system_property("foo")?, ("foo", ""));
        Ok(())
    }

    #[test]
    fn test_parse_system_property_empty_key_rejected() {
        assert!(parse_system_property("").is_err());
        assert!(parse_system_property("=value").is_err());
    }
}
