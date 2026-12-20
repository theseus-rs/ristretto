//! Quick-fix round-trip apply-and-recheck test suite.
//!
//! For every compiler-emitted [`Suggestion`] and lazy generative IDE [`CodeAction`], applies the
//! exact byte-offset edit(s) (single-edit, multi-edit, and cross-file) to the source files,
//! validates non-overlapping UTF-8 boundaries, re-analyzes in [`Workspace`], compiles to verified
//! JVM bytecode via [`ClassFile::verify()`], and cross-checks patched sources against host
//! `OpenJDK` `javac` via batched [`JavacOracleCase`].

use crate::harness::{
    JavacOracleCase, openjdk_25_home, run_javac_oracle_batch, shared_classpath,
    shared_release_classpath,
};
use indoc::indoc;
use ristretto_classfile::ClassFile;
use ristretto_compiler::{
    Analysis, Applicability, CodeAction, ColorMode, Compiler, CompilerOptions, DiagnosticCode,
    ErrorFormat, FileId, Severity, SourceUnit, SourceVersion, TargetVersion, TextEdit, TextRange,
    Workspace,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Atomically apply a set of byte-offset [`TextEdit`]s across one or more workspace files.
/// Validates UTF-8 char boundaries and non-overlapping spans before mutating any text.
fn apply_code_action_edits(
    analysis: &Analysis,
    sources: &BTreeMap<PathBuf, String>,
    edits: &[TextEdit],
) -> BTreeMap<PathBuf, String> {
    assert!(
        !edits.is_empty(),
        "code action must produce at least one edit"
    );
    let mut by_file: BTreeMap<PathBuf, Vec<&TextEdit>> = BTreeMap::new();
    for edit in edits {
        let sf = analysis
            .file(edit.span.file)
            .unwrap_or_else(|| panic!("edit targets unknown file {:?}", edit.span.file));
        by_file.entry(sf.path.clone()).or_default().push(edit);
    }

    let mut updated = sources.clone();
    for (path, mut file_edits) in by_file {
        let text = updated
            .get_mut(&path)
            .unwrap_or_else(|| panic!("missing source for {}", path.display()));
        file_edits.sort_by_key(|e| (e.span.range.start, e.span.range.end));
        for pair in file_edits.windows(2) {
            if let [first, second] = pair {
                assert!(
                    first.span.range.end <= second.span.range.start,
                    "overlapping edits in {}: {:?} and {:?}",
                    path.display(),
                    first.span.range,
                    second.span.range
                );
            }
        }
        for edit in file_edits.into_iter().rev() {
            let start = edit.span.range.start as usize;
            let end = edit.span.range.end as usize;
            assert!(
                start <= end && end <= text.len(),
                "edit range {start}..{end} out of bounds for {} (len {})",
                path.display(),
                text.len()
            );
            assert!(
                text.is_char_boundary(start) && text.is_char_boundary(end),
                "edit range {start}..{end} splits UTF-8 codepoint in {}",
                path.display()
            );
            text.replace_range(start..end, &edit.new_text);
        }
    }
    updated
}

fn make_ws_with_version(
    sources: &[(&str, &str)],
    lints: &[&str],
    version: SourceVersion,
    release: Option<SourceVersion>,
) -> Option<(Workspace, BTreeMap<PathBuf, String>)> {
    let jdk_home = openjdk_25_home()?;
    let cp = if let Some(rel) = release {
        shared_release_classpath(rel)?
    } else {
        shared_classpath()?
    };
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        release,
        source_version: version,
        target_version: TargetVersion(version),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    for &cat in lints {
        opts.lint.enabled.push(cat.to_string());
    }
    let mut ws = Workspace::with_classpath(opts, cp);
    let mut map = BTreeMap::new();
    for &(path, text) in sources {
        ws.set_file(path, text);
        map.insert(PathBuf::from(path), text.to_string());
    }
    Some((ws, map))
}

fn all_actions(analysis: &Analysis, fid: FileId) -> Vec<CodeAction> {
    let len = u32::try_from(analysis.file(fid).expect("file").text.len()).unwrap_or(u32::MAX);
    analysis.code_actions_in_range(fid, TextRange::new(0, len))
}

fn find_action(analysis: &Analysis, fid: FileId, title_substr: &str) -> CodeAction {
    let actions = all_actions(analysis, fid);
    actions
        .iter()
        .find(|a| a.title.contains(title_substr))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "expected code action containing {title_substr:?}, available actions: {:#?}",
                actions
                    .iter()
                    .map(|a| (&a.title, a.diagnostic_code, a.applicability))
                    .collect::<Vec<_>>()
            )
        })
}

struct RoundtripCase<'a> {
    label: &'a str,
    sources: &'a [(&'a str, &'a str)],
    target_file: &'a str,
    target_code: DiagnosticCode,
    action_title_substr: &'a str,
    expected_applicability: Option<Applicability>,
    lints: &'a [&'a str],
    version: SourceVersion,
    release: Option<SourceVersion>,
    allow_new_warnings: bool,
    verify_with_javac: bool,
}

impl<'a> RoundtripCase<'a> {
    fn new(
        label: &'a str,
        sources: &'a [(&'a str, &'a str)],
        target_file: &'a str,
        target_code: DiagnosticCode,
        action_title_substr: &'a str,
    ) -> Self {
        Self {
            label,
            sources,
            target_file,
            target_code,
            action_title_substr,
            expected_applicability: None,
            lints: &[],
            version: SourceVersion::Java25,
            release: None,
            allow_new_warnings: false,
            verify_with_javac: true,
        }
    }

    const fn applicability(mut self, app: Applicability) -> Self {
        self.expected_applicability = Some(app);
        self
    }

    const fn lints(mut self, lints: &'a [&'a str]) -> Self {
        self.lints = lints;
        self
    }

    const fn release(mut self, rel: SourceVersion) -> Self {
        self.version = rel;
        self.release = Some(rel);
        self
    }

    const fn allow_new_warnings(mut self) -> Self {
        self.allow_new_warnings = true;
        self
    }

    const fn skip_javac_oracle(mut self) -> Self {
        self.verify_with_javac = false;
        self
    }
}

/// Apply the matching quick fix, re-analyze in the workspace, assert the target diagnostic code
/// disappears with zero errors (and no newly introduced warnings unless opted in), compile to
/// non-empty verified `.class` bytecode, and optionally queue the patched source for `OpenJDK`
/// `javac` oracle verification.
fn run_roundtrip(case: &RoundtripCase<'_>, oracle_cases: &mut Vec<JavacOracleCase>) {
    let Some((mut ws, initial_map)) =
        make_ws_with_version(case.sources, case.lints, case.version, case.release)
    else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis
        .file_id(Path::new(case.target_file))
        .unwrap_or_else(|| panic!("[{}] missing file_id for {}", case.label, case.target_file));
    let before_diags = analysis.diagnostics(fid);
    let target_diag = before_diags
        .iter()
        .find(|d| d.code == case.target_code)
        .unwrap_or_else(|| {
            panic!(
                "[{}] expected initial diagnostic {}, got {before_diags:#?}",
                case.label, case.target_code.0
            )
        });
    let target_was_warning = target_diag.severity == Severity::Warning;
    let before_warnings = analysis
        .all_diagnostics()
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();

    let action = find_action(&analysis, fid, case.action_title_substr);
    if let Some(expected_app) = case.expected_applicability {
        assert_eq!(
            action.applicability, expected_app,
            "[{}] unexpected applicability for {:?}",
            case.label, action.title
        );
    }
    let after_map = apply_code_action_edits(&analysis, &initial_map, &action.edits);

    for (path, text) in &after_map {
        ws.set_file(path.clone(), text.as_str());
    }
    let after = ws.analysis();
    let after_fid = after
        .file_id(Path::new(case.target_file))
        .expect("after fid");
    let after_diags = after.all_diagnostics();
    let remaining_errors: Vec<_> = after_diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        remaining_errors.is_empty(),
        "[{}] applying fix {:?} left errors!\n--- UPDATED SOURCES ---\n{after_map:#?}\n--- ERRORS ---\n{remaining_errors:#?}",
        case.label,
        action.title
    );
    assert!(
        !after
            .diagnostics(after_fid)
            .iter()
            .any(|d| d.code == case.target_code),
        "[{}] target diagnostic {} still present after applying {:?}!\n--- UPDATED SOURCES ---\n{after_map:#?}",
        case.label,
        case.target_code.0,
        action.title
    );
    if !case.allow_new_warnings {
        let after_warnings = after_diags
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count();
        if target_was_warning {
            assert!(
                after_warnings < before_warnings,
                "[{}] applying warning fix {:?} did not reduce warning count (before={before_warnings}, after={after_warnings}):\n{after_diags:#?}\n--- UPDATED SOURCES ---\n{after_map:#?}",
                case.label,
                action.title
            );
        } else {
            assert!(
                after_warnings <= before_warnings,
                "[{}] applying fix {:?} introduced new warnings (before={before_warnings}, after={after_warnings}):\n{after_diags:#?}\n--- UPDATED SOURCES ---\n{after_map:#?}",
                case.label,
                action.title
            );
        }
    }

    let jdk_home = openjdk_25_home().expect("jdk");
    let cp = if let Some(rel) = case.release {
        shared_release_classpath(rel).expect("release cp")
    } else {
        shared_classpath().expect("cp")
    };
    let compiler = Compiler::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            release: case.release,
            source_version: case.version,
            target_version: TargetVersion(case.version),
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        },
        cp,
    );
    let units: Vec<SourceUnit> = after_map
        .iter()
        .map(|(p, s)| SourceUnit::new(p.to_string_lossy().as_ref(), s.as_str()))
        .collect();
    let output = compiler.compile_sources(&units).unwrap_or_else(|e| {
        panic!(
            "[{}] patched source failed full compilation:\n{after_map:#?}\n{e}",
            case.label
        )
    });
    assert!(
        !output.classes.is_empty(),
        "[{}] patched source produced 0 compiled .class files:\n{after_map:#?}",
        case.label
    );
    for (name, bytes) in &output.classes {
        ClassFile::from_bytes(bytes.as_slice())
            .and_then(|cf| cf.verify())
            .unwrap_or_else(|e| panic!("[{}] ClassFile::verify failed on {name}: {e}", case.label));
    }

    if case.verify_with_javac {
        let mut flags = Vec::new();
        if let Some(rel) = case.release {
            flags.push("--release".to_string());
            flags.push(rel.feature().to_string());
        }
        oracle_cases.push(JavacOracleCase {
            id: case.label.to_string(),
            flags,
            files: after_map
                .iter()
                .map(|(p, s)| (p.to_string_lossy().replace('\\', "/"), s.clone()))
                .collect(),
            expect_accept: true,
        });
    }
}

