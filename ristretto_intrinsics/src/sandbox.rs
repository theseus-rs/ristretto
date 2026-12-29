//! Helper functions that enforce [`ristretto_types::SandboxPolicy`] at intrinsic boundaries.

use ristretto_types::{Result, VM};
use std::path::Path;

/// Checks whether terminating the JVM via `System.exit` / `Runtime.halt` is permitted.
pub(crate) fn check_exit<V: VM + ?Sized>(vm: &V, status: i32) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_exit(status)?;
    }
    Ok(())
}

/// Checks whether spawning an external OS process is permitted.
pub(crate) fn check_exec<V: VM + ?Sized>(vm: &V, command: &str) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_exec(command)?;
    }
    Ok(())
}

/// Checks whether loading a non-intrinsic native library is permitted.
pub(crate) fn check_native_library<V: VM + ?Sized>(vm: &V, library: &str) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_native_library(library)?;
    }
    Ok(())
}

/// Checks whether reading from `path` is permitted.
pub(crate) fn check_file_read<V: VM + ?Sized>(vm: &V, path: &Path) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_file_read(path)?;
    }
    Ok(())
}

/// Checks whether writing to `path` is permitted.
pub(crate) fn check_file_write<V: VM + ?Sized>(vm: &V, path: &Path) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_file_write(path)?;
    }
    Ok(())
}

/// Checks whether deleting `path` is permitted.
pub(crate) fn check_file_delete<V: VM + ?Sized>(vm: &V, path: &Path) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_file_delete(path)?;
    }
    Ok(())
}

/// Checks whether connecting to `(host, port)` is permitted.
pub(crate) fn check_network_connect<V: VM + ?Sized>(vm: &V, host: &str, port: u16) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_network_connect(host, port)?;
    }
    Ok(())
}

/// Checks whether binding/listening on `port` is permitted.
pub(crate) fn check_network_listen<V: VM + ?Sized>(vm: &V, port: u16) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_network_listen(port)?;
    }
    Ok(())
}

/// Checks whether raw AWT `Robot` access is permitted.
pub(crate) fn check_robot<V: VM + ?Sized>(vm: &V) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_robot()?;
    }
    Ok(())
}

/// Checks whether direct system clipboard access is permitted.
pub(crate) fn check_clipboard<V: VM + ?Sized>(vm: &V) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_clipboard()?;
    }
    Ok(())
}

/// Checks whether printing is permitted.
pub(crate) fn check_print<V: VM + ?Sized>(vm: &V) -> Result<()> {
    if let Some(policy) = vm.sandbox_policy() {
        policy.check_print()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::VerifyMode;
    use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION};
    use ristretto_gc::GarbageCollector;
    use ristretto_types::SandboxPolicy;
    use ristretto_vm::{ConfigurationBuilder, VM as RistrettoVm};
    use std::path::PathBuf;
    use std::sync::Arc;

    async fn vm_with_policy(policy: SandboxPolicy) -> Result<Arc<RistrettoVm>> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let class_path = ClassPath::from(&[cargo_manifest.join("..").join("classes")]);
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let config = ConfigurationBuilder::new()
            .class_path(class_path)
            .java_version(DEFAULT_JAVA_VERSION)
            .add_system_property("java.awt.headless", "true")
            .verify_mode(VerifyMode::None)
            .garbage_collector(gc)
            .sandbox_policy(Arc::new(policy))
            .batch_compilation(false)
            .build()?;
        RistrettoVm::new(config).await
    }

    #[tokio::test]
    async fn test_sandbox_unrestricted_allows_all() -> Result<()> {
        let vm = vm_with_policy(SandboxPolicy::unrestricted()).await?;
        let path = Path::new("/tmp/ristretto_sandbox_test");
        check_exit(vm.as_ref(), 0)?;
        check_exec(vm.as_ref(), "/bin/true")?;
        check_native_library(vm.as_ref(), "foo")?;
        check_file_read(vm.as_ref(), path)?;
        check_file_write(vm.as_ref(), path)?;
        check_file_delete(vm.as_ref(), path)?;
        check_network_connect(vm.as_ref(), "example.com", 443)?;
        check_network_listen(vm.as_ref(), 8080)?;
        check_robot(vm.as_ref())?;
        check_clipboard(vm.as_ref())?;
        check_print(vm.as_ref())?;
        Ok(())
    }

    #[tokio::test]
    async fn test_sandbox_restricted_denies_operations() -> Result<()> {
        let vm = vm_with_policy(SandboxPolicy::sandboxed(None, None)).await?;
        let path = Path::new("/tmp/ristretto_sandbox_test");
        assert!(check_exit(vm.as_ref(), 0).is_err());
        assert!(check_exec(vm.as_ref(), "/bin/true").is_err());
        assert!(check_native_library(vm.as_ref(), "foo").is_err());
        assert!(check_file_read(vm.as_ref(), path).is_err());
        assert!(check_file_write(vm.as_ref(), path).is_err());
        assert!(check_file_delete(vm.as_ref(), path).is_err());
        assert!(check_network_connect(vm.as_ref(), "example.com", 443).is_err());
        assert!(check_network_listen(vm.as_ref(), 8080).is_err());
        assert!(check_robot(vm.as_ref()).is_err());
        assert!(check_clipboard(vm.as_ref()).is_err());
        check_print(vm.as_ref())?;
        Ok(())
    }
}
