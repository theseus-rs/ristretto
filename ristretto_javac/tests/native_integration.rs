#![cfg(all(feature = "ristretto", not(target_family = "wasm")))]

use ristretto_javac::{Compiler, Error};
use std::fs;
use std::path::Path;
use std::process::Command;

fn jdk_tool(jdk: &Path, name: &str) -> std::path::PathBuf {
    jdk.join("bin")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn javac(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_javac"));
    command.current_dir(dir).env("JAVA_VERSION", "25");
    for key in [
        "CLASSPATH",
        "JDK_JAVAC_OPTIONS",
        "RISTRETTO_JAVAC_BACKEND",
        "RISTRETTO_ERROR_FORMAT",
        "RISTRETTO_LOG",
        "RUST_LOG",
    ] {
        command.env_remove(key);
    }
    command
}

#[test]
fn jdk_javac_options_precede_command_line() {
    let tmp = tempfile::tempdir().expect("project");
    let dir = tmp.path();
    fs::write(dir.join("T.java"), "class T {}").expect("source");
    fs::write(dir.join("my args"), "--release 11").expect("arguments");
    for logged in [false, true] {
        let mut command = javac(dir);
        if logged {
            command.env("RISTRETTO_LOG", "warn");
        }
        let result = command
            .env("JDK_JAVAC_OPTIONS", r#"@"my args" -d 'out dir'"#)
            .arg("T.java")
            .output()
            .expect("compile");
        assert!(result.status.success(), "{result:?}");
        let class = dir.join("out dir/T.class");
        assert!(class.is_file(), "ignored -d, logged={logged}");
        assert_eq!(
            fs::read(&class).expect("class").get(6..8),
            Some([0, 55].as_slice())
        );
        fs::remove_file(class).expect("reset");
    }
    let bad = javac(dir)
        .env("JDK_JAVAC_OPTIONS", "-d 'unclosed")
        .arg("T.java")
        .output()
        .expect("compile");
    assert_eq!(bad.status.code(), Some(2), "{bad:?}");
    assert!(String::from_utf8_lossy(&bad.stderr).contains("JDK_JAVAC_OPTIONS"));
    for (env, status) in [("  --release 11", 2), ("-d ''", 2), ("--release 11 ''", 0)] {
        let result = javac(dir)
            .env("JDK_JAVAC_OPTIONS", env)
            .arg("T.java")
            .output()
            .expect("empty argument");
        assert_eq!(result.status.code(), Some(status), "{env:?} {result:?}");
    }
    let override_flag = javac(dir)
        .env("JDK_JAVAC_OPTIONS", "--release 11")
        .args(["--release", "17", "T.java"])
        .output()
        .expect("override");
    assert!(override_flag.status.success(), "{override_flag:?}");
    assert_eq!(
        fs::read(dir.join("T.class")).expect("class").get(6..8),
        Some([0, 61].as_slice())
    );
}

#[tokio::test]
async fn user_dir_resolves_files_options_and_classpaths() {
    let tmp = tempfile::tempdir().expect("project");
    let dir = tmp.path();
    let cwd = std::env::current_dir().expect("cwd");
    let compiler = Compiler::builder()
        .add_system_property("user.dir", dir.to_string_lossy())
        .build()
        .await
        .expect("compiler");
    fs::write(dir.join("ProjectDep.java"), "public class ProjectDep {}").expect("dependency");
    compiler
        .compile(&["-d", "lib", "ProjectDep.java"])
        .await
        .expect("relative files");
    assert!(dir.join("lib/ProjectDep.class").is_file());
    fs::remove_file(dir.join("ProjectDep.java")).expect("binary only");
    let src = "class Use { ProjectDep d; }";
    compiler
        .compile_source_with_options("Use", src, &["--class-path=lib"])
        .await
        .expect("memory");
    fs::write(dir.join("Use.java"), src).expect("source");
    fs::write(dir.join("opts"), "-cp lib -d out -Xstdout log Use.java").expect("argfile");
    compiler.compile(&["@opts"]).await.expect("argfile");
    assert!(dir.join("out/Use.class").is_file());
    assert!(dir.join("log").is_file());
    fs::write(dir.join("Local.java"), "class Local {}").expect("source");
    compiler
        .compile(&["Local.java"])
        .await
        .expect("beside source");
    compiler
        .compile_source("Example", "class Example { Local x; }")
        .await
        .expect("default classpath");
    assert_eq!(std::env::current_dir().expect("cwd"), cwd);
    compiler.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn auto_start_plugin_checks_files_and_memory() {
    let tmp = tempfile::tempdir().expect("project");
    let dir = tmp.path();
    fs::write(dir.join("Check.java"), r#"
        import com.sun.source.util.*;
        public class Check implements Plugin, TaskListener {
            public String getName() { return "Check"; }
            public boolean autoStart() { return true; }
            Trees trees;
            public void init(JavacTask task, String... args) {
                trees = Trees.instance(task);
                task.addTaskListener(this);
            }
            public void finished(TaskEvent event) {
                if (event.getKind() == TaskEvent.Kind.PARSE) {
                    var unit = event.getCompilationUnit();
                    trees.printMessage(javax.tools.Diagnostic.Kind.ERROR, "check failed", unit, unit);
                }
            }
        }"#).expect("plugin");
    let (jdk, _, _) = ristretto_classloader::runtime::version_class_loader("25")
        .await
        .expect("JDK");
    let plugin = Command::new(jdk_tool(&jdk, "javac"))
        .current_dir(dir)
        .args(["--release", "17", "-d", "lib", "Check.java"])
        .output()
        .expect("plugin");
    assert!(plugin.status.success(), "{plugin:?}");
    fs::create_dir_all(dir.join("lib/META-INF/services")).expect("services");
    fs::write(
        dir.join("lib/META-INF/services/com.sun.source.util.Plugin"),
        "Check\n",
    )
    .expect("service");
    fs::write(dir.join("T.java"), "class T {}").expect("source");
    let result = javac(dir)
        .args(["-proc:none", "-cp", "lib", "T.java"])
        .output()
        .expect("run");
    let (code, expected) = if cfg!(feature = "openjdk") {
        (1, "check failed")
    } else {
        (2, "OpenJDK")
    };
    assert_eq!(result.status.code(), Some(code), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains(expected),
        "{result:?}"
    );
    assert!(!dir.join("T.class").exists());
    let jar = Command::new(jdk_tool(&jdk, "jar"))
        .current_dir(dir)
        .args(["cf", "checks.jar", "-C", "lib", "."])
        .output()
        .expect("plugin archive");
    assert!(jar.status.success(), "{jar:?}");
    let ignored = javac(dir)
        .args([
            "-proc:none",
            "-cp",
            "checks.jar",
            "-processorpath",
            ".",
            "T.java",
        ])
        .output()
        .expect("explicit processor path");
    assert!(ignored.status.success(), "{ignored:?}");
    fs::remove_file(dir.join("T.class")).expect("compiled without plugin");
    let from_jar = javac(dir)
        .args(["-proc:none", "-processorpath", "checks.jar", "T.java"])
        .output()
        .expect("plugin on processor path");
    assert_eq!(from_jar.status.code(), Some(code), "{from_jar:?}");
    assert!(
        String::from_utf8_lossy(&from_jar.stderr).contains(expected),
        "{from_jar:?}"
    );
    assert!(!dir.join("T.class").exists());
    let compiler = Compiler::default().await.expect("compiler");
    let path = dir.join("lib");
    let result = compiler
        .compile_source_with_options("T", "class T {}", &["-cp", path.to_str().expect("path")])
        .await;
    if cfg!(feature = "openjdk") {
        assert!(
            matches!(result, Err(Error::CompilationFailed)),
            "{result:?}"
        );
    } else {
        assert!(matches!(result, Err(Error::InvalidArguments)), "{result:?}");
    }
    compiler.shutdown().await.expect("shutdown");
}

#[test]
fn openjdk_only_flags_dispatch_before_processors_or_doclint() {
    let tmp = tempfile::tempdir().expect("project");
    let dir = tmp.path();
    fs::write(dir.join("T.java"), "class T {}").expect("source");
    for args in [
        &["--disable-line-doc-comments", "-Xdoclint:all", "T.java"][..],
        &["--disable-line-doc-comments", "-proc:only", "T.java"],
        &[
            "-source", "8", "-target", "8", "-profile", "compact1", "T.java",
        ],
        &[
            "-source",
            "8",
            "-target",
            "8",
            "-Xbootclasspath/a:.",
            "T.java",
        ],
        &["-X"],
        &["--help-extra"],
        &["--help-lint"],
    ] {
        let output = javac(dir).args(args).output().expect("dispatch");
        if cfg!(feature = "openjdk") {
            assert!(output.status.success(), "{args:?} {output:?}");
        } else {
            assert_eq!(output.status.code(), Some(2));
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("OpenJDK"),
                "{args:?} {output:?}"
            );
        }
    }
}

#[tokio::test]
async fn legacy_platform_directories_supply_jars() {
    let tmp = tempfile::tempdir().expect("project");
    let dir = tmp.path();
    let (jdk, _, _) = ristretto_classloader::runtime::version_class_loader("25")
        .await
        .expect("JDK");
    fs::write(dir.join("Ext.java"), "package lib; public class Ext {}").expect("dependency");
    fs::write(dir.join("T.java"), "class T { lib.Ext e; }").expect("source");
    fs::create_dir_all(dir.join("jars")).expect("jar directory");
    let compile = javac(dir)
        .args(["--release", "8", "-d", "deps", "Ext.java"])
        .output()
        .expect("compile dependency");
    assert!(compile.status.success(), "{compile:?}");
    let jar = Command::new(jdk_tool(&jdk, "jar"))
        .current_dir(dir)
        .args(["cf", "jars/ext.jar", "-C", "deps", "."])
        .output()
        .expect("jar");
    assert!(jar.status.success(), "{jar:?}");
    for option in ["-extdirs", "-endorseddirs"] {
        let result = javac(dir)
            .args(["-source", "8", "-target", "8", option, "jars", "T.java"])
            .output()
            .expect("compile");
        assert!(result.status.success(), "{option} {result:?}");
        fs::remove_file(dir.join("T.class")).expect("generated class");
    }
}
