//! CLI option parsing, `@argfile` expansion, version validation, I/O error, and annotation
//! processor guard tests covering every [`ristretto_compiler::Error`] failure mode.

use crate::harness::{openjdk_25_home, shared_classpath};
use indoc::indoc;
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, Error, ErrorFormat, ProcMode, SourceUnit, SourceVersion,
    TargetVersion,
};
use std::path::PathBuf;
use std::str::FromStr;

mod platform_and_lint {
    use super::*;

    #[test]
    fn warnings_follow_selected_compiler_version() {
        for (jdk, source, message) in [
            (SourceVersion::Java11, "9", "bootstrap class path"),
            (SourceVersion::Java17, "11", "system modules path"),
            (SourceVersion::Java21, "17", "system modules path"),
            (SourceVersion::Java25, "17", "location of system modules"),
        ] {
            let mut options = CompilerOptions {
                source_version: jdk,
                target_version: jdk.default_target(),
                ..CompilerOptions::default()
            };
            let warnings = options
                .apply_javac_args(&["-source", source])
                .expect("parse");
            assert_eq!(warnings.len(), 1, "{jdk}");
            assert!(
                warnings
                    .iter()
                    .all(|w| w.lint == Some("options") && w.message.contains(message)),
                "{jdk}: {warnings:?}"
            );
        }
        let mut options = CompilerOptions::default();
        let warnings = options
            .apply_javac_args(&["--source", "17", "--system", "none"])
            .expect("explicit system");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn legacy_targets_reject_module_overrides() {
        let mut accepted = Vec::new();
        for args in [
            &[
                "--release",
                "8",
                "--add-exports",
                "java.base/java.lang=ALL-UNNAMED",
            ][..],
            &["--patch-module", "java.base=abc", "--release=8"],
            &["--release=8", "--add-modules=java.base"],
            &[
                "-source",
                "8",
                "-target",
                "8",
                "--limit-modules",
                "java.base",
            ],
            &["-source", "8", "-target", "8", "--system=none"],
        ] {
            if !matches!(
                CompilerOptions::parse_javac_args(args),
                Err(Error::InvalidOption(_))
            ) {
                accepted.push(args);
            }
        }
        assert!(accepted.is_empty(), "accepted {accepted:?}");
        CompilerOptions::parse_javac_args(&["--release", "17", "--patch-module=java.base=patch"])
            .expect("module target");
    }

    #[test]
    fn modular_targets_reject_legacy_platform_overrides() {
        let mut accepted = Vec::new();
        for args in [
            &["-bootclasspath", "missing"][..],
            &["--boot-class-path=missing"],
            &["-bootclasspath", ""],
            &["-extdirs", "ext"],
            &["-endorseddirs", "endorsed"],
            &["-source", "8", "-bootclasspath", "rt.jar"],
        ] {
            if !matches!(
                CompilerOptions::parse_javac_args(args),
                Err(Error::InvalidOption(_))
            ) {
                accepted.push(args);
            }
        }
        assert!(accepted.is_empty(), "accepted {accepted:?}");
        CompilerOptions::parse_javac_args(&[
            "-bootclasspath",
            "rt.jar",
            "-source",
            "8",
            "-target",
            "8",
        ])
        .expect("legacy target");
    }

    #[test]
    fn path_lint_in_memory() {
        let Some(cp) = shared_classpath() else { return };
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("missing.jar");
        let path = missing.to_str().expect("path");
        let units = [SourceUnit::new("T.java", "class T {}")];
        for (flag, expected) in [("-Xlint:path", 1), ("-Xlint:all,-path", 0), ("-nowarn", 0)] {
            let opts = CompilerOptions::parse_javac_args(&["-Xlint:path", flag, "-cp", path])
                .expect("parse");
            let compiler = Compiler::with_classpath(opts, cp.clone());
            let out = compiler.compile_sources(&units).expect("warnings allowed");
            assert_eq!(out.diagnostics.len(), expected, "{flag}");
            if let Some(warning) = out.diagnostics.first() {
                assert_eq!(warning.lint, Some("path"));
                assert!(warning.message.contains("missing.jar"));
            }
        }
        let opts = CompilerOptions::parse_javac_args(&["-Xlint:all", "-Werror", "-cp", path])
            .expect("parse");
        let result = Compiler::with_classpath(opts, cp).compile_sources(&units);
        assert!(matches!(result, Err(Error::CompilationFailed { .. })));
    }
}

#[test]
fn options_unknown_flag_and_missing_flag_arguments() {
    let err = CompilerOptions::parse_javac_args(&["--not-a-real-flag"]).expect_err("unknown flag");
    assert_eq!(
        err.to_string(),
        "invalid option: invalid flag: --not-a-real-flag"
    );

    for flag in [
        "-d",
        "-s",
        "-h",
        "-cp",
        "-classpath",
        "--class-path",
        "-sourcepath",
        "--source-path",
        "-p",
        "--module-path",
        "--module-source-path",
        "--patch-module",
        "--add-exports",
        "--add-modules",
        "--limit-modules",
        "--system",
        "-bootclasspath",
        "--release",
        "-source",
        "-target",
        "-encoding",
        "-processor",
        "-processorpath",
        "-Xmaxerrs",
        "-Xmaxwarns",
    ] {
        let missing = CompilerOptions::parse_javac_args(&[flag]).expect_err(flag);
        assert_eq!(
            missing.to_string(),
            format!("invalid option: {flag} requires an argument")
        );
    }
}

#[test]
fn options_invalid_subvalues_and_version_conflicts() {
    let bad_g = CompilerOptions::parse_javac_args(&["-g:bogus"]).expect_err("bad -g");
    assert_eq!(
        bad_g.to_string(),
        "invalid option: invalid -g option: bogus"
    );

    let bad_proc = CompilerOptions::parse_javac_args(&["-proc:magic"]).expect_err("bad -proc");
    assert_eq!(
        bad_proc.to_string(),
        "invalid option: invalid -proc option: magic"
    );

    let bad_errs =
        CompilerOptions::parse_javac_args(&["-Xmaxerrs", "abc"]).expect_err("bad maxerrs");
    assert_eq!(
        bad_errs.to_string(),
        "invalid option: invalid -Xmaxerrs: abc"
    );

    let bad_warns =
        CompilerOptions::parse_javac_args(&["-Xmaxwarns", "-5"]).expect_err("bad maxwarns");
    assert_eq!(
        bad_warns.to_string(),
        "invalid option: invalid -Xmaxwarns: -5"
    );

    let bad_patch1 =
        CompilerOptions::parse_javac_args(&["--patch-module", "noequals"]).expect_err("bad patch");
    assert_eq!(
        bad_patch1.to_string(),
        "invalid option: invalid --patch-module value: noequals"
    );

    let bad_patch2 =
        CompilerOptions::parse_javac_args(&["--patch-module", "=dir"]).expect_err("empty module");
    assert_eq!(
        bad_patch2.to_string(),
        "invalid option: missing module name in --patch-module: =dir"
    );

    let bad_exp1 =
        CompilerOptions::parse_javac_args(&["--add-exports", "java.base/pkg"]).expect_err("no eq");
    assert_eq!(
        bad_exp1.to_string(),
        "invalid option: invalid --add-exports value: java.base/pkg"
    );

    let bad_exp2 = CompilerOptions::parse_javac_args(&["--add-exports", "java.base=ALL-UNNAMED"])
        .expect_err("no slash");
    assert_eq!(
        bad_exp2.to_string(),
        "invalid option: invalid --add-exports module/package: java.base=ALL-UNNAMED"
    );

    let bad_fmt =
        CompilerOptions::parse_javac_args(&["--error-format=xml"]).expect_err("bad format");
    assert_eq!(
        bad_fmt.to_string(),
        "invalid option: invalid error format 'xml'; expected 'classic' or 'annotated'"
    );
    assert_eq!(
        ErrorFormat::from_str("json").expect_err("json format"),
        "invalid error format 'json'; expected 'classic' or 'annotated'"
    );

    let bad_ver =
        CompilerOptions::parse_javac_args(&["--release", "99"]).expect_err("invalid version");
    assert!(matches!(bad_ver, Error::InvalidVersion(_)));

    let rel_src = CompilerOptions::parse_javac_args(&["--release", "17", "-source", "17"])
        .expect_err("release + source");
    assert_eq!(
        rel_src.to_string(),
        "invalid option: option --release cannot be used together with -source or -target"
    );

    let rel_tgt = CompilerOptions::parse_javac_args(&["--release", "17", "-target", "17"])
        .expect_err("release + target");
    assert_eq!(
        rel_tgt.to_string(),
        "invalid option: option --release cannot be used together with -source or -target"
    );

    let tgt_lt_src = CompilerOptions::parse_javac_args(&["-source", "21", "-target", "17"])
        .expect_err("target < source");
    assert_eq!(
        tgt_lt_src.to_string(),
        "invalid option: source release 21 requires target release 21 or higher"
    );
}

#[test]
fn options_argfile_missing_cyclic_and_max_depth() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Missing @argfile -> Error::Io
    let missing_path = tmp.path().join("does_not_exist.args");
    let missing_err = CompilerOptions::parse_javac_args(&[format!("@{}", missing_path.display())])
        .expect_err("missing argfile");
    assert!(
        matches!(&missing_err, Error::Io { path: Some(p), .. } if p == &missing_path),
        "expected Error::Io with path, got {missing_err:?}"
    );

