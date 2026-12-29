//! Clean-room applet harness compilation, archive verification, and VM launcher.

use crate::error::{AppletViewerError, Result};
use crate::html::{AppletDescriptor, parse_html, parse_html_file};
use parking_lot::Mutex;
use ristretto_classloader::{ClassPath, ClassPathEntry, Value};
use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit, SourceVersion, TargetVersion};
use ristretto_types::{DisplayBackend, SandboxPolicy};
use ristretto_vm::{ConfigurationBuilder, VM};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

const JS_EXCEPTION_JAVA: &str = include_str!("../java/netscape/javascript/JSException.java");
const JS_OBJECT_JAVA: &str = include_str!("../java/netscape/javascript/JSObject.java");
const APPLET_BRIDGE_JAVA: &str =
    include_str!("../java/org/ristretto/applet/RistrettoAppletBridge.java");
const APPLET_CONTEXT_JAVA: &str =
    include_str!("../java/org/ristretto/applet/RistrettoAppletContext.java");
const APPLET_STUB_JAVA: &str =
    include_str!("../java/org/ristretto/applet/RistrettoAppletStub.java");
const APPLET_FRAME_JAVA: &str =
    include_str!("../java/org/ristretto/applet/RistrettoAppletViewerFrame.java");

type CompiledClassList = Vec<(String, Vec<u8>)>;

static RUNTIME_CLASS_CACHE: LazyLock<Mutex<HashMap<PathBuf, CompiledClassList>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Launch configuration for [`AppletViewer`].
#[derive(Clone, Debug, Default)]
pub struct AppletLaunchOptions {
    /// Target Java version (e.g. `"25"`, `"21"`, `"17"`, `"11"`, `"8"`). Uses default if `None`.
    pub java_version: Option<String>,
    /// Explicit JDK home directory (required on WASI or custom JDK installations).
    pub java_home: Option<PathBuf>,
    /// Additional classpath entries (directories or JARs) for applet classes.
    pub extra_class_path: Vec<PathBuf>,
    /// Additional in-memory classpath entries (e.g. browser-uploaded or compiled applet classes).
    pub memory_class_path: Vec<ClassPathEntry>,
    /// Additional JVM system properties (`-Dkey=value`).
    pub system_properties: HashMap<String, String>,
    /// Optional custom [`DisplayBackend`] (e.g. `VirtualDisplayBackend` or `HostBridgeDisplayBackend`).
    pub display_backend: Option<Arc<dyn DisplayBackend>>,
    /// Disable VM sandbox enforcement (`--no-sandbox` / `-Xtrustall`).
    pub no_sandbox: bool,
    /// Allow network connections to the codebase origin even while sandboxed.
    pub allow_codebase_network: bool,
    /// Whether closing the last applet frame calls `System.exit(0)`.
    pub exit_on_last_close: bool,
    /// Document base URL string (auto-derived from HTML path or working directory if `None`).
    pub document_base: Option<String>,
    /// Base directory for resolving local relative `codebase` and `archive` paths.
    pub base_dir: Option<PathBuf>,
}

