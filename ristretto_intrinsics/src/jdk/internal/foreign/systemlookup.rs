use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

/// Initializes JDK 17 system symbol lookup with the Windows CRT and fallback library.
///
/// JDK 17 selects the Linux `AArch64` linker on Windows ARM. Its original
/// initializer looks for the POSIX `syslookup` library, which the Windows JDK omits.
#[intrinsic_method("jdk/internal/foreign/SystemLookup.<clinit>()V", Equal(JAVA_17))]
pub async fn clinit<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let name = "jdk/internal/foreign/SystemLookup";
    let class = thread.class(name).await?;
    let instance = thread.object(name, "", &[]).await?;
    class.set_static_value("INSTANCE", instance)?;
    let lookup = thread
        .try_invoke(
            name,
            "makeWindowsLookup()Ljdk/incubator/foreign/SymbolLookup;",
            &[],
        )
        .await?;
    class.set_static_value("syslookup", lookup)?;
    Ok(None)
}
