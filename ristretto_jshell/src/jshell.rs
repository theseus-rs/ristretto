//! Embedded `JShell` runner backed by `OpenJDK`'s `JavaShellToolBuilder` on `ristretto_vm`.

use crate::error::JShellError;
use crate::options::{JShellOptions, ensure_default_execution};
use ristretto_vm::{Configuration, ConfigurationBuilder, Error, Reference, VM, Value};
use std::ffi::OsStr;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;
use tokio::sync::Mutex;

const TOOL_BUILDER_INTERFACE: &str = "jdk.jshell.tool.JavaShellToolBuilder";
const BUILDER_FACTORY_METHOD: &str = "builder()Ljdk/jshell/tool/JavaShellToolBuilder;";
const IN_METHOD: &str =
    "in(Ljava/io/InputStream;Ljava/io/InputStream;)Ljdk/jshell/tool/JavaShellToolBuilder;";
const OUT_METHOD: &str = "out(Ljava/io/PrintStream;)Ljdk/jshell/tool/JavaShellToolBuilder;";
const ERR_METHOD: &str = "err(Ljava/io/PrintStream;)Ljdk/jshell/tool/JavaShellToolBuilder;";
const PERSISTENCE_MAP_METHOD: &str =
    "persistence(Ljava/util/Map;)Ljdk/jshell/tool/JavaShellToolBuilder;";
const INTERACTIVE_TERMINAL_NAME: &str = "interactiveTerminal";
const INTERACTIVE_TERMINAL_DESCRIPTOR: &str = "(Z)Ljdk/jshell/tool/JavaShellToolBuilder;";
const INTERACTIVE_TERMINAL_METHOD: &str =
    "interactiveTerminal(Z)Ljdk/jshell/tool/JavaShellToolBuilder;";
const WINDOW_SIZE_NAME: &str = "windowSize";
const WINDOW_SIZE_DESCRIPTOR: &str = "(II)Ljdk/jshell/tool/JavaShellToolBuilder;";
const WINDOW_SIZE_METHOD: &str = "windowSize(II)Ljdk/jshell/tool/JavaShellToolBuilder;";
const START_METHOD: &str = "start([Ljava/lang/String;)I";

/// Captured output and exit status from [`JShell::eval_script`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JShellOutput {
    /// Captured standard output (command feedback, console output, and user snippet `System.out`).
    pub stdout: String,
    /// Captured standard error (tool errors and user snippet `System.err`).
    pub stderr: String,
    /// Exit status returned by `JavaShellToolBuilder.start`.
    pub exit_code: i32,
}

impl JShellOutput {
    /// Returns `true` when `exit_code == 0`.
    #[must_use]
    pub fn is_success(&self) -> bool {
        self.exit_code == 0
    }
}

/// An embedded `jshell` session runner hosted on [`ristretto_vm::VM`].
///
/// Invokes `OpenJDK`'s `jdk.jshell.tool.JavaShellToolBuilder` directly inside the Ristretto VM and
/// automatically injects `--execution local` unless the caller supplies an explicit `--execution`
/// specification.
///
/// Call [`Self::shutdown`] when finished to stop Java daemon threads and release the VM before
/// the surrounding Tokio runtime exits.
pub struct JShell {
    vm: Arc<VM>,
    run_lock: Mutex<()>,
}

impl JShell {
    /// Create a `JShell` runner with the supplied VM configuration.
    ///
    /// # Errors
    ///
    /// Returns [`JShellError::Vm`] if the VM cannot be initialized.
    pub async fn new(configuration: Configuration) -> Result<Self, JShellError> {
        let vm = VM::new(configuration).await?;
        Ok(Self {
            vm,
            run_lock: Mutex::new(()),
        })
    }

    /// Create a `JShell` runner with the default VM configuration.
    ///
    /// # Errors
    ///
    /// Returns [`JShellError::Vm`] if the default configuration or VM cannot be initialized.
    pub async fn default() -> Result<Self, JShellError> {
        let configuration = ConfigurationBuilder::new().build()?;
        Self::new(configuration).await
    }

    /// Return a shared reference to the underlying [`VM`].
    #[must_use]
    pub fn vm(&self) -> &Arc<VM> {
        &self.vm
    }

    /// Shut down the runner and release its VM.
    ///
    /// Waits for non-daemon Java threads and cancels daemon threads, which can otherwise keep the
    /// VM's heap alive after the runner is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`JShellError::Vm`] if waiting for the VM's threads fails.
    pub async fn shutdown(self) -> Result<(), JShellError> {
        self.vm.wait_for_non_daemon_threads().await?;
        Ok(())
    }