/// Compiles the clean-room `netscape.javascript.*` and `org.ristretto.applet.*` runtime classes.
///
/// Sources are compiled against `java_home` using `ristretto_compiler` and returned as an
/// in-memory [`ClassPathEntry`]. Results are cached per `java_home`.
///
/// # Errors
/// Returns [`AppletViewerError::Compiler`] if compilation fails or [`AppletViewerError::ClassLoader`]
/// if an emitted class file cannot be indexed.
pub async fn compile_applet_runtime_classes(java_home: &Path) -> Result<ClassPathEntry> {
    let compiled_classes = {
        let cache = RUNTIME_CLASS_CACHE.lock();
        cache.get(java_home).cloned()
    };

    let classes = if let Some(cached) = compiled_classes {
        cached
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
        let compiler =
            Compiler::new(options).map_err(|e| AppletViewerError::Compiler(e.to_string()))?;

        let units = vec![
            SourceUnit::from_class_name("netscape/javascript/JSException", JS_EXCEPTION_JAVA),
            SourceUnit::from_class_name("netscape/javascript/JSObject", JS_OBJECT_JAVA),
            SourceUnit::from_class_name(
                "org/ristretto/applet/RistrettoAppletBridge",
                APPLET_BRIDGE_JAVA,
            ),
            SourceUnit::from_class_name(
                "org/ristretto/applet/RistrettoAppletContext",
                APPLET_CONTEXT_JAVA,
            ),
            SourceUnit::from_class_name(
                "org/ristretto/applet/RistrettoAppletStub",
                APPLET_STUB_JAVA,
            ),
            SourceUnit::from_class_name(
                "org/ristretto/applet/RistrettoAppletViewerFrame",
                APPLET_FRAME_JAVA,
            ),
        ];

        let output = compiler
            .compile_sources(&units)
            .map_err(|e| AppletViewerError::Compiler(e.to_string()))?;

        let collected: Vec<(String, Vec<u8>)> = output.classes.into_iter().collect();
        RUNTIME_CLASS_CACHE
            .lock()
            .insert(java_home.to_path_buf(), collected.clone());
        collected
    };

    let mem = ristretto_classloader::Memory::new("ristretto-applet-runtime");
    for (_name, bytes) in &classes {
        mem.add_class(bytes).await?;
    }
    Ok(ClassPathEntry::Memory(mem))
}

/// A live Ristretto `AppletViewer` session hosting one or more Java applets inside a [`VM`].
#[derive(Debug)]
pub struct AppletViewer {
    vm: Arc<VM>,
    frames: Vec<Value>,
}

impl AppletViewer {
    /// Parses an HTML file and launches all discovered applets inside a Ristretto VM.
    ///
    /// # Errors
    /// Returns an error if the HTML cannot be read, contains no applet tags, or the VM fails.
    pub async fn launch_html_file(path: &Path, mut options: AppletLaunchOptions) -> Result<Self> {
        let applets = parse_html_file(path)?;
        if applets.is_empty() {
            return Err(AppletViewerError::NoAppletsFound(
                path.display().to_string(),
            ));
        }
        let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if options.base_dir.is_none() {
            options.base_dir = abs.parent().map(Path::to_path_buf);
        }
        if options.document_base.is_none() {
            options.document_base = Some(path_to_file_url(&abs));
        }
        Self::launch_descriptors(&applets, options).await
    }

    /// Parses raw HTML content and launches all discovered applets.
    ///
    /// # Errors
    /// Returns an error if no applet tags exist or the VM fails to launch.
    pub async fn launch_html(html: &str, options: AppletLaunchOptions) -> Result<Self> {
        let applets = parse_html(html);
        if applets.is_empty() {
            return Err(AppletViewerError::NoAppletsFound(
                "<inline html>".to_string(),
            ));
        }
        Self::launch_descriptors(&applets, options).await
    }

    /// Launches one or more [`AppletDescriptor`]s inside a single configured Ristretto VM.
    ///
    /// # Errors
    /// Returns an error if runtime compilation, VM startup, or applet instantiation fails.
    pub async fn launch_descriptors(
        descriptors: &[AppletDescriptor],
        options: AppletLaunchOptions,
    ) -> Result<Self> {
        if descriptors.is_empty() {
            return Err(AppletViewerError::NoAppletsFound(
                "<descriptors>".to_string(),
            ));
        }

        // Resolve JDK home first so ristretto_compiler targets the exact same JDK.
        let resolved_home = resolve_java_home(&options).await?;
        let runtime_entry = compile_applet_runtime_classes(&resolved_home).await?;

        let base_dir = options
            .base_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let (cp_entries, jar_paths) = collect_classpath_and_jars(descriptors, &options, &base_dir);

        // Check JAR signatures if signed; otherwise enforce SandboxPolicy unless overridden.
        #[cfg(not(target_family = "wasm"))]
        let trusted =
            if !options.no_sandbox && !jar_paths.is_empty() && all_jars_have_signatures(&jar_paths)
            {
                verify_jars_with_jarsigner(&jar_paths, options.java_version.as_deref()).await
            } else {
                options.no_sandbox
            };
        #[cfg(target_family = "wasm")]
        let trusted = options.no_sandbox;

        let mut builder = ConfigurationBuilder::new()
            .bootstrap_class_path(ClassPath::new(vec![runtime_entry]))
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
                .add_system_property("java.util.concurrent.ForkJoinPool.common.parallelism", "0");
        }
        if let Some(backend) = &options.display_backend {
            builder = builder.display_backend(backend.clone());
        }
        for (k, v) in &options.system_properties {
            builder = builder.add_system_property(k.clone(), v.clone());
        }

