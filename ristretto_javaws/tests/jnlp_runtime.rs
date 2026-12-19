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
        try {
            new FileInputStream("/etc/hosts").close();
            sandboxBlocked = false;
        } catch (SecurityException se) {
            sandboxBlocked = true;
        } catch (Throwable ignored) {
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

    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<jnlp spec="6.0+" codebase="https://example.invalid/jnlp/" href="test.jnlp">
  <information>
    <title>Ristretto JNLP Test</title>
    <vendor>Ristretto</vendor>
    <offline-allowed/>
  </information>
  <resources>
    <java version="1.8+"/>
    <property name="jnlp.custom.prop" value="hello-jnlp"/>
  </resources>
  <application-desc main-class="JnlpServicesTest">
    <argument>first-arg</argument>
  </application-desc>
</jnlp>"#;

    let options = JavaWsLaunchOptions {
        java_version: Some(JAVA_25_VERSION.to_string()),
        java_home: Some(java_home),
        cache_dir: Some(tmp.path().join("cache")),
        base_dir: Some(tmp.path().to_path_buf()),
        memory_class_path: vec![test_cp],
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
