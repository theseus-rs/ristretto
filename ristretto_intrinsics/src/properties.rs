use crate::locale::detect_default_locale;
use ahash::AHashMap;
use ristretto_classfile::{JAVA_8, JAVA_11};
use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Result, VM};
use std::borrow::Cow;
use std::env;
use std::env::consts::{ARCH, OS};
use std::path::MAIN_SEPARATOR_STR;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::OnceLock;

/// Uses the JDK's properties serializer so diagnostic and attach clients see
/// Java-side changes and the escaping expected by `Properties.load`.
pub(crate) async fn serialized<T: Thread + 'static>(thread: &Arc<T>, agent: bool) -> Result<Value> {
    let class = if thread.vm()?.java_class_file_version() <= &JAVA_8 {
        "sun.misc.VMSupport"
    } else {
        "jdk.internal.vm.VMSupport"
    };
    let method = if agent {
        "serializeAgentPropertiesToByteArray()[B"
    } else {
        "serializePropertiesToByteArray()[B"
    };
    thread.try_invoke(class, method, &[] as &[Value]).await
}

/// Retrieves system properties as Java objects for the JVM.
///
/// This function fetches all system properties from the VM and converts each string value
/// into a Java object representation. The properties include information about the runtime
/// environment such as OS details, file paths, user information, Java version, etc.
///
/// # Errors
/// Returns an error if the VM cannot be accessed or properties cannot be converted.
///
/// # Note
///
/// This function is called during Java system initialization when`System.getProperties()` is
/// invoked from Java code.
pub async fn system<T: Thread + 'static>(thread: &Arc<T>) -> Result<AHashMap<&'static str, Value>> {
    let vm = thread.vm()?;
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut system_properties = system_properties(&*vm)?;
    #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
    if vm.java_class_file_version() == &JAVA_8 {
        let mut loader = vm.class_loader().read().await.clone();
        while let Some(parent) = loader.parent().await {
            loader = parent;
        }
        let boot_entries: Vec<std::path::PathBuf> = loader
            .class_path()
            .iter()
            .map(|entry| std::path::PathBuf::from(entry.name()))
            .filter(|path| path.exists())
            .collect();
        if !boot_entries.is_empty() {
            let boot_class_path = join_boot_class_path(&boot_entries)?;
            system_properties.insert("sun.boot.class.path", boot_class_path.into());
        }
    }
    let mut properties = AHashMap::with_capacity(system_properties.len());
    for (key, value) in system_properties {
        let value_str: &str = &value;
        let value = value_str.to_object(thread).await?;
        properties.insert(key, value);
    }
    Ok(properties)
}

#[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
#[cfg_attr(
    target_os = "wasi",
    expect(
        clippy::unnecessary_wraps,
        reason = "non-wasm targets return Err on invalid path separators"
    )
)]
fn join_boot_class_path(paths: &[std::path::PathBuf]) -> Result<String> {
    #[cfg(not(target_family = "wasm"))]
    {
        Ok(env::join_paths(paths)
            .map_err(|error| InternalError(error.to_string()))?
            .to_string_lossy()
            .into_owned())
    }
    // WASI exposes a POSIX filesystem, but std::env::join_paths is unsupported.
    #[cfg(target_os = "wasi")]
    {
        Ok(paths
            .iter()
            .map(|path| path.to_string_lossy())
            .collect::<Vec<_>>()
            .join(":"))
    }
}

/// Returns all standard Java system properties merged with VM-configured `-D` overrides and
/// essential VM metadata properties (`java.home`, `java.vm.*`, `sun.boot.library.path`).
pub(crate) fn merged_system_properties<V: VM>(vm: &V) -> Result<AHashMap<String, String>> {
    let base = system_properties(vm)?;
    let mut merged: AHashMap<String, String> = base
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.into_owned()))
        .collect();

    #[cfg(target_os = "windows")]
    let boot_library_path = vm.java_home().join("bin");
    #[cfg(not(target_os = "windows"))]
    let boot_library_path = vm.java_home().join("lib");
    merged
        .entry("sun.boot.library.path".to_string())
        .or_insert_with(|| boot_library_path.to_string_lossy().to_string());
    for (key, value) in vm.system_properties() {
        merged.insert(key.clone(), value.clone());
    }
    apply_native_access_properties(vm, &mut merged);

    Ok(merged)
}

/// Returns whether a JVM launcher flag consumes the immediately following token as its value.
fn takes_separate_option_value(arg: &str) -> bool {
    matches!(
        arg,
        "-cp"
            | "-classpath"
            | "--class-path"
            | "-p"
            | "--module-path"
            | "--upgrade-module-path"
            | "--add-modules"
            | "--limit-modules"
            | "--add-exports"
            | "--add-opens"
            | "--add-reads"
            | "--patch-module"
            | "-m"
            | "--module"
            | "-jar"
            | "--describe-module"
            | "--source"
            | "--finalization"
            | "--illegal-access"
            | "--sun-misc-unsafe-memory-access"
    )
}

