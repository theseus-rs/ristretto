//! Comprehensive tests for granular `Jxxxx` diagnostic codes, dual-surface rendering
//! (`ErrorFormat::Classic` vs `ErrorFormat::Annotated`), cross-file suggestions, and Eclipse ECJ /
//! IntelliJ-style extended IDE inspections (`unused`, `null`, `constant-condition`, `resource-leak`).

use crate::harness::{openjdk_25_home, shared_classpath};
use indoc::indoc;
use ristretto_compiler::{
    Applicability, ColorMode, Compiler, CompilerOptions, DiagnosticCode, Error, ErrorFormat,
    LintOptions, Severity, SourceUnit, SourceVersion, Workspace,
};
use std::path::Path;

fn analyze_with_lint(sources: &[(&str, &str)], lint_categories: &[&str]) -> Option<Workspace> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    for &cat in lint_categories {
        opts.lint.enabled.push(cat.to_string());
    }
    let mut ws = Workspace::with_classpath(opts, cp);
    for &(path, text) in sources {
        ws.set_file(path, text);
    }
    Some(ws)
}

#[test]
fn granular_diagnostic_codes_registry_families_and_explain() {
    assert!(
        DiagnosticCode::ALL.len() >= 50,
        "expected >= 50 granular + family codes, found {}",
        DiagnosticCode::ALL.len()
    );
    for &code in DiagnosticCode::ALL {
        assert_eq!(DiagnosticCode::from_str_code(code.0), Some(code));
        assert_eq!(
            DiagnosticCode::from_str_code(&code.0.to_ascii_lowercase()),
            Some(code)
        );
        let doc = code.explain();
        assert!(!doc.is_empty(), "missing --explain doc for {}", code.0);
        assert!(
            doc.contains(code.0),
            "--explain doc does not mention {}",
            code.0
        );
        let family = code.family();
        assert!(
            DiagnosticCode::ALL.contains(&family),
            "family {} of {} not in ALL",
            family.0,
            code.0
        );
    }

    assert_eq!(
        DiagnosticCode::MISSING_SEMICOLON.family(),
        DiagnosticCode::SYNTAX
    );
    assert_eq!(
        DiagnosticCode::UNRESOLVED_TYPE.family(),
        DiagnosticCode::UNRESOLVED
    );
    assert_eq!(
        DiagnosticCode::MODULE_ACCESS.family(),
        DiagnosticCode::ACCESS
    );
    assert_eq!(
        DiagnosticCode::INCOMPATIBLE_TYPES.family(),
        DiagnosticCode::TYPE_MISMATCH
    );
    assert_eq!(
        DiagnosticCode::NO_SUITABLE_METHOD.family(),
        DiagnosticCode::OVERLOAD
    );
    assert_eq!(
        DiagnosticCode::UNIMPLEMENTED_ABSTRACT.family(),
        DiagnosticCode::OVERRIDE
    );
    assert_eq!(
        DiagnosticCode::NOT_EFFECTIVELY_FINAL.family(),
        DiagnosticCode::FLOW
    );
    assert_eq!(
        DiagnosticCode::MISSING_RETURN.family(),
        DiagnosticCode::REACHABILITY
    );
    assert_eq!(
        DiagnosticCode::UNHANDLED_EXCEPTION.family(),
        DiagnosticCode::EXCEPTION
    );
    assert_eq!(
        DiagnosticCode::UNUSED_IMPORT.family(),
        DiagnosticCode::WARNING
    );
    assert_eq!(
        DiagnosticCode::RESOURCE_LEAK.family(),
        DiagnosticCode::WARNING
    );
}

