//! Clean-room `javax.jnlp.*` runtime compilation, signature verification, trust prompt, splash
//! screen, and Java Web Start launcher.

use crate::cache::JnlpCache;
use crate::error::{JavaWsError, Result};
use crate::jnlp::{JnlpDescriptor, JnlpLaunchDesc, JnlpSecurity, parse_jnlp, parse_jnlp_file};
use parking_lot::Mutex;
use ristretto_appletviewer::{AppletDescriptor, AppletLaunchOptions, AppletViewer};
use ristretto_classloader::{ClassPath, ClassPathEntry, Value};
use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit, SourceVersion, TargetVersion};
use ristretto_types::{DisplayBackend, SandboxPolicy, WindowConfig, WindowKind};
use ristretto_vm::{ConfigurationBuilder, VM};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

const JNLP_SOURCES: &[(&str, &str)] = &[
    (
        "javax/jnlp/UnavailableServiceException",
        include_str!("../java/javax/jnlp/UnavailableServiceException.java"),
    ),
    (
        "javax/jnlp/ServiceManagerStub",
        include_str!("../java/javax/jnlp/ServiceManagerStub.java"),
    ),
    (
        "javax/jnlp/ServiceManager",
        include_str!("../java/javax/jnlp/ServiceManager.java"),
    ),
    (
        "javax/jnlp/BasicService",
        include_str!("../java/javax/jnlp/BasicService.java"),
    ),
    (
        "javax/jnlp/ClipboardService",
        include_str!("../java/javax/jnlp/ClipboardService.java"),
    ),
    (
        "javax/jnlp/JNLPRandomAccessFile",
        include_str!("../java/javax/jnlp/JNLPRandomAccessFile.java"),
    ),
    (
        "javax/jnlp/FileContents",
        include_str!("../java/javax/jnlp/FileContents.java"),
    ),
    (
        "javax/jnlp/FileOpenService",
        include_str!("../java/javax/jnlp/FileOpenService.java"),
    ),
    (
        "javax/jnlp/FileSaveService",
        include_str!("../java/javax/jnlp/FileSaveService.java"),
    ),
    (
        "javax/jnlp/ExtendedService",
        include_str!("../java/javax/jnlp/ExtendedService.java"),
    ),
    (
        "javax/jnlp/PersistenceService",
        include_str!("../java/javax/jnlp/PersistenceService.java"),
    ),
    (
        "javax/jnlp/PrintService",
        include_str!("../java/javax/jnlp/PrintService.java"),
    ),
    (
        "javax/jnlp/DownloadServiceListener",
        include_str!("../java/javax/jnlp/DownloadServiceListener.java"),
    ),
    (
        "javax/jnlp/DownloadService",
        include_str!("../java/javax/jnlp/DownloadService.java"),
    ),
    (
        "javax/jnlp/DownloadService2",
        include_str!("../java/javax/jnlp/DownloadService2.java"),
    ),
    (
        "javax/jnlp/SingleInstanceListener",
        include_str!("../java/javax/jnlp/SingleInstanceListener.java"),
    ),
    (
        "javax/jnlp/SingleInstanceService",
        include_str!("../java/javax/jnlp/SingleInstanceService.java"),
    ),
    (
        "javax/jnlp/IntegrationService",
        include_str!("../java/javax/jnlp/IntegrationService.java"),
    ),
    (
        "org/ristretto/jnlp/RistrettoJnlpBridge",
        include_str!("../java/org/ristretto/jnlp/RistrettoJnlpBridge.java"),
    ),
    (
        "org/ristretto/jnlp/RistrettoJnlpServiceStub",
        include_str!("../java/org/ristretto/jnlp/RistrettoJnlpServiceStub.java"),
    ),
    (
        "org/ristretto/jnlp/RistrettoJnlpLauncher",
        include_str!("../java/org/ristretto/jnlp/RistrettoJnlpLauncher.java"),
    ),
];

type CompiledClassList = Vec<(String, Vec<u8>)>;

static JNLP_CLASS_CACHE: LazyLock<Mutex<HashMap<PathBuf, CompiledClassList>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Decision callback invoked when a JNLP descriptor requests `<all-permissions/>`.
pub type TrustPromptFn = Arc<dyn Fn(&TrustRequest) -> bool + Send + Sync>;

/// Summary presented to the user or custom trust prompt before granting `<all-permissions/>`.
#[derive(Clone, Debug)]
pub struct TrustRequest {
    /// Application title.
    pub title: String,
    /// Vendor string (if specified).
    pub vendor: Option<String>,
    /// Codebase URL (if specified).
    pub codebase: Option<String>,
    /// Whether all JAR archives passed `ristretto_jarsigner` cryptographic verification.
    pub jars_verified: bool,
}