        if !trusted {
            let policy = build_sandbox_policy(&options, &resolved_home, &base_dir, &jar_paths);
            builder = builder.sandbox_policy(policy);
        }

        let config = builder.build()?;
        let vm = VM::new(config).await?;

        let doc_base = options
            .document_base
            .unwrap_or_else(|| path_to_file_url(&base_dir));

        let mut frames = Vec::with_capacity(descriptors.len());
        for desc in descriptors {
            let cb_url = resolve_codebase_url(&base_dir, &doc_base, desc.codebase.as_deref());
            let frame_val =
                launch_single_applet(&vm, desc, &doc_base, &cb_url, options.exit_on_last_close)
                    .await?;
            frames.push(frame_val);
        }

        Ok(Self { vm, frames })
    }

    /// Returns the underlying Ristretto [`VM`].
    #[must_use]
    pub fn vm(&self) -> &Arc<VM> {
        &self.vm
    }

    /// Returns the `RistrettoAppletViewerFrame` Java objects for all launched applets.
    #[must_use]
    pub fn frames(&self) -> &[Value] {
        &self.frames
    }

    /// Invokes `stopApplet()` on every hosted applet frame.
    ///
    /// # Errors
    /// Returns an error if the Java invocation fails.
    pub async fn stop_all(&self) -> Result<()> {
        for frame in &self.frames {
            self.vm
                .invoke(
                    "org/ristretto/applet/RistrettoAppletViewerFrame",
                    "stopApplet()V",
                    std::slice::from_ref(frame),
                )
                .await?;
        }
        Ok(())
    }

    /// Invokes `startApplet()` on every hosted applet frame.
    ///
    /// # Errors
    /// Returns an error if the Java invocation fails.
    pub async fn start_all(&self) -> Result<()> {
        for frame in &self.frames {
            self.vm
                .invoke(
                    "org/ristretto/applet/RistrettoAppletViewerFrame",
                    "startApplet()V",
                    std::slice::from_ref(frame),
                )
                .await?;
        }
        Ok(())
    }

    /// Invokes `destroyApplet()` and disposes every hosted applet frame.
    ///
    /// # Errors
    /// Returns an error if the Java invocation fails.
    pub async fn destroy_all(&self) -> Result<()> {
        for frame in &self.frames {
            self.vm
                .invoke(
                    "org/ristretto/applet/RistrettoAppletViewerFrame",
                    "closeFrame()V",
                    std::slice::from_ref(frame),
                )
                .await?;
        }
        Ok(())
    }
}

