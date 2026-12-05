#[cfg(not(target_family = "wasm"))]
pub mod datagramchannelimpl;
#[cfg(not(target_family = "wasm"))]
pub mod datagramdispatcher;
#[cfg(target_os = "linux")]
pub mod epoll;
#[cfg(target_os = "linux")]
pub mod epollarraywrapper;
#[cfg(target_os = "linux")]
pub mod epollport;
#[cfg(target_os = "linux")]
pub mod eventfd;
pub mod filechannelimpl;
pub mod filedispatcherimpl;
pub mod filekey;
#[cfg(target_family = "unix")]
pub mod inheritedchannel;
#[cfg(target_os = "windows")]
pub mod iocp;
#[cfg(not(target_family = "wasm"))]
pub mod ioutil;
mod iovec;
#[cfg(target_os = "macos")]
pub mod kqueue;
#[cfg(target_os = "macos")]
pub mod kqueuearraywrapper;
#[cfg(target_os = "macos")]
pub mod kqueueport;
pub mod nativesocketaddress;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub mod nativethread;
#[cfg(not(target_family = "wasm"))]
pub mod net;
#[cfg(target_family = "unix")]
pub mod pollarraywrapper;
#[cfg(target_family = "unix")]
pub mod pollselectorimpl;
#[cfg(target_family = "unix")]
mod posix;
pub mod sctp;
#[cfg(not(target_family = "wasm"))]
pub mod serversocketchannelimpl;
#[cfg(not(target_family = "wasm"))]
pub mod socketchannelimpl;
#[cfg(not(target_family = "wasm"))]
pub mod socketdispatcher;
#[cfg(target_family = "unix")]
pub mod unixasynchronousserversocketchannelimpl;
#[cfg(target_family = "unix")]
pub mod unixasynchronoussocketchannelimpl;
#[cfg(target_family = "unix")]
pub mod unixdispatcher;
#[cfg(not(target_family = "wasm"))]
pub mod unixdomainsockets;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
pub mod unixfiledispatcherimpl;
#[cfg(target_os = "windows")]
pub mod wepoll;
#[cfg(target_os = "windows")]
pub mod windowsasynchronousfilechannelimpl;
#[cfg(target_os = "windows")]
pub mod windowsasynchronousserversocketchannelimpl;
#[cfg(target_os = "windows")]
pub mod windowsasynchronoussocketchannelimpl;
#[cfg(target_os = "windows")]
pub mod windowsselectorimpl;
#[cfg(target_os = "windows")]
pub mod windowsselectorimpl_subselector;

pub(crate) const IOS_INTERRUPTED: i32 = -3;
pub(crate) const IOS_UNAVAILABLE: i32 = -2;

#[cfg(target_os = "wasi")]
pub mod wasi_ioutil;