/// Configuration for [`JavaWebStart`] launches.
#[derive(Clone, Default)]
#[expect(clippy::struct_excessive_bools)]
pub struct JavaWsLaunchOptions {
    /// Target Java version (`"8"`, `"11"`, `"17"`, `"21"`, `"25"`).
    pub java_version: Option<String>,
    /// Explicit JDK home directory (required on WASI or custom JDKs).
    pub java_home: Option<PathBuf>,
    /// Local cache directory (defaults to `~/.ristretto/javaws/cache`).
    pub cache_dir: Option<PathBuf>,
    /// Base directory for local relative JARs and extension JNLPs.
    pub base_dir: Option<PathBuf>,
    /// Additional local classpath entries.
    pub extra_class_path: Vec<PathBuf>,
    /// Additional in-memory classpath entries (e.g. browser uploads).
    pub memory_class_path: Vec<ClassPathEntry>,
    /// Additional JVM system properties.
    pub system_properties: HashMap<String, String>,
    /// Optional custom [`DisplayBackend`].
    pub display_backend: Option<Arc<dyn DisplayBackend>>,
    /// Run in offline mode (`-offline`).
    pub offline: bool,
    /// Allow remote HTTP/HTTPS resource downloads (disabled by default for local-only safety).
    pub allow_remote_fetch: bool,
    /// Suppress splash screen (`-Xnosplash`).
    pub no_splash: bool,
    /// Trust all applications and bypass sandbox / signature prompts (`-Xtrustall` / `--no-sandbox`).
    pub trust_all: bool,
    /// Optional override for `<jnlp codebase="...">`.
    pub codebase_override: Option<String>,
    /// Optional custom trust callback for `<all-permissions/>`.
    pub trust_prompt: Option<TrustPromptFn>,
}

impl std::fmt::Debug for JavaWsLaunchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JavaWsLaunchOptions")
            .field("java_version", &self.java_version)
            .field("java_home", &self.java_home)
            .field("cache_dir", &self.cache_dir)
            .field("base_dir", &self.base_dir)
            .field("extra_class_path", &self.extra_class_path)
            .field("memory_class_path_len", &self.memory_class_path.len())
            .field("system_properties", &self.system_properties)
            .field("display_backend", &self.display_backend.is_some())
            .field("offline", &self.offline)
            .field("allow_remote_fetch", &self.allow_remote_fetch)
            .field("no_splash", &self.no_splash)
            .field("trust_all", &self.trust_all)
            .field("codebase_override", &self.codebase_override)
            .field("trust_prompt", &self.trust_prompt.is_some())
            .finish()
    }
}

/// Result of launching a JNLP descriptor.
#[derive(Debug)]
pub enum JavaWsSession {
    /// `<application-desc>` or `<installer-desc>` launched inside a Ristretto [`VM`].
    Application {
        descriptor: JnlpDescriptor,
        vm: Arc<VM>,
    },
    /// `<applet-desc>` launched via [`AppletViewer`].
    Applet {
        descriptor: JnlpDescriptor,
        viewer: AppletViewer,
    },
    /// `<component-desc/>` resolved as a reusable extension library.
    Component { descriptor: JnlpDescriptor },
}

impl JavaWsSession {
    /// Returns the underlying [`VM`], if this session launched an application or applet.
    #[must_use]
    pub fn vm(&self) -> Option<&Arc<VM>> {
        match self {
            Self::Application { vm, .. } => Some(vm),
            Self::Applet { viewer, .. } => Some(viewer.vm()),
            Self::Component { .. } => None,
        }
    }
}

/// Compiles the clean-room `javax.jnlp.*` and `org.ristretto.jnlp.*` Java sources against
/// `java_home` via `ristretto_compiler`, returning an in-memory [`ClassPathEntry`].
///
/// # Errors
/// Returns [`JavaWsError::Compiler`] if compilation fails.
pub async fn compile_jnlp_runtime_classes(java_home: &Path) -> Result<ClassPathEntry> {
    let cached = JNLP_CLASS_CACHE.lock().get(java_home).cloned();
    let classes = if let Some(c) = cached {
        c
    } else {
        let mut options = CompilerOptions {
            java_home: Some(java_home.to_path_buf()),
            source_version: SourceVersion::Java8,
            target_version: TargetVersion(SourceVersion::Java8),
            use_default_class_path: false,
            nowarn: true,
            ..CompilerOptions::default()
        };
        options.lint.none = true;
        let compiler = Compiler::new(options).map_err(|e| JavaWsError::Compiler(e.to_string()))?;

        let units: Vec<SourceUnit> = JNLP_SOURCES
            .iter()
            .map(|&(name, src)| SourceUnit::from_class_name(name, src))
            .collect();
        let output = compiler
            .compile_sources(&units)
            .map_err(|e| JavaWsError::Compiler(e.to_string()))?;
        let collected: Vec<(String, Vec<u8>)> = output.classes.into_iter().collect();
        JNLP_CLASS_CACHE
            .lock()
            .insert(java_home.to_path_buf(), collected.clone());
        collected
    };

    let mem = ristretto_classloader::Memory::new("ristretto-jnlp-runtime");
    for (_name, bytes) in &classes {
        mem.add_class(bytes).await?;
    }
    Ok(ClassPathEntry::Memory(mem))
}

