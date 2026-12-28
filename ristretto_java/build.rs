//! Configures Windows linker flags for the `java` launcher binary:
//! - Reserves an 8 MiB main-thread stack on Windows (MSVC and GNU) so standalone installations
//!   such as `cargo install ristretto_java` match workspace `.cargo/config.toml` instead of
//!   falling back to Windows' default 1 MiB stack.
//! - Delay-loads Win32 GUI, audio, COM, crypto, and HTTP DLLs on Windows MSVC so CLI invocations
//!   do not pay their attach overhead at process startup.

const WINDOWS_MAIN_STACK_BYTES: usize = 8 * 1024 * 1024;

const DELAY_LOAD_DLLS: &[&str] = &[
    "advapi32.dll",
    "api-ms-win-core-winrt-error-l1-1-0.dll",
    "bcrypt.dll",
    "combase.dll",
    "crypt32.dll",
    "dwmapi.dll",
    "gdi32.dll",
    "imm32.dll",
    "iphlpapi.dll",
    "mmdevapi.dll",
    "msi.dll",
    "ncrypt.dll",
    "ole32.dll",
    "oleaut32.dll",
    "pdh.dll",
    "powrprof.dll",
    "psapi.dll",
    "secur32.dll",
    "setupapi.dll",
    "shell32.dll",
    "user32.dll",
    "uxtheme.dll",
    "winhttp.dll",
    "winmm.dll",
    "ws2_32.dll",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" {
        if target_env == "msvc" {
            println!("cargo:rustc-link-arg-bin=java=/STACK:{WINDOWS_MAIN_STACK_BYTES}");
            println!("cargo:rustc-link-arg-bin=java=delayimp.lib");
            println!("cargo:rustc-link-arg-bin=java=/IGNORE:4199");
            for dll in DELAY_LOAD_DLLS {
                println!("cargo:rustc-link-arg-bin=java=/DELAYLOAD:{dll}");
            }
        } else if target_env == "gnu" {
            println!("cargo:rustc-link-arg-bin=java=-Wl,--stack,{WINDOWS_MAIN_STACK_BYTES}");
        }
    }
}
