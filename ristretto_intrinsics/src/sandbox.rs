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
