//! Compile Java source and execute the resulting class completely in memory using `ristretto_vm`.
//!
//! Compiles an inline Java source string with [`Compiler::compile_source`], loads the generated
//! [`CompiledClasses`] into an in-memory [`Memory`] class path entry, and executes
//! `InMemoryHello.main` without writing any `.java` or `.class` files to disk.
//!
//! ```text
//! cargo run --release -p in_memory_compiler
//! ```

#![forbid(unsafe_code)]

use ristretto_vm::{
    ClassPath, ClassPathEntry, CompiledClasses, Compiler, ConfigurationBuilder, Memory, VM, Value,
};

/// Convenience result alias used by this example.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Binary name of the Java class compiled and executed in memory.
const CLASS_NAME: &str = "InMemoryHello";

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

/// Shared entry point that compiles and runs `InMemoryHello` with the default VM configuration.
async fn common_main() -> Result<()> {
    let _result = Box::pin(compile_and_run(ConfigurationBuilder::new())).await?;
    Ok(())
}

/// Returns the inline Java source code compiled by this example.
fn source() -> &'static str {
    r#"
        public class InMemoryHello {
            public static void main(String[] arguments) {
                System.out.println("Hello from an in-memory class!");
            }
        }
    "#
}

/// Compiles [`source`] in memory using [`Compiler::default`] and returns all generated class files.
async fn compile_classes() -> Result<CompiledClasses> {
    let compiler = Compiler::default().await?;
    Ok(compiler.compile_source(CLASS_NAME, source()).await?)
}

/// Compiles `InMemoryHello`, loads the bytecode into a [`Memory`] class path entry, and invokes
/// its `main` method.
///
/// Accepting a [`ConfigurationBuilder`] allows callers (such as unit tests) to customize the VM,
/// for example by redirecting `stdout`.
async fn compile_and_run(configuration_builder: ConfigurationBuilder) -> Result<Option<Value>> {
    // Compile the source string into in-memory class file bytes.
    let compiled_classes = compile_classes().await?;

    // Register the compiled classes in an in-memory class path entry rather than on disk.
    let memory = Memory::new("in-memory-compiler");
    compiled_classes.load_into(&memory).await?;
    let class_path = ClassPath::new(vec![ClassPathEntry::Memory(memory)]);

    // Boot an embedded JVM backed by the in-memory class path and invoke `InMemoryHello.main`.
    let configuration = configuration_builder
        .main_class(CLASS_NAME)
        .class_path(class_path)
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
        assert_eq!("Hello from an in-memory class!", output.trim());
    }
}
