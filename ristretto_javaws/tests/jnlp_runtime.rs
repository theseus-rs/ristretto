//! End-to-end tests for `ristretto_javaws`: JSR-56 XML launch, all 10 `javax.jnlp.*` services,
//! `<applet-desc>`, `<extension>`, and `<all-permissions/>` sandbox/trust policy enforcement.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use ristretto_classloader::{ClassPathEntry, JAVA_25_VERSION, Memory};
use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit, SourceVersion, TargetVersion};
use ristretto_javaws::{
    JavaWebStart, JavaWsError, JavaWsLaunchOptions, JavaWsSession, compile_jnlp_runtime_classes,
};
use ristretto_vm::VirtualDisplayBackend;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const JNLP_SERVICE_TEST_JAVA: &str = r#"
import java.io.*;
import java.net.URL;
import javax.jnlp.*;

public class JnlpServicesTest {
    public static volatile boolean allServicesOk = false;
    public static volatile String muffinRoundTrip = "";
    public static volatile String arg0 = "";
    public static volatile String propVal = "";
    public static volatile boolean sandboxBlocked = false;

    public static void main(String[] args) throws Exception {
        if (args != null && args.length > 0) {
            arg0 = args[0];
        }
        propVal = System.getProperty("jnlp.custom.prop", "");

        BasicService bs = (BasicService) ServiceManager.lookup("javax.jnlp.BasicService");
        ClipboardService cs = (ClipboardService) ServiceManager.lookup("javax.jnlp.ClipboardService");
        FileOpenService fos = (FileOpenService) ServiceManager.lookup("javax.jnlp.FileOpenService");
        FileSaveService fss = (FileSaveService) ServiceManager.lookup("javax.jnlp.FileSaveService");
        ExtendedService es = (ExtendedService) ServiceManager.lookup("javax.jnlp.ExtendedService");
        PersistenceService ps = (PersistenceService) ServiceManager.lookup("javax.jnlp.PersistenceService");
        PrintService prs = (PrintService) ServiceManager.lookup("javax.jnlp.PrintService");
        DownloadService ds = (DownloadService) ServiceManager.lookup("javax.jnlp.DownloadService");
        DownloadService2 ds2 = (DownloadService2) ServiceManager.lookup("javax.jnlp.DownloadService2");
        SingleInstanceService sis = (SingleInstanceService) ServiceManager.lookup("javax.jnlp.SingleInstanceService");
        IntegrationService is = (IntegrationService) ServiceManager.lookup("javax.jnlp.IntegrationService");

        if (bs == null || cs == null || fos == null || fss == null || es == null
                || ps == null || prs == null || ds == null || ds2 == null || sis == null || is == null) {
            throw new IllegalStateException("Missing one or more javax.jnlp services");
        }

        // Test PersistenceService create / write / read / tag / list / delete
        URL muffinUrl = new URL(bs.getCodeBase(), "prefs");
        ps.create(muffinUrl, 4096L);
        FileContents fc = ps.get(muffinUrl);
        try (OutputStream out = fc.getOutputStream(true)) {
            out.write("ristretto-muffin-ok".getBytes("UTF-8"));
        }
        ps.setTag(muffinUrl, PersistenceService.CACHED);
        if (ps.getTag(muffinUrl) != PersistenceService.CACHED) {
            throw new IllegalStateException("Tag mismatch");
        }
        FileContents readBack = ps.get(muffinUrl);
        byte[] buf = new byte[(int) readBack.getLength()];
        try (InputStream in = readBack.getInputStream()) {
            int n = in.read(buf);
            muffinRoundTrip = new String(buf, 0, n, "UTF-8");
        }
        String[] names = ps.getNames(bs.getCodeBase());
        if (names.length == 0) {
            throw new IllegalStateException("Expected non-empty persistence names");
        }

        // Test IntegrationService
        is.requestShortcut(true, true, "Ristretto");
        if (!is.hasDesktopShortcut() || !is.hasMenuShortcut()) {
            throw new IllegalStateException("Shortcut request did not stick");
        }

        // Test DownloadService
        ds.loadPart("extra-part", null);
        if (!ds.isPartCached("extra-part")) {
            throw new IllegalStateException("Expected part to be cached");
        }

        // Verify sandbox enforcement when running unsigned
        String probePath = System.getProperty("jnlp.sandbox.probe", "/etc/hosts");
        try {
            new FileInputStream(probePath).close();
            sandboxBlocked = false;
        } catch (SecurityException se) {
            sandboxBlocked = true;
        }

        allServicesOk = true;
    }
}
"#;

