use crate::Result;
use crate::intrinsic_methods::intrinsics::static_registry;
use crate::thread::Thread;
use ristretto_classfile::Version;
use tracing::error;

/// Synchronous intrinsic specialized for this VM.
pub type SyncIntrinsicMethod = ristretto_types::SyncIntrinsicMethod<Thread>;
/// Suspending intrinsic specialized for this VM.
pub type AsyncIntrinsicMethod = ristretto_types::AsyncIntrinsicMethod<Thread>;
/// Typed intrinsic implementation specialized for this VM.
pub type IntrinsicMethod = ristretto_types::IntrinsicMethod<Thread>;

/// Registry for mapping Java intrinsic methods to their Rust implementations.
///
/// The `MethodRegistry` maintains a mapping between Java native methods and their
/// corresponding Rust implementations (intrinsic methods). It's a core component
/// of the JVM implementation that handles the execution of native code when
/// Java code calls a native method.
///
/// # Java Version Support
///
/// The registry is version-aware and will register different sets of native methods
/// based on the Java version being targeted. This allows for compatibility with
/// multiple Java versions while providing the appropriate native implementations
/// for each version.
///
/// # Registration Process
///
/// Methods are registered with a unique key composed of:
/// - The fully qualified class name (e.g., `java/lang/Object`)
/// - The method name (e.g., `hashCode`)
/// - The method descriptor (e.g., `()I`)
///
/// This forms a fully qualified method signature like `java/lang/Object.hashCode()I`.
#[derive(Debug)]
pub struct MethodRegistry {
    registry: ristretto_types::StaticIntrinsicRegistry<Thread>,
}

impl MethodRegistry {
    /// Select the compile-time static registry for a supported Java release family.
    ///
    /// # Errors
    /// Kept fallible for API compatibility.
    pub fn new(version: &Version) -> Result<Self> {
        Ok(Self {
            registry: static_registry(*version),
        })
    }

