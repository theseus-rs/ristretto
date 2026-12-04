//! Load a standard library class (`java.util.HashMap`) from an AWS Corretto Java 21 runtime using
//! `ristretto_classloader`.
//!
//! On the first run, Ristretto downloads and caches the requested AWS Corretto archive under
//! `$HOME/.ristretto/<os>-<arch>/<version>` (or `%USERPROFILE%\.ristretto\<os>-<arch>\<version>`
//! on Windows) unless overridden via `RISTRETTO_JDK_21_HOME`, `RISTRETTO_JDKS_DIR`, or
//! `RISTRETTO_JDK_HOME`.
//!
//! ```text
//! cargo run -p runtime_class_loader
//! ```

#![forbid(unsafe_code)]
#![expect(
    clippy::print_stdout,
    reason = "Example prints the loaded runtime class"
)]

use ristretto_classloader::{Class, JavaStr, Result, runtime};
use std::sync::Arc;

/// Entry point that loads `java.util.HashMap` from Java 21 and prints the resolved runtime version
/// and class metadata.
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let (java_version, class) = load_class().await?;
    let class_name = "java.util.HashMap";
    println!("Loading {class_name} from Java version {java_version}");
    println!("{class:?}");
    Ok(())
}

/// Bootstraps a Java 21 runtime class loader and loads `java.util.HashMap`.
async fn load_class() -> Result<(String, Arc<Class>)> {
    let (_java_home, java_version, class_loader) = runtime::version_class_loader("21").await?;
    let class = class_loader
        .load(JavaStr::try_from_str("java.util.HashMap")?)
        .await?;
    Ok((java_version, class))
}

#[cfg(test)]
mod test {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires network access"]
    async fn test_load_class() {
        let (java_version, class) = load_class().await.unwrap();

        assert!(java_version.starts_with("21"));
        assert_eq!("java/util/HashMap", class.name());
    }
}
