//! End-to-end virtual-display tests for `ristretto_appletviewer`.
//!
//! Exercises AWT `Applet`, Swing `JApplet`, lifecycle callbacks, HTML parameters, `LiveConnect`
//! `JSObject`, and sandbox enforcement.
#![cfg(not(target_family = "wasm"))]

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