/// Parses JEP 261 `--illegal-access=<mode>` runtime argument (last flag wins).
fn parse_illegal_access_runtime_arg(runtime_args: &[String]) -> Option<String> {
    let mut illegal_mode: Option<String> = None;
    let mut idx = 0;
    while let Some(arg) = runtime_args.get(idx) {
        if let Some(mode) = arg.strip_prefix("--illegal-access=") {
            if !mode.is_empty() {
                illegal_mode = Some(mode.to_string());
            }
        } else if arg == "--illegal-access" {
            if let Some(mode) = runtime_args.get(idx + 1) {
                if !mode.is_empty() {
                    illegal_mode = Some(mode.clone());
                }
                idx += 1;
            }
        } else if takes_separate_option_value(arg) {
            idx += 1;
        }
        idx += 1;
    }
    illegal_mode
}

/// Parses JEP 472 `--illegal-native-access` (last flag wins) and `--enable-native-access`
/// runtime arguments in a single option-aware pass so option values (e.g., `-cp <path>`) are
/// never misinterpreted as native-access flags.
pub(crate) fn parse_native_access_runtime_args(
    runtime_args: &[String],
) -> (Option<String>, Vec<String>) {
    let mut illegal_mode: Option<String> = None;
    let mut enable_specs: Vec<String> = Vec::new();
    let mut idx = 0;
    while let Some(arg) = runtime_args.get(idx) {
        if let Some(mode) = arg.strip_prefix("--illegal-native-access=") {
            if !mode.is_empty() {
                illegal_mode = Some(mode.to_string());
            }
        } else if arg == "--illegal-native-access" {
            if let Some(mode) = runtime_args.get(idx + 1) {
                if !mode.is_empty() {
                    illegal_mode = Some(mode.clone());
                }
                idx += 1;
            }
        } else if let Some(spec) = arg.strip_prefix("--enable-native-access=") {
            if !spec.is_empty() {
                enable_specs.push(spec.to_string());
            }
        } else if arg == "--enable-native-access" {
            if let Some(spec) = runtime_args.get(idx + 1) {
                if !spec.is_empty() {
                    enable_specs.push(spec.clone());
                }
                idx += 1;
            }
        } else if takes_separate_option_value(arg) {
            idx += 1;
        }
        idx += 1;
    }
    (illegal_mode, enable_specs)
}

/// Propagates `--illegal-native-access` and `--enable-native-access` runtime arguments into JDK
/// `jdk.module.*` system properties.
///
/// Matches `HotSpot` JEP 472 semantics:
/// - On Java 24+, `jdk.module.illegal.native.access` is always set from `--illegal-native-access`
///   (defaulting to `"warn"`), ignoring any `-Djdk.module.illegal.native.access` bypass.
/// - On Java < 24, `jdk.module.illegal.native.access` is set only when `--illegal-native-access`
///   was explicitly passed (so JDK 17/21 does not leak an unconsumed property).
pub(crate) fn apply_native_access_properties<V: VM>(
    vm: &V,
    properties: &mut AHashMap<String, String>,
) {
    if let Some(mode) = parse_illegal_access_runtime_arg(vm.runtime_arguments()) {
        properties.insert("jdk.module.illegalAccess".to_string(), mode);
    }

    let (explicit_mode, enable_specs) = parse_native_access_runtime_args(vm.runtime_arguments());
    if let Some(mode) = explicit_mode {
        properties.insert("jdk.module.illegal.native.access".to_string(), mode);
    } else if vm.java_major_version() >= 24 {
        properties.insert(
            "jdk.module.illegal.native.access".to_string(),
            "warn".to_string(),
        );
    } else {
        properties.remove("jdk.module.illegal.native.access");
    }

    let mut enable_idx: usize = 0;
    for spec in enable_specs {
        while properties.contains_key(&format!("jdk.module.enable.native.access.{enable_idx}")) {
            enable_idx += 1;
        }
        properties.insert(
            format!("jdk.module.enable.native.access.{enable_idx}"),
            spec,
        );
        enable_idx += 1;
    }
}

