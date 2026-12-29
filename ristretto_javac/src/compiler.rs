use crate::bridge::validate_memory_arguments;
#[cfg(feature = "openjdk")]
use crate::bridge::{
    BRIDGE_CLASS, BRIDGE_COMPILE_METHOD, parse_bridge_result, register_bridge_classes,
};
#[cfg(feature = "openjdk")]
use crate::runtime::java8_tools_jar;
#[cfg(feature = "ristretto")]
use crate::runtime::{resolve_cached_native_jdk_sync, resolve_native_jdk};
#[cfg(feature = "ristretto")]
use crate::{ColorMode, ErrorFormat};
use crate::{CompiledClasses, CompilerBuilder, Error, JavaSource, Result};
#[cfg(feature = "openjdk")]
use crate::{Configuration, VM};
#[cfg(feature = "ristretto")]
use ristretto_compiler::classpath::ClassPathIndex;
#[cfg(feature = "ristretto")]
use ristretto_compiler::{
    Compiler as NativeCompiler, CompilerOptions, Diagnostic, Error as NativeError, SourceUnit,
    SourceVersion, TargetVersion,
};
#[cfg(feature = "openjdk")]
use ristretto_vm::Error as VmError;
use std::ffi::OsStr;
use std::fmt::{Debug, Formatter};
#[cfg(feature = "ristretto")]
use std::io::Write;
#[cfg(feature = "ristretto")]
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use tokio::sync::Mutex;

#[cfg(feature = "openjdk")]
const JAVAC_MAIN_CLASS: &str = "com.sun.tools.javac.Main";
#[cfg(feature = "openjdk")]
const JAVAC_COMPILE_METHOD: &str = "compile([Ljava/lang/String;)I";

/// Compilation backend used by [`Compiler`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CompilerBackend {
    /// Pure-Rust `ristretto_compiler` backend (default when enabled, fast, zero JVM startup overhead).
    ///
    /// When the `openjdk` feature is also enabled, automatically falls back to `OpenJdk` if Java
    /// annotation processors (`-processor`, `-processorpath`, `-proc:only`, `-proc:full`),
    /// `--enable-preview`, or `-Xplugin` are requested.
    #[cfg(feature = "ristretto")]
    #[default]
    Ristretto,
    /// `OpenJDK` `com.sun.tools.javac.Main` hosted inside `ristretto_vm::VM`.
    #[cfg(feature = "openjdk")]
    #[cfg_attr(not(feature = "ristretto"), default)]
    OpenJdk,
}

impl FromStr for CompilerBackend {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "ristretto" => {
                #[cfg(feature = "ristretto")]
                {
                    Ok(Self::Ristretto)
                }
                #[cfg(not(feature = "ristretto"))]
                {
                    Err(
                        "compiler backend 'ristretto' is not enabled (enable the `ristretto` Cargo feature)"
                            .to_string(),
                    )
                }
            }
            "openjdk" | "jdk" => {
                #[cfg(feature = "openjdk")]
                {
                    Ok(Self::OpenJdk)
                }
                #[cfg(not(feature = "openjdk"))]
                {
                    Err(
                        "compiler backend 'openjdk' is not enabled (enable the `openjdk` Cargo feature)"
                            .to_string(),
                    )
                }
            }
            other => Err(format!(
                "unknown compiler backend '{other}' (expected 'ristretto' or 'openjdk')"
            )),
        }
    }
}

#[cfg(feature = "ristretto")]
struct NativeBackendState {
    java_home: PathBuf,
    user_dir: PathBuf,
    default_version: SourceVersion,
    base_classpath: Arc<ClassPathIndex>,
}

#[cfg(feature = "ristretto")]
fn cli_only_help_option(message: &str) -> bool {
    matches!(
        message.strip_prefix("invalid flag: "),
        Some("-X" | "--help-extra" | "--help-lint")
    )
}

// The native parser expands @files before reporting the first unknown flag.
// Delegate OpenJDK-only options even if the processor or plugin requesting
// them occurs later in the argument list. Leave typos as native errors.
#[cfg(feature = "ristretto")]
fn openjdk_only_option(message: &str) -> bool {
    let Some(flag) = message.strip_prefix("invalid flag: ") else {
        return false;
    };
    matches!(
        flag,
        "-Xprint"
            | "-XprintRounds"
            | "-XprintProcessorInfo"
            | "-m"
            | "-Xdoclint"
            | "--disable-line-doc-comments"
            | "-profile"
            | "-X"
            | "--help-extra"
            | "--help-lint"
    ) || flag.starts_with("-Xdoclint:")
        || flag.starts_with("-Xdoclint/package:")
        || flag.starts_with("-Xpkginfo:")
        || flag.starts_with("-Xbootclasspath:")
        || flag.starts_with("-Xbootclasspath/a:")
        || flag.starts_with("-Xbootclasspath/p:")
        || flag.starts_with("-Djava.ext.dirs=")
        || flag.starts_with("-Djava.endorsed.dirs=")
        || matches!(
            flag.split('=').next(),
            Some(
                "--add-reads"
                    | "--default-module-for-created-files"
                    | "--module"
                    | "--upgrade-module-path"
            )
        )
}

// JDK_JAVAC_OPTIONS uses quotes for grouping but, unlike @files, has no
// backslash escapes or comments. Keep Windows paths and literal '#' intact.
#[cfg(feature = "ristretto")]
fn environment_arguments(value: &str) -> ristretto_compiler::Result<Vec<std::ffi::OsString>> {
    let mut arguments = Vec::new();
    let mut token = String::new();
    let mut quoted = None;
    // javac emits a token at the first separator of each run (even a
    // leading empty token), but discards an empty final token.
    let mut started = true;
    for ch in value.chars() {
        if quoted == Some(ch) {
            quoted = None;
        } else if quoted.is_none() && matches!(ch, '"' | '\'') {
            quoted = Some(ch);
            started = true;
        } else if quoted.is_none() && ch.is_ascii_whitespace() {
            if started {
                arguments.push(std::mem::take(&mut token).into());
                started = false;
            }
        } else {
            token.push(ch);
            started = true;
        }
    }
    if quoted.is_some() {
        return Err(NativeError::InvalidOption(
            "unmatched quote in environment variable JDK_JAVAC_OPTIONS".into(),
        ));
    }
    if !token.is_empty() {
        arguments.push(token.into());
    }
    Ok(arguments)
}

#[cfg(feature = "ristretto")]
struct NativeInvocation {
    warnings: Vec<Diagnostic>,
    classpath: Option<Arc<ClassPathIndex>>,
}

#[cfg(feature = "ristretto")]
impl NativeInvocation {
    fn classpath(
        native: Option<&NativeBackendState>,
        opts: &CompilerOptions,
    ) -> ristretto_compiler::Result<ClassPathIndex> {
        if let Some(state) = native
            && opts.release.is_none()
            && opts.java_home.as_deref() == Some(state.java_home.as_path())
            && opts.boot_class_path.is_empty()
            && opts.patch_modules.is_empty()
        {
            state.base_classpath.with_user_classpath(opts)
        } else {
            ClassPathIndex::from_options(opts)
        }
    }

    fn compiler(self, opts: CompilerOptions) -> ristretto_compiler::Result<NativeCompiler> {
        let classpath = self
            .classpath
            .ok_or_else(|| NativeError::InvalidOption("no source files".into()))?;
        Ok(NativeCompiler::with_classpath(opts, classpath).with_option_diagnostics(self.warnings))
    }
}

