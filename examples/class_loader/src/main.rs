//! Load a compiled Java class from a local directory class path using `ristretto_classloader`.
//!
//! Run from the `examples/class_loader` directory so the relative `"classes"` path resolves to
//! `examples/class_loader/classes/HelloWorld.class`:
//!
//! ```text
//! cd examples/class_loader
//! cargo run
//! ```

#![forbid(unsafe_code)]
#![expect(clippy::print_stdout, reason = "Example prints the loaded class")]

use ristretto_classloader::{Class, ClassLoader, ClassPath, JavaStr, Result};
use std::sync::Arc;

/// Entry point that loads `HelloWorld` from the local `classes` directory and prints its debug
/// representation.
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let class = load_class().await?;
    println!("{class:?}");
    Ok(())
}

/// Builds a [`ClassLoader`] backed by the relative `classes` directory and loads `HelloWorld`.
async fn load_class() -> Result<Arc<Class>> {
    let class_path = ClassPath::from(&["classes"]);
    let class_loader = ClassLoader::new("example", class_path);
    let class = class_loader
        .load(JavaStr::try_from_str("HelloWorld")?)
        .await?;
    Ok(class)
}

#[cfg(test)]
mod test {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn test_load_class() {
        let class = load_class().await.unwrap();

        assert_eq!("HelloWorld", class.name());
        assert!(class.main_method().is_some());
    }
}
