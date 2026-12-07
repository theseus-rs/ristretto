//! End-to-end integration tests for `SecurityManager` startup flags, signed and tampered JAR
//! execution (`-jar` and `-cp`), JEP 411 deprecation warnings on stderr, and JEP 486 Java 25
//! startup rejection.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{
    ClassPath, JAVA_8_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, runtime,
};
use ristretto_vm::Error::InternalError;
use ristretto_vm::{ConfigurationBuilder, Error, Result, VM};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::Mutex;

async fn jdk_home(java_version: &str) -> Result<PathBuf> {
    let (home, _, _) = runtime::version_class_loader(java_version).await?;
    Ok(home)
}

fn run_jdk_tool(home: &Path, tool: &str, args: &[&str]) -> Result<()> {
    let mut cmd = common::java::command(home, tool);
    cmd.args(args);
    let output = cmd
        .output()
        .map_err(|err| InternalError(format!("failed to spawn {tool}: {err}")))?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(InternalError(format!(
            "{tool} failed with {:?}:\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        )));
    }
    Ok(())
}

fn file_url(path: &Path) -> Result<String> {
    let canonical = std::fs::canonicalize(path)?;
    let raw = canonical.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let normalized = stripped.replace('\\', "/");
    if normalized.starts_with('/') {
        Ok(format!("file:{normalized}"))
    } else {
        Ok(format!("file:/{normalized}"))
    }
}

fn describe_throwable(err: &Error) -> (Option<String>, String) {
    if let Error::Throwable(value) = err
        && let Ok(object) = value.as_object_ref()
    {
        let class = object.class().name().to_string();
        let msg = object
            .value("detailMessage")
            .ok()
            .and_then(|v| v.as_string().ok())
            .unwrap_or_default();
        return (Some(class), msg);
    }
    (None, err.to_string())
}

const SIGNED_APP_SOURCE: &str = r#"
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.CodeSigner;
import java.security.CodeSource;
import java.security.ProtectionDomain;
import java.security.cert.Certificate;
import java.util.PropertyPermission;

public class SignedApp {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        ProtectionDomain pd = SignedApp.class.getProtectionDomain();
        CodeSource cs = pd != null ? pd.getCodeSource() : null;
        Certificate[] certs = cs != null ? cs.getCertificates() : null;
        CodeSigner[] signers = cs != null ? cs.getCodeSigners() : null;
        Object[] classSigners = SignedApp.class.getSigners();
        System.out.println("certs=" + (certs != null && certs.length > 0));
        System.out.println("codeSigners=" + (signers != null && signers.length > 0));
        System.out.println("classSigners=" + (classSigners != null && classSigners.length > 0));
        try {
            AccessController.checkPermission(new PropertyPermission("jar.signed.prop", "read"));
            System.out.println("signedProp=ALLOWED");
        } catch (AccessControlException e) {
            System.out.println("signedProp=DENIED");
        }
        try {
            AccessController.checkPermission(new PropertyPermission("jar.denied.prop", "read"));
            System.out.println("deniedProp=ALLOWED");
        } catch (AccessControlException e) {
            System.out.println("deniedProp=DENIED");
        }
    }
}
"#;

const TAMPERED_APP_SOURCE: &str = r#"
public class SignedApp {
    public static void main(String[] args) {
        System.out.println("TAMPERED_EXECUTED");
    }
}
"#;

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end signed and tampered JAR verification covers keytool, jarsigner, -jar, and -cp"
)]
async fn test_signed_jar_and_cp_verification_and_signedby_policy() -> Result<()> {
    let home = jdk_home(JAVA_17_VERSION).await?;
    let temp_dir = TempDir::new()?;
    let root = temp_dir.path();
    let classes_dir = root.join("classes");
    let tampered_classes_dir = root.join("tampered_classes");
    std::fs::create_dir_all(&classes_dir)?;
    std::fs::create_dir_all(&tampered_classes_dir)?;

    let src = root.join("SignedApp.java");
    std::fs::write(&src, SIGNED_APP_SOURCE)?;
    run_jdk_tool(
        &home,
        "javac",
        &["-d", &classes_dir.to_string_lossy(), &src.to_string_lossy()],
    )?;

    let signed_jar = root.join("signed.jar");
    run_jdk_tool(
        &home,
        "jar",
        &[
            "cfe",
            &signed_jar.to_string_lossy(),
            "SignedApp",
            "-C",
            &classes_dir.to_string_lossy(),
            ".",
        ],
    )?;

    let keystore = root.join("signer.jks");
    run_jdk_tool(
        &home,
        "keytool",
        &[
            "-genkeypair",
            "-alias",
            "signer",
            "-keyalg",
            "RSA",
            "-keysize",
            "2048",
            "-dname",
            "CN=RistrettoSignedJarTest",
            "-validity",
            "365",
            "-keystore",
            &keystore.to_string_lossy(),
            "-storetype",
            "JKS",
            "-storepass",
            "changeit",
            "-keypass",
            "changeit",
        ],
    )?;

    run_jdk_tool(
        &home,
        "jarsigner",
        &[
            "-keystore",
            &keystore.to_string_lossy(),
            "-storetype",
            "JKS",
            "-storepass",
            "changeit",
            "-keypass",
            "changeit",
            &signed_jar.to_string_lossy(),
            "signer",
        ],
    )?;

    let policy_path = root.join("signedby.policy");
    let ks_url = file_url(&keystore)?;
    let policy_content = format!(
        "keystore \"{ks_url}\", \"JKS\";\n\
         grant signedBy \"signer\" {{\n\
             permission java.lang.RuntimePermission \"getProtectionDomain\";\n\
             permission java.util.PropertyPermission \"jar.signed.prop\", \"read\";\n\
         }};\n"
    );
    std::fs::write(&policy_path, policy_content)?;
    let policy_prop = format!("={}", policy_path.to_string_lossy());

    // 1. Execute signed JAR via `-jar` with SecurityManager + `grant signedBy` policy.
    let stdout_jar = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
    let config = ConfigurationBuilder::new()
        .java_version(JAVA_17_VERSION)
        .jar(signed_jar.clone())
        .add_system_property("java.security.manager", "default")
        .add_system_property("java.security.policy", policy_prop.clone())
        .stdout(stdout_jar.clone())
        .build()?;
    let vm = VM::new(config).await?;
    vm.invoke_main(&[] as &[&str]).await?;
    let out = String::from_utf8_lossy(stdout_jar.lock().await.get_ref()).into_owned();
    assert!(
        out.contains("certs=true"),
        "expected certs=true, got:\n{out}"
    );
    assert!(
        out.contains("codeSigners=true"),
        "expected codeSigners=true, got:\n{out}"
    );
    assert!(
        out.contains("classSigners=true"),
        "expected classSigners=true, got:\n{out}"
    );
    assert!(
        out.contains("signedProp=ALLOWED"),
        "expected signedProp=ALLOWED, got:\n{out}"
    );
    assert!(
        out.contains("deniedProp=DENIED"),
        "expected deniedProp=DENIED, got:\n{out}"
    );

    // 2. Execute the same signed JAR via `-cp` with SecurityManager + `grant signedBy` policy.
    let stdout_cp = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
    let config = ConfigurationBuilder::new()
        .java_version(JAVA_17_VERSION)
        .class_path(ClassPath::from(std::slice::from_ref(&signed_jar)))
        .main_class("SignedApp")
        .add_system_property("java.security.manager", "default")
        .add_system_property("java.security.policy", policy_prop)
        .stdout(stdout_cp.clone())
        .build()?;
    let vm = VM::new(config).await?;
    vm.invoke_main(&[] as &[&str]).await?;
    let out = String::from_utf8_lossy(stdout_cp.lock().await.get_ref()).into_owned();
    assert!(
        out.contains("certs=true"),
        "expected certs=true, got:\n{out}"
    );
    assert!(
        out.contains("codeSigners=true"),
        "expected codeSigners=true, got:\n{out}"
    );
    assert!(
        out.contains("classSigners=true"),
        "expected classSigners=true, got:\n{out}"
    );
    assert!(
        out.contains("signedProp=ALLOWED"),
        "expected signedProp=ALLOWED, got:\n{out}"
    );
    assert!(
        out.contains("deniedProp=DENIED"),
        "expected deniedProp=DENIED, got:\n{out}"
    );

    // 3. Tamper with SignedApp.class inside a copy of signed.jar and verify BOTH `-jar` and `-cp`
    //    throw `java.lang.SecurityException` even with NO SecurityManager installed.
    let tampered_src = root.join("TamperedSrc");
    std::fs::create_dir_all(&tampered_src)?;
    let tampered_java = tampered_src.join("SignedApp.java");
    std::fs::write(&tampered_java, TAMPERED_APP_SOURCE)?;
    run_jdk_tool(
        &home,
        "javac",
        &[
            "-d",
            &tampered_classes_dir.to_string_lossy(),
            &tampered_java.to_string_lossy(),
        ],
    )?;

    let tampered_jar = root.join("tampered.jar");
    std::fs::copy(&signed_jar, &tampered_jar)?;
    run_jdk_tool(
        &home,
        "jar",
        &[
            "uf",
            &tampered_jar.to_string_lossy(),
            "-C",
            &tampered_classes_dir.to_string_lossy(),
            "SignedApp.class",
        ],
    )?;

    let config = ConfigurationBuilder::new()
        .java_version(JAVA_17_VERSION)
        .jar(tampered_jar.clone())
        .build()?;
    let vm = VM::new(config).await?;
    let err = vm
        .invoke_main(&[] as &[&str])
        .await
        .expect_err("tampered -jar must fail with SecurityException");
    let (cls, msg) = describe_throwable(&err);
    assert_eq!(
        cls.as_deref(),
        Some("java/lang/SecurityException"),
        "expected SecurityException for tampered -jar, got {cls:?}: {msg}"
    );

    let config = ConfigurationBuilder::new()
        .java_version(JAVA_17_VERSION)
        .class_path(ClassPath::from(&[tampered_jar]))
        .main_class("SignedApp")
        .build()?;
    let vm = VM::new(config).await?;
    let err = vm
        .invoke_main(&[] as &[&str])
        .await
        .expect_err("tampered -cp must fail with SecurityException");
    let (cls, msg) = describe_throwable(&err);
    assert_eq!(
        cls.as_deref(),
        Some("java/lang/SecurityException"),
        "expected SecurityException for tampered -cp, got {cls:?}: {msg}"
    );

    Ok(())
}

