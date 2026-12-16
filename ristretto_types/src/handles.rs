//! This module defines handle types for operating system resources.

mod file;
mod file_manager;
mod manager;
mod member;
mod socket;
mod thread;

pub use file::{FileHandle, FileModeFlags};
pub use file_manager::{FileEntry, FileHandleManager};
pub use manager::HandleManager;
pub use member::MemberHandle;
#[cfg(not(target_family = "wasm"))]
pub use socket::{SocketHandle, SocketLifecycle, SocketType};
pub use thread::ThreadHandle;