/// Computes the default platform `java.library.path` search path when not explicitly overridden
/// by `-Djava.library.path=...`.
pub(crate) fn default_java_library_path<V: VM>(vm: &V) -> String {
    #[cfg(target_family = "wasm")]
    {
        let _ = vm;
        String::new()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let mut entries: Vec<String> = Vec::new();
        #[cfg(target_os = "macos")]
        {
            if let Ok(dyld) = env::var("DYLD_LIBRARY_PATH")
                && !dyld.is_empty()
            {
                entries.push(dyld);
            }
            if let Some(home) = dirs::home_dir() {
                entries.push(
                    home.join("Library/Java/Extensions")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            entries.push("/Library/Java/Extensions".to_string());
            entries.push("/Network/Library/Java/Extensions".to_string());
            entries.push("/System/Library/Java/Extensions".to_string());
            entries.push("/usr/lib/java".to_string());
            entries.push(".".to_string());
            let _ = vm;
            entries.join(":")
        }
        #[cfg(target_os = "windows")]
        {
            entries.push(vm.java_home().join("bin").to_string_lossy().into_owned());
            if let Ok(path) = env::var("PATH")
                && !path.is_empty()
            {
                entries.push(path);
            }
            entries.push(".".to_string());
            entries.join(";")
        }
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            if let Ok(ld) = env::var("LD_LIBRARY_PATH")
                && !ld.is_empty()
            {
                entries.push(ld);
            }
            entries.push("/usr/java/packages/lib".to_string());
            entries.push("/usr/lib64".to_string());
            entries.push("/lib64".to_string());
            entries.push("/lib".to_string());
            entries.push("/usr/lib".to_string());
            let _ = vm;
            entries.join(":")
        }
    }
}

/// Returns the host OS version string without triggering Windows registry (`advapi32.dll`) or
/// Win32 GUI (`user32.dll`) DLL loads on cold startup.
#[cfg(target_os = "windows")]
#[expect(unsafe_code)]
pub(crate) fn host_os_version() -> &'static str {
    static OS_VERSION: OnceLock<String> = OnceLock::new();
    OS_VERSION
        .get_or_init(|| {
            #[repr(C)]
            struct OsVersionInfoW {
                dw_os_version_info_size: u32,
                dw_major_version: u32,
                dw_minor_version: u32,
                dw_build_number: u32,
                dw_platform_id: u32,
                sz_csd_version: [u16; 128],
            }
            #[link(name = "ntdll")]
            unsafe extern "system" {
                fn RtlGetVersion(lp_version_information: *mut OsVersionInfoW) -> i32;
            }
            let mut info = OsVersionInfoW {
                dw_os_version_info_size: u32::try_from(size_of::<OsVersionInfoW>()).unwrap_or(276),
                dw_major_version: 0,
                dw_minor_version: 0,
                dw_build_number: 0,
                dw_platform_id: 0,
                sz_csd_version: [0; 128],
            };
            // SAFETY: `info` is properly initialized with its exact byte size and valid for writes.
            if unsafe { RtlGetVersion(&raw mut info) } == 0 {
                format!(
                    "{}.{}.{}",
                    info.dw_major_version, info.dw_minor_version, info.dw_build_number
                )
            } else {
                os_info::get().version().to_string()
            }
        })
        .as_str()
}

/// Returns the cached host OS version string on non-Windows native targets.
#[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
pub(crate) fn host_os_version() -> &'static str {
    static OS_VERSION: OnceLock<String> = OnceLock::new();
    OS_VERSION
        .get_or_init(|| os_info::get().version().to_string())
        .as_str()
}

/// Returns an empty OS version string on WASM targets.
#[cfg(target_family = "wasm")]
pub(crate) fn host_os_version() -> &'static str {
    ""
}

/// Returns the host OS name in Java `os.name` format.
pub(crate) fn host_os_name() -> &'static str {
    match OS {
        "linux" => "Linux",
        "macos" => "Mac OS X",
        "windows" => "Windows",
        _ => OS,
    }
}

/// Returns the host architecture in Java `os.arch` format.
pub(crate) fn host_os_arch() -> &'static str {
    java_os_arch(ARCH, OS, cfg!(target_endian = "big"))
}

/// Returns the host user home directory string (avoiding `shell32.dll` on Windows).
pub(crate) fn host_user_home() -> String {
    #[cfg(target_os = "windows")]
    {
        env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(dirs::home_dir)
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
    {
        env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(dirs::home_dir)
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(target_family = "wasm")]
    {
        "/tmp".to_owned()
    }
}

/// Returns the host username string (avoiding `advapi32.dll` `GetUserNameW` on Windows).
///
/// Containers may run with a UID that has no `/etc/passwd` entry; matching `OpenJDK`, fall back
/// to `"?"` rather than aborting JVM startup.
pub(crate) fn host_user_name() -> String {
    #[cfg(target_os = "windows")]
    {
        match env::var("USERNAME") {
            Ok(name) if !name.is_empty() => name,
            _ => whoami::username().unwrap_or_else(|_| "?".to_owned()),
        }
    }
    #[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
    {
        whoami::username().unwrap_or_else(|_| "?".to_owned())
    }
    #[cfg(target_family = "wasm")]
    {
        String::new()
    }
}

/// Returns the host temporary directory string.
pub(crate) fn host_temp_dir() -> String {
    #[cfg(not(target_family = "wasm"))]
    {
        env::temp_dir().to_string_lossy().into_owned()
    }
    #[cfg(target_family = "wasm")]
    {
        env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_owned())
    }
}

