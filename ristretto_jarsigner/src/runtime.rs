use ristretto_classfile::JAVA_8;
use ristretto_classloader::{ClassPath, runtime};
use ristretto_gc::GarbageCollector;
use ristretto_vm::{
    AssertionConfiguration, Configuration, ConfigurationBuilder, Error, JavaAgent, JdwpOptions,
    JvmtiAgentSpec, MainModule, ModuleExport, ModuleOpens, ModulePatch, ModuleRead, VerifyMode,
};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) const JAVA_8_MAJOR_VERSION: u16 = JAVA_8.java();

pub(crate) async fn java8_tools_jar(
    configuration: &Configuration,
) -> Result<Option<PathBuf>, Error> {
    let (java_home, java_version) = if let Some(java_home) = configuration.java_home() {
        let (_, java_version, _) = runtime::home_class_loader(java_home).await?;
        (java_home.clone(), java_version)
    } else if let Some(java_version) = configuration.java_version() {
        if java_major_version(java_version) != Some(JAVA_8_MAJOR_VERSION) {
            return Ok(None);
        }
        let (java_home, java_version, _) = runtime::version_class_loader(java_version).await?;
        (java_home, java_version)
    } else {
        return Ok(None);
    };

    if java_major_version(&java_version) != Some(JAVA_8_MAJOR_VERSION) {
        return Ok(None);
    }
    let tools_jar = java_home.join("lib").join("tools.jar");
    if tools_jar.is_file() {
        Ok(Some(tools_jar))
    } else {
        Err(Error::InternalError(format!(
            "Java 8 jarsigner tools not found at {}",
            tools_jar.display()
        )))
    }
}

pub(crate) fn java_major_version(version: &str) -> Option<u16> {
    let mut components = version.split(['.', 'u']);
    let first = components.next()?.parse().ok()?;
    if first == 1 {
        components.next()?.parse().ok()
    } else {
        Some(first)
    }
}

/// Snapshot of a [`Configuration`] used to lazily reboot the underlying VM if an older JDK
/// (`Java 8` through `Java 21`) calls `System.exit` during a `jarsigner` invocation.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors ristretto_vm::Configuration boolean flags"
)]
pub(crate) struct ConfigSnapshot {
    class_path: ClassPath,
    bootstrap_class_path: ClassPath,
    main_class: Option<String>,
    jar: Option<PathBuf>,
    java_home: Option<PathBuf>,
    java_version: Option<String>,
    system_properties: Vec<(String, String)>,
    runtime_arguments: Vec<String>,
    assertions: AssertionConfiguration,
    java_agents: Vec<JavaAgent>,
    jdwp: Option<JdwpOptions>,
    native_agents: Vec<JvmtiAgentSpec>,
    interpreted: bool,
    batch_compilation: bool,
    preview_features: bool,
    finalization_enabled: bool,
    verify_mode: VerifyMode,
    max_java_stack_size: usize,
    max_heap_bytes: Option<usize>,
    module_path: Vec<PathBuf>,
    upgrade_module_path: Vec<PathBuf>,
    main_module: Option<MainModule>,
    add_modules: Vec<String>,
    limit_modules: Vec<String>,
    add_reads: Vec<ModuleRead>,
    add_exports: Vec<ModuleExport>,
    add_opens: Vec<ModuleOpens>,
    patch_modules: Vec<ModulePatch>,
    stdin: Option<Arc<Mutex<dyn Read + Send + Sync>>>,
    stdout: Option<Arc<Mutex<dyn Write + Send + Sync>>>,
    stderr: Option<Arc<Mutex<dyn Write + Send + Sync>>>,
}

impl ConfigSnapshot {
    pub(crate) fn capture(configuration: &Configuration) -> Self {
        Self {
            class_path: configuration.class_path().clone(),
            bootstrap_class_path: configuration.bootstrap_class_path().clone(),
            main_class: configuration.main_class().cloned(),
            jar: configuration.jar().cloned(),
            java_home: configuration.java_home().cloned(),
            java_version: configuration.java_version().cloned(),
            system_properties: configuration
                .system_properties()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            runtime_arguments: configuration.runtime_arguments().to_vec(),
            assertions: configuration.assertion_configuration().clone(),
            java_agents: configuration.java_agents().to_vec(),
            jdwp: configuration.jdwp().cloned(),
            native_agents: configuration.native_agents().to_vec(),
            interpreted: configuration.interpreted(),
            batch_compilation: configuration.batch_compilation(),
            preview_features: configuration.preview_features(),
            finalization_enabled: configuration.finalization_enabled(),
            verify_mode: configuration.verify_mode(),
            max_java_stack_size: configuration.max_java_stack_size(),
            max_heap_bytes: configuration
                .garbage_collector()
                .map(|gc| gc.max_heap_bytes()),
            module_path: configuration.module_path().to_vec(),
            upgrade_module_path: configuration.upgrade_module_path().to_vec(),
            main_module: configuration.main_module().cloned(),
            add_modules: configuration.add_modules().to_vec(),
            limit_modules: configuration.limit_modules().iter().cloned().collect(),
            add_reads: configuration.add_reads().to_vec(),
            add_exports: configuration.add_exports().to_vec(),
            add_opens: configuration.add_opens().to_vec(),
            patch_modules: configuration.patch_modules().to_vec(),
            stdin: configuration
                .is_stdin_redirected()
                .then(|| configuration.stdin()),
            stdout: configuration
                .is_stdout_redirected()
                .then(|| configuration.stdout()),
            stderr: configuration
                .is_stderr_redirected()
                .then(|| configuration.stderr()),
        }
    }