/// Apply arguments and prepare the native classpath. `None` requests
/// forwarding the original arguments to `OpenJDK`.
#[cfg(feature = "ristretto")]
fn native_options<S: AsRef<OsStr>>(
    opts: &mut CompilerOptions,
    arguments: &[S],
    in_memory: bool,
    native: Option<&NativeBackendState>,
) -> ristretto_compiler::Result<Option<NativeInvocation>> {
    let jdk = opts.source_version;
    let user_dir = native.map_or_else(|| Path::new(""), |state| state.user_dir.as_path());
    // Only Main.compile reads the environment. The in-memory JavaCompiler API
    // uses explicit options alone. Forward the original argv on JVM fallback
    // so Main doesn't see the environment twice.
    let parsed = if !in_memory
        && jdk.feature() >= 9
        && let Ok(value) = std::env::var("JDK_JAVAC_OPTIONS")
        && value.bytes().any(|b| b > b' ')
    {
        let mut combined = environment_arguments(&value)?;
        combined.extend(arguments.iter().map(|arg| arg.as_ref().to_owned()));
        opts.apply_javac_args_in(&combined, user_dir)
    } else {
        opts.apply_javac_args_in(arguments, user_dir)
    };
    if in_memory && (opts.has_file_output_options() || !opts.source_files.is_empty()) {
        return Err(NativeError::InvalidOption(
            "in-memory compilation cannot use file arguments or output paths".into(),
        ));
    }
    if in_memory && (opts.print_help || opts.print_version || opts.explain_code.is_some()) {
        return Err(NativeError::InvalidOption(
            "help and version options are only valid for command-line compilation".into(),
        ));
    }
    let warnings = match parsed {
        Ok(warnings) => warnings,
        Err(NativeError::InvalidOption(flag)) if in_memory && cli_only_help_option(&flag) => {
            return Err(NativeError::InvalidOption(
                "help and version options are only valid for command-line compilation".into(),
            ));
        }
        Err(NativeError::InvalidOption(flag)) if openjdk_only_option(&flag) => return Ok(None),
        Err(err) => return Err(err),
    };
    if let Some(code_str) = &opts.explain_code
        && crate::DiagnosticCode::from_str_code(code_str).is_none()
    {
        let codes: Vec<&str> = crate::DiagnosticCode::ALL.iter().map(|c| c.0).collect();
        return Err(NativeError::InvalidOption(format!(
            "unknown diagnostic code '{code_str}' (available: {})",
            codes.join(", ")
        )));
    }
    if opts.enable_preview || opts.requires_jvm_plugins_or_processors() {
        return Ok(None);
    }
    if let Some(name) = opts
        .source_files
        .iter()
        .find(|p| p.extension().is_none_or(|ext| ext != "java"))
    {
        if opts.requires_jvm_for_jdk(jdk) {
            return Ok(None);
        }
        let display_name = if !user_dir.as_os_str().is_empty()
            && !arguments.iter().any(|arg| arg.as_ref() == name.as_os_str())
        {
            name.strip_prefix(user_dir).unwrap_or(name.as_path())
        } else {
            name.as_path()
        };
        return Err(NativeError::CompilationFailed {
            error_count: 1,
            rendered: format!(
                "error: Class names, '{}', are only accepted if annotation processing is explicitly requested\n1 error\n",
                display_name.display()
            ),
        });
    }

    validate_native_targets_and_dirs(opts, jdk)?;
    // Info-only requests and the sync handoff for -Xstdout don't need an
    // index. Otherwise use one snapshot for service discovery and compilation.
    let redirect_to_async = native.is_none() && opts.diagnostic_file.is_some();
    let classpath = if !redirect_to_async && (in_memory || !opts.source_files.is_empty()) {
        let index = NativeInvocation::classpath(native, opts)?;
        if opts.requires_jvm_with_index(jdk, Some(&index)) {
            return Ok(None);
        }
        Some(Arc::new(index))
    } else {
        None
    };
    Ok(Some(NativeInvocation {
        warnings,
        classpath,
    }))
}

#[cfg(feature = "ristretto")]
fn validate_native_targets_and_dirs(
    opts: &CompilerOptions,
    jdk: SourceVersion,
) -> ristretto_compiler::Result<()> {
    // --release uses the selected JDK's ct.sym. For -source and -target,
    // enforce the compiler's supported levels independently of --system.
    if opts.release.is_none() {
        let minimum = match jdk.feature() {
            20.. => 8,
            12.. => 7,
            9.. => 6,
            _ => 0,
        };
        for (option, level) in [
            ("source", opts.source_version.feature()),
            ("target", opts.target_version.feature()),
        ] {
            if !(minimum..=jdk.feature()).contains(&level) {
                return Err(NativeError::InvalidOption(format!(
                    "invalid {option} release: {level}"
                )));
            }
        }
    }
    for dir in [
        &opts.output_dir,
        &opts.source_output_dir,
        &opts.header_output_dir,
    ]
    .into_iter()
    .flatten()
    {
        if dir.metadata().is_ok_and(|metadata| !metadata.is_dir()) {
            return Err(NativeError::InvalidOption(format!(
                "not a directory: {}",
                dir.display()
            )));
        }
    }
    Ok(())
}

#[cfg(all(feature = "ristretto", feature = "openjdk", target_family = "wasm"))]
type FallbackVm = tokio::sync::OnceCell<std::result::Result<Arc<VM>, std::sync::Mutex<Error>>>;
#[cfg(all(
    feature = "ristretto",
    feature = "openjdk",
    not(target_family = "wasm")
))]
type FallbackVm = std::sync::OnceLock<Arc<VmStartup>>;

// Bootstrap must make progress even if vm() blocks the only Tokio executor thread
// while an asynchronous compilation is already waiting for the same VM.
#[cfg(all(
    feature = "ristretto",
    feature = "openjdk",
    not(target_family = "wasm")
))]
#[derive(Default)]
struct VmStartup {
    result: std::sync::OnceLock<std::result::Result<RunningVm, std::sync::Mutex<Error>>>,
    ready: tokio::sync::Notify,
    worker: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[cfg(all(
    feature = "ristretto",
    feature = "openjdk",
    not(target_family = "wasm")
))]
struct RunningVm {
    vm: Arc<VM>,
    // Sending on or dropping this sender releases the runtime driving the VM's Java daemon tasks.
    shutdown: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[cfg(all(
    feature = "ristretto",
    feature = "openjdk",
    not(target_family = "wasm")
))]
impl VmStartup {
    fn start(self: &Arc<Self>, configuration: Configuration) {
        // The VM enables JIT callbacks only on a multi-thread runtime. Match the
        // caller's runtime so a current-thread caller never runs those callbacks.
        let mut builder = tokio::runtime::Builder::new_current_thread();
        #[cfg(all(
            target_endian = "little",
            not(target_os = "dragonfly"),
            not(any(target_arch = "mips", target_arch = "mips64"))
        ))]
        if tokio::runtime::Handle::try_current().is_ok_and(|handle| {
            matches!(
                handle.runtime_flavor(),
                tokio::runtime::RuntimeFlavor::MultiThread
            )
        }) {
            builder = tokio::runtime::Builder::new_multi_thread();
            builder.worker_threads(1);
        }
        let state = self.clone();
        let worker = std::thread::Builder::new()
            .name("javac-vm".to_string())
            .spawn(move || {
                let boot = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let runtime = builder
                        .enable_all()
                        .build()
                        .map_err(|err| Error::internal(err.to_string()))?;
                    let vm = runtime.block_on(boot_openjdk_vm(configuration))?;
                    Ok((runtime, vm))
                }))
                .unwrap_or_else(|_| Err(Error::internal("VM bootstrap panicked".to_string())));
                match boot {
                    Ok((runtime, vm)) => {
                        let (shutdown, stopped) = tokio::sync::oneshot::channel();
                        state.complete(Ok(RunningVm {
                            vm,
                            shutdown: std::sync::Mutex::new(Some(shutdown)),
                        }));
                        drop(state);
                        let _ = runtime.block_on(stopped);
                        drop(runtime);
                    }
                    Err(err) => {
                        state.complete(Err(err));
                        drop(state);
                    }
                }
            });
        match worker {
            Ok(handle) => {
                *self
                    .worker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
            }
            Err(err) => self.complete(Err(Error::internal(err.to_string()))),
        }
    }

    fn complete(&self, result: Result<RunningVm>) {
        let _ = self.result.set(result.map_err(std::sync::Mutex::new));
        self.ready.notify_waiters();
    }

    async fn wait(&self) -> Result<&Arc<VM>> {
        loop {
            let ready = self.ready.notified();
            if let Some(result) = self.result.get() {
                return result.as_ref().map(|running| &running.vm).map_err(|err| {
                    // Preserve the original, non-Clone error for the initiating compile.
                    // Later requests can still report why the one-shot startup failed.
                    let mut err = err
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let cached = Error::internal(err.to_string());
                    std::mem::replace(&mut *err, cached)
                });
            }
            ready.await;
        }
    }
}