async fn launch_single_applet(
    vm: &Arc<VM>,
    desc: &AppletDescriptor,
    doc_base: &str,
    code_base: &str,
    exit_on_last_close: bool,
) -> Result<Value> {
    let code_val = vm.to_object(&desc.normalized_class_name()).await?;
    let obj_val = match &desc.serialized_object {
        Some(s) => vm.to_object(s).await?,
        None => Value::Object(None),
    };
    let name_val = match &desc.name {
        Some(s) => vm.to_object(s).await?,
        None => Value::Object(None),
    };
    let doc_val = vm.to_object(&doc_base).await?;
    let cb_val = vm.to_object(&code_base).await?;
    let tag_val = vm.to_object(&desc.raw_tag).await?;

    let keys: Vec<&str> = desc.parameters.keys().map(String::as_str).collect();
    let vals: Vec<&str> = desc.parameters.values().map(String::as_str).collect();
    let keys_arr = vm.to_string_array(&keys).await?;
    let vals_arr = vm.to_string_array(&vals).await?;

    let frame = vm
        .try_invoke(
            "org/ristretto/applet/RistrettoAppletViewerFrame",
            "launch(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;II[Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;Z)Lorg/ristretto/applet/RistrettoAppletViewerFrame;",
            &[
                code_val,
                obj_val,
                name_val,
                doc_val,
                cb_val,
                Value::Int(desc.width.cast_signed()),
                Value::Int(desc.height.cast_signed()),
                keys_arr,
                vals_arr,
                tag_val,
                Value::from(exit_on_last_close),
            ],
        )
        .await?;
    Ok(frame)
}

fn collect_classpath_and_jars(
    descriptors: &[AppletDescriptor],
    options: &AppletLaunchOptions,
    base_dir: &Path,
) -> (Vec<ClassPathEntry>, Vec<PathBuf>) {
    let mut cp_entries: Vec<ClassPathEntry> = Vec::new();
    cp_entries.extend(options.memory_class_path.iter().cloned());
    for extra in &options.extra_class_path {
        cp_entries.push(ClassPathEntry::new(extra.as_os_str()));
    }

    let mut jar_paths = Vec::new();
    for desc in descriptors {
        let cb_dir = resolve_codebase_dir(base_dir, desc.codebase.as_deref());
        if cb_dir.exists() {
            cp_entries.push(ClassPathEntry::new(cb_dir.as_os_str()));
        }
        for archive in &desc.archives {
            if archive.starts_with("http://") || archive.starts_with("https://") {
                cp_entries.push(ClassPathEntry::new(archive));
            } else {
                let candidate = cb_dir.join(archive);
                let jar_path = if candidate.exists() {
                    candidate
                } else {
                    base_dir.join(archive)
                };
                if jar_path.exists() {
                    jar_paths.push(jar_path.clone());
                    cp_entries.push(ClassPathEntry::new(jar_path.as_os_str()));
                }
            }
        }
    }
    (cp_entries, jar_paths)
}

fn build_sandbox_policy(
    options: &AppletLaunchOptions,
    resolved_home: &Path,
    base_dir: &Path,
    jar_paths: &[PathBuf],
) -> Arc<SandboxPolicy> {
    let origin_host = options
        .document_base
        .as_deref()
        .and_then(extract_url_host)
        .filter(|_| options.allow_codebase_network);
    let policy = SandboxPolicy::sandboxed(origin_host, None);
    policy.allow_read_path(resolved_home);
    policy.allow_read_path(base_dir);
    policy.allow_system_font_paths();
    for p in &options.extra_class_path {
        policy.allow_read_path(p);
    }
    for p in jar_paths {
        policy.allow_read_path(p);
    }
    Arc::new(policy)
}

#[cfg(not(target_family = "wasm"))]
async fn resolve_java_home(options: &AppletLaunchOptions) -> Result<PathBuf> {
    if let Some(home) = &options.java_home {
        return Ok(home.clone());
    }
    let version = options
        .java_version
        .as_deref()
        .unwrap_or(ristretto_classloader::DEFAULT_JAVA_VERSION);
    let (home, _, _) = ristretto_classloader::runtime::version_class_loader(version).await?;
    Ok(home)
}

#[cfg(target_family = "wasm")]
fn resolve_java_home(options: &AppletLaunchOptions) -> std::future::Ready<Result<PathBuf>> {
    let home = options
        .java_home
        .clone()
        .unwrap_or_else(|| PathBuf::from("/jdk"));
    std::future::ready(Ok(home))
}