#[test]
fn dual_surface_classic_vs_annotated_phrasing_and_module_info_cross_file_suggestion() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    let sources = [
        (
            "m.lib/module-info.java",
            "module m.lib {\n    exports lib.api;\n}\n",
        ),
        (
            "m.lib/lib/api/Pub.java",
            "package lib.api; public class Pub {}\n",
        ),
        ("m.app/module-info.java", "module m.app {\n}\n"),
        (
            "m.app/app/Main.java",
            "package app;\nimport lib.api.Pub;\npublic class Main { Pub p; }\n",
        ),
    ];
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();

    let classic_compiler = Compiler::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        },
        cp.clone(),
    );
    let Err(Error::CompilationFailed {
        rendered: classic_out,
        ..
    }) = classic_compiler.compile_sources(&units)
    else {
        panic!("expected classic failure");
    };
    assert!(
        classic_out.contains("lib.api.Pub is not visible"),
        "classic output should keep javac phrasing:\n{classic_out}"
    );

    let mut ws = Workspace::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        cp,
    );
    for (p, s) in sources {
        ws.set_file(p, s);
    }
    let analysis = ws.analysis();
    let app_fid = analysis
        .file_id(Path::new("m.app/app/Main.java"))
        .expect("Main.java id");
    let mod_fid = analysis
        .file_id(Path::new("m.app/module-info.java"))
        .expect("module-info.java id");
    let diags = analysis.diagnostics(app_fid);
    let mod_diag = diags
        .iter()
        .find(|d| d.code == DiagnosticCode::MODULE_ACCESS)
        .expect("expected J0120 MODULE_NOT_READ");
    assert!(
        mod_diag
            .suggestions
            .iter()
            .any(|s| s.span.file == mod_fid && s.replacement.contains("requires m.lib;")),
        "expected cross-file module-info.java suggestion, got {:?}",
        mod_diag.suggestions
    );
}

#[test]
fn xlint_all_werror_never_enables_ide_inspections() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    // Valid Java code that intentionally triggers IDE inspections (unused import, unused local,
    // unused private field, constant condition, unclosed AutoCloseable) MUST compile cleanly
    // under `-Xlint:all -Werror` to maintain 100% OpenJDK javac compatibility.
    let src = indoc! {r#"
        import java.util.List;
        import java.io.FileInputStream;
        public class JavacCompat {
            private int unusedField = 1;
            void work(String s) throws Exception {
                int unusedLocal = 42;
                if (true) {
                    FileInputStream fis = new FileInputStream("x");
                    if (s != null) {
                        System.out.println(s.length() + fis.available());
                    }
                }
            }
        }
    "#};

    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        warnings_as_errors: true,
        error_format: ErrorFormat::Classic,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    opts.lint.all = true;
    assert!(!opts.lint.any_ide_enabled());
    let compiler = Compiler::with_classpath(opts, cp);
    compiler
        .compile_sources(&[SourceUnit::new("JavacCompat.java", src)])
        .expect("`-Xlint:all -Werror` must not fail on opt-in IDE inspections");

    // CLI parsing accepts `-Xlint:ide` and individual IDE categories, while `-Xlint:all` keeps them off.
    let parsed_all = CompilerOptions::parse_javac_args(&["-Xlint:all"]).expect("parse -Xlint:all");
    assert!(!parsed_all.lint.any_ide_enabled());
    let parsed_ide = CompilerOptions::parse_javac_args(&["-Xlint:ide"]).expect("parse -Xlint:ide");
    assert!(parsed_ide.lint.is_enabled("unused"));
    assert!(parsed_ide.lint.is_enabled("null"));
    assert!(parsed_ide.lint.is_enabled("constant-condition"));
    assert!(parsed_ide.lint.is_enabled("resource-leak"));
    let parsed_partial =
        CompilerOptions::parse_javac_args(&["-Xlint:ide,-null"]).expect("parse -Xlint:ide,-null");
    assert!(parsed_partial.lint.is_enabled("unused"));
    assert!(!parsed_partial.lint.is_enabled("null"));
    assert!(!LintOptions::is_ide_category("unchecked"));
    assert!(LintOptions::is_ide_category("resource-leak"));
}

