use super::Thread;
use crate::Error::{InternalError, UnsupportedClassFileVersion};
use crate::JavaError::UnsupportedClassVersionError;
use crate::Result;
use crate::java_object::JavaObject;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{FieldAccessFlags, FieldType, JAVA_PREVIEW_MINOR_VERSION, JavaStr};
use ristretto_classloader::{Class, ClassLoaderType, GcObject, Value};
use ristretto_macros::async_method;
use ristretto_types::{Assignable, PrivilegedFrameGuard, VM as _};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::debug;

/// VM-scoped cache of opened `java.util.jar.JarFile` instances (opened with `verify = true`)
/// keyed by canonical JAR path.
struct SignedJarCache {
    files: tokio::sync::Mutex<ahash::AHashMap<String, Value>>,
}

impl SignedJarCache {
    fn for_vm(vm: &crate::VM) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(|| Self {
            files: tokio::sync::Mutex::new(ahash::AHashMap::new()),
        })
    }
}

/// Remove an in-progress signed JAR verification key when verification exits.
struct SignedJarVerifyGuard<'a> {
    set: &'a Mutex<HashSet<usize>>,
    key: Option<usize>,
}

impl Drop for SignedJarVerifyGuard<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take()
            && let Ok(mut guard) = self.set.lock()
        {
            guard.remove(&key);
        }
    }
}

/// Remove an in-progress package access check key when `checkPackageAccess` exits.
struct PackageAccessGuard<'a> {
    set: &'a Mutex<HashSet<String>>,
    package: Option<String>,
}

impl Drop for PackageAccessGuard<'_> {
    fn drop(&mut self) {
        if let Some(pkg) = self.package.take()
            && let Ok(mut guard) = self.set.lock()
        {
            guard.remove(&pkg);
        }
    }
}

/// Extract the dot-separated package name from an internal class or array descriptor name.
/// Returns `None` for primitives, primitive arrays, or classes in the unnamed/default package.
fn package_name_for_security_check(name: &JavaStr) -> Option<String> {
    let raw = name.to_str_lossy();
    let mut s = raw.as_ref();
    while let Some(stripped) = s.strip_prefix('[') {
        s = stripped;
    }
    if s.len() == 1 {
        // Primitive array component (e.g. `[I`, `[B`).
        return None;
    }
    if let Some(inner) = s.strip_prefix('L').and_then(|v| v.strip_suffix(';')) {
        s = inner;
    }
    let normalized = s.replace('.', "/");
    let (pkg, _) = normalized.rsplit_once('/')?;
    if pkg.is_empty() {
        return None;
    }
    Some(pkg.replace('/', "."))
}

/// A cancelled initializer cannot leave other logical threads waiting forever,
/// or allow its partial side effects to replay on a later initialization attempt.
struct ClassInitializationGuard<'a> {
    class: &'a Class,
    thread_id: u64,
}

impl Drop for ClassInitializationGuard<'_> {
    fn drop(&mut self) {
        if matches!(self.class.initialization_state(),
            Ok(ristretto_classloader::InitializationState::BeingInitialized { thread_id })
                if thread_id == self.thread_id)
        {
            let _ = self
                .class
                .fail_initialization("Class initialization cancelled".to_owned());
        }
    }
}

/// Remove an in-progress Java class lookup even when loading fails or panics.
struct ClassLoadingGuard<'a> {
    loading: &'a Mutex<HashSet<(ristretto_gc::ObjectId, String)>>,
    name: Option<(ristretto_gc::ObjectId, String)>,
}

impl Drop for ClassLoadingGuard<'_> {
    fn drop(&mut self) {
        if let Some(name) = self.name.take()
            && let Ok(mut set) = self.loading.lock()
        {
            set.remove(&name);
        }
    }
}

impl Thread {
    /// Get a class and ensure it is initialized.
    ///
    /// This implements the class initialization procedure as specified in
    /// [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2):
    ///
    /// 1. If the class is already initialized, return immediately
    /// 2. If the class is in an erroneous state, throw `NoClassDefFoundError`
    /// 3. If the class is being initialized by the current thread, return (recursive initialization)
    /// 4. If the class is being initialized by another thread, wait and recheck
    /// 5. Mark the class as being initialized by the current thread
    /// 6. Initialize the direct superclass first (recursive)
    /// 7. Execute `<clinit>` for this class
    /// 8. If `<clinit>` throws, mark as Erroneous and throw `ExceptionInInitializerError`
    /// 9. Mark the class as Initialized
    ///
    /// Note: This implementation does NOT initialize interfaces as part of class initialization
    /// unless explicitly triggered per
    /// [JLS §12.4.1](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.1).
    ///
    /// # References
    ///
    /// - [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5)
    /// - [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2)
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or initialized
    #[async_method]
    pub async fn class<S: AsRef<str> + Send>(&self, class_name: S) -> Result<Arc<Class>> {
        let class_name = class_name.as_ref();
        let java_str = JavaStr::cow_from_str(class_name);
        self.class_java_str(&java_str).await
    }

    /// Load, link, and initialize a class from a `JavaStr` reference.
    ///
    /// This is the primary class loading entry point. It accepts `&JavaStr` directly
    /// (e.g., from the constant pool) and pushes it through the entire loading chain,
    /// avoiding unnecessary string conversions.
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or initialized
    #[async_method]
    pub async fn class_java_str(&self, class_name: &JavaStr) -> Result<Arc<Class>> {
        // Load the class; the class tracks its own initialization state
        let class = self.load_and_link_class(class_name).await?;

        // Perform lazy, recursive initialization
        self.initialize_class(&class).await?;

        Ok(class)
    }