    /// Run `jshell` with raw command-line arguments using the VM's configured standard streams.
    ///
    /// Automatically prepends `--execution local` unless an explicit `--execution` flag is already
    /// present in `arguments`. Calls on one `JShell` instance are serialized.
    ///
    /// # Errors
    ///
    /// Returns [`JShellError::ExecutionFailed`] on a non-zero exit code or [`JShellError::Vm`] if
    /// invoking `JavaShellToolBuilder` fails.
    pub async fn run<S>(&self, arguments: &[S]) -> Result<(), JShellError>
    where
        S: AsRef<OsStr> + Debug,
    {
        let _guard = self.run_lock.lock().await;
        let effective_args = ensure_default_execution(arguments);
        let builder = self.new_tool_builder().await?;
        let exit_code = self.start_builder(builder, &effective_args).await?;
        JShellError::from_exit_code(exit_code)
    }

    /// Run `jshell` with typed [`JShellOptions`] using the VM's configured standard streams.
    ///
    /// Applies `interactive_terminal` and `window_size` on `JavaShellToolBuilder` when supported
    /// by the active JDK, then invokes `start(...)` with the rendered options.
    ///
    /// # Errors
    ///
    /// Returns [`JShellError::ExecutionFailed`] on a non-zero exit code or [`JShellError::Vm`] if
    /// invoking `JavaShellToolBuilder` fails.
    pub async fn run_with_options(&self, options: &JShellOptions) -> Result<(), JShellError> {
        let _guard = self.run_lock.lock().await;
        let raw_args = options.to_arguments();
        let effective_args = ensure_default_execution(&raw_args);
        let mut builder = self.new_tool_builder().await?;
        builder = self
            .configure_terminal_options(builder, options.interactive_terminal, options.window_size)
            .await?;
        let exit_code = self.start_builder(builder, &effective_args).await?;
        JShellError::from_exit_code(exit_code)
    }

    /// Evaluate a script of `JShell` snippets and slash commands programmatically and capture
    /// stdout, stderr, and the exit code.
    ///
    /// Runs against an isolated in-memory persistence map so programmatic evaluations neither read
    /// from nor modify the host user's `JShell` preferences. By default sets
    /// `interactiveTerminal(false)` unless `options.interactive_terminal` explicitly overrides it.
    ///
    /// # Errors
    ///
    /// Returns [`JShellError::Vm`] if constructing the Java I/O streams or invoking
    /// `JavaShellToolBuilder` fails. A non-zero `JShell` exit status is returned inside
    /// [`JShellOutput::exit_code`] rather than as an `Err`.
    pub async fn eval_script(
        &self,
        script: &str,
        options: &JShellOptions,
    ) -> Result<JShellOutput, JShellError> {
        let _guard = self.run_lock.lock().await;
        let raw_args = options.to_arguments();
        let effective_args = ensure_default_execution(&raw_args);
        let streams = self.create_captured_streams(script).await?;
        let persistence_map = self
            .vm
            .object("java.util.HashMap", "", &[] as &[Value])
            .await?;

        let mut builder = self.new_tool_builder().await?;
        let builder_class = builder_class_name(&builder)?;
        builder = self
            .vm
            .try_invoke(
                &builder_class,
                IN_METHOD,
                &[builder, streams.input, Value::Object(None)],
            )
            .await?;
        builder = self
            .vm
            .try_invoke(
                &builder_class,
                OUT_METHOD,
                &[builder, streams.stdout_stream.clone()],
            )
            .await?;
        builder = self
            .vm
            .try_invoke(
                &builder_class,
                ERR_METHOD,
                &[builder, streams.stderr_stream.clone()],
            )
            .await?;
        builder = self
            .vm
            .try_invoke(
                &builder_class,
                PERSISTENCE_MAP_METHOD,
                &[builder, persistence_map],
            )
            .await?;
        let interactive = Some(options.interactive_terminal.unwrap_or(false));
        builder = self
            .configure_terminal_options(builder, interactive, options.window_size)
            .await?;

        let exit_code = self
            .start_with_redirected_streams(
                builder,
                &effective_args,
                &streams.stdout_stream,
                &streams.stderr_stream,
            )
            .await?;

        let stdout = self
            .read_stream_buffer(streams.stdout_buffer, &streams.utf8)
            .await?;
        let stderr = self
            .read_stream_buffer(streams.stderr_buffer, &streams.utf8)
            .await?;

        Ok(JShellOutput {
            stdout,
            stderr,
            exit_code,
        })
    }