/// Java Web Start launcher.
#[derive(Debug)]
pub struct JavaWebStart;

impl JavaWebStart {
    /// Parses a `.jnlp` file from disk and launches it.
    ///
    /// # Errors
    /// Returns an error if XML parsing, resource resolution, security verification, or launch fails.
    pub async fn launch_file(
        path: &Path,
        mut options: JavaWsLaunchOptions,
    ) -> Result<JavaWsSession> {
        let desc = parse_jnlp_file(path)?;
        let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if options.base_dir.is_none() {
            options.base_dir = abs.parent().map(Path::to_path_buf);
        }
        Self::launch_descriptor(desc, options).await
    }

    /// Parses raw JNLP XML and launches it.
    ///
    /// # Errors
    /// Returns an error if XML parsing, resource resolution, security verification, or launch fails.
    pub async fn launch_xml(xml: &str, options: JavaWsLaunchOptions) -> Result<JavaWsSession> {
        let desc = parse_jnlp(xml)?;
        Self::launch_descriptor(desc, options).await
    }

    /// Launches a parsed [`JnlpDescriptor`].
    ///
    /// # Errors
    /// Returns an error if resource resolution, signature verification, or VM launch fails.
    #[expect(clippy::too_many_lines)]
    pub async fn launch_descriptor(
        mut desc: JnlpDescriptor,
        options: JavaWsLaunchOptions,
    ) -> Result<JavaWsSession> {
        if let Some(cb) = &options.codebase_override {
            desc.codebase = Some(cb.clone());
        }

        let cache_root = options
            .cache_dir
            .clone()
            .unwrap_or_else(JnlpCache::default_root);
        let cache = JnlpCache::new(cache_root, options.offline, options.allow_remote_fetch);

        let (os_name, arch_name, locale_name) = current_platform_triple();

        // Optional splash screen while resolving JARs & extensions.
        let splash_win = if options.no_splash {
            None
        } else {
            options
                .display_backend
                .as_ref()
                .and_then(|backend| create_splash_window(&desc, backend.as_ref()))
        };

        // Collect all JARs, native libs, properties, and cached parts recursively across extensions.
        let mut jar_paths = Vec::new();
        let mut main_jar_path: Option<PathBuf> = None;
        let mut native_dirs = Vec::new();
        let mut jnlp_props = HashMap::new();
        let mut cached_parts = Vec::new();
        let mut visited_exts = HashSet::new();

        collect_resources_recursive(
            &desc,
            &cache,
            options.base_dir.as_deref(),
            &os_name,
            &arch_name,
            &locale_name,
            &mut jar_paths,
            &mut main_jar_path,
            &mut native_dirs,
            &mut jnlp_props,
            &mut cached_parts,
            &mut visited_exts,
        )
        .await?;

        // Close splash screen once resources are resolved.
        if let (Some(wid), Some(backend)) = (splash_win, options.display_backend.as_ref()) {
            let _ = backend.destroy_window(wid);
        }

        // Security & signature verification for <all-permissions/> / <j2ee-application-client-permissions/>.
        let grant_unrestricted = if options.trust_all {
            true
        } else {
            match desc.security {
                JnlpSecurity::Sandbox => false,
                JnlpSecurity::AllPermissions | JnlpSecurity::J2eeApplicationClientPermissions => {
                    #[cfg(not(target_family = "wasm"))]
                    let verified = if jar_paths.is_empty() {
                        false
                    } else {
                        verify_jars(&jar_paths, options.java_version.as_deref()).await
                    };
                    #[cfg(target_family = "wasm")]
                    let verified = false;

                    let info = desc.active_information(&os_name, &arch_name, &locale_name);
                    let req = TrustRequest {
                        title: desc.display_title(),
                        vendor: info.and_then(|i| i.vendor.clone()),
                        codebase: desc.codebase.clone(),
                        jars_verified: verified,
                    };
                    let approved = if let Some(prompt) = &options.trust_prompt {
                        prompt(&req)
                    } else {
                        verified
                    };
                    if !approved {
                        return Err(JavaWsError::SecurityDenied(format!(
                            "`{}` requested elevated permissions (verified={verified}) and was not trusted",
                            req.title
                        )));
                    }
                    true
                }
            }
        };

        let resolved_home = resolve_java_home(&options).await?;
        let jnlp_runtime = compile_jnlp_runtime_classes(&resolved_home).await?;

        // Merge JNLP properties + user properties + java.library.path.
        let mut merged_props = jnlp_props;
        for (k, v) in &options.system_properties {
            merged_props.insert(k.clone(), v.clone());
        }
        if !native_dirs.is_empty() {
            let joined = std::env::join_paths(&native_dirs)
                .map_or_default(|s| s.to_string_lossy().into_owned());
            if !joined.is_empty() {
                merged_props.insert("java.library.path".to_string(), joined);
            }
        }

        // Dispatch based on launch descriptor type.
        match &desc.launch {
            JnlpLaunchDesc::Component => Ok(JavaWsSession::Component { descriptor: desc }),
            JnlpLaunchDesc::Applet {
                main_class,
                name,
                document_base,
                width,
                height,
                parameters,
            } => {
                let mut applet_desc = AppletDescriptor::for_class(main_class, *width, *height);
                applet_desc.name = Some(name.clone());
                applet_desc.codebase.clone_from(&desc.codebase);
                applet_desc.parameters.clone_from(parameters);

                let mut extra_cp = options.extra_class_path.clone();
                extra_cp.extend(jar_paths.iter().cloned());
                let mut mem_cp = vec![jnlp_runtime];
                mem_cp.extend(options.memory_class_path.iter().cloned());

                let applet_opts = AppletLaunchOptions {
                    java_version: options.java_version.clone(),
                    java_home: Some(resolved_home),
                    extra_class_path: extra_cp,
                    memory_class_path: mem_cp,
                    system_properties: merged_props,
                    display_backend: options.display_backend.clone(),
                    no_sandbox: grant_unrestricted,
                    allow_codebase_network: options.allow_remote_fetch,
                    exit_on_last_close: false,
                    document_base: document_base.clone().or_else(|| desc.codebase.clone()),
                    base_dir: options.base_dir.clone(),
                };
                let viewer = AppletViewer::launch_descriptors(&[applet_desc], applet_opts).await?;
                // Also initialize javax.jnlp.ServiceManager inside the applet VM!
                init_jnlp_services_in_vm(
                    viewer.vm(),
                    desc.codebase.as_deref().unwrap_or(""),
                    options.offline,
                    &cached_parts,
                )
                .await?;
                Ok(JavaWsSession::Applet {
                    descriptor: desc,
                    viewer,
                })
            }
            JnlpLaunchDesc::Application { main_class, .. }
            | JnlpLaunchDesc::Installer { main_class } => {
                let args = match &desc.launch {
                    JnlpLaunchDesc::Application { arguments, .. } => arguments.clone(),
                    _ => Vec::new(),
                };
                let resolved_main = main_class
                    .clone()
                    .or_else(|| {
                        main_jar_path
                            .as_deref()
                            .or_else(|| jar_paths.first().map(PathBuf::as_path))
                            .and_then(read_jar_main_class)
                    })
                    .ok_or_else(|| {
                        JavaWsError::InvalidDescriptor(
                            "missing main-class in <application-desc> and JAR manifest".to_string(),
                        )
                    })?;

                let mut cp_entries = vec![jnlp_runtime];
                cp_entries.extend(options.memory_class_path.iter().cloned());
                for p in &options.extra_class_path {
                    cp_entries.push(ClassPathEntry::new(p.as_os_str()));
                }
                for p in &jar_paths {
                    cp_entries.push(ClassPathEntry::new(p.as_os_str()));
                }

                let mut builder = ConfigurationBuilder::new()
                    .class_path(ClassPath::new(cp_entries))
                    .java_home(resolved_home.clone());
                #[cfg(target_family = "wasm")]
                {
                    builder = builder
                        .interpreted(true)
                        .add_system_property("os.name", "Linux")
                        .add_system_property("user.home", "/tmp")
                        .add_system_property("java.io.tmpdir", "/tmp")
                        .add_system_property("java.security.egd", "file:/dev/urandom")
                        .add_system_property(
                            "java.util.concurrent.ForkJoinPool.common.parallelism",
                            "0",
                        );
                }
                if let Some(backend) = &options.display_backend {
                    builder = builder.display_backend(backend.clone());
                }
                for (k, v) in &merged_props {
                    builder = builder.add_system_property(k.clone(), v.clone());
                }

                if !grant_unrestricted {
                    let origin = desc
                        .codebase
                        .as_deref()
                        .and_then(extract_host)
                        .filter(|_| options.allow_remote_fetch);
                    let policy = SandboxPolicy::sandboxed(origin, None);
                    policy.allow_read_path(&resolved_home);
                    policy.allow_system_font_paths();
                    if let Some(base) = &options.base_dir {
                        policy.allow_read_path(base);
                    }
                    policy.allow_read_path(cache.root());
                    for p in &jar_paths {
                        policy.allow_read_path(p);
                    }
                    for p in &options.extra_class_path {
                        policy.allow_read_path(p);
                    }
                    builder = builder.sandbox_policy(Arc::new(policy));
                }

                let vm = VM::new(builder.build()?).await?;
                launch_application_in_vm(
                    &vm,
                    desc.codebase.as_deref().unwrap_or(""),
                    options.offline,
                    &cached_parts,
                    &resolved_main,
                    &args,
                )
                .await?;
                Ok(JavaWsSession::Application {
                    descriptor: desc,
                    vm,
                })
            }
        }
    }
}

