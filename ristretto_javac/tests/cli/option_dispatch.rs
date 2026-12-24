use std::fs;
use std::path::Path;
use std::process::{Command, Output};

#[cfg(test)]
fn javac(dir: &Path, logged: bool, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_javac"));
    command
        .current_dir(dir)
        .env("JAVA_VERSION", "25")
        .env_remove("CLASSPATH")
        .env_remove("RISTRETTO_JAVAC_BACKEND")
        .env_remove("RISTRETTO_ERROR_FORMAT")
        .env_remove("RUST_LOG")
        .env_remove("RISTRETTO_LOG");
    if logged {
        command.env("RISTRETTO_LOG", "warn");
    }
    command.args(args).output().expect("run javac")
}

#[cfg(test)]
fn project() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("project");
    fs::write(tmp.path().join("T.java"), "class T {}").expect("source");
    tmp
}

fn check_fallback(output: &Output, expected: i32) {
    if cfg!(feature = "openjdk") {
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
    } else {
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("OpenJDK"),
            "{output:?}"
        );
    }
}

#[test]
fn package_info_with_processors() {
    let tmp = project();
    let output = javac(
        tmp.path(),
        false,
        &["-Xpkginfo:always", "-proc:full", "T.java"],
    );
    check_fallback(&output, 0);
    assert_eq!(
        tmp.path().join("T.class").exists(),
        cfg!(feature = "openjdk")
    );
}