/// An embedded Java compiler backed by the pure-Rust `ristretto_compiler` engine (`ristretto`
/// feature) and/or `OpenJDK` `javac` hosted inside `ristretto_vm::VM` (`openjdk` feature).
///
/// Call [`Self::shutdown`] when finished to stop Java daemon threads and release any VM
/// before the surrounding Tokio runtime exits.
pub struct Compiler {
    backend: CompilerBackend,
    #[cfg(feature = "ristretto")]
    error_format: ErrorFormat,
    #[cfg(feature = "ristretto")]
    color_mode: ColorMode,
    #[cfg(feature = "ristretto")]
    env_class_path: Option<String>,
    #[cfg(all(feature = "ristretto", feature = "openjdk"))]
    fallback_configuration: std::sync::Mutex<Option<Configuration>>,
    #[cfg(feature = "ristretto")]
    stderr_stream: Arc<Mutex<dyn Write + Send + Sync>>,
    #[cfg(feature = "ristretto")]
    stdout_stream: Arc<Mutex<dyn Write + Send + Sync>>,
    #[cfg(feature = "openjdk")]
    vm: Option<Arc<VM>>,
    #[cfg(all(feature = "ristretto", feature = "openjdk"))]
    fallback_vm: FallbackVm,
    #[cfg(feature = "ristretto")]
    native: Option<NativeBackendState>,
    compile_lock: Mutex<()>,
}

impl Compiler {
    /// Return a fluent [`CompilerBuilder`] for configuring and initializing a [`Compiler`].
    #[must_use]
    pub fn builder() -> CompilerBuilder {
        CompilerBuilder::new()
    }

    /// Create a compiler with the supplied [`Configuration`] using the default [`CompilerBackend`].
    ///
    /// # Errors
    ///
    /// Returns an error if the compiler backend cannot be initialized.
    #[cfg(feature = "openjdk")]
    pub async fn new(configuration: Configuration) -> Result<Self> {
        Self::with_options(
            configuration,
            CompilerBackend::default(),
            #[cfg(feature = "ristretto")]
            ErrorFormat::Classic,
            #[cfg(feature = "ristretto")]
            ColorMode::Never,
        )
        .await
    }

    #[cfg(feature = "openjdk")]
    pub(crate) async fn with_options(
        configuration: Configuration,
        backend: CompilerBackend,
        #[cfg(feature = "ristretto")] error_format: ErrorFormat,
        #[cfg(feature = "ristretto")] color_mode: ColorMode,
    ) -> Result<Self> {
        match backend {
            #[cfg(feature = "ristretto")]
            CompilerBackend::Ristretto => {
                // Match javac's default user class path. Explicit -cp arguments
                // replace this value when parsing each compilation.
                let properties = configuration.system_properties();
                let env_class_path = properties.get("env.class.path").cloned().or_else(|| {
                    (!properties.contains_key("application.home"))
                        .then(|| configuration.class_path().to_string())
                });
                let stderr_stream = configuration.stderr();
                let stdout_stream = configuration.stdout();
                let native = init_native_backend(
                    configuration.java_home().map(PathBuf::as_path),
                    configuration.java_version().map(String::as_str),
                    properties.get("user.dir").map(String::as_str),
                    error_format,
                    color_mode,
                )
                .await?;
                Ok(Self {
                    backend,
                    error_format,
                    color_mode,
                    env_class_path,
                    fallback_configuration: std::sync::Mutex::new(Some(configuration)),
                    stderr_stream,
                    stdout_stream,
                    vm: None,
                    fallback_vm: FallbackVm::new(),
                    native: Some(native),
                    compile_lock: Mutex::new(()),
                })
            }
            CompilerBackend::OpenJdk => {
                #[cfg(feature = "ristretto")]
                let env_class_path = configuration
                    .system_properties()
                    .get("env.class.path")
                    .cloned();
                #[cfg(feature = "ristretto")]
                let stderr_stream = configuration.stderr();
                #[cfg(feature = "ristretto")]
                let stdout_stream = configuration.stdout();
                let vm = boot_openjdk_vm(configuration).await?;
                Ok(Self {
                    backend,
                    #[cfg(feature = "ristretto")]
                    error_format,
                    #[cfg(feature = "ristretto")]
                    color_mode,
                    #[cfg(feature = "ristretto")]
                    env_class_path,
                    #[cfg(feature = "ristretto")]
                    fallback_configuration: std::sync::Mutex::new(None),
                    #[cfg(feature = "ristretto")]
                    stderr_stream,
                    #[cfg(feature = "ristretto")]
                    stdout_stream,
                    vm: Some(vm),
                    #[cfg(feature = "ristretto")]
                    fallback_vm: FallbackVm::new(),
                    #[cfg(feature = "ristretto")]
                    native: None,
                    compile_lock: Mutex::new(()),
                })
            }
        }
    }

    #[cfg(all(feature = "ristretto", not(feature = "openjdk")))]
    pub(crate) async fn with_native_options(
        java_home: Option<&Path>,
        java_version: Option<&str>,
        properties: &std::collections::HashMap<String, String>,
        stdout_stream: Arc<Mutex<dyn Write + Send + Sync>>,
        stderr_stream: Arc<Mutex<dyn Write + Send + Sync>>,
        error_format: ErrorFormat,
        color_mode: ColorMode,
    ) -> Result<Self> {
        let env_class_path = properties.get("env.class.path").cloned();
        let native = init_native_backend(
            java_home,
            java_version,
            properties.get("user.dir").map(String::as_str),
            error_format,
            color_mode,
        )
        .await?;
        Ok(Self {
            backend: CompilerBackend::Ristretto,
            error_format,
            color_mode,
            env_class_path,
            stderr_stream,
            stdout_stream,
            native: Some(native),
            compile_lock: Mutex::new(()),
        })
    }

    /// Create a compiler with the default configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if the default configuration or compiler backend cannot be initialized.
    pub async fn default() -> Result<Self> {
        CompilerBuilder::new().build().await
    }

    /// Return the configured [`CompilerBackend`].
    #[must_use]
    pub const fn backend(&self) -> CompilerBackend {
        self.backend
    }