fn flush_oracle(oracle_cases: &[JavacOracleCase]) {
    if oracle_cases.is_empty() {
        return;
    }
    if let Some(jdk_home) = openjdk_25_home() {
        run_javac_oracle_batch(jdk_home, oracle_cases);
    }
}

fn assert_no_action_with_title(
    label: &str,
    sources: &[(&str, &str)],
    target_file: &str,
    lints: &[&str],
    version: SourceVersion,
    release: Option<SourceVersion>,
    forbidden_title_substr: &str,
) {
    let Some((ws, _)) = make_ws_with_version(sources, lints, version, release) else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis
        .file_id(Path::new(target_file))
        .unwrap_or_else(|| panic!("[{label}] missing file_id for {target_file}"));
    let actions = all_actions(&analysis, fid);
    assert!(
        !actions
            .iter()
            .any(|a| a.title.contains(forbidden_title_substr)),
        "[{label}] expected NO code action containing {forbidden_title_substr:?}, but found:\n{actions:#?}"
    );
}

#[test]
fn roundtrip_syntax_and_parser_fixes() {
    let mut oracle = Vec::new();

    // J0010 (`parser/engine.rs:382`): Missing semicolon in field declaration.
    run_roundtrip(
        &RoundtripCase::new(
            "missing_semicolon_field",
            &[(
                "Semi.java",
                indoc! {"
                    public class Semi {
                        int x = 42
                    }
                "},
            )],
            "Semi.java",
            DiagnosticCode::MISSING_SEMICOLON,
            ";",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0010 (`parser/engine.rs:382`): Missing semicolon in statement inside method body.
    run_roundtrip(
        &RoundtripCase::new(
            "missing_semicolon_stmt",
            &[(
                "SemiStmt.java",
                indoc! {"
                    public class SemiStmt {
                        int f(int x) {
                            return x
                        }
                    }
                "},
            )],
            "SemiStmt.java",
            DiagnosticCode::MISSING_SEMICOLON,
            ";",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0012 (`parser/decls.rs:658`): Misspelled constructor renamed to enclosing class name.
    run_roundtrip(
        &RoundtripCase::new(
            "misspelled_constructor_rename",
            &[(
                "Widget.java",
                indoc! {"
                    public class Widget {
                        public Widgt(int x) {}
                    }
                "},
            )],
            "Widget.java",
            DiagnosticCode::MISSING_RETURN_TYPE,
            "rename to constructor `Widget`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0012 (`parser/decls.rs:664`): Secondary `add void return type` suggestion when close to ctor.
    run_roundtrip(
        &RoundtripCase::new(
            "misspelled_constructor_add_void",
            &[(
                "WidgetVoid.java",
                indoc! {"
                    public class WidgetVoid {
                        public WidgetVoi(int x) {}
                    }
                "},
            )],
            "WidgetVoid.java",
            DiagnosticCode::MISSING_RETURN_TYPE,
            "add `void` return type",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0012 (`parser/decls.rs:679`): Missing return type -> add `void ` (not close to ctor).
    run_roundtrip(
        &RoundtripCase::new(
            "missing_return_type_add_void",
            &[(
                "Runner.java",
                indoc! {"
                    public class Runner {
                        public execute(int x) {}
                    }
                "},
            )],
            "Runner.java",
            DiagnosticCode::MISSING_RETURN_TYPE,
            "add `void` return type",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0000 (`parser/engine.rs:935`): Duplicate standard modifier removal.
    run_roundtrip(
        &RoundtripCase::new(
            "duplicate_modifier_standard",
            &[(
                "DupMod.java",
                indoc! {"
                    public class DupMod {
                        public public int x = 1;
                    }
                "},
            )],
            "DupMod.java",
            DiagnosticCode::SYNTAX,
            "remove duplicate `public` modifier",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0000 (`parser/engine.rs:891`): Duplicate hyphenated `non-sealed` modifier removal.
    run_roundtrip(
        &RoundtripCase::new(
            "duplicate_modifier_non_sealed",
            &[(
                "DupNonSealed.java",
                indoc! {"
                    public sealed class DupNonSealed permits Sub {}
                    non-sealed non-sealed class Sub extends DupNonSealed {}
                "},
            )],
            "DupNonSealed.java",
            DiagnosticCode::SYNTAX,
            "remove duplicate `non-sealed` modifier",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    flush_oracle(&oracle);
}

#[test]
fn roundtrip_auto_imports_typos_and_cross_file_jpms() {
    let mut oracle = Vec::new();

    // J0110 (`sema/enter.rs:3511 -> 9162`): Common JDK import (`HashMap`).
    run_roundtrip(
        &RoundtripCase::new(
            "import_jdk_hashmap",
            &[(
                "demo/UseMap.java",
                indoc! {"
                    package demo;
                    public class UseMap {
                        HashMap<String, Integer> m = new HashMap<>();
                    }
                "},
            )],
            "demo/UseMap.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Import 'java.util.HashMap'",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0110 (`sema/enter.rs:3511 -> 9162`): Non-common full-classpath JDK import (`ReentrantLock`).
    run_roundtrip(
        &RoundtripCase::new(
            "import_classpath_reentrant_lock",
            &[(
                "demo/UseLock.java",
                indoc! {"
                    package demo;
                    public class UseLock {
                        ReentrantLock lock = new ReentrantLock();
                    }
                "},
            )],
            "demo/UseLock.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Import 'java.util.concurrent.locks.ReentrantLock'",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0110 (`sema/enter.rs:3511 -> 9162`): Cross-package workspace class import.
    run_roundtrip(
        &RoundtripCase::new(
            "import_workspace_type",
            &[
                ("model/Item.java", "package model;\npublic class Item {}\n"),
                (
                    "app/Main.java",
                    "package app;\npublic class Main { Item item; }\n",
                ),
            ],
            "app/Main.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Import 'model.Item'",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0110 (`sema/check.rs:974 -> 9162`): Expression-site type reference (`new ArrayList<>()`).
    run_roundtrip(
        &RoundtripCase::new(
            "import_expression_type_ref",
            &[(
                "demo/ExprTypeImp.java",
                indoc! {"
                    package demo;
                    public class ExprTypeImp {
                        Object make() {
                            return new ArrayList<String>();
                        }
                    }
                "},
            )],
            "demo/ExprTypeImp.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Import 'java.util.ArrayList'",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0110 (`sema/check.rs:3266 -> 9162`): Unresolved annotation type auto-import.
    run_roundtrip(
        &RoundtripCase::new(
            "import_annotation_type",
            &[
                (
                    "ann/Marker.java",
                    "package ann;\npublic @interface Marker {}\n",
                ),
                (
                    "app/Annotated.java",
                    "package app;\n@Marker\npublic class Annotated {}\n",
                ),
            ],
            "app/Annotated.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Import 'ann.Marker'",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0111 (`sema/check.rs:7406 -> 13420`): Unresolved uppercase identifier in expression position.
    run_roundtrip(
        &RoundtripCase::new(
            "import_uppercase_expr_ident",
            &[(
                "demo/StaticCallImp.java",
                indoc! {"
                    package demo;
                    public class StaticCallImp {
                        Object f() {
                            return Collections.emptyList();
                        }
                    }
                "},
            )],
            "demo/StaticCallImp.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Import 'java.util.Collections'",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0110 (`sema/enter.rs:9162`): Ambiguous multi-candidate auto-import (`java.util.Date` vs `java.sql.Date`).
    run_roundtrip(
        &RoundtripCase::new(
            "import_ambiguous_util_date",
            &[("UseDate1.java", "public class UseDate1 { Date d; }\n")],
            "UseDate1.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Import 'java.util.Date'",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "import_ambiguous_sql_date",
            &[("UseDate2.java", "public class UseDate2 { Date d; }\n")],
            "UseDate2.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Import 'java.sql.Date'",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0110 (`sema/enter.rs:9234`): Type typo rename (`Strng` -> `String`).
    run_roundtrip(
        &RoundtripCase::new(
            "type_typo_rename",
            &[(
                "Typo.java",
                indoc! {r#"
                    public class Typo {
                        Strng name = "ok";
                    }
                "#},
            )],
            "Typo.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "rename to `String`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // Regression: type typo rename preserves generic type arguments (`Bxo<String>` -> `Box<String>`).
    run_roundtrip(
        &RoundtripCase::new(
            "type_typo_rename_preserves_generics",
            &[(
                "GenericTypo.java",
                indoc! {"
                    class Box<T> { T value; }
                    public class GenericTypo {
                        Bxo<String> box;
                        String read() {
                            return box.value;
                        }
                    }
                "},
            )],
            "GenericTypo.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "rename to `Box`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0111 (`sema/check.rs:13407`): Unqualified local/field identifier typo rename.
    run_roundtrip(
        &RoundtripCase::new(
            "unqualified_ident_typo_rename",
            &[(
                "IdentTypo.java",
                indoc! {"
                    public class IdentTypo {
                        int f() {
                            int count = 7;
                            return cont;
                        }
                    }
                "},
            )],
            "IdentTypo.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "rename to `count`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0111 (`sema/check.rs:13441`): Unqualified method referenced without `()` -> add `()`.
    run_roundtrip(
        &RoundtripCase::new(
            "unqualified_method_add_parens",
            &[(
                "UnqualParens.java",
                indoc! {"
                    public class UnqualParens {
                        int compute() { return 42; }
                        int f() {
                            return compute;
                        }
                    }
                "},
            )],
            "UnqualParens.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "add `()` to call `compute()`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0111 (`sema/check.rs:7730 -> 13484`): Qualified instance field typo rename.
    run_roundtrip(
        &RoundtripCase::new(
            "qualified_instance_field_typo",
            &[(
                "InstFieldTypo.java",
                indoc! {"
                    class Holder { int value = 5; }
                    public class InstFieldTypo {
                        int f(Holder h) {
                            return h.valu;
                        }
                    }
                "},
            )],
            "InstFieldTypo.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "rename to `value`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0100 (`sema/check.rs:7593 -> 13484`): Qualified static field typo rename.
    run_roundtrip(
        &RoundtripCase::new(
            "qualified_static_field_typo",
            &[(
                "StaticFieldTypo.java",
                indoc! {"
                    class Consts { static int LIMIT = 10; }
                    public class StaticFieldTypo {
                        int f() {
                            return Consts.LIMTI;
                        }
                    }
                "},
            )],
            "StaticFieldTypo.java",
            DiagnosticCode::UNRESOLVED,
            "rename to `LIMIT`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0111 (`sema/check.rs:7730 -> 13501`): Qualified instance field-vs-method (`s.length` -> `s.length()`).
    run_roundtrip(
        &RoundtripCase::new(
            "qualified_instance_method_add_parens",
            &[(
                "Len.java",
                indoc! {"
                    public class Len {
                        int f(String s) {
                            return s.length;
                        }
                    }
                "},
            )],
            "Len.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "length()",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0100 (`sema/check.rs:7593 -> 13501`): Qualified static field-vs-method (`Math.random` -> `Math.random()`).
    run_roundtrip(
        &RoundtripCase::new(
            "qualified_static_method_add_parens",
            &[(
                "StaticParens.java",
                indoc! {"
                    public class StaticParens {
                        double f() {
                            return Math.random;
                        }
                    }
                "},
            )],
            "StaticParens.java",
            DiagnosticCode::UNRESOLVED,
            "add `()` to call `random()`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0111 (`sema/check.rs:7698`): Array `.length` typo rename (`arr.lenght` -> `arr.length`).
    run_roundtrip(
        &RoundtripCase::new(
            "array_length_typo_rename",
            &[(
                "ArrLenTypo.java",
                indoc! {"
                    public class ArrLenTypo {
                        int f(int[] arr) {
                            return arr.lenght;
                        }
                    }
                "},
            )],
            "ArrLenTypo.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "rename to `length`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0100 (`sema/check.rs:8442 -> 13555`): Qualified instance method typo rename.
    run_roundtrip(
        &RoundtripCase::new(
            "qualified_instance_method_typo",
            &[(
                "InstMethodTypo.java",
                indoc! {"
                    public class InstMethodTypo {
                        int f(String s) {
                            return s.lenght();
                        }
                    }
                "},
            )],
            "InstMethodTypo.java",
            DiagnosticCode::UNRESOLVED,
            "rename to `length`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0100 (`sema/check.rs:8442 -> 13555`): Qualified static method typo rename.
    run_roundtrip(
        &RoundtripCase::new(
            "qualified_static_method_typo",
            &[(
                "StaticMethodTypo.java",
                indoc! {"
                    public class StaticMethodTypo {
                        int f(int x) {
                            return Math.absx(x);
                        }
                    }
                "},
            )],
            "StaticMethodTypo.java",
            DiagnosticCode::UNRESOLVED,
            "rename to `abs`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0100 (`sema/check.rs:7918 -> 13555`): Intersection-typed receiver method typo rename.
    run_roundtrip(
        &RoundtripCase::new(
            "intersection_receiver_method_typo",
            &[(
                "InterMethodTypo.java",
                indoc! {"
                    public class InterMethodTypo {
                        <T extends Runnable & CharSequence> int f(T x) {
                            return x.lenght();
                        }
                    }
                "},
            )],
            "InterMethodTypo.java",
            DiagnosticCode::UNRESOLVED,
            "rename to `length`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0220 (`sema/check.rs:12453 -> 13555`): Method reference typo rename (`String::lenght`).
    run_roundtrip(
        &RoundtripCase::new(
            "method_ref_typo_rename",
            &[(
                "MRefTypo.java",
                indoc! {"
                    import java.util.function.ToIntFunction;
                    public class MRefTypo {
                        ToIntFunction<String> fn = String::lenght;
                    }
                "},
            )],
            "MRefTypo.java",
            DiagnosticCode::OVERLOAD,
            "rename to `length`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0112 (`sema/check.rs:8324 -> 13631`): Unqualified method typo rename.
    run_roundtrip(
        &RoundtripCase::new(
            "unqualified_method_typo",
            &[(
                "UnqualMethodTypo.java",
                indoc! {"
                    public class UnqualMethodTypo {
                        int helper() { return 1; }
                        int f() {
                            return helpr();
                        }
                    }
                "},
            )],
            "UnqualMethodTypo.java",
            DiagnosticCode::UNRESOLVED_METHOD,
            "rename to `helper`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0112 (`sema/check.rs:8324 -> 13645`): Unqualified variable called as method -> remove `()`.
    run_roundtrip(
        &RoundtripCase::new(
            "unqualified_var_remove_parens",
            &[(
                "VarParens.java",
                indoc! {"
                    public class VarParens {
                        int f() {
                            int answer = 42;
                            return answer();
                        }
                    }
                "},
            )],
            "VarParens.java",
            DiagnosticCode::UNRESOLVED_METHOD,
            "remove `()` to access `answer`",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0120 (`sema/env.rs:2624`): Cross-file JPMS `module-info.java` `requires` fix (single-type).
    run_roundtrip(
        &RoundtripCase::new(
            "jpms_cross_file_requires",
            &[
                (
                    "m.lib/module-info.java",
                    "module m.lib {\n    exports lib.api;\n}\n",
                ),
                (
                    "m.lib/lib/api/Pub.java",
                    "package lib.api;\npublic class Pub {}\n",
                ),
                ("m.app/module-info.java", "module m.app {\n}\n"),
                (
                    "m.app/app/Main.java",
                    "package app;\nimport lib.api.Pub;\npublic class Main { Pub p; }\n",
                ),
            ],
            "m.app/app/Main.java",
            DiagnosticCode::MODULE_ACCESS,
            "requires m.lib;",
        )
        .applicability(Applicability::MachineApplicable)
        .skip_javac_oracle(),
        &mut oracle,
    );

    // J0120 (`sema/env.rs:2664`): Cross-file JPMS `module-info.java` `exports` fix (single-type).
    run_roundtrip(
        &RoundtripCase::new(
            "jpms_cross_file_exports",
            &[
                ("m.lib/module-info.java", "module m.lib {\n}\n"),
                (
                    "m.lib/lib/api/Pub.java",
                    "package lib.api;\npublic class Pub {}\n",
                ),
                (
                    "m.app/module-info.java",
                    "module m.app {\n    requires m.lib;\n}\n",
                ),
                (
                    "m.app/app/Main.java",
                    "package app;\nimport lib.api.Pub;\npublic class Main { Pub p; }\n",
                ),
            ],
            "m.app/app/Main.java",
            DiagnosticCode::MODULE_ACCESS,
            "exports lib.api;",
        )
        .applicability(Applicability::MachineApplicable)
        .skip_javac_oracle(),
        &mut oracle,
    );

    // J0120 (`sema/env.rs:2526 / 2624`): Cross-file JPMS wildcard import `requires` & `exports`.
    run_roundtrip(
        &RoundtripCase::new(
            "jpms_wildcard_import_requires",
            &[
                (
                    "m.lib/module-info.java",
                    "module m.lib {\n    exports lib.api;\n}\n",
                ),
                (
                    "m.lib/lib/api/Pub.java",
                    "package lib.api;\npublic class Pub {}\n",
                ),
                ("m.app/module-info.java", "module m.app {\n}\n"),
                (
                    "m.app/app/Main.java",
                    "package app;\nimport lib.api.*;\npublic class Main { Pub p; }\n",
                ),
            ],
            "m.app/app/Main.java",
            DiagnosticCode::MODULE_ACCESS,
            "requires m.lib;",
        )
        .applicability(Applicability::MachineApplicable)
        .skip_javac_oracle(),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "jpms_wildcard_import_exports",
            &[
                ("m.lib/module-info.java", "module m.lib {\n}\n"),
                (
                    "m.lib/lib/api/Pub.java",
                    "package lib.api;\npublic class Pub {}\n",
                ),
                (
                    "m.app/module-info.java",
                    "module m.app {\n    requires m.lib;\n}\n",
                ),
                (
                    "m.app/app/Main.java",
                    "package app;\nimport lib.api.*;\npublic class Main { Pub p; }\n",
                ),
            ],
            "m.app/app/Main.java",
            DiagnosticCode::MODULE_ACCESS,
            "exports lib.api;",
        )
        .applicability(Applicability::MachineApplicable)
        .skip_javac_oracle(),
        &mut oracle,
    );

    flush_oracle(&oracle);
}

#[test]
fn roundtrip_type_cast_switch_override_and_exception_fixes() {
    let mut oracle = Vec::new();

    // J0210 (`sema/check.rs:14071`): Multi-edit primitive & boxed string-parse wrapping.
    for (name, ty, lit, parser) in [
        ("string_to_int_parse", "int", "\"42\"", "Integer.parseInt"),
        (
            "string_to_boxed_integer_parse",
            "Integer",
            "\"42\"",
            "Integer.parseInt",
        ),
        ("string_to_long_parse", "long", "\"42\"", "Long.parseLong"),
        (
            "string_to_double_parse",
            "double",
            "\"3.14\"",
            "Double.parseDouble",
        ),
        (
            "string_to_float_parse",
            "float",
            "\"3.14\"",
            "Float.parseFloat",
        ),
        (
            "string_to_short_parse",
            "short",
            "\"7\"",
            "Short.parseShort",
        ),
        ("string_to_byte_parse", "byte", "\"7\"", "Byte.parseByte"),
        (
            "string_to_boolean_parse",
            "boolean",
            "\"true\"",
            "Boolean.parseBoolean",
        ),
    ] {
        let src = format!("public class ParseCase {{\n    {ty} x = {lit};\n}}\n");
        run_roundtrip(
            &RoundtripCase::new(
                name,
                &[("ParseCase.java", &src)],
                "ParseCase.java",
                DiagnosticCode::INCOMPATIBLE_TYPES,
                parser,
            )
            .applicability(Applicability::MaybeIncorrect),
            &mut oracle,
        );
    }

    // J0210 (`sema/check.rs:14082`): Multi-edit `String.valueOf(...)` wrapping.
    run_roundtrip(
        &RoundtripCase::new(
            "int_to_string_value_of",
            &[(
                "ToStr.java",
                indoc! {"
                    public class ToStr {
                        String s = 42;
                    }
                "},
            )],
            "ToStr.java",
            DiagnosticCode::INCOMPATIBLE_TYPES,
            "String.valueOf",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0210 (`sema/check.rs:14098`): Explicit narrowing cast (simple + binary/ternary precedence).
    run_roundtrip(
        &RoundtripCase::new(
            "narrowing_cast_simple",
            &[(
                "Narrow.java",
                indoc! {"
                    public class Narrow {
                        int f(long v) {
                            return v;
                        }
                    }
                "},
            )],
            "Narrow.java",
            DiagnosticCode::INCOMPATIBLE_TYPES,
            "cast expression to `int`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "narrowing_cast_binary_expr_parens",
            &[(
                "NarrowBin.java",
                indoc! {"
                    public class NarrowBin {
                        int f(long a, long b) {
                            return a + b;
                        }
                    }
                "},
            )],
            "NarrowBin.java",
            DiagnosticCode::INCOMPATIBLE_TYPES,
            "cast expression to `int`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "narrowing_cast_ternary_expr_parens",
            &[(
                "NarrowTern.java",
                indoc! {"
                    public class NarrowTern {
                        int f(boolean c) {
                            return c ? 1L : 2L;
                        }
                    }
                "},
            )],
            "NarrowTern.java",
            DiagnosticCode::INCOMPATIBLE_TYPES,
            "cast expression to `int`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0210 (`sema/check.rs:14111`): Reference downcast (simple + ternary precedence).
    run_roundtrip(
        &RoundtripCase::new(
            "reference_downcast_simple",
            &[(
                "Downcast.java",
                indoc! {"
                    public class Downcast {
                        Integer f(Object o) {
                            return o;
                        }
                    }
                "},
            )],
            "Downcast.java",
            DiagnosticCode::INCOMPATIBLE_TYPES,
            "cast expression to `Integer`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "reference_downcast_ternary_parens",
            &[(
                "DowncastTern.java",
                indoc! {"
                    public class DowncastTern {
                        Integer f(boolean c, Object a, Object b) {
                            return c ? a : b;
                        }
                    }
                "},
            )],
            "DowncastTern.java",
            DiagnosticCode::INCOMPATIBLE_TYPES,
            "cast expression to `Integer`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0212 (`sema/enter.rs:8996`): Primitive generic argument -> boxed wrapper.
    run_roundtrip(
        &RoundtripCase::new(
            "primitive_type_arg_wrapper",
            &[(
                "PrimArg.java",
                indoc! {"
                    import java.util.List;
                    public class PrimArg {
                        List<int> nums;
                    }
                "},
            )],
            "PrimArg.java",
            DiagnosticCode::PRIMITIVE_TYPE_ARG,
            "Integer",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0212 (`sema/check.rs:7755`): Primitive explicit invocation type argument -> boxed wrapper.
    run_roundtrip(
        &RoundtripCase::new(
            "primitive_invocation_type_arg_wrapper",
            &[(
                "PrimInvArg.java",
                indoc! {"
                    import java.util.Collections;
                    import java.util.List;
                    public class PrimInvArg {
                        List<Long> f() {
                            return Collections.<long>emptyList();
                        }
                    }
                "},
            )],
            "PrimInvArg.java",
            DiagnosticCode::PRIMITIVE_TYPE_ARG,
            "Long",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0400 (`sema/check.rs:6495`, `-Xlint:cast`): Redundant cast removal + keyword-boundary safety.
    run_roundtrip(
        &RoundtripCase::new(
            "remove_redundant_cast",
            &[(
                "RedundantCast.java",
                indoc! {"
                    public class RedundantCast {
                        String f(String s) {
                            return (String) s;
                        }
                    }
                "},
            )],
            "RedundantCast.java",
            DiagnosticCode::WARNING,
            "remove redundant cast to `java.lang.String`",
        )
        .lints(&["cast"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_redundant_cast_adjacent_keyword",
            &[(
                "RedundantCastTight.java",
                indoc! {"
                    public class RedundantCastTight {
                        String f(String s) {
                            return(String)s;
                        }
                    }
                "},
            )],
            "RedundantCastTight.java",
            DiagnosticCode::WARNING,
            "remove redundant cast to `java.lang.String`",
        )
        .lints(&["cast"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0200 (`sema/check.rs:5402`): Non-exhaustive switch cases across arrow, classic expr, >6 enum
    // constants, nested sealed subtypes, and Java 21 named pattern variables.
    run_roundtrip(
        &RoundtripCase::new(
            "switch_missing_enum_arrow",
            &[(
                "SwArrow.java",
                indoc! {"
                    enum Color { RED, GREEN, BLUE }
                    public class SwArrow {
                        int f(Color c) {
                            return switch (c) {
                                case RED -> 1;
                            };
                        }
                    }
                "},
            )],
            "SwArrow.java",
            DiagnosticCode::HIERARCHY,
            "add the missing switch cases",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "switch_missing_enum_classic_expr",
            &[(
                "SwClassicExpr.java",
                indoc! {"
                    enum Color { RED, GREEN, BLUE }
                    public class SwClassicExpr {
                        int f(Color c) {
                            return switch (c) {
                                case RED:
                                    yield 1;
                            };
                        }
                    }
                "},
            )],
            "SwClassicExpr.java",
            DiagnosticCode::HIERARCHY,
            "add the missing switch cases",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "switch_missing_enum_over_six_constants",
            &[(
                "SwEight.java",
                indoc! {"
                    enum Octant { C1, C2, C3, C4, C5, C6, C7, C8 }
                    public class SwEight {
                        int f(Octant o) {
                            return switch (o) {
                                case C1 -> 1;
                            };
                        }
                    }
                "},
            )],
            "SwEight.java",
            DiagnosticCode::HIERARCHY,
            "add the missing switch cases",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "switch_missing_sealed_nested_subtypes",
            &[(
                "SwSealed.java",
                indoc! {"
                    sealed interface Shape {
                        record Circle(int r) implements Shape {}
                        record Rect(int w, int h) implements Shape {}
                    }
                    public class SwSealed {
                        int area(Shape s) {
                            return switch (s) {
                                case Shape.Circle c -> c.r() * c.r();
                            };
                        }
                    }
                "},
            )],
            "SwSealed.java",
            DiagnosticCode::HIERARCHY,
            "add the missing switch cases",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "switch_missing_sealed_java21_named_binding",
            &[(
                "SwSealed21.java",
                indoc! {"
                    sealed interface Node {
                        record Leaf(int v) implements Node {}
                        record Branch(Node l, Node r) implements Node {}
                    }
                    public class SwSealed21 {
                        int eval(Node n) {
                            return switch (n) {
                                case Node.Leaf leaf -> leaf.v();
                            };
                        }
                    }
                "},
            )],
            "SwSealed21.java",
            DiagnosticCode::HIERARCHY,
            "add the missing switch cases",
        )
        .release(SourceVersion::Java21)
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // J0230 (`sema/hierarchy_check.rs:2359`): Implement missing abstract method stub (simple +
    // generic method + `java.lang.reflect.Method` subpackage regression).
    run_roundtrip(
        &RoundtripCase::new(
            "implement_abstract_method",
            &[(
                "Impl.java",
                indoc! {"
                    interface Greeter { void greet(String name); }
                    public class Impl implements Greeter {
                    }
                "},
            )],
            "Impl.java",
            DiagnosticCode::UNIMPLEMENTED_ABSTRACT,
            "greet",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "implement_abstract_method_generic_and_subpackage",
            &[(
                "ImplGeneric.java",
                indoc! {"
                    import java.lang.reflect.Method;
                    interface Inspector {
                        <T extends Number> Method inspect(T value);
                    }
                    public class ImplGeneric implements Inspector {
                    }
                "},
            )],
            "ImplGeneric.java",
            DiagnosticCode::UNIMPLEMENTED_ABSTRACT,
            "inspect",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // J0231 (`sema/hierarchy_check.rs:1533`): Remove invalid `@Override`.
    run_roundtrip(
        &RoundtripCase::new(
            "remove_invalid_override",
            &[(
                "BadOverride.java",
                indoc! {"
                    public class BadOverride {
                        @Override
                        public void notInObject() {}
                    }
                "},
            )],
            "BadOverride.java",
            DiagnosticCode::INVALID_OVERRIDE,
            "@Override",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0321 (`sema/flow.rs:1809`): Remove unreachable statement.
    run_roundtrip(
        &RoundtripCase::new(
            "remove_unreachable",
            &[(
                "Dead.java",
                indoc! {"
                    public class Dead {
                        int f() {
                            return 1;
                            int dead = 2;
                        }
                    }
                "},
            )],
            "Dead.java",
            DiagnosticCode::UNREACHABLE_STATEMENT,
            "remove unreachable",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0330 (`sema/flow.rs:1654`): Add `throws` to method (fresh, existing throws, ctor + unimported).
    run_roundtrip(
        &RoundtripCase::new(
            "add_throws_clause_fresh",
            &[(
                "ThrowsFix.java",
                indoc! {"
                    import java.io.IOException;
                    public class ThrowsFix {
                        static void boom() throws IOException {}
                        void caller() {
                            boom();
                        }
                    }
                "},
            )],
            "ThrowsFix.java",
            DiagnosticCode::UNHANDLED_EXCEPTION,
            "throws",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "add_throws_clause_existing",
            &[(
                "ThrowsExisting.java",
                indoc! {"
                    import java.io.IOException;
                    import java.sql.SQLException;
                    public class ThrowsExisting {
                        static void boom() throws IOException {}
                        void caller() throws SQLException {
                            boom();
                        }
                    }
                "},
            )],
            "ThrowsExisting.java",
            DiagnosticCode::UNHANDLED_EXCEPTION,
            "add `throws IOException`",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "add_throws_clause_constructor_unimported",
            &[
                (
                    "Helper.java",
                    "import java.io.IOException;\npublic class Helper { static void boom() throws IOException {} }\n",
                ),
                (
                    "CtorThrows.java",
                    indoc! {"
                        public class CtorThrows {
                            CtorThrows() {
                                Helper.boom();
                            }
                        }
                    "},
                ),
            ],
            "CtorThrows.java",
            DiagnosticCode::UNHANDLED_EXCEPTION,
            "add `throws java.io.IOException`",
        )
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // J0330 (`sema/flow.rs:1677`): Multi-edit surround with `try`/`catch` (normal + `e` already in scope).
    run_roundtrip(
        &RoundtripCase::new(
            "surround_try_catch",
            &[(
                "TryCatchFix.java",
                indoc! {"
                    import java.io.IOException;
                    public class TryCatchFix {
                        static void boom() throws IOException {}
                        void caller() {
                            boom();
                        }
                    }
                "},
            )],
            "TryCatchFix.java",
            DiagnosticCode::UNHANDLED_EXCEPTION,
            "surround with `try`/`catch",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "surround_try_catch_avoids_e_collision",
            &[(
                "TryCatchShadow.java",
                indoc! {"
                    import java.io.IOException;
                    public class TryCatchShadow {
                        static void boom() throws IOException {}
                        void caller(int e) {
                            boom();
                            System.out.println(e);
                        }
                    }
                "},
            )],
            "TryCatchShadow.java",
            DiagnosticCode::UNHANDLED_EXCEPTION,
            "surround with `try`/`catch",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // J0331 (`sema/flow.rs:2390`): Remove already-caught duplicate `catch` clause.
    run_roundtrip(
        &RoundtripCase::new(
            "remove_already_caught_catch",
            &[(
                "AlreadyCaught.java",
                indoc! {"
                    import java.io.FileNotFoundException;
                    import java.io.IOException;
                    public class AlreadyCaught {
                        static void boom() throws IOException {}
                        void f() {
                            try {
                                boom();
                            } catch (IOException e) {
                            } catch (FileNotFoundException e) {
                            }
                        }
                    }
                "},
            )],
            "AlreadyCaught.java",
            DiagnosticCode::UNREACHABLE_CATCH,
            "remove redundant `catch` clause",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // J0331 (`sema/flow.rs:2430`): Remove never-thrown `catch` clause (with `finally` and sibling `catch`).
    run_roundtrip(
        &RoundtripCase::new(
            "remove_never_thrown_catch_finally",
            &[(
                "RedundantCatch.java",
                indoc! {"
                    import java.io.IOException;
                    public class RedundantCatch {
                        void f() {
                            try {
                                System.out.println(1);
                            } catch (IOException e) {
                            } finally {
                            }
                        }
                    }
                "},
            )],
            "RedundantCatch.java",
            DiagnosticCode::UNREACHABLE_CATCH,
            "remove unreachable `catch` clause",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_never_thrown_catch_sibling",
            &[(
                "RedundantCatchSibling.java",
                indoc! {"
                    import java.io.IOException;
                    public class RedundantCatchSibling {
                        void f() {
                            try {
                                System.out.println(1);
                            } catch (RuntimeException e) {
                            } catch (IOException e) {
                            }
                        }
                    }
                "},
            )],
            "RedundantCatchSibling.java",
            DiagnosticCode::UNREACHABLE_CATCH,
            "remove unreachable `catch` clause",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    flush_oracle(&oracle);
}

#[test]
fn roundtrip_lazy_generative_ide_and_inspection_fixes() {
    let mut oracle = Vec::new();

    // Lazy generative (`workspace.rs:941`): Create local variable.
    run_roundtrip(
        &RoundtripCase::new(
            "create_local_variable",
            &[(
                "GenLocal.java",
                indoc! {"
                    public class GenLocal {
                        void f() {
                            int x = missingVal;
                        }
                    }
                "},
            )],
            "GenLocal.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Create local variable `missingVal`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // Lazy generative (`workspace.rs:954`): Create field (instance, static, compact source file).
    run_roundtrip(
        &RoundtripCase::new(
            "create_field_instance",
            &[(
                "GenField.java",
                indoc! {"
                    public class GenField {
                        void f() {
                            int x = missingField;
                        }
                    }
                "},
            )],
            "GenField.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Create field `missingField`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "create_field_static",
            &[(
                "GenStaticField.java",
                indoc! {"
                    public class GenStaticField {
                        static void f() {
                            int x = missingStatic;
                        }
                    }
                "},
            )],
            "GenStaticField.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Create field `missingStatic`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "create_field_compact_source_file",
            &[(
                "CompactField.java",
                indoc! {"
                    void main() {
                        int x = missingTop;
                    }
                "},
            )],
            "CompactField.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Create field `missingTop`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // Lazy generative (`workspace.rs:967`): Add parameter (append, empty, ctor, before varargs).
    run_roundtrip(
        &RoundtripCase::new(
            "add_parameter_append",
            &[(
                "GenParam.java",
                indoc! {"
                    public class GenParam {
                        int f(int existing) {
                            return missingParam;
                        }
                    }
                "},
            )],
            "GenParam.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Add parameter",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "add_parameter_empty",
            &[(
                "GenParamEmpty.java",
                indoc! {"
                    public class GenParamEmpty {
                        int f() {
                            return missingParam;
                        }
                    }
                "},
            )],
            "GenParamEmpty.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Add parameter",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "add_parameter_constructor",
            &[(
                "GenParamCtor.java",
                indoc! {"
                    public class GenParamCtor {
                        int x;
                        GenParamCtor() {
                            x = initVal;
                        }
                    }
                "},
            )],
            "GenParamCtor.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Add parameter",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "add_parameter_before_varargs",
            &[(
                "GenParamVarargs.java",
                indoc! {"
                    public class GenParamVarargs {
                        int f(int... rest) {
                            int head = missingParam;
                            return head + rest.length;
                        }
                    }
                "},
            )],
            "GenParamVarargs.java",
            DiagnosticCode::UNRESOLVED_VARIABLE,
            "Add parameter",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // Lazy generative (`workspace.rs:1005`): Create method (void, non-void static, null arg, compact).
    run_roundtrip(
        &RoundtripCase::new(
            "create_method_void",
            &[(
                "GenMethod.java",
                indoc! {r#"
                    public class GenMethod {
                        void f() {
                            computeThing(42, "hi");
                        }
                    }
                "#},
            )],
            "GenMethod.java",
            DiagnosticCode::UNRESOLVED_METHOD,
            "Create method `computeThing",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "create_method_non_void_static",
            &[(
                "GenMethodRet.java",
                indoc! {"
                    public class GenMethodRet {
                        static int f() {
                            return loadValue();
                        }
                    }
                "},
            )],
            "GenMethodRet.java",
            DiagnosticCode::UNRESOLVED_METHOD,
            "Create method `loadValue()`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "create_method_null_arg_sanitized",
            &[(
                "GenMethodNull.java",
                indoc! {"
                    public class GenMethodNull {
                        void f() {
                            handle(null);
                        }
                    }
                "},
            )],
            "GenMethodNull.java",
            DiagnosticCode::UNRESOLVED_METHOD,
            "Create method `handle(Object arg0)`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "create_method_compact_source_file",
            &[(
                "CompactMethod.java",
                indoc! {"
                    void main() {
                        doWork(1);
                    }
                "},
            )],
            "CompactMethod.java",
            DiagnosticCode::UNRESOLVED_METHOD,
            "Create method `doWork(int arg0)`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // Lazy generative (`workspace.rs:1026`): Create class & Create annotation.
    run_roundtrip(
        &RoundtripCase::new(
            "create_class",
            &[(
                "GenClass.java",
                indoc! {"
                    public class GenClass {
                        BrandNewType item;
                    }
                "},
            )],
            "GenClass.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Create class `BrandNewType`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "create_annotation",
            &[(
                "GenAnno.java",
                indoc! {"
                    @BrandNewAnno
                    public class GenAnno {}
                "},
            )],
            "GenAnno.java",
            DiagnosticCode::UNRESOLVED_TYPE,
            "Create annotation `BrandNewAnno`",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // Lazy generative (`workspace.rs:1047`): Change method return type.
    run_roundtrip(
        &RoundtripCase::new(
            "change_return_type",
            &[(
                "GenRet.java",
                indoc! {r#"
                    public class GenRet {
                        int label() {
                            return "hello";
                        }
                    }
                "#},
            )],
            "GenRet.java",
            DiagnosticCode::INCOMPATIBLE_TYPES,
            "Change method return type to `String`",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // Lazy generative (`workspace.rs:1065`): Copy into effectively-final local variable
    // (method body, `for` loop body, multiple captures in one lambda, and Java 8 without `var`).
    run_roundtrip(
        &RoundtripCase::new(
            "copy_effectively_final_method",
            &[(
                "GenEffFinal.java",
                indoc! {"
                    public class GenEffFinal {
                        void f() {
                            int count = 1;
                            count++;
                            Runnable r = () -> System.out.println(count);
                        }
                    }
                "},
            )],
            "GenEffFinal.java",
            DiagnosticCode::NOT_EFFECTIVELY_FINAL,
            "Copy `count` into effectively-final variable",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "copy_effectively_final_for_loop",
            &[(
                "GenEffFor.java",
                indoc! {"
                    public class GenEffFor {
                        void f() {
                            for (int i = 0; i < 3; i++) {
                                Runnable r = () -> System.out.println(i);
                            }
                        }
                    }
                "},
            )],
            "GenEffFor.java",
            DiagnosticCode::NOT_EFFECTIVELY_FINAL,
            "Copy `i` into effectively-final variable",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "copy_effectively_final_multi_capture",
            &[(
                "GenEffMulti.java",
                indoc! {"
                    public class GenEffMulti {
                        void f() {
                            int count = 1;
                            count++;
                            Runnable r = () -> System.out.println(count + count);
                        }
                    }
                "},
            )],
            "GenEffMulti.java",
            DiagnosticCode::NOT_EFFECTIVELY_FINAL,
            "Copy `count` into effectively-final variable",
        )
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "copy_effectively_final_java8",
            &[(
                "GenEffJava8.java",
                indoc! {"
                    public class GenEffJava8 {
                        void f() {
                            int count = 1;
                            count++;
                            Runnable r = () -> System.out.println(count);
                        }
                    }
                "},
            )],
            "GenEffJava8.java",
            DiagnosticCode::NOT_EFFECTIVELY_FINAL,
            "Copy `count` into effectively-final variable",
        )
        .release(SourceVersion::Java8)
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // Inspection J0410 (`inspections.rs:165, 189`): Unused, duplicate single, redundant java.lang,
    // unused static, duplicate wildcard, and duplicate module imports.
    run_roundtrip(
        &RoundtripCase::new(
            "remove_unused_import",
            &[(
                "UnusedImp.java",
                indoc! {"
                    import java.util.List;
                    public class UnusedImp {
                        int x = 1;
                    }
                "},
            )],
            "UnusedImp.java",
            DiagnosticCode::UNUSED_IMPORT,
            "remove unused import",
        )
        .lints(&["unused"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_duplicate_single_import",
            &[(
                "DupSingleImp.java",
                indoc! {"
                    import java.util.List;
                    import java.util.List;
                    public class DupSingleImp {
                        List<String> xs;
                    }
                "},
            )],
            "DupSingleImp.java",
            DiagnosticCode::UNUSED_IMPORT,
            "remove unused import `java.util.List`",
        )
        .lints(&["unused"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_redundant_java_lang_import",
            &[(
                "LangImp.java",
                indoc! {"
                    import java.lang.String;
                    public class LangImp {
                        String s;
                    }
                "},
            )],
            "LangImp.java",
            DiagnosticCode::UNUSED_IMPORT,
            "remove unused import `java.lang.String`",
        )
        .lints(&["unused"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_unused_static_import",
            &[(
                "UnusedStaticImp.java",
                indoc! {"
                    import static java.lang.Math.min;
                    public class UnusedStaticImp {
                        int x = 1;
                    }
                "},
            )],
            "UnusedStaticImp.java",
            DiagnosticCode::UNUSED_IMPORT,
            "remove unused import `java.lang.Math.min`",
        )
        .lints(&["unused"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_duplicate_wildcard_import",
            &[(
                "DupWildImp.java",
                indoc! {"
                    import java.util.*;
                    import java.util.*;
                    public class DupWildImp {
                        List<String> xs;
                    }
                "},
            )],
            "DupWildImp.java",
            DiagnosticCode::UNUSED_IMPORT,
            "remove duplicate import `java.util`",
        )
        .lints(&["unused"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_duplicate_module_import",
            &[(
                "DupModImp.java",
                indoc! {"
                    import module java.base;
                    import module java.base;
                    public class DupModImp {
                        List<String> xs;
                    }
                "},
            )],
            "DupModImp.java",
            DiagnosticCode::UNUSED_IMPORT,
            "remove duplicate import `java.base`",
        )
        .lints(&["unused"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // Inspection J0412 (`inspections.rs:338, 376`): Remove unused private field & private method.
    run_roundtrip(
        &RoundtripCase::new(
            "remove_unused_private_field",
            &[(
                "UnusedPrivField.java",
                indoc! {"
                    public class UnusedPrivField {
                        private int dead = 7;
                        public int live = 1;
                    }
                "},
            )],
            "UnusedPrivField.java",
            DiagnosticCode::UNUSED_PRIVATE_MEMBER,
            "remove unused private field `dead`",
        )
        .lints(&["unused"])
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "remove_unused_private_method",
            &[(
                "UnusedPrivMethod.java",
                indoc! {"
                    public class UnusedPrivMethod {
                        private void deadHelper() {}
                        public int live() { return 1; }
                    }
                "},
            )],
            "UnusedPrivMethod.java",
            DiagnosticCode::UNUSED_PRIVATE_MEMBER,
            "remove unused private method `deadHelper`",
        )
        .lints(&["unused"])
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // Inspection J0411 (`inspections.rs:1494`): Remove unused local variable.
    run_roundtrip(
        &RoundtripCase::new(
            "remove_unused_local",
            &[(
                "UnusedLoc.java",
                indoc! {"
                    public class UnusedLoc {
                        void f() {
                            int dead = 42;
                        }
                    }
                "},
            )],
            "UnusedLoc.java",
            DiagnosticCode::UNUSED_LOCAL,
            "remove unused",
        )
        .lints(&["unused"])
        .applicability(Applicability::MachineApplicable),
        &mut oracle,
    );

    // Inspection J0420 (`inspections.rs:1263`): Wrap nullable / always-null dereference with
    // `java.util.Objects.requireNonNull(...)` across method, field, and array dereferences.
    run_roundtrip(
        &RoundtripCase::new(
            "null_require_non_null_method",
            &[(
                "NullFix.java",
                indoc! {"
                    @interface Nullable {}
                    public class NullFix {
                        int f(@Nullable String s) {
                            return s.length();
                        }
                    }
                "},
            )],
            "NullFix.java",
            DiagnosticCode::NULL_DEREFERENCE,
            "Objects.requireNonNull",
        )
        .lints(&["null"])
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "null_require_non_null_field",
            &[(
                "NullFieldFix.java",
                indoc! {"
                    @interface Nullable {}
                    class Box { int x; }
                    public class NullFieldFix {
                        int f(@Nullable Box b) {
                            return b.x;
                        }
                    }
                "},
            )],
            "NullFieldFix.java",
            DiagnosticCode::NULL_DEREFERENCE,
            "Objects.requireNonNull",
        )
        .lints(&["null"])
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "null_require_non_null_array",
            &[(
                "NullArrFix.java",
                indoc! {"
                    @interface Nullable {}
                    public class NullArrFix {
                        int f(@Nullable int[] a) {
                            return a[0];
                        }
                    }
                "},
            )],
            "NullArrFix.java",
            DiagnosticCode::NULL_DEREFERENCE,
            "Objects.requireNonNull",
        )
        .lints(&["null"])
        .applicability(Applicability::MaybeIncorrect),
        &mut oracle,
    );

    // Inspection J0422 (`inspections.rs:1333`): Replace redundant null check with `true` / `false`.
    // Replacing `s != null` with `true` intentionally exposes J0421 (`CONSTANT_CONDITION`), so
    // `allow_new_warnings()` is explicit while still verifying clean compilation + bytecode verify.
    run_roundtrip(
        &RoundtripCase::new(
            "redundant_null_check_true",
            &[(
                "RedundantNullTrue.java",
                indoc! {r#"
                    public class RedundantNullTrue {
                        int f() {
                            String s = "hi";
                            if (s != null) {
                                return s.length();
                            }
                            return 0;
                        }
                    }
                "#},
            )],
            "RedundantNullTrue.java",
            DiagnosticCode::REDUNDANT_NULL_CHECK,
            "replace redundant null check with `true`",
        )
        .lints(&["constant-condition"])
        .applicability(Applicability::MaybeIncorrect)
        .allow_new_warnings(),
        &mut oracle,
    );
    run_roundtrip(
        &RoundtripCase::new(
            "redundant_null_check_false",
            &[(
                "RedundantNullFalse.java",
                indoc! {r#"
                    public class RedundantNullFalse {
                        int f() {
                            String s = "hi";
                            if (s == null) {
                                return 0;
                            }
                            return s.length();
                        }
                    }
                "#},
            )],
            "RedundantNullFalse.java",
            DiagnosticCode::REDUNDANT_NULL_CHECK,
            "replace redundant null check with `false`",
        )
        .lints(&["constant-condition"])
        .applicability(Applicability::MaybeIncorrect)
        .allow_new_warnings(),
        &mut oracle,
    );

    flush_oracle(&oracle);
}

#[test]
fn negative_safety_guards_do_not_emit_compile_breaking_fixes() {
    // 1. Write-only local (`int x = 1; x = 2;`) still warns J0411, but must NOT offer deletion.
    assert_no_action_with_title(
        "write_only_local_no_delete",
        &[(
            "WriteOnly.java",
            indoc! {"
                public class WriteOnly {
                    void f() {
                        int x = 1;
                        x = 2;
                    }
                }
            "},
        )],
        "WriteOnly.java",
        &["unused"],
        SourceVersion::Java25,
        None,
        "remove unused local variable",
    );

    // 2. Private method used via method reference (`this::helper`) must NOT trigger J0412.
    assert_no_action_with_title(
        "method_ref_private_method_is_used",
        &[(
            "PrivMethodRef.java",
            indoc! {"
                public class PrivMethodRef {
                    private void helper() {}
                    Runnable make() {
                        return this::helper;
                    }
                }
            "},
        )],
        "PrivMethodRef.java",
        &["unused"],
        SourceVersion::Java25,
        None,
        "remove unused private method",
    );

    // 3. `package-info.java` annotation import must NOT be flagged as unused.
    assert_no_action_with_title(
        "package_info_import_is_used",
        &[
            (
                "ann/PkgAnn.java",
                "package ann;\npublic @interface PkgAnn {}\n",
            ),
            (
                "demo/package-info.java",
                "@PkgAnn\npackage demo;\nimport ann.PkgAnn;\n",
            ),
        ],
        "demo/package-info.java",
        &["unused"],
        SourceVersion::Java25,
        None,
        "remove unused import",
    );

    // 4. `@Override public void run()` must NOT suggest `add throws IOException`, while `try`/`catch`
    //    is still offered and compiles cleanly.
    let override_src = indoc! {"
        import java.io.IOException;
        public class OverrideRun implements Runnable {
            static void boom() throws IOException {}
            @Override
            public void run() {
                boom();
            }
        }
    "};
    assert_no_action_with_title(
        "override_method_no_add_throws",
        &[("OverrideRun.java", override_src)],
        "OverrideRun.java",
        &[],
        SourceVersion::Java25,
        None,
        "add `throws IOException`",
    );
    let mut oracle = Vec::new();
    run_roundtrip(
        &RoundtripCase::new(
            "override_method_try_catch_still_works",
            &[("OverrideRun.java", override_src)],
            "OverrideRun.java",
            DiagnosticCode::UNHANDLED_EXCEPTION,
            "surround with `try`/`catch",
        )
        .applicability(Applicability::HasPlaceholders),
        &mut oracle,
    );

    // 5. Expression-body lambda must NOT wrap the outer statement in `try`/`catch`.
    assert_no_action_with_title(
        "expr_lambda_no_outer_try_catch",
        &[(
            "ExprLam.java",
            indoc! {"
                import java.io.IOException;
                public class ExprLam {
                    static void boom() throws IOException {}
                    void f() {
                        Runnable r = () -> boom();
                    }
                }
            "},
        )],
        "ExprLam.java",
        &[],
        SourceVersion::Java25,
        None,
        "surround with `try`/`catch",
    );

    // 6. Local variable declaration throwing checked exception must NOT wrap just the declaration.
    assert_no_action_with_title(
        "local_var_no_try_catch_wrap",
        &[(
            "LocalThrows.java",
            indoc! {"
                import java.io.IOException;
                public class LocalThrows {
                    static int read() throws IOException { return 1; }
                    int f() {
                        int n = read();
                        return n;
                    }
                }
            "},
        )],
        "LocalThrows.java",
        &[],
        SourceVersion::Java25,
        None,
        "surround with `try`/`catch",
    );

    // 7. Explicit `super()` constructor call must NOT wrap `super()` in `try`/`catch`.
    assert_no_action_with_title(
        "explicit_super_no_try_catch_wrap",
        &[(
            "SuperThrows.java",
            indoc! {"
                import java.io.IOException;
                class Base { Base() throws IOException {} }
                public class SuperThrows extends Base {
                    SuperThrows() {
                        super();
                    }
                }
            "},
        )],
        "SuperThrows.java",
        &[],
        SourceVersion::Java25,
        None,
        "surround with `try`/`catch",
    );

    // 8. Statement-position `val();` must NOT offer `remove ()` (would become invalid `val;`).
    assert_no_action_with_title(
        "stmt_pos_var_call_no_remove_parens",
        &[(
            "StmtVarCall.java",
            indoc! {"
                public class StmtVarCall {
                    void f() {
                        int val = 1;
                        val();
                    }
                }
            "},
        )],
        "StmtVarCall.java",
        &[],
        SourceVersion::Java25,
        None,
        "remove `()`",
    );

    // 9. Method requiring arguments (`s.charAt`) must NOT offer `add ()`.
    assert_no_action_with_title(
        "method_with_required_params_no_add_parens",
        &[(
            "NeedsArgs.java",
            indoc! {"
                public class NeedsArgs {
                    int f(String s) {
                        return s.charAt;
                    }
                }
            "},
        )],
        "NeedsArgs.java",
        &[],
        SourceVersion::Java25,
        None,
        "add `()`",
    );

    // 10. Static context typo must NOT suggest renaming to an instance field/method.
    assert_no_action_with_title(
        "static_context_no_instance_field_rename",
        &[(
            "StaticCtx.java",
            indoc! {"
                public class StaticCtx {
                    int instanceCount = 1;
                    static int f() {
                        return instanceCont;
                    }
                }
            "},
        )],
        "StaticCtx.java",
        &[],
        SourceVersion::Java25,
        None,
        "rename to `instanceCount`",
    );

    // 11. Redundant null check in `while` loop or side-effecting assignment must NOT replace with `true`/`false`.
    assert_no_action_with_title(
        "while_loop_redundant_null_no_const_replace",
        &[(
            "WhileNull.java",
            indoc! {r#"
                public class WhileNull {
                    void f() {
                        String s = "hi";
                        while (s == null) {
                            System.out.println(s);
                        }
                    }
                }
            "#},
        )],
        "WhileNull.java",
        &["constant-condition"],
        SourceVersion::Java25,
        None,
        "replace redundant null check",
    );
    assert_no_action_with_title(
        "side_effect_redundant_null_no_const_replace",
        &[(
            "AssignNull.java",
            indoc! {r#"
                public class AssignNull {
                    int f() {
                        String s;
                        if ((s = "hi") != null) {
                            return s.length();
                        }
                        return 0;
                    }
                }
            "#},
        )],
        "AssignNull.java",
        &["constant-condition"],
        SourceVersion::Java25,
        None,
        "replace redundant null check",
    );

    // 12. `throw null;` must NOT offer `Objects.requireNonNull(null)` (infers `Object`, not `Throwable`).
    assert_no_action_with_title(
        "throw_null_no_require_non_null",
        &[(
            "ThrowNull.java",
            indoc! {"
                public class ThrowNull {
                    void f() {
                        throw null;
                    }
                }
            "},
        )],
        "ThrowNull.java",
        &["null"],
        SourceVersion::Java25,
        None,
        "Objects.requireNonNull",
    );

    // 13. `Create field` must NOT be offered in an `interface` or non-static `record` method.
    assert_no_action_with_title(
        "interface_no_create_field",
        &[(
            "IfaceNoField.java",
            indoc! {"
                public interface IfaceNoField {
                    default int f() {
                        return missingField;
                    }
                }
            "},
        )],
        "IfaceNoField.java",
        &[],
        SourceVersion::Java25,
        None,
        "Create field",
    );
    assert_no_action_with_title(
        "record_instance_method_no_create_field",
        &[(
            "RecNoField.java",
            indoc! {"
                public record RecNoField(int a) {
                    int f() {
                        return missingField;
                    }
                }
            "},
        )],
        "RecNoField.java",
        &[],
        SourceVersion::Java25,
        None,
        "Create field",
    );

    // 14. `Create class` must NOT be offered in a compact source file.
    assert_no_action_with_title(
        "compact_source_no_create_class",
        &[(
            "CompactNoClass.java",
            indoc! {"
                void main() {
                    BrandNewType x = null;
                }
            "},
        )],
        "CompactNoClass.java",
        &[],
        SourceVersion::Java25,
        None,
        "Create class",
    );

    // 15. `Change method return type` must NOT misfire on a `return` inside a returned lambda.
    assert_no_action_with_title(
        "nested_lambda_return_no_change_outer_return_type",
        &[(
            "LambdaRet.java",
            indoc! {r#"
                import java.util.function.IntSupplier;
                public class LambdaRet {
                    IntSupplier outer() {
                        return () -> {
                            return "hello";
                        };
                    }
                }
            "#},
        )],
        "LambdaRet.java",
        &[],
        SourceVersion::Java25,
        None,
        "Change method return type",
    );

    // 16. `Create local variable` must NOT insert before `super(...)` on Java 21 (pre-JEP 513).
    assert_no_action_with_title(
        "pre_jep513_super_no_create_local",
        &[(
            "Pre513.java",
            indoc! {"
                class Base { Base(int x) {} }
                public class Pre513 extends Base {
                    Pre513() {
                        super(missingArg);
                    }
                }
            "},
        )],
        "Pre513.java",
        &[],
        SourceVersion::Java21,
        Some(SourceVersion::Java21),
        "Create local variable",
    );

    flush_oracle(&oracle);
}

#[test]
fn roundtrip_multi_fix_machine_applicable_convergence() {
    let sources = [(
        "MultiFix.java",
        indoc! {"
            import java.util.Set;
            import java.util.List;

            public class MultiFix {
                public public List<int> nums;

                @Override
                public String clean(String s) {
                    int unused = 99;
                    return (String) s
                }
            }
        "},
    )];
    let Some((mut ws, mut current_map)) =
        make_ws_with_version(&sources, &["unused", "cast"], SourceVersion::Java25, None)
    else {
        return;
    };

    // Iteratively apply `MachineApplicable` fixes until none remain, verifying convergence in
    // bounded rounds with zero errors, zero warnings, verified bytecode, and `javac` acceptance.
    let mut applied_titles = Vec::new();
    for round in 0..12 {
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(Path::new("MultiFix.java"))
            .expect("MultiFix.java");
        let Some(action) = all_actions(&analysis, fid)
            .into_iter()
            .find(|a| a.applicability == Applicability::MachineApplicable)
        else {
            break;
        };
        applied_titles.push(action.title.clone());
        current_map = apply_code_action_edits(&analysis, &current_map, &action.edits);
        for (path, text) in &current_map {
            ws.set_file(path.clone(), text.as_str());
        }
        assert!(
            round < 11,
            "MachineApplicable fixes did not converge after 12 rounds: {applied_titles:?}\n{current_map:#?}"
        );
    }
    assert!(
        applied_titles.len() >= 6,
        "expected >= 6 MachineApplicable fixes applied, got {applied_titles:?}"
    );

    let final_analysis = ws.analysis();
    assert!(
        final_analysis.all_diagnostics().is_empty(),
        "expected 0 errors and 0 warnings after MachineApplicable convergence (applied={applied_titles:?}):\n{:#?}\n--- SOURCE ---\n{current_map:#?}",
        final_analysis.all_diagnostics()
    );

    let jdk_home = openjdk_25_home().expect("jdk");
    let cp = shared_classpath().expect("cp");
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
    let units: Vec<SourceUnit> = current_map
        .iter()
        .map(|(p, s)| SourceUnit::new(p.to_string_lossy().as_ref(), s.as_str()))
        .collect();
    let output = compiler.compile_sources(&units).unwrap_or_else(|e| {
        panic!("converged MultiFix.java failed compilation:\n{current_map:#?}\n{e}")
    });
    assert!(!output.classes.is_empty());
    for (name, bytes) in &output.classes {
        ClassFile::from_bytes(bytes.as_slice())
            .and_then(|cf| cf.verify())
            .unwrap_or_else(|e| panic!("ClassFile::verify failed on {name}: {e}"));
    }

    run_javac_oracle_batch(
        jdk_home,
        &[JavacOracleCase {
            id: "multi_fix_convergence".to_string(),
            flags: Vec::new(),
            files: current_map
                .iter()
                .map(|(p, s)| (p.to_string_lossy().replace('\\', "/"), s.clone()))
                .collect(),
            expect_accept: true,
        }],
    );
}

#[test]
fn code_actions_resolve_enclosing_contexts_across_blocks_and_nested_bodies() {
    let src = indoc! {"
        import java.util.List;

        public class CtxDemo {
            int f;
            int[] arr = new int[2];

            static {
                int a = missingStatic;
            }

            enum E {
                ONE;
                int m() { return missingEnum; }
            }

            record R(int v) {
                int m() { return missingRec; }
            }

            interface I {
                default int m() { return missingIface; }
            }

            @interface A {
                int v() default 0;
            }

            int blocks(boolean b, List<String> xs, int k) {
                if (b) {
                    int x = missingIf;
                } else if (!b) {
                    int x = missingElseIf;
                } else {
                    int x = missingElse;
                }
                while (b) {
                    int x = missingWhile;
                    break;
                }
                do {
                    int x = missingDo;
                } while (false);
                for (int i = 0; i < 1; i++) {
                    int x = missingFor;
                }
                for (String s : xs) {
                    int x = missingForEach;
                }
                try {
                    int x = missingTry;
                } catch (RuntimeException e) {
                    int x = missingCatch;
                } finally {
                    int x = missingFinally;
                }
                synchronized (this) {
                    int x = missingSync;
                }
                switch (k) {
                    case 1 -> {
                        int x = missingSwBlock;
                    }
                    default -> {
                        int x = missingSwDef;
                    }
                }
                switch (k) {
                    case 1:
                        int x = missingSwStmt;
                        break;
                    default:
                        break;
                }
                lbl: {
                    int x = missingLbl;
                }
                return 0;
            }

            Object returnAnon() {
                return new Object() {
                    int m() { return missingAnon; }
                };
            }

            int returnNestedExprs(CtxDemo other, int x) {
                if (x == 1) { return (int) (missingCast); }
                if (x == 2) { return other.helper(missingArg); }
                if (x == 3) { return new CtxDemo().helper(missingNew); }
                if (x == 4) { return (this.f = missingAssign); }
                if (x == 5) { return other.arr[missingIdx]; }
                if (x == 6) { return (x == 0) ? missingThen : other.f; }
                return (x + missingBin);
            }

            int helper(int v) { return v; }
        }
    "};
    let compact = indoc! {"
        void main() {
            int x = missingCompact;
        }
    "};
    let Some((ws, _)) = make_ws_with_version(
        &[("CtxDemo.java", src), ("CompactCtx.java", compact)],
        &[],
        SourceVersion::Java25,
        None,
    ) else {
        return;
    };
    let analysis = ws.analysis();
    let fid = analysis.file_id(Path::new("CtxDemo.java")).expect("fid");
    let actions = all_actions(&analysis, fid);
    assert!(
        !actions.is_empty(),
        "expected code actions across nested block and member contexts"
    );
    let compact_fid = analysis
        .file_id(Path::new("CompactCtx.java"))
        .expect("compact fid");
    assert!(
        !all_actions(&analysis, compact_fid).is_empty(),
        "expected code actions in compact source file"
    );
}
