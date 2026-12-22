use super::VM;
use crate::Error::InternalError;
use crate::cds::CdsArchiveStats;
use crate::thread::Thread;
use crate::{Result, RustValue};
use ristretto_classfile::ClassAccessFlags;
use ristretto_classloader::{Class, Value};
use std::ffi::OsStr;
use std::fmt::Debug;
use std::path::Path;
use std::sync::Arc;

impl VM {
    /// Load a class (e.g. "java.lang.Object").
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded
    pub async fn class<S>(&self, class_name: S) -> Result<Arc<Class>>
    where
        S: AsRef<str> + Debug + Send,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.class(class_name).await
            })
            .await
    }

    /// Invoke the main method of the main class associated with the VM. Before Java 25, the
    /// signature must be `public static void main(String[] args)`. Java 25 and later also allow
    /// non-private static or instance methods, preferring `main(String[])` over `main()`.
    /// Instance entry points require a non-private no-argument constructor on the main class.
    ///
    /// # Errors
    ///
    /// - if the main class is not specified
    /// - if the main class does not specify a main method
    /// - if the main method cannot be invoked
    pub async fn invoke_main<S>(&self, parameters: &[S]) -> Result<Option<Value>>
    where
        S: AsRef<OsStr> + Debug,
    {
        let Some(main_class_name) = self.main_class.clone() else {
            return Err(InternalError("No main class specified".into()));
        };
        self.invoke_class_main(main_class_name, parameters).await
    }

    /// Invoke the main method of an explicit `main_class_name` on this VM (used by `invoke_main`
    /// and pre-initialized WASI snapshot runners that accept the target class at launch time).
    ///
    /// # Errors
    ///
    /// - if `main_class_name` cannot be loaded or has no valid main method
    /// - if the main method throws an uncaught exception
    pub async fn invoke_class_main<C, S>(
        &self,
        main_class_name: C,
        parameters: &[S],
    ) -> Result<Option<Value>>
    where
        C: AsRef<str> + Debug,
        S: AsRef<OsStr> + Debug,
    {
        let main_class_name = main_class_name.as_ref().to_owned();
        self.local_scheduler
            .run(async move {
                self.wait_for_jdwp_start().await?;
                let main_class = self.class(&main_class_name).await?;
                let Some(mut target) = main_class.resolve_main_method(self.java_major_version)?
                else {
                    return Err(InternalError(
                        ["No main method found for ", &main_class_name].concat(),
                    ));
                };

                let thread = self.primordial_thread().await?;
                let mut arguments = Vec::with_capacity(2);
                if !target.method.is_static() {
                    if main_class.is_interface()
                        || main_class
                            .class_file()
                            .access_flags
                            .contains(ClassAccessFlags::ABSTRACT)
                    {
                        return Err(InternalError(
                            ["Cannot instantiate main class ", &main_class_name].concat(),
                        ));
                    }

                    let constructor = main_class.object_initializer("()V");
                    if constructor.is_none_or(|constructor| constructor.is_private()) {
                        return Err(InternalError(
                            [
                                "No non-private no-argument constructor found for ",
                                &main_class_name,
                            ]
                            .concat(),
                        ));
                    }
                    arguments.push(thread.object(&main_class_name, "", &[] as &[Value]).await?);
                    // Separately compiled hierarchies can expose an abstract entry point.
                    target = main_class.select_concrete_method(&target)?;
                }

                if target.method.descriptor() == "([Ljava/lang/String;)V" {
                    arguments
                        .push(ristretto_types::JavaObject::to_object(parameters, &*thread).await?);
                }

                #[cfg(not(target_family = "wasm"))]
                {
                    let exit_state = ristretto_types::VmExitState::for_vm(self)?;
                    let thread_id = thread.id();
                    tokio::select! {
                        biased;
                        () = exit_state.notified_shutdown_for(thread_id) => {
                            Err(crate::Error::Exit(exit_state.exit_code().unwrap_or(0)))
                        }
                        result = thread.execute(&target.declaring_class, &target.method, &arguments) => {
                            result
                        }
                    }
                }
                #[cfg(target_family = "wasm")]
                {
                    thread
                        .execute(&target.declaring_class, &target.method, &arguments)
                        .await
                }
            })
            .await
    }

    /// Returns `true` when this VM's bootstrap classpath, module graph, and agent configuration
    /// are standard and eligible for RCDS archive dumping.
    #[must_use]
    pub fn is_standard_cds_dumpable(&self) -> bool {
        self.module_system.is_standard_system_only()
            && self
                .configuration
                .bootstrap_class_path()
                .iter()
                .next()
                .is_none()
            && self.configuration.patch_modules().is_empty()
            && self.configuration.java_agents().is_empty()
            && self.configuration.native_agents().is_empty()
            && self.configuration.jdwp().is_none()
            && self.java_home.join("lib").join("modules").is_file()
    }

    /// Returns `true` if this VM booted using a validated RCDS archive.
    #[must_use]
    pub fn is_cds_archive_active(&self) -> bool {
        ristretto_intrinsics::jdk::internal::misc::cds::CdsState::for_vm(self)
            .is_ok_and(|state| state.is_using_archive())
    }

    /// Returns the default per-JDK RCDS cache file path for this VM's active JDK, if available on
    /// this platform.
    #[must_use]
    pub fn default_class_data_archive_path(&self) -> Option<std::path::PathBuf> {
        let jimage_path = self.java_home.join("lib").join("modules");
        let fp = crate::cds::JdkFingerprint::for_jimage(&jimage_path, &self.java_version).ok()?;
        crate::cds::default_archive_path(&self.java_home, &fp)
    }

    /// Dumps a versioned, JDK-fingerprinted Class Data Sharing (CDS) archive to `archive_path`
    /// containing the pre-indexed `jimage` package-to-module table, pre-resolved boot JPMS module
    /// graph, raw classfile payloads for all loaded bootstrap classes, and archived lambda proxy
    /// classes recorded via `LambdaProxyClassArchive`.
    ///
    /// # Errors
    ///
    /// Returns an error if the active runtime has no modular `jimage` (`lib/modules`), if the
    /// archive cannot be encoded, or if writing to `archive_path` fails.
    pub async fn dump_class_data_archive(&self, archive_path: &Path) -> Result<CdsArchiveStats> {
        self.dump_class_data_archive_with_scope(archive_path, false)
            .await
    }

    /// Dumps a bootstrap-only RCDS archive to the default per-JDK cache path under
    /// `~/.ristretto/cds/` (matching `HotSpot`'s default `classes.jsa`), returning `Ok(None)` when
    /// no default cache directory is available on the target platform.
    ///
    /// # Errors
    ///
    /// Returns an error if dumping or atomically installing the archive fails.
    pub async fn dump_default_class_data_archive(&self) -> Result<Option<CdsArchiveStats>> {
        let Some(path) = self.default_class_data_archive_path() else {
            return Ok(None);
        };
        let stats = self.dump_class_data_archive_with_scope(&path, true).await?;
        Ok(Some(stats))
    }

    async fn dump_class_data_archive_with_scope(
        &self,
        archive_path: &Path,
        bootstrap_only_proxies: bool,
    ) -> Result<CdsArchiveStats> {
        if !self.is_standard_cds_dumpable() {
            return Err(InternalError(
                "CDS archive dumping requires unmodified standard bootstrap classpath and system modules".to_owned(),
            ));
        }
        let jimage_path = self.java_home.join("lib").join("modules");
        let fingerprint = crate::cds::JdkFingerprint::for_jimage(&jimage_path, &self.java_version)?;
        let (modules, packages) = ristretto_classloader::Image::export_cds_index(&jimage_path)?;
        let jimage = ristretto_classloader::Image::new(&jimage_path)?;
        let bootstrap_loader = self.root_class_loader().bootstrap().await?;
        let loaded = bootstrap_loader.loaded_classes().await;

        let mut sequenced_classes: Vec<(u32, String, Vec<u8>, Vec<u16>)> =
            Vec::with_capacity(loaded.len());
        for class in loaded {
            if class.is_primitive() || class.is_array() {
                continue;
            }
            let name = class.name();
            // Skip synthetic hidden / anonymous classes not stored in `lib/modules`.
            if name.contains('+') || name.contains('.') {
                continue;
            }
            // Always read authentic classfile bytes directly from `lib/modules` so runtime
            // bootstrap classpath additions (`appendToBootstrapClassLoaderSearch`) can never
            // contaminate a JDK-fingerprinted RCDS archive.
            if let Ok(bytes) = jimage.read_jimage_class_bytes(name) {
                let seq = class.load_sequence();
                let seq_key = if seq == 0 { u32::MAX } else { seq };
                let warm_methods = class.fast_code_method_indices();
                sequenced_classes.push((seq_key, name.to_owned(), bytes, warm_methods));
            }
        }
        // Order archived bootstrap classes by actual runtime load order so parallel CDS workers
        // pre-build primordial and `initPhase1` dependencies ahead of the mutator thread.
        sequenced_classes.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        sequenced_classes.dedup_by(|a, b| a.1 == b.1);
        let archived_classes: Vec<(String, Vec<u8>, Vec<u16>)> = sequenced_classes
            .into_iter()
            .map(|(_, name, bytes, warm)| (name, bytes, warm))
            .collect();

        let lambda_proxies =
            ristretto_intrinsics::java::lang::invoke::lambdaproxyclassarchive::LambdaProxyArchive::for_vm(
                self,
            )?
            .snapshot_archived_proxies(bootstrap_only_proxies);

        let (encoded, stats) = crate::cds::encode_archive(
            &fingerprint,
            &modules,
            &packages,
            self.module_system.resolved_configuration(),
            &archived_classes,
            &lambda_proxies,
        )?;
        crate::cds::write_archive_file(archive_path, &encoded)?;
        Ok(stats)
    }

    /// Invoke a method.  To invoke a method on an object reference, the object reference must be
    /// the first parameter in the parameter vector.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked
    pub async fn invoke<C, M>(
        &self,
        class: C,
        method: M,
        parameters: &[impl RustValue],
    ) -> Result<Option<Value>>
    where
        C: AsRef<str> + Debug + Send + Sync,
        M: AsRef<str> + Debug + Send + Sync,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.invoke(&class, &method, parameters).await
            })
            .await
    }

    /// Invoke a method.  To invoke a method on an object reference, the object reference must be
    /// the first parameter in the parameters vector.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked
    pub async fn try_invoke<C, M>(
        &self,
        class: C,
        method: M,
        parameters: &[impl RustValue],
    ) -> Result<Value>
    where
        C: AsRef<str> + Debug + Send + Sync,
        M: AsRef<str> + Debug + Send + Sync,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.try_invoke(&class, &method, parameters).await
            })
            .await
    }

    /// Convert a slice of OS strings into a Java `String[]` (`[Ljava/lang/String;`) value.
    ///
    /// # Errors
    ///
    /// if the primordial thread cannot be found or the Java string array cannot be allocated
    pub async fn to_string_array<S>(&self, values: &[S]) -> Result<Value>
    where
        S: AsRef<OsStr> + Debug,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                ristretto_types::JavaObject::to_object(values, &*thread).await
            })
            .await
    }

    /// Create a new VM Object by invoking the constructor of the specified class.
    ///
    /// # Errors
    ///
    /// if the object cannot be created
    pub async fn object<C, M>(
        &self,
        class_name: C,
        descriptor: M,
        parameters: &[impl RustValue],
    ) -> Result<Value>
    where
        C: AsRef<str> + Debug + Send + Sync,
        M: AsRef<str> + Debug + Send + Sync,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.object(class_name, descriptor, parameters).await
            })
            .await
    }

    /// Convert a Rust value to a Java object using the VM's primordial thread.
    ///
    /// # Errors
    ///
    /// if the value cannot be converted to a Java object
    pub async fn to_object<T>(&self, value: &T) -> Result<Value>
    where
        T: ristretto_types::JavaObject<Thread> + ?Sized,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                ristretto_types::JavaObject::to_object(value, &*thread).await
            })
            .await
    }

    /// Return the VM's recorded exit status if `Shutdown.halt0` has been invoked.
    #[must_use]
    pub fn exit_code(&self) -> Option<i32> {
        let state = ristretto_types::VmExitState::for_vm(self).ok()?;
        state.exit_code()
    }

    /// Wait for all non-daemon threads to complete.
    ///
    /// This method should be called after the main method returns to ensure all spawned threads
    /// have completed their execution before the VM shuts down. This is similar to how the JVM
    /// waits for all non-daemon threads to complete before exiting.
    /// Wait for all non-daemon threads (other than the primordial thread) to finish.
    ///
    /// # Errors
    ///
    /// if waiting for threads fails
    #[cfg(not(target_family = "wasm"))]
    pub async fn wait_for_non_daemon_threads(&self) -> Result<()> {
        self.wait_for_non_daemon_threads_excluding(1).await
    }

    /// Wait for all non-daemon threads (other than the primordial thread `1` and `exclude_thread_id`,
    /// e.g. the caller of `(*JavaVM)->DestroyJavaVM`) to finish.
    ///
    /// # Errors
    ///
    /// if waiting for threads fails
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn wait_for_non_daemon_threads_excluding(
        &self,
        exclude_thread_id: u64,
    ) -> Result<()> {
        enum NextNonDaemon {
            Watch(u64, tokio::sync::watch::Receiver<bool>),
            Join(u64, tokio::task::JoinHandle<()>),
            Pending,
            Done,
        }

        // Poll until all spawned non-daemon threads have completed (or the VM halts).
        // Skip the primordial thread (id=1), the calling thread (`exclude_thread_id`), and daemons.
        loop {
            if self.exit_code().is_some() {
                break;
            }

            // Observe live non-daemon threads without removing their ThreadHandle or
            // taking their JoinHandle while they are still running. Keeping both intact
            // allows LockSupport.unpark(), Thread.interrupt(), stack dumps, and
            // Shutdown.halt0() to operate cleanly on running threads.
            let next = {
                let mut handles = self.thread_handles.write().await;
                let mut next = NextNonDaemon::Done;
                let mut target_join_id = None;
                let primordial_is_active_foreign = self
                    .jni
                    .primordial_foreign_attached
                    .load(std::sync::atomic::Ordering::Acquire);
                for (&id, handle) in handles.iter() {
                    let skip_primordial = id == 1 && !primordial_is_active_foreign;
                    if !skip_primordial && id != exclude_thread_id && !handle.daemon {
                        if let Some(completed) = &handle.completed {
                            next = NextNonDaemon::Watch(id, completed.clone());
                            break;
                        }
                        if handle.join_handle.is_some() {
                            target_join_id = Some(id);
                            break;
                        }
                        next = NextNonDaemon::Pending;
                    }
                }
                if let Some(id) = target_join_id
                    && let Some(mut handle) = handles.remove(&id)
                    && let Some(join_handle) = handle.join_handle.take()
                {
                    next = NextNonDaemon::Join(id, join_handle);
                }
                next
            };

            match next {
                NextNonDaemon::Watch(id, mut completed) => {
                    let _ = completed.wait_for(|&done| done).await;
                    if self.exit_code().is_some() {
                        break;
                    }
                    let join_handle = {
                        let mut handles = self.thread_handles.write().await;
                        handles
                            .remove(&id)
                            .and_then(|mut handle| handle.join_handle.take())
                    };
                    if let Some(join_handle) = join_handle {
                        let _ = join_handle.await;
                    }
                }
                NextNonDaemon::Join(_id, join_handle) => {
                    let _ = join_handle.await;
                }
                NextNonDaemon::Pending => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                NextNonDaemon::Done => break,
            }
        }

        // JVMS §5.7: On normal termination (last non-daemon thread exited without halt),
        // run registered shutdown hooks via java.lang.Shutdown.shutdown().
        if self.exit_code().is_none() {
            let class_loader = self.root_class_loader();
            if class_loader
                .find_loaded(ristretto_classfile::JavaStr::try_from_str(
                    "java/lang/Shutdown",
                )?)
                .await
                .is_some()
            {
                let thread = self.primordial_thread().await?;
                match thread
                    .invoke("java/lang/Shutdown", "shutdown()V", &[] as &[Value])
                    .await
                {
                    Ok(_) | Err(crate::Error::Exit(_)) => {}
                    Err(error) => return Err(error),
                }
            }
        }

        // Emit JVMTI/JDWP VM_DEATH before aborting remaining daemon threads.
        self.jvmti.fire_vm_death_once();
        if self.is_debug_active() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // Abort all remaining threads (daemon threads, or any threads left after halt)
        self.abort_remaining_threads(self.exit_code().is_none())
            .await;

        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    async fn abort_remaining_threads(&self, daemons_only: bool) {
        if let Ok(exit_state) = ristretto_types::VmExitState::for_vm(self) {
            exit_state.begin_shutdown();
        }
        let mut remaining_handles = Vec::new();
        {
            let mut handles = self.thread_handles.write().await;
            for handle in handles.values_mut() {
                if !daemons_only || handle.daemon {
                    handle.abort();
                    if let Some(join_handle) = handle.join_handle.take() {
                        remaining_handles.push(join_handle);
                    }
                }
            }
        }
        for join_handle in remaining_handles {
            let _ = join_handle.await;
        }
    }

    /// Initiates JVM shutdown (e.g. in response to `SIGINT` or `SIGTERM`), invoking registered
    /// `Runtime.addShutdownHook` hooks via `java.lang.Shutdown.exit(status)` before halting
    /// remaining VM threads.
    ///
    /// # Errors
    ///
    /// Returns `Err(Error::Exit(code))` when shutdown completes, or an error if invoking
    /// `java.lang.Shutdown.exit(int)` fails unexpectedly.
    #[cfg(not(target_family = "wasm"))]
    pub async fn shutdown(&self, status: i32) -> Result<()> {
        if let Some(code) = self.exit_code() {
            return Err(crate::Error::Exit(code));
        }

        let class_loader = self.root_class_loader();
        if class_loader
            .find_loaded(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Shutdown",
            )?)
            .await
            .is_some()
        {
            let thread = self.primordial_thread().await?;
            match thread
                .invoke("java/lang/Shutdown", "exit(I)V", &[Value::Int(status)])
                .await
            {
                Ok(_) => {}
                Err(crate::Error::Exit(code)) => return Err(crate::Error::Exit(code)),
                Err(error) => return Err(error),
            }
        }

        // Fallback if java.lang.Shutdown was not loaded or exited without calling halt0.
        self.jvmti.fire_vm_death_once();
        self.abort_remaining_threads(false).await;
        Err(crate::Error::Exit(status))
    }

    /// Drives cooperative background Java tasks (such as `AWT-XAWT` and `AWT-EventQueue-0`) for
    /// `duration` inside this VM's `LocalScheduler`. Required on WASI where spawned Java threads
    /// only make progress while the VM's `LocalSet` is actively being polled.
    pub async fn pump_background_tasks(&self, duration: std::time::Duration) {
        self.local_scheduler
            .run(async {
                tokio::time::sleep(duration).await;
            })
            .await;
    }

    /// Indefinitely drives cooperative background Java tasks inside this VM's `LocalScheduler`
    /// without allocating periodic wake timers. Intended for hosts that bound each turn externally
    /// (such as the browser GUI `drive_for_status` loop).
    pub async fn drive_background_tasks(&self) -> ! {
        loop {
            self.local_scheduler.run(std::future::pending::<()>()).await;
        }
    }

    /// Cancels all spawned Java thread tasks and closes this VM's `LocalScheduler`.
    ///
    /// On WASI, background Java tasks live inside an instance-global `LocalSet` and may hold
    /// strong `Arc<VM>` references while suspended. Calling this before dropping the host session
    /// breaks that cycle so `VM::drop` runs immediately and reclaims linear memory on stop/relaunch.
    pub fn cancel_background_tasks(&self) {
        if let Ok(exit_state) = ristretto_types::VmExitState::for_vm(self) {
            exit_state.begin_shutdown();
        }
        if let Some(handles) = self.thread_handles.try_write_sync() {
            for handle in handles.values() {
                handle.thread.wake_for_shutdown();
                handle.abort();
            }
        }
        self.local_scheduler.close();
    }

    /// Drives cooperative non-daemon tasks to completion, then cancels daemon tasks.
    /// # Errors
    /// Reserved for consistency with native task joining.
    #[cfg(target_family = "wasm")]
    pub async fn wait_for_non_daemon_threads(&self) -> Result<()> {
        self.local_scheduler
            .run(async {
                loop {
                    let running = self
                        .thread_handles
                        .read()
                        .await
                        .values()
                        .any(|handle| !handle.daemon && handle.abort_handle.is_some());
                    if !running {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                // Emit JVMTI/JDWP VM_DEATH before aborting remaining daemon threads.
                self.jvmti.fire_vm_death_once();
                for handle in self.thread_handles.read().await.values() {
                    if handle.daemon {
                        handle.abort();
                    }
                }
                tokio::task::yield_now().await;
                Ok(())
            })
            .await
    }
}