    /// Borrow the compiler's VM. On native platforms, the first call on a
    /// Ristretto compiler starts the same VM used for automatic fallback.
    /// Use [`Self::try_vm`] to check for an existing VM without starting one.
    ///
    /// # Panics
    ///
    /// Panics if VM initialization fails. On WebAssembly, a synchronous
    /// call cannot start an asynchronous VM. Select [`CompilerBackend::OpenJdk`]
    /// when building the compiler there if VM access is required.
    #[cfg(feature = "openjdk")]
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "the legacy borrowing signature cannot return a VM startup error"
    )]
    pub fn vm(&self) -> &Arc<VM> {
        #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
        if self.backend == CompilerBackend::Ristretto {
            return &self
                .start_fallback_vm()
                .result
                .wait()
                .as_ref()
                .expect("failed to start compiler VM")
                .vm;
        }
        self.try_vm()
            .expect("Compiler::vm requires an initialized OpenJDK VM")
    }

    /// Borrow an already initialized VM without triggering fallback or waiting for startup.
    #[cfg(feature = "openjdk")]
    #[must_use]
    pub fn try_vm(&self) -> Option<&Arc<VM>> {
        #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
        if let Some(startup) = self.fallback_vm.get() {
            return startup
                .result
                .get()?
                .as_ref()
                .ok()
                .map(|running| &running.vm);
        }
        #[cfg(all(feature = "ristretto", target_family = "wasm"))]
        if let Some(result) = self.fallback_vm.get() {
            return result.as_ref().ok();
        }
        self.vm.as_ref()
    }

    /// Shut down the compiler and release any underlying VM.
    ///
    /// Waits for non-daemon Java threads and cancels daemon threads, which can otherwise
    /// keep the compiler's heap alive after the compiler is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if waiting for the VM's threads fails.
    #[cfg_attr(
        not(feature = "openjdk"),
        expect(
            clippy::unused_async,
            clippy::unused_async_trait_impl,
            reason = "shutdown preserves a consistent async API whether or not the openjdk feature is enabled"
        )
    )]
    pub async fn shutdown(self) -> Result<()> {
        #[cfg(feature = "openjdk")]
        {
            let mut this = self;
            #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
            if let Some(startup) = this.fallback_vm.get() {
                // An async caller may have been cancelled after starting the worker.
                let _ = startup.wait().await;
            }
            let wait_result = if let Some(vm) = this.try_vm() {
                vm.wait_for_non_daemon_threads().await
            } else {
                Ok(())
            };
            #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
            let fallback = this.fallback_vm.take();
            drop(this.vm.take());
            #[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
            if let Some(startup) = fallback {
                let stop = move || {
                    if let Some(Ok(running)) = startup.result.get()
                        && let Some(shutdown) = running
                            .shutdown
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take()
                    {
                        let _ = shutdown.send(());
                    }
                    let handle = startup
                        .worker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    drop(startup);
                    if let Some(handle) = handle {
                        let _ = handle.join();
                    }
                };
                if tokio::runtime::Handle::try_current().is_ok() {
                    let _ = tokio::task::spawn_blocking(stop).await;
                } else {
                    stop();
                }
            }
            wait_result?;
        }
        Ok(())
    }

    /// Compile Java files using `javac` command-line arguments.
    ///
    /// Calls on one compiler are serialized and run on the caller's current Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns a typed [`Error`] for every nonzero `javac` status or backend failure.
    pub async fn compile<S>(&self, arguments: &[S]) -> Result<()>
    where
        S: AsRef<OsStr> + Debug,
    {
        let _guard = self.compile_lock.lock().await;
        #[cfg(feature = "openjdk")]
        if self.backend == CompilerBackend::OpenJdk {
            let vm = self
                .vm
                .as_ref()
                .ok_or_else(|| VmError::InternalError("OpenJDK VM not initialized".to_string()))?;
            return self.compile_with_vm(vm, arguments).await;
        }

        #[cfg(feature = "ristretto")]
        {
            let Some(native) = &self.native else {
                return Err(Error::SystemError);
            };

            let mut parsed = self.base_native_options(native);
            let Some(invocation) =
                native_options(&mut parsed, arguments, false, Some(native)).transpose()
            else {
                #[cfg(feature = "openjdk")]
                {
                    let vm = self.get_or_boot_fallback_vm().await?;
                    return self.compile_with_vm(vm, arguments).await;
                }
                #[cfg(not(feature = "openjdk"))]
                {
                    self.write_stderr(OPENJDK_FALLBACK_REQUIRED_MSG).await;
                    return Err(Error::InvalidArguments);
                }
            };

            if let Some(path) = parsed.diagnostic_file.take() {
                return self
                    .compile_redirected(&path, parsed, invocation, native.default_version)
                    .await;
            }
            let invocation = match invocation {
                Ok(invocation) => invocation,
                Err(err) => {
                    self.emit_native_error(&err).await;
                    return Err(map_native_error(&err));
                }
            };
            let info = compiler_info(&parsed, native.default_version);
            if !info.is_empty() {
                self.write_stdout(&info).await;
                if parsed.source_files.is_empty() {
                    return Ok(());
                }
            }
            if parsed.source_files.is_empty() {
                self.write_stderr("error: no source files\n").await;
                return Err(Error::InvalidArguments);
            }

            let compiler = invocation
                .compiler(parsed)
                .map_err(|err| map_native_error(&err))?;
            match compiler.compile_files() {
                Ok(output) => {
                    if !output.rendered_diagnostics.is_empty() {
                        self.write_stderr(&output.rendered_diagnostics).await;
                    }
                    Ok(())
                }
                Err(err) => {
                    self.emit_native_error(&err).await;
                    Err(map_native_error(&err))
                }
            }
        }
        #[cfg(not(feature = "ristretto"))]
        {
            Err(Error::SystemError)
        }
    }

    // Open the destination before compilation so an invalid -Xstdout path
    // cannot leave class files behind. Include errors following -Xstdout.
    #[cfg(feature = "ristretto")]
    async fn compile_redirected(
        &self,
        path: &Path,
        mut parsed: CompilerOptions,
        invocation: ristretto_compiler::Result<NativeInvocation>,
        version: SourceVersion,
    ) -> Result<()> {
        if parsed.color_mode == ColorMode::Auto {
            parsed.color_mode = ColorMode::Never;
        }
        let mut file = match std::fs::File::create(path) {
            Ok(file) => file,
            Err(error) => {
                self.write_stderr(&format!("error: {}: {error}\n", path.display()))
                    .await;
                return Err(Error::InvalidArguments);
            }
        };
        if invocation.is_ok() {
            let info = compiler_info(&parsed, version);
            if let Err(error) = file.write_all(info.as_bytes()) {
                self.write_stderr(&format!("error: {error}\n")).await;
                return Err(Error::SystemError);
            }
            if !info.is_empty() && parsed.source_files.is_empty() {
                return Ok(());
            }
        }
        let result = invocation.and_then(|invocation| invocation.compiler(parsed)?.compile_files());
        let message = match &result {
            Ok(out) => out.rendered_diagnostics.as_str().into(),
            Err(err) => native_message(err),
        };
        if let Err(error) = file.write_all(message.as_bytes()) {
            self.write_stderr(&format!("error: {error}\n")).await;
            return Err(Error::SystemError);
        }
        result.map(|_| ()).map_err(|err| map_native_error(&err))
    }

    /// Compile one Java source from memory with default compiler options.
    ///
    /// # Errors
    ///
    /// Returns an error if the source does not compile or the compiler cannot be invoked.
    pub async fn compile_source<N, S>(&self, class_name: N, source: S) -> Result<CompiledClasses>
    where
        N: AsRef<str>,
        S: AsRef<str>,
    {
        self.compile_source_with_options(class_name, source, &[] as &[&str])
            .await
    }

    /// Compile one Java source from memory with compiler options.
    ///
    /// File-output options such as `-d`, `-s`, and `-h` are rejected because generated artifacts
    /// remain in memory.
    ///
    /// # Errors
    ///
    /// Returns an error if the arguments are invalid, the source does not compile, or the
    /// compiler cannot be invoked.
    pub async fn compile_source_with_options<N, S, O>(
        &self,
        class_name: N,
        source: S,
        options: &[O],
    ) -> Result<CompiledClasses>
    where
        N: AsRef<str>,
        S: AsRef<str>,
        O: AsRef<OsStr> + Debug,
    {
        let source = JavaSource::new(class_name.as_ref(), source.as_ref());
        self.compile_sources(std::slice::from_ref(&source), options)
            .await
    }

    /// Compile mutually dependent Java sources entirely in memory.
    ///
    /// File-output options such as `-d`, `-s`, and `-h` are rejected because generated artifacts
    /// remain in memory.
    ///
    /// # Errors
    ///
    /// Returns an error if the arguments are invalid, a source does not compile, or the compiler
    /// cannot be invoked.
    pub async fn compile_sources<O>(
        &self,
        sources: &[JavaSource],
        options: &[O],
    ) -> Result<CompiledClasses>
    where
        O: AsRef<OsStr> + Debug,
    {
        validate_memory_arguments(sources, options)?;

        let _guard = self.compile_lock.lock().await;
        #[cfg(feature = "openjdk")]
        if self.backend == CompilerBackend::OpenJdk {
            let vm = self
                .vm
                .as_ref()
                .ok_or_else(|| VmError::InternalError("OpenJDK VM not initialized".to_string()))?;
            return self.compile_sources_with_vm(vm, sources, options).await;
        }

        #[cfg(feature = "ristretto")]
        {
            let Some(native) = &self.native else {
                return Err(Error::SystemError);
            };

            let mut parsed = self.base_native_options(native);
            let invocation = match native_options(&mut parsed, options, true, Some(native)) {
                Ok(invocation) => invocation,
                Err(err) => {
                    self.emit_native_error(&err).await;
                    return Err(map_native_error(&err));
                }
            };

            let Some(invocation) = invocation else {
                #[cfg(feature = "openjdk")]
                {
                    let vm = self.get_or_boot_fallback_vm().await?;
                    return self.compile_sources_with_vm(vm, sources, options).await;
                }
                #[cfg(not(feature = "openjdk"))]
                {
                    self.write_stderr(OPENJDK_FALLBACK_REQUIRED_MSG).await;
                    return Err(Error::InvalidArguments);
                }
            };

            let units: Vec<SourceUnit> = sources
                .iter()
                .map(|s| SourceUnit::from_class_name(&s.class_name, s.source.as_str()))
                .collect();

            let compiler = invocation
                .compiler(parsed)
                .map_err(|err| map_native_error(&err))?;
            match compiler.compile_sources(&units) {
                Ok(output) => {
                    if !output.rendered_diagnostics.is_empty() {
                        self.write_stderr(&output.rendered_diagnostics).await;
                    }
                    Ok(CompiledClasses(output.classes))
                }
                Err(err) => {
                    self.emit_native_error(&err).await;
                    Err(map_native_error(&err))
                }
            }
        }
        #[cfg(not(feature = "ristretto"))]
        {
            Err(Error::SystemError)
        }
    }

    #[cfg(feature = "ristretto")]
    fn base_native_options(&self, native: &NativeBackendState) -> CompilerOptions {
        let mut opts = CompilerOptions {
            java_home: Some(native.java_home.clone()),
            source_version: native.default_version,
            target_version: TargetVersion(native.default_version),
            error_format: self.error_format,
            color_mode: self.color_mode,
            ..CompilerOptions::default()
        };
        if let Some(env_cp) = &self.env_class_path
            && !env_cp.is_empty()
        {
            for part in std::env::split_paths(env_cp) {
                if part.as_os_str().is_empty() {
                    opts.class_path.push(PathBuf::from("."));
                } else {
                    opts.class_path.push(part);
                }
            }
            opts.use_default_class_path = false;
        }
        opts
    }

    #[cfg(all(feature = "ristretto", feature = "openjdk"))]
    fn take_fallback_configuration(&self) -> Result<Configuration> {
        self.fallback_configuration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .ok_or_else(|| {
                Error::internal("fallback VM configuration already consumed".to_string())
            })
    }

    #[cfg(all(
        feature = "ristretto",
        feature = "openjdk",
        not(target_family = "wasm")
    ))]
    fn start_fallback_vm(&self) -> &VmStartup {
        self.fallback_vm.get_or_init(|| {
            let startup = Arc::new(VmStartup::default());
            match self.take_fallback_configuration() {
                Ok(configuration) => startup.start(configuration),
                Err(err) => startup.complete(Err(err)),
            }
            startup
        })
    }

    #[cfg(all(
        feature = "ristretto",
        feature = "openjdk",
        not(target_family = "wasm")
    ))]
    async fn get_or_boot_fallback_vm(&self) -> Result<&Arc<VM>> {
        self.start_fallback_vm().wait().await
    }

    #[cfg(all(feature = "ristretto", feature = "openjdk", target_family = "wasm"))]
    async fn get_or_boot_fallback_vm(&self) -> Result<&Arc<VM>> {
        let result = self
            .fallback_vm
            .get_or_init(|| async {
                match self.take_fallback_configuration() {
                    Ok(configuration) => boot_openjdk_vm(configuration).await,
                    Err(err) => Err(err),
                }
                .map_err(std::sync::Mutex::new)
            })
            .await;
        result.as_ref().map_err(|err| {
            let mut err = err
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cached = Error::internal(err.to_string());
            std::mem::replace(&mut *err, cached)
        })
    }

    #[cfg(feature = "openjdk")]
    async fn compile_with_vm<S>(&self, vm: &Arc<VM>, arguments: &[S]) -> Result<()>
    where
        S: AsRef<OsStr> + Debug,
    {
        let arguments = vm.to_object(arguments).await?;
        let result = vm
            .try_invoke(
                JAVAC_MAIN_CLASS,
                JAVAC_COMPILE_METHOD,
                std::slice::from_ref(&arguments),
            )
            .await?;
        let exit_code = result.as_i32().map_err(VmError::from)?;
        Error::from_exit_code(exit_code)
    }

    #[cfg(feature = "openjdk")]
    async fn compile_sources_with_vm<O>(
        &self,
        vm: &Arc<VM>,
        sources: &[JavaSource],
        options: &[O],
    ) -> Result<CompiledClasses>
    where
        O: AsRef<OsStr> + Debug,
    {
        let class_names = sources
            .iter()
            .map(|source| source.class_name.as_str())
            .collect::<Vec<_>>();
        let source_text = sources
            .iter()
            .map(|source| source.source.as_str())
            .collect::<Vec<_>>();
        let class_names = vm.to_object(class_names.as_slice()).await?;
        let source_text = vm.to_object(source_text.as_slice()).await?;
        let options = vm.to_object(options).await?;
        let result = vm
            .try_invoke(
                BRIDGE_CLASS,
                BRIDGE_COMPILE_METHOD,
                &[class_names, source_text, options],
            )
            .await?;
        parse_bridge_result(&result)
    }

    #[cfg(feature = "ristretto")]
    async fn emit_native_error(&self, err: &NativeError) {
        self.write_stderr(&native_message(err)).await;
    }

    #[cfg(feature = "ristretto")]
    async fn write_stderr(&self, text: &str) {
        let mut guard = self.stderr_stream.lock().await;
        let _ = guard.write_all(text.as_bytes());
        let _ = guard.flush();
    }

    #[cfg(feature = "ristretto")]
    async fn write_stdout(&self, text: &str) {
        let mut guard = self.stdout_stream.lock().await;
        let _ = guard.write_all(text.as_bytes());
        let _ = guard.flush();
    }
}

