//! End-to-end virtual-display tests for `ristretto_appletviewer`.
//!
//! Exercises AWT `Applet`, Swing `JApplet`, lifecycle callbacks, HTML parameters, `LiveConnect`
//! `JSObject`, and sandbox enforcement.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use parking_lot::Mutex;
use ristretto_appletviewer::{AppletLaunchOptions, AppletViewer, compile_applet_runtime_classes};
use ristretto_classloader::{ClassPathEntry, JAVA_8_VERSION, JAVA_25_VERSION, Memory};
use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit, SourceVersion, TargetVersion};
use ristretto_types::{DisplayBackend, JsBridge, JsValue};
use ristretto_vm::VirtualDisplayBackend;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Default)]
struct RecordingJsBridge {
    members: Mutex<HashMap<String, JsValue>>,
    evals: Mutex<Vec<String>>,
}

impl JsBridge for RecordingJsBridge {
    fn root_window(&self) -> ristretto_types::Result<u64> {
        Ok(1)
    }

    fn eval(&self, script: &str) -> ristretto_types::Result<JsValue> {
        self.evals.lock().push(script.to_string());
        Ok(JsValue::String(format!("evaluated:{script}")))
    }

    fn call(
        &self,
        _handle: u64,
        method: &str,
        args: &[JsValue],
    ) -> ristretto_types::Result<JsValue> {
        Ok(JsValue::String(format!("called:{method}:{}", args.len())))
    }

    fn get_member(&self, _handle: u64, name: &str) -> ristretto_types::Result<JsValue> {
        Ok(self
            .members
            .lock()
            .get(name)
            .cloned()
            .unwrap_or(JsValue::Undefined))
    }

    fn set_member(&self, _handle: u64, name: &str, value: JsValue) -> ristretto_types::Result<()> {
        self.members.lock().insert(name.to_string(), value);
        Ok(())
    }

    fn remove_member(&self, _handle: u64, name: &str) -> ristretto_types::Result<()> {
        self.members.lock().remove(name);
        Ok(())
    }

    fn get_slot(&self, handle: u64, index: i32) -> ristretto_types::Result<JsValue> {
        self.get_member(handle, &index.to_string())
    }

    fn set_slot(&self, handle: u64, index: i32, value: JsValue) -> ristretto_types::Result<()> {
        self.set_member(handle, &index.to_string(), value)
    }
}

const TEST_APPLETS_AWT: &str = r#"
import java.applet.Applet;
import java.awt.*;
import netscape.javascript.JSObject;

public class TestAwtApplet extends Applet {
    public static volatile String lifecycleLog = "";
    public static volatile String paramGreeting = "";
    public static volatile String jsResult = "";
    public static volatile boolean sandboxBlocked = false;

    @Override
    public void init() {
        lifecycleLog += "init;";
        paramGreeting = getParameter("greeting");
        if (paramGreeting == null) paramGreeting = "";
        try {
            JSObject win = JSObject.getWindow(this);
            win.setMember("title", "FromApplet");
            Object evalRes = win.eval("1+1");
            Object member = win.getMember("title");
            jsResult = evalRes + "|" + member;
        } catch (Throwable t) {
            jsResult = "err:" + t.getMessage();
        }
        try {
            new java.io.FileInputStream("/etc/hosts").close();
            sandboxBlocked = false;
        } catch (SecurityException se) {
            sandboxBlocked = true;
        } catch (Throwable ignored) {
            sandboxBlocked = true;
        }
    }

    @Override
    public void start() {
        lifecycleLog += "start;";
    }

    @Override
    public void stop() {
        lifecycleLog += "stop;";
    }

    @Override
    public void destroy() {
        lifecycleLog += "destroy;";
    }

    @Override
    public void paint(Graphics g) {
        g.setColor(new Color(0x1D, 0x4E, 0xD8));
        g.fillRect(0, 0, getWidth(), getHeight());
        g.setColor(Color.YELLOW);
        g.fillOval(20, 20, 120, 80);
    }
}
"#;

const TEST_APPLET_SWING: &str = r#"
import java.awt.*;
import javax.swing.*;

public class TestSwingApplet extends JApplet {
    public static volatile boolean initialized = false;

    @Override
    public void init() {
        JPanel p = new JPanel(new BorderLayout());
        p.setBackground(new Color(0x0F, 0x76, 0x6E));
        p.add(new JButton("Swing JApplet Button"), BorderLayout.CENTER);
        setContentPane(p);
        getAppletContext().showStatus("JApplet Ready");
        initialized = true;
    }
}
"#;