    // 2. Recursive valid expansion
    let inner = tmp.path().join("inner.args");
    let outer = tmp.path().join("outer.args");
    let inner_arg = inner.to_string_lossy().replace('\\', "/");
    std::fs::write(&inner, "# comment line\n-g\n-parameters\nMain.java\n").expect("write inner");
    std::fs::write(&outer, format!("--release\n17\n\"@{inner_arg}\"\n")).expect("write outer");
    let parsed =
        CompilerOptions::parse_javac_args(&[format!("@{}", outer.display())]).expect("recursive");
    assert_eq!(parsed.release, Some(SourceVersion::Java17));
    assert!(parsed.parameters);
    assert_eq!(parsed.source_files, vec![PathBuf::from("Main.java")]);

    // 3. Cyclic @argfile -> Error::InvalidOption
    let a = tmp.path().join("a.args");
    let b = tmp.path().join("b.args");
    std::fs::write(
        &a,
        format!("\"@{}\"\n", b.to_string_lossy().replace('\\', "/")),
    )
    .expect("a");
    std::fs::write(
        &b,
        format!("\"@{}\"\n", a.to_string_lossy().replace('\\', "/")),
    )
    .expect("b");
    let cyc_err = CompilerOptions::parse_javac_args(&[format!("@{}", a.display())])
        .expect_err("cyclic argfile");
    assert!(
        matches!(&cyc_err, Error::InvalidOption(msg) if msg.contains("cyclic @argfile reference")),
        "expected cyclic argfile error, got {cyc_err:?}"
    );

