//! Tests for the Ristretto `ClassLoader`
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning test functions"
)]

#[cfg(feature = "url")]
#[path = "../src/test_jar.rs"]
mod test_jar;

use ristretto_classloader::{ClassLoader, ClassPath, JavaStr, Result};
use std::path::PathBuf;

#[tokio::test]
async fn test_load_class_from_class_path_directory() -> Result<()> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let classes_directory = cargo_manifest.join("..").join("classes");
    let class_loader = ClassLoader::new("directory-test", ClassPath::from(&[classes_directory]));
    let class = class_loader
        .load(JavaStr::try_from_str("HelloWorld")?)
        .await?;
    assert_eq!("HelloWorld", class.name());
    Ok(())
}

#[tokio::test]
async fn test_load_class_from_class_path_jar() -> Result<()> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let classes_directory = cargo_manifest
        .join("..")
        .join("classes")
        .join("classes.jar");
    let class_path = ClassPath::from(&[classes_directory]);
    let class_loader = ClassLoader::new("jar-test", class_path);
    let class = class_loader
        .load(JavaStr::try_from_str("HelloWorld")?)
        .await?;
    assert_eq!("HelloWorld", class.name());
    Ok(())
}

#[cfg(feature = "url")]
#[tokio::test]
async fn test_load_class_from_class_path_url() -> Result<()> {
    let class_path_url = test_jar::serve_jar().await?;
    let class_path = ClassPath::from(&[class_path_url]);
    let class_loader = ClassLoader::new("url-test", class_path);
    let class = class_loader
        .load(JavaStr::try_from_str("fixture.Remote")?)
        .await?;
    assert_eq!("fixture/Remote", class.name());
    Ok(())
}
