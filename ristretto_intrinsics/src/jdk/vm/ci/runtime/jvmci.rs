use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Initializes the JVMCI runtime.
///
/// Per the `OpenJDK` `jdk.vm.ci.runtime.JVMCI` contract (JDK 11–25), a JVM build that does not
/// embed a JVMCI compiler interface signals this by throwing `UnsatisfiedLinkError` from
/// `initializeRuntime()`. `JVMCI.getRuntime()` explicitly catches `UnsatisfiedLinkError` and
/// translates it into an informative `UnsupportedOperationException` containing the Java home
/// directory and VM name (queried via `jdk.vm.ci.services.Services.getSavedProperty` on JDK 25+).
#[intrinsic_method(
    "jdk/vm/ci/runtime/JVMCI.initializeRuntime()Ljdk/vm/ci/runtime/JVMCIRuntime;",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn initialize_runtime<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "jdk.vm.ci.runtime.JVMCI.initializeRuntime()Ljdk/vm/ci/runtime/JVMCIRuntime;".to_string(),
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_initialize_runtime() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = initialize_runtime(thread, Parameters::default());
        assert_eq!(
            "jdk.vm.ci.runtime.JVMCI.initializeRuntime()Ljdk/vm/ci/runtime/JVMCIRuntime;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_jvmci_get_runtime_throws_unsupported_operation_on_java25() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;
        let result = thread
            .invoke(
                "jdk/vm/ci/runtime/JVMCI",
                "getRuntime()Ljdk/vm/ci/runtime/JVMCIRuntime;",
                &[] as &[Value],
            )
            .await;
        match result {
            Err(ristretto_types::Error::Throwable(throwable)) => {
                let class_name = throwable.as_object_ref()?.class().name().to_string();
                assert_eq!(class_name, "java/lang/UnsupportedOperationException");
            }
            other => panic!("expected UnsupportedOperationException, got {other:?}"),
        }
        Ok(())
    }
}
