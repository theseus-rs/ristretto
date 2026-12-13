#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning async tests"
)]

use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25};
#[cfg(feature = "ristretto")]
use ristretto_javac::ErrorFormat;
use ristretto_javac::{CompiledClasses, Compiler, CompilerBackend, Error, JavaSource};
#[cfg(feature = "openjdk")]
use ristretto_javac::{ConfigurationBuilder, Memory, VM};
#[cfg(feature = "openjdk")]
use ristretto_vm::{ClassPath, ClassPathEntry};
use std::error;
use std::ffi::OsString;
use std::fs;

type TestResult<T = ()> = Result<T, Box<dyn error::Error>>;

#[cfg(feature = "openjdk")]
#[tokio::test(flavor = "current_thread")]
async fn configured_classpath_for_file_and_memory_compilation() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let lib = tmp.path().join("library with spaces");
    let other = tmp.path().join("other");
    let dep = tmp.path().join("Dep.java");
    let source = tmp.path().join("Use.java");
    let producer = Compiler::default().await?;
    for (dir, ty) in [(&lib, "int"), (&other, "String")] {
        fs::create_dir_all(dir)?;
        fs::write(
            &dep,
            format!("package dependency; public class Dep {{ public static {ty} value; }}"),
        )?;
        producer
            .compile(&[OsString::from("-d"), dir.into(), dep.clone().into()])
            .await?;
    }
    producer.shutdown().await?;

    let configuration = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[&lib]))
        .build()?;
    let compiler = Compiler::new(configuration).await?;
    let client = "class Use { int n = dependency.Dep.value; }";
    fs::write(&source, client)?;
    let memory = compiler.compile_source("Use", client).await;
    let file = compiler.compile(&[source]).await;
    assert!(
        memory.is_ok() && file.is_ok(),
        "memory={memory:?}, file={file:?}"
    );
    assert!(tmp.path().join("Use.class").is_file());
    let override_options = [OsString::from("-cp"), other.into_os_string()];
    compiler
        .compile_source_with_options(
            "Use",
            "class Use { String s = dependency.Dep.value; }",
            &override_options,
        )
        .await?;
    compiler.shutdown().await?;
    Ok(())
}