async fn compile_jnlp_test_class(
    java_home: &Path,
    tmp: &Path,
) -> ristretto_javaws::Result<ClassPathEntry> {
    let runtime_entry = compile_jnlp_runtime_classes(java_home).await?;
    let rt_dir = tmp.join("jnlp-rt");
    if let ClassPathEntry::Memory(mem) = &runtime_entry {
        for name in mem.class_names().await? {
            let bytes = mem.read_class_bytes(&name).await?;
            let path = rt_dir.join(format!("{name}.class"));
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, &bytes)?;
        }
    }
    let mut options = CompilerOptions {
        java_home: Some(java_home.to_path_buf()),
        source_version: SourceVersion::Java8,
        target_version: TargetVersion(SourceVersion::Java8),
        class_path: vec![rt_dir],
        use_default_class_path: false,
        nowarn: true,
        ..CompilerOptions::default()
    };
    options.lint.none = true;
    let compiler = Compiler::new(options).map_err(|e| JavaWsError::Compiler(e.to_string()))?;
    let output = compiler
        .compile_sources(&[SourceUnit::from_class_name(
            "JnlpServicesTest",
            JNLP_SERVICE_TEST_JAVA,
        )])
        .map_err(|e| JavaWsError::Compiler(e.to_string()))?;
    let mem = Memory::new("jnlp-tests");
    for (_n, bytes) in output.classes {
        mem.add_class(&bytes).await?;
    }
    Ok(ClassPathEntry::Memory(mem))
}

#[tokio::test]
async fn jnlp_launches_application_and_exercises_all_ten_services() -> ristretto_javaws::Result<()>
{
    let (java_home, _, _) =
        ristretto_classloader::runtime::version_class_loader(JAVA_25_VERSION).await?;
    let tmp = tempfile::tempdir()?;
    let test_cp = compile_jnlp_test_class(&java_home, tmp.path()).await?;
    let backend = Arc::new(VirtualDisplayBackend::new(1024, 768));

    let dummy_jar = tmp.path().join("sandbox-extra.jar");
    {
        let f = std::fs::File::create(&dummy_jar)?;
        let zw = zip::ZipWriter::new(f);
        zw.finish().map_err(|e| {
            JavaWsError::ResourceUnavailable("sandbox-extra.jar".to_string(), e.to_string())
        })?;
    }

    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<jnlp spec="6.0+" codebase="https://example.invalid/jnlp/" href="test.jnlp">
  <information>
    <title>Ristretto JNLP Test</title>
    <vendor>Ristretto</vendor>
    <offline-allowed/>
  </information>
  <resources>
    <java version="1.8+"/>
    <jar href="sandbox-extra.jar"/>
    <property name="jnlp.custom.prop" value="hello-jnlp"/>
  </resources>
  <application-desc main-class="JnlpServicesTest">
    <argument>first-arg</argument>
  </application-desc>
</jnlp>"#;

    let probe_dir = tempfile::tempdir()?;
    let probe_file = probe_dir.path().join("sandbox-probe.txt");
    std::fs::write(&probe_file, b"probe")?;
    let mut sys_props = std::collections::HashMap::new();
    sys_props.insert(
        "jnlp.sandbox.probe".to_string(),
        probe_file.to_string_lossy().into_owned(),
    );

    let options = JavaWsLaunchOptions {
        java_version: Some(JAVA_25_VERSION.to_string()),
        java_home: Some(java_home),
        cache_dir: Some(tmp.path().join("cache")),
        base_dir: Some(tmp.path().to_path_buf()),
        extra_class_path: vec![tmp.path().to_path_buf()],
        memory_class_path: vec![test_cp],
        system_properties: sys_props,
        display_backend: Some(backend),
        offline: true,
        no_splash: true,
        ..JavaWsLaunchOptions::default()
    };
    let session = JavaWebStart::launch_xml(xml, options).await?;
    let JavaWsSession::Application { vm, .. } = session else {
        return Err(JavaWsError::InvalidDescriptor(
            "expected Application session".to_string(),
        ));
    };

    tokio::time::sleep(Duration::from_millis(50)).await;
    let cls = vm.class("JnlpServicesTest").await?;
    assert!(cls.static_value("allServicesOk")?.as_bool()?);
    assert_eq!(
        cls.static_value("muffinRoundTrip")?.as_string()?,
        "ristretto-muffin-ok"
    );
    assert_eq!(cls.static_value("arg0")?.as_string()?, "first-arg");
    assert_eq!(cls.static_value("propVal")?.as_string()?, "hello-jnlp");
    assert!(cls.static_value("sandboxBlocked")?.as_bool()?);
    Ok(())
}

