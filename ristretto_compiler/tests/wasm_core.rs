//! Portable core compiler tests runnable on BOTH native hosts and `wasm32-wasip3`!
//!
//! Covers lexing, parsing, cascade recovery, granular `Jxxxx` diagnostic codes, dual-surface
//! rendering (`Classic` vs `Annotated`), multi-edit suggestion formatting, and CLI option parsing
//! without requiring any host JDK subprocesses.

use ristretto_compiler::diagnostic::{render_annotated, render_classic};
use ristretto_compiler::lexer::lex;
use ristretto_compiler::parser::parse;
use ristretto_compiler::{
    Applicability, CompilerOptions, Diagnostic, DiagnosticBag, DiagnosticCode, DiagnosticDetail,
    FileId, LintOptions, SourceFile, SourceVersion, Span, Suggestion, SuggestionEdit, TextRange,
};

#[test]
fn wasm_portable_lex_parse_and_cascade_recovery() {
    let cases = [
        ("Semi.java", "public class Semi { int x = 42\n}\n", true),
        (
            "Ctor.java",
            "public class Ctor { public Ctr(int x) {} }\n",
            true,
        ),
        (
            "Switch.java",
            "class S { void f(int x) { switch (x) case 1: break; } }\n",
            true,
        ),
        (
            "Valid.java",
            "record Point(int x, int y) { int sum() { return x + y; } }\n",
            false,
        ),
    ];
    for (name, src, expect_err) in cases {
        let mut bag = DiagnosticBag::new();
        let tokens = lex(FileId(0), src, SourceVersion::Java25, &mut bag);
        let _unit = parse(FileId(0), src, &tokens, SourceVersion::Java25, &mut bag);
        assert_eq!(
            bag.has_errors(),
            expect_err,
            "unexpected parse result for {name}"
        );
        let sf = SourceFile::new(FileId(0), name, src);
        let classic = render_classic(bag.items(), std::slice::from_ref(&sf));
        let annotated = render_annotated(bag.items(), &[sf], false);
        assert!(!classic.contains("<error>"));
        assert!(!annotated.contains("<error>"));
    }
}

#[test]
fn wasm_portable_dual_surface_and_multi_edit_rendering() {
    let src = "class Demo {\n    int x = \"42\";\n}\n";
    let sf = SourceFile::new(FileId(0), "Demo.java", src);
    let start = u32::try_from(src.find("\"42\"").expect("lit")).expect("u32");
    let end = start + 4;
    let span = Span::new(FileId(0), TextRange::new(start, end));
    let mut diag = Diagnostic::error(
        DiagnosticCode::INCOMPATIBLE_TYPES,
        span,
        "incompatible types: java.lang.String cannot be converted to int",
    )
    .with_detail_info(DiagnosticDetail::IncompatibleTypes {
        expected: "int".to_string(),
        found: "java.lang.String".to_string(),
        expr_span: span,
    })
    .with_help("parse the string with `Integer.parseInt(...)`");
    if let Some(sugg) = Suggestion::multi(
        vec![
            SuggestionEdit::new(
                Span::new(FileId(0), TextRange::new(start, start)),
                "Integer.parseInt(",
            ),
            SuggestionEdit::new(Span::new(FileId(0), TextRange::new(end, end)), ")"),
        ],
        "parse the string with `Integer.parseInt(...)`",
        Applicability::MaybeIncorrect,
    ) {
        diag = diag.with_suggestion(sugg);
    }

    let classic = render_classic(std::slice::from_ref(&diag), std::slice::from_ref(&sf));
    let annotated = render_annotated(&[diag], &[sf], false);
    assert!(classic.contains("java.lang.String cannot be converted to int"));
    assert!(
        annotated.contains(
            "error[J0210]: incompatible types: required `int`, provided `java.lang.String`"
        )
    );
    assert!(annotated.contains("int x = Integer.parseInt(\"42\");"));
}

#[test]
fn wasm_portable_diagnostic_codes_and_lint_options() {
    assert!(DiagnosticCode::ALL.len() >= 50);
    for &code in DiagnosticCode::ALL {
        assert_eq!(DiagnosticCode::from_str_code(code.0), Some(code));
        assert_ne!(code.explain(), "");
    }
    let all_opts = CompilerOptions::parse_javac_args(&["-Xlint:all"]).expect("xlint all");
    assert!(!all_opts.lint.any_ide_enabled());
    let ide_opts = CompilerOptions::parse_javac_args(&["-Xlint:ide"]).expect("xlint ide");
    assert!(ide_opts.lint.any_ide_enabled());
    assert!(LintOptions::is_ide_category("unused"));
}