fn create_splash_window(
    desc: &JnlpDescriptor,
    backend: &dyn DisplayBackend,
) -> Option<ristretto_types::WindowId> {
    if !backend.is_headful() {
        return None;
    }
    let cfg = WindowConfig {
        title: desc.display_title(),
        width: 360,
        height: 140,
        kind: WindowKind::Popup,
        decorated: false,
        visible: true,
        ..WindowConfig::default()
    };
    let wid = backend.create_window(cfg).ok()?;
    backend.with_surface_mut(wid, &mut |pixels, w, h| {
        for y in 0..h {
            let color = if y < 36 { 0xFF_1E_3A_5F } else { 0xFF_F4_F6_F9 };
            for x in 0..w {
                let idx = (y as usize) * (w as usize) + (x as usize);
                if let Some(slot) = pixels.get_mut(idx) {
                    *slot = color;
                }
            }
        }
    });
    backend.mark_dirty(wid, None);
    backend.flush(Some(wid));
    Some(wid)
}

#[expect(clippy::too_many_arguments)]
#[async_recursion::async_recursion]
async fn collect_resources_recursive(
    desc: &JnlpDescriptor,
    cache: &JnlpCache,
    base_dir: Option<&Path>,
    os: &str,
    arch: &str,
    locale: &str,
    jar_paths: &mut Vec<PathBuf>,
    main_jar_path: &mut Option<PathBuf>,
    native_dirs: &mut Vec<PathBuf>,
    properties: &mut HashMap<String, String>,
    cached_parts: &mut Vec<String>,
    visited_exts: &mut HashSet<String>,
) -> Result<()> {
    for res in desc.matching_resources(os, arch, locale) {
        for (k, v) in &res.properties {
            properties.insert(k.clone(), v.clone());
        }
        for jar in &res.jars {
            if jar.href.is_empty() {
                continue;
            }
            if let Some(part) = &jar.part {
                cached_parts.push(part.clone());
            }
            cached_parts.push(jar.href.clone());
            if let Ok(path) = cache
                .resolve_resource(
                    &jar.href,
                    jar.version.as_deref(),
                    desc.codebase.as_deref(),
                    base_dir,
                )
                .await
            {
                if jar.main && main_jar_path.is_none() {
                    *main_jar_path = Some(path.clone());
                }
                if !jar_paths.contains(&path) {
                    jar_paths.push(path);
                }
            }
        }
        for nlib in &res.nativelibs {
            if nlib.href.is_empty() {
                continue;
            }
            if let Ok(jar_path) = cache
                .resolve_resource(
                    &nlib.href,
                    nlib.version.as_deref(),
                    desc.codebase.as_deref(),
                    base_dir,
                )
                .await
                && let Ok(dir) = cache.extract_nativelib(&jar_path)
                && !native_dirs.contains(&dir)
            {
                native_dirs.push(dir);
            }
        }
        for ext in &res.extensions {
            if ext.href.is_empty() || !visited_exts.insert(ext.href.clone()) {
                continue;
            }
            let ext_path = cache
                .resolve_resource(
                    &ext.href,
                    ext.version.as_deref(),
                    desc.codebase.as_deref(),
                    base_dir,
                )
                .await?;
            let ext_desc = parse_jnlp_file(&ext_path)?;
            let ext_base = ext_path.parent().or(base_dir);
            collect_resources_recursive(
                &ext_desc,
                cache,
                ext_base,
                os,
                arch,
                locale,
                jar_paths,
                main_jar_path,
                native_dirs,
                properties,
                cached_parts,
                visited_exts,
            )
            .await?;
        }
    }
    Ok(())
}

