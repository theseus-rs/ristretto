#[cfg(target_os = "windows")]
pub mod executablerebrander;
#[cfg(any(target_os = "windows", test))]
pub mod pe_resources;
#[cfg(target_os = "windows")]
pub mod shortpathutils;
#[cfg(target_os = "windows")]
pub mod windowsregistry;
#[cfg(target_os = "windows")]
pub mod winexebundler;
