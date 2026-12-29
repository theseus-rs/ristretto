use crate::java::lang::class::get_class_no_init;
#[cfg(not(target_family = "wasm"))]
use crate::java::lang::invoke::lambdaproxyclassarchive::LambdaProxyArchive;
use ristretto_classfile::VersionSpecification::{Between, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::Value;
use ristretto_gc::sync::Mutex;
use ristretto_macros::intrinsic_method;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::ClassRegistry;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::JavaError::IoException;
use ristretto_types::JavaError::NullPointerException;
#[cfg(target_family = "wasm")]
use ristretto_types::JavaError::UnsupportedOperationException;
use ristretto_types::{Parameters, Result, Thread, VM};
#[cfg(not(target_family = "wasm"))]
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use tracing::debug;

/// `CDS.IS_DUMPING_ARCHIVE` (`1 << 0`).
const IS_DUMPING_ARCHIVE: i32 = 1 << 0;
/// `CDS.IS_LOGGING_LAMBDA_FORM_INVOKERS` (`1 << 3`, verified against `OpenJDK` 25 `CDS.java`).
const IS_LOGGING_LAMBDA_FORM_INVOKERS: i32 = 1 << 3;
/// `CDS.IS_USING_ARCHIVE` (`1 << 4`, verified against `OpenJDK` 25 `CDS.java`).
const IS_USING_ARCHIVE: i32 = 1 << 4;

/// Per-VM Class Data Sharing state tracked across `jdk.internal.misc.CDS` and `VM`.
#[derive(Debug)]
pub struct CdsState {
    config_status: AtomicI32,
    dumping_archive: AtomicBool,
    dumping_class_list: AtomicBool,
    sharing_enabled: AtomicBool,
    archived_modules_defined: AtomicBool,
    lambda_form_invokers: Mutex<Vec<String>>,
}

impl CdsState {
    /// Returns the per-VM [`CdsState`], initializing it from runtime arguments if needed.
    ///
    /// # Errors
    ///
    /// Returns an error if the VM's resource manager cannot initialize the entry.
    pub fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(|| {
            let mut config_status = 0i32;
            let mut dumping_archive = false;
            let mut dumping_class_list = false;

            for arg in vm.runtime_arguments() {
                if arg == "-Xshare:dump" {
                    dumping_archive = true;
                    config_status |= IS_DUMPING_ARCHIVE;
                } else if arg.starts_with("-XX:DumpLoadedClassList=") {
                    dumping_class_list = true;
                    config_status |= IS_LOGGING_LAMBDA_FORM_INVOKERS;
                } else if arg.starts_with("-XX:ArchiveClassesAtExit=") {
                    dumping_archive = true;
                    config_status |= IS_DUMPING_ARCHIVE | IS_LOGGING_LAMBDA_FORM_INVOKERS;
                }
            }

            Self {
                config_status: AtomicI32::new(config_status),
                dumping_archive: AtomicBool::new(dumping_archive),
                dumping_class_list: AtomicBool::new(dumping_class_list),
                sharing_enabled: AtomicBool::new(false),
                archived_modules_defined: AtomicBool::new(false),
                lambda_form_invokers: Mutex::new(Vec::new()),
            }
        })
    }

    /// Marks whether this VM is actively using a validated RCDS archive (enabling `OpenJDK`'s
    /// `LambdaProxyClassArchive.findFromArchive` lookup path on JDK 17, 21, and 25+).
    pub fn set_using_archive(&self, enabled: bool) {
        if enabled && !self.dumping_archive.load(Ordering::Acquire) {
            self.sharing_enabled.store(true, Ordering::Release);
            self.config_status
                .fetch_or(IS_USING_ARCHIVE, Ordering::AcqRel);
        } else {
            self.sharing_enabled.store(false, Ordering::Release);
            self.config_status
                .fetch_and(!IS_USING_ARCHIVE, Ordering::AcqRel);
        }
    }

    /// Marks whether this VM is recording classes and lambda proxies for an RCDS dump (enabling
    /// `OpenJDK`'s `LambdaProxyClassArchive.addToArchive` registration path on JDK 17, 21, and 25+).
    pub fn set_dumping_archive(&self, enabled: bool) {
        self.dumping_archive.store(enabled, Ordering::Release);
        if enabled {
            self.sharing_enabled.store(false, Ordering::Release);
            let _ = self
                .config_status
                .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    Some((cur & !IS_USING_ARCHIVE) | IS_DUMPING_ARCHIVE)
                });
        } else {
            self.config_status
                .fetch_and(!IS_DUMPING_ARCHIVE, Ordering::AcqRel);
        }
    }

    /// Returns `true` if this VM is currently recording metadata for a CDS archive dump.
    #[must_use]
    pub fn is_dumping_archive(&self) -> bool {
        self.dumping_archive.load(Ordering::Acquire)
    }

    /// Returns `true` if this VM is actively using a validated CDS archive.
    #[must_use]
    pub fn is_using_archive(&self) -> bool {
        self.sharing_enabled.load(Ordering::Acquire)
    }

    pub(crate) fn initialize_class_from_archive(
        &self,
        _class: Option<&ristretto_classloader::GcObject>,
    ) {
        // Ristretto does not map a pre-archived heap graph, so class static fields are left
        // untouched for standard `<clinit>` initialization.
        let _ = self.sharing_enabled.load(Ordering::Relaxed);
    }

    fn log_lambda_form_invoker(&self, line: String) {
        let mut guard = self.lambda_form_invokers.lock();
        if !guard.contains(&line) {
            guard.push(line);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn snapshot_lambda_form_invokers(&self) -> Vec<String> {
        self.lambda_form_invokers.lock().clone()
    }
}

#[cfg(not(target_family = "wasm"))]
async fn collect_loaded_class_names<V: VM>(vm: &V) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let registry = ClassRegistry::for_vm(vm)?;

    // 1. Built-in class loader hierarchy
    let mut current = Some(vm.class_loader().read().await.clone());
    while let Some(loader) = current {
        for class in loader.loaded_classes().await {
            if !class.is_primitive() && !class.is_hidden() && !class.is_array() {
                names.insert(class.name().to_string());
            }
        }
        current = loader.parent().await;
    }

    // 2. Custom class loaders
    for loader in registry.all_loaders() {
        for class in loader.loaded_classes().await {
            if !class.is_primitive() && !class.is_hidden() && !class.is_array() {
                names.insert(class.name().to_string());
            }
        }
    }

    // 3. Any additional mirrored classes
    for class in registry.all_mirrors() {
        if !class.is_primitive() && !class.is_hidden() && !class.is_array() {
            names.insert(class.name().to_string());
        }
    }

    Ok(names)
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.defineArchivedModules(Ljava/lang/ClassLoader;Ljava/lang/ClassLoader;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn define_archived_modules<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _system_loader = parameters.pop_reference()?;
    let _platform_loader = parameters.pop_reference()?;
    let vm = thread.vm()?;
    let state = CdsState::for_vm(&*vm)?;
    state
        .archived_modules_defined
        .store(true, Ordering::Release);
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.dumpClassList(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn dump_class_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(file_name_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("listFileName is null".to_string())).into());
    };
    let file_name = Value::Object(Some(file_name_ref)).as_string()?;

    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, file_name);
        Err(UnsupportedOperationException(
            "CDS class list dumping is not supported on WebAssembly".to_string(),
        )
        .into())
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = CdsState::for_vm(&*vm)?;
        let class_names = collect_loaded_class_names(&*vm).await?;
        let invokers = state.snapshot_lambda_form_invokers();

        let mut output = String::new();
        for name in class_names {
            output.push_str(&name);
            output.push('\n');
        }
        for line in invokers {
            if !line.starts_with('@') {
                output.push_str("@lambda-form-invoker ");
            }
            output.push_str(&line);
            output.push('\n');
        }

        tokio::fs::write(&file_name, output.as_bytes())
            .await
            .map_err(|error| IoException(format!("Failed to write CDS class list: {error}")))?;
        Ok(None)
    }
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.dumpDynamicArchive(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn dump_dynamic_archive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(archive_name_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("archiveFileName is null".to_string())).into());
    };
    let archive_name = Value::Object(Some(archive_name_ref)).as_string()?;

    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, archive_name);
        Err(UnsupportedOperationException(
            "CDS dynamic archive dumping is not supported on WebAssembly".to_string(),
        )
        .into())
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let state = CdsState::for_vm(&*vm)?;
        let class_names = collect_loaded_class_names(&*vm).await?;
        let invokers = state.snapshot_lambda_form_invokers();
        let proxies = LambdaProxyArchive::for_vm(&*vm)?.snapshot_descriptions();

        let mut output = String::from("RISTRETTO_CDS_DYNAMIC_ARCHIVE_V1\n");
        for name in class_names {
            output.push_str(&name);
            output.push('\n');
        }
        for line in invokers {
            if !line.starts_with('@') {
                output.push_str("@lambda-form-invoker ");
            }
            output.push_str(&line);
            output.push('\n');
        }
        for line in proxies {
            output.push_str(&line);
            output.push('\n');
        }

        tokio::fs::write(&archive_name, output.as_bytes())
            .await
            .map_err(|error| {
                IoException(format!("Failed to write CDS dynamic archive: {error}"))
            })?;
        Ok(None)
    }
}

