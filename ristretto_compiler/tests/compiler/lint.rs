//! Warning categories, suppression and promotion to errors.
use crate::harness::shared_classpath;
use ristretto_compiler::{Compiler, CompilerOptions, LintOptions, SourceUnit};

#[test]
fn raw_calls_warning_policy_and_suppression() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    for bits in 0..8 {
        let enabled = bits & 1 != 0;
        let promote = bits & 2 != 0;
        let suppress = bits & 4 != 0;
        let annotation = if suppress {
            r#"@SuppressWarnings("unchecked")"#
        } else {
            ""
        };
        let c = Compiler::with_classpath(
            CompilerOptions {
                lint: LintOptions {
                    enabled: if enabled {
                        vec!["unchecked".to_owned()]
                    } else {
                        vec![]
                    },
                    ..LintOptions::default()
                },
                warnings_as_errors: promote,
                ..CompilerOptions::default()
            },
            cp.clone(),
        );
        let src = format!("class Store {{ {annotation} void add(java.util.Set s){{s.add(3);}} }}");
        let result = c.compile_sources(&[SourceUnit::new("Store.java", src)]);
        let message =
            "[unchecked] unchecked call to add(E) as a member of the raw type java.util.Set";
        if enabled && promote && !suppress {
            super::messages::assert_message(result, message);
        } else {
            let out = result.expect("warning policy");
            assert_eq!(
                out.diagnostics.len(),
                usize::from(enabled && !suppress),
                "bits {bits}"
            );
            if let Some(warning) = out.diagnostics.first() {
                assert_eq!(
                    warning.message,
                    "unchecked call to add(E) as a member of the raw type java.util.Set"
                );
            }
        }
    }
}

#[test]
fn lint_categories_have_independent_triggers() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    for (category, message, template, clean, warning) in [
        (
            "serial",
            "serializable class Ledger has no definition of serialVersionUID",
            "class Ledger implements java.io.Serializable { # }",
            "private static final long serialVersionUID=3L;",
            "",
        ),
        (
            "cast",
            "redundant cast to int",
            "class Ledger {int f(int i){return #;}}",
            "i",
            "(int)i",
        ),
        (
            "divzero",
            "division by zero",
            "class Ledger {int f(int i){return i/#;}}",
            "1",
            "0",
        ),
        (
            "rawtypes",
            "found raw type: java.util.List",
            "class Ledger { java.util.List# entries; }",
            "<String>",
            "",
        ),
        (
            "deprecation",
            "size in Old has been deprecated",
            "class Old {@Deprecated static int size(){return 0;}} class Ledger {int n=#;}",
            "1",
            "Old.size()",
        ),
        (
            "fallthrough",
            "possible fall-through into case",
            "class Ledger {void f(int n){switch(n){case 2:n++; # case 3:n--;}}}",
            "break;",
            "",
        ),
        (
            "unchecked",
            "unchecked cast: java.lang.Object cannot be safely cast to java.util.List<java.lang.String>",
            "class Ledger {void f(Object o){java.util.List<?> l=(java.util.List<#>)o;}}",
            "?",
            "String",
        ),
    ] {
        for (replacement, warn) in [(clean, false), (warning, true)] {
            let compiler = Compiler::with_classpath(
                CompilerOptions {
                    lint: LintOptions {
                        enabled: vec![category.to_string()],
                        ..LintOptions::default()
                    },
                    ..CompilerOptions::default()
                },
                cp.clone(),
            );
            let unit = SourceUnit::new("Ledger.java", template.replace('#', replacement));
            let out = compiler.compile_sources(&[unit]).expect(category);
            assert_eq!(out.diagnostics.len(), usize::from(warn), "{category}");
            if warn {
                assert_eq!(out.diagnostics[0].message, message, "{category}");
            }
        }
    }
}
