//! Incremental snapshots, navigation and incomplete edits.
use crate::harness::shared_classpath;
use ristretto_compiler::{CompilerOptions, Workspace};
use std::path::Path;

#[test]
fn changing_a_dependency_invalidates_clients_and_preserves_snapshots() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    let contract = Path::new("Contract.java");
    let consumer = Path::new("Reader.java");
    ws.set_file(
        consumer,
        "class Reader { long get(Contract c){return c.value();}}",
    );
    ws.set_file(contract, "interface Contract { int value(); }");
    let original = ws.analysis();
    let reader = original.file_id(consumer).expect("client");
    assert!(
        original.all_diagnostics().is_empty(),
        "original client must remain valid"
    );
    ws.set_file(contract, "interface Contract { String value(); }");
    let incompatible = ws.analysis();
    let mismatch = "incompatible types: java.lang.String cannot be converted to long";
    assert_eq!(incompatible.diagnostics(reader)[0].message, mismatch);
    assert!(ws.remove_file(contract));
    assert_eq!(
        ws.analysis().diagnostics(reader)[0].message,
        "cannot find symbol"
    );
    ws.set_file(contract, "interface Contract { long value(); }");
    let repaired = ws.analysis();
    assert!(
        repaired.all_diagnostics().is_empty(),
        "replacement contract must restore validity"
    );
    assert!(
        original.all_diagnostics().is_empty(),
        "original client must remain valid"
    );
    assert_eq!(incompatible.diagnostics(reader)[0].message, mismatch);
}

#[test]
fn member_completion_and_selection_across_files() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    let path = Path::new("Cursor.java");
    let part = Path::new("Node.java");
    ws.set_file(
        part,
        "class Node { static int total; int size; int weight(){return size;} }",
    );
    for (selection, is_static) in [
        ("Node.total", true),
        ("n.size", false),
        ("n.weight()", false),
    ] {
        let text = format!("class Cursor {{ int read(Node n) {{ /* π */ return {selection}; }} }}");
        let cursor = u32::try_from(text.find('.').expect("dot") + 1).expect("offset");
        ws.set_file(path, text);
        let snap = ws.analysis();
        let id = snap.file_id(path).expect("client");
        assert!(snap.all_diagnostics().is_empty(), "{selection}");
        let items = snap.completions_at(id, cursor);
        for member in ["size", "weight", "total"] {
            assert_eq!(
                items.iter().any(|i| i.label == member),
                !is_static || member == "total",
                "{selection}: {items:?}"
            );
        }
        let span = snap
            .definition_at(id, cursor + 1)
            .expect("source definition");
        assert_eq!(Some(span.file), snap.file_id(part));
    }
}

#[test]
fn recover_from_interrupted_edits_at_token_boundaries() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    let path = Path::new("Edit.java");
    // One primary diagnostic per interruption, in token order.
    let expr_exp = "expression expected";
    let ty_exp = "type expected";
    let semi = "';' expected";
    let open = "'(' expected";
    let close = "')' expected";
    let end = "'}' expected";
    let missing_cases = "the switch expression does not cover all possible input values";
    let mut failures = Vec::new();
    for (expr, messages) in [
        (
            "new int [ 2 ] [ 5 ]",
            &[
                expr_exp,
                ty_exp,
                open,
                expr_exp,
                "']' expected",
                semi,
                expr_exp,
                "']' expected",
                end,
            ][..],
        ),
        (
            "new java.util.ArrayList < String > ( )",
            &[
                expr_exp,
                ty_exp,
                open,
                "'>' expected",
                "'>' expected",
                open,
                "argument expected",
                end,
            ],
        ),
        (
            "switch ( 3 ) { default -> 42 ; }",
            &[
                expr_exp,
                open,
                expr_exp,
                missing_cases,
                missing_cases,
                missing_cases,
                "switch expression completes without providing a value",
                expr_exp,
                semi,
                end,
                end,
            ],
        ),
        (
            "new Object ( ) { int field = 3 ; }",
            &[
                expr_exp,
                ty_exp,
                open,
                "argument expected",
                semi,
                end,
                "identifier expected",
                semi,
                expr_exp,
                semi,
                end,
                end,
            ],
        ),
        (
            "String . valueOf ( 1 + 2 )",
            &[
                expr_exp,
                "type name cannot be used as a value",
                "identifier expected",
                "cannot find symbol",
                "no suitable method found for valueOf()",
                close,
                expr_exp,
                close,
                end,
            ],
        ),
        (
            r#"new String [ ] { "a" , "b" }"#,
            &[
                expr_exp,
                ty_exp,
                open,
                expr_exp,
                "array dimension missing",
                end,
                end,
                end,
                end,
                end,
            ],
        ),
    ] {
        let prefix = "class Edit { Object v =";
        let complete = format!("{prefix} {expr}; }}");
        let offsets: Vec<_> = complete
            .match_indices(' ')
            .map(|(offset, _)| offset)
            .filter(|i| *i >= prefix.len())
            .collect();
        assert_eq!(offsets.len(), messages.len(), "{expr}");
        let mut actual = Vec::with_capacity(offsets.len());
        for offset in offsets {
            let partial = complete
                .get(..offset)
                .expect("space at a character boundary");
            ws.set_file(path, partial);
            let snap = ws.analysis();
            let file = snap.file_id(path).expect("partial file");
            let errors = snap.diagnostics(file);
            actual.push(errors.first().map(|d| d.message.clone()));
            let cursor = u32::try_from(offset).expect("length");
            assert!(
                !snap.completions_at(file, cursor).is_empty(),
                "no completions at {offset} in {expr}"
            );
            assert!(
                snap.semantic_tokens(file)
                    .iter()
                    .all(|token| token.range.end <= cursor)
            );
        }
        let expected_vec: Vec<Option<String>> =
            messages.iter().map(|s| Some((*s).to_string())).collect();
        if actual != expected_vec {
            failures.push(format!(
                "{expr}:\n  actual:   {actual:?}\n  expected: {expected_vec:?}"
            ));
        }
        ws.set_file(path, complete);
        assert!(ws.analysis().all_diagnostics().is_empty(), "{expr}");
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
