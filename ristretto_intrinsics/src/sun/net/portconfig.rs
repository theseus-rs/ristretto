#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_8;
#[cfg(not(target_os = "windows"))]
use ristretto_classfile::VersionSpecification::Any;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[cfg(target_os = "linux")]
fn read_linux_port_range() -> Option<(i32, i32)> {
    let contents = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").ok()?;
    let mut parts = contents.split_ascii_whitespace();
    let lower = parts.next()?.parse::<i32>().ok()?;
    let upper = parts.next()?.parse::<i32>().ok()?;
    Some((lower, upper))
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
#[expect(
    unsafe_code,
    reason = "BSD/macOS sysctlbyname ephemeral port range query"
)]
fn sysctl_port(name: &std::ffi::CStr) -> i32 {
    let mut val: libc::c_int = 0;
    let mut size = size_of::<libc::c_int>();
    // SAFETY: `name` is a valid NUL-terminated sysctl MIB name and `val`/`size` are valid pointers.
    let rv = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::from_mut(&mut val).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rv == 0 { val } else { -1 }
}

#[cfg(not(target_os = "windows"))]
#[intrinsic_method("sun/net/PortConfig.getLower0()I", Any)]
pub fn get_lower_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "linux")]
    let port = read_linux_port_range().map_or(-1, |(lower, _)| lower);
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    let port = sysctl_port(c"net.inet.ip.portrange.first");
    #[cfg(target_family = "wasm")]
    let port = 49_152i32;
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_family = "wasm"
    )))]
    let port = -1i32;

    Ok(Some(Value::Int(port)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/net/PortConfig.getLower0()I", LessThanOrEqual(JAVA_8))]
pub fn get_lower_0_windows<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(49_152)))
}

#[cfg(not(target_os = "windows"))]
#[intrinsic_method("sun/net/PortConfig.getUpper0()I", Any)]
pub fn get_upper_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "linux")]
    let port = read_linux_port_range().map_or(-1, |(_, upper)| upper);
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    let port = sysctl_port(c"net.inet.ip.portrange.last");
    #[cfg(target_family = "wasm")]
    let port = 65_535i32;
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_family = "wasm"
    )))]
    let port = -1i32;

    Ok(Some(Value::Int(port)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/net/PortConfig.getUpper0()I", LessThanOrEqual(JAVA_8))]
pub fn get_upper_0_windows<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(65_535)))
}

#[cfg(all(test, not(target_os = "windows"), not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ephemeral_port_range() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let lower = get_lower_0(Arc::clone(&thread), Parameters::default())?
            .expect("lower")
            .as_i32()?;
        let upper = get_upper_0(thread, Parameters::default())?
            .expect("upper")
            .as_i32()?;
        assert!(
            (1024..=65_535).contains(&lower),
            "unexpected lower: {lower}"
        );
        assert!(
            (1024..=65_535).contains(&upper),
            "unexpected upper: {upper}"
        );
        assert!(lower <= upper);
        Ok(())
    }
}