    async fn create_captured_streams(&self, script: &str) -> Result<CapturedStreams, JShellError> {
        let script_bytes: Vec<i8> = script
            .as_bytes()
            .iter()
            .map(|&byte| {
                #[expect(clippy::cast_possible_wrap)]
                {
                    byte as i8
                }
            })
            .collect();
        let java_bytes =
            Value::try_new_object_async(self.vm.garbage_collector(), Reference::from(script_bytes))
                .await
                .map_err(Error::from)?;
        let input = self
            .vm
            .object("java.io.ByteArrayInputStream", "[B", &[java_bytes])
            .await?;

        let stdout_buffer = self
            .vm
            .object("java.io.ByteArrayOutputStream", "", &[] as &[Value])
            .await?;
        let stderr_buffer = self
            .vm
            .object("java.io.ByteArrayOutputStream", "", &[] as &[Value])
            .await?;
        let utf8 = self
            .vm
            .try_invoke(
                "java.nio.charset.Charset",
                "forName(Ljava/lang/String;)Ljava/nio/charset/Charset;",
                &["UTF-8"],
            )
            .await?;
        let stdout_stream = self
            .vm
            .object(
                "java.io.PrintStream",
                "Ljava/io/OutputStream;ZLjava/nio/charset/Charset;",
                &[stdout_buffer.clone(), Value::from(true), utf8.clone()],
            )
            .await?;
        let stderr_stream = self
            .vm
            .object(
                "java.io.PrintStream",
                "Ljava/io/OutputStream;ZLjava/nio/charset/Charset;",
                &[stderr_buffer.clone(), Value::from(true), utf8.clone()],
            )
            .await?;
        Ok(CapturedStreams {
            input,
            stdout_buffer,
            stderr_buffer,
            stdout_stream,
            stderr_stream,
            utf8,
        })
    }

    async fn start_with_redirected_streams<S>(
        &self,
        builder: Value,
        arguments: &[S],
        stdout_stream: &Value,
        stderr_stream: &Value,
    ) -> Result<i32, JShellError>
    where
        S: AsRef<OsStr> + Debug,
    {
        // Local execution (`--execution local`) runs snippets in-process, so snippet writes to
        // `System.out`/`System.err` target the hosting VM's standard streams. Redirect them for
        // the duration of this serialized `eval_script` call and restore them unconditionally.
        let system_class = self.vm.class("java.lang.System").await?;
        let original_out = system_class.static_value("out").map_err(Error::from)?;
        let original_err = system_class.static_value("err").map_err(Error::from)?;
        let _ = self
            .vm
            .invoke(
                "java.lang.System",
                "setOut(Ljava/io/PrintStream;)V",
                std::slice::from_ref(stdout_stream),
            )
            .await?;
        let _ = self
            .vm
            .invoke(
                "java.lang.System",
                "setErr(Ljava/io/PrintStream;)V",
                std::slice::from_ref(stderr_stream),
            )
            .await?;

        let start_result = self.start_builder(builder, arguments).await;

        let _ = self
            .vm
            .invoke(
                "java.io.PrintStream",
                "flush()V",
                std::slice::from_ref(stdout_stream),
            )
            .await;
        let _ = self
            .vm
            .invoke(
                "java.io.PrintStream",
                "flush()V",
                std::slice::from_ref(stderr_stream),
            )
            .await;
        let _ = self
            .vm
            .invoke(
                "java.lang.System",
                "setOut(Ljava/io/PrintStream;)V",
                &[original_out],
            )
            .await;
        let _ = self
            .vm
            .invoke(
                "java.lang.System",
                "setErr(Ljava/io/PrintStream;)V",
                &[original_err],
            )
            .await;

        start_result
    }

    async fn read_stream_buffer(&self, buffer: Value, utf8: &Value) -> Result<String, JShellError> {
        let text = self
            .vm
            .try_invoke(
                "java.io.ByteArrayOutputStream",
                "toString(Ljava/nio/charset/Charset;)Ljava/lang/String;",
                &[buffer, utf8.clone()],
            )
            .await?
            .as_string()
            .map_err(Error::from)?;
        Ok(text)
    }

    async fn new_tool_builder(&self) -> Result<Value, JShellError> {
        let builder = self
            .vm
            .try_invoke(
                TOOL_BUILDER_INTERFACE,
                BUILDER_FACTORY_METHOD,
                &[] as &[Value],
            )
            .await?;
        Ok(builder)
    }

