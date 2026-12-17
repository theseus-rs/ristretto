use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn javac(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_javac"));
    cmd.current_dir(dir)
        .env_remove("CLASSPATH")
        .env_remove("RISTRETTO_LOG")
        .env_remove("RISTRETTO_JAVAC_BACKEND")
        .env("JAVA_VERSION", "25");
    cmd
}

fn success(output: &Output) {
    assert!(output.status.success(), "{output:?}");
}

mod dispatch {
    use super::{Command, Path, fs, javac, success};
    use ristretto_classloader::runtime;
    use ristretto_javac::{Compiler, Error};

    fn command(dir: &Path, logged: bool) -> Command {
        let mut cmd = javac(dir);
        cmd.env_remove("RUST_LOG")
            .env_remove("RISTRETTO_ERROR_FORMAT");
        if logged {
            cmd.env("RISTRETTO_LOG", "warn");
        }
        cmd
    }

    #[tokio::test]
    async fn configured_home_precedes_cached_jdk() {
        let (jdk17, _, _) = runtime::version_class_loader("17").await.expect("JDK 17");
        let (jdk25, _, _) = runtime::version_class_loader("25").await.expect("JDK 25");
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::write(dir.join("T.java"), "class T {}").expect("source");
        for logged in [false, true] {
            let output = command(dir, logged)
                .env_remove("RISTRETTO_JDK_25_HOME")
                .env_remove("RISTRETTO_JDKS_DIR")
                .env("RISTRETTO_JDK_HOME", &jdk17)
                .env("JAVA_HOME", &jdk25)
                .arg("T.java")
                .output()
                .expect("compile");
            success(&output);
            let bytes = fs::read(dir.join("T.class")).expect("class");
            assert_eq!(bytes.get(6..8), Some([0, 61].as_slice()), "logged={logged}");
            fs::remove_file(dir.join("T.class")).expect("reset output");
        }
    }

    #[test]
    fn processor_diagnostics_reach_fallback() {
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::write(dir.join("T.java"), "class T {}").expect("source");
        fs::write(
            dir.join("processor.args"),
            "-proc:only -XprintProcessorInfo",
        )
        .expect("args");
        for (logged, args) in [
            (false, &["-proc:only", "-XprintRounds", "T.java"][..]),
            (true, &["@processor.args", "T.java"][..]),
        ] {
            let output = command(dir, logged).args(args).output().expect("compile");
            #[cfg(feature = "openjdk")]
            success(&output);
            #[cfg(not(feature = "openjdk"))]
            {
                assert_eq!(output.status.code(), Some(2), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("OpenJDK"),
                    "{output:?}"
                );
            }
            assert!(!dir.join("T.class").exists());
        }
    }

    #[test]
    fn processor_fallback_accepts_openjdk_module_flags() {
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::write(dir.join("T.java"), "class T {}").expect("source");
        fs::write(
            dir.join("processor.args"),
            "--add-reads java.base=ALL-UNNAMED -proc:only T.java",
        )
        .expect("args");
        for (logged, args) in [
            (
                false,
                &[
                    "-proc:only",
                    "--add-reads",
                    "java.base=ALL-UNNAMED",
                    "T.java",
                ][..],
            ),
            (true, &["@processor.args"][..]),
        ] {
            let output = command(dir, logged).args(args).output().expect("compile");
            #[cfg(feature = "openjdk")]
            success(&output);
            #[cfg(not(feature = "openjdk"))]
            {
                assert_eq!(output.status.code(), Some(2), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("OpenJDK"),
                    "{output:?}"
                );
            }
            assert!(!dir.join("T.class").exists());
        }
    }

    #[test]
    fn cli_info_respects_diagnostic_file() {
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::write(dir.join("T.java"), "class T {}").expect("source");
        for (flag, expected) in [("-version", "javac "), ("--help", "Usage: javac")] {
            for with_source in [true, false] {
                let mut cmd = command(dir, false);
                cmd.args(["-Xstdout", "info.txt", flag]);
                if with_source {
                    cmd.arg("T.java");
                }
                let output = cmd.output().expect("compile");
                success(&output);
                assert!(output.stdout.is_empty(), "{output:?}");
                let path = dir.join("info.txt");
                let info = fs::read_to_string(&path).expect("redirected text");
                assert!(info.contains(expected), "{info}");
                fs::remove_file(path).expect("reset log");
                if with_source {
                    assert!(dir.join("T.class").is_file());
                    fs::remove_file(dir.join("T.class")).expect("reset output");
                }
            }
        }
    }

    #[test]
    fn help_with_sources_still_compiles() {
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::write(dir.join("T.java"), "class T {}").expect("source");
        fs::write(dir.join("Bad.java"), "class Bad { int v = false; }").expect("source");
        for logged in [false, true] {
            let output = command(dir, logged)
                .args(["--help", "T.java"])
                .output()
                .expect("compile");
            success(&output);
            assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: javac"));
            assert!(dir.join("T.class").is_file(), "logged={logged}");
            fs::remove_file(dir.join("T.class")).expect("reset output");
            let bad = command(dir, logged)
                .args(["-help", "Bad.java"])
                .output()
                .expect("error");
            assert_eq!(bad.status.code(), Some(1), "{bad:?}");
            assert!(String::from_utf8_lossy(&bad.stderr).contains("Bad.java"));
        }
    }