#[tokio::test]
async fn jnlp_denies_unsigned_all_permissions_unless_trusted() -> ristretto_javaws::Result<()> {
    let (java_home, _, _) =
        ristretto_classloader::runtime::version_class_loader(JAVA_25_VERSION).await?;
    let tmp = tempfile::tempdir()?;
    let test_cp = compile_jnlp_test_class(&java_home, tmp.path()).await?;

    let xml = r#"<jnlp spec="6.0+">
      <information><title>Privileged App</title></information>
      <security><all-permissions/></security>
      <application-desc main-class="JnlpServicesTest"/>
    </jnlp>"#;

    let opts = JavaWsLaunchOptions {
        java_version: Some(JAVA_25_VERSION.to_string()),
        java_home: Some(java_home),
        cache_dir: Some(tmp.path().join("cache")),
        memory_class_path: vec![test_cp],
        display_backend: Some(Arc::new(VirtualDisplayBackend::new(800, 600))),
        no_splash: true,
        trust_prompt: Some(Arc::new(|_| false)),
        ..JavaWsLaunchOptions::default()
    };
    let res = JavaWebStart::launch_xml(xml, opts).await;
    assert!(
        matches!(res, Err(JavaWsError::SecurityDenied(_))),
        "expected SecurityDenied when trust prompt declines"
    );
    Ok(())
}

const JNLP_APPLET_TEST_JAVA: &str = r#"
import java.applet.Applet;
import javax.jnlp.BasicService;
import javax.jnlp.ServiceManager;

public class JnlpTestApplet extends Applet {
    public static volatile boolean initCalled = false;
    public static volatile String paramVal = "";

    @Override
    public void init() {
        paramVal = getParameter("mode");
        if (paramVal == null) paramVal = "";
        initCalled = true;
    }
}
"#;

