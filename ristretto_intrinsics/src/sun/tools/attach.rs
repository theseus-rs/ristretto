#[cfg(target_os = "windows")]
pub mod attachproviderimpl;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod listener;
pub mod virtualmachineimpl;

/// Returns `true` if `resource_manager` currently holds an active Attach API listener whose
/// drop guard must run on VM shutdown (for example, unlinking `.java_pid<pid>` on Unix).
#[must_use]
pub fn has_active_attach_listener(resource_manager: &ristretto_types::ResourceManager) -> bool {
    #[cfg(target_family = "unix")]
    {
        resource_manager
            .get::<listener::AttachState>()
            .is_some_and(|state| state.has_active_listener())
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = resource_manager;
        false
    }
}
