#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning async tests"
)]

use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25};
use ristretto_javac::{
    CompiledClasses, Compiler, ConfigurationBuilder, Error, JavaSource, Memory, VM,
};
use ristretto_vm::{ClassPath, ClassPathEntry};
use std::error;
use std::ffi::OsString;
use std::fs;

type TestResult<T = ()> = Result<T, Box<dyn error::Error>>;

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
    assert!(compiler.vm().java_major_version() >= JAVA_8.java());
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
    let configuration = ConfigurationBuilder::new().class_path(class_path).build()?;
    let vm = VM::new(configuration).await?;
    let value = vm
        .try_invoke("example.Main", "value()I", &[] as &[i32])
        .await?;
    assert_eq!(42, value.as_i32()?);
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

async fn test_java8_bridge() -> TestResult {
    let compiler = Compiler::builder().java_version("8").build().await?;
    assert_eq!(JAVA_8.java(), compiler.vm().java_major_version());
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
        let compiler = Compiler::builder()
            .java_version(version.to_string())
            .interpreted(true)
            .build()
            .await?;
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
    Ok(())
}