    pub(crate) fn rebuild(&self) -> Result<Configuration, Error> {
        let mut builder = ConfigurationBuilder::new()
            .class_path(self.class_path.clone())
            .bootstrap_class_path(self.bootstrap_class_path.clone())
            .runtime_arguments(self.runtime_arguments.clone())
            .assertion_configuration(self.assertions.clone())
            .java_agents(self.java_agents.clone())
            .native_agents(self.native_agents.clone())
            .interpreted(self.interpreted)
            .batch_compilation(self.batch_compilation)
            .finalization_enabled(self.finalization_enabled)
            .verify_mode(self.verify_mode)
            .max_java_stack_size(self.max_java_stack_size)
            .module_path(self.module_path.clone())
            .upgrade_module_path(self.upgrade_module_path.clone())
            .set_add_modules(self.add_modules.clone())
            .set_add_reads(self.add_reads.clone())
            .set_add_exports(self.add_exports.clone())
            .set_add_opens(self.add_opens.clone())
            .set_patch_modules(self.patch_modules.clone());

        if let Some(main_class) = &self.main_class {
            builder = builder.main_class(main_class);
        }
        if let Some(jar) = &self.jar {
            builder = builder.jar(jar.clone());
        }
        if let Some(java_home) = &self.java_home {
            builder = builder.java_home(java_home.clone());
        } else if let Some(java_version) = &self.java_version {
            builder = builder.java_version(java_version);
        }
        for (key, value) in &self.system_properties {
            builder = builder.add_system_property(key, value);
        }
        if let Some(jdwp) = &self.jdwp {
            builder = builder.jdwp(jdwp.clone());
        }
        if self.preview_features {
            builder = builder.preview_features();
        }
        if let Some(max_heap_bytes) = self.max_heap_bytes {
            let gc_config = ristretto_gc::ConfigurationBuilder::new()
                .max_heap_bytes(max_heap_bytes)
                .build();
            builder = builder.garbage_collector(GarbageCollector::with_config(gc_config));
        }
        if let Some(main_module) = &self.main_module {
            builder = builder.main_module(main_module.clone());
        }
        for module in &self.limit_modules {
            builder = builder.limit_module(module);
        }
        if let Some(stdin) = &self.stdin {
            builder = builder.stdin(stdin.clone());
        }
        if let Some(stdout) = &self.stdout {
            builder = builder.stdout(stdout.clone());
        }
        if let Some(stderr) = &self.stderr {
            builder = builder.stderr(stderr.clone());
        }

        builder.build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_java_major_versions() {
        assert_eq!(Some(8), java_major_version("8"));
        assert_eq!(Some(8), java_major_version("1.8.0_402"));
        assert_eq!(Some(8), java_major_version("8u402"));
        assert_eq!(Some(11), java_major_version("11.0.33.0.10"));
        assert_eq!(Some(17), java_major_version("17.0.21.0.11"));
        assert_eq!(Some(21), java_major_version("21.0.13.0.11"));
        assert_eq!(Some(25), java_major_version("25.0.5.0.10"));
        assert_eq!(None, java_major_version("*"));
    }

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts cloned configuration snapshot"
    )]
    fn test_config_snapshot_round_trip() -> Result<(), Error> {
        let gc_config = ristretto_gc::ConfigurationBuilder::new()
            .max_heap_bytes(128 * 1024 * 1024)
            .build();
        let original = ConfigurationBuilder::new()
            .java_version("21")
            .add_system_property("user.language", "en")
            .interpreted(true)
            .batch_compilation(false)
            .preview_features()
            .finalization_enabled(false)
            .verify_mode(VerifyMode::None)
            .garbage_collector(GarbageCollector::with_config(gc_config))
            .add_module("jdk.jartool")
            .limit_module("java.base")
            .build()?;

        let snapshot = ConfigSnapshot::capture(&original);
        let rebuilt = snapshot.rebuild()?;

        assert_eq!(original.java_version(), rebuilt.java_version());
        assert_eq!(
            original.system_properties().get("user.language"),
            rebuilt.system_properties().get("user.language")
        );
        assert_eq!(original.interpreted(), rebuilt.interpreted());
        assert_eq!(original.batch_compilation(), rebuilt.batch_compilation());
        assert_eq!(original.preview_features(), rebuilt.preview_features());
        assert_eq!(
            original.finalization_enabled(),
            rebuilt.finalization_enabled()
        );
        assert_eq!(original.verify_mode(), rebuilt.verify_mode());
        assert_eq!(
            original.garbage_collector().map(|gc| gc.max_heap_bytes()),
            rebuilt.garbage_collector().map(|gc| gc.max_heap_bytes())
        );
        assert_eq!(original.add_modules(), rebuilt.add_modules());
        assert!(rebuilt.limit_modules().contains("java.base"));
        Ok(())
    }

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts optional configuration fields across snapshot round-trip"
    )]
    fn test_config_snapshot_optional_fields() -> Result<(), Error> {
        let original = ConfigurationBuilder::new()
            .main_class("com.example.Main")
            .jar(PathBuf::from("app.jar"))
            .java_home(PathBuf::from("/fake/jdk"))
            .jdwp(JdwpOptions::default())
            .main_module(MainModule::new("my.mod"))
            .stdin(Arc::new(Mutex::new(std::io::Cursor::new(Vec::<u8>::new()))))
            .stdout(Arc::new(Mutex::new(Vec::<u8>::new())))
            .stderr(Arc::new(Mutex::new(Vec::<u8>::new())))
            .build()?;

        let mut snapshot = ConfigSnapshot::capture(&original);
        let rebuilt = snapshot.rebuild()?;

        assert_eq!(original.main_class(), rebuilt.main_class());
        assert_eq!(original.jar(), rebuilt.jar());
        assert_eq!(original.java_home(), rebuilt.java_home());
        assert!(rebuilt.jdwp().is_some());
        assert_eq!(original.main_module(), rebuilt.main_module());
        assert!(rebuilt.is_stdin_redirected());
        assert!(rebuilt.is_stdout_redirected());
        assert!(rebuilt.is_stderr_redirected());

        snapshot.java_home = None;
        snapshot.java_version = None;
        let rebuilt_default = snapshot.rebuild()?;
        assert!(rebuilt_default.java_home().is_none());
        assert!(rebuilt_default.java_version().is_some());
        Ok(())
    }

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            tempfile::tempdir_in("/tmp")
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts java8_tools_jar resolution with synthetic JDK homes"
    )]
    async fn test_java8_tools_jar_with_java_home() -> Result<(), Box<dyn std::error::Error>> {
        // Non-Java 8 java_home returns Ok(None).
        let jdk25_dir = create_tempdir()?;
        std::fs::write(jdk25_dir.path().join("version.txt"), "25.0.5\n")?;
        std::fs::create_dir_all(jdk25_dir.path().join("lib"))?;
        std::fs::write(jdk25_dir.path().join("lib").join("modules"), b"")?;
        let jdk25_cfg = ConfigurationBuilder::new()
            .java_home(jdk25_dir.path().to_path_buf())
            .build()?;
        assert_eq!(None, java8_tools_jar(&jdk25_cfg).await?);

        // Java 8 java_home without lib/tools.jar returns Err(InternalError).
        let jdk8_dir = create_tempdir()?;
        std::fs::write(jdk8_dir.path().join("version.txt"), "1.8.0_402\n")?;
        let jdk8_cfg = ConfigurationBuilder::new()
            .java_home(jdk8_dir.path().to_path_buf())
            .build()?;
        let missing_err = java8_tools_jar(&jdk8_cfg)
            .await
            .expect_err("expected missing tools.jar error");
        assert!(
            missing_err
                .to_string()
                .contains("Java 8 jarsigner tools not found")
        );

        // Java 8 java_home with lib/tools.jar returns Ok(Some(tools_jar)).
        let lib_dir = jdk8_dir.path().join("lib");
        std::fs::create_dir_all(&lib_dir)?;
        let tools_jar = lib_dir.join("tools.jar");
        std::fs::write(&tools_jar, b"")?;
        assert_eq!(Some(tools_jar), java8_tools_jar(&jdk8_cfg).await?);

        // Non-Java 8 java_version returns Ok(None) without loading a runtime.
        let version25_cfg = ConfigurationBuilder::new().java_version("25").build()?;
        assert_eq!(None, java8_tools_jar(&version25_cfg).await?);
        Ok(())
    }
}