#[cfg(feature = "ristretto")]
async fn init_native_backend(
    java_home: Option<&Path>,
    java_version: Option<&str>,
    user_dir: Option<&str>,
    error_format: ErrorFormat,
    color_mode: ColorMode,
) -> Result<NativeBackendState> {
    let (java_home, default_version) = resolve_native_jdk(java_home, java_version).await?;
    let base_opts = CompilerOptions {
        java_home: Some(java_home.clone()),
        source_version: default_version,
        target_version: TargetVersion(default_version),
        error_format,
        color_mode,
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let base_classpath = Arc::new(
        ClassPathIndex::from_options(&base_opts).map_err(|e| Error::internal(e.to_string()))?,
    );
    Ok(NativeBackendState {
        java_home,
        user_dir: PathBuf::from(user_dir.unwrap_or_default()),
        default_version,
        base_classpath,
    })
}

#[cfg(all(feature = "ristretto", not(feature = "openjdk")))]
const OPENJDK_FALLBACK_REQUIRED_MSG: &str = "error: these options require the OpenJDK compiler backend (enable the `openjdk` Cargo feature)\n";

#[cfg(feature = "ristretto")]
fn compiler_info(options: &CompilerOptions, version: SourceVersion) -> String {
    let mut info = if options.print_version {
        format!("javac {version} (Ristretto)\n")
    } else {
        String::new()
    };
    if options.print_help {
        info.push_str(JAVAC_HELP_TEXT);
    }
    if let Some(code_str) = &options.explain_code
        && let Some(code) = crate::DiagnosticCode::from_str_code(code_str)
    {
        info.push_str(code.explain());
        info.push('\n');
    }
    info
}

#[cfg(all(feature = "ristretto", feature = "openjdk"))]
const JAVAC_HELP_TEXT: &str = "Usage: javac <options> <source files>\n  --backend=ristretto|openjdk   Select compiler backend (default: ristretto)\n  --error-format=classic|annotated  Select diagnostic format (default: classic)\n  --color=auto|always|never     Control ANSI color in diagnostics\n  --explain=<code>              Explain a diagnostic code (e.g., J0200)\n  -d <directory>                Specify where to place generated class files\n  -cp, -classpath <path>        Specify where to find user class files\n  -sourcepath <path>            Specify where to find input source files\n  -h <directory>                Specify where to place generated native header files\n  --release <release>           Compile for the specified Java SE release\n  -source <release>             Provide source compatibility with specified release\n  -target <release>             Generate class files suitable for specified release\n  -g[:lines,vars,source|none]   Generate debugging info\n  -version                      Version information\n";

#[cfg(all(feature = "ristretto", not(feature = "openjdk")))]
const JAVAC_HELP_TEXT: &str = "Usage: javac <options> <source files>\n  --backend=ristretto           Select compiler backend (default: ristretto)\n  --error-format=classic|annotated  Select diagnostic format (default: classic)\n  --color=auto|always|never     Control ANSI color in diagnostics\n  --explain=<code>              Explain a diagnostic code (e.g., J0200)\n  -d <directory>                Specify where to place generated class files\n  -cp, -classpath <path>        Specify where to find user class files\n  -sourcepath <path>            Specify where to find input source files\n  -h <directory>                Specify where to place generated native header files\n  --release <release>           Compile for the specified Java SE release\n  -source <release>             Provide source compatibility with specified release\n  -target <release>             Generate class files suitable for specified release\n  -g[:lines,vars,source|none]   Generate debugging info\n  -version                      Version information\n";

#[cfg(feature = "openjdk")]
async fn boot_openjdk_vm(mut configuration: Configuration) -> Result<Arc<VM>> {
    if let Some(tools_jar) = java8_tools_jar(&configuration).await? {
        configuration.prepend_bootstrap_class_path(tools_jar);
    }
    let vm = VM::new(configuration).await?;
    register_bridge_classes(&vm).await?;
    Ok(vm)
}

/// Synchronous CLI fast-path for `CompilerBackend::Ristretto` when a local JDK is cached and no
/// JVM annotation processors or compiler plugins are requested, avoiding Tokio runtime boot.
///
/// Returns `None` if asynchronous JDK download or `OpenJDK` VM fallback is required.
#[cfg(feature = "ristretto")]
#[doc(hidden)]
pub fn try_compile_cli_sync<S>(
    arguments: &[S],
    java_version: Option<&str>,
    env_class_path: Option<&str>,
    error_format: ErrorFormat,
    color_mode: ColorMode,
) -> Option<Result<()>>
where
    S: AsRef<OsStr>,
{
    let (java_home, default_version) = resolve_cached_native_jdk_sync(java_version)?;

    let mut base_opts = CompilerOptions {
        java_home: Some(java_home),
        source_version: default_version,
        target_version: TargetVersion(default_version),
        error_format,
        color_mode,
        ..CompilerOptions::default()
    };
    if let Some(env_cp) = env_class_path
        && !env_cp.is_empty()
    {
        for part in std::env::split_paths(env_cp) {
            if part.as_os_str().is_empty() {
                base_opts.class_path.push(PathBuf::from("."));
            } else {
                base_opts.class_path.push(part);
            }
        }
        base_opts.use_default_class_path = false;
    }

    let invocation = match native_options(&mut base_opts, arguments, false, None) {
        Ok(invocation) => invocation,
        Err(_) if base_opts.diagnostic_file.is_some() => return None,
        Err(err) => {
            let mut stderr = std::io::stderr();
            let _ = stderr.write_all(native_message(&err).as_bytes());
            let _ = stderr.flush();
            return Some(Err(map_native_error(&err)));
        }
    };

    let Some(invocation) = invocation else {
        #[cfg(feature = "openjdk")]
        return None;
        #[cfg(not(feature = "openjdk"))]
        {
            let mut stderr = std::io::stderr();
            let _ = stderr.write_all(OPENJDK_FALLBACK_REQUIRED_MSG.as_bytes());
            let _ = stderr.flush();
            return Some(Err(Error::InvalidArguments));
        }
    };

    let parsed = base_opts;
    if parsed.diagnostic_file.is_some() {
        return None;
    }
    let info = compiler_info(&parsed, default_version);
    if !info.is_empty() {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(info.as_bytes());
        let _ = stdout.flush();
        if parsed.source_files.is_empty() {
            return Some(Ok(()));
        }
    }

    if parsed.source_files.is_empty() {
        let mut stderr = std::io::stderr();
        let _ = stderr.write_all(b"error: no source files\n");
        let _ = stderr.flush();
        return Some(Err(Error::InvalidArguments));
    }

    let compiler = match invocation.compiler(parsed) {
        Ok(c) => c,
        Err(err) => {
            let mut stderr = std::io::stderr();
            let _ = stderr.write_all(format!("error: {err}\n").as_bytes());
            let _ = stderr.flush();
            return Some(Err(map_native_error(&err)));
        }
    };

    match compiler.compile_files_fast_exit() {
        Ok(rendered) => {
            if !rendered.is_empty() {
                let mut stderr = std::io::stderr();
                let _ = stderr.write_all(rendered.as_bytes());
                let _ = stderr.flush();
            }
            #[expect(
                clippy::mem_forget,
                reason = "one-shot CLI fast path skips ClassPathIndex teardown right before process exit"
            )]
            std::mem::forget(compiler);
            Some(Ok(()))
        }
        Err(err) => {
            let mut stderr = std::io::stderr();
            let _ = stderr.write_all(native_message(&err).as_bytes());
            let _ = stderr.flush();
            #[expect(
                clippy::mem_forget,
                reason = "one-shot CLI fast path skips ClassPathIndex teardown right before process exit"
            )]
            std::mem::forget(compiler);
            Some(Err(map_native_error(&err)))
        }
    }
}