    /// Load and link a class without initializing it.
    ///
    /// This loads the class and resolves its superclass and interfaces (linking), but does not
    /// trigger initialization.
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or linked
    #[async_method]
    pub(crate) async fn load_and_link_class(&self, class_name: &JavaStr) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let class = {
            let class_loader = vm.read_class_loader().await;
            match self
                .load_class_with_instrumentation(&class_loader, class_name)
                .await
            {
                Ok(class) => class,
                Err(crate::Error::ClassLoaderError(
                    ristretto_classloader::Error::ClassNotFound(_),
                )) => {
                    // Per JVM spec §5.3, when a class D references class C, the JVM must
                    // use D's defining classloader to load C.  If D was loaded by a
                    // user-defined (Java) classloader, the JVM invokes loadClass() on it.
                    match self.load_class_via_java_classloader(None, class_name).await {
                        Ok(c) => c,
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        };

        self.link_class(class).await
    }

    /// Load a symbolic reference through the referring class's defining loader.
    #[async_method]
    pub(crate) async fn load_referenced_class(
        &self,
        caller: &Arc<Class>,
        name: &JavaStr,
    ) -> Result<Arc<Class>> {
        if caller.java_name() == name {
            return self.link_class(caller.clone()).await;
        }
        // Self-array references (including arrays of a weak hidden class, which cannot be found
        // by symbolic name lookup in the defining loader) synthesize directly from `caller`.
        if name.as_bytes().starts_with(b"[") {
            let name_str = name.to_str_lossy();
            let trimmed = name_str.trim_start_matches('[');
            let dimensions = name_str.len() - trimmed.len();
            if dimensions > 0
                && let Some(inner) = trimmed.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
                && inner == caller.name()
            {
                let loader = if let Some(loader) = caller.class_loader()? {
                    loader
                } else {
                    self.vm()?.root_class_loader().clone()
                };
                let array = loader.array_class(caller, dimensions).await?;
                return self.link_class(array).await;
            }
        }
        // Primitive mirrors are VM-defined and never go through Java loadClass.
        if matches!(
            name.as_bytes(),
            b"boolean"
                | b"byte"
                | b"char"
                | b"double"
                | b"float"
                | b"int"
                | b"long"
                | b"short"
                | b"void"
        ) {
            return self.load_and_link_class(name).await;
        }
        if let Some(loader) = caller.class_loader()? {
            // A custom loader may delegate outside its parent chain or reject a
            // parent definition. Honor its initiating cache and Java policy first.
            if loader.loader_type().is_none()
                && let Some(java_loader) = loader.object().await
            {
                let class = self
                    .load_class_via_java_classloader(Some(java_loader), name)
                    .await?;
                return self.link_class(class).await;
            }
            // Enforce `SecurityManager.checkPackageAccess` for VM-backed non-bootstrap loaders
            // (matching HotSpot's `SystemDictionary` + `AppClassLoader.loadClass`) when a
            // SecurityManager is installed. If the target class is already defined in this loader
            // with the same code source (identical `ProtectionDomain`), skip redundant checks just
            // as HotSpot's `validate_protection_domain` does.
            if loader.loader_type() == Some(ClassLoaderType::System) || loader.name() == "jar" {
                let same_loader_same_pd = if self.active_security_manager().await.is_none() {
                    true
                } else if let Some(existing) = loader.find_loaded_local(name).await {
                    let caller_cs = caller.class_file().code_source_url.as_deref();
                    let existing_cs = existing.class_file().code_source_url.as_deref();
                    if caller_cs.is_some() && caller_cs == existing_cs {
                        true
                    } else if let Some(Value::Object(Some(existing_pd))) =
                        existing.protection_domain()?
                    {
                        let caller_pd =
                            ristretto_types::build_protection_domain_for_class(self, caller, None)
                                .await?;
                        matches!(&caller_pd, Value::Object(Some(c_pd)) if c_pd.ptr_eq(&existing_pd))
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !same_loader_same_pd {
                    self.check_vm_package_access(caller, name).await?;
                }
            }
            let class = match self.load_class_with_instrumentation(&loader, name).await {
                Ok(class) => class,
                Err(crate::Error::ClassLoaderError(
                    ristretto_classloader::Error::ClassNotFound(_),
                )) => {
                    // Java-defined loaders register definitions through the existing native
                    // defineClass bridge. Preserve that fallback after the defining loader.
                    self.load_class_via_java_classloader(loader.object().await, name)
                        .await?
                }
                Err(error) => return Err(error),
            };
            return self.link_class(class).await;
        }
        self.load_and_link_class(name).await
    }

    /// Returns the currently installed `java.lang.SecurityManager` (if any) without invoking
    /// Java methods.
    pub(crate) async fn active_security_manager(&self) -> Option<Value> {
        let vm = self.vm().ok()?;
        let system_class = if let Some(cached) = vm.cached_system_class() {
            cached.clone()
        } else {
            let root = vm.root_class_loader();
            let system_name = JavaStr::try_from_str("java/lang/System").ok()?;
            let loaded = root.find_loaded(system_name).await?;
            vm.cache_system_class(loaded.clone());
            loaded
        };
        let sm = system_class.static_value("security").ok()?;
        (!sm.is_null()).then_some(sm)
    }

    /// Enforce `SecurityManager.checkPackageAccess(pkg)` when a non-bootstrap VM-backed class
    /// loader resolves a symbolic class reference, matching `AppClassLoader.loadClass`.
    async fn check_vm_package_access(&self, caller: &Arc<Class>, name: &JavaStr) -> Result<()> {
        let Some(sm) = self.active_security_manager().await else {
            return Ok(());
        };
        // Avoid self-checking when the custom SecurityManager implementation itself resolves
        // classes while performing a security check.
        if let Ok(sm_obj) = sm.as_object_ref()
            && Arc::ptr_eq(caller, sm_obj.class())
        {
            return Ok(());
        }
        let Some(pkg) = package_name_for_security_check(name) else {
            return Ok(());
        };
        let _guard = {
            let Ok(mut set) = self.checking_package_access.lock() else {
                return Ok(());
            };
            if set.contains(&pkg) || set.len() >= 4 {
                return Ok(());
            }
            set.insert(pkg.clone());
            PackageAccessGuard {
                set: &self.checking_package_access,
                package: Some(pkg.clone()),
            }
        };
        let pkg_val = pkg.to_object(self).await?;
        let _ = self
            .invoke(
                "java.lang.SecurityManager",
                "checkPackageAccess(Ljava/lang/String;)V",
                &[sm, pkg_val],
            )
            .await?;
        Ok(())
    }

    /// Eagerly verify a class entry loaded from a signed JAR on `-cp` or `-jar` via JDK's
    /// `java.util.jar.JarFile` (`verify = true`), throwing `SecurityException` on tampered
    /// entries and populating `CodeSource` signers and `Class.getSigners()` on valid entries.
    async fn verify_signed_jar_if_needed(&self, class: &Arc<Class>) -> Result<()> {
        if class.is_signed_jar_verified() {
            return Ok(());
        }
        if class.is_array() || class.is_primitive() || class.is_hidden() {
            class.set_signed_jar_verified();
            return Ok(());
        }
        let Some(url_str) = class.class_file().code_source_url.as_deref() else {
            class.set_signed_jar_verified();
            return Ok(());
        };
        if url_str.ends_with('/') {
            class.set_signed_jar_verified();
            return Ok(());
        }
        if class.protection_domain()?.is_some() {
            class.set_signed_jar_verified();
            return Ok(());
        }
        let Some(loader) = class.class_loader()? else {
            class.set_signed_jar_verified();
            return Ok(());
        };
        if loader.loader_type() == Some(ClassLoaderType::Bootstrap) {
            class.set_signed_jar_verified();
            return Ok(());
        }
        let Some(jar_path) = loader.signed_jar_path_for_code_source(url_str).await else {
            class.set_signed_jar_verified();
            return Ok(());
        };

        let class_key = Arc::as_ptr(class) as usize;
        let _verify_guard = {
            let Ok(mut set) = self.signed_jar_verifying.lock() else {
                return Ok(());
            };
            if !set.insert(class_key) {
                return Ok(());
            }
            SignedJarVerifyGuard {
                set: &self.signed_jar_verifying,
                key: Some(class_key),
            }
        };

        self.verify_signed_jar_entry(class, &jar_path).await?;
        class.set_signed_jar_verified();
        Ok(())
    }

    async fn verify_signed_jar_entry(&self, class: &Arc<Class>, jar_path: &Path) -> Result<()> {
        let vm = self.vm()?;
        let _privileged = PrivilegedFrameGuard::enter(self, None, None);

        let canonical = jar_path
            .canonicalize()
            .unwrap_or_else(|_| jar_path.to_path_buf());
        let jar_key = strip_windows_verbatim_prefix(&canonical.to_string_lossy());
        let cache = SignedJarCache::for_vm(&vm)?;

        let jar_file = {
            let existing = cache.files.lock().await.get(&jar_key).cloned();
            if let Some(jf) = existing {
                jf
            } else {
                let jar_path_val = jar_key.to_object(self).await?;
                let jf = self
                    .object(
                        "java/util/jar/JarFile",
                        "Ljava/lang/String;Z",
                        &[jar_path_val, Value::from(true)],
                    )
                    .await?;
                let mut guard = cache.files.lock().await;
                guard.entry(jar_key).or_insert_with(|| jf.clone()).clone()
            }
        };

        let entry_name_str = format!("{}.class", class.name());
        let entry_name = entry_name_str.to_object(self).await?;
        let jar_entry = self
            .try_invoke(
                "java.util.jar.JarFile",
                "getJarEntry(Ljava/lang/String;)Ljava/util/jar/JarEntry;",
                &[jar_file.clone(), entry_name],
            )
            .await?;
        if jar_entry.is_null() {
            return Ok(());
        }

        let input_stream = self
            .try_invoke(
                "java.util.jar.JarFile",
                "getInputStream(Ljava/util/zip/ZipEntry;)Ljava/io/InputStream;",
                &[jar_file, jar_entry.clone()],
            )
            .await?;
        if !input_stream.is_null() {
            let buffer = Value::Object(Some(GcObject::try_from_primitive_slice(
                vm.garbage_collector(),
                ristretto_gc::TYPE_ID_BYTE_ARRAY,
                &vec![0i8; 8192],
            )?));
            let mut drain_result = Ok(());
            loop {
                match self
                    .try_invoke(
                        "java.io.InputStream",
                        "read([B)I",
                        &[input_stream.clone(), buffer.clone()],
                    )
                    .await
                {
                    Ok(Value::Int(n)) if n < 0 => break,
                    Ok(_) => {}
                    Err(err) => {
                        drain_result = Err(err);
                        break;
                    }
                }
            }
            let _ = self
                .invoke("java.io.InputStream", "close()V", &[input_stream])
                .await;
            drain_result?;
        }

        let code_signers = self
            .try_invoke(
                "java.util.jar.JarEntry",
                "getCodeSigners()[Ljava/security/CodeSigner;",
                std::slice::from_ref(&jar_entry),
            )
            .await?;
        let certs = self
            .try_invoke(
                "java.util.jar.JarEntry",
                "getCertificates()[Ljava/security/cert/Certificate;",
                &[jar_entry],
            )
            .await?;
        if !certs.is_null() {
            class.set_signers(Some(certs))?;
        }
        let signers_opt = (!code_signers.is_null()).then_some(code_signers);
        ristretto_types::build_protection_domain_for_class(self, class, signers_opt).await?;
        Ok(())
    }

    /// Invoke `ClassLoader.checkPackageAccess(Class, ProtectionDomain)` for a class's resolved
    /// supertypes when a `SecurityManager` is installed, matching `HotSpot`'s
    /// `SystemDictionary::validate_protection_domain`.
    async fn check_supertype_package_access(&self, class: &Arc<Class>) -> Result<()> {
        if class.is_array() || class.is_primitive() || class.is_hidden() {
            return Ok(());
        }
        let Some(loader) = class.class_loader()? else {
            return Ok(());
        };
        if loader.loader_type() == Some(ClassLoaderType::Bootstrap) {
            return Ok(());
        }
        if self.active_security_manager().await.is_none() {
            return Ok(());
        }
        let pd = ristretto_types::build_protection_domain_for_class(self, class, None).await?;
        if pd.is_null() {
            return Ok(());
        }
        let loader_obj = loader.to_object(self).await?;
        if loader_obj.is_null() {
            return Ok(());
        }
        let cl_class = self.class("java.lang.ClassLoader").await?;
        let Some(check_method) = cl_class.method(
            "checkPackageAccess",
            "(Ljava/lang/Class;Ljava/security/ProtectionDomain;)V",
        ) else {
            return Ok(());
        };
        let mut supertypes = Vec::new();
        if let Some(parent) = class.parent()? {
            supertypes.push(parent);
        }
        supertypes.extend(class.interfaces()?);
        for supertype in supertypes {
            let same_loader = match supertype.class_loader()? {
                Some(super_loader) => Arc::ptr_eq(&loader, &super_loader),
                None => false,
            };
            if same_loader || supertype.name() == "java/lang/Object" {
                continue;
            }
            if package_name_for_security_check(supertype.java_name()).is_none() {
                continue;
            }
            let super_mirror = supertype.to_object(self).await?;
            let _ = self
                .execute(
                    &cl_class,
                    &check_method,
                    &[loader_obj.clone(), super_mirror, pd.clone()],
                )
                .await?;
        }
        Ok(())
    }

    /// Synthesize and link an array from its resolved component without initialization.
    pub(crate) async fn array_class(
        &self,
        component: &Arc<Class>,
        dimensions: usize,
    ) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let loader = vm.read_class_loader().await;
        let class = loader.array_class(component, dimensions).await?;
        self.link_class(class).await
    }

    /// Resolve and link an array's component without losing its defining loader.
    pub(crate) async fn array_component_class(&self, array: &Arc<Class>) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let loader = vm.read_class_loader().await;
        let component = loader
            .array_component_class(array)
            .await?
            .ok_or_else(|| InternalError([array.name(), " is not an array"].concat()))?;
        self.link_class(component).await
    }

    #[expect(clippy::too_many_lines)]
    #[async_method]
    pub(super) async fn link_class(&self, class: Arc<Class>) -> Result<Arc<Class>> {
        if class.is_linked() {
            return Ok(class);
        }
        let vm = self.vm()?;
        let class_name = class.name();
        // Check class version and preview compatibility
        let cf_major = class.class_file().version.major();
        let cf_minor = class.class_file().version.minor();
        let vm_major = vm.java_class_file_version().major();
        if cf_major > vm_major {
            return Err(UnsupportedClassFileVersion(cf_major));
        }
        if cf_minor == JAVA_PREVIEW_MINOR_VERSION
            && (!vm.preview_features() || cf_major != vm_major)
        {
            return Err(UnsupportedClassVersionError(format!(
                "preview class file version {cf_major}.{cf_minor} is not supported"
            ))
            .into());
        }

        self.verify_signed_jar_if_needed(&class).await?;
        let link_start = ristretto_types::metrics::monotonic_now();

        let derivation_guard = if class.is_array() || class.is_primitive() {
            None
        } else {
            let loader_id = class
                .class_loader()?
                .as_ref()
                .map_or(0, |loader| Arc::as_ptr(loader) as usize);
            let registry = vm.cached_class_registry()?;
            Some(registry.begin_derivation(self.logical_thread_id(), loader_id, class_name)?)
        };

        let mut supertypes_already_linked = true;
        if class.is_array() {
            // The VM synthesizes array hierarchies. Their supertypes always come from the
            // bootstrap loader, regardless of the component's defining loader or its policy.
            let (parent, interfaces) = if let Some((p, ifaces)) = vm.cached_array_supertypes() {
                (Arc::clone(p), ifaces.clone())
            } else {
                let bootstrap = vm.root_class_loader().bootstrap().await?;
                let parent = bootstrap
                    .load(JavaStr::try_from_str("java/lang/Object")?)
                    .await?;
                let parent = self.link_class(parent).await?;
                let mut interfaces = Vec::with_capacity(2);
                for name in ["java/lang/Cloneable", "java/io/Serializable"] {
                    let iface = bootstrap.load(JavaStr::try_from_str(name)?).await?;
                    interfaces.push(self.link_class(iface).await?);
                }
                vm.cache_array_supertypes(Arc::clone(&parent), interfaces.clone());
                (parent, interfaces)
            };
            class.set_parent(Some(parent))?;
            class.set_interfaces(interfaces)?;
        }

        // Link: resolve interfaces and recursively link them
        if !class.class_file().interfaces.is_empty() {
            if class.has_interfaces_fast() {
                supertypes_already_linked = false;
            } else {
                let interface_indices: Vec<u16> = class.class_file().interfaces.clone();
                let mut interfaces = Vec::with_capacity(interface_indices.len());
                for interface_index in interface_indices {
                    let interface_name = class.constant_pool().try_get_class(interface_index)?;
                    if interface_name == class.java_name() {
                        return Err(
                            crate::JavaError::ClassCircularityError(class_name.to_owned()).into(),
                        );
                    }
                    let interface_class =
                        self.load_referenced_class(&class, interface_name).await?;
                    interfaces.push(interface_class);
                }
                class.set_interfaces(interfaces)?;
            }
        }

        // Link: resolve superclass and recursively link the entire superclass chain
        if class.name() != "java/lang/Object" && !class.is_array() {
            if class.parent()?.is_none() {
                let super_class_index = class.class_file().super_class;
                let super_class_name = if super_class_index == 0 {
                    JavaStr::try_from_str("java/lang/Object")?
                } else {
                    class.constant_pool().try_get_class(super_class_index)?
                };
                if super_class_name == class.java_name() {
                    return Err(
                        crate::JavaError::ClassCircularityError(class_name.to_owned()).into(),
                    );
                }
                let super_class = self.load_referenced_class(&class, super_class_name).await?;
                class.set_parent(Some(super_class))?;
            } else {
                supertypes_already_linked = false;
            }
        }

        // Native definition paths can install links before the interpreter sees the class.
        if !supertypes_already_linked {
            if let Some(parent) = class.parent()?
                && !parent.is_linked()
            {
                self.link_class(parent).await?;
            }
            for interface in class.interfaces()? {
                if !interface.is_linked() {
                    self.link_class(interface).await?;
                }
            }
        }

        class.validate_hierarchy()?;
        vm.method_registry().validate_class(&class)?;
        drop(derivation_guard);
        self.check_supertype_package_access(&class).await?;
        class.enforce_overriding_loading_constraints()?;
        class.finalize_field_layout()?;
        if class.name().starts_with("jdk/incubator/vector/")
            || class.name().starts_with("jdk/internal/vm/vector/")
        {
            vm.mark_vector_type_ids_dirty();
        }
        if class.is_unloadable() {
            vm.cached_class_registry()?
                .register_unloadable_class(class.clone());
        }
        if let Some(compiler) = vm.compiler()
            && compiler.on_class_linked(&class)
        {
            vm.garbage_collector().execute_fence_handshake();
        }
        if class.declares_finalizer() {
            let mut ancestor = class.parent()?;
            while let Some(super_cls) = ancestor {
                super_cls.mark_finalizable_subclass();
                ancestor = super_cls.parent()?;
            }
            if let Some(compiler) = vm.compiler() {
                compiler.on_finalizable_class_linked(&class);
            }
        }
        let elapsed_ns = link_start.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        if !vm.try_charge_metaspace_fast(&class, elapsed_ns) {
            vm.charge_metaspace_for_class(&class, elapsed_ns).await?;
        }
        if !self.debug_exempt
            && vm.jvmti_manager().has_class_events()
            && !class.is_array()
            && !class.is_primitive()
        {
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::ClassLoad {
                    thread_id: self.id,
                    class: class.clone(),
                });
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::ClassPrepare {
                    thread_id: self.id,
                    class: class.clone(),
                });
            drop(vm);
            self.service_debug_suspend_simple().await?;
        }
        Ok(class)
    }