async fn init_jnlp_services_in_vm(
    vm: &Arc<VM>,
    codebase: &str,
    offline: bool,
    cached_parts: &[String],
) -> Result<()> {
    let cb_val = vm.to_object(&codebase).await?;
    let parts_arr = vm.to_string_array(cached_parts).await?;
    vm.invoke(
        "org/ristretto/jnlp/RistrettoJnlpLauncher",
        "initServices(Ljava/lang/String;Z[Ljava/lang/String;)V",
        &[cb_val, Value::from(offline), parts_arr],
    )
    .await?;
    Ok(())
}

async fn launch_application_in_vm(
    vm: &Arc<VM>,
    codebase: &str,
    offline: bool,
    cached_parts: &[String],
    main_class: &str,
    args: &[String],
) -> Result<()> {
    let cb_val = vm.to_object(&codebase).await?;
    let parts_arr = vm.to_string_array(cached_parts).await?;
    let main_val = vm.to_object(&main_class).await?;
    let args_arr = vm.to_string_array(args).await?;
    vm.invoke(
        "org/ristretto/jnlp/RistrettoJnlpLauncher",
        "launchApplication(Ljava/lang/String;Z[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;)V",
        &[cb_val, Value::from(offline), parts_arr, main_val, args_arr],
    )
    .await?;
    Ok(())
}