#[cfg(feature = "ristretto")]
fn native_message(err: &NativeError) -> std::borrow::Cow<'_, str> {
    match err {
        NativeError::CompilationFailed { rendered, .. } => rendered.as_str().into(),
        other => format!("error: {other}\n").into(),
    }
}

#[cfg(feature = "ristretto")]
fn map_native_error(err: &NativeError) -> Error {
    match err {
        NativeError::CompilationFailed { .. } => Error::CompilationFailed,
        NativeError::InvalidOption(_) | NativeError::InvalidVersion(_) => Error::InvalidArguments,
        // Archive format failures are bad compiler inputs. Preserve system
        // errors for underlying filesystem I/O failures.
        NativeError::Zip(error) if std::error::Error::source(error).is_none() => {
            Error::InvalidArguments
        }
        NativeError::Io {
            path: Some(path),
            source,
        } if source.kind() == std::io::ErrorKind::NotFound
            && path.extension().is_some_and(|ext| ext == "java") =>
        {
            Error::InvalidArguments
        }
        _ => Error::SystemError,
    }
}

impl Debug for Compiler {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Compiler");
        s.field("backend", &self.backend);
        #[cfg(feature = "ristretto")]
        s.field("error_format", &self.error_format);
        s.finish_non_exhaustive()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn test_backend_parsing_matches_enabled_features() {
        #[cfg(feature = "ristretto")]
        assert_eq!(
            CompilerBackend::from_str("ristretto"),
            Ok(CompilerBackend::Ristretto)
        );
        #[cfg(not(feature = "ristretto"))]
        assert!(
            CompilerBackend::from_str("ristretto")
                .unwrap_err()
                .contains("ristretto")
        );

        #[cfg(feature = "openjdk")]
        {
            assert_eq!(
                CompilerBackend::from_str("openjdk"),
                Ok(CompilerBackend::OpenJdk)
            );
            assert_eq!(
                CompilerBackend::from_str("jdk"),
                Ok(CompilerBackend::OpenJdk)
            );
        }
        #[cfg(not(feature = "openjdk"))]
        {
            assert!(
                CompilerBackend::from_str("openjdk")
                    .unwrap_err()
                    .contains("openjdk")
            );
            assert!(
                CompilerBackend::from_str("jdk")
                    .unwrap_err()
                    .contains("openjdk")
            );
        }

        assert!(CompilerBackend::from_str("bogus").is_err());
    }