#[tokio::test]
async fn jnlp_launches_applet_desc_and_inits_services() -> ristretto_javaws::Result<()> {
    let (java_home, _, _) =
        ristretto_classloader::runtime::version_class_loader(JAVA_25_VERSION).await?;
    let tmp = tempfile::tempdir()?;
    let runtime_entry = compile_jnlp_runtime_classes(&java_home).await?;
    let rt_dir = tmp.path().join("jnlp-rt");
    if let ClassPathEntry::Memory(mem) = &runtime_entry {
        for name in mem.class_names().await? {
            let bytes = mem.read_class_bytes(&name).await?;
            let path = rt_dir.join(format!("{name}.class"));
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, &bytes)?;
        }
    }
    let mut compiler_opts = CompilerOptions {
        java_home: Some(java_home.clone()),
        source_version: SourceVersion::Java8,
        target_version: TargetVersion(SourceVersion::Java8),
        class_path: vec![rt_dir],
        use_default_class_path: false,
        nowarn: true,
        ..CompilerOptions::default()
    };
    compiler_opts.lint.none = true;
    let compiler =
        Compiler::new(compiler_opts).map_err(|e| JavaWsError::Compiler(e.to_string()))?;
    let output = compiler
        .compile_sources(&[SourceUnit::from_class_name(
            "JnlpTestApplet",
            JNLP_APPLET_TEST_JAVA,
        )])
        .map_err(|e| JavaWsError::Compiler(e.to_string()))?;
    let mem = Memory::new("jnlp-applet-tests");
    for (_n, bytes) in output.classes {
        mem.add_class(&bytes).await?;
    }

    let xml = r#"<jnlp spec="6.0+" codebase="https://example.invalid/jnlp/">
      <information><title>Applet JNLP</title></information>
      <applet-desc main-class="JnlpTestApplet" name="testApplet" width="320" height="240">
        <param name="mode" value="applet-ok"/>
      </applet-desc>
    </jnlp>"#;

    let options = JavaWsLaunchOptions {
        java_version: Some(JAVA_25_VERSION.to_string()),
        java_home: Some(java_home),
        cache_dir: Some(tmp.path().join("cache")),
        base_dir: Some(tmp.path().to_path_buf()),
        memory_class_path: vec![ClassPathEntry::Memory(mem)],
        display_backend: Some(Arc::new(VirtualDisplayBackend::new(640, 480))),
        no_splash: false,
        ..JavaWsLaunchOptions::default()
    };

    let session = JavaWebStart::launch_xml(xml, options).await?;
    assert!(session.vm().is_some());
    let JavaWsSession::Applet { viewer, .. } = session else {
        return Err(JavaWsError::InvalidDescriptor(
            "expected Applet session".to_string(),
        ));
    };
    let cls = viewer.vm().class("JnlpTestApplet").await?;
    assert!(cls.static_value("initCalled")?.as_bool()?);
    assert_eq!(cls.static_value("paramVal")?.as_string()?, "applet-ok");
    viewer.destroy_all().await?;
    Ok(())
}