const CUSTOM_JAR_SM_SOURCE: &str = r#"
import java.security.Permission;

@SuppressWarnings("removal")
public class CustomJarSM extends SecurityManager {
    @Override
    public void checkPermission(Permission perm) {
        // Allow startup and stdout so main can report the active class name.
    }
}
"#;

const CUSTOM_JAR_APP_SOURCE: &str = r#"
public class JarApp {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        SecurityManager sm = System.getSecurityManager();
        System.out.println("sm=" + (sm != null ? sm.getClass().getName() : "null"));
    }
}
"#;

#[tokio::test]
async fn test_custom_security_manager_loaded_from_jar() -> Result<()> {
    for java_version in [JAVA_8_VERSION, JAVA_17_VERSION, JAVA_21_VERSION] {
        let home = jdk_home(java_version).await?;
        let temp_dir = TempDir::new()?;
        let root = temp_dir.path();
        let classes_dir = root.join("classes");
        std::fs::create_dir_all(&classes_dir)?;

        let sm_src = root.join("CustomJarSM.java");
        let app_src = root.join("JarApp.java");
        std::fs::write(&sm_src, CUSTOM_JAR_SM_SOURCE)?;
        std::fs::write(&app_src, CUSTOM_JAR_APP_SOURCE)?;
        run_jdk_tool(
            &home,
            "javac",
            &[
                "-d",
                &classes_dir.to_string_lossy(),
                &sm_src.to_string_lossy(),
                &app_src.to_string_lossy(),
            ],
        )?;

        let app_jar = root.join("app.jar");
        run_jdk_tool(
            &home,
            "jar",
            &[
                "cfe",
                &app_jar.to_string_lossy(),
                "JarApp",
                "-C",
                &classes_dir.to_string_lossy(),
                ".",
            ],
        )?;

        let stdout = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let config = ConfigurationBuilder::new()
            .java_version(java_version)
            .jar(app_jar)
            .add_system_property("java.security.manager", "CustomJarSM")
            .stdout(stdout.clone())
            .build()?;
        let vm = VM::new(config).await?;
        vm.invoke_main(&[] as &[&str]).await?;
        let out = String::from_utf8_lossy(stdout.lock().await.get_ref()).into_owned();
        assert_eq!(
            out.trim(),
            "sm=CustomJarSM",
            "Java {java_version}: expected sm=CustomJarSM, got {out:?}"
        );
    }
    Ok(())
}