    async fn configure_terminal_options(
        &self,
        mut builder: Value,
        interactive_terminal: Option<bool>,
        window_size: Option<(u16, u16)>,
    ) -> Result<Value, JShellError> {
        let (class_name, has_interactive, has_window_size) = {
            let object = builder.as_object_ref().map_err(Error::from)?;
            let class = object.class();
            (
                class.name().to_string(),
                class
                    .method(INTERACTIVE_TERMINAL_NAME, INTERACTIVE_TERMINAL_DESCRIPTOR)
                    .is_some(),
                class
                    .method(WINDOW_SIZE_NAME, WINDOW_SIZE_DESCRIPTOR)
                    .is_some(),
            )
        };

        if let Some(interactive) = interactive_terminal
            && has_interactive
        {
            builder = self
                .vm
                .try_invoke(
                    &class_name,
                    INTERACTIVE_TERMINAL_METHOD,
                    &[builder, Value::from(interactive)],
                )
                .await?;
        }
        if let Some((columns, rows)) = window_size
            && has_window_size
        {
            builder = self
                .vm
                .try_invoke(
                    &class_name,
                    WINDOW_SIZE_METHOD,
                    &[
                        builder,
                        Value::Int(i32::from(columns)),
                        Value::Int(i32::from(rows)),
                    ],
                )
                .await?;
        }
        Ok(builder)
    }

    async fn start_builder<S>(&self, builder: Value, arguments: &[S]) -> Result<i32, JShellError>
    where
        S: AsRef<OsStr> + Debug,
    {
        let class_name = builder_class_name(&builder)?;
        let java_arguments = self.to_java_string_array(arguments).await?;
        match self
            .vm
            .try_invoke(&class_name, START_METHOD, &[builder, java_arguments])
            .await
        {
            Ok(result) => Ok(result.as_i32().map_err(Error::from)?),
            Err(Error::Exit(exit_code)) => Ok(exit_code),
            Err(error) => Err(JShellError::Vm(error)),
        }
    }

    async fn to_java_string_array<S>(&self, arguments: &[S]) -> Result<Value, JShellError>
    where
        S: AsRef<OsStr>,
    {
        let array_class = self.vm.class("[Ljava/lang/String;").await?;
        let mut elements = Vec::with_capacity(arguments.len());
        for argument in arguments {
            let text = argument.as_ref().to_string_lossy();
            let java_string = self
                .vm
                .object("java.lang.String", "Ljava/lang/String;", &[text.as_ref()])
                .await?;
            elements.push(java_string);
        }
        let reference = Reference::try_from((array_class, elements)).map_err(Error::from)?;
        let value = Value::try_new_object_async(self.vm.garbage_collector(), reference)
            .await
            .map_err(Error::from)?;
        Ok(value)
    }
}

struct CapturedStreams {
    input: Value,
    stdout_buffer: Value,
    stderr_buffer: Value,
    stdout_stream: Value,
    stderr_stream: Value,
    utf8: Value,
}

fn builder_class_name(builder: &Value) -> Result<String, JShellError> {
    let object = builder.as_object_ref().map_err(Error::from)?;
    Ok(object.class().name().to_string())
}

impl Debug for JShell {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JShell").finish_non_exhaustive()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::options::FeedbackMode;

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts JShell default, debug, window size, and error paths"
    )]
    async fn default_debug_window_size_and_start_builder_paths() -> Result<(), JShellError> {
        let jshell = JShell::default().await?;
        assert!(format!("{jshell:?}").contains("JShell"));

        let window_options = JShellOptions::new()
            .with_feedback(FeedbackMode::Concise)
            .with_no_startup(true)
            .with_window_size(80, 24);
        let output = jshell
            .eval_script("1 + 1\n/exit\n", &window_options)
            .await?;
        assert!(output.is_success());
        assert!(output.stdout.contains("$1 ==> 2"));

        // Invoking start_builder on a non-builder Java object triggers a VM MethodNotFound error.
        let non_builder = jshell
            .vm()
            .object("java.lang.Object", "", &[] as &[Value])
            .await?;
        let vm_err = jshell
            .start_builder(non_builder, &[] as &[&str])
            .await
            .expect_err("expected VM error for non-builder receiver");
        assert!(matches!(vm_err, JShellError::Vm(_)));

        // Calling System.exit inside local execution propagates Error::Exit through start_builder.
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let exit_script = temp_dir.path().join("exit.jsh");
        std::fs::write(&exit_script, "System.exit(42);\n").expect("write exit script");
        let exit_options = JShellOptions::new()
            .with_feedback(FeedbackMode::Silent)
            .with_no_startup(true)
            .with_interactive_terminal(false)
            .with_script(exit_script.to_string_lossy());
        let exit_err = jshell
            .run_with_options(&exit_options)
            .await
            .expect_err("expected ExecutionFailed from System.exit(42)");
        assert!(matches!(
            exit_err,
            JShellError::ExecutionFailed { exit_code: 42 }
        ));

        jshell.shutdown().await?;
        Ok(())
    }
}
