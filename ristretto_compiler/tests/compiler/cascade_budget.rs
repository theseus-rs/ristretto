//! Cascade-budget & mid-edit IDE recovery test suite.
//!
//! Asserts strict maximum diagnostic counts, zero `<error>` leaks, mode-aware gating (batch
//! `Compiler` stops before sema on lex/parse errors while `Workspace`/LSP continues running sema
//! for sibling declarations), and intact sibling hover/completion features during mid-edit typing.

use crate::harness::{openjdk_25_home, shared_classpath};
use indoc::indoc;
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, Error, ErrorFormat, Severity, SourceUnit, SourceVersion,
    Workspace,
};
use std::path::Path;

fn batch_error_count_and_output(source: &str) -> Option<(usize, String)> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let compiler = Compiler::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        },
        cp,
    );
    match compiler.compile_sources(&[SourceUnit::new("Test.java", source)]) {
        Err(Error::CompilationFailed {
            error_count,
            rendered,
        }) => Some((error_count, rendered)),
        Ok(_) => panic!("expected batch compilation to fail on:\n{source}"),
        Err(other) => panic!("unexpected error: {other}"),
    }
}

fn workspace_errors(source: &str) -> Option<(Workspace, usize, Vec<String>)> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let mut ws = Workspace::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            ..CompilerOptions::default()
        },
        cp,
    );
    ws.set_file("Test.java", source);
    let analysis = ws.analysis();
    let msgs: Vec<String> = analysis
        .all_diagnostics()
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| format!("[{}] {}", d.code.0, d.annotated_message()))
        .collect();
    let count = msgs.len();
    Some((ws, count, msgs))
}