async fn compile_test_applets(
    java_home: &Path,
    tmp: &Path,
) -> ristretto_appletviewer::Result<ClassPathEntry> {
    let runtime_entry = compile_applet_runtime_classes(java_home).await?;
    let rt_dir = tmp.join("rt");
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

    let has_jsobject_module = java_home.join("jmods/jdk.jsobject.jmod").exists()
        || java_home.join("legal/jdk.jsobject").exists();
    let src_ver = if has_jsobject_module {
        SourceVersion::Java11
    } else {
        SourceVersion::Java8
    };
    let mut options = CompilerOptions {
        java_home: Some(java_home.to_path_buf()),
        source_version: src_ver,
        target_version: TargetVersion(src_ver),
        class_path: vec![rt_dir.clone()],
        use_default_class_path: false,
        nowarn: true,
        ..CompilerOptions::default()
    };
    if has_jsobject_module {
        options
            .patch_modules
            .insert("jdk.jsobject".to_string(), vec![rt_dir]);
    }
    options.lint.none = true;
    let compiler = Compiler::new(options)
        .map_err(|e| ristretto_appletviewer::AppletViewerError::Compiler(e.to_string()))?;
    let output = compiler
        .compile_sources(&[
            SourceUnit::from_class_name("TestAwtApplet", TEST_APPLETS_AWT),
            SourceUnit::from_class_name("TestSwingApplet", TEST_APPLET_SWING),
        ])
        .map_err(|e| ristretto_appletviewer::AppletViewerError::Compiler(e.to_string()))?;
    let mem = Memory::new("test-applets");
    for (_n, bytes) in output.classes {
        mem.add_class(&bytes).await?;
    }
    Ok(ClassPathEntry::Memory(mem))
}

async fn run_applet_suite(java_version: &str) -> ristretto_appletviewer::Result<()> {
    let (java_home, _, _) =
        ristretto_classloader::runtime::version_class_loader(java_version).await?;
    let tmp = tempfile::tempdir()?;
    let applets_cp = compile_test_applets(&java_home, tmp.path()).await?;

    let backend = Arc::new(VirtualDisplayBackend::new(1024, 768));
    let js_bridge = Arc::new(RecordingJsBridge::default());
    backend.set_js_bridge(js_bridge.clone());

    let html = r#"
        <html><body>
          <applet code="TestAwtApplet.class" name="awt1" width="300" height="200">
            <param name="greeting" value="Hello Ristretto Applet">
          </applet>
          <applet code="TestSwingApplet.class" name="swing1" width="300" height="200">
          </applet>
        </body></html>
    "#;

    let options = AppletLaunchOptions {
        java_version: Some(java_version.to_string()),
        java_home: Some(java_home),
        memory_class_path: vec![applets_cp],
        display_backend: Some(backend.clone()),
        base_dir: Some(tmp.path().to_path_buf()),
        ..AppletLaunchOptions::default()
    };
    let viewer = AppletViewer::launch_html(html, options).await?;
    assert_eq!(viewer.frames().len(), 2);

    let mut painted = 0usize;
    for _ in 0..40 {
        painted = backend
            .window_list()
            .iter()
            .map(|&wid| backend.window_painted_pixel_count(wid))
            .sum();
        if painted > 500 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        painted > 500,
        "expected painted applet pixels > 500 on Java {java_version}, got {painted}"
    );

    let cls = viewer.vm().class("TestAwtApplet").await?;
    let param = cls.static_value("paramGreeting")?.as_string()?;
    assert_eq!(param, "Hello Ristretto Applet");

    let js_res = cls.static_value("jsResult")?.as_string()?;
    assert_eq!(js_res, "evaluated:1+1|FromApplet");
    assert_eq!(js_bridge.evals.lock().as_slice(), &["1+1".to_string()]);

    let blocked = cls.static_value("sandboxBlocked")?.as_bool()?;
    assert!(
        blocked,
        "sandbox should block /etc/hosts read in unsigned applet"
    );

    let swing_cls = viewer.vm().class("TestSwingApplet").await?;
    assert!(swing_cls.static_value("initialized")?.as_bool()?);

    viewer.stop_all().await?;
    viewer.destroy_all().await?;
    let log = cls.static_value("lifecycleLog")?.as_string()?;
    assert_eq!(log, "init;start;stop;destroy;");
    Ok(())
}

#[tokio::test]
async fn applet_lifecycle_and_liveconnect_java_25() -> ristretto_appletviewer::Result<()> {
    run_applet_suite(JAVA_25_VERSION).await
}

#[tokio::test]
async fn applet_lifecycle_and_liveconnect_java_8() -> ristretto_appletviewer::Result<()> {
    run_applet_suite(JAVA_8_VERSION).await
}

