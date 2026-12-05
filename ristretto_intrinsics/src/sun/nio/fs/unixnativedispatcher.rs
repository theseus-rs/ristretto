use bitflags::bitflags;

#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub(crate) mod attributes;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub(crate) mod directory;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
mod helpers;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub(crate) mod io;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub(crate) mod path;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub(crate) mod system;
#[cfg(target_family = "unix")]
pub(crate) mod xattr;

#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub use attributes::stat_0_1;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub use attributes::{access_0_0, access_0_1, exists_0, fstat, fstat_0, lstat_0, stat_0_0, stat_1};
#[cfg(target_family = "unix")]
pub use attributes::{
    chmod_0, chown_0, fchmod, fchmod_0, fchmodat_0, fchmodat_no_follow_supported_0, fchown,
    fchown_0, fstatat_0, futimens, futimens_0, futimes, futimes_0, lchown_0, lutimes_0, statvfs_0,
    utimensat_0, utimes_0,
};
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub use directory::{closedir, mkdir_0, opendir_0, readdir, readdir_0};
#[cfg(target_family = "unix")]
pub use directory::{fdopendir, rmdir_0};
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub use io::open_0;
#[cfg(target_family = "unix")]
pub use io::{
    close, close_0, dup, fclose_1, fopen_0, getlinelen, openat_0, read, read_0, rewind, write,
    write_0,
};
#[cfg(target_family = "unix")]
pub use path::{link_0, mknod_0, rename_0, renameat_0, symlink_0, unlink_0, unlinkat_0};
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub use path::{readlink_0, realpath_0};
#[cfg(target_family = "unix")]
pub use system::{fpathconf, getgrgid, getgrnam_0, getpwnam_0, getpwuid, pathconf_0};
#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub use system::{getcwd, init, strerror};
#[cfg(target_family = "unix")]
pub use xattr::{fgetxattr_0, flistxattr, fremovexattr_0, fsetxattr_0};

bitflags! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct SupportsFlags: i32 {
        /// Supports openat and other *at calls.
        const OPENAT = 1 << 1;  // syscalls
        /// Supports futimes or futimesat
        const FUTIMES = 1 << 2;
        /// Supports futimens
        const FUTIMENS = 1 << 3;
        /// Supports lutimes
        const LUTIMES = 1 << 4;
        /// Supports extended attributes
        const XATTR = 1 << 5;
        /// Supports file birth (creation) time attribute
        const BIRTHTIME = 1 << 16; // other features
    }
}