    /// Attempt to load a class by invoking `ClassLoader.loadClass()` on the Java classloader
    /// associated with a class on the current call stack.
    ///
    /// Per [JVMS §5.3](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.3),
    /// when class D references class C, the JVM uses D's defining classloader to load C.  If D
    /// was loaded by a user-defined classloader, the JVM must invoke that classloader's
    /// `loadClass()` method so the classloader can locate, define, and register the class.
    ///
    /// Uses the given loader, or searches the call stack for a Java loader when no referring
    /// class was supplied. The returned mirror identifies the definition, including its loader;
    /// resolving its name again through the VM's application loader would lose that identity.
    async fn load_class_via_java_classloader(
        &self,
        java_loader: Option<Value>,
        class_name: &JavaStr,
    ) -> Result<Arc<Class>> {
        let class_name_str = class_name.to_rust_string();

        // Walk the call stack to find a Java classloader from the referencing class.
        // We must drop the frames lock before invoking any Java methods to avoid
        // deadlocks (execute() modifies frames).
        let java_classloader = java_loader.or_else(|| {
            let frames = self.stack.read().frames_materialized(&self.thread);
            let mut found = None;
            for frame in frames.iter().rev() {
                let class = frame.class();
                if let Ok(Some(mirror)) = class.object()
                    && let Ok(obj) = mirror.as_object_ref()
                    && let Ok(cl) = obj.value("classLoader")
                    && !cl.is_null()
                {
                    found = Some(cl);
                    break;
                }
            }
            found
        });

        let Some(java_classloader) = java_classloader else {
            return Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into());
        };
        if java_classloader.is_null() {
            return Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into());
        }

        let vm = self.vm()?;
        let registry = ristretto_types::ClassRegistry::for_vm(&*vm)?;
        let dot_name = class_name_str.replace('/', ".");
        if let Some(class) = registry.initiated_class(&java_classloader, &dot_name) {
            return ristretto_intrinsics::java::lang::class::get_class_no_init(self, &class).await;
        }
        let loader = ristretto_types::ClassRegistry::loader(self, &java_classloader).await?;
        if let Some(class) = loader.find_loaded_local(class_name).await {
            return Ok(class);
        }

        // Java loaders resolve component classes, never array descriptors. Resolve
        // the component without initializing it, then synthesize the array from
        // that definition, which may belong to a sibling of the initiating loader.
        if class_name_str.starts_with('[') {
            let Some(component) = class_name_str
                .trim_start_matches('[')
                .strip_prefix('L')
                .and_then(|name| name.strip_suffix(';'))
            else {
                // Primitive arrays are synthesized by the VM, not Java loaders.
                return Ok(loader.load(class_name).await?);
            };
            let component = JavaStr::cow_from_str(component);
            let component =
                Box::pin(self.load_class_via_java_classloader(Some(java_classloader), &component))
                    .await?;
            let component = self.link_class(component).await?;
            let dimensions = class_name_str.len() - class_name_str.trim_start_matches('[').len();
            return Ok(loader.array_class(&component, dimensions).await?);
        }

        let loader_id = match &java_classloader {
            Value::Object(Some(reference)) => reference.identity(),
            _ => return Err(InternalError("invalid Java class loader".to_string())),
        };
        let loading_key = (loader_id, class_name_str.clone());
        // Re-entrance guard: if this class is already being loaded via a Java
        // classloader on this thread, bail out to prevent infinite recursion
        // (e.g. loadClass -> findLoadedClass -> load_and_link -> loadClass …).
        {
            let mut loading = self
                .java_cl_loading
                .lock()
                .map_err(|e| InternalError(e.to_string()))?;
            if !loading.insert(loading_key.clone()) {
                return Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into());
            }
        }

        let mut load_guard = ClassLoadingGuard {
            loading: &self.java_cl_loading,
            name: Some(loading_key.clone()),
        };

        let load_result = async {
            let name_value: Value = dot_name.to_object(self).await?;
            self.invoke(
                "java/lang/ClassLoader",
                "loadClass(Ljava/lang/String;)Ljava/lang/Class;",
                &[java_classloader.clone(), name_value],
            )
            .await
        }
        .await;

        // Explicitly remove the guard before proceeding; disarm the drop.
        load_guard.name.take();
        if let Ok(mut set) = self.java_cl_loading.lock() {
            set.remove(&loading_key);
        }

        let result = load_result?;
        if let Some(value) = &result
            && !value.is_null()
        {
            let class =
                ristretto_intrinsics::java::lang::class::get_class_no_init(self, value).await?;
            loader.record_initiated(&class)?;
            registry.register_initiated_class(
                vm.garbage_collector(),
                &java_classloader,
                &dot_name,
                value,
            );
            return Ok(class);
        }

        Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into())
    }

    /// Initialize a class following
    /// [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2)
    /// state machine.
    ///
    /// # Static Field Initialization (JLS §12.4, JVMS §5.5)
    ///
    /// This implements the class initialization procedure where static fields are initialized:
    ///
    /// ## Initialization Order
    ///
    /// 1. **Superclass first**: The direct superclass is initialized before this class
    /// 2. **`<clinit>` execution**: Static field initializers and static blocks execute in textual order
    ///
    /// ## Compile-Time Constants (JLS §15.28)
    ///
    /// Fields with `ConstantValue` attribute (e.g., `static final int X = 42`) are initialized
    /// during the **preparation phase** (class loading), NOT here. Accessing such constants
    /// does NOT trigger class initialization.
    ///
    /// ## Key Behaviors
    ///
    /// - Uses lazy, recursive initialization
    /// - Handles circularity detection (same thread re-enters = OK, different thread = wait)
    /// - Initializes superclass before the class itself
    /// - Does NOT eagerly initialize interfaces per [JLS §12.4.1](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.1)
    /// - Caches initialization errors permanently
    ///
    /// ## Failure Semantics
    ///
    /// If `<clinit>` throws an exception:
    /// - Static fields may be **partially initialized** (no rollback occurs)
    /// - Class is marked as **Erroneous** (Failed state)
    /// - All future accesses throw `NoClassDefFoundError`
    ///
    /// ## Instance Fields NOT Affected
    ///
    /// Instance fields are NOT initialized here. They are:
    /// - Zeroed during object allocation (`Object::new`)
    /// - Initialized by constructor (`<init>`) during object construction
    ///
    /// # Errors
    ///
    /// if the class initialization fails
    #[async_method]
    pub(crate) async fn initialize_class(&self, class: &Arc<Class>) -> Result<()> {
        if class.is_initialized()? {
            return Ok(());
        }
        if !class.is_linked() {
            self.link_class(class.clone()).await?;
        }
        {
            let vm = self.vm()?;
            if !class.is_unloadable() {
                vm.garbage_collector().register_heap_owner(class);
            }
            // JVMS §5.4 / §5.5: verify bytecode before initialization rather than eagerly during
            // passive class loading (e.g. reflection signature resolution or `Class.forName(..., false)`).
            self.verify_class_if_needed(&vm, class).await?;
        }
        // Enforce canonical prerequisite initialization ordering for lazy bootstrap classes so
        // cyclic `<clinit>` chains match HotSpot's eager-bootstrap order and cannot AB-BA deadlock:
        // - `MethodHandleAccessorFactory` (JDK 21+) requires `MethodHandleNatives`
        //   (`VM.setJavaLangInvokeInited()`)
        // - `PrimitiveClassDescImpl` (JDK 25+) requires `ConstantDescs`
        let prerequisite = match class.name() {
            "jdk/internal/reflect/MethodHandleAccessorFactory" => {
                Some("java/lang/invoke/MethodHandleNatives")
            }
            "jdk/internal/constant/PrimitiveClassDescImpl" => {
                Some("java/lang/constant/ConstantDescs")
            }
            _ => None,
        };
        if let Some(prereq_name) = prerequisite {
            let prereq_java = JavaStr::cow_from_str(prereq_name);
            let prereq = Box::pin(self.load_and_link_class(&prereq_java)).await?;
            let current_tid = self.logical_thread_id();
            let needs_prereq = match prereq.initialization_state()? {
                ristretto_classloader::InitializationState::NotInitialized => true,
                ristretto_classloader::InitializationState::BeingInitialized { thread_id } => {
                    thread_id != current_tid
                }
                _ => false,
            };
            if needs_prereq {
                Box::pin(self.initialize_class(&prereq)).await?;
                if class.is_initialized()? {
                    return Ok(());
                }
            }
        }
        if !self.claim_class_initialization(class).await? {
            return Ok(());
        }
        let _claim = ClassInitializationGuard {
            class,
            thread_id: self.logical_thread_id(),
        };
        let init_start = ristretto_types::metrics::monotonic_now();
        let result = self.initialize_class_contents(class).await;
        if let Err(error) = &result
            && matches!(
                class.initialization_state()?,
                ristretto_classloader::InitializationState::BeingInitialized { .. }
            )
        {
            class.fail_initialization(error.to_string())?;
        } else if result.is_ok()
            && let Ok(vm) = self.vm()
        {
            if class.name() == "jdk/internal/vm/vector/VectorSupport" {
                vm.mark_vector_type_ids_dirty();
            }
            let elapsed_ns = init_start.map_or(0, |s| {
                u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
            });
            ristretto_types::VM::metrics(&*vm).record_class_initialized(elapsed_ns);
        }
        result
    }

    /// Waits for another initializer or claims initialization for this thread.
    async fn claim_class_initialization(&self, class: &Arc<Class>) -> Result<bool> {
        use crate::JavaError::NoClassDefFoundError;
        use ristretto_classloader::InitializationAction;

        loop {
            let action = class.begin_initialization(self.logical_thread_id())?;

            // Steps 1 and 3: Already initialized or being initialized by this thread.
            if matches!(
                action,
                InitializationAction::AlreadyInitialized
                    | InitializationAction::AlreadyInitializing
            ) {
                return Ok(false);
            }
            // Step 2: Previously failed, throw NoClassDefFoundError.
            if let InitializationAction::Failed { error } = action {
                return Err(NoClassDefFoundError(error).into());
            }
            if matches!(action, InitializationAction::ShouldInitialize) {
                break;
            }

            // Step 4: Another thread is initializing, wait and recheck. The timeout
            // handles notifications sent before we started waiting.
            let _ =
                tokio::time::timeout(Duration::from_millis(10), class.wait_for_initialization())
                    .await;
        }
        Ok(true)
    }

    /// Collects superinterfaces that declare at least one non-abstract, non-static method,
    /// in JVMS §5.5 step 7 recursive depth-first, left-to-right order.
    fn collect_default_superinterfaces(
        class: &Arc<Class>,
        visited: &mut ahash::AHashSet<usize>,
        result: &mut Vec<Arc<Class>>,
    ) -> Result<()> {
        if !class.has_interfaces_fast() {
            return Ok(());
        }
        for interface in class.interfaces()? {
            let ptr = Arc::as_ptr(&interface) as usize;
            if !visited.insert(ptr) {
                continue;
            }
            Self::collect_default_superinterfaces(&interface, visited, result)?;
            if interface.has_default_methods() {
                result.push(interface);
            }
        }
        Ok(())
    }

    /// Initializes the superclass, default-method superinterfaces, and static fields after
    /// claiming initialization.
    async fn initialize_class_contents(&self, class: &Arc<Class>) -> Result<()> {
        // Step 7: If C is a class rather than an interface, initialize its superclass first,
        // then any superinterfaces that declare at least one non-abstract, non-static method.
        if !class.is_interface() {
            if let Some(superclass) = class.parent()?
                && let Err(error) = self.initialize_class(&superclass).await
            {
                class.fail_initialization(error.to_string())?;
                return Err(error);
            }

            if class.has_interfaces_fast() {
                let mut visited = ahash::AHashSet::new();
                let mut default_interfaces = Vec::new();
                if let Err(error) = Self::collect_default_superinterfaces(
                    class,
                    &mut visited,
                    &mut default_interfaces,
                ) {
                    class.fail_initialization(error.to_string())?;
                    return Err(error);
                }
                for interface in default_interfaces {
                    if let Err(error) = self.initialize_class(&interface).await {
                        class.fail_initialization(error.to_string())?;
                        return Err(error);
                    }
                }
            }
        }

        // Prepare String constants before executing <clinit>.
        if let Err(error) = self.initialize_string_constants(class).await {
            class.fail_initialization(error.to_string())?;
            return Err(error);
        }

        // Auto-register concrete jdk.jfr.Event subclasses before <clinit> runs (matching
        // HotSpot's <clinit> prologue injection of FlightRecorder.register) so static
        // initializers can call EventType.getEventType(MyEvent.class) during initialization.
        if ristretto_classloader::jfr::should_auto_register_event_class(class)
            && let Ok(vm) = self.vm()
        {
            if vm.java_class_file_version().major() <= ristretto_classfile::JAVA_8.major() {
                let _ = self
                    .class("jdk/jfr/internal/EventHandlerProxyCreator")
                    .await;
            }
            let fr_class = match self.class("jdk/jfr/FlightRecorder").await {
                Ok(fr_class) => fr_class,
                Err(error) => return self.fail_class_initializer(class, error).await,
            };
            let mirror = match class.to_object(self).await {
                Ok(mirror) => mirror,
                Err(error) => return self.fail_class_initializer(class, error).await,
            };
            if let Err(error) = self
                .invoke(fr_class.name(), "register(Ljava/lang/Class;)V", &[mirror])
                .await
            {
                return self.fail_class_initializer(class, error).await;
            }
        }

        // Step 8: Execute <clinit>, if present.
        if let Some(class_initializer) = class.class_initializer()
            && let Err(error) = self
                .execute(class, &class_initializer, &[] as &[Value])
                .await
        {
            return self.fail_class_initializer(class, error).await;
        }

        // Step 9: Mark the class as initialized, including classes without <clinit>.
        class.complete_initialization()?;
        Ok(())
    }

    /// Marks a failed initializer and preserves Java's throwable wrapping rules.
    async fn fail_class_initializer(&self, class: &Arc<Class>, error: crate::Error) -> Result<()> {
        use crate::JavaError::ExceptionInInitializerError;

        if matches!(
            error,
            crate::Error::Exit(_)
                | crate::Error::ContinuationYield
                | crate::Error::ContinuationPreempt { .. }
        ) {
            return Err(error);
        }

        // Step 8: <clinit> threw, so mark the class as erroneous.
        let error_msg = format!("{error:#}");
        class.fail_initialization(error_msg.clone())?;
        let crate::Error::Throwable(cause) = &error else {
            return Err(ExceptionInInitializerError(error_msg).into());
        };
        let cause_class = cause.as_object_ref()?.class().clone();
        let error_class = self.class("java/lang/Error").await?;
        // JVMS 5.5: Error subclasses propagate unchanged. Other throwables retain
        // their cause in the initialization error.
        if error_class.is_assignable_from(self, &cause_class).await? {
            return Err(error);
        }
        let wrapped = self
            .object(
                "java/lang/ExceptionInInitializerError",
                "Ljava/lang/Throwable;",
                std::slice::from_ref(cause),
            )
            .await?;
        Err(crate::Error::Throwable(wrapped))
    }

    /// Initialize String constants that have a `ConstantValue` attribute.
    ///
    /// Per JVM specification, static final fields with `ConstantValue` attributes should be
    /// initialized during the preparation phase, before `<clinit>` runs. For String constants,
    /// this means creating Java String objects from the constant pool values.
    ///
    /// # Errors
    ///
    /// if the String object cannot be created
    #[async_method]
    async fn initialize_string_constants(&self, class: &Arc<Class>) -> Result<()> {
        let constant_pool = class.constant_pool();

        for field in class.static_fields() {
            // Only process static final fields
            if !field
                .access_flags()
                .contains(FieldAccessFlags::STATIC | FieldAccessFlags::FINAL)
            {
                continue;
            }

            // Only process String fields
            let FieldType::Object(class_name) = field.field_type() else {
                continue;
            };
            if class_name != "java/lang/String" {
                continue;
            }

            // Check if the field has a ConstantValue attribute
            let constant_value_index = field.attributes().iter().find_map(|attr| {
                if let Attribute::ConstantValue {
                    constant_value_index,
                    ..
                } = attr
                {
                    Some(*constant_value_index)
                } else {
                    None
                }
            });

            let Some(constant_value_index) = constant_value_index else {
                continue;
            };

            // Get the string value from the constant pool
            let Ok(string_value) = constant_pool.try_get_string(constant_value_index) else {
                continue;
            };

            // Create a Java String object using the string pool for interning
            let vm = self.vm()?;
            let string_object = vm.string_pool().intern_java_str(self, string_value).await?;

            // Set the static field value
            class.set_static_value_unchecked(field.name(), string_object)?;
        }

        Ok(())
    }

    /// Register a class.
    ///
    /// # Errors
    ///
    /// if the class cannot be registered
    pub(crate) async fn register_class(&self, class: Arc<Class>) -> Result<()> {
        debug!("register class: {class}");
        let vm = self.vm()?;
        vm.method_registry().validate_class(&class)?;
        let is_vector_class = class.name().starts_with("jdk/incubator/vector/")
            || class.name().starts_with("jdk/internal/vm/vector/");
        vm.charge_metaspace_for_class(&class, 0).await?;
        if let Some(compiler) = vm.compiler()
            && compiler.on_class_linked(&class)
        {
            vm.garbage_collector().execute_fence_handshake();
        }
        // Weak hidden classes (JEP 371) are not discoverable by name and must not be strongly
        // pinned by their defining loader's `classes` table so they can unload while the loader
        // stays live.
        if class.is_weak_hidden() {
            return Ok(());
        }
        if class.is_unloadable() {
            vm.cached_class_registry()?
                .register_unloadable_class(class.clone());
        }
        if let Some(loader) = class.class_loader()? {
            loader.register(class).await?;
        } else {
            vm.root_class_loader().register(class).await?;
        }
        // Mark vector type IDs dirty strictly AFTER `loader.register(class)` publishes the class
        // so concurrent `refresh_vector_type_ids` scans never miss the newly registered class.
        if is_vector_class {
            vm.mark_vector_type_ids_dirty();
        }
        Ok(())
    }
}

/// Strips Windows verbatim path prefixes (`\\?\` and `\\?\UNC\`) produced by
/// [`Path::canonicalize`] so paths can be passed to `java.util.jar.JarFile` / `java.nio.file`.
fn strip_windows_verbatim_prefix(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(stripped) = path.strip_prefix(r"\\?\") {
        stripped.to_owned()
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod verbatim_path_tests {
    use super::strip_windows_verbatim_prefix;

    #[test]
    fn strips_windows_verbatim_drive_and_unc_prefixes() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\runner\signed.jar"),
            r"C:\Users\runner\signed.jar"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\server\share\signed.jar"),
            r"\\server\share\signed.jar"
        );
        assert_eq!(
            strip_windows_verbatim_prefix("/tmp/signed.jar"),
            "/tmp/signed.jar"
        );
    }
}
