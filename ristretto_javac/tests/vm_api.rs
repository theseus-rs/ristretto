//! The `OpenJDK` backend and native fallback keep the original borrowing API.
#![cfg(feature = "openjdk")]
#![cfg_attr(
    all(feature = "ristretto", not(target_family = "wasm")),
    expect(
        clippy::panic_in_result_fn,
        reason = "async integration tests use assertions and propagate initialization errors"
    )
)]

use ristretto_javac::{Compiler, VM};
use std::sync::Arc;

#[test]
fn vm_accessor_signature() {
    let _: fn(&Compiler) -> &Arc<VM> = Compiler::vm;
}

#[test]
fn openjdk_error_is_exhaustive() {
    use ristretto_javac::Error;

    // Enabling `openjdk` is strictly additive: it adds `Error::Vm` without removing
    // `Error::ClassLoader` or `Error::InternalError`.
    let status = |error: Error| match error {
        Error::CompilationFailed => 1,
        Error::InvalidArguments => 2,
        Error::SystemError | Error::ClassLoader(_) | Error::InternalError(_) | Error::Vm(_) => 3,
        Error::AbnormalTermination => 4,
        Error::UnknownExitCode(code) => code,
    };
    assert_eq!(status(Error::SystemError), 3);
}

#[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
#[tokio::test(flavor = "current_thread")]
async fn default_vm_accessor_is_lazy() -> ristretto_javac::Result<()> {
    let compiler = Compiler::default().await?;
    assert_eq!(
        compiler.backend(),
        ristretto_javac::CompilerBackend::Ristretto
    );
    assert!(compiler.try_vm().is_none());
    assert!(compiler.vm().java_major_version() >= 8);
    let vm = compiler.vm();
    assert!(!vm.is_jit_enabled());
    assert!(std::ptr::eq(vm, compiler.try_vm().expect("initialized VM")));
    assert!(Arc::ptr_eq(vm, compiler.vm()));
    let weak = Arc::downgrade(vm);
    compiler.shutdown().await?;
    assert!(weak.upgrade().is_none());
    Ok(())
}

#[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
#[tokio::test(flavor = "current_thread")]
async fn legacy_accessor_during_fallback() -> ristretto_javac::Result<()> {
    let compiler = Compiler::default().await?;
    {
        let mut fallback = std::pin::pin!(compiler.compile_source_with_options(
            "Example",
            "class Example {}",
            &["-proc:full"],
        ));
        // Suspend the fallback on this same thread before asking for the VM synchronously.
        let first =
            std::future::poll_fn(|cx| std::task::Poll::Ready(fallback.as_mut().poll(cx))).await;
        assert!(first.is_pending());
        let vm = compiler.vm();
        assert!(fallback.await?.get("Example").is_some());
        assert!(Arc::ptr_eq(vm, compiler.vm()));
        assert!(std::ptr::eq(vm, compiler.try_vm().expect("fallback VM")));
    }
    compiler.shutdown().await
}

#[cfg(all(
    feature = "ristretto",
    not(target_family = "wasm"),
    target_endian = "little",
    not(target_os = "dragonfly"),
    not(any(target_arch = "mips", target_arch = "mips64"))
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn legacy_accessor_respects_execution_mode() -> ristretto_javac::Result<()> {
    for interpreted in [true, false] {
        let compiler = Compiler::builder().interpreted(interpreted).build().await?;
        let openjdk = Compiler::builder()
            .backend(ristretto_javac::CompilerBackend::OpenJdk)
            .interpreted(interpreted)
            .build()
            .await?;
        assert_eq!(
            compiler.vm().is_jit_enabled(),
            openjdk.vm().is_jit_enabled()
        );
        compiler.shutdown().await?;
        openjdk.shutdown().await?;
    }
    Ok(())
}