/// `OpenJDK` uses platform-specific spellings for some architectures in `os.arch`.
fn java_os_arch<'a>(arch: &'a str, os: &str, big_endian: bool) -> &'a str {
    match (arch, os, big_endian) {
        ("x86", "linux", _) => "i386",
        ("x86_64", "macos", _) => "x86_64",
        ("x86_64", _, _) => "amd64",
        ("powerpc64", _, true) => "ppc64",
        ("powerpc64", _, false) => "ppc64le",
        ("mips", _, false) | ("mipsel", _, _) => "mipsel",
        _ => arch,
    }
}

/// Creates a map of all standard Java system properties.
///
/// This function initializes a collection of system properties that should be available in a Java
/// runtime environment. It includes properties related to:
/// - File system information (separators, encoding)
/// - Locale and formatting settings
/// - Network proxy configurations
/// - Java runtime details (version, class path, VM specification)
/// - Operating system information
/// - User environment (home directory, username, working directory)
///
/// # Note
///
/// This function is used internally during JVM initialization or when properties need to be exposed
/// to Java code via `System.getProperties()`.
#[expect(clippy::too_many_lines)]
fn system_properties<V: VM>(vm: &V) -> Result<AHashMap<&'static str, Cow<'static, str>>> {
    let mut properties = AHashMap::with_capacity(64);
    let class_file_version = vm.java_class_file_version();
    let java_home = if class_file_version == &JAVA_8 {
        vm.java_home().join("jre")
    } else {
        vm.java_home().clone()
    };
    let java_home = java_home.to_string_lossy().into_owned();
    let specification_version = if class_file_version == &JAVA_8 {
        "1.8".to_string()
    } else {
        let major_java_version = class_file_version.java();
        major_java_version.to_string()
    };
    let major_class_version = class_file_version.major();
    let minor_class_version = class_file_version.minor();
    let (language_owned, country_owned) = detect_default_locale();
    let country_owned = country_owned.unwrap_or_default();

    if class_file_version <= &JAVA_11 {
        #[cfg(target_os = "macos")]
        {
            properties.insert("awt.toolkit", Cow::Borrowed("sun.lwawt.macosx.LWCToolkit"));
            properties.insert(
                "java.awt.graphicsenv",
                Cow::Borrowed("sun.awt.CGraphicsEnvironment"),
            );
            properties.insert(
                "java.awt.printerjob",
                Cow::Borrowed("sun.lwawt.macosx.CPrinterJob"),
            );
        }
        #[cfg(target_os = "windows")]
        {
            properties.insert("awt.toolkit", Cow::Borrowed("sun.awt.windows.WToolkit"));
            properties.insert(
                "java.awt.graphicsenv",
                Cow::Borrowed("sun.awt.Win32GraphicsEnvironment"),
            );
            properties.insert(
                "java.awt.printerjob",
                Cow::Borrowed("sun.awt.windows.WPrinterJob"),
            );
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            properties.insert("awt.toolkit", Cow::Borrowed("sun.awt.X11.XToolkit"));
            properties.insert(
                "java.awt.graphicsenv",
                Cow::Borrowed("sun.awt.X11GraphicsEnvironment"),
            );
            properties.insert(
                "java.awt.printerjob",
                Cow::Borrowed("sun.print.PSPrinterJob"),
            );
        }
    }

    if crate::sun::awt::display_state::AwtDisplayState::is_headful(vm) {
        properties.insert("java.awt.headless", Cow::Borrowed("false"));
        properties.insert("sun.java2d.opengl", Cow::Borrowed("false"));
        properties.insert("sun.java2d.xrender", Cow::Borrowed("false"));
        properties.insert("sun.java2d.d3d", Cow::Borrowed("false"));
        properties.insert("sun.java2d.metal", Cow::Borrowed("false"));
    } else if vm.has_display_backend() {
        properties.insert("java.awt.headless", Cow::Borrowed("true"));
    }

    properties.insert("file.encoding", "UTF-8".into());
    properties.insert("file.separator", MAIN_SEPARATOR_STR.into());

    properties.insert("format.country", Cow::Owned(country_owned.clone()));
    properties.insert("format.language", Cow::Owned(language_owned.clone()));
    // TODO: implement format.script
    properties.insert("format.script", Cow::Borrowed(""));
    // TODO: implement format.variant
    properties.insert("format.variant", Cow::Borrowed(""));

    // TODO: implement ftp.nonProxyHosts
    properties.insert("ftp.nonProxyHosts", Cow::Borrowed(""));
    // TODO: implement ftp.proxyHost
    properties.insert("ftp.proxyHost", Cow::Borrowed(""));
    // TODO: implement ftp.proxyPort
    properties.insert("ftp.proxyPort", Cow::Borrowed(""));

    // TODO: implement http.nonProxyHosts
    properties.insert("http.nonProxyHosts", Cow::Borrowed(""));
    // TODO: implement http.proxyHost
    properties.insert("http.proxyHost", Cow::Borrowed(""));
    // TODO: implement http.proxyPort
    properties.insert("http.proxyPort", Cow::Borrowed(""));
    // TODO: implement https.proxyHost
    properties.insert("https.proxyHost", Cow::Borrowed(""));
    // TODO: implement https.proxyPort
    properties.insert("https.proxyPort", Cow::Borrowed(""));

    let class_path = vm.class_path().to_string();
    properties.insert("java.class.path", class_path.into());
    properties.insert(
        "java.class.version",
        format!("{major_class_version}.{minor_class_version}").into(),
    );
    properties.insert("java.compiler", "no JIT".into());
    #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
    let ext_dirs: Cow<'static, str> = if class_file_version == &JAVA_8 {
        let ext_path = vm.java_home().join("jre").join("lib").join("ext");
        if ext_path.exists() {
            Cow::Owned(ext_path.to_string_lossy().into_owned())
        } else {
            Cow::Borrowed("")
        }
    } else {
        Cow::Borrowed("")
    };
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    let ext_dirs: Cow<'static, str> = Cow::Borrowed("");
    properties.insert("java.ext.dirs", ext_dirs);
    properties.insert("java.home", java_home.into());

    #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
    if class_file_version == &JAVA_8 {
        let library_path = vm.java_home().join("jre").join("lib");
        let mut boot_class_path = vec![
            library_path.join("resources.jar"),
            library_path.join("rt.jar"),
            library_path.join("sunrsasign.jar"),
            library_path.join("jsse.jar"),
            library_path.join("jce.jar"),
            library_path.join("charsets.jar"),
            library_path.join("jfr.jar"),
        ];
        let classes_path = vm.java_home().join("jre").join("classes");
        if classes_path.exists() {
            boot_class_path.push(classes_path);
        }
        boot_class_path.retain(|path| path.exists());
        let boot_class_path = join_boot_class_path(&boot_class_path)?;
        properties.insert("sun.boot.class.path", boot_class_path.into());
    }

    #[cfg(not(target_family = "wasm"))]
    let tmp_dir = env::temp_dir();
    #[cfg(target_family = "wasm")]
    let tmp_dir =
        std::path::PathBuf::from(env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string()));
    properties.insert(
        "java.io.tmpdir",
        tmp_dir.to_string_lossy().into_owned().into(),
    );

    properties.insert(
        "java.library.path",
        Cow::Owned(default_java_library_path(vm)),
    );
    properties.insert(
        "java.specification.name",
        "Java Platform API Specification".into(),
    );
    properties.insert("java.specification.vendor", "Oracle Corporation".into());
    properties.insert(
        "java.specification.version",
        Cow::Owned(specification_version.clone()),
    );
    // TODO: implement java.specification.maintenance.version
    properties.insert("java.specification.maintenance.version", Cow::Borrowed(""));
    properties.insert("java.vendor", "ristretto".into());
    properties.insert(
        "java.vendor.url",
        "https://github.com/theseus-rs/ristretto".into(),
    );
    let vm_version = env!("CARGO_PKG_VERSION");
    properties.insert("java.vendor.version", vm_version.into());
    let java_version = vm.java_version();
    properties.insert("java.version", java_version.to_string().into());
    let architecture_bits = usize::BITS;
    let vm_name =
        format!("ristretto {vm_version} (Java {java_version}) {architecture_bits}-bit VM");
    properties.insert("java.vm.name", vm_name.into());
    let vm_info = if vm.is_jit_enabled() {
        "mixed mode"
    } else {
        "interpreted mode"
    };
    properties.insert("java.vm.info", Cow::Borrowed(vm_info));
    properties.insert(
        "java.vm.specification.name",
        "Java Virtual Machine Specification".into(),
    );
    properties.insert(
        "java.vm.specification.vendor",
        "Oracle and Ristretto".into(),
    );
    properties.insert(
        "java.vm.specification.version",
        Cow::Owned(specification_version),
    );
    properties.insert("java.vm.vendor", "ristretto".into());
    properties.insert("java.vm.version", vm_version.into());
    if vm.is_jit_enabled() {
        properties.insert("sun.management.compiler", "Ristretto JIT Compiler".into());
    }

    #[cfg(not(target_os = "windows"))]
    properties.insert("line.separator", "\n".into());
    #[cfg(target_os = "windows")]
    properties.insert("line.separator", "\r\n".into());

    properties.insert("native.encoding", native_encoding());

    properties.insert("os.arch", host_os_arch().into());
    properties.insert("os.name", host_os_name().into());
    properties.insert("os.version", Cow::Borrowed(host_os_version()));

    #[cfg(not(target_os = "windows"))]
    properties.insert("path.separator", ":".into());
    #[cfg(target_os = "windows")]
    properties.insert("path.separator", ";".into());

    // TODO: implement socksNonProxyHosts
    properties.insert("socksNonProxyHosts", Cow::Borrowed(""));
    // TODO: implement socksProxyHost
    properties.insert("socksProxyHost", Cow::Borrowed(""));
    // TODO: implement socksProxyPort
    properties.insert("socksProxyPort", Cow::Borrowed(""));

    properties.insert("stderr.encoding", Cow::Borrowed("UTF-8"));
    properties.insert("stdin.encoding", console_input_encoding());
    properties.insert("stdout.encoding", Cow::Borrowed("UTF-8"));

    // TODO: implement sun.arch.abi
    properties.insert("sun.arch.abi", Cow::Borrowed(""));
    properties.insert(
        "sun.arch.data.model",
        Cow::Owned(architecture_bits.to_string()),
    );
    #[cfg(target_endian = "little")]
    properties.insert("sun.cpu.endian", "little".into());
    #[cfg(target_endian = "big")]
    properties.insert("sun.cpu.endian", "big".into());
    // TODO: implement sun.cpu.isalist
    properties.insert("sun.cpu.isalist", Cow::Borrowed(""));
    #[cfg(target_endian = "little")]
    properties.insert("sun.io.unicode.encoding", "UnicodeLittle".into());
    #[cfg(target_endian = "big")]
    properties.insert("sun.io.unicode.encoding", "UnicodeBig".into());
    properties.insert("sun.jnu.encoding", native_encoding());
    // TODO: implement sun.os.patch.level
    properties.insert("sun.os.patch.level", Cow::Borrowed(""));
    properties.insert("sun.stderr.encoding", Cow::Borrowed("UTF-8"));
    properties.insert("sun.stdout.encoding", Cow::Borrowed("UTF-8"));

    properties.insert("user.country", Cow::Owned(country_owned));
    let current_dir = env::current_dir().map_err(|error| InternalError(error.to_string()))?;
    properties.insert(
        "user.dir",
        current_dir.to_string_lossy().into_owned().into(),
    );
    properties.insert("user.home", host_user_home().into());
    properties.insert("user.language", Cow::Owned(language_owned));
    // Containers may run with a UID that has no passwd entry. Like OpenJDK,
    // report an unknown user rather than failing system property initialization.
    properties.insert("user.name", host_user_name().into());
    // TODO: implement user.script
    properties.insert("user.script", Cow::Borrowed(""));
    // TODO: implement user.variant
    properties.insert("user.variant", Cow::Borrowed(""));
    Ok(properties)
}

