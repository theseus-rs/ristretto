//! Compile a `.java` source file on disk and execute the generated class in an embedded JVM using
//! `ristretto_javac` and `ristretto_vm`.
//!
//! Compiles `HelloWorld.java` into a temporary output directory using `javac` flags via
//! [`Compiler::compile`], then boots a [`VM`] whose [`ClassPath`] points to that directory and
//! runs `HelloWorld.main`.
//!
//! ```text
//! cargo run --release -p compiler
//! ```

#![forbid(unsafe_code)]

use ristretto_javac::Compiler;
use ristretto_vm::{ClassPath, ConfigurationBuilder, VM, Value};
use std::ffi::OsString;
use std::path::PathBuf;

/// Convenience result alias used by this example.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// WebAssembly entry point using a single-threaded Tokio runtime.
#[cfg(target_family = "wasm")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    common_main().await
}

/// Native entry point using the default multi-threaded Tokio runtime.
#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn main() -> Result<()> {
    common_main().await
}

/// Shared entry point that compiles and runs `HelloWorld.java` with the default VM configuration.
async fn common_main() -> Result<()> {
    let _result = Box::pin(compile_and_run(ConfigurationBuilder::new())).await?;
    Ok(())
}

/// Compiles `HelloWorld.java` into a temporary directory and executes `HelloWorld.main`.
///
/// Accepting a [`ConfigurationBuilder`] allows callers (such as unit tests) to customize the VM,
/// for example by redirecting `stdout`.
async fn compile_and_run(configuration_builder: ConfigurationBuilder) -> Result<Option<Value>> {
    let example_directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source_file = example_directory.join("HelloWorld.java");
    let classes_directory = tempfile::tempdir()?;

    // Compile `HelloWorld.java` into the temporary output directory using standard `javac` flags.
    let compiler = Compiler::default().await?;
    let arguments = vec![
        OsString::from("-d"),
        classes_directory.path().as_os_str().to_owned(),
        source_file.as_os_str().to_owned(),
    ];
    compiler.compile(&arguments).await?;

    // Configure an embedded JVM pointing at the compiled classes and invoke `HelloWorld.main`.
    let class_path = ClassPath::from(&[classes_directory.path()]);
    let configuration = configuration_builder
        .class_path(class_path)
        .main_class("HelloWorld")
        .build()?;
    let vm = VM::new(configuration).await?;
    let parameters = Vec::<&str>::new();
    Ok(vm.invoke_main(&parameters).await?)
}

#[cfg(all(test, not(target_family = "wasm")))]
mod test {
    use super::*;
    use std::io::Cursor;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    #[tokio::test(flavor = "current_thread")]
    async fn test_compile_and_run() {
        let stdout = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let configuration_builder = ConfigurationBuilder::new().stdout(stdout.clone());

        let result = match Box::pin(compile_and_run(configuration_builder)).await {
            Ok(result) => result,
            Err(error) => panic!("failed to compile and run example: {error}"),
        };

        assert!(result.is_none());
        let stdout = stdout.lock().await;
        let output = String::from_utf8_lossy(stdout.get_ref());
        assert_eq!("Hello from Ristretto!", output.trim());
    }
}
