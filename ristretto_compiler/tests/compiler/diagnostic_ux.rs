//! Diagnostic UX, cascade suppression, rich multi-span context, structured suggestions,
//! LSP quick-fixes, Unicode alignment, and `--explain` / `--color` verification tests.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath};
use indoc::indoc;
use ristretto_compiler::diagnostic::{render_annotated, render_classic};
use ristretto_compiler::{
    Applicability, ColorMode, Compiler, CompilerOptions, Diagnostic, DiagnosticCode, Error,
    ErrorFormat, FileId, SourceFile, SourceUnit, SourceVersion, Span, TextRange, Workspace,
};
use std::path::PathBuf;
use std::str::FromStr;

fn compile_err(
    sources: &[(&str, &str)],
    format: ErrorFormat,
    configure: impl FnOnce(&mut CompilerOptions),
) -> Option<(usize, String)> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        error_format: format,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    configure(&mut opts);
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Err(Error::CompilationFailed {
            error_count,
            rendered,
        }) => Some((error_count, rendered)),
        Ok(_) => panic!("expected compilation failure"),
        Err(other) => panic!("unexpected error: {other}"),
    }
}

#[test]
fn cascade_suppression_in_params_calls_trailing_dot_and_error_stmts() {
    let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Annotated,
        ColorMode::Never,
    ) else {
        return;
    };

    // 1. Missing comma in formal parameters must NOT cascade into bogus fields, `<error>`, or body errors.
    let Err(Error::CompilationFailed {
        error_count,
        rendered,
    }) = compiler.compile_sources(&[SourceUnit::new(
        "ParamRecovery.java",
        indoc! {"
            class ParamRecovery {
                int f(int a b) {
                    return a;
                }
            }
        "},
    )])
    else {
        panic!("expected failure");
    };
    assert_eq!(error_count, 1, "unexpected cascades:\n{rendered}");
    assert!(rendered.contains("',' or ')' expected"), "{rendered}");
    assert!(!rendered.contains("<error>"), "{rendered}");
    assert!(!rendered.contains("missing return"), "{rendered}");

    // 2. Missing comma in call arguments must NOT cascade into overload or `<error>` errors.
    let Err(Error::CompilationFailed {
        error_count,
        rendered,
    }) = compiler.compile_sources(&[SourceUnit::new(
        "CallRecovery.java",
        indoc! {"
            class CallRecovery {
                void take(int x, int y) {}
                void run() {
                    int a = 1, b = 2;
                    take(a b);
                }
            }
        "},
    )])
    else {
        panic!("expected failure");
    };
    assert_eq!(error_count, 1, "unexpected cascades:\n{rendered}");
    assert!(rendered.contains("',' or ')' expected"), "{rendered}");
    assert!(!rendered.contains("no suitable method"), "{rendered}");
    assert!(!rendered.contains("<error>"), "{rendered}");

    // 3. Trailing dot `obj.` must NOT leak `cannot find symbol: variable <error>`.
    let Err(Error::CompilationFailed { rendered, .. }) =
        compiler.compile_sources(&[SourceUnit::new(
            "TrailingDot.java",
            indoc! {"
                class TrailingDot {
                    void run(String s) {
                        s.;
                    }
                }
            "},
        )])
    else {
        panic!("expected failure");
    };
    assert!(!rendered.contains("<error>"), "{rendered}");

    // 4. Malformed annotation `@;` must not leak `<error>`, and `Stmt::Error` inside a non-void
    //    method must not cascade `missing return statement`.
    let Err(Error::CompilationFailed { rendered, .. }) =
        compiler.compile_sources(&[SourceUnit::new(
            "ErrStmt.java",
            indoc! {"
                class ErrStmt {
                    void badAnn() {
                        @;
                    }
                    int compute() {
                        );
                    }
                }
            "},
        )])
    else {
        panic!("expected failure");
    };
    assert!(!rendered.contains("missing return statement"), "{rendered}");
    assert!(!rendered.contains("<error>"), "{rendered}");
}

#[test]
fn overload_notes_generic_bounds_inaccessible_members_and_ambiguity_labels() {
    let Some((_, rendered)) = compile_err(
        &[
            (
                "p1/Helper.java",
                indoc! {"
                    package p1;
                    public class Helper {
                        private Helper(int x) {}
                        Helper(String s) {}
                        private void secret() {}
                        void pkgOnly() {}
                        protected void protOnly() {}
                    }
                "},
            ),
            (
                "p2/Caller.java",
                indoc! {"
                    package p2;
                    import p1.Helper;
                    public class Caller {
                        static <T extends Number> void numOnly(T val) {}
                        static void amb(String s) {}
                        static void amb(Integer i) {}
                        static void mr(String s) {}
                        static void mr(Integer i) {}
                        void test(Helper h) {
                            new Helper(1);
                            new Helper(\"a\");
                            h.secret();
                            h.pkgOnly();
                            h.protOnly();
                            numOnly(\"not-a-number\");
                            amb(null);
                            java.util.function.Consumer<String> ok = Caller::mr;
                            java.util.function.Consumer<Void> bad = null;
                        }
                    }
                "},
            ),
        ],
        ErrorFormat::Annotated,
        |_| {},
    ) else {
        return;
    };

    // Private/package-private/protected constructors & methods give exact access errors (not `<init>` or `cannot find symbol`)!
    assert!(
        rendered.contains("Helper(int) has private access in p1.Helper"),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "Helper(java.lang.String) is not public in p1.Helper; cannot be accessed from outside package"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("secret() has private access in p1.Helper"),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "pkgOnly() is not public in p1.Helper; cannot be accessed from outside package"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("protOnly() has protected access in p1.Helper"),
        "{rendered}"
    );
    assert!(!rendered.contains("<init>"), "{rendered}");

    // Generic bound failure includes inferred type and bound in candidate note.
    assert!(
        rendered.contains("does not conform to upper bound `java.lang.Number`"),
        "{rendered}"
    );

    // Ambiguity includes secondary labels on both declarations.
    assert!(
        rendered.contains("first matching candidate `amb(java.lang.String)` declared here"),
        "{rendered}"
    );
    assert!(
        rendered.contains("second matching candidate `amb(java.lang.Integer)` declared here"),
        "{rendered}"
    );
}

#[test]
fn checked_exception_origins_lambda_help_and_catch_labels() {
    let Some((_, rendered)) = compile_err(
        &[(
            "ExcUx.java",
            indoc! {"
                import java.io.*;
                class ExcUx {
                    static class Res implements AutoCloseable {
                        @Override public void close() throws IOException {}
                    }
                    static class Base {
                        Base() throws IOException {}
                    }
                    static class Sub extends Base {
                        Sub() {}
                    }
                    static void risky() throws IOException {}
                    void caller() {
                        risky();
                        try (Res r = new Res()) {}
                        Runnable r = () -> { throw new IOException(); };
                        try {
                            risky();
                        } catch (Exception e) {
                        } catch (IOException e) {
                        }
                        try {
                        } catch (IOException e) {
                        }
                    }
                }
            "},
        )],
        ErrorFormat::Annotated,
        |_| {},
    ) else {
        return;
    };

    // Call origin + enclosing declaration label
    assert!(
        rendered.contains("thrown by call to `risky(...)`"),
        "{rendered}"
    );
    assert!(
        rendered.contains("enclosing declaration does not declare `throws java.io.IOException`"),
        "{rendered}"
    );
    // Try-with-resources close() origin
    assert!(
        rendered.contains("thrown by implicit `AutoCloseable.close()`"),
        "{rendered}"
    );
    // Implicit super() origin
    assert!(
        rendered.contains("thrown by implicit `super()` constructor call"),
        "{rendered}"
    );
    // Lambda-specific help (does NOT wrongly tell you to add `throws` to enclosing method)
    assert!(
        rendered.contains("catch `java.io.IOException` inside the lambda body"),
        "{rendered}"
    );
    // Catch errors name exact exception type and label dominating catch
    assert!(
        rendered.contains("exception java.io.IOException has already been caught"),
        "{rendered}"
    );
    assert!(
        rendered.contains("previously caught by `java.lang.Exception` here"),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "exception java.io.IOException is never thrown in body of corresponding try statement"
        ),
        "{rendered}"
    );
}

#[test]
fn anonymous_unimplemented_abstract_switch_missing_cases_and_generic_arity_labels() {
    let Some((_, rendered)) = compile_err(
        &[(
            "RichContext.java",
            indoc! {"
                import java.util.*;
                enum Suit { CLUBS, DIAMONDS, HEARTS, SPADES }
                sealed interface Shape permits Circle, Square {}
                final class Circle implements Shape {}
                final class Square implements Shape {}
                class Box<K, V> {}
                class Bounded<T extends Number> {}
                class RichContext {
                    Box<String> wrongArity;
                    Bounded<String> wrongBound;
                    void test(Suit suit, Shape shape, Object o) {
                        Runnable anon = new Runnable() {};
                        int a = switch (suit) {
                            case CLUBS -> 1;
                            case DIAMONDS -> 2;
                        };
                        int b = switch (shape) {
                            case Circle c -> 1;
                        };
                        switch (o) {
                            case CharSequence cs -> {}
                            case String s -> {}
                            default -> {}
                        }
                    }
                }
            "},
        )],
        ErrorFormat::Annotated,
        |_| {},
    ) else {
        return;
    };

    // Anonymous class shows `<anonymous Runnable>` (no leading space!) and concrete `@Override` stub
    assert!(
        rendered.contains(
            "<anonymous Runnable> is not abstract and does not override abstract method run() in java.lang.Runnable"
        ),
        "{rendered}"
    );
    assert!(rendered.contains("@Override"), "{rendered}");
    assert!(rendered.contains("public void run()"), "{rendered}");

    // Switch exhaustiveness names missing enum constants and sealed subtypes
    assert!(rendered.contains("`HEARTS`, `SPADES`"), "{rendered}");
    assert!(rendered.contains("`Square _`"), "{rendered}");

    // Switch dominance points to dominating supertype case
    assert!(
        rendered.contains("dominated by `java.lang.CharSequence` case here"),
        "{rendered}"
    );

    // Generic arity & bounds show declaration secondary labels and found vs expected count
    assert!(
        rendered.contains("`Box<K, V>` expects 2 type arguments, but 1 was supplied"),
        "{rendered}"
    );
    assert!(rendered.contains("`Box<K, V>` declared here"), "{rendered}");
    assert!(
        rendered.contains("type parameter `T` declared on `Bounded` with bound `java.lang.Number`"),
        "{rendered}"
    );
}

#[test]
fn jpms_module_invisibility_and_workspace_import_suggestions() {
    // 1. JPMS ModuleNotRead and PackageNotExported produce exact module-info fixes and labels.
    let Some((_, rendered)) = compile_err(
        &[
            (
                "m.lib/module-info.java",
                indoc! {"
                    module m.lib {
                        exports lib.api;
                    }
                "},
            ),
            (
                "m.lib/lib/api/Pub.java",
                "package lib.api; public class Pub {}\n",
            ),
            (
                "m.lib/lib/internal/Secret.java",
                "package lib.internal; public class Secret {}\n",
            ),
            (
                "m.app/module-info.java",
                indoc! {"
                    module m.app {
                        requires m.lib;
                    }
                "},
            ),
            (
                "m.app/app/UseSecret.java",
                indoc! {"
                    package app;
                    import lib.internal.Secret;
                    public class UseSecret {}
                "},
            ),
            ("m.noreq/module-info.java", "module m.noreq {}\n"),
            (
                "m.noreq/noreq/UsePub.java",
                indoc! {"
                    package noreq;
                    import lib.api.Pub;
                    public class UsePub {}
                "},
            ),
        ],
        ErrorFormat::Annotated,
        |_| {},
    ) else {
        return;
    };

    assert!(
        rendered.contains("add `exports lib.internal;` to `m.lib`'s `module-info.java`"),
        "{rendered}"
    );
    assert!(
        rendered.contains("--add-exports m.lib/lib.internal=m.app"),
        "{rendered}"
    );
    assert!(
        rendered.contains("module `m.lib` declared here"),
        "{rendered}"
    );
    assert!(
        rendered.contains("add `requires m.lib;` to `m.noreq`'s `module-info.java`"),
        "{rendered}"
    );
    assert!(
        rendered.contains("module `m.noreq` declared here"),
        "{rendered}"
    );

    // 2. Cross-package workspace type suggests importing from the user's own project package.
    let Some((_, ws_rendered)) = compile_err(
        &[
            (
                "com/acme/model/Widget.java",
                "package com.acme.model; public class Widget {}\n",
            ),
            (
                "com/acme/app/Main.java",
                indoc! {"
                    package com.acme.app;
                    public class Main {
                        Widget w;
                    }
                "},
            ),
        ],
        ErrorFormat::Annotated,
        |_| {},
    ) else {
        return;
    };
    assert!(
        ws_rendered.contains(
            "consider importing `com.acme.model.Widget`: `import com.acme.model.Widget;`"
        ),
        "{ws_rendered}"
    );
    assert!(
        ws_rendered.contains("+ import com.acme.model.Widget;"),
        "{ws_rendered}"
    );
}

#[test]
fn workspace_code_actions_nowarn_werror_and_truncation_notes() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    // 1. Workspace code actions for missing import, primitive generic arg, typo, and redundant cast.
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        ..CompilerOptions::default()
    };
    opts.lint.enabled.push("cast".to_string());
    let mut ws = Workspace::with_classpath(opts, cp.clone());
    let src = indoc! {"
        import java.util.ArrayList;
        class Fixes {
            List<String> items;
            ArrayList<int> nums;
            Strng name;
            void f(String s) {
                String t = (String) s;
            }
        }
    "};
    let path = PathBuf::from("Fixes.java");
    ws.set_file(path.clone(), src);
    let analysis = ws.analysis();
    let fid = analysis.file_id(&path).expect("file id");
    let list_off = u32::try_from(src.find("List<String>").expect("List field")).unwrap();
    let int_off = u32::try_from(src.find("int").expect("int")).unwrap();
    let strng_off = u32::try_from(src.find("Strng").expect("Strng")).unwrap();
    let cast_off = u32::try_from(src.find("(String)").expect("cast")).unwrap();

    let list_actions = analysis.code_actions_at(fid, list_off);
    assert!(
        list_actions
            .iter()
            .any(|a| a.title.contains("java.util.List")
                && a.applicability == Applicability::MachineApplicable),
        "{list_actions:?}"
    );

    let int_actions = analysis.code_actions_at(fid, int_off);
    assert!(
        int_actions.iter().any(|a| {
            a.edits.first().is_some_and(|e| e.new_text == "Integer")
                && a.applicability == Applicability::MachineApplicable
        }),
        "{int_actions:?}"
    );

    let typo_actions = analysis.code_actions_at(fid, strng_off);
    assert!(
        typo_actions.iter().any(|a| {
            a.edits.first().is_some_and(|e| e.new_text == "String")
                && a.applicability == Applicability::MaybeIncorrect
        }),
        "{typo_actions:?}"
    );

    let cast_actions = analysis.code_actions_at(fid, cast_off);
    assert!(
        cast_actions.iter().any(|a| {
            a.edits.first().is_some_and(|e| e.new_text.is_empty())
                && a.applicability == Applicability::MachineApplicable
        }),
        "{cast_actions:?}"
    );

    // 2. Workspace honors `nowarn` and `warnings_as_errors`.
    let warn_src = "class W { void f(String s) { String t = (String) s; } }\n";
    let mut opts_nowarn = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        nowarn: true,
        ..CompilerOptions::default()
    };
    opts_nowarn.lint.enabled.push("cast".to_string());
    let mut ws_nowarn = Workspace::with_classpath(opts_nowarn, cp.clone());
    ws_nowarn.set_file("W.java", warn_src);
    let a_nw = ws_nowarn.analysis();
    assert!(
        a_nw.all_diagnostics().is_empty(),
        "unexpected warning with -nowarn"
    );

    let mut opts_werr = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        warnings_as_errors: true,
        ..CompilerOptions::default()
    };
    opts_werr.lint.enabled.push("cast".to_string());
    let mut ws_werr = Workspace::with_classpath(opts_werr, cp);
    ws_werr.set_file("W.java", warn_src);
    let a_we = ws_werr.analysis();
    assert!(
        a_we.all_diagnostics()
            .iter()
            .any(|d| d.severity == ristretto_compiler::Severity::Error),
        "{:?}",
        a_we.all_diagnostics()
    );
    assert!(
        a_we.global_diagnostics().is_empty(),
        "promoted warning must retain its source location"
    );

    // 3. `-Xmaxerrs` prints omitted count note and reports true total.
    let Some((count, rendered)) = compile_err(
        &[(
            "Many.java",
            indoc! {"
                class Many {
                    int a = \"x\";
                    int b = \"y\";
                    int c = \"z\";
                }
            "},
        )],
        ErrorFormat::Annotated,
        |o| o.max_errors = 1,
    ) else {
        return;
    };
    assert_eq!(count, 3);
    assert!(
        rendered.contains("note: 2 additional errors omitted (increase with -Xmaxerrs)"),
        "{rendered}"
    );
    assert!(
        rendered.contains("aborting due to 3 previous errors"),
        "{rendered}"
    );
}

#[test]
fn unicode_width_alignment_explain_registry_and_color_mode() {
    // 1. CJK wide characters (width 2 each) align carets & underlines accurately in both renderers.
    let src = "String s = \"日本語\" + bad;\n";
    let bad_start = u32::try_from(src.find("bad").expect("bad")).unwrap();
    let bad_end = bad_start + 3;
    let file = SourceFile::new(FileId(0), "Unicode.java", src);
    let diag = Diagnostic::error(
        DiagnosticCode::UNRESOLVED,
        Span::new(FileId(0), TextRange::new(bad_start, bad_end)),
        "cannot find symbol",
    );
    let classic = render_classic(std::slice::from_ref(&diag), std::slice::from_ref(&file));
    let annotated = render_annotated(&[diag], &[file], false);
    // Prefix before `bad`: `String s = "` (12 cols) + `日本語` (6 cols) + `" + ` (4 cols) = 22 display cols.
    assert!(
        classic.contains(&format!("{}{}", " ".repeat(22), "^")),
        "{classic}"
    );
    assert!(
        annotated.contains(&format!("  | {}{}", " ".repeat(22), "^^^")),
        "{annotated}"
    );

    // 2. Every diagnostic code in `DiagnosticCode::ALL` round-trips and has non-empty explanation.
    assert!(DiagnosticCode::ALL.len() >= 15);
    for &code in DiagnosticCode::ALL {
        assert_eq!(DiagnosticCode::from_str_code(code.0), Some(code));
        assert_eq!(
            DiagnosticCode::from_str_code(&code.0.to_ascii_lowercase()),
            Some(code)
        );
        let doc = code.explain();
        assert!(!doc.is_empty(), "empty explanation for {}", code.0);
        assert!(doc.contains(code.0), "explanation missing code {}", code.0);
    }
    assert_eq!(DiagnosticCode::from_str_code("J9999"), None);

    // 3. ColorMode parsing round-trips.
    assert_eq!(ColorMode::from_str("auto"), Ok(ColorMode::Auto));
    assert_eq!(ColorMode::from_str("ALWAYS"), Ok(ColorMode::Always));
    assert_eq!(ColorMode::from_str("never"), Ok(ColorMode::Never));
    assert!(ColorMode::from_str("bogus").is_err());
    assert!(ColorMode::Always.use_color());
    assert!(!ColorMode::Never.use_color());
}
