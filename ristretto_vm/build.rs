//! Configures Windows MSVC delay-loaded DLLs for `ristretto_vm` example binaries so
//! headless/CLI invocations do not pay Win32 GUI, audio, COM, crypto, or HTTP DLL attach
//! overhead at process startup.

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
    if target_os == "windows" && target_env == "msvc" {
        println!("cargo:rustc-link-arg-examples=delayimp.lib");
        println!("cargo:rustc-link-arg-examples=/IGNORE:4199");
        for dll in DELAY_LOAD_DLLS {
            println!("cargo:rustc-link-arg-examples=/DELAYLOAD:{dll}");
        }
    }
}