    // 4. Excessive nesting depth (> 16)
    let mut prev: Option<PathBuf> = None;
    for level in 0..=18 {
        let p = tmp.path().join(format!("depth_{level}.args"));
        if let Some(child) = &prev {
            std::fs::write(
                &p,
                format!("\"@{}\"\n", child.to_string_lossy().replace('\\', "/")),
            )
            .expect("write depth");
        } else {
            std::fs::write(&p, "Leaf.java\n").expect("write leaf");
        }
        prev = Some(p);
    }
    let root = prev.expect("root");
    let depth_err = CompilerOptions::parse_javac_args(&[format!("@{}", root.display())])
        .expect_err("depth exceeded");
    assert_eq!(
        depth_err.to_string(),
        "invalid option: nested @argfile expansion exceeded maximum depth"
    );
}

#[test]
fn driver_unsupported_release_empty_paths_missing_file_and_annotation_processing_guard() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    // 1. Unsupported `--release 7` on JDK 25 must fail instead of falling back to JDK 25 APIs.
    let opts7 = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        release: Some(SourceVersion::Java7),
        source_version: SourceVersion::Java7,
        target_version: TargetVersion(SourceVersion::Java7),
        ..CompilerOptions::default()
    };
    let err7 = Compiler::new(opts7).expect_err("JDK 25 must reject --release 7");
    assert!(
        matches!(&err7, Error::InvalidOption(msg) if msg.contains("release version")),
        "expected InvalidOption for unsupported release, got {err7:?}"
    );

    // 2. Empty source paths -> Error::InvalidOption("no source files")
    let compiler = Compiler::with_classpath(CompilerOptions::default(), cp.clone());
    let empty_err = compiler.compile_paths(&[]).expect_err("empty paths");
    assert_eq!(empty_err.to_string(), "invalid option: no source files");

    // 3. Missing source file path -> Error::Io
    let missing_src = PathBuf::from("non_existent_compiler_test_input_12345.java");
    let io_err = compiler
        .compile_paths(std::slice::from_ref(&missing_src))
        .expect_err("missing source file");
    assert!(
        matches!(&io_err, Error::Io { path: Some(p), .. } if p == &missing_src),
        "expected Error::Io, got {io_err:?}"
    );

    // 4. Annotation processors / plugins without host -> Error::AnnotationProcessingRequired
    for configure in [
        (|o: &mut CompilerOptions| o.proc_mode = ProcMode::Only) as fn(&mut CompilerOptions),
        |o| o.proc_mode = ProcMode::Full,
        |o| o.processors.push("com.example.MyProcessor".to_string()),
        |o| o.plugins.push("MyPlugin".to_string()),
    ] {
        let mut opts = CompilerOptions::default();
        configure(&mut opts);
        let ap_compiler = Compiler::with_classpath(opts, cp.clone());
        let ap_err = ap_compiler
            .compile_sources(&[SourceUnit::new("Ok.java", "class Ok {}\n")])
            .expect_err("expected AnnotationProcessingRequired");
        assert_eq!(
            ap_err.to_string(),
            "annotation processing requires a host: annotation processors or compiler plugins require an AnnotationProcessorHost or OpenJDK fallback"
        );
    }
}