fn resolve_codebase_dir(base_dir: &Path, codebase: Option<&str>) -> PathBuf {
    let Some(cb) = codebase else {
        return base_dir.to_path_buf();
    };
    if cb.starts_with("http://") || cb.starts_with("https://") {
        return base_dir.to_path_buf();
    }
    if let Some(path_str) = cb.strip_prefix("file://") {
        return PathBuf::from(path_str);
    }
    base_dir.join(cb)
}

fn resolve_codebase_url(base_dir: &Path, doc_base: &str, codebase: Option<&str>) -> String {
    let Some(cb) = codebase else {
        let mut url = path_to_file_url(base_dir);
        if !url.ends_with('/') {
            url.push('/');
        }
        return url;
    };
    if cb.starts_with("http://") || cb.starts_with("https://") || cb.starts_with("file:") {
        let mut s = cb.to_string();
        if !s.ends_with('/') {
            s.push('/');
        }
        return s;
    }
    if doc_base.starts_with("http://") || doc_base.starts_with("https://") {
        let prefix = doc_base
            .rfind('/')
            .and_then(|idx| doc_base.get(..=idx))
            .unwrap_or(doc_base);
        let mut s = format!("{prefix}{cb}");
        if !s.ends_with('/') {
            s.push('/');
        }
        return s;
    }
    let dir = base_dir.join(cb);
    let mut url = path_to_file_url(&dir);
    if !url.ends_with('/') {
        url.push('/');
    }
    url
}

fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

fn extract_url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host_port = rest.split('/').next()?;
    let host = host_port.split(':').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

#[cfg(not(target_family = "wasm"))]
fn all_jars_have_signatures(jars: &[PathBuf]) -> bool {
    jars.iter().all(|path| {
        let Ok(file) = std::fs::File::open(path) else {
            return false;
        };
        let Ok(archive) = zip::ZipArchive::new(file) else {
            return false;
        };
        archive.file_names().any(|n| {
            n.is_ok_and(|name| {
                let in_meta_inf = name
                    .as_bytes()
                    .get(..9)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"META-INF/"));
                let is_sig = Path::new(name.as_ref()).extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("sf")
                        || ext.eq_ignore_ascii_case("rsa")
                        || ext.eq_ignore_ascii_case("dsa")
                });
                in_meta_inf && is_sig
            })
        })
    })
}