#[test]
fn native_module_version() {
    use ristretto_classfile::ClassFile;
    use ristretto_classfile::attributes::Attribute;

    let tmp = project();
    fs::write(tmp.path().join("module-info.java"), "module demo {}").expect("descriptor");
    let output = javac(
        tmp.path(),
        false,
        &[
            "--backend=ristretto",
            "--module-version=2.0.17",
            "module-info.java",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let bytes = fs::read(tmp.path().join("module-info.class")).expect("module-info");
    let class = ClassFile::from_bytes(&bytes).expect("class");
    let index = class
        .attributes
        .iter()
        .find_map(|a| match a {
            Attribute::Module { module, .. } => Some(module.version_index),
            _ => None,
        })
        .expect("Module attribute");
    assert_eq!(
        class
            .constant_pool
            .try_get_utf8(index)
            .expect("version")
            .to_rust_string(),
        "2.0.17"
    );

    for version in ["v2", "1-", "1-preview+"] {
        let output = javac(
            tmp.path(),
            false,
            &["--module-version", version, "module-info.java"],
        );
        assert_eq!(output.status.code(), Some(2), "{output:?}");
    }
}

#[test]
fn module_selection_without_explicit_sources() {
    let tmp = project();
    let root = tmp.path().join("src/demo");
    fs::create_dir_all(root.join("pkg")).expect("package");
    fs::write(
        root.join("module-info.java"),
        "module demo { exports pkg; }",
    )
    .expect("descriptor");
    fs::write(root.join("pkg/T.java"), "package pkg; public class T {}").expect("source");
    for (i, selector) in ["-m demo", "--module demo", "--module=demo"]
        .iter()
        .enumerate()
    {
        let args = format!("--module-source-path src -d out{i} {selector}");
        fs::write(tmp.path().join("modules.args"), args).expect("argfile");
        let output = javac(tmp.path(), i == 1, &["@modules.args"]);
        check_fallback(&output, 0);
        for file in ["pkg/T.class", "module-info.class"] {
            assert_eq!(
                tmp.path().join(format!("out{i}/demo/{file}")).is_file(),
                cfg!(feature = "openjdk")
            );
        }
    }
}

#[test]
fn doclint_checks_comments() {
    let tmp = project();
    fs::write(
        tmp.path().join("T.java"),
        "/** <b>Unclosed */ public class T {}",
    )
    .expect("comment");
    let output = javac(tmp.path(), true, &["-Xdoclint:all", "T.java"]);
    check_fallback(&output, 1);
    if cfg!(feature = "openjdk") {
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("element not closed"),
            "{output:?}"
        );
    }
    assert!(!tmp.path().join("T.class").exists());
    let disabled = javac(tmp.path(), false, &["-Xdoclint:none", "T.java"]);
    assert!(disabled.status.success(), "{disabled:?}");
}

#[test]
fn incompatible_platform_flags_do_not_write_classes() {
    let tmp = project();
    for flags in [
        &[
            "--release",
            "8",
            "--add-exports",
            "java.base/java.lang=ALL-UNNAMED",
        ][..],
        &["--release=8", "--patch-module=java.base=abc"],
        &["--release", "8", "--patch-module", "java.base=abc"],
        &["-source", "8", "-target", "8", "--add-modules", "java.base"],
        &["-bootclasspath", "missing"],
        &["--boot-class-path=missing"],
    ] {
        for logged in [false, true] {
            let mut args = flags.to_vec();
            args.push("T.java");
            let output = javac(tmp.path(), logged, &args);
            assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
            assert!(!tmp.path().join("T.class").exists());
        }
    }
}

#[test]
fn release_and_source_option_warnings() {
    let tmp = project();
    for (flags, message) in [
        (["--release", "8"], "source value 8 is obsolete"),
        (["-source", "8"], "bootstrap class path"),
        (["--source", "17"], "location of system modules"),
    ] {
        for logged in [false, true] {
            let [flag, version] = flags;
            let output = javac(tmp.path(), logged, &[flag, version, "-Werror", "T.java"]);
            assert_eq!(output.status.code(), Some(1), "{flags:?}: {output:?}");
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(
                text.contains("[options]") && text.contains(message),
                "{text}"
            );
            assert!(!tmp.path().join("T.class").exists());
        }
    }
    for suppress in [
        "-Xlint:none",
        "-Xlint:none,unchecked",
        "-Xlint:-options",
        "-nowarn",
    ] {
        let output = javac(
            tmp.path(),
            false,
            &["--release=8", "-Werror", suppress, "T.java"],
        );
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
    }
    let output = javac(tmp.path(), false, &["--release=8", "T.java"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("target value 8 is obsolete"));
}

#[test]
fn missing_search_paths_obey_path_lint() {
    for flags in [
        &["-p", "missing.jar"][..],
        &["--patch-module", "java.base=missing.jar"],
        &["-proc:none", "-processorpath", "missing.jar"],
        &["-proc:none", "--processor-module-path", "missing.jar"],
        &["--source-path", "missing.jar"],
    ] {
        let tmp = project();
        let mut args = vec!["-Xlint:path", "-Werror"];
        args.extend_from_slice(flags);
        args.push("T.java");
        let output = javac(tmp.path(), false, &args);
        assert_eq!(output.status.code(), Some(1), "{flags:?}: {output:?}");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(
            text.contains("[path]") && text.contains("missing.jar"),
            "{text}"
        );
        assert!(!tmp.path().join("T.class").exists());
    }
}

#[test]
fn missing_class_path_warning_and_suppression() {
    let tmp = project();
    for logged in [false, true] {
        let output = javac(
            tmp.path(),
            logged,
            &["-Xlint:path", "-Werror", "-cp", "missing.jar", "T.java"],
        );
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(
            text.contains("[path]") && text.contains("missing.jar"),
            "{text}"
        );
        assert!(!tmp.path().join("T.class").exists());
    }
    for flag in ["-Xlint:all,-path", "-Xlint:none", "-nowarn"] {
        let output = javac(
            tmp.path(),
            false,
            &[
                "-Xlint:path",
                flag,
                "-Werror",
                "--class-path=missing.jar",
                "T.java",
            ],
        );
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
    }
    let output = javac(
        tmp.path(),
        false,
        &[
            "-Xlint:all",
            "-cp",
            "missing.jar",
            "-Xstdout",
            "log",
            "T.java",
        ],
    );
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    assert!(
        fs::read_to_string(tmp.path().join("log"))
            .expect("log")
            .contains("[path]")
    );
}

#[test]
fn option_errors_honor_prior_diagnostic_file() {
    let tmp = project();
    for logged in [false, true] {
        let log = tmp.path().join("log");
        fs::write(tmp.path().join("args"), "-Xstdout log -Xlint:foo T.java").expect("argfile");
        let output = javac(tmp.path(), logged, &["@args"]);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty(), "{output:?}");
        assert!(
            fs::read_to_string(&log)
                .expect("log")
                .contains("-Xlint:foo")
        );
        fs::remove_file(&log).expect("reset log");
        let output = javac(
            tmp.path(),
            logged,
            &["-Xlint:foo", "-Xstdout", "log", "T.java"],
        );
        assert_eq!(output.status.code(), Some(2));
        assert!(!output.stderr.is_empty() && !log.exists());
    }
}

#[test]
fn positional_class_names_require_processing() {
    let tmp = project();
    fs::write(tmp.path().join("T.txt"), "class T {}").expect("text");
    for name in ["T.txt", "pkg.T"] {
        let output = javac(tmp.path(), false, &[name]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("annotation processing"));
        assert!(!tmp.path().join("T.class").exists());
    }
}

#[test]
fn processor_keys_require_identifiers() {
    let tmp = project();
    for flag in [
        "-A=invalid",
        "-A",
        "-Akey..name",
        "-Akey.1abc=x",
        "-Akey-bad",
    ] {
        let output = javac(tmp.path(), false, &[flag, "T.java"]);
        assert_eq!(output.status.code(), Some(2), "{flag}: {output:?}");
        assert!(!tmp.path().join("T.class").exists());
    }
    let valid = javac(
        tmp.path(),
        false,
        &["-Aclass.$name=a=b", "-Akey=", "T.java"],
    );
    assert!(valid.status.success(), "{valid:?}");
}

#[test]
fn quoted_argfile_continuations() {
    let tmp = project();
    for newline in ["\n", "\r\n"] {
        let args = format!("-d \"my\\{newline}   dir\" T.java");
        fs::write(tmp.path().join("args"), args).expect("argfile");
        let output = javac(tmp.path(), false, &["@args"]);
        assert!(output.status.success(), "{output:?}");
        fs::remove_file(tmp.path().join("mydir/T.class")).expect("joined output directory");
    }
}