    #[test]
    fn selected_jdk_bounds_source_and_target() {
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::write(dir.join("T.java"), "class T {}").expect("source");
        for logged in [false, true] {
            for (jdk, flag, level) in [
                ("17", "--source", "21"),
                ("17", "-target", "21"),
                ("25", "-source", "7"),
            ] {
                let output = command(dir, logged)
                    .env("JAVA_VERSION", jdk)
                    .args([flag, level, "T.java"])
                    .output()
                    .expect("compile");
                assert_eq!(output.status.code(), Some(2), "{flag}: {output:?}");
                assert!(!dir.join("T.class").exists());
            }
        }
    }

    #[tokio::test]
    async fn memory_compilation_respects_selected_jdk() {
        let compiler = Compiler::builder()
            .java_version("17")
            .build()
            .await
            .expect("compiler");
        for flag in ["--source=21", "--target=21"] {
            let result = compiler
                .compile_source_with_options("T", "class T {}", &[flag])
                .await;
            assert!(
                matches!(result, Err(Error::InvalidArguments)),
                "{flag}: {result:?}"
            );
        }
        compiler.shutdown().await.expect("shutdown");
    }

    #[cfg(test)]
    fn expect_invalid_path(args: [&str; 2]) {
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::write(dir.join("T.java"), "class T {}").expect("source");
        fs::write(dir.join("bad.jar"), "broken").expect("jar");
        for logged in [false, true] {
            let output = command(dir, logged)
                .args(args)
                .arg("T.java")
                .output()
                .expect("compile");
            assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
            assert_ne!(output.stderr, b"");
            assert!(!dir.join("T.class").exists());
        }
    }

    #[test]
    fn corrupt_classpath_archive_is_an_argument_error() {
        expect_invalid_path(["-cp", "bad.jar"]);
    }

    #[test]
    fn regular_file_as_output_directory_is_an_argument_error() {
        for flag in ["-d", "-s", "-h"] {
            expect_invalid_path([flag, "T.java"]);
        }
    }
}

#[test]
fn single_file_deep_expression_on_default_stack() {
    let tmp = tempfile::tempdir().expect("dir");
    let dir = tmp.path();
    let sum = vec!["x"; 500].join("+");
    fs::write(
        dir.join("T.java"),
        format!("class T {{ static int sum(int x) {{ return {sum}; }} }}"),
    )
    .expect("source");
    success(&javac(dir).arg("T.java").output().expect("single unit"));
    assert!(dir.join("T.class").exists());
}

#[test]
fn empty_classpath_means_current_directory() {
    let tmp = tempfile::tempdir().expect("dir");
    let dir = tmp.path();
    fs::write(dir.join("Dep.java"), "class Dep {}").expect("dependency");
    success(&javac(dir).arg("Dep.java").output().expect("compile Dep"));
    fs::remove_file(dir.join("Dep.java")).expect("binary only");
    fs::write(dir.join("T.java"), "class T { Dep d; }").expect("source");
    success(
        &javac(dir)
            .args(["-cp", "", "T.java"])
            .output()
            .expect("compile T"),
    );
    assert!(dir.join("T.class").exists());
}

#[test]
fn async_classpath_override_ignores_invalid_env_jar() {
    let tmp = tempfile::tempdir().expect("dir");
    let dir = tmp.path();
    fs::write(dir.join("invalid.jar"), "invalid").expect("broken jar");
    fs::write(dir.join("T.java"), "class T {}").expect("source");
    success(
        &javac(dir)
            .env("CLASSPATH", "invalid.jar")
            .env("RISTRETTO_LOG", "warn")
            .args(["-cp", ".", "T.java"])
            .output()
            .expect("async compile"),
    );
    assert!(dir.join("T.class").exists());
}

#[cfg(feature = "openjdk")]
#[test]
fn pre23_implicit_processor_discovery_and_proc_none() {
    let tmp = tempfile::tempdir().expect("dir");
    let dir = tmp.path();
    fs::write(dir.join("Generator.java"),r#"
        import javax.annotation.processing.*;
        import javax.lang.model.element.*;
        import java.util.Set;
        @SupportedAnnotationTypes("*")
        @SupportedSourceVersion(javax.lang.model.SourceVersion.RELEASE_17)
        public class Generator extends AbstractProcessor {
            boolean generated;
            public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
                if (!generated) {
                    generated = true;
                    try (java.io.Writer w = processingEnv.getFiler().createSourceFile("Generated").openWriter()) {
                        w.write("class Generated {}");
                    } catch (java.io.IOException ex) { throw new RuntimeException(ex); }
                }
                return true;
            }
        }"#).expect("processor");
    fs::create_dir_all(dir.join("processors/META-INF/services")).expect("services");
    success(
        &javac(dir)
            .args(["--release", "17", "-d", "processors", "Generator.java"])
            .output()
            .expect("compile processor"),
    );
    fs::write(
        dir.join("processors/META-INF/services/javax.annotation.processing.Processor"),
        "Generator\n",
    )
    .expect("register");
    fs::write(dir.join("T.java"), "class T { Generated g; }").expect("source");
    for (jdk, option) in [("17", "-proc:none"), ("25", "--release=17")] {
        let output = javac(dir)
            .env("JAVA_VERSION", jdk)
            .args([option, "-cp", "processors", "T.java"])
            .output()
            .expect("processing off");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!dir.join("Generated.java").exists());
    }
    success(
        &javac(dir)
            .env("JAVA_VERSION", "17")
            .args(["-cp", "processors", "T.java"])
            .output()
            .expect("discover processor"),
    );
    assert!(dir.join("T.class").exists());
    assert!(dir.join("Generated.class").exists());
}