const SET_SM_WARNING_SOURCE: &str = r#"
import java.security.Permission;

public class SetSmApp {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        System.setSecurityManager(new SecurityManager() {
            @Override
            public void checkPermission(Permission perm) {}
        });
        System.out.println("installed=" + (System.getSecurityManager() != null));
        System.setSecurityManager(null);
    }
}
"#;

const STARTUP_SM_WARNING_SOURCE: &str = r#"
public class StartupSmApp {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        System.out.println("present=" + (System.getSecurityManager() != null));
    }
}
"#;

#[tokio::test]
async fn test_jep411_stderr_deprecation_warnings() -> Result<()> {
    // 1. Java 17 dynamic System.setSecurityManager emits JEP 411 stderr warning.
    {
        let home = jdk_home(JAVA_17_VERSION).await?;
        let temp_dir = TempDir::new()?;
        let root = temp_dir.path();
        let src = root.join("SetSmApp.java");
        std::fs::write(&src, SET_SM_WARNING_SOURCE)?;
        run_jdk_tool(
            &home,
            "javac",
            &["-d", &root.to_string_lossy(), &src.to_string_lossy()],
        )?;

        let stdout = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let stderr = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_17_VERSION)
            .class_path(ClassPath::from(&[root.to_path_buf()]))
            .main_class("SetSmApp")
            .stdout(stdout.clone())
            .stderr(stderr.clone())
            .build()?;
        let vm = VM::new(config).await?;
        vm.invoke_main(&[] as &[&str]).await?;
        let out = String::from_utf8_lossy(stdout.lock().await.get_ref()).into_owned();
        let err = String::from_utf8_lossy(stderr.lock().await.get_ref()).into_owned();
        assert_eq!(out.trim(), "installed=true");
        assert!(
            err.contains("WARNING: System::setSecurityManager has been called"),
            "expected JEP 411 setSecurityManager warning on Java 17 stderr, got:\n{err}"
        );
    }

    // 2. Java 21 `-Djava.security.manager=default` and `-Djava.security.manager=allow` emit JEP 411 warnings.
    {
        let home = jdk_home(JAVA_21_VERSION).await?;
        let temp_dir = TempDir::new()?;
        let root = temp_dir.path();
        let startup_src = root.join("StartupSmApp.java");
        let set_src = root.join("SetSmApp.java");
        std::fs::write(&startup_src, STARTUP_SM_WARNING_SOURCE)?;
        std::fs::write(&set_src, SET_SM_WARNING_SOURCE)?;
        run_jdk_tool(
            &home,
            "javac",
            &[
                "-d",
                &root.to_string_lossy(),
                &startup_src.to_string_lossy(),
                &set_src.to_string_lossy(),
            ],
        )?;

        let stdout = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let stderr = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_21_VERSION)
            .class_path(ClassPath::from(&[root.to_path_buf()]))
            .main_class("StartupSmApp")
            .add_system_property("java.security.manager", "default")
            .stdout(stdout.clone())
            .stderr(stderr.clone())
            .build()?;
        let vm = VM::new(config).await?;
        vm.invoke_main(&[] as &[&str]).await?;
        let out = String::from_utf8_lossy(stdout.lock().await.get_ref()).into_owned();
        let err = String::from_utf8_lossy(stderr.lock().await.get_ref()).into_owned();
        assert_eq!(out.trim(), "present=true");
        assert!(
            err.contains("WARNING: A command line option has enabled the Security Manager"),
            "expected JEP 411 startup warning on Java 21 stderr, got:\n{err}"
        );

        let stdout = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let stderr = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_21_VERSION)
            .class_path(ClassPath::from(&[root.to_path_buf()]))
            .main_class("SetSmApp")
            .add_system_property("java.security.manager", "allow")
            .stdout(stdout.clone())
            .stderr(stderr.clone())
            .build()?;
        let vm = VM::new(config).await?;
        vm.invoke_main(&[] as &[&str]).await?;
        let out = String::from_utf8_lossy(stdout.lock().await.get_ref()).into_owned();
        let err = String::from_utf8_lossy(stderr.lock().await.get_ref()).into_owned();
        assert_eq!(out.trim(), "installed=true");
        assert!(
            err.contains("WARNING: System::setSecurityManager has been called"),
            "expected JEP 411 dynamic warning on Java 21 stderr with allow, got:\n{err}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn test_jep486_java25_startup_rejection() -> Result<()> {
    for value in ["allow", "default", ""] {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .add_system_property("java.security.manager", value)
            .build()?;
        let err = VM::new(config)
            .await
            .expect_err("Java 25 must reject -Djava.security.manager per JEP 486");
        let (cls, msg) = describe_throwable(&err);
        assert_eq!(
            cls.as_deref(),
            Some("java/lang/Error"),
            "Java 25 with -Djava.security.manager={value:?} expected java/lang/Error, got {cls:?}: {msg}"
        );
        assert!(
            msg.contains("Enabling a Security Manager is not supported"),
            "unexpected Java 25 startup error message for {value:?}: {msg}"
        );
    }

    // `-Djava.security.manager=disallow` remains accepted on Java 25.
    let config = ConfigurationBuilder::new()
        .java_version(JAVA_25_VERSION)
        .add_system_property("java.security.manager", "disallow")
        .build()?;
    let _vm = VM::new(config).await?;
    Ok(())
}