#[cfg(not(target_family = "wasm"))]
async fn verify_jars_with_jarsigner(jars: &[PathBuf], java_version: Option<&str>) -> bool {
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
    let mut all_ok = true;
    for jar in jars {
        let opts = ristretto_jarsigner::VerifyOptions::new(jar);
        if signer.verify(&opts).await.is_err() {
            all_ok = false;
            break;
        }
    }
    let _ = signer.shutdown().await;
    all_ok
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    #[cfg(not(target_family = "wasm"))]
    use std::io::Write as _;

    #[test]
    fn resolve_codebase_dir_variants() {
        let base = Path::new("/tmp/app");
        assert_eq!(resolve_codebase_dir(base, None), PathBuf::from("/tmp/app"));
        assert_eq!(
            resolve_codebase_dir(base, Some("http://example.com/cb")),
            PathBuf::from("/tmp/app")
        );
        assert_eq!(
            resolve_codebase_dir(base, Some("https://example.com/cb")),
            PathBuf::from("/tmp/app")
        );
        assert_eq!(
            resolve_codebase_dir(base, Some("file:///opt/classes")),
            PathBuf::from("/opt/classes")
        );
        assert_eq!(
            resolve_codebase_dir(base, Some("classes/sub")),
            PathBuf::from("/tmp/app/classes/sub")
        );
    }

    #[test]
    fn resolve_codebase_url_and_file_url_variants() {
        let base = Path::new("/tmp/app");
        assert_eq!(
            resolve_codebase_url(base, "file:///tmp/app/index.html", None),
            "file:///tmp/app/"
        );
        assert_eq!(
            resolve_codebase_url(Path::new("/tmp/app/"), "file:///tmp/app/index.html", None),
            "file:///tmp/app/"
        );
        assert_eq!(
            resolve_codebase_url(
                base,
                "file:///tmp/app/index.html",
                Some("https://example.com/cb")
            ),
            "https://example.com/cb/"
        );
        assert_eq!(
            resolve_codebase_url(
                base,
                "file:///tmp/app/index.html",
                Some("http://example.com/cb/")
            ),
            "http://example.com/cb/"
        );
        assert_eq!(
            resolve_codebase_url(base, "file:///tmp/app/index.html", Some("file:///opt/cb")),
            "file:///opt/cb/"
        );
        assert_eq!(
            resolve_codebase_url(base, "https://example.com/app/page.html", Some("classes")),
            "https://example.com/app/classes/"
        );
        assert_eq!(
            resolve_codebase_url(base, "http://example.com/app/page.html", Some("classes/")),
            "http://example.com/app/classes/"
        );
        assert_eq!(
            resolve_codebase_url(base, "file:///tmp/app/index.html", Some("classes")),
            "file:///tmp/app/classes/"
        );
        assert_eq!(path_to_file_url(Path::new("rel/dir")), "file:///rel/dir");
    }

    #[test]
    fn extract_url_host_variants() {
        assert_eq!(
            extract_url_host("https://example.com:8443/app/index.html").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            extract_url_host("http://localhost/demo").as_deref(),
            Some("localhost")
        );
        assert_eq!(extract_url_host("http:///empty"), None);
        assert_eq!(extract_url_host("file:///tmp/index.html"), None);
    }

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string());
            tempfile::tempdir_in(base)
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[test]
    fn collect_classpath_and_jars_handles_local_fallback_and_remote() -> std::io::Result<()> {
        let tmp = create_tempdir()?;
        let base = tmp.path();
        let cb = base.join("classes");
        std::fs::create_dir_all(&cb)?;
        let jar_in_cb = cb.join("cb.jar");
        let jar_in_base = base.join("base.jar");
        std::fs::write(&jar_in_cb, b"dummy")?;
        std::fs::write(&jar_in_base, b"dummy")?;

        let mut desc = AppletDescriptor::for_class("Demo", 300, 200);
        desc.codebase = Some("classes".to_string());
        desc.archives = vec![
            "https://example.com/remote.jar".to_string(),
            "cb.jar".to_string(),
            "base.jar".to_string(),
            "missing.jar".to_string(),
        ];

        let opts = AppletLaunchOptions {
            extra_class_path: vec![base.to_path_buf()],
            ..AppletLaunchOptions::default()
        };
        let (entries, jars) = collect_classpath_and_jars(&[desc], &opts, base);
        assert_eq!(jars, vec![jar_in_cb, jar_in_base]);
        // extra_cp + cb_dir + remote + cb.jar + base.jar
        assert_eq!(entries.len(), 5);
        Ok(())
    }

    #[test]
    fn build_sandbox_policy_allows_origin_and_paths() {
        let opts = AppletLaunchOptions {
            document_base: Some("https://example.com:8443/page.html".to_string()),
            allow_codebase_network: true,
            extra_class_path: vec![PathBuf::from("/tmp/extra")],
            ..AppletLaunchOptions::default()
        };
        let policy = build_sandbox_policy(
            &opts,
            Path::new("/tmp/jdk"),
            Path::new("/tmp/base"),
            &[PathBuf::from("/tmp/app.jar")],
        );
        assert!(format!("{policy:?}").contains("example.com"));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn all_jars_have_signatures_checks_meta_inf_entries() -> std::io::Result<()> {
        let tmp = create_tempdir()?;
        let missing = tmp.path().join("missing.jar");
        assert!(!all_jars_have_signatures(std::slice::from_ref(&missing)));

        let not_zip = tmp.path().join("notzip.jar");
        std::fs::write(&not_zip, b"not a zip file")?;
        assert!(!all_jars_have_signatures(std::slice::from_ref(&not_zip)));

        let unsigned = tmp.path().join("unsigned.jar");
        {
            let f = std::fs::File::create(&unsigned)?;
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("Demo.class", zip::write::SimpleFileOptions::default())?;
            zw.write_all(b"class")?;
            zw.finish()?;
        }
        assert!(!all_jars_have_signatures(std::slice::from_ref(&unsigned)));

        let signed = tmp.path().join("signed.jar");
        {
            let f = std::fs::File::create(&signed)?;
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("META-INF/TEST.SF", zip::write::SimpleFileOptions::default())?;
            zw.write_all(b"sig")?;
            zw.finish()?;
        }
        assert!(all_jars_have_signatures(std::slice::from_ref(&signed)));

        let rsa_jar = tmp.path().join("signed_rsa.jar");
        {
            let f = std::fs::File::create(&rsa_jar)?;
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file(
                "META-INF/TEST.RSA",
                zip::write::SimpleFileOptions::default(),
            )?;
            zw.write_all(b"rsa")?;
            zw.finish()?;
        }
        assert!(all_jars_have_signatures(std::slice::from_ref(&rsa_jar)));

        let dsa_archive = tmp.path().join("signed_dsa.jar");
        {
            let f = std::fs::File::create(&dsa_archive)?;
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file(
                "META-INF/TEST.DSA",
                zip::write::SimpleFileOptions::default(),
            )?;
            zw.write_all(b"dsa")?;
            zw.finish()?;
        }
        assert!(all_jars_have_signatures(std::slice::from_ref(&dsa_archive)));
        Ok(())
    }

    #[tokio::test]
    async fn launch_validation_errors_and_compile_error() -> std::io::Result<()> {
        let empty_desc =
            AppletViewer::launch_descriptors(&[], AppletLaunchOptions::default()).await;
        assert!(matches!(
            empty_desc,
            Err(AppletViewerError::NoAppletsFound(_))
        ));

        let empty_html = AppletViewer::launch_html(
            "<html><body>none</body></html>",
            AppletLaunchOptions::default(),
        )
        .await;
        assert!(matches!(
            empty_html,
            Err(AppletViewerError::NoAppletsFound(_))
        ));

        let tmp = create_tempdir()?;
        let no_applets = tmp.path().join("empty.html");
        std::fs::write(&no_applets, "<html></html>")?;
        let file_res =
            AppletViewer::launch_html_file(&no_applets, AppletLaunchOptions::default()).await;
        assert!(matches!(
            file_res,
            Err(AppletViewerError::NoAppletsFound(_))
        ));

        let missing_res = AppletViewer::launch_html_file(
            &tmp.path().join("does_not_exist.html"),
            AppletLaunchOptions::default(),
        )
        .await;
        assert!(matches!(missing_res, Err(AppletViewerError::Io(_))));

        let bad_compile = compile_applet_runtime_classes(&tmp.path().join("nonexistent-jdk")).await;
        assert!(matches!(bad_compile, Err(AppletViewerError::Compiler(_))));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn resolve_java_home_and_verify_jars() -> std::io::Result<()> {
        let opts = AppletLaunchOptions {
            java_version: Some(ristretto_classloader::JAVA_25_VERSION.to_string()),
            ..AppletLaunchOptions::default()
        };
        let home = resolve_java_home(&opts).await;
        assert!(home.is_ok());

        // Empty jar list returns true immediately after initializing JarSigner
        let ok =
            verify_jars_with_jarsigner(&[], Some(ristretto_classloader::JAVA_25_VERSION)).await;
        assert!(ok);

        // Missing/corrupt jar fails verification and breaks out of the loop
        let tmp = create_tempdir()?;
        let missing_jar = tmp.path().join("does-not-exist.jar");
        let not_ok = verify_jars_with_jarsigner(
            &[missing_jar],
            Some(ristretto_classloader::JAVA_25_VERSION),
        )
        .await;
        assert!(!not_ok);
        Ok(())
    }
}