#[cfg(feature = "ristretto")]
#[tokio::test(flavor = "current_thread")]
async fn option_warnings_in_memory() -> TestResult {
    use std::sync::Arc;
    use tokio::sync::Mutex;
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let compiler = Compiler::builder()
        .java_version("25")
        .stderr(stderr.clone())
        .build()
        .await?;
    for (flags, category) in [
        (&["--release", "8", "-Werror"][..], "[options]"),
        (
            &["-Xlint:path", "-cp", "nonexistent-jar-98261.jar", "-Werror"],
            "[path]",
        ),
    ] {
        stderr.lock().await.clear();
        let result = compiler
            .compile_source_with_options("T", "class T {}", flags)
            .await;
        assert!(matches!(result, Err(Error::CompilationFailed)), "{flags:?}");
        assert!(String::from_utf8_lossy(&stderr.lock().await).contains(category));
    }
    compiler.shutdown().await?;
    let older = Compiler::builder().java_version("17").build().await?;
    older
        .compile_source_with_options("T", "class T {}", &["--release", "8", "-Werror"])
        .await?;
    older.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_java_home_requires_a_runtime() -> TestResult {
    let tmp = tempfile::tempdir()?;
    for home in [tmp.path().join("missing"), tmp.path().to_owned()] {
        let result = Compiler::builder().java_home(&home).build().await;
        assert!(result.is_err(), "accepted {}: {result:?}", home.display());
        assert_eq!(result.unwrap_err().exit_code(), 3);
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn in_memory_rejects_cli_info_options() -> TestResult {
    let compiler = Compiler::default().await?;
    for flag in ["--help", "-version"] {
        let result = compiler
            .compile_source_with_options("T", "class T {}", &[flag])
            .await;
        assert!(
            matches!(result, Err(Error::InvalidArguments)),
            "{flag}: {result:?}"
        );
    }
    compiler.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn test_compiler() -> TestResult {
    let temporary_directory = tempfile::tempdir()?;
    let source_directory = temporary_directory.path().join("source");
    let class_directory = temporary_directory.path().join("classes");
    fs::create_dir_all(&source_directory)?;
    fs::create_dir_all(&class_directory)?;

    let valid_source = source_directory.join("Compiled.java");
    fs::write(
        &valid_source,
        "public class Compiled { public static int value() { return 42; } }",
    )?;
    let invalid_source = source_directory.join("Invalid.java");
    fs::write(&invalid_source, "public class Invalid { this is not Java }")?;

    let compiler = Compiler::default().await?;
    #[cfg(feature = "ristretto")]
    {
        assert_eq!(CompilerBackend::Ristretto, compiler.backend());
        #[cfg(feature = "openjdk")]
        assert!(compiler.try_vm().is_none());
    }
    #[cfg(all(not(feature = "ristretto"), feature = "openjdk"))]
    {
        assert_eq!(CompilerBackend::OpenJdk, compiler.backend());
        assert!(compiler.try_vm().is_some());
    }
    compiler
        .compile(&[
            OsString::from("-d"),
            class_directory.as_os_str().to_owned(),
            valid_source.into_os_string(),
        ])
        .await?;
    assert!(class_directory.join("Compiled.class").is_file());

    let packaged_classes_directory = temporary_directory.path().join("packaged_classes");
    fs::create_dir_all(&packaged_classes_directory)?;
    let packaged_source = source_directory.join("Packaged.java");
    fs::write(
        &packaged_source,
        "package nested.pkg; public class Packaged { public record Inner(int value) {} }",
    )?;
    compiler
        .compile(&[
            OsString::from("-d"),
            packaged_classes_directory.as_os_str().to_owned(),
            packaged_source.into_os_string(),
        ])
        .await?;
    assert!(
        packaged_classes_directory
            .join("nested")
            .join("pkg")
            .join("Packaged.class")
            .is_file()
    );
    assert!(
        packaged_classes_directory
            .join("nested")
            .join("pkg")
            .join("Packaged$Inner.class")
            .is_file()
    );

    let invalid_result = compiler.compile(&[invalid_source.into_os_string()]).await;
    assert!(matches!(invalid_result, Err(Error::CompilationFailed)));

    let invalid_option = compiler.compile(&["--not-a-real-javac-option"]).await;
    assert!(matches!(invalid_option, Err(Error::InvalidArguments)));

    test_generated_classes(&compiler).await?;
    test_mutually_dependent_sources(&compiler).await?;
    test_in_memory_errors(&compiler, temporary_directory.path()).await?;
    compiler.shutdown().await?;
    #[cfg(feature = "openjdk")]
    test_java8_bridge().await?;
    test_one_shot_compile_source().await?;
    Ok(())
}

async fn test_generated_classes(compiler: &Compiler) -> TestResult {
    let source = "
        public class Generated {
            public static class Nested {}

            public static Runnable runnable() {
                return new Runnable() {
                    public void run() {}
                };
            }
        }
    ";
    let classes = compiler.compile_source("Generated", source).await?;

    assert_eq!(3, classes.len());
    assert!(classes.get("Generated").is_some());
    assert!(classes.get("Generated$Nested").is_some());
    assert!(classes.get("Generated$1").is_some());
    assert_valid_classes(&classes)?;
    Ok(())
}

async fn test_mutually_dependent_sources(compiler: &Compiler) -> TestResult {
    let sources = [
        JavaSource::new(
            "example.Main",
            "
                package example;
                public class Main {
                    public static int value() { return Helper.answer(); }
                }
            ",
        ),
        JavaSource::new(
            "example.Helper",
            "
                package example;
                public class Helper {
                    public static int answer() { return 42; }
                }
            ",
        ),
    ];
    let classes = compiler.compile_sources(&sources, &[] as &[&str]).await?;
    assert_eq!(2, classes.len());

    let class_path = classes.to_class_path("compiled-test").await?;
    #[cfg(feature = "openjdk")]
    {
        let configuration = ConfigurationBuilder::new().class_path(class_path).build()?;
        let vm = VM::new(configuration).await?;
        let value = vm
            .try_invoke("example.Main", "value()I", &[] as &[i32])
            .await?;
        assert_eq!(42, value.as_i32()?);
    }
    #[cfg(not(feature = "openjdk"))]
    {
        let _ = class_path;
        assert_valid_classes(&classes)?;
    }
    Ok(())
}

async fn test_in_memory_errors(
    compiler: &Compiler,
    temporary_directory: &std::path::Path,
) -> TestResult {
    let invalid_source = compiler
        .compile_source("Broken", "public class Broken { not Java }")
        .await;
    assert!(matches!(invalid_source, Err(Error::CompilationFailed)));

    let output_directory = temporary_directory.join("memory-output");
    fs::create_dir_all(&output_directory)?;
    let options = [
        OsString::from("-d"),
        output_directory.as_os_str().to_owned(),
    ];
    let output_result = compiler
        .compile_source_with_options("Output", "public class Output {}", &options)
        .await;
    assert!(matches!(output_result, Err(Error::InvalidArguments)));
    assert!(fs::read_dir(output_directory)?.next().is_none());
    Ok(())
}

#[cfg(feature = "openjdk")]
async fn test_java8_bridge() -> TestResult {
    let compiler = Compiler::builder()
        .backend(CompilerBackend::OpenJdk)
        .java_version("8")
        .build()
        .await?;
    assert_eq!(
        JAVA_8.java(),
        compiler
            .try_vm()
            .ok_or("OpenJDK backend must expose VM")?
            .java_major_version()
    );
    assert_eq!(JAVA_8.java(), compiler.vm().java_major_version());
    assert!(std::ptr::eq(
        compiler.vm(),
        compiler.try_vm().ok_or("missing VM")?
    ));
    let classes = compiler
        .compile_source("Java8Source", "public class Java8Source {}")
        .await?;
    compiler.shutdown().await?;
    let bytecode = classes
        .get("Java8Source")
        .ok_or("Java 8 compiler returned no class")?;
    let class_file = ristretto_classfile::ClassFile::from_bytes(bytecode)?;
    assert_eq!(JAVA_8, class_file.version);
    Ok(())
}

async fn test_one_shot_compile_source() -> TestResult {
    let classes = ristretto_javac::compile_source("OneShot", "public class OneShot {}").await?;
    assert_eq!(1, classes.len());
    assert_valid_classes(&classes)?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn one_shot_file_compilation_preserves_paths_and_release() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project with spaces");
    let output = root.join("compiled classes");
    fs::create_dir_all(&output)?;
    let source = root.join("Greeter.java");
    fs::write(&source, "package app; public class Greeter {}")?;
    let arguments = [
        OsString::from("--release"),
        OsString::from("11"),
        OsString::from("-d"),
        output.into_os_string(),
        source.into_os_string(),
    ];
    ristretto_javac::compile(&arguments).await?;
    let bytes = fs::read(root.join("compiled classes/app/Greeter.class"))?;
    let class = ristretto_classfile::ClassFile::from_bytes(&bytes)?;
    assert_eq!(class.version, JAVA_11);
    assert_eq!(class.class_name()?.to_rust_string(), "app/Greeter");
    assert!(matches!(
        ristretto_javac::compile(&["--invalid-javac-option"]).await,
        Err(Error::InvalidArguments)
    ));
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn one_shot_options_control_all_generated_class_versions() -> TestResult {
    let sources = [
        JavaSource::new(
            "app.Message",
            "package app; public interface Message { String text(); }",
        ),
        JavaSource::new(
            "app.Greeting",
            "package app; public class Greeting implements Message { public String text() { return \"hello\"; } }",
        ),
    ];
    let classes = ristretto_javac::compile_sources(&sources, &["--release", "11"]).await?;
    assert_eq!(classes.len(), 2);
    for name in ["app.Message", "app.Greeting"] {
        let bytes = classes.get(name).ok_or("missing generated class")?;
        assert_eq!(
            ristretto_classfile::ClassFile::from_bytes(bytes)?.version,
            JAVA_11
        );
    }

    // Records were added after Java 11. The one-shot API must preserve javac's
    // failure across shutdown, then accept the same source at a supported release.
    let source = "public record Point(int x) {}";
    let error =
        ristretto_javac::compile_source_with_options("Point", source, &["--release", "11"]).await;
    assert!(matches!(error, Err(Error::CompilationFailed)));
    let result =
        ristretto_javac::compile_source_with_options("Point", source, &["--release", "17"]).await?;
    let bytes = result.get("Point").ok_or("missing record class")?;
    assert_eq!(
        ristretto_classfile::ClassFile::from_bytes(bytes)?.version,
        JAVA_17
    );
    Ok(())
}

fn assert_valid_classes(classes: &CompiledClasses) -> TestResult {
    for (name, bytecode) in classes {
        let class_file = ristretto_classfile::ClassFile::from_bytes(bytecode)?;
        let expected = name.replace('.', "/");
        let actual = class_file.class_name()?.to_rust_string();
        if expected != actual {
            return Err(format!("expected class {expected}, found {actual}").into());
        }
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn test_compiler_lts_versions() -> TestResult {
    for version in [JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25] {
        let version = version.java();
        let builder = Compiler::builder().java_version(version.to_string());
        #[cfg(feature = "openjdk")]
        let builder = builder.interpreted(true);
        let compiler = builder.build().await?;
        let classes = compiler
            .compile_source(
                "Versioned",
                r#"
            public class Versioned {
                public static String value(int n) { return "Java " + n + " ☕"; }
            }
        "#,
            )
            .await?;
        compiler.shutdown().await?;
        let bytes = classes
            .get("Versioned")
            .ok_or("compiler returned no class")?;
        assert_eq!(
            version,
            ristretto_classfile::ClassFile::from_bytes(bytes)?
                .version
                .java()
        );
        #[cfg(feature = "openjdk")]
        {
            let memory = Memory::new("versioned");
            classes.load_into(&memory).await?;
            let configuration = ConfigurationBuilder::new()
                .java_version(version.to_string())
                .interpreted(true)
                .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
                .build()?;
            let vm = VM::new(configuration).await?;
            let value = vm
                .try_invoke(
                    "Versioned",
                    "value(I)Ljava/lang/String;",
                    &[i32::from(version)],
                )
                .await?;
            assert_eq!(format!("Java {version} ☕"), value.as_string()?);
        }
    }
    Ok(())
}

#[cfg(feature = "ristretto")]
#[tokio::test(flavor = "current_thread")]
async fn test_error_formats_and_backends() -> TestResult {
    use std::sync::Arc;
    use tokio::sync::Mutex;

    // 1. Annotated error format on Ristretto backend
    let annotated_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let annotated_compiler = Compiler::builder()
        .backend(CompilerBackend::Ristretto)
        .error_format(ErrorFormat::Annotated)
        .stderr(annotated_buf.clone())
        .build()
        .await?;
    let res = annotated_compiler
        .compile_source("Bad", "public class Bad { int x = \"oops\"; }")
        .await;
    assert!(matches!(res, Err(Error::CompilationFailed)));
    let annotated_out = String::from_utf8(annotated_buf.lock().await.clone())?;
    assert!(
        annotated_out.contains("error[J"),
        "expected annotated error code:\n{annotated_out}"
    );
    assert!(
        annotated_out.contains("-->"),
        "expected annotated arrow header:\n{annotated_out}"
    );
    annotated_compiler.shutdown().await?;

    // 2. Classic error format on Ristretto backend
    let classic_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let classic_compiler = Compiler::builder()
        .backend(CompilerBackend::Ristretto)
        .error_format(ErrorFormat::Classic)
        .stderr(classic_buf.clone())
        .build()
        .await?;
    let res = classic_compiler
        .compile_source("Bad", "public class Bad { int x = \"oops\"; }")
        .await;
    assert!(matches!(res, Err(Error::CompilationFailed)));
    let classic_out = String::from_utf8(classic_buf.lock().await.clone())?;
    assert!(
        classic_out.contains("Bad.java:1: error:"),
        "expected classic format:\n{classic_out}"
    );
    classic_compiler.shutdown().await?;

    // 3. Pre-built Configuration passed to Compiler::new() preserves custom stdout/stderr streams
    #[cfg(feature = "openjdk")]
    {
        let cfg_stderr: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let cfg_stdout: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let config = ConfigurationBuilder::new()
            .stdout(cfg_stdout.clone())
            .stderr(cfg_stderr.clone())
            .build()?;
        let cfg_compiler = Compiler::new(config).await?;
        cfg_compiler.compile(&["--full-version"]).await?;
        let ver_out = String::from_utf8(cfg_stdout.lock().await.clone())?;
        assert!(
            ver_out.contains("javac "),
            "expected --full-version on custom config stdout:\n{ver_out}"
        );
        let err_res = cfg_compiler
            .compile_source("BadCfg", "public class BadCfg { int x = \"bad\"; }")
            .await;
        assert!(matches!(err_res, Err(Error::CompilationFailed)));
        let err_out = String::from_utf8(cfg_stderr.lock().await.clone())?;
        assert!(
            err_out.contains("BadCfg.java:1: error:"),
            "expected diagnostics on custom config stderr:\n{err_out}"
        );
        cfg_compiler.shutdown().await?;
    }

    Ok(())
}

// ============================================================================
// CLI, classpath, version, and error reporting tests
// ============================================================================

/// Restore the default current-directory classpath.
#[test]
fn default_cwd_classpath_cli() -> TestResult {
    let tmp = tempfile::tempdir()?;
    fs::write(
        tmp.path().join("Dep.java"),
        "public class Dep { public static int val() { return 7; } }\n",
    )?;
    fs::write(
        tmp.path().join("Use.java"),
        "public class Use { public static int get() { return Dep.val(); } }\n",
    )?;

    let javac_bin = env!("CARGO_BIN_EXE_javac");
    let out1 = std::process::Command::new(javac_bin)
        .current_dir(tmp.path())
        .env_remove("CLASSPATH")
        .arg("Dep.java")
        .output()?;
    assert!(
        out1.status.success(),
        "Dep.java failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(tmp.path().join("Dep.class").is_file());

    let out2 = std::process::Command::new(javac_bin)
        .current_dir(tmp.path())
        .env_remove("CLASSPATH")
        .arg("Use.java")
        .output()?;
    assert!(
        out2.status.success(),
        "Use.java should resolve Dep.class from default CWD classpath, failed with:\n{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(tmp.path().join("Use.class").is_file());
    Ok(())
}

/// Let explicit classpaths override the environment classpath.
#[test]
fn explicit_classpath_overrides_env_cli() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let cp1 = tmp.path().join("cp1");
    let cp2 = tmp.path().join("cp2");
    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&cp1)?;
    fs::create_dir_all(&cp2)?;
    fs::create_dir_all(&out_dir)?;

    let javac_bin = env!("CARGO_BIN_EXE_javac");
    fs::write(
        cp1.join("Const.java"),
        "public class Const { public static final int V = 111; }\n",
    )?;
    fs::write(
        cp2.join("Const.java"),
        "public class Const { public static final int V = 222; }\n",
    )?;
    assert!(
        std::process::Command::new(javac_bin)
            .env_remove("CLASSPATH")
            .args(["-d", cp1.to_str().ok_or("utf8")?])
            .arg(cp1.join("Const.java"))
            .status()?
            .success()
    );
    assert!(
        std::process::Command::new(javac_bin)
            .env_remove("CLASSPATH")
            .args(["-d", cp2.to_str().ok_or("utf8")?])
            .arg(cp2.join("Const.java"))
            .status()?
            .success()
    );

    let reader = tmp.path().join("Reader.java");
    fs::write(
        &reader,
        "public class Reader { public static final int X = Const.V; }\n",
    )?;
    let out = std::process::Command::new(javac_bin)
        .env("CLASSPATH", &cp1)
        .args([
            "-cp",
            cp2.to_str().ok_or("utf8")?,
            "-d",
            out_dir.to_str().ok_or("utf8")?,
        ])
        .arg(&reader)
        .output()?;
    assert!(
        out.status.success(),
        "Reader.java failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let bytes = fs::read(out_dir.join("Reader.class"))?;
    let cf = ristretto_classfile::ClassFile::from_bytes(&bytes)?;
    let field = cf
        .fields
        .iter()
        .find(|f| {
            cf.constant_pool
                .try_get_utf8(f.name_index)
                .is_ok_and(|n| n == "X")
        })
        .ok_or("missing field X")?;
    let cv_idx = field
        .attributes
        .iter()
        .find_map(|a| match a {
            ristretto_classfile::attributes::Attribute::ConstantValue {
                constant_value_index,
                ..
            } => Some(*constant_value_index),
            _ => None,
        })
        .ok_or("missing ConstantValue on X")?;
    let val = cf.constant_pool.try_get_integer(cv_idx)?;
    assert_eq!(
        *val, 222,
        "-cp cp2 (V=222) must override CLASSPATH=cp1 (V=111), got {val}"
    );
    Ok(())
}

/// Keep relative source outputs beside their own source files.
#[test]
fn relative_source_outputs_beside_own_files() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let sub = tmp.path().join("sub");
    fs::create_dir_all(&sub)?;
    fs::write(sub.join("One.java"), "public class One {}\n")?;
    fs::write(tmp.path().join("Two.java"), "public class Two {}\n")?;

    let javac_bin = env!("CARGO_BIN_EXE_javac");
    let out = std::process::Command::new(javac_bin)
        .current_dir(tmp.path())
        .env_remove("CLASSPATH")
        .args(["sub/One.java", "Two.java"])
        .output()?;
    assert!(
        out.status.success(),
        "compilation failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(sub.join("One.class").is_file(), "expected sub/One.class");
    assert!(
        tmp.path().join("Two.class").is_file(),
        "expected ./Two.class beside Two.java (not inside sub/)"
    );
    assert!(
        !sub.join("Two.class").exists(),
        "Two.class must NOT be written to sub/Two.class"
    );
    Ok(())
}

/// Continue compilation when -version accompanies source files.
#[tokio::test(flavor = "current_thread")]
async fn version_flag_continues_compilation_with_sources() -> TestResult {
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let cli_out_dir = tmp.path().join("out_sync");
    let api_out_dir = tmp.path().join("out_async");
    fs::create_dir_all(&cli_out_dir)?;
    fs::create_dir_all(&api_out_dir)?;
    let src = tmp.path().join("UseVersion.java");
    fs::write(&src, "public class UseVersion {}\n")?;

    // 1. Synchronous CLI binary path
    let javac_bin = env!("CARGO_BIN_EXE_javac");
    let cli = std::process::Command::new(javac_bin)
        .args(["-version", "-d", cli_out_dir.to_str().ok_or("utf8")?])
        .arg(&src)
        .output()?;
    assert!(cli.status.success(), "sync CLI failed");
    let cli_stdout = String::from_utf8_lossy(&cli.stdout);
    assert!(
        cli_stdout.contains("javac "),
        "expected version text on stdout, got: {cli_stdout:?}"
    );
    assert!(
        cli_out_dir.join("UseVersion.class").is_file(),
        "sync CLI must still compile UseVersion.java when -version is passed"
    );

    // 2. Async Compiler::compile path
    let stdout_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let compiler = Compiler::builder()
        .backend(CompilerBackend::default())
        .stdout(stdout_buf.clone())
        .build()
        .await?;
    compiler
        .compile(&[
            OsString::from("-version"),
            OsString::from("-d"),
            api_out_dir.as_os_str().to_owned(),
            src.into_os_string(),
        ])
        .await?;
    let async_stdout = String::from_utf8(stdout_buf.lock().await.clone())?;
    assert!(
        async_stdout.contains("javac "),
        "expected version text on async stdout, got: {async_stdout:?}"
    );
    assert!(
        api_out_dir.join("UseVersion.class").is_file(),
        "async Compiler::compile must still compile UseVersion.java when -version is passed"
    );
    compiler.shutdown().await?;
    Ok(())
}

/// Report native classpath initialization errors to stderr.
#[cfg(feature = "ristretto")]
#[tokio::test(flavor = "current_thread")]
async fn native_classpath_init_errors_reported_to_stderr() -> TestResult {
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let src = tmp.path().join("Simple.java");
    fs::write(&src, "public class Simple {}\n")?;

    let stderr_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let compiler = Compiler::builder()
        .backend(CompilerBackend::Ristretto)
        .stderr(stderr_buf.clone())
        .build()
        .await?;

    // File compilation with unsupported --release 6
    let file_res = compiler
        .compile(&[
            OsString::from("--release"),
            OsString::from("6"),
            src.into_os_string(),
        ])
        .await;
    assert!(file_res.is_err(), "expected --release 6 to fail");
    let file_stderr = String::from_utf8(stderr_buf.lock().await.clone())?;
    assert!(
        !file_stderr.trim().is_empty(),
        "expected native classpath init error on stderr for file compile, but stderr was empty"
    );

    // In-memory compilation with unsupported --release 6
    stderr_buf.lock().await.clear();
    let mem_res = compiler
        .compile_source_with_options("Simple", "public class Simple {}", &["--release", "6"])
        .await;
    assert!(mem_res.is_err(), "expected in-memory --release 6 to fail");
    let mem_stderr = String::from_utf8(stderr_buf.lock().await.clone())?;
    assert!(
        !mem_stderr.trim().is_empty(),
        "expected native classpath init error on stderr for in-memory compile, but stderr was empty"
    );

    compiler.shutdown().await?;
    Ok(())
}
