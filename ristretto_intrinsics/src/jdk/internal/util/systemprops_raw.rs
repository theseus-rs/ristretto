use crate::locale::detect_default_locale;
use crate::properties;
use ahash::AHashMap;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::path::MAIN_SEPARATOR_STR;
use std::sync::Arc;

#[expect(
    clippy::too_many_lines,
    reason = "populates indexed JDK 17/21/25 platform properties directly without intermediate map"
)]
#[intrinsic_method(
    "jdk/internal/util/SystemProps$Raw.platformProperties()[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn platform_properties<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let string_array_class = thread.class("[Ljava/lang/String;").await?;
    let java_version = vm.java_major_version();

    // Reuse shared Java String instances for repeated values (17 empty strings, UTF-8, locale,
    // native encoding) and avoid computing/allocating VM-only properties discarded by this call.
    let empty = "".to_object(&thread).await?;
    let utf8 = "UTF-8".to_object(&thread).await?;
    let (language_str, country_opt) = detect_default_locale();
    let language = language_str.to_object(&thread).await?;
    let country = match country_opt {
        Some(c) if !c.is_empty() => c.to_object(&thread).await?,
        _ => empty.clone(),
    };
    let native_enc_cow = properties::native_encoding();
    let native_enc = if native_enc_cow.as_ref() == "UTF-8" {
        utf8.clone()
    } else {
        native_enc_cow.as_ref().to_object(&thread).await?
    };
    let file_sep = MAIN_SEPARATOR_STR.to_object(&thread).await?;
    let tmp_dir = properties::host_temp_dir().to_object(&thread).await?;
    #[cfg(target_os = "windows")]
    let line_sep = "\r\n".to_object(&thread).await?;
    #[cfg(not(target_os = "windows"))]
    let line_sep = "\n".to_object(&thread).await?;
    let os_arch = properties::host_os_arch().to_object(&thread).await?;
    let os_name = properties::host_os_name().to_object(&thread).await?;
    let os_ver_str = properties::host_os_version();
    let os_version = if os_ver_str.is_empty() {
        empty.clone()
    } else {
        os_ver_str.to_object(&thread).await?
    };
    #[cfg(target_os = "windows")]
    let path_sep = ";".to_object(&thread).await?;
    #[cfg(not(target_os = "windows"))]
    let path_sep = ":".to_object(&thread).await?;
    let data_model = usize::BITS.to_string().to_object(&thread).await?;
    #[cfg(target_endian = "little")]
    let cpu_endian = "little".to_object(&thread).await?;
    #[cfg(target_endian = "big")]
    let cpu_endian = "big".to_object(&thread).await?;
    #[cfg(target_endian = "little")]
    let unicode_enc = "UnicodeLittle".to_object(&thread).await?;
    #[cfg(target_endian = "big")]
    let unicode_enc = "UnicodeBig".to_object(&thread).await?;
    let current_dir = std::env::current_dir()
        .map_err(|error| InternalError(error.to_string()))?
        .to_string_lossy()
        .into_owned()
        .to_object(&thread)
        .await?;
    let user_home = properties::host_user_home().to_object(&thread).await?;
    let user_name_str = properties::host_user_name();
    let user_name = if user_name_str.is_empty() {
        empty.clone()
    } else {
        user_name_str.to_object(&thread).await?
    };

    // Platform properties must be returned in exact index order expected by `SystemProps$Raw`.
    let mut properties: Vec<Value> = Vec::with_capacity(42);
    properties.push(country.clone()); // user.country
    properties.push(language.clone()); // user.language
    properties.push(empty.clone()); // user.script
    properties.push(empty.clone()); // user.variant
    if java_version < JAVA_25.java() {
        properties.push(native_enc.clone()); // native.encoding
    }
    properties.push(file_sep); // file.separator
    properties.push(country); // format.country
    properties.push(language); // format.language
    properties.push(empty.clone()); // format.script
    properties.push(empty.clone()); // format.variant
    properties.push(empty.clone()); // ftp.nonProxyHosts
    properties.push(empty.clone()); // ftp.proxyHost
    properties.push(empty.clone()); // ftp.proxyPort
    properties.push(empty.clone()); // http.nonProxyHosts
    properties.push(empty.clone()); // http.proxyHost
    properties.push(empty.clone()); // http.proxyPort
    properties.push(empty.clone()); // https.proxyHost
    properties.push(empty.clone()); // https.proxyPort
    properties.push(tmp_dir); // java.io.tmpdir
    properties.push(line_sep); // line.separator
    if java_version >= JAVA_25.java() {
        properties.push(native_enc.clone()); // native.encoding
    }
    properties.push(os_arch); // os.arch
    properties.push(os_name); // os.name
    properties.push(os_version); // os.version
    properties.push(path_sep); // path.separator
    properties.push(empty.clone()); // socksNonProxyHosts
    properties.push(empty.clone()); // socksProxyHost
    properties.push(empty.clone()); // socksProxyPort
    if java_version >= JAVA_21.java() {
        properties.push(utf8.clone()); // stderr.encoding
        if java_version >= JAVA_25.java() {
            let stdin_cow = properties::console_input_encoding();
            let stdin_enc = if stdin_cow.as_ref() == "UTF-8" {
                utf8.clone()
            } else if stdin_cow.as_ref() == native_enc_cow.as_ref() {
                native_enc.clone()
            } else {
                stdin_cow.as_ref().to_object(&thread).await?
            };
            properties.push(stdin_enc); // stdin.encoding
        }
        properties.push(utf8.clone()); // stdout.encoding
    }
    properties.push(empty.clone()); // sun.arch.abi
    properties.push(data_model); // sun.arch.data.model
    properties.push(cpu_endian); // sun.cpu.endian
    properties.push(empty.clone()); // sun.cpu.isalist
    properties.push(unicode_enc); // sun.io.unicode.encoding
    properties.push(native_enc); // sun.jnu.encoding
    properties.push(empty); // sun.os.patch.level
    if java_version <= JAVA_17.java() {
        properties.push(utf8.clone()); // sun.stderr.encoding
        properties.push(utf8); // sun.stdout.encoding
    }
    properties.push(current_dir); // user.dir
    properties.push(user_home); // user.home
    properties.push(user_name); // user.name

    let reference = Reference::try_from((string_array_class, properties))?;
    let result = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(result))
}