/// Returns the Java charset name for the native (ANSI) code page.
#[cfg_attr(target_os = "windows", expect(unsafe_code))]
pub(crate) fn native_encoding() -> Cow<'static, str> {
    #[cfg(target_os = "windows")]
    {
        unsafe extern "system" {
            fn GetACP() -> u32;
        }
        // SAFETY: `GetACP` takes no arguments and returns the current ANSI code page.
        let cp = unsafe { GetACP() };
        code_page_to_charset(cp)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Cow::Borrowed("UTF-8")
    }
}

/// Returns the Java charset name for the console output code page.
#[cfg_attr(target_os = "windows", expect(unsafe_code))]
fn console_output_encoding() -> Cow<'static, str> {
    #[cfg(target_os = "windows")]
    {
        unsafe extern "system" {
            fn GetConsoleOutputCP() -> u32;
        }
        // SAFETY: `GetConsoleOutputCP` takes no arguments and returns the console output code page.
        let cp = unsafe { GetConsoleOutputCP() };
        code_page_to_charset(cp)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Cow::Borrowed("UTF-8")
    }
}

/// Returns the Java charset name for the console input code page.
#[cfg_attr(target_os = "windows", expect(unsafe_code))]
pub(crate) fn console_input_encoding() -> Cow<'static, str> {
    #[cfg(target_os = "windows")]
    {
        unsafe extern "system" {
            fn GetConsoleCP() -> u32;
        }
        // SAFETY: `GetConsoleCP` takes no arguments and returns the console input code page.
        let cp = unsafe { GetConsoleCP() };
        code_page_to_charset(cp)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Cow::Borrowed("UTF-8")
    }
}