#[test]
fn inspection_unused_imports_locals_and_private_members() {
    let src = indoc! {r#"
        import java.util.List;
        import java.util.Map;
        import java.util.Map;
        import java.lang.String;

        public class UnusedDemo implements java.io.Serializable {
            private static final long serialVersionUID = 1L;
            private int unusedField = 7;
            private int usedField = 3;
            private void unusedHelper() {}
            private void usedHelper() {}
            @Deprecated
            private int annotatedUnused = 0;

            public int run(Map<String, Integer> map) {
                int unusedLocal = 10;
                int _ = 99;
                usedHelper();
                return usedField + map.size();
            }

            @SuppressWarnings("unused")
            private int suppressedField = 5;
        }
    "#};
    let Some(ws) = analyze_with_lint(&[("UnusedDemo.java", src)], &["unused"]) else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis
        .file_id(Path::new("UnusedDemo.java"))
        .expect("file id");
    let diags = analysis.diagnostics(fid);

    assert!(
        diags.iter().all(|d| d.severity == Severity::Warning),
        "expected only warnings, got {diags:?}"
    );
    let unused_imports: Vec<_> = diags
        .iter()
        .filter(|d| d.code == DiagnosticCode::UNUSED_IMPORT)
        .collect();
    // Expect: unused `java.util.List`, duplicate `java.util.Map`, redundant `java.lang.String`.
    assert_eq!(
        unused_imports.len(),
        3,
        "expected 3 unused/duplicate/redundant import warnings, got {unused_imports:?}"
    );
    assert!(
        unused_imports
            .iter()
            .all(|d| d.lint == Some("unused") && !d.suggestions.is_empty()),
        "each unused import must have lint=\"unused\" and a removal suggestion"
    );

    let unused_locals: Vec<_> = diags
        .iter()
        .filter(|d| d.code == DiagnosticCode::UNUSED_LOCAL)
        .collect();
    assert_eq!(
        unused_locals.len(),
        1,
        "expected only `unusedLocal` (not `_`), got {unused_locals:?}"
    );
    assert!(unused_locals[0].message.contains("unusedLocal"));

    let unused_members: Vec<_> = diags
        .iter()
        .filter(|d| d.code == DiagnosticCode::UNUSED_PRIVATE_MEMBER)
        .collect();
    let member_msgs: Vec<&str> = unused_members.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        unused_members.len(),
        2,
        "expected `unusedField` and `unusedHelper` only (skipping serialVersionUID, annotated, suppressed), got {member_msgs:?}"
    );
    assert!(member_msgs.iter().any(|m| m.contains("unusedField")));
    assert!(member_msgs.iter().any(|m| m.contains("unusedHelper")));
}