/// Collects the VM-supplied system properties (`java.home`, `java.class.path`, `java.vm.*`,
/// `java.library.path`, AWT/font flags, and command-line `-D` properties).
pub(crate) fn collect_vm_properties<V: VM>(vm: &V) -> AHashMap<String, String> {
    let java_home = vm.java_home();
    let class_path = vm.class_path().to_string();
    let vm_version = env!("CARGO_PKG_VERSION");
    let java_version = vm.java_version();
    let architecture_bits = usize::BITS;
    let vm_name =
        format!("ristretto {vm_version} (Java {java_version}) {architecture_bits}-bit VM");
    let mut system_properties = vm.system_properties().clone();
    system_properties.insert(
        "java.home".to_string(),
        java_home.to_string_lossy().to_string(),
    );
    system_properties.insert("java.class.path".to_string(), class_path);
    system_properties.insert(
        "java.vm.specification.name".to_string(),
        "Java Virtual Machine Specification".to_string(),
    );
    system_properties.insert(
        "java.vm.specification.version".to_string(),
        vm.java_major_version().to_string(),
    );
    system_properties.insert(
        "java.vm.specification.vendor".to_string(),
        "Oracle and Ristretto".to_string(),
    );
    system_properties.insert("java.vm.vendor".to_string(), "ristretto".to_string());
    system_properties.insert("java.vm.version".to_string(), vm_version.to_string());
    system_properties.insert("java.vm.name".to_string(), vm_name);
    let vm_info = if vm.is_jit_enabled() {
        "mixed mode"
    } else {
        "interpreted mode"
    };
    system_properties.insert("java.vm.info".to_string(), vm_info.to_string());
    if vm.is_jit_enabled() {
        system_properties
            .entry("sun.management.compiler".to_string())
            .or_insert_with(|| "Ristretto JIT Compiler".to_string());
    }
    system_properties
        .entry("java.library.path".to_string())
        .or_insert_with(|| properties::default_java_library_path(vm));
    // Propagate `--illegal-native-access` and `--enable-native-access` runtime arguments into
    // `jdk.module.*` system properties so `ModuleBootstrap` observes them directly.
    properties::apply_native_access_properties(vm, &mut system_properties);
    if crate::sun::awt::display_state::AwtDisplayState::is_headful(vm) {
        system_properties
            .entry("java.awt.headless".to_string())
            .or_insert_with(|| "false".to_string());
        system_properties
            .entry("sun.java2d.opengl".to_string())
            .or_insert_with(|| "false".to_string());
        system_properties
            .entry("sun.java2d.xrender".to_string())
            .or_insert_with(|| "false".to_string());
        system_properties
            .entry("sun.java2d.d3d".to_string())
            .or_insert_with(|| "false".to_string());
        system_properties
            .entry("sun.java2d.metal".to_string())
            .or_insert_with(|| "false".to_string());
    } else if vm.has_display_backend() {
        system_properties
            .entry("java.awt.headless".to_string())
            .or_insert_with(|| "true".to_string());
    }
    #[cfg(target_os = "windows")]
    let boot_library_path = java_home.join("bin");
    #[cfg(not(target_os = "windows"))]
    let boot_library_path = java_home.join("lib");
    system_properties
        .entry("sun.boot.library.path".to_string())
        .or_insert_with(|| boot_library_path.to_string_lossy().to_string());
    // Route JDK 25+ text layout through SunLayoutEngine native intrinsics rather than FFM lookup
    // of symbols in the intrinsic-intercepted fontmanager library.
    system_properties
        .entry("sun.font.layout.ffm".to_string())
        .or_insert_with(|| "false".to_string());
    system_properties
}