fn read_jar_main_class(jar_path: &Path) -> Option<String> {
    let file = std::fs::File::open(jar_path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut entry = archive.by_name("META-INF/MANIFEST.MF").ok()?;
    let mut content = String::new();
    std::io::Read::read_to_string(&mut entry, &mut content).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Main-Class:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(not(target_family = "wasm"))]
async fn resolve_java_home(options: &JavaWsLaunchOptions) -> Result<PathBuf> {
    if let Some(home) = &options.java_home {
        return Ok(home.clone());
    }
    let ver = options
        .java_version
        .as_deref()
        .unwrap_or(ristretto_classloader::DEFAULT_JAVA_VERSION);
    let (home, _, _) = ristretto_classloader::runtime::version_class_loader(ver).await?;
    Ok(home)
}

#[cfg(target_family = "wasm")]
fn resolve_java_home(options: &JavaWsLaunchOptions) -> std::future::Ready<Result<PathBuf>> {
    let home = options
        .java_home
        .clone()
        .unwrap_or_else(|| PathBuf::from("/jdk"));
    std::future::ready(Ok(home))
}

fn current_platform_triple() -> (String, String, String) {
    let os = match std::env::consts::OS {
        "macos" => "Mac OS X",
        "windows" => "Windows",
        _ => "Linux",
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "aarch64",
        other => other,
    };
    let locale = std::env::var("LANG")
        .ok()
        .and_then(|s| s.split('.').next().map(ToString::to_string))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "en_US".to_string());
    (os.to_string(), arch.to_string(), locale)
}

fn extract_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next()?.split(':').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

