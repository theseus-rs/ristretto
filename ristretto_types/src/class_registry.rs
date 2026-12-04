use crate::{Result, Thread, VM};
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::{JAVA_8, JavaStr};
use ristretto_classloader::{Class, ClassLoader, ClassLoaderType, ClassPath, GcObject, Value};
use ristretto_gc::GarbageCollector;
use ristretto_gc::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::{Mutex, Notify};

/// Per-VM exit state and cooperative shutdown notifier.
///
/// Records exit status from `Shutdown.halt0(I)V` so embedded VMs terminate cleanly without calling
/// `std::process::exit`, and wakes threads executing synchronous JIT slow paths so they unwind
/// promptly on halt or teardown.
#[derive(Debug, Default)]
pub struct VmExitState {
    exit_code: OnceLock<i32>,
    shutting_down: AtomicBool,
    shutdown_exempt_thread: AtomicU64,
    shutdown_notify: Notify,
}

impl VmExitState {
    /// Get the exit state resource owned by this VM.
    ///
    /// # Errors
    /// Returns an error if the VM resource cannot be accessed.
    pub fn for_vm(vm: &impl VM) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Record the VM's exit code on first halt, signal shutdown for all threads,
    /// and return the winning exit code.
    #[must_use]
    pub fn record_exit(&self, code: i32) -> i32 {
        let exit_code = *self.exit_code.get_or_init(|| code);
        self.begin_shutdown();
        exit_code
    }

    /// Record the VM's exit code on first halt and signal shutdown for all threads
    /// except `exempt_thread_id` (the thread performing `Shutdown.halt0` while it awaits
    /// abort of all other VM threads).
    #[must_use]
    pub fn record_exit_from(&self, code: i32, exempt_thread_id: u64) -> i32 {
        let exit_code = *self.exit_code.get_or_init(|| code);
        // Publish the exempt thread before setting `shutting_down` (Release) so other threads
        // observing `shutting_down == true` (Acquire) also observe the exempt ID.
        let _ = self.shutdown_exempt_thread.compare_exchange(
            0,
            exempt_thread_id,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.shutting_down.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
        exit_code
    }

    /// Signal that the VM is tearing down remaining (daemon or halted) threads so
    /// cooperative callers wake and unwind promptly.
    pub fn begin_shutdown(&self) {
        self.shutdown_exempt_thread.store(0, Ordering::Release);
        self.shutting_down.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
    }

    /// Return whether `thread_id` should unwind immediately because the VM is halting
    /// or tearing down daemon threads.
    #[must_use]
    pub fn is_shutting_down_for(&self, thread_id: u64) -> bool {
        self.shutting_down.load(Ordering::Acquire)
            && self.shutdown_exempt_thread.load(Ordering::Acquire) != thread_id
    }

    /// Wait until the VM begins shutting down for `thread_id`.
    pub async fn notified_shutdown_for(&self, thread_id: u64) {
        loop {
            let notified = self.shutdown_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_shutting_down_for(thread_id) {
                return;
            }
            notified.await;
        }
    }

    /// Return the recorded exit code if the VM has halted.
    #[must_use]
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code.get().copied()
    }
}

type PackageModules = AHashMap<String, Arc<GcObject>>;

/// Native metadata associated with Java class and class-loader mirrors.
///
/// Mirrors and loaders are keyed by object identity, with initiated classes scoped to each
/// loader. Like Java allocations, these associations live until VM teardown. Keeping loaders
/// alive also preserves classes' weak references to their defining loaders.
#[derive(Debug, Default)]
pub struct ClassRegistry {
    mirrors: RwLock<AHashMap<ristretto_gc::ObjectId, Arc<Class>>>,
    named_packages: RwLock<AHashMap<ristretto_gc::ObjectId, PackageModules>>,
    loaders: Mutex<AHashMap<ristretto_gc::ObjectId, Arc<ClassLoader>>>,
    initiated_classes: RwLock<AHashMap<i64, InitiatingLoaderClasses>>,
    deriving: RwLock<AHashSet<(u64, usize, String)>>,
}

/// RAII guard removing an active class-derivation key when dropped.
#[derive(Debug)]
pub struct DerivationGuard {
    registry: Arc<ClassRegistry>,
    key: (u64, usize, String),
}

impl Drop for DerivationGuard {
    fn drop(&mut self) {
        self.registry.deriving.write().remove(&self.key);
    }
}