#[test]
fn inspection_nullness_flow_guards_and_annotations() {
    let src = indoc! {"
        import java.util.Objects;
        @interface Nullable {}

        public class NullDemo {
            int directNull() {
                String s = null;
                return s.length();
            }

            int nullableParam(@Nullable String s) {
                return s.length();
            }

            int guardedEarlyReturn(@Nullable String s) {
                if (s == null) {
                    return 0;
                }
                return s.length();
            }

            boolean guardedShortCircuit(@Nullable String s) {
                return s != null && s.isEmpty();
            }

            int guardedRequireNonNull(@Nullable String s) {
                Objects.requireNonNull(s);
                return s.length();
            }

            int guardedInstanceOf(@Nullable Object o) {
                if (o instanceof String str) {
                    return str.length();
                }
                return 0;
            }
        }
    "};
    let Some(ws) = analyze_with_lint(&[("NullDemo.java", src)], &["null"]) else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis
        .file_id(Path::new("NullDemo.java"))
        .expect("file id");
    let null_diags: Vec<_> = analysis
        .diagnostics(fid)
        .into_iter()
        .filter(|d| d.code == DiagnosticCode::NULL_DEREFERENCE)
        .collect();

    assert_eq!(
        null_diags.len(),
        2,
        "expected exactly 2 null dereferences (directNull & nullableParam), no false positives on guarded methods; got: {null_diags:#?}"
    );
    assert!(
        null_diags
            .iter()
            .all(|d| d.lint == Some("null") && !d.suggestions.is_empty()),
        "null dereference warnings should provide quick-fix suggestions"
    );
}

#[test]
fn inspection_constant_conditions_and_redundant_null_checks() {
    let src = indoc! {r#"
        public class ConstCondDemo {
            int test(boolean flag) {
                int out = 0;
                if (true) {
                    out += 1;
                }
                if (false) {
                    out += 2;
                }
                String s = "hello";
                if (s != null) {
                    out += s.length();
                }
                if (flag) {
                    out += 4;
                }
                return out;
            }
        }
    "#};
    let Some(ws) = analyze_with_lint(&[("ConstCondDemo.java", src)], &["constant-condition"])
    else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis
        .file_id(Path::new("ConstCondDemo.java"))
        .expect("file id");
    let diags = analysis.diagnostics(fid);
    let const_conds: Vec<_> = diags
        .iter()
        .filter(|d| d.code == DiagnosticCode::CONSTANT_CONDITION)
        .collect();
    let redundant_nulls: Vec<_> = diags
        .iter()
        .filter(|d| d.code == DiagnosticCode::REDUNDANT_NULL_CHECK)
        .collect();
    assert_eq!(
        const_conds.len(),
        2,
        "expected `if (true)` and `if (false)` warnings, got {const_conds:?}"
    );
    assert_eq!(
        redundant_nulls.len(),
        1,
        "expected redundant `s != null` warning, got {redundant_nulls:?}"
    );
    assert!(
        redundant_nulls[0]
            .suggestions
            .iter()
            .any(|s| s.replacement == "true" && s.applicability == Applicability::MaybeIncorrect),
        "expected `true` replacement suggestion, got {:?}",
        redundant_nulls[0].suggestions
    );
}

#[test]
fn inspection_resource_leak_tracks_close_twr_transfer_and_in_memory_exclusions() {
    let src = indoc! {"
        import java.io.*;

        public class LeakDemo {
            int leaked(String p) throws IOException {
                FileInputStream fis = new FileInputStream(p);
                return fis.read();
            }

            int closedExplicitly(String p) throws IOException {
                FileInputStream fis = new FileInputStream(p);
                int b = fis.read();
                fis.close();
                return b;
            }

            int closedWithTwr(String p) throws IOException {
                try (FileInputStream fis = new FileInputStream(p)) {
                    return fis.read();
                }
            }

            InputStream transferredByReturn(String p) throws IOException {
                FileInputStream fis = new FileInputStream(p);
                return fis;
            }

            byte[] inMemoryExcluded() {
                ByteArrayOutputStream baos = new ByteArrayOutputStream();
                baos.write(65);
                return baos.toByteArray();
            }
        }
    "};
    let Some(ws) = analyze_with_lint(&[("LeakDemo.java", src)], &["resource-leak"]) else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis
        .file_id(Path::new("LeakDemo.java"))
        .expect("file id");
    let leak_diags: Vec<_> = analysis
        .diagnostics(fid)
        .into_iter()
        .filter(|d| d.code == DiagnosticCode::RESOURCE_LEAK)
        .collect();
    assert_eq!(
        leak_diags.len(),
        1,
        "expected only `leaked()` to warn, got {leak_diags:#?}"
    );
    assert!(leak_diags[0].message.contains("fis"));
    assert_eq!(leak_diags[0].lint, Some("resource-leak"));
}

#[test]
fn inspection_covers_all_members_control_flow_switches_and_expressions() {
    let src = indoc! {r#"
        import java.io.*;
        import java.util.*;

        @interface Nullable {}
        @interface NonNull {}

        @SuppressWarnings({"unused"})
        public class ExhaustiveInspect {
            static int staticCount;
            Object fieldRef;

            static {
                String initNull = null;
                if (initNull != null) {
                    staticCount = initNull.length();
                }
            }

            @SuppressWarnings({"null"})
            ExhaustiveInspect(@NonNull String name, @Nullable String opt) {
                super();
                this.fieldRef = name + opt;
            }

            class Inner {}
            enum Kind {
                A;
                int value() {
                    int x = 1;
                    if (x == x) {
                        return x;
                    }
                    return 0;
                }
            }
            record Pair(String a, int b) {
                int len() {
                    return a != null ? a.length() : b;
                }
            }
            interface Helper {
                default int check(@Nullable String s) {
                    if (!(null == s)) {
                        return s.length();
                    }
                    return 0;
                }
            }

            int controlFlowAndExprs(@Nullable String s, @Nullable List<String> xs, boolean flag, String path) throws IOException {
                int acc = 0;
                int j = 0;
                do {
                    acc += j;
                    j++;
                } while (j < 2);

                for (int i = 0; i < 2; i++) {
                    acc += i;
                }
                for (j = 0; j < 2; j++) {
                    acc += j;
                }

                List<String> nullList = null;
                for (String item : nullList) {
                    acc += item.length();
                }

                Object nullLock = null;
                synchronized (nullLock) {
                    acc += 1;
                }

                FileInputStream fis = new FileInputStream(path);
                try (fis) {
                    acc += fis.read();
                } catch (IOException e) {
                    acc += e.getMessage().length();
                } finally {
                    acc += 1;
                }

                assert s != null : "s must not be null";
                acc += s.length();

                String nullSel = null;
                lbl: switch (nullSel) {
                    case String v when v.length() > 0 -> { acc += v.length(); }
                    case "x" -> acc += 2;
                    default -> throw new IllegalStateException();
                }

                int swVal = switch (s) {
                    case "a":
                        yield 1;
                    default:
                        yield 2;
                };
                acc += swVal;

                ExhaustiveInspect outerNull = null;
                Inner inner = outerNull.new Inner();
                this.fieldRef = inner;

                FileInputStream f1 = new FileInputStream(path);
                FileInputStream f2 = new FileInputStream(path);
                Object[] arr1 = new Object[1];
                Object[] arr2 = new Object[] { f1 };
                Object[] arr3 = { f2 };
                this.fieldRef = arr1;
                this.fieldRef = arr2;
                this.fieldRef = arr3;

                boolean neg = !flag;
                boolean orCheck = s == null || s.isEmpty();
                int tern = (s == null) ? 0 : s.length();
                String alwaysNull = null;
                boolean badInst = alwaysNull instanceof String;
                if (neg && orCheck && badInst) {
                    acc += tern;
                }
                return acc;
            }
        }
    "#};
    let compact_src = indoc! {"
        void main() {
            String s = null;
            int n = s.length();
        }
    "};
    let Some(ws) = analyze_with_lint(
        &[
            ("ExhaustiveInspect.java", src),
            ("CompactMain.java", compact_src),
        ],
        &["null", "constant-condition", "resource-leak", "unused"],
    ) else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis
        .file_id(Path::new("ExhaustiveInspect.java"))
        .expect("file id");
    let diags = analysis.diagnostics(fid);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagnosticCode::NULL_DEREFERENCE),
        "expected null dereference diagnostics, got {diags:#?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagnosticCode::CONSTANT_CONDITION),
        "expected constant condition diagnostics (x == x and null instanceof), got {diags:#?}"
    );
    let compact_fid = analysis
        .file_id(Path::new("CompactMain.java"))
        .expect("compact file id");
    assert!(
        analysis
            .diagnostics(compact_fid)
            .iter()
            .any(|d| d.code == DiagnosticCode::NULL_DEREFERENCE),
        "expected null dereference in compact source file"
    );
}