#[cfg(not(target_family = "wasm"))]
async fn verify_jars(jars: &[PathBuf], java_version: Option<&str>) -> bool {
    let mut builder = ConfigurationBuilder::new();
    if let Some(ver) = java_version {
        builder = builder.java_version(ver);
    }
    let Ok(config) = builder.build() else {
        return false;
    };
    let Ok(signer) = ristretto_jarsigner::JarSigner::new(config).await else {
        return false;
    };
    let mut ok = true;
    for jar in jars {
        let opts = ristretto_jarsigner::VerifyOptions::new(jar);
        if signer.verify(&opts).await.is_err() {
            ok = false;
            break;
        }
    }
    let _ = signer.shutdown().await;
    ok
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    #[expect(clippy::unwrap_in_result)]
    fn options_debug_extract_host_platform_and_manifest() -> Result<()> {
        let opts = JavaWsLaunchOptions::default();
        let dbg = format!("{opts:?}");
        assert!(dbg.contains("JavaWsLaunchOptions"));
        assert!(dbg.contains("memory_class_path_len"));

        assert_eq!(
            extract_host("https://example.org:8443/app/test.jnlp").as_deref(),
            Some("example.org")
        );
        assert_eq!(
            extract_host("http://localhost/demo").as_deref(),
            Some("localhost")
        );
        assert_eq!(extract_host("http:///empty"), None);
        assert_eq!(extract_host("file:///tmp/app.jnlp"), None);

        let (os, arch, locale) = current_platform_triple();
        assert_ne!(os, "");
        assert_ne!(arch, "");
        assert_ne!(locale, "");

        // Headless splash returns None; VirtualDisplayBackend splash creates and paints
        let desc = JnlpDescriptor::default();
        assert!(create_splash_window(&desc, &ristretto_types::HeadlessDisplayBackend).is_none());
        let vdb = ristretto_vm::VirtualDisplayBackend::new(640, 480);
        let wid = create_splash_window(&desc, &vdb);
        assert!(wid.is_some());
        if let Some(w) = wid {
            let _ = vdb.destroy_window(w);
        }

        // read_jar_main_class cases
        #[cfg(target_family = "wasm")]
        let tmp =
            tempfile::tempdir_in(std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string()))?;
        #[cfg(not(target_family = "wasm"))]
        let tmp = tempfile::tempdir()?;
        assert_eq!(read_jar_main_class(&tmp.path().join("missing.jar")), None);

        let jar_ok = tmp.path().join("ok.jar");
        {
            let f = std::fs::File::create(&jar_ok)?;
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default(),
            )
            .expect("start ok manifest");
            zw.write_all(b"Manifest-Version: 1.0\r\nMain-Class: com.example.Main\r\n")?;
            zw.finish().expect("finish ok.jar");
        }
        assert_eq!(
            read_jar_main_class(&jar_ok).as_deref(),
            Some("com.example.Main")
        );

        let jar_blank = tmp.path().join("blank.jar");
        {
            let f = std::fs::File::create(&jar_blank)?;
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default(),
            )
            .expect("start blank manifest");
            zw.write_all(b"Manifest-Version: 1.0\r\nMain-Class:   \r\n")?;
            zw.finish().expect("finish blank.jar");
        }
        assert_eq!(read_jar_main_class(&jar_blank), None);
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn collect_resources_recursive_and_component_launch() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let tmp =
            tempfile::tempdir_in(std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string()))?;
        #[cfg(not(target_family = "wasm"))]
        let tmp = tempfile::tempdir()?;
        let base = tmp.path();

        // Create local app.jar, ext.jar, native.jar, and ext.jnlp (which references itself to test cycle guard)
        let app_jar = base.join("app.jar");
        std::fs::write(
            &app_jar,
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        )?;
        let ext_jar = base.join("ext.jar");
        std::fs::write(
            &ext_jar,
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        )?;

        let native_jar = base.join("native.jar");
        {
            let f = std::fs::File::create(&native_jar)?;
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("libfoo.so", zip::write::SimpleFileOptions::default())
                .expect("start libfoo.so");
            zw.write_all(b"so")?;
            zw.finish().expect("finish native.jar");
        }

        let ext_jnlp = base.join("ext.jnlp");
        std::fs::write(
            &ext_jnlp,
            r#"<jnlp>
                <resources>
                    <jar href="ext.jar"/>
                    <jar href="app.jar"/>
                    <jar href=""/>
                    <nativelib href=""/>
                    <extension href=""/>
                    <extension href="ext.jnlp"/>
                    <property name="ext.prop" value="from-ext"/>
                </resources>
                <component-desc/>
            </jnlp>"#,
        )?;

        let main_jnlp = base.join("main.jnlp");
        std::fs::write(
            &main_jnlp,
            r#"<jnlp>
                <information><title>Component Host</title></information>
                <resources>
                    <jar href="app.jar" main="true" part="core"/>
                    <jar href="missing.jar"/>
                    <nativelib href="native.jar"/>
                    <nativelib href="missing-native.jar"/>
                    <extension href="ext.jnlp"/>
                </resources>
                <component-desc/>
            </jnlp>"#,
        )?;

        let (java_home, _, _) = ristretto_classloader::runtime::version_class_loader(
            ristretto_classloader::JAVA_25_VERSION,
        )
        .await?;
        let opts = JavaWsLaunchOptions {
            java_version: Some(ristretto_classloader::JAVA_25_VERSION.to_string()),
            java_home: Some(java_home.clone()),
            cache_dir: Some(base.join("cache")),
            display_backend: Some(Arc::new(ristretto_vm::VirtualDisplayBackend::new(400, 300))),
            codebase_override: Some(format!("file://{}/", base.display())),
            no_splash: false,
            trust_all: true,
            ..JavaWsLaunchOptions::default()
        };
        let session = JavaWebStart::launch_file(&main_jnlp, opts).await?;
        assert!(session.vm().is_none());
        assert!(matches!(session, JavaWsSession::Component { .. }));

        // Missing file error
        assert!(matches!(
            JavaWebStart::launch_file(&base.join("missing.jnlp"), JavaWsLaunchOptions::default())
                .await,
            Err(JavaWsError::Io(_))
        ));

        // Missing main-class in <application-desc/> and JAR manifest
        let no_main_xml = "<jnlp><application-desc/></jnlp>";
        let opts2 = JavaWsLaunchOptions {
            java_version: Some(ristretto_classloader::JAVA_25_VERSION.to_string()),
            java_home: Some(java_home.clone()),
            cache_dir: Some(base.join("cache")),
            no_splash: true,
            ..JavaWsLaunchOptions::default()
        };
        let res = JavaWebStart::launch_xml(no_main_xml, opts2).await;
        assert!(matches!(res, Err(JavaWsError::InvalidDescriptor(_))));

        // Missing main-class in <installer-desc/> hits Installer branch and returns InvalidDescriptor
        let no_main_installer = "<jnlp><installer-desc/></jnlp>";
        let opts_inst = JavaWsLaunchOptions {
            java_version: Some(ristretto_classloader::JAVA_25_VERSION.to_string()),
            java_home: Some(java_home.clone()),
            cache_dir: Some(base.join("cache")),
            no_splash: true,
            ..JavaWsLaunchOptions::default()
        };
        let inst_res = JavaWebStart::launch_xml(no_main_installer, opts_inst).await;
        assert!(matches!(inst_res, Err(JavaWsError::InvalidDescriptor(_))));

        // J2EE permissions with corrupt JAR and no trust_prompt -> verify_jars fails -> SecurityDenied
        let corrupt_jar = base.join("corrupt.jar");
        std::fs::write(&corrupt_jar, b"not a zip archive")?;
        let j2ee_xml = r#"<jnlp>
            <information><title>J2EE</title><vendor>V</vendor></information>
            <security><j2ee-application-client-permissions/></security>
            <resources><jar href="corrupt.jar"/></resources>
            <component-desc/>
        </jnlp>"#;
        let opts3 = JavaWsLaunchOptions {
            java_version: Some(ristretto_classloader::JAVA_25_VERSION.to_string()),
            java_home: Some(java_home.clone()),
            cache_dir: Some(base.join("cache")),
            base_dir: Some(base.to_path_buf()),
            no_splash: true,
            ..JavaWsLaunchOptions::default()
        };
        let denied = JavaWebStart::launch_xml(j2ee_xml, opts3).await;
        assert!(matches!(denied, Err(JavaWsError::SecurityDenied(_))));

        // AllPermissions with no JARs + trust_prompt approving -> Component session succeeds.
        let approved_xml = "<jnlp>
            <information><title>Approved</title></information>
            <security><all-permissions/></security>
            <component-desc/>
        </jnlp>";
        let mut opts_ok = JavaWsLaunchOptions {
            java_version: Some(ristretto_classloader::JAVA_25_VERSION.to_string()),
            java_home: Some(java_home),
            cache_dir: Some(base.join("cache")),
            no_splash: true,
            trust_prompt: Some(Arc::new(|req| {
                req.title == "Approved" && !req.jars_verified
            })),
            ..JavaWsLaunchOptions::default()
        };
        opts_ok
            .system_properties
            .insert("jnlp.custom".to_string(), "1".to_string());
        let approved_session = JavaWebStart::launch_xml(approved_xml, opts_ok).await?;
        assert!(matches!(approved_session, JavaWsSession::Component { .. }));

        // compile_jnlp_runtime_classes error on nonexistent jdk
        let bad = compile_jnlp_runtime_classes(&base.join("nonexistent-jdk")).await;
        assert!(matches!(bad, Err(JavaWsError::Compiler(_))));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn resolve_java_home_and_verify_jars_helpers() -> Result<()> {
        let opts = JavaWsLaunchOptions {
            java_version: Some(ristretto_classloader::JAVA_25_VERSION.to_string()),
            ..JavaWsLaunchOptions::default()
        };
        let home = resolve_java_home(&opts).await?;
        assert!(home.exists());

        assert!(verify_jars(&[], Some(ristretto_classloader::JAVA_25_VERSION)).await);
        let tmp = tempfile::tempdir()?;
        assert!(
            !verify_jars(
                &[tmp.path().join("missing.jar")],
                Some(ristretto_classloader::JAVA_25_VERSION),
            )
            .await
        );
        Ok(())
    }
}