#[tokio::test]
async fn applet_launch_html_file_start_all_and_no_sandbox() -> ristretto_appletviewer::Result<()> {
    let (java_home, _, _) =
        ristretto_classloader::runtime::version_class_loader(JAVA_25_VERSION).await?;
    let tmp = tempfile::tempdir()?;
    let applets_cp = compile_test_applets(&java_home, tmp.path()).await?;

    // Write an HTML file with no `name` attribute (covers None branch in launch_single_applet)
    // and launch via launch_html_file (auto-deriving base_dir & document_base) with no_sandbox
    // and custom system_properties.
    let html_path = tmp.path().join("test.html");
    std::fs::write(
        &html_path,
        r#"<html><body><applet code="TestAwtApplet.class" width="240" height="160"></applet></body></html>"#,
    )?;

    let mut sys_props = HashMap::new();
    sys_props.insert("applet.custom.prop".to_string(), "ok".to_string());

    let backend = Arc::new(VirtualDisplayBackend::new(640, 480));
    let options = AppletLaunchOptions {
        java_version: Some(JAVA_25_VERSION.to_string()),
        java_home: Some(java_home),
        memory_class_path: vec![applets_cp],
        system_properties: sys_props,
        display_backend: Some(backend),
        no_sandbox: true,
        ..AppletLaunchOptions::default()
    };

    let viewer = AppletViewer::launch_html_file(&html_path, options).await?;
    assert_eq!(viewer.frames().len(), 1);
    viewer.stop_all().await?;
    viewer.start_all().await?;
    viewer.destroy_all().await?;

    let cls = viewer.vm().class("TestAwtApplet").await?;
    let log = cls.static_value("lifecycleLog")?.as_string()?;
    assert_eq!(log, "init;start;stop;start;stop;destroy;");
    Ok(())
}

#[tokio::test]
async fn applet_launch_with_signed_jar_signature_check_and_default_base_dir()
-> ristretto_appletviewer::Result<()> {
    use std::io::Write as _;

    let (java_home, _, _) =
        ristretto_classloader::runtime::version_class_loader(JAVA_25_VERSION).await?;
    let tmp = tempfile::tempdir()?;
    let applets_cp = compile_test_applets(&java_home, tmp.path()).await?;

    // Create a JAR with a META-INF/*.SF file so all_jars_have_signatures() returns true
    // and launch_descriptors executes the verify_jars_with_jarsigner() branch.
    let jar_path = tmp.path().join("signed_stub.jar");
    {
        let f = std::fs::File::create(&jar_path)?;
        let mut zw = zip::ZipWriter::new(f);
        zw.start_file("META-INF/STUB.SF", zip::write::SimpleFileOptions::default())
            .map_err(|e| {
                ristretto_appletviewer::AppletViewerError::SignatureVerification(e.to_string())
            })?;
        zw.write_all(b"Signature-Version: 1.0\r\n")?;
        zw.finish().map_err(|e| {
            ristretto_appletviewer::AppletViewerError::SignatureVerification(e.to_string())
        })?;
    }

    let html = format!(
        r#"<applet code="TestSwingApplet.class" archive="{}" width="240" height="160"></applet>"#,
        jar_path.display()
    );
    let options = AppletLaunchOptions {
        java_version: Some(JAVA_25_VERSION.to_string()),
        java_home: Some(java_home),
        memory_class_path: vec![applets_cp],
        display_backend: Some(Arc::new(VirtualDisplayBackend::new(640, 480))),
        // Intentionally leave base_dir = None to exercise current_dir() fallback
        ..AppletLaunchOptions::default()
    };
    let viewer = AppletViewer::launch_html(&html, options).await?;
    assert_eq!(viewer.frames().len(), 1);
    viewer.destroy_all().await?;
    Ok(())
}

#[test]
fn appletviewer_cli_binary_help_version_and_error() -> std::io::Result<()> {
    let bin = env!("CARGO_BIN_EXE_appletviewer");

    let out_help = std::process::Command::new(bin).arg("-help").output()?;
    assert!(out_help.status.success());
    let stdout = String::from_utf8_lossy(&out_help.stdout);
    assert!(stdout.contains("Usage: appletviewer"));

    let out_ver = std::process::Command::new(bin).arg("-version").output()?;
    assert!(out_ver.status.success());
    let ver_out = String::from_utf8_lossy(&out_ver.stdout);
    assert!(ver_out.contains("appletviewer "));

    let out_empty = std::process::Command::new(bin).output()?;
    assert!(out_empty.status.success());

    let out_err = std::process::Command::new(bin)
        .arg("/nonexistent/path/missing.html")
        .output()?;
    assert!(!out_err.status.success());
    Ok(())
}
