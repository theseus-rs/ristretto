//! Java compiler (`javac`) library and CLI backed by the Ristretto virtual machine.
//!
//! `ristretto_javac` hosts the JDK's `javac` compiler inside [`ristretto_vm::VM`], providing both
//! file-oriented compilation with standard `javac` CLI flags and in-memory compilation that
//! returns every generated `.class` file directly as bytecode.
//!
//! # Examples
//!
//! Compile a Java source string in memory using the one-shot helper:
//!
//! ```rust,no_run
//! # #[tokio::main]
//! # async fn main() -> ristretto_javac::Result<()> {
//! let classes = ristretto_javac::compile_source("Hello", "public class Hello {}").await?;
//! assert!(classes.get("Hello").is_some());
//! # Ok(())
//! # }
//! ```
//!
//! Reuse a configured [`Compiler`] across multiple compilations:
//!
//! ```rust,no_run
//! use ristretto_javac::Compiler;
//!
//! # #[tokio::main]
//! # async fn main() -> ristretto_javac::Result<()> {
//! let compiler = Compiler::builder().java_version("25").build().await?;
//! compiler.compile(&["-d", "classes", "HelloWorld.java"]).await?;
//! compiler.shutdown().await?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod bridge;
mod builder;
mod compiled_classes;
mod compiler;
mod error;
mod java_source;
mod runtime;

pub use builder::CompilerBuilder;
pub use compiled_classes::{CompiledClasses, CompiledClassesIterator};
pub use compiler::Compiler;
pub use error::{Error, Result};
pub use java_source::JavaSource;
pub use ristretto_vm::{ClassPath, Configuration, ConfigurationBuilder, Memory, VM};

use std::ffi::OsStr;
use std::fmt::Debug;

/// Compile Java files using `javac` command-line arguments in a one-shot default [`Compiler`].
///
/// For repeated compilations, create and reuse a [`Compiler`] instance instead so the compiler
/// VM is initialized only once.
///
/// # Errors
///
/// Returns a typed [`Error`] for any nonzero `javac` status or VM failure.
pub async fn compile<S>(arguments: &[S]) -> Result<()>
where
    S: AsRef<OsStr> + Debug,
{
    let compiler = Compiler::default().await?;
    let result = compiler.compile(arguments).await;
    finish_one_shot(compiler, result).await
}

/// Compile one Java source string from memory in a one-shot default [`Compiler`].
///
/// For repeated compilations, create and reuse a [`Compiler`] instance instead so the compiler
/// VM is initialized only once.
///
/// # Errors
///
/// Returns a typed [`Error`] if the source does not compile or the compiler VM fails.
pub async fn compile_source<N, S>(class_name: N, source: S) -> Result<CompiledClasses>
where
    N: AsRef<str>,
    S: AsRef<str>,
{
    let compiler = Compiler::default().await?;
    let result = compiler.compile_source(class_name, source).await;
    finish_one_shot(compiler, result).await
}

/// Compile one Java source string from memory with options in a one-shot default [`Compiler`].
///
/// File-output options such as `-d`, `-s`, and `-h` are rejected because generated artifacts
/// remain in memory.
///
/// # Errors
///
/// Returns a typed [`Error`] if the arguments are invalid, the source does not compile, or the
/// compiler VM fails.
pub async fn compile_source_with_options<N, S, O>(
    class_name: N,
    source: S,
    options: &[O],
) -> Result<CompiledClasses>
where
    N: AsRef<str>,
    S: AsRef<str>,
    O: AsRef<OsStr> + Debug,
{
    let compiler = Compiler::default().await?;
    let result = compiler
        .compile_source_with_options(class_name, source, options)
        .await;
    finish_one_shot(compiler, result).await
}

/// Compile mutually dependent Java sources in memory in a one-shot default [`Compiler`].
///
/// File-output options such as `-d`, `-s`, and `-h` are rejected because generated artifacts
/// remain in memory.
///
/// # Errors
///
/// Returns a typed [`Error`] if the arguments are invalid, any source does not compile, or the
/// compiler VM fails.
pub async fn compile_sources<O>(sources: &[JavaSource], options: &[O]) -> Result<CompiledClasses>
where
    O: AsRef<OsStr> + Debug,
{
    let compiler = Compiler::default().await?;
    let result = compiler.compile_sources(sources, options).await;
    finish_one_shot(compiler, result).await
}

async fn finish_one_shot<T>(compiler: Compiler, result: Result<T>) -> Result<T> {
    let shutdown = compiler.shutdown().await;
    match result {
        Ok(value) => {
            shutdown?;
            Ok(value)
        }
        Err(error) => Err(error),
    }
}
