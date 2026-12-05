#[cfg(target_os = "windows")]
pub mod sharedmemoryconnection;
#[cfg(target_os = "windows")]
pub mod sharedmemorytransportservice;
#[cfg(target_os = "windows")]
pub(crate) mod shmem;