#[derive(Debug)]
struct InitiatingLoaderClasses {
    // Root the loader as well as its mirrors so pointer keys cannot be reused by GC.
    _loader: GcObject,
    classes: AHashMap<String, GcObject>,
}

impl ClassRegistry {
    /// Releases mirror and static roots when their owning VM shuts down.
    /// Classes without instances must participate as well as allocation metadata owners.
    pub fn release_heap_roots(&self) {
        let classes: Vec<_> = self.mirrors.read().values().cloned().collect();
        for class in classes {
            ristretto_gc::HeapOwner::release_heap_roots(&*class);
        }
    }

    /// Get the registry owned by this VM.
    ///
    /// # Errors
    /// Returns an error if the VM resource cannot be accessed.
    pub fn for_vm(vm: &impl VM) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Record that `thread_id` is currently deriving `(loader_id, class_name)`.
    ///
    /// # Errors
    /// Returns `ClassCircularityError` if the same thread is already deriving the same class
    /// in the same loader (JVMS §5.3.5).
    pub fn begin_derivation(
        self: &Arc<Self>,
        thread_id: u64,
        loader_id: usize,
        class_name: &str,
    ) -> Result<DerivationGuard> {
        let key = (thread_id, loader_id, class_name.to_owned());
        if !self.deriving.write().insert(key.clone()) {
            return Err(crate::JavaError::ClassCircularityError(class_name.to_owned()).into());
        }
        Ok(DerivationGuard {
            registry: self.clone(),
            key,
        })
    }

    /// Associate a class with its canonical Java mirror.
    pub fn register_mirror(&self, mirror: &Value, class: Arc<Class>) {
        if let Value::Object(Some(reference)) = mirror {
            self.mirrors.write().insert(reference.identity(), class);
        }
    }

    /// Recover the exact definition represented by a Java mirror.
    pub fn class(&self, mirror: &Value) -> Option<Arc<Class>> {
        let Value::Object(Some(reference)) = mirror else {
            return None;
        };
        self.mirrors.read().get(&(reference.identity())).cloned()
    }

    /// Return all classes that have registered canonical Java mirrors.
    #[must_use]
    pub fn all_mirrors(&self) -> Vec<Arc<Class>> {
        self.mirrors.read().values().cloned().collect()
    }

    /// Return all non-builtin custom class loaders registered with this VM.
    pub async fn all_loaders(&self) -> Vec<Arc<ClassLoader>> {
        self.loaders.lock().await.values().cloned().collect()
    }

    /// Return all classes recorded as initiated by a specific Java `ClassLoader` instance.
    #[must_use]
    pub fn initiated_classes_for(&self, loader: &Value) -> Vec<Value> {
        let Value::Object(Some(loader)) = loader else {
            return Vec::new();
        };
        self.initiated_classes
            .read()
            .get(&loader.as_handle_i64())
            .map_or_default(|entry| {
                entry
                    .classes
                    .values()
                    .map(|mirror| Value::Object(Some(mirror.rooted_clone())))
                    .collect()
            })
    }