#[test]
fn cascade_budget_batch_and_ide_modes() {
    let cases: &[(&str, &str, usize, usize)] = &[
        // (name, source, max_batch_errors, max_workspace_errors)
        (
            "eof_unclosed_nested_blocks",
            indoc! {"
                public class Test {
                    void f() {
                        if (true) {
                            int x = 1;
            "},
            3,
            3,
        ),
        (
            "missing_switch_open_brace",
            indoc! {"
                public class Test {
                    void f(int x) {
                        switch (x)
                            case 1: break;
                    }
                    int healthy() { return 42; }
                }
            "},
            2,
            2,
        ),
        (
            "missing_try_open_brace_no_bogus_try_without_catch",
            indoc! {"
                public class Test {
                    void f() {
                        try
                            int x = 1;
                    }
                    int healthy() { return 42; }
                }
            "},
            2,
            2,
        ),
        (
            "misspelled_constructor_no_return_cascade",
            indoc! {"
                public class Test {
                    public Tst(int x) {
                        int y = x + 1;
                    }
                    int healthy() { return 42; }
                }
            "},
            1,
            1,
        ),
        (
            "broken_single_import_no_1_plus_n_cascade",
            indoc! {"
                import com.nonexistent.Foo;
                public class Test {
                    Foo a;
                    Foo b;
                    Foo c;
                    Foo make(Foo in) { return in; }
                }
            "},
            1,
            1,
        ),
        (
            "extends_unknown_superclass_implements_runnable_no_bogus_abstract_or_super",
            indoc! {"
                public class Test extends UnknownBase implements Runnable {
                    Test() {
                        super(1, 2);
                    }
                }
            "},
            1,
            1,
        ),
        (
            "compound_error_types_array_and_wildcard",
            indoc! {"
                import java.util.List;
                public class Test {
                    UnknownType[] arr;
                    List<? extends UnknownType> list;
                    void use(UnknownType[] a, List<? extends UnknownType> l) {
                        arr = a;
                        list = l;
                    }
                }
            "},
            4,
            4,
        ),
        (
            "duplicate_overload_with_unknown_param_type_no_object_erasure_collision",
            indoc! {"
                public class Test {
                    void handle(Object o) {}
                    void handle(MissingType m) {}
                }
            "},
            1,
            1,
        ),
        (
            "lambda_arg_to_unresolved_call_no_lambda_not_expected_cascade",
            indoc! {"
                public class Test {
                    void f() {
                        noSuchMethod(x -> x + 1, () -> {});
                    }
                }
            "},
            1,
            1,
        ),
        (
            "broken_expr_in_non_void_method_with_blank_final_no_flow_cascades",
            indoc! {"
                public class Test {
                    final int x;
                    Test() {
                        x = unknownInit;
                    }
                    int compute() {
                        return unknownValue;
                    }
                }
            "},
            2,
            2,
        ),
        (
            "broken_try_body_no_never_thrown_cascade",
            indoc! {"
                import java.io.IOException;
                public class Test {
                    void f() {
                        try {
                            missingCall();
                        } catch (IOException e) {
                        }
                    }
                }
            "},
            1,
            1,
        ),
        (
            "broken_class_header_duplicate_phase2_phase4_suppressed",
            indoc! {"
                public class Test extends NoBase implements NoIface {
                    int ok = 1;
                }
            "},
            2,
            2,
        ),
    ];

    for &(name, src, max_batch, max_ws) in cases {
        let Some((batch_count, batch_rendered)) = batch_error_count_and_output(src) else {
            return;
        };
        assert!(
            batch_count <= max_batch,
            "[{name}] batch error count {batch_count} exceeded budget {max_batch}:\n{batch_rendered}"
        );
        assert!(
            !batch_rendered.contains("<error>"),
            "[{name}] batch output leaked `<error>`:\n{batch_rendered}"
        );
        assert!(
            !batch_rendered.contains("lambda expression not expected"),
            "[{name}] leaked bogus lambda cascade:\n{batch_rendered}"
        );
        assert!(
            !batch_rendered.contains("never thrown in body"),
            "[{name}] leaked bogus catch cascade:\n{batch_rendered}"
        );

        let Some((_, ws_count, ws_msgs)) = workspace_errors(src) else {
            return;
        };
        assert!(
            ws_count <= max_ws,
            "[{name}] workspace error count {ws_count} exceeded budget {max_ws}: {ws_msgs:#?}"
        );
        for msg in &ws_msgs {
            assert!(
                !msg.contains("<error>"),
                "[{name}] workspace diagnostic leaked `<error>`: {msg}"
            );
        }
    }
}

#[test]
fn mode_aware_gating_batch_skips_sema_while_ide_preserves_sibling_features() {
    let src = indoc! {r#"
        public class Test {
            void brokenMethod() {
                int a = 1
            }

            int healthySibling(String text) {
                int bad = "semantic-error-in-sibling";
                return text.length() + bad;
            }
        }
    "#};

    // 1. Batch compiler MUST skip semantic analysis when the file has a syntax error (matching javac).
    let Some((batch_count, batch_rendered)) = batch_error_count_and_output(src) else {
        return;
    };
    assert_eq!(
        batch_count, 1,
        "batch mode should report only the syntax error:\n{batch_rendered}"
    );
    assert!(
        batch_rendered.contains("';' expected"),
        "expected syntax error:\n{batch_rendered}"
    );
    assert!(
        !batch_rendered.contains("incompatible types"),
        "batch mode must NOT cascade into semantic analysis on syntax-error files:\n{batch_rendered}"
    );

    // 2. Workspace / IDE mode MUST keep running sema so sibling methods get semantic diagnostics,
    //    hover types, and dot completions even while another method is half-typed!
    let Some((ws, ws_count, ws_msgs)) = workspace_errors(src) else {
        return;
    };
    assert_eq!(
        ws_count, 2,
        "IDE mode should report both syntax error and sibling type error: {ws_msgs:#?}"
    );
    assert!(
        ws_msgs.iter().any(|m| m.contains("J0010")),
        "expected syntax error in IDE mode: {ws_msgs:#?}"
    );
    assert!(
        ws_msgs.iter().any(|m| m.contains("J0210")),
        "expected sibling type error in IDE mode: {ws_msgs:#?}"
    );

    let analysis = ws.analysis();
    let fid = analysis.file_id(Path::new("Test.java")).expect("fid");
    let length_off = u32::try_from(src.find("length()").expect("length()")).unwrap();
    let hover = analysis
        .hover_at(fid, length_off)
        .expect("sibling hover must remain intact during mid-edit syntax error");
    assert!(
        hover.label.contains("length"),
        "unexpected hover label: {hover:?}"
    );
}