    #[cfg(feature = "openjdk")]
    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts compiler VM cleanup"
    )]
    async fn test_shutdown_releases_compiler_vm() -> Result<()> {
        for interpreted in [true, false] {
            let compiler = Compiler::builder()
                .backend(CompilerBackend::OpenJdk)
                .interpreted(interpreted)
                .build()
                .await?;
            compiler
                .compile_source("Shutdown", "public class Shutdown {}")
                .await?;
            let vm = Arc::downgrade(
                compiler
                    .try_vm()
                    .expect("OpenJdk backend exposes its underlying VM"),
            );
            compiler.shutdown().await?;
            assert!(vm.upgrade().is_none(), "compiler VM survived shutdown");
        }
        Ok(())
    }

    #[cfg(feature = "ristretto")]
    #[tokio::test(flavor = "current_thread")]
    #[expect(clippy::panic_in_result_fn, reason = "test asserts Ristretto backend")]
    async fn test_ristretto_backend_has_no_vm() -> Result<()> {
        let compiler = Compiler::builder()
            .java_version("25")
            .add_system_property("env.class.path", ".")
            .build()
            .await?;
        assert!(format!("{compiler:?}").contains("Compiler"));
        assert_eq!(compiler.backend(), CompilerBackend::Ristretto);
        #[cfg(feature = "openjdk")]
        assert!(compiler.try_vm().is_none());
        compiler.compile(&["-version"]).await?;
        compiler.compile(&["-help"]).await?;
        assert!(matches!(
            compiler.compile(&[] as &[&str]).await,
            Err(Error::InvalidArguments)
        ));
        let classes = compiler
            .compile_source(
                "Fast",
                "public class Fast { public static int v() { return 7; } }",
            )
            .await?;
        assert!(classes.get("Fast").is_some());

        let dir = tempfile::tempdir().expect("tempdir");
        let proc_src = dir.path().join("ProcFallback.java");
        std::fs::write(&proc_src, "public class ProcFallback {}").expect("write");
        let proc_out = dir.path().join("proc_out");
        std::fs::create_dir_all(&proc_out).expect("mkdir");
        let proc_args = [
            "-proc:full",
            "-d",
            proc_out.to_str().expect("utf8"),
            proc_src.to_str().expect("utf8"),
        ];

        #[cfg(feature = "openjdk")]
        {
            // Exercise automatic OpenJDK VM fallback when `-proc:full` is passed to Ristretto backend
            compiler.compile(&proc_args).await?;
            assert!(proc_out.join("ProcFallback.class").is_file());

            let preview_src = dir.path().join("Preview.java");
            std::fs::write(
                &preview_src,
                "
                class Preview {
                    static int f(boolean b) { return switch(b) {case true -> 1; default -> 0;}; }
                    static int g(long x) { return switch(x) {case 1L -> 2; default -> 0;}; }
                    public static void main(String[] args) { System.out.print(f(true) + g(1L)); }
                }",
            )
            .expect("preview source");
            compiler
                .compile(&[
                    "--enable-preview",
                    "--source",
                    "25",
                    "-d",
                    proc_out.to_str().expect("utf8"),
                    preview_src.to_str().expect("utf8"),
                ])
                .await?;
            let bytes = std::fs::read(proc_out.join("Preview.class")).expect("preview class");
            assert_eq!(bytes.get(4..8), Some([255, 255, 0, 69].as_slice()));
            let jdk = &compiler.native.as_ref().expect("native compiler").java_home;
            let java = jdk
                .join("bin")
                .join(format!("java{}", std::env::consts::EXE_SUFFIX));
            let result = std::process::Command::new(java)
                .args(["--enable-preview", "-Xverify:all", "-cp"])
                .arg(&proc_out)
                .arg("Preview")
                .output()
                .expect("execute preview");
            assert!(result.status.success(), "{result:?}");
            assert_eq!(result.stdout, b"3");
        }

        #[cfg(not(feature = "openjdk"))]
        {
            // Without the `openjdk` feature, annotation processing and preview fallbacks fail clearly.
            assert!(matches!(
                compiler.compile(&proc_args).await,
                Err(Error::InvalidArguments)
            ));
            assert!(matches!(
                compiler
                    .compile_source_with_options(
                        "Preview",
                        "class Preview {}",
                        &["--enable-preview", "--source", "25"]
                    )
                    .await,
                Err(Error::InvalidArguments)
            ));
        }

        // Exercise explicit `java_home` resolution in `resolve_native_jdk`
        if let Some(native) = &compiler.native {
            let explicit = Compiler::builder()
                .java_home(native.java_home.clone())
                .build()
                .await?;
            explicit.shutdown().await?;
        }

        compiler.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts compiler serialization and exit status"
    )]
    async fn compile_calls_observe_the_same_lock() -> Result<()> {
        let compiler = Compiler::default().await?;
        {
            let guard = compiler.compile_lock.lock().await;
            let mut file = std::pin::pin!(compiler.compile(&["Missing.java"]));
            let mut memory = std::pin::pin!(compiler.compile_source("Main", "class Main {}"));
            std::future::poll_fn(|cx| {
                assert!(file.as_mut().poll(cx).is_pending());
                assert!(memory.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            drop(guard);
            assert!(matches!(file.await, Err(Error::InvalidArguments)));
            memory.await?;
        }
        compiler.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts missing file status"
    )]
    async fn missing_source_is_invalid_argument() -> Result<()> {
        let compiler = Compiler::default().await?;
        assert!(matches!(
            compiler.compile(&["Missing.java"]).await,
            Err(Error::InvalidArguments)
        ));
        compiler.shutdown().await?;
        Ok(())
    }

    #[cfg(feature = "ristretto")]
    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts explain handling and in-memory rejections"
    )]
    async fn explain_via_api_and_in_memory_reject_cli_only_flags() -> Result<()> {
        let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
        let compiler = Compiler::builder()
            .java_version("25")
            .stdout(stdout.clone())
            .stderr(stderr.clone())
            .build()
            .await?;

        compiler.compile(&["--explain=J0200"]).await?;
        assert!(String::from_utf8_lossy(&stdout.lock().await).starts_with("J0200:"));

        assert!(matches!(
            compiler.compile(&["--explain", "J9999"]).await,
            Err(Error::InvalidArguments)
        ));
        assert!(String::from_utf8_lossy(&stderr.lock().await).contains("unknown diagnostic code"));

        for options in [
            &["-X"][..],
            &["--help-extra"],
            &["--help-lint"],
            &["--explain=J0200"],
            &["-Xstdout", "diag.txt"],
        ] {
            let result = compiler
                .compile_source_with_options("T", "class T {}", options)
                .await;
            assert!(
                matches!(result, Err(Error::InvalidArguments)),
                "{options:?}: {result:?}"
            );
        }
        #[cfg(feature = "openjdk")]
        assert!(
            compiler.try_vm().is_none(),
            "in-memory CLI-only options must not boot the fallback VM"
        );
        compiler.shutdown().await?;
        Ok(())
    }

    #[cfg(feature = "ristretto")]
    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts raw positional class name and -Xstdout color suppression"
    )]
    async fn user_dir_raw_class_name_and_redirected_color_auto() -> Result<()> {
        let tmp = tempfile::tempdir().expect("tempdir");
        let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
        let compiler = Compiler::builder()
            .java_version("25")
            .error_format(ErrorFormat::Annotated)
            .color_mode(ColorMode::Auto)
            .add_system_property("user.dir", tmp.path().to_string_lossy())
            .stderr(stderr.clone())
            .build()
            .await?;

        let result = compiler.compile(&["pkg.T"]).await;
        assert!(matches!(result, Err(Error::CompilationFailed)));
        let err_text = String::from_utf8_lossy(&stderr.lock().await).into_owned();
        assert!(
            err_text.contains("Class names, 'pkg.T', are only accepted"),
            "{err_text}"
        );

        std::fs::write(
            tmp.path().join("Bad.java"),
            "class Bad { int x = \"oops\"; }\n",
        )
        .expect("write");
        let redirected = compiler
            .compile(&["-Xstdout", "diag.txt", "Bad.java"])
            .await;
        assert!(matches!(redirected, Err(Error::CompilationFailed)));
        let diag = std::fs::read_to_string(tmp.path().join("diag.txt")).expect("diag");
        assert!(diag.contains("error[J0210]"), "{diag}");
        assert!(!diag.contains("\x1b["), "unexpected ANSI escapes: {diag:?}");

        compiler.shutdown().await?;
        Ok(())
    }

    #[cfg(feature = "ristretto")]
    #[test]
    fn native_invocation_error_mapping_and_sync_env_cp() {
        use std::io::{Error as IoError, ErrorKind};

        let no_cp = NativeInvocation {
            warnings: Vec::new(),
            classpath: None,
        };
        assert!(matches!(
            no_cp.compiler(CompilerOptions::default()),
            Err(NativeError::InvalidOption(_))
        ));

        // Positional class name with a service processor on classpath on JDK < 23 triggers JVM fallback
        let proc_dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(proc_dir.path().join("META-INF/services")).expect("mkdir");
        std::fs::write(
            proc_dir
                .path()
                .join("META-INF/services/javax.annotation.processing.Processor"),
            "example.MyProcessor\n",
        )
        .expect("write service");
        let mut opts17 = CompilerOptions {
            source_version: SourceVersion::Java17,
            target_version: TargetVersion(SourceVersion::Java17),
            ..CompilerOptions::default()
        };
        assert!(
            native_options(
                &mut opts17,
                &["-cp", proc_dir.path().to_str().expect("utf8"), "pkg.T"],
                false,
                None,
            )
            .expect("native_options")
            .is_none()
        );

        let io_none = NativeError::Io {
            path: None,
            source: IoError::other("disk error"),
        };
        assert!(matches!(map_native_error(&io_none), Error::SystemError));
        let io_non_java = NativeError::Io {
            path: Some(PathBuf::from("file.txt")),
            source: IoError::new(ErrorKind::NotFound, "missing"),
        };
        assert!(matches!(map_native_error(&io_non_java), Error::SystemError));

        let sync_res = try_compile_cli_sync(
            &["-version"],
            Some("25"),
            Some(":."),
            ErrorFormat::Classic,
            ColorMode::Never,
        );
        assert!(matches!(sync_res, Some(Ok(()))));
    }

    #[cfg(feature = "ristretto")]
    #[tokio::test(flavor = "current_thread")]
    async fn native_in_memory_warnings_and_redirected_output_errors() {
        let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
        let compiler_empty_cp = Compiler::builder()
            .java_version("25")
            .add_system_property("env.class.path", "")
            .stderr(stderr.clone())
            .build()
            .await
            .expect("compiler_empty_cp");
        compiler_empty_cp
            .compile(&["-version"])
            .await
            .expect("version");
        compiler_empty_cp.shutdown().await.expect("shutdown");

        let compiler = Compiler::builder()
            .java_version("25")
            .add_system_property("env.class.path", ":.")
            .stderr(stderr.clone())
            .build()
            .await
            .expect("compiler");

        assert!(matches!(
            compiler
                .compile_source_with_options("T", "class T {}", &["Extra.java"])
                .await,
            Err(Error::InvalidArguments)
        ));
        assert!(matches!(
            compiler
                .compile_source_with_options("T", "class T {}", &["-d=out"])
                .await,
            Err(Error::InvalidArguments)
        ));

        stderr.lock().await.clear();
        let classes = compiler
            .compile_source_with_options("WarnOnly", "class WarnOnly {}", &["--release", "8"])
            .await
            .expect("compile with warning");
        assert!(classes.get("WarnOnly").is_some());
        assert_ne!(
            stderr.lock().await.len(),
            0,
            "expected warning diagnostics on stderr"
        );

        let tmp = tempfile::tempdir().expect("tempdir");
        let dir_str = tmp.path().to_str().expect("utf8");
        assert!(matches!(
            compiler.compile(&["-Xstdout", dir_str, "-version"]).await,
            Err(Error::InvalidArguments)
        ));

        let ver_log = tmp.path().join("ver.txt");
        compiler
            .compile(&["-Xstdout", ver_log.to_str().expect("utf8"), "-version"])
            .await
            .expect("redirected version");
        assert!(
            std::fs::read_to_string(&ver_log)
                .expect("read ver")
                .contains("javac ")
        );

        let dev_full = Path::new("/dev/full");
        if dev_full.exists() {
            assert!(matches!(
                compiler
                    .compile(&["-Xstdout", "/dev/full", "-version"])
                    .await,
                Err(Error::SystemError)
            ));
            let bad_src = tmp.path().join("BadFull.java");
            std::fs::write(&bad_src, "class BadFull { int x = \"no\"; }\n").expect("write");
            assert!(matches!(
                compiler
                    .compile(&["-Xstdout", "/dev/full", bad_src.to_str().expect("utf8")])
                    .await,
                Err(Error::SystemError)
            ));
        }

        compiler.shutdown().await.expect("shutdown");
    }

    #[cfg(all(feature = "ristretto", feature = "openjdk"))]
    #[tokio::test(flavor = "current_thread")]
    async fn fallback_vm_startup_failure_and_defensive_none_states() {
        use ristretto_vm::ConfigurationBuilder;

        // 1. VmStartup failure caches error across repeated wait() calls
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing_home = tmp.path().join("no_such_jdk");
        let bad_cfg = ConfigurationBuilder::new()
            .java_home(missing_home)
            .build()
            .expect("bad_cfg");
        let startup = Arc::new(VmStartup::default());
        startup.start(bad_cfg);
        let first_err = startup.wait().await.unwrap_err();
        let second_err = startup.wait().await.unwrap_err();
        assert_ne!(first_err.to_string(), "");
        assert_ne!(second_err.to_string(), "");

        // 2. take_fallback_configuration called twice and start_fallback_vm after consumption,
        // plus shutdown executed outside a Tokio runtime.
        let compiler = Compiler::builder()
            .java_version("25")
            .build()
            .await
            .expect("compiler");
        let _cfg = compiler
            .take_fallback_configuration()
            .expect("first take succeeds");
        assert!(compiler.take_fallback_configuration().is_err());
        assert!(compiler.get_or_boot_fallback_vm().await.is_err());
        // Shut down outside any Tokio runtime (hits `else { stop(); }` and `startup.result = Err`)
        std::thread::spawn(move || {
            use std::future::Future;
            use std::task::{Context, Poll, Waker};
            let waker = Waker::noop();
            let mut cx = Context::from_waker(waker);
            let mut fut = std::pin::pin!(compiler.shutdown());
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        })
        .join()
        .expect("shutdown thread");

        // 3. Defensive None states on OpenJdk (vm: None) and Ristretto (native: None)
        let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
        let uninit_jdk = Compiler {
            backend: CompilerBackend::OpenJdk,
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            env_class_path: None,
            fallback_configuration: std::sync::Mutex::new(None),
            stderr_stream: stderr.clone(),
            stdout_stream: stdout.clone(),
            vm: None,
            fallback_vm: FallbackVm::new(),
            native: None,
            compile_lock: Mutex::new(()),
        };
        assert!(uninit_jdk.compile(&["-version"]).await.is_err());
        assert!(uninit_jdk.compile_source("T", "class T {}").await.is_err());

        let uninit_native = Compiler {
            backend: CompilerBackend::Ristretto,
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            env_class_path: None,
            fallback_configuration: std::sync::Mutex::new(None),
            stderr_stream: stderr,
            stdout_stream: stdout,
            vm: None,
            fallback_vm: FallbackVm::new(),
            native: None,
            compile_lock: Mutex::new(()),
        };
        assert!(matches!(
            uninit_native.compile(&["-version"]).await,
            Err(Error::SystemError)
        ));
        assert!(matches!(
            uninit_native.compile_source("T", "class T {}").await,
            Err(Error::SystemError)
        ));
    }
}