    /// Associate a named module's packages with their defining Java loader.
    ///
    /// # Errors
    /// Returns an error if the module has no loader field.
    pub fn register_module_packages<'a>(
        &self,
        _collector: &Arc<GarbageCollector>,
        module: &Value,
        packages: impl Iterator<Item = &'a String>,
    ) -> Result<()> {
        let loader = module.as_object_ref()?.value("loader")?;
        if let (Value::Object(Some(loader)), Value::Object(Some(module))) = (loader, module) {
            // Rooting the module also retains its loader, so identities cannot be recycled.
            let root = Arc::new(module.clone());
            let mut all = self.named_packages.write();
            let by_package = all.entry(loader.identity()).or_default();
            for package in packages {
                by_package.insert(package.replace('.', "/"), root.clone());
            }
        }
        Ok(())
    }

    /// Look up the module owning this runtime package without loading another class.
    pub fn package_module(&self, class: &Class, loader: &Value) -> Option<Value> {
        let Value::Object(Some(loader)) = loader else {
            return None;
        };
        let package = ClassLoader::package_from_class_name(class.name());
        self.named_packages
            .read()
            .get(&loader.identity())?
            .get(package)
            .map(|module| Value::Object(Some(module.rooted_clone())))
    }

    /// Find a successful resolution by initiating loader and binary class name.
    /// This only reads recorded associations; it never loads or initializes a class.
    pub fn initiated_class(&self, loader: &Value, name: &str) -> Option<Value> {
        let Value::Object(Some(loader)) = loader else {
            return None;
        };
        self.initiated_classes
            .read()
            .get(&loader.as_handle_i64())?
            .classes
            .get(name)
            .map(|class| Value::Object(Some(class.rooted_clone())))
    }

    /// Record a successful resolution using its binary class name before initialization.
    /// The initiating loader can differ from the defining loader, including a sibling.
    pub fn register_initiated_class(
        &self,
        _collector: &Arc<GarbageCollector>,
        loader: &Value,
        name: &str,
        class: &Value,
    ) {
        let (Value::Object(Some(loader)), Value::Object(Some(class))) = (loader, class) else {
            return;
        };
        self.initiated_classes
            .write()
            .entry(loader.as_handle_i64())
            .or_insert_with(|| InitiatingLoaderClasses {
                _loader: loader.clone(),
                classes: AHashMap::default(),
            })
            .classes
            .entry(name.to_string())
            .or_insert_with(|| class.clone());
    }

    /// Find or create the native metadata for a Java defining loader.
    ///
    /// # Errors
    /// Returns an error if the loader's parent or VM metadata cannot be read.
    pub async fn loader<T: Thread>(thread: &T, java_loader: &Value) -> Result<Arc<ClassLoader>> {
        let vm = thread.vm()?;
        let root = vm.class_loader().read().await.clone();
        if let Value::Object(Some(expected)) = java_loader
            && let Some(Value::Object(Some(actual))) = root.object().await
            && expected.ptr_eq(&actual)
        {
            return Ok(root);
        }
        let builtin_type = if java_loader.is_null() {
            Some(ClassLoaderType::Bootstrap)
        } else {
            let (holder, field) = if *vm.java_class_file_version() <= JAVA_8 {
                ("java/lang/ClassLoader", "scl")
            } else {
                ("jdk/internal/loader/ClassLoaders", "APP_LOADER")
            };
            // Do not initialize a loader while defining a class.
            let app_loader = root
                .find_loaded(JavaStr::try_from_str(holder)?)
                .await
                .and_then(|class| class.static_value(field).ok());
            matches!(
                (java_loader, app_loader),
                (Value::Object(Some(expected)), Some(Value::Object(Some(actual))))
                    if expected.ptr_eq(&actual)
            )
            .then_some(ClassLoaderType::System)
        };
        let mut current = Some(root);
        while let Some(loader) = current {
            if builtin_type.is_some() && loader.loader_type() == builtin_type {
                if !java_loader.is_null() {
                    loader.set_object(Some(java_loader.clone())).await;
                }
                return Ok(loader);
            }
            if let (Value::Object(Some(expected)), Some(Value::Object(Some(actual)))) =
                (java_loader, loader.object().await)
                && expected.ptr_eq(&actual)
            {
                return Ok(loader);
            }
            current = loader.parent().await;
        }

        let Value::Object(Some(reference)) = java_loader else {
            return Err(crate::Error::InternalError(
                "missing bootstrap class loader".to_string(),
            ));
        };
        let id = reference.identity();
        let registry = Self::for_vm(&*vm)?;
        let cached = registry.loaders.lock().await.get(&id).cloned();
        if let Some(loader) = cached {
            return Ok(loader);
        }
        let declaration = thread
            .load_and_link_class(JavaStr::try_from_str("java/lang/ClassLoader")?)
            .await?;
        let (name, parent) = {
            let object = java_loader.as_object_ref()?;
            (
                object.class().name().to_string(),
                object.value_in_class(&declaration, "parent")?,
            )
        };
        let parent = Box::pin(Self::loader(thread, &parent)).await?;
        // Recheck after resolving the parent; two threads can define through the same loader.
        let mut loaders = registry.loaders.lock().await;
        if let Some(loader) = loaders.get(&id) {
            return Ok(loader.clone());
        }
        let loader = ClassLoader::new(name, ClassPath::new(Vec::new()));
        loader.set_parent(Some(parent)).await;
        loader.set_object(Some(java_loader.clone())).await;
        loaders.insert(id, loader.clone());
        Ok(loader)
    }
}