/// Converts a Windows code page number to a Java charset name.
#[cfg(target_os = "windows")]
fn code_page_to_charset(code_page: u32) -> Cow<'static, str> {
    match code_page {
        65001 => Cow::Borrowed("UTF-8"),
        _ => Cow::Owned(format!("Cp{code_page}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_os_arch_uses_openjdk_platform_names() {
        for (arch, os, big_endian, expected) in [
            ("x86", "linux", false, "i386"),
            ("x86", "windows", false, "x86"),
            ("x86_64", "linux", false, "amd64"),
            ("x86_64", "windows", false, "amd64"),
            ("x86_64", "macos", false, "x86_64"),
            ("aarch64", "macos", false, "aarch64"),
            ("powerpc64", "linux", true, "ppc64"),
            ("powerpc64", "linux", false, "ppc64le"),
            ("mips", "linux", true, "mips"),
            ("mips", "linux", false, "mipsel"),
            ("mipsel", "linux", false, "mipsel"),
        ] {
            assert_eq!(java_os_arch(arch, os, big_endian), expected);
        }
    }

    #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
    #[tokio::test]
    async fn java_8_boot_class_path_includes_resources() -> Result<()> {
        let (vm, _thread) = crate::test::java8_thread().await?;
        let properties = system_properties(vm.as_ref())?;
        let boot_class_path = properties
            .get("sun.boot.class.path")
            .expect("sun.boot.class.path");
        #[cfg(not(target_family = "wasm"))]
        let entries =
            env::split_paths(std::ffi::OsStr::new(boot_class_path.as_ref())).collect::<Vec<_>>();
        #[cfg(target_os = "wasi")]
        let entries = boot_class_path
            .split(':')
            .map(std::path::PathBuf::from)
            .collect::<Vec<_>>();
        let library_path = vm.java_home().join("jre").join("lib");

        assert!(entries.contains(&library_path.join("resources.jar")));
        assert!(entries.contains(&library_path.join("rt.jar")));
        assert_eq!(
            vm.java_home().join("jre").to_string_lossy(),
            properties.get("java.home").expect("java.home").as_ref()
        );
        Ok(())
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    #[tokio::test]
    async fn java_8_boot_class_path_is_omitted() -> Result<()> {
        let (vm, _thread) = crate::test::java8_thread().await?;
        let properties = system_properties(vm.as_ref())?;

        assert!(!properties.contains_key("sun.boot.class.path"));
        assert_eq!(
            vm.java_home().join("jre").to_string_lossy(),
            properties.get("java.home").expect("java.home").as_ref()
        );
        Ok(())
    }

    #[test]
    fn test_parse_native_access_runtime_args_skips_option_values() {
        let args = vec![
            "-cp".to_string(),
            "--enable-native-access=FAKE".to_string(),
            "--module-path".to_string(),
            "--illegal-native-access=allow".to_string(),
            "--illegal-native-access=deny".to_string(),
            "--enable-native-access=ALL-UNNAMED".to_string(),
            "--enable-native-access".to_string(),
            "my.mod".to_string(),
        ];
        let (illegal, enables) = parse_native_access_runtime_args(&args);
        assert_eq!(illegal.as_deref(), Some("deny"));
        assert_eq!(enables, vec!["ALL-UNNAMED", "my.mod"]);
    }

    #[test]
    fn test_parse_illegal_access_runtime_arg() {
        let args = vec![
            "-cp".to_string(),
            "--illegal-access=ignored".to_string(),
            "--illegal-access=".to_string(),
            "--illegal-access=permit".to_string(),
            "--illegal-access".to_string(),
            "warn".to_string(),
            "--illegal-access".to_string(),
            String::new(),
            "--illegal-access=deny".to_string(),
        ];
        assert_eq!(
            parse_illegal_access_runtime_arg(&args).as_deref(),
            Some("deny")
        );
        assert_eq!(
            parse_illegal_access_runtime_arg(&[
                "--illegal-access".to_string(),
                "debug".to_string()
            ])
            .as_deref(),
            Some("debug")
        );
        assert_eq!(
            parse_illegal_access_runtime_arg(&["--illegal-access".to_string()]),
            None
        );
        assert_eq!(parse_illegal_access_runtime_arg(&[]), None);
        assert!(takes_separate_option_value("--illegal-access"));
    }

    #[tokio::test]
    async fn test_apply_native_access_properties_jep472_hardening() -> Result<()> {
        // Java 25: `-Djdk.module.illegal.native.access=allow` MUST NOT override default `"warn"`.
        let (vm25, _t25) = crate::test::thread().await?;
        let mut props25 = AHashMap::new();
        props25.insert(
            "jdk.module.illegal.native.access".to_string(),
            "allow".to_string(),
        );
        apply_native_access_properties(vm25.as_ref(), &mut props25);
        assert_eq!(
            props25
                .get("jdk.module.illegal.native.access")
                .map(String::as_str),
            Some("warn")
        );

        // Java 17: must NOT leak `jdk.module.illegal.native.access` when flag was not passed.
        let (vm17, _t17) = crate::test::java17_thread().await?;
        let mut props17 = AHashMap::new();
        apply_native_access_properties(vm17.as_ref(), &mut props17);
        assert!(!props17.contains_key("jdk.module.illegal.native.access"));
        Ok(())
    }

    #[tokio::test]
    async fn test_java_vm_info_property_matches_jit_mode() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let props = system_properties(vm.as_ref())?;
        let expected = if vm.is_jit_enabled() {
            "mixed mode"
        } else {
            "interpreted mode"
        };
        assert_eq!(props.get("java.vm.info").map(AsRef::as_ref), Some(expected));
        Ok(())
    }

    #[tokio::test]
    async fn test_host_user_name_matches_system_properties() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let props = system_properties(vm.as_ref())?;
        let name = host_user_name();
        assert_eq!(
            props.get("user.name").map(AsRef::as_ref),
            Some(name.as_str())
        );
        #[cfg(not(target_family = "wasm"))]
        assert_ne!(name, "");
        Ok(())
    }

    #[test]
    fn test_parse_native_access_runtime_args_separate_and_empty_forms() {
        let args = vec![
            "--illegal-native-access=".to_string(),
            "--illegal-native-access".to_string(),
            "allow".to_string(),
            "--illegal-native-access".to_string(),
            String::new(),
            "--enable-native-access=".to_string(),
            "--enable-native-access".to_string(),
            String::new(),
            "--enable-native-access".to_string(),
            "mod.a".to_string(),
            "--illegal-native-access".to_string(),
        ];
        let (illegal, enables) = parse_native_access_runtime_args(&args);
        assert_eq!(illegal.as_deref(), Some("allow"));
        assert_eq!(enables, vec!["mod.a"]);
        assert_eq!(
            parse_native_access_runtime_args(&["--enable-native-access".to_string()]),
            (None, Vec::new())
        );

        assert_ne!(host_temp_dir(), "");
        assert_ne!(native_encoding().as_ref(), "");
        assert_ne!(console_output_encoding().as_ref(), "");
        assert_ne!(console_input_encoding().as_ref(), "");
    }

    #[tokio::test]
    async fn test_serialized_and_system_properties_java8_and_runtime_args() -> Result<()> {
        use ristretto_classfile::VerifyMode;
        use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION};
        use ristretto_gc::GarbageCollector;
        use ristretto_vm::{ConfigurationBuilder, VM as RistrettoVm};
        use std::path::PathBuf;

        let (_vm8, thread8) = crate::test::java8_thread().await?;
        let ser8 = serialized(&thread8, false).await?;
        assert!(!ser8.is_null());
        let agent8 = serialized(&thread8, true).await?;
        assert!(!agent8.is_null());
        let sys8 = system(&thread8).await?;
        assert!(sys8.contains_key("java.home"));

        // Configure VM with explicit --illegal-access, --illegal-native-access, --enable-native-access,
        // and interpreted mode.
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let class_path = ClassPath::from(&[cargo_manifest.join("..").join("classes")]);
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let config = ConfigurationBuilder::new()
            .class_path(class_path)
            .java_version(DEFAULT_JAVA_VERSION)
            .add_system_property("java.awt.headless", "true")
            .add_system_property("jdk.module.enable.native.access.0", "preexisting")
            .add_runtime_argument("--illegal-access=warn")
            .add_runtime_argument("--illegal-native-access=deny")
            .add_runtime_argument("--enable-native-access=ALL-UNNAMED")
            .verify_mode(VerifyMode::None)
            .garbage_collector(gc)
            .interpreted(true)
            .batch_compilation(false)
            .build()?;
        let vm = RistrettoVm::new(config).await?;
        let merged = merged_system_properties(vm.as_ref())?;
        assert_eq!(
            merged.get("jdk.module.illegalAccess").map(String::as_str),
            Some("warn")
        );
        assert_eq!(
            merged
                .get("jdk.module.illegal.native.access")
                .map(String::as_str),
            Some("deny")
        );
        assert_eq!(
            merged
                .get("jdk.module.enable.native.access.1")
                .map(String::as_str),
            Some("ALL-UNNAMED")
        );
        assert_eq!(
            merged.get("java.vm.info").map(String::as_str),
            Some("interpreted mode")
        );
        Ok(())
    }
}