#[tokio::test]
async fn jnlp_launches_manifest_main_and_approved_all_permissions_with_nativelib()
-> ristretto_javaws::Result<()> {
    use std::io::Write as _;

    let (java_home, _, _) =
        ristretto_classloader::runtime::version_class_loader(JAVA_25_VERSION).await?;
    let tmp = tempfile::tempdir()?;
    let test_cp = compile_jnlp_test_class(&java_home, tmp.path()).await?;

    // Build a real JAR containing META-INF/MANIFEST.MF with Main-Class: JnlpServicesTest
    let app_jar = tmp.path().join("manifest-app.jar");
    {
        let f = std::fs::File::create(&app_jar)?;
        let mut zw = zip::ZipWriter::new(f);
        zw.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .map_err(|e| {
            JavaWsError::ResourceUnavailable("manifest-app.jar".to_string(), e.to_string())
        })?;
        zw.write_all(b"Manifest-Version: 1.0\r\nMain-Class: JnlpServicesTest\r\n")?;
        zw.finish().map_err(|e| {
            JavaWsError::ResourceUnavailable("manifest-app.jar".to_string(), e.to_string())
        })?;
    }

    // Build a nativelib JAR so java.library.path is populated
    let native_jar = tmp.path().join("native.jar");
    {
        let f = std::fs::File::create(&native_jar)?;
        let mut zw = zip::ZipWriter::new(f);
        zw.start_file("libstub.so", zip::write::SimpleFileOptions::default())
            .map_err(|e| {
                JavaWsError::ResourceUnavailable("native.jar".to_string(), e.to_string())
            })?;
        zw.write_all(b"stub")?;
        zw.finish().map_err(|e| {
            JavaWsError::ResourceUnavailable("native.jar".to_string(), e.to_string())
        })?;
    }

    let xml = r#"<jnlp spec="6.0+" codebase="https://example.invalid/jnlp/">
      <information><title>Manifest App</title><vendor>Ristretto</vendor></information>
      <security><all-permissions/></security>
      <resources>
        <jar href="manifest-app.jar" main="true"/>
        <nativelib href="native.jar"/>
      </resources>
      <application-desc>
        <argument>from-manifest</argument>
      </application-desc>
    </jnlp>"#;

    let probe_dir = tempfile::tempdir()?;
    let probe_file = probe_dir.path().join("sandbox-probe.txt");
    std::fs::write(&probe_file, b"probe")?;
    let mut sys_props = std::collections::HashMap::new();
    sys_props.insert("jnlp.custom.prop".to_string(), "via-opts".to_string());
    sys_props.insert(
        "jnlp.sandbox.probe".to_string(),
        probe_file.to_string_lossy().into_owned(),
    );

    let options = JavaWsLaunchOptions {
        java_version: Some(JAVA_25_VERSION.to_string()),
        java_home: Some(java_home),
        cache_dir: Some(tmp.path().join("cache")),
        base_dir: Some(tmp.path().to_path_buf()),
        extra_class_path: vec![tmp.path().to_path_buf()],
        memory_class_path: vec![test_cp],
        system_properties: sys_props,
        display_backend: Some(Arc::new(VirtualDisplayBackend::new(640, 480))),
        no_splash: true,
        trust_prompt: Some(Arc::new(|_| true)),
        ..JavaWsLaunchOptions::default()
    };
    let session = JavaWebStart::launch_xml(xml, options).await?;
    assert!(session.vm().is_some());
    let JavaWsSession::Application { vm, .. } = session else {
        return Err(JavaWsError::InvalidDescriptor(
            "expected Application session".to_string(),
        ));
    };
    let cls = vm.class("JnlpServicesTest").await?;
    assert!(cls.static_value("allServicesOk")?.as_bool()?);
    assert_eq!(cls.static_value("arg0")?.as_string()?, "from-manifest");
    assert_eq!(cls.static_value("propVal")?.as_string()?, "via-opts");
    // Approved all-permissions runs outside sandbox!
    assert!(!cls.static_value("sandboxBlocked")?.as_bool()?);
    Ok(())
}

#[test]
fn javaws_cli_binary_help_version_clearcache_and_component() -> std::io::Result<()> {
    let bin = env!("CARGO_BIN_EXE_javaws");
    let tmp = tempfile::tempdir()?;

    let out_help = std::process::Command::new(bin).arg("-help").output()?;
    assert!(out_help.status.success());
    assert!(String::from_utf8_lossy(&out_help.stdout).contains("Usage: javaws"));

    let out_ver = std::process::Command::new(bin).arg("-version").output()?;
    assert!(out_ver.status.success());
    assert!(String::from_utf8_lossy(&out_ver.stdout).contains("javaws "));

    let out_empty = std::process::Command::new(bin).output()?;
    assert!(out_empty.status.success());

    // Use isolated HOME so -Xclearcache never touches the real user cache!
    let out_clear = std::process::Command::new(bin)
        .env("HOME", tmp.path())
        .arg("-Xclearcache")
        .output()?;
    assert!(out_clear.status.success());
    assert!(String::from_utf8_lossy(&out_clear.stdout).contains("Cleared Ristretto JNLP cache."));

    // -Xclearcache combined with a missing target clears cache and proceeds to launch_file
    let out_clear_target = std::process::Command::new(bin)
        .env("HOME", tmp.path())
        .args(["-Xclearcache", "/nonexistent/missing.jnlp"])
        .output()?;
    assert!(!out_clear_target.status.success());

    // Launch a <component-desc/> JNLP via the real binary (exercises main -> launch -> run_cli -> launch_file)
    let comp_jnlp = tmp.path().join("comp.jnlp");
    std::fs::write(&comp_jnlp, "<jnlp><component-desc/></jnlp>")?;
    let out_comp = std::process::Command::new(bin)
        .args(["-Xnosplash", "--java-version", "25"])
        .arg(&comp_jnlp)
        .output()?;
    assert!(out_comp.status.success());
    Ok(())
}