#[intrinsic_method(
    "jdk/internal/util/SystemProps$Raw.vmProperties()[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn vm_properties<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let system_properties = collect_vm_properties(&*vm);

    let mut properties: Vec<Value> = Vec::with_capacity(system_properties.len() * 2);
    for (key, value) in system_properties {
        let key = key.to_object(&thread).await?;
        let value = value.to_object(&thread).await?;
        properties.push(key);
        properties.push(value);
    }

    let string_array_class = thread.class("[Ljava/lang/String;").await?;
    let reference = Reference::try_from((string_array_class, properties))?;
    let result = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_platform_and_vm_properties_across_jdk_versions() -> Result<()> {
        for thread in [
            crate::test::java17_thread().await?.1,
            crate::test::java21_thread().await?.1,
            crate::test::java25_thread().await?.1,
        ] {
            let platform = platform_properties(Arc::clone(&thread), Parameters::default())
                .await?
                .expect("platform properties");
            let platform_vals: Vec<Value> = platform.try_into()?;
            assert!(platform_vals.len() >= 38);

            let vm_props = vm_properties(thread, Parameters::default())
                .await?
                .expect("vm properties");
            let vm_vals: Vec<Value> = vm_props.try_into()?;
            assert!(vm_vals.len() >= 10);
            assert_eq!(vm_vals.len() % 2, 0);
        }

        // Also cover interpreted-mode VM property collection
        let config = ristretto_vm::ConfigurationBuilder::new()
            .interpreted(true)
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let props = collect_vm_properties(&*vm);
        assert_eq!(
            props.get("java.vm.info").map(String::as_str),
            Some("interpreted mode")
        );
        Ok(())
    }
}