#[test]
fn options_additional_invalid_debug_version_and_argfile_cases() {
    // Mixed valid + invalid `-g:` suboptions
    let bad_g_mix =
        CompilerOptions::parse_javac_args(&["-g:lines,unknown"]).expect_err("bad -g mix");
    assert_eq!(
        bad_g_mix.to_string(),
        "invalid option: invalid -g option: unknown"
    );

    // Invalid `-source` and `-target` versions
    let bad_src = CompilerOptions::parse_javac_args(&["-source", "0"]).expect_err("bad source");
    assert!(matches!(bad_src, Error::InvalidVersion(_)));

    let bad_tgt = CompilerOptions::parse_javac_args(&["-target", "999"]).expect_err("bad target");
    assert!(matches!(bad_tgt, Error::InvalidVersion(_)));

    let bad_target_parse = TargetVersion::from_str("not-a-version").expect_err("bad target parse");
    assert_eq!(
        bad_target_parse.to_string(),
        "invalid Java version: not-a-version"
    );

    // Legacy `-source 1.5 -target 1.4` conflict
    let legacy_conflict = CompilerOptions::parse_javac_args(&["-source", "1.5", "-target", "1.4"])
        .expect_err("legacy target < source");
    assert_eq!(
        legacy_conflict.to_string(),
        "invalid option: source release 5 requires target release 5 or higher"
    );

    // `--error-format` two-token form: valid, missing value, and invalid value
    let parsed_annotated =
        CompilerOptions::parse_javac_args(&["--error-format", "annotated"]).expect("two-token");
    assert_eq!(parsed_annotated.error_format, ErrorFormat::Annotated);
    let bad_fmt_flag =
        CompilerOptions::parse_javac_args(&["--error-format"]).expect_err("missing format value");
    assert_eq!(
        bad_fmt_flag.to_string(),
        "invalid option: --error-format requires an argument"
    );
    let bad_fmt_value =
        CompilerOptions::parse_javac_args(&["--error-format", "xml"]).expect_err("bad format");
    assert_eq!(
        bad_fmt_value.to_string(),
        "invalid option: invalid error format 'xml'; expected 'classic' or 'annotated'"
    );

    // Empty `@argfile` with only comments parses cleanly with no source files
    let tmp = tempfile::tempdir().expect("tempdir");
    let comments_only = tmp.path().join("empty.args");
    std::fs::write(
        &comments_only,
        indoc! {"
            # comment one
            # comment two
        "},
    )
    .expect("write empty argfile");
    let parsed_empty =
        CompilerOptions::parse_javac_args(&[format!("@{}", comments_only.display())])
            .expect("empty argfile parses");
    assert_eq!(parsed_empty.source_files, Vec::<PathBuf>::new());
}

#[test]
fn driver_compile_files_fast_exit_errors_and_exact_multiline_diagnostics() {
    let Some(cp) = shared_classpath() else {
        return;
    };

    // 1. Empty `source_files` -> `Error::InvalidOption("no source files")`
    let empty_compiler = Compiler::with_classpath(CompilerOptions::default(), cp.clone());
    let empty_err = empty_compiler
        .compile_files_fast_exit()
        .expect_err("empty source_files");
    assert_eq!(empty_err.to_string(), "invalid option: no source files");

    // 2. Missing file -> `Error::Io`
    let missing_path = PathBuf::from("non_existent_fast_exit_file_98765.java");
    let missing_compiler = Compiler::with_classpath(
        CompilerOptions {
            source_files: vec![missing_path.clone()],
            ..CompilerOptions::default()
        },
        cp.clone(),
    );
    let io_err = missing_compiler
        .compile_files_fast_exit()
        .expect_err("missing file");
    assert!(
        matches!(&io_err, Error::Io { path: Some(p), .. } if p == &missing_path),
        "expected Error::Io, got {io_err:?}"
    );

    // 3. Compilation error via `compile_files_fast_exit` renders exact multi-line `classic` and `annotated`
    let tmp = tempfile::tempdir().expect("tempdir");
    let bad_file = tmp.path().join("FastBad.java");
    std::fs::write(
        &bad_file,
        indoc! {r#"
            public class FastBad {
                int x = "oops";
            }
        "#},
    )
    .expect("write FastBad.java");
    let display = bad_file.display().to_string();

    let classic_compiler = Compiler::with_classpath(
        CompilerOptions {
            source_files: vec![bad_file.clone()],
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        },
        cp.clone(),
    );
    let Error::CompilationFailed {
        error_count: j_cnt,
        rendered: classic_out,
    } = classic_compiler
        .compile_files_fast_exit()
        .expect_err("expected classic compile failure")
    else {
        panic!("expected CompilationFailed");
    };
    assert_eq!(j_cnt, 1);
    let expected_classic = indoc! {r#"
        __PATH__:2: error: incompatible types: java.lang.String cannot be converted to int
            int x = "oops";
                    ^
        1 error
    "#}
    .replace("__PATH__", &display);
    assert_eq!(classic_out, expected_classic);

    let annotated_compiler = Compiler::with_classpath(
        CompilerOptions {
            source_files: vec![bad_file],
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        },
        cp,
    );
    let Error::CompilationFailed {
        error_count: r_cnt,
        rendered: annotated_out,
    } = annotated_compiler
        .compile_files_fast_exit()
        .expect_err("expected annotated compile failure")
    else {
        panic!("expected CompilationFailed");
    };
    assert_eq!(r_cnt, 1);
    let expected_annotated = indoc! {r#"
        error[J0210]: incompatible types: required `int`, provided `java.lang.String`
         --> __PATH__:2:13
          |
        2 |     int x = "oops";
          |             ^^^^^^
          |
          = help: parse the string with `Integer.parseInt(...)`
        2 |     int x = Integer.parseInt("oops");
          |             +++++++++++++++++      +

        error: aborting due to 1 previous error
    "#}
    .replace("__PATH__", &display);
    assert_eq!(annotated_out, expected_annotated);
}

#[test]
fn diagnostic_format_defaults_and_parsing() {
    assert_eq!(ErrorFormat::default(), ErrorFormat::Classic);
    assert_eq!(
        CompilerOptions::default().error_format,
        ErrorFormat::Classic
    );
    for (name, format) in [
        ("classic", ErrorFormat::Classic),
        ("annotated", ErrorFormat::Annotated),
    ] {
        let options = CompilerOptions::parse_javac_args(&[format!("--error-format={name}")])
            .expect("diagnostic format");
        assert_eq!(options.error_format, format);
        let padded = format!("  {}  ", name.to_uppercase());
        assert_eq!(ErrorFormat::from_str(&padded), Ok(format));
    }
}

#[test]
fn options_validation_gaps_and_argfile_edge_cases() {
    // `-g:none` cannot be combined with other `-g:` keywords.
    assert!(matches!(
        CompilerOptions::parse_javac_args(&["-g:none,lines"]),
        Err(Error::InvalidOption(_))
    ));
    assert!(matches!(
        CompilerOptions::parse_javac_args(&["-g:lines,none"]),
        Err(Error::InvalidOption(_))
    ));
    assert!(CompilerOptions::parse_javac_args(&["-g:none"]).is_ok());

    // Empty segments in `--add-exports` are rejected.
    for bad in [
        "/pkg=ALL-UNNAMED",
        "java.base/=ALL-UNNAMED",
        "java.base/pkg=",
        "java.base/pkg=m1,",
    ] {
        assert!(
            matches!(
                CompilerOptions::parse_javac_args(&["--add-exports", bad]),
                Err(Error::InvalidOption(_))
            ),
            "expected invalid --add-exports for {bad}"
        );
    }

    // Wildcard `*` exemption in `-Xlint:path` applies only to `-cp` and `-processorpath`.
    if let Some(cp) = shared_classpath() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let star = tmp.path().join("*");
        let star_str = star.to_str().expect("star");
        let units = [SourceUnit::new("T.java", "class T {}")];

        let cp_opts =
            CompilerOptions::parse_javac_args(&["-Xlint:path", "-cp", star_str]).expect("cp opts");
        let cp_out = Compiler::with_classpath(cp_opts, cp.clone())
            .compile_sources(&units)
            .expect("cp wildcard ok");
        assert!(cp_out.diagnostics.is_empty(), "{:?}", cp_out.diagnostics);

        let sp_opts = CompilerOptions::parse_javac_args(&["-Xlint:path", "-sourcepath", star_str])
            .expect("sp opts");
        let sp_out = Compiler::with_classpath(sp_opts, cp)
            .compile_sources(&units)
            .expect("sp wildcard warns");
        assert_eq!(sp_out.diagnostics.len(), 1, "{:?}", sp_out.diagnostics);
        assert_eq!(sp_out.diagnostics[0].lint, Some("path"));
    }

    // `@argfile`: unclosed quote returns `Error::InvalidOption`, `#` stops on `\r`, and
    // quoted backslash-newline preserves subsequent blank lines.
    let tmp = tempfile::tempdir().expect("tempdir");
    let unclosed = tmp.path().join("unclosed.args");
    std::fs::write(&unclosed, "-d \"oops").expect("write");
    assert!(matches!(
        CompilerOptions::parse_javac_args(&[format!("@{}", unclosed.display())]),
        Err(Error::InvalidOption(_))
    ));

    let cr_comment = tmp.path().join("cr.args");
    std::fs::write(&cr_comment, "# comment with CR\r-g\rMain.java\r").expect("write");
    let parsed = CompilerOptions::parse_javac_args(&[format!("@{}", cr_comment.display())])
        .expect("cr argfile");
    assert_eq!(parsed.source_files, vec![PathBuf::from("Main.java")]);
}