    /// Returns the number of registered intrinsic methods for this release.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.registry.len()
    }

    /// Registration signatures for cross-OS coverage tests.
    #[cfg(test)]
    #[must_use]
    pub fn signatures_for_os(version: &Version, os: &str) -> &'static [&'static str] {
        ristretto_intrinsics::signatures_for_os(version, os)
    }

    /// Looks up a intrinsic method implementation by its fully qualified signature.
    ///
    /// This method attempts to find an intrinsic method implementation by its Java class name,
    /// method name, and method descriptor. If found, it returns a reference to the
    /// `IntrinsicMethod` function; otherwise, it returns `None`.
    #[must_use]
    pub fn method(
        &self,
        class_name: &str,
        method_name: &str,
        method_descriptor: &str,
    ) -> Option<&IntrinsicMethod> {
        // Try to use a stack buffer to avoid heap allocation for typical method signatures
        // Most Java method signatures are under 256 bytes
        const STACK_BUFFER_SIZE: usize = 256;
        let total_len = class_name.len() + 1 + method_name.len() + method_descriptor.len();

        if total_len <= STACK_BUFFER_SIZE {
            // Fast path: use stack buffer for small signatures
            let mut buffer = [0u8; STACK_BUFFER_SIZE];
            let mut pos: usize = 0;

            let class_end = pos.checked_add(class_name.len())?;
            buffer
                .get_mut(pos..class_end)?
                .copy_from_slice(class_name.as_bytes());
            pos = class_end;

            *buffer.get_mut(pos)? = b'.';
            pos = pos.checked_add(1)?;

            let method_end = pos.checked_add(method_name.len())?;
            buffer
                .get_mut(pos..method_end)?
                .copy_from_slice(method_name.as_bytes());
            pos = method_end;

            let descriptor_end = pos.checked_add(method_descriptor.len())?;
            buffer
                .get_mut(pos..descriptor_end)?
                .copy_from_slice(method_descriptor.as_bytes());
            pos = descriptor_end;

            let Some(signature_bytes) = buffer.get(..pos) else {
                error!(
                    "Failed to construct method signature for {class_name}.{method_name}{method_descriptor}"
                );
                return None;
            };
            let Ok(method_signature) = std::str::from_utf8(signature_bytes) else {
                error!(
                    "Failed to construct method signature for {class_name}.{method_name}{method_descriptor}"
                );
                return None;
            };
            self.registry.get(method_signature)
        } else {
            // Slow path: fall back to heap allocation for unusually long signatures
            let mut method_signature = String::with_capacity(
                class_name.len() + 1 + method_name.len() + method_descriptor.len(),
            );
            method_signature.push_str(class_name);
            method_signature.push('.');
            method_signature.push_str(method_name);
            method_signature.push_str(method_descriptor);
            self.registry.get(method_signature.as_str())
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::vm;
    use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25};
    use ristretto_classloader::runtime;
    use ristretto_classloader::{
        Class, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION,
    };
    use std::sync::Mutex;

    static RUNTIME_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_static_tables_are_strictly_sorted_and_unique() -> Result<()> {
        for version in [JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25] {
            let method_registry = MethodRegistry::new(&version)?;
            let entries = method_registry.registry.entries();
            assert!(!entries.is_empty());
            assert!(method_registry.len() >= entries.len());
            for pair in entries.windows(2) {
                let first = pair.first().expect("window first").0;
                let second = pair.get(1).expect("window second").0;
                assert!(
                    first < second,
                    "static intrinsic table for {version} out of order: {first} >= {second}"
                );
            }
            // Spot-check binary search against first, middle, and last entries.
            for idx in [0, entries.len() / 2, entries.len() - 1] {
                let sig = entries.get(idx).expect("entry").0;
                assert!(method_registry.registry.get(sig).is_some());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_method() -> Result<()> {
        let method_registry = MethodRegistry::new(&JAVA_21).expect("valid registry");
        let result = method_registry.method("java/lang/Object", "hashCode", "()I");
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_method_not_found() -> Result<()> {
        let method_registry = MethodRegistry::new(&JAVA_21).expect("valid registry");
        let result = method_registry.method("foo", "hashCode", "()I");
        assert!(result.is_none());
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[test]
    fn test_plain_datagram_send_version_registration() {
        const CLASS: &str = "java/net/PlainDatagramSocketImpl";
        const DESCRIPTOR: &str = "(Ljava/net/DatagramPacket;)V";

        let java_8 = MethodRegistry::new(&JAVA_8).expect("valid registry");
        assert!(java_8.method(CLASS, "send", DESCRIPTOR).is_some());
        assert!(java_8.method(CLASS, "send0", DESCRIPTOR).is_none());

        let java_11 = MethodRegistry::new(&JAVA_11).expect("valid registry");
        assert!(java_11.method(CLASS, "send", DESCRIPTOR).is_some());
        assert!(java_11.method(CLASS, "send0", DESCRIPTOR).is_some());

        let java_17 = MethodRegistry::new(&JAVA_17).expect("valid registry");
        assert!(java_17.method(CLASS, "send", DESCRIPTOR).is_none());
        assert!(java_17.method(CLASS, "send0", DESCRIPTOR).is_some());
    }

    /// Get all the intrinsic methods for a given Java runtime targeting the specified OS / arch.
    async fn get_intrinsic_methods(version: &str, os: &str, arch: &str) -> Result<Vec<String>> {
        let (java_home, _java_version, class_loader) =
            runtime::version_class_loader_for_os(version, os, arch).await?;
        let mut entries: Vec<_> = class_loader.class_path().iter().cloned().collect();
        if version == JAVA_8_VERSION {
            // Java 8 installs the SunEC native declarations in its extension provider.
            entries.push(ristretto_classloader::ClassPathEntry::new(
                java_home
                    .join("jre")
                    .join("lib")
                    .join("ext")
                    .join("sunec.jar"),
            ));
        }
        let class_path = ristretto_classloader::ClassPath::new(entries);
        let class_names = class_path.class_names().await?;
        let mut intrinsic_methods = Vec::new();
        for class_name in class_names {
            let lower_class_name = class_name.to_lowercase();
            // Skip GraalVM and Hotspot classes
            if lower_class_name.contains("graalvm") || lower_class_name.contains("hotspot") {
                continue;
            }

            // Construct one class at a time without retaining it in the loader's cache.
            // Class::from also supplies the synthetic method-handle intrinsics we verify.
            let class_file = class_path.read_class(&class_name).await?;
            let class = Class::from(None, class_file)?;
            for method in class.methods() {
                if method.is_native() {
                    let method_name = method.name();
                    let method_descriptor = method.descriptor();
                    intrinsic_methods
                        .push(format!("{class_name}.{method_name}{method_descriptor}"));
                }
            }
        }
        intrinsic_methods.sort();
        Ok(intrinsic_methods)
    }

    /// Get all the methods registered for a given Java version on the given target OS,
    /// regardless of the host platform.
    fn get_registry_methods(version: &str, os: &str) -> Result<Vec<String>> {
        let version_major = version.split_once('.').unwrap_or_default().0;
        let java_major_version: u16 = version_major.parse()?;
        let class_file_version =
            Version::from(java_major_version + vm::CLASS_FILE_MAJOR_VERSION_OFFSET, 0)?;
        let mut registry_methods: Vec<String> =
            MethodRegistry::signatures_for_os(&class_file_version, os)
                .iter()
                .map(|s| (*s).to_string())
                .collect();
        registry_methods.sort();
        Ok(registry_methods)
    }

    fn push_unsafe_ordered_methods(version_major: u16, required_methods: &mut Vec<String>) {
        // Direct Acquire/Release/Opaque Unsafe intrinsics enforce exact memory ordering
        // without a full SeqCst fence or intermediate Java frame hop to *Volatile.
        for (name, desc) in [
            ("Boolean", "Z"),
            ("Byte", "B"),
            ("Char", "C"),
            ("Double", "D"),
            ("Float", "F"),
            ("Int", "I"),
            ("Long", "J"),
            ("Short", "S"),
        ] {
            required_methods.extend([
                format!("jdk/internal/misc/Unsafe.get{name}Acquire(Ljava/lang/Object;J){desc}"),
                format!("jdk/internal/misc/Unsafe.get{name}Opaque(Ljava/lang/Object;J){desc}"),
                format!("jdk/internal/misc/Unsafe.put{name}Release(Ljava/lang/Object;J{desc})V"),
                format!("jdk/internal/misc/Unsafe.put{name}Opaque(Ljava/lang/Object;J{desc})V"),
            ]);
        }
        let ref_name = if version_major == JAVA_11.java() {
            "Object"
        } else {
            "Reference"
        };
        required_methods.extend([
            format!(
                "jdk/internal/misc/Unsafe.get{ref_name}Acquire(Ljava/lang/Object;J)Ljava/lang/Object;"
            ),
            format!(
                "jdk/internal/misc/Unsafe.get{ref_name}Opaque(Ljava/lang/Object;J)Ljava/lang/Object;"
            ),
            format!(
                "jdk/internal/misc/Unsafe.put{ref_name}Release(Ljava/lang/Object;JLjava/lang/Object;)V"
            ),
            format!(
                "jdk/internal/misc/Unsafe.put{ref_name}Opaque(Ljava/lang/Object;JLjava/lang/Object;)V"
            ),
        ]);
    }

    #[expect(clippy::too_many_lines)]
    fn required_methods_for_runtime(version_major: u16, os: &str) -> Vec<String> {
        // Required methods for ristretto; some are version-specific or OS-specific
        let mut required_methods = vec![
            "java/lang/Object.<init>()V".to_string(),
            "jdk/internal/module/ModuleBootstrap.boot()Ljava/lang/ModuleLayer;".to_string(),
        ];

        if version_major >= JAVA_11.java() {
            // This Java fallback needs the primitive zero value supplied by the compiled
            // try-finally adapter when a target throws.
            required_methods.push(
                "java/lang/invoke/MethodHandleImpl.tryFinally(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;[Ljava/lang/Object;)Ljava/lang/Object;"
                    .to_string(),
            );
            // Unsafe's Java implementations round field offsets to machine words. Ristretto
            // resolves these two exchanges against the addressed storage slot instead.
            required_methods.extend([
                "jdk/internal/misc/Unsafe.compareAndExchangeByte(Ljava/lang/Object;JBB)B"
                    .to_string(),
                "jdk/internal/misc/Unsafe.compareAndExchangeShort(Ljava/lang/Object;JSS)S"
                    .to_string(),
            ]);
            push_unsafe_ordered_methods(version_major, &mut required_methods);
            required_methods.extend([
                "jdk/internal/loader/BootLoader.findResource(Ljava/lang/String;Ljava/lang/String;)Ljava/net/URL;"
                    .to_string(),
                "jdk/internal/loader/BootLoader.findResourceAsStream(Ljava/lang/String;Ljava/lang/String;)Ljava/io/InputStream;"
                    .to_string(),
            ]);
        }
        // Java 11 update releases changed these native signatures. The registry must retain both
        // datagram send variants, the early NativeLibrary signature, and the pre-cgroupv2
        // cgroupv1 Metrics signature across Java 11 homes.
        if version_major == JAVA_11.java() {
            required_methods.push(
                "java/lang/ClassLoader$NativeLibrary.load0(Ljava/lang/String;Z)Z".to_string(),
            );
            if os == "linux" {
                required_methods.push(
                    "jdk/internal/platform/cgroupv1/Metrics.isUseContainerSupport()Z".to_string(),
                );
            }
            if os != "windows" {
                required_methods.push(
                    "java/net/PlainDatagramSocketImpl.send(Ljava/net/DatagramPacket;)V".to_string(),
                );
                required_methods.push(
                    "java/net/PlainDatagramSocketImpl.send0(Ljava/net/DatagramPacket;)V"
                        .to_string(),
                );
            }
        }
        // JDK-8352565 backported Reference.get0() to 21.0.13 and 25.0.5. VersionSpecification
        // tracks major versions only, so whitelist the entry for 21+ while older update releases
        // in that range do not declare the native method.
        if version_major >= JAVA_21.java() {
            required_methods.push("java/lang/ref/Reference.get0()Ljava/lang/Object;".to_string());
        }
        // JDK-8361613 replaced Console.istty()Z with ttyStatus()I in newer 17/21 update releases,
        // while earlier 17/21 builds still call istty()Z.
        if version_major == JAVA_17.java() || version_major == JAVA_21.java() {
            required_methods.push("java/io/Console.istty()Z".to_string());
        }
        // JDK-8313507 renamed getTcpkeepAliveProbes0/setTcpkeepAliveProbes0 to
        // getTcpKeepAliveProbes0/setTcpKeepAliveProbes0 in newer JDK 17 update releases.
        // JDK-8306703 also replaced JVM.setMethodSamplingInterval with setMethodSamplingPeriod in
        // JDK 17.0.20+, while earlier JDK 17 releases still declare setMethodSamplingInterval.
        if version_major == JAVA_17.java() {
            required_methods
                .push("jdk/jfr/internal/JVM.setMethodSamplingInterval(JJ)V".to_string());
            // The registry inventory groups architectures by OS. Windows ARM supplies a
            // Java-level initializer for the JDK 17 system symbol lookup.
            if os == "windows" {
                required_methods.push("jdk/internal/foreign/SystemLookup.<clinit>()V".to_string());
            }
            if os == "macos" {
                required_methods
                    .push("jdk/net/MacOSXSocketOptions.getTcpkeepAliveProbes0(I)I".to_string());
                required_methods
                    .push("jdk/net/MacOSXSocketOptions.setTcpkeepAliveProbes0(II)V".to_string());
            } else if os == "linux" {
                required_methods
                    .push("jdk/net/LinuxSocketOptions.getTcpkeepAliveProbes0(I)I".to_string());
                required_methods
                    .push("jdk/net/LinuxSocketOptions.setTcpkeepAliveProbes0(II)V".to_string());
            }
        }
        // Ristretto-specific intrinsic needed to mask ACC_SUPER from class modifiers; the
        // JDK exposes this as a non-native method in Java 25+, but we still require the
        // intrinsic dispatch.
        if version_major >= JAVA_25.java() {
            required_methods.push("java/lang/Class.getModifiers()I".to_string());
            if os != "windows" {
                // NativeThreadSet needs to signal the carrier thread during blocked stdio/file
                // operations even after JDK 25 moved NativeThread.current() into Java.
                required_methods.push("sun/nio/ch/NativeThread.current()J".to_string());
            }
        }
        // Windows OpenJDK defines NativeThread in pure Java with stub tokens; Ristretto
        // intercepts these methods so NativeThreadSet can cancel blocked stdio operations.
        if os == "windows" {
            required_methods.extend([
                "sun/nio/ch/NativeThread.current()J".to_string(),
                "sun/nio/ch/NativeThread.signal(J)V".to_string(),
            ]);
            if version_major == JAVA_21.java() {
                required_methods.push("sun/nio/ch/NativeThread.currentNativeThread()J".to_string());
            }
            if version_major > JAVA_17.java() {
                required_methods.push("sun/nio/ch/NativeThread.isNativeThread(J)Z".to_string());
            }
        }
        // initSystemClassLoader is only a native method in Java 8 and earlier
        if version_major <= JAVA_8.java() {
            required_methods.push("java/lang/ref/Reference.tryHandlePending(Z)Z".to_string());
            required_methods.push(
                "java/lang/ClassLoader.initSystemClassLoader()Ljava/lang/ClassLoader;".to_string(),
            );
        }
        // Ristretto-specific LiveConnect, AppletViewer, and JNLP bridge intrinsics.
        required_methods.extend([
            "netscape/javascript/JSObject.jsCall(JLjava/lang/String;[Ljava/lang/Object;)Ljava/lang/Object;".to_string(),
            "netscape/javascript/JSObject.jsEval(JLjava/lang/String;)Ljava/lang/Object;".to_string(),
            "netscape/javascript/JSObject.jsGetMember(JLjava/lang/String;)Ljava/lang/Object;".to_string(),
            "netscape/javascript/JSObject.jsGetSlot(JI)Ljava/lang/Object;".to_string(),
            "netscape/javascript/JSObject.jsGetWindow()J".to_string(),
            "netscape/javascript/JSObject.jsRemoveMember(JLjava/lang/String;)V".to_string(),
            "netscape/javascript/JSObject.jsSetMember(JLjava/lang/String;Ljava/lang/Object;)V".to_string(),
            "netscape/javascript/JSObject.jsSetSlot(JILjava/lang/Object;)V".to_string(),
            "netscape/javascript/JSObject.jsToString(J)Ljava/lang/String;".to_string(),
            "org/ristretto/applet/RistrettoAppletBridge.showDocument(Ljava/lang/String;Ljava/lang/String;)Z".to_string(),
            "org/ristretto/applet/RistrettoAppletBridge.showStatus(Ljava/lang/String;)V".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceCreate(Ljava/lang/String;J)J".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceDelete(Ljava/lang/String;)Z".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceGetTag(Ljava/lang/String;)I".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceList(Ljava/lang/String;)[Ljava/lang/String;".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceRead(Ljava/lang/String;)[B".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceSetTag(Ljava/lang/String;I)Z".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceWrite(Ljava/lang/String;[B)Z".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.showDocument(Ljava/lang/String;)Z".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.showOpenFileDialog(Ljava/lang/String;[Ljava/lang/String;Z)[Ljava/lang/String;".to_string(),
            "org/ristretto/jnlp/RistrettoJnlpBridge.showSaveFileDialog(Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;".to_string(),
        ]);
        required_methods
    }

    /// Verify that all the intrinsic methods are registered for a given runtime targeting the
    /// specified OS / architecture.
    fn test_runtime(version: &str, os: &str, arch: &str) -> Result<()> {
        let _guard = match RUNTIME_TEST_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let intrinsic_methods = {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(get_intrinsic_methods(version, os, arch))?
        };
        let registry_methods = get_registry_methods(version, os)?;

        // Parse Java major version to conditionally include methods
        let version_major: u16 = version.split_once('.').unwrap_or_default().0.parse()?;
        let required_methods = required_methods_for_runtime(version_major, os);

        let missing_required_methods = required_methods
            .iter()
            .filter(|method| !registry_methods.contains(method))
            .cloned()
            .collect::<Vec<String>>();
        let missing_methods = intrinsic_methods
            .iter()
            .filter(|method| !registry_methods.contains(method))
            .cloned()
            .collect::<Vec<String>>();
        let extra_methods = registry_methods
            .iter()
            .filter(|method| {
                !intrinsic_methods.contains(method) && !required_methods.contains(method)
            })
            .cloned()
            .collect::<Vec<String>>();

        let mut errors = Vec::new();
        if !missing_required_methods.is_empty() {
            errors.push(format!(
                "[{os}-{arch}] Missing required methods {}:\n{}\n",
                missing_required_methods.len(),
                missing_required_methods.join("\n"),
            ));
        }
        if !missing_methods.is_empty() {
            errors.push(format!(
                "[{os}-{arch}] Missing methods {}:\n{}\n",
                missing_methods.len(),
                missing_methods.join("\n"),
            ));
        }
        if !extra_methods.is_empty() {
            errors.push(format!(
                "[{os}-{arch}] Extra methods {}:\n{}\n",
                extra_methods.len(),
                extra_methods.join("\n"),
            ));
        }
        let errors = errors.join("\n");
        assert_eq!("", errors);
        Ok(())
    }

    #[test]
    fn test_runtime_v8_linux() -> Result<()> {
        test_runtime(JAVA_8_VERSION, "linux", "x64")
    }

    #[test]
    fn test_runtime_v8_macos() -> Result<()> {
        test_runtime(JAVA_8_VERSION, "macos", "aarch64")
    }

    #[test]
    fn test_runtime_v8_windows() -> Result<()> {
        test_runtime(JAVA_8_VERSION, "windows", "x64")
    }

    #[test]
    fn test_runtime_v11_linux() -> Result<()> {
        test_runtime(JAVA_11_VERSION, "linux", "x64")
    }

    #[test]
    fn test_runtime_v11_macos() -> Result<()> {
        test_runtime(JAVA_11_VERSION, "macos", "aarch64")
    }

    #[test]
    fn test_runtime_v11_windows() -> Result<()> {
        test_runtime(JAVA_11_VERSION, "windows", "x64")
    }

    #[test]
    fn test_runtime_v17_linux() -> Result<()> {
        test_runtime(JAVA_17_VERSION, "linux", "x64")
    }

    #[test]
    fn test_runtime_v17_macos() -> Result<()> {
        test_runtime(JAVA_17_VERSION, "macos", "aarch64")
    }

    #[test]
    fn test_runtime_v17_windows() -> Result<()> {
        test_runtime(JAVA_17_VERSION, "windows", "x64")
    }

    #[test]
    fn test_runtime_v21_linux() -> Result<()> {
        test_runtime(JAVA_21_VERSION, "linux", "x64")
    }

    #[test]
    fn test_runtime_v21_macos() -> Result<()> {
        test_runtime(JAVA_21_VERSION, "macos", "aarch64")
    }

    #[test]
    fn test_runtime_v21_windows() -> Result<()> {
        test_runtime(JAVA_21_VERSION, "windows", "x64")
    }

    #[test]
    fn test_runtime_v25_linux() -> Result<()> {
        test_runtime(JAVA_25_VERSION, "linux", "x64")
    }

    #[test]
    fn test_runtime_v25_macos() -> Result<()> {
        test_runtime(JAVA_25_VERSION, "macos", "aarch64")
    }

    #[test]
    fn test_runtime_v25_windows() -> Result<()> {
        test_runtime(JAVA_25_VERSION, "windows", "x64")
    }
}