#[intrinsic_method("jdk/internal/misc/CDS.getCDSConfigStatus()I", GreaterThan(JAVA_21))]
pub fn get_cds_config_status<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = CdsState::for_vm(&*vm)?;
    Ok(Some(Value::Int(
        state.config_status.load(Ordering::Acquire),
    )))
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.getRandomSeedForDumping()J",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn get_random_seed_for_dumping<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let version = env!("CARGO_PKG_VERSION");
    let mut hasher = DefaultHasher::new();
    version.hash(&mut hasher);
    let hash: i64 = zerocopy::transmute!(hasher.finish());
    Ok(Some(Value::Long(hash)))
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.initializeFromArchive(Ljava/lang/Class;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn initialize_from_archive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class = parameters.pop_reference()?;
    let vm = thread.vm()?;
    let state = CdsState::for_vm(&*vm)?;
    state.initialize_class_from_archive(class.as_ref());
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.isDumpingArchive0()Z",
    Between(JAVA_17, JAVA_21)
)]
pub fn is_dumping_archive_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = CdsState::for_vm(&*vm)?;
    Ok(Some(Value::from(
        state.dumping_archive.load(Ordering::Acquire),
    )))
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.isDumpingClassList0()Z",
    Between(JAVA_17, JAVA_21)
)]
pub fn is_dumping_class_list_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = CdsState::for_vm(&*vm)?;
    Ok(Some(Value::from(
        state.dumping_class_list.load(Ordering::Acquire),
    )))
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.isSharingEnabled0()Z",
    Between(JAVA_17, JAVA_21)
)]
pub fn is_sharing_enabled_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = CdsState::for_vm(&*vm)?;
    Ok(Some(Value::from(
        state.sharing_enabled.load(Ordering::Acquire),
    )))
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.logLambdaFormInvoker(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn log_lambda_form_invoker<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(line_ref) = parameters.pop_reference()? else {
        return Ok(None);
    };
    let log_line = Value::Object(Some(line_ref)).as_string()?;
    debug!("CDS.logLambdaFormInvoker: {log_line}");
    let vm = thread.vm()?;
    let state = CdsState::for_vm(&*vm)?;
    state.log_lambda_form_invoker(log_line);
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/CDS.needsClassInitBarrier0(Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_25)
)]
pub async fn needs_class_init_barrier_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(class_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("class is null".to_string())).into());
    };
    let class = get_class_no_init(&thread, &Value::Object(Some(class_ref))).await?;
    let needs_barrier = !class.is_initialized()?;
    Ok(Some(Value::from(needs_barrier)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_define_archived_modules() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = define_archived_modules(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_dump_class_list_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = dump_class_list(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_dump_class_list_and_dynamic_archive() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let invoker = "LF_RESOLVE java.lang.invoke.DirectMethodHandle$Holder invokeStatic L_L"
            .to_object(&thread)
            .await?;
        log_lambda_form_invoker(thread.clone(), Parameters::new(vec![invoker]))?;

        let class_list_file = tempfile::NamedTempFile::new()?;
        let list_path = class_list_file
            .path()
            .to_string_lossy()
            .to_object(&thread)
            .await?;
        assert_eq!(
            dump_class_list(thread.clone(), Parameters::new(vec![list_path])).await?,
            None
        );
        let list_contents = std::fs::read_to_string(class_list_file.path())?;
        assert!(list_contents.contains("java/lang/Object"));
        assert!(list_contents.contains("@lambda-form-invoker LF_RESOLVE"));

        let archive_file = tempfile::NamedTempFile::new()?;
        let archive_path = archive_file
            .path()
            .to_string_lossy()
            .to_object(&thread)
            .await?;
        assert_eq!(
            dump_dynamic_archive(thread, Parameters::new(vec![archive_path])).await?,
            None
        );
        let archive_contents = std::fs::read_to_string(archive_file.path())?;
        assert!(archive_contents.starts_with("RISTRETTO_CDS_DYNAMIC_ARCHIVE_V1\n"));
        assert!(archive_contents.contains("java/lang/Object"));
        Ok(())
    }

    #[tokio::test]
    async fn test_dump_dynamic_archive_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = dump_dynamic_archive(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));
    }

    #[tokio::test]
    async fn test_get_cds_config_status() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_cds_config_status(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_random_seed_for_dumping() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_random_seed_for_dumping(thread, Parameters::default())?;
        let hash = result.unwrap_or(Value::Long(0)).as_i64()?;
        assert_ne!(0, hash);
        Ok(())
    }

    #[tokio::test]
    async fn test_initialize_from_archive() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let parameters = Parameters::new(vec![Value::Object(None)]);
        let result = initialize_from_archive(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_dumping_archive_0() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = is_dumping_archive_0(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_dumping_class_list_0() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = is_dumping_class_list_0(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_sharing_enabled_0() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = is_sharing_enabled_0(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_log_lambda_form_invoker() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Null is safely ignored
        assert_eq!(
            log_lambda_form_invoker(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        let line = "Test log from logLambdaFormInvoker"
            .to_object(&thread)
            .await?;
        let parameters = Parameters::new(vec![line]);
        let result = log_lambda_form_invoker(thread, parameters)?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_needs_class_init_barrier_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let null_result =
            needs_class_init_barrier_0(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await;
        assert!(matches!(
            null_result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));

        let object_class = thread
            .class("java.lang.Object")
            .await?
            .to_object(&thread)
            .await?;
        let result =
            needs_class_init_barrier_0(thread, Parameters::new(vec![object_class])).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_cds_state_flags_and_runtime_args_and_io_errors() -> Result<()> {
        let config = ristretto_vm::ConfigurationBuilder::new()
            .runtime_arguments(vec![
                "-Xshare:dump".to_string(),
                "-XX:DumpLoadedClassList=/tmp/list".to_string(),
                "-XX:ArchiveClassesAtExit=/tmp/arch".to_string(),
            ])
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 1);
        let state = CdsState::for_vm(&*vm)?;
        assert!(state.is_dumping_archive());
        assert!(!state.is_using_archive());

        // While dumping_archive is true, set_using_archive(true) keeps sharing disabled
        state.set_using_archive(true);
        assert!(!state.is_using_archive());

        state.set_dumping_archive(false);
        assert!(!state.is_dumping_archive());
        state.set_using_archive(true);
        assert!(state.is_using_archive());
        state.set_dumping_archive(true);
        assert!(!state.is_using_archive());
        state.set_dumping_archive(false);
        state.set_using_archive(false);

        // Log duplicate invoker and '@' prefixed invoker
        let at_line = "@lambda-form-invoker ALREADY_PREFIXED"
            .to_object(&thread)
            .await?;
        log_lambda_form_invoker(thread.clone(), Parameters::new(vec![at_line.clone()]))?;
        log_lambda_form_invoker(thread.clone(), Parameters::new(vec![at_line]))?;

        #[cfg(not(target_family = "wasm"))]
        {
            let bad_path = "/nonexistent_ristretto_cds_dir_xyz/file"
                .to_object(&thread)
                .await?;
            assert!(
                dump_class_list(thread.clone(), Parameters::new(vec![bad_path.clone()]))
                    .await
                    .is_err()
            );
            assert!(
                dump_dynamic_archive(thread, Parameters::new(vec![bad_path]))
                    .await
                    .is_err()
            );
        }
        Ok(())
    }
}
