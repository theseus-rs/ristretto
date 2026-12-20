//! LSP quick-fix round-trip tests verifying UTF-16 & UTF-8 `WorkspaceEdit` application
//! (including emoji / CJK surrogate pairs and CRLF line endings), cross-file `module-info.java`
//! `requires` & `exports` fixes, IDE inspection quick fixes + config toggle, `source.organizeImports`
//! idempotency, completion auto-import edits, and full compilation + `ClassFile::verify()` on every
//! patched workspace.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "integration tests assert LSP quick-fix round-trips and bytecode verification"
)]

use lsp_types::{CodeActionKind, Position, Range, TextEdit, WorkspaceEdit};
use ristretto_classfile::ClassFile;
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion,
};
use ristretto_lsp::{
    IncomingMessage, LspConfig, LspServer, OutgoingMessage, PositionEncoding, RequestId,
    RpcResponse,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

fn jdk_25_home() -> Option<&'static PathBuf> {
    static JDK: OnceLock<Option<PathBuf>> = OnceLock::new();
    JDK.get_or_init(|| {
        ristretto_test_util::jdk::require_openjdk_25_home(&["javac"], &["lib/modules"])
    })
    .as_ref()
}

fn shared_cp() -> Option<Arc<ClassPathIndex>> {
    static CP: OnceLock<Option<Arc<ClassPathIndex>>> = OnceLock::new();
    CP.get_or_init(|| {
        let jdk_home = jdk_25_home()?.clone();
        let opts = CompilerOptions {
            java_home: Some(jdk_home),
            source_version: SourceVersion::Java25,
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        Some(Arc::new(
            ClassPathIndex::from_options(&opts).expect("init JDK 25 classpath"),
        ))
    })
    .clone()
}

fn make_server_with_encoding(
    inspections: Option<bool>,
    lints: &[&str],
    encoding_pref: Option<&str>,
) -> Option<LspServer> {
    let cp = shared_cp()?;
    let mut opts = CompilerOptions {
        source_version: SourceVersion::Java25,
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    for &cat in lints {
        opts.lint.enabled.push(cat.to_string());
    }
    let mut server = LspServer::with_classpath(
        opts,
        cp,
        LspConfig {
            in_memory_only: true,
            inspections,
            ..LspConfig::default()
        },
    );
    let init_params = if let Some(enc) = encoding_pref {
        json!({ "capabilities": { "general": { "positionEncodings": [enc] } } })
    } else {
        json!({ "capabilities": {} })
    };
    let _ = server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: Some(RequestId::Number(1)),
        method: Some("initialize".to_string()),
        params: Some(init_params),
        result: None,
        error: None,
    });
    let _ = server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: None,
        method: Some("initialized".to_string()),
        params: Some(json!({})),
        result: None,
        error: None,
    });
    Some(server)
}

fn make_server(inspections: Option<bool>) -> Option<LspServer> {
    make_server_with_encoding(inspections, &[], None)
}

fn open_doc(server: &mut LspServer, uri: &str, text: &str) -> Vec<OutgoingMessage> {
    server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: None,
        method: Some("textDocument/didOpen".to_string()),
        params: Some(json!({
            "textDocument": {
                "uri": uri,
                "languageId": "java",
                "version": 1,
                "text": text,
            }
        })),
        result: None,
        error: None,
    })
}

fn update_doc(server: &mut LspServer, uri: &str, version: i32, text: &str) {
    let _ = server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: None,
        method: Some("textDocument/didChange".to_string()),
        params: Some(json!({
            "textDocument": { "uri": uri, "version": version },
            "contentChanges": [{ "text": text }],
        })),
        result: None,
        error: None,
    });
}

fn send_request(server: &mut LspServer, id: i64, method: &str, params: &Value) -> RpcResponse {
    let msgs = server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: Some(RequestId::Number(id)),
        method: Some(method.to_string()),
        params: Some(params.clone()),
        result: None,
        error: None,
    });
    msgs.into_iter()
        .find_map(|m| match m {
            OutgoingMessage::Response(r) => Some(r),
            OutgoingMessage::Notification(_) => None,
        })
        .expect("expected RPC response")
}

fn pos_to_byte(text: &str, pos: Position, encoding: PositionEncoding) -> usize {
    let mut byte_idx = 0usize;
    for (line, segment) in text.split_inclusive('\n').enumerate() {
        if usize::try_from(pos.line).ok() == Some(line) {
            let line_body = segment.trim_end_matches(['\r', '\n']);
            match encoding {
                PositionEncoding::Utf8 => {
                    let col = (pos.character as usize).min(line_body.len());
                    return byte_idx + col;
                }
                PositionEncoding::Utf16 => {
                    let mut utf16_col = 0u32;
                    for (rel_byte, ch) in line_body.char_indices() {
                        if utf16_col >= pos.character {
                            return byte_idx + rel_byte;
                        }
                        utf16_col += u32::try_from(ch.len_utf16()).expect("utf16 len");
                    }
                    return byte_idx + line_body.len();
                }
                PositionEncoding::Utf32 => {
                    for (char_col, (rel_byte, _ch)) in line_body.char_indices().enumerate() {
                        if u32::try_from(char_col).expect("char col") >= pos.character {
                            return byte_idx + rel_byte;
                        }
                    }
                    return byte_idx + line_body.len();
                }
            }
        }
        byte_idx += segment.len();
    }
    text.len()
}

fn apply_text_edits(text: &str, edits: &[TextEdit], encoding: PositionEncoding) -> String {
    let mut out = text.to_string();
    let mut byte_edits: Vec<(usize, usize, &TextEdit)> = edits
        .iter()
        .map(|e| {
            let s = pos_to_byte(&out, e.range.start, encoding);
            let end = pos_to_byte(&out, e.range.end, encoding);
            (s, end, e)
        })
        .collect();
    byte_edits.sort_by_key(|(s, e, _)| (*s, *e));
    for pair in byte_edits.windows(2) {
        if let [first, second] = pair {
            assert!(
                first.1 <= second.0,
                "overlapping edits: {:?} and {:?}",
                first.2,
                second.2
            );
        }
    }
    for (s, e, te) in byte_edits.into_iter().rev() {
        assert!(out.is_char_boundary(s) && out.is_char_boundary(e));
        out.replace_range(s..e, &te.new_text);
    }
    out
}

#[expect(
    clippy::mutable_key_type,
    reason = "lsp_types::WorkspaceEdit.changes uses lsp_types::Uri as its map key"
)]
fn apply_workspace_edit(
    docs: &BTreeMap<String, String>,
    edit: &WorkspaceEdit,
    encoding: PositionEncoding,
) -> BTreeMap<String, String> {
    let changes = edit.changes.as_ref().expect("WorkspaceEdit.changes");
    let mut out = docs.clone();
    for (uri, edits) in changes {
        let uri_str = uri.as_str().to_string();
        let text = out
            .get(&uri_str)
            .unwrap_or_else(|| panic!("unknown uri {uri_str}"));
        let patched = apply_text_edits(text, edits, encoding);
        out.insert(uri_str, patched);
    }
    out
}

fn full_range(text: &str) -> Range {
    let end_line = u32::try_from(text.lines().count()).unwrap_or(0);
    Range::new(Position::new(0, 0), Position::new(end_line, 0))
}

fn pull_diagnostics(server: &mut LspServer, id: i64, uri: &str) -> Vec<Value> {
    let pull = send_request(
        server,
        id,
        "textDocument/diagnostic",
        &json!({ "textDocument": { "uri": uri } }),
    );
    pull.result
        .as_ref()
        .and_then(|r| r.get("items"))
        .and_then(Value::as_array)
        .expect("items")
        .clone()
}

fn compile_and_verify_docs(label: &str, docs: &BTreeMap<String, String>) {
    let jdk_home = jdk_25_home().expect("jdk").clone();
    let cp = shared_cp().expect("cp");
    let compiler = Compiler::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home),
            source_version: SourceVersion::Java25,
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        },
        cp,
    );
    let units: Vec<SourceUnit> = docs
        .iter()
        .map(|(uri, src)| {
            let rel = uri
                .strip_prefix("file:///ws/")
                .or_else(|| uri.strip_prefix("file:///"))
                .unwrap_or(uri.as_str());
            SourceUnit::new(rel, src.as_str())
        })
        .collect();
    let output = compiler.compile_sources(&units).unwrap_or_else(|e| {
        panic!("[{label}] patched LSP workspace failed full compilation:\n{docs:#?}\n{e}")
    });
    assert!(
        !output.classes.is_empty(),
        "[{label}] patched LSP workspace produced 0 compiled .class files:\n{docs:#?}"
    );
    for (name, bytes) in &output.classes {
        ClassFile::from_bytes(bytes.as_slice())
            .and_then(|cf| cf.verify())
            .unwrap_or_else(|e| panic!("[{label}] ClassFile::verify failed on {name}: {e}"));
    }
}

fn apply_lsp_quickfix_and_verify(
    label: &str,
    server: &mut LspServer,
    docs: &mut BTreeMap<String, String>,
    target_uri: &str,
    title_substr: &str,
    version: i32,
) {
    let src = docs[target_uri].clone();
    let actions = send_request(
        server,
        100 + i64::from(version),
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": target_uri },
            "range": full_range(&src),
            "context": { "diagnostics": [] },
        }),
    );
    let arr = actions
        .result
        .as_ref()
        .and_then(Value::as_array)
        .expect("actions array");
    let action = arr
        .iter()
        .find(|a| {
            a.get("title")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains(title_substr))
        })
        .unwrap_or_else(|| {
            panic!("[{label}] missing code action containing {title_substr:?}: {arr:#?}")
        });
    let edit: WorkspaceEdit =
        serde_json::from_value(action.get("edit").cloned().expect("edit")).expect("decode");
    let patched = apply_workspace_edit(docs, &edit, server.position_encoding());
    for (uri, new_text) in &patched {
        if docs.get(uri) != Some(new_text) {
            update_doc(server, uri, version, new_text);
        }
    }
    *docs = patched;

    let items = pull_diagnostics(server, 200 + i64::from(version), target_uri);
    let errors: Vec<_> = items
        .iter()
        .filter(|d| d.get("severity").and_then(Value::as_u64) == Some(1))
        .collect();
    assert!(
        errors.is_empty(),
        "[{label}] expected 0 LSP errors after fix {title_substr:?}, got {errors:#?}\n--- DOCS ---\n{docs:#?}"
    );
    compile_and_verify_docs(label, docs);
}

#[test]
fn lsp_utf16_utf8_utf32_emoji_cjk_multi_edit_roundtrip() {
    for (pref, expected_enc, label) in [
        (None, PositionEncoding::Utf16, "emoji_utf16_parse_int"),
        (
            Some("utf-8"),
            PositionEncoding::Utf8,
            "emoji_utf8_parse_int",
        ),
        (
            Some("utf-32"),
            PositionEncoding::Utf32,
            "emoji_utf32_parse_int",
        ),
    ] {
        let Some(mut server) = make_server_with_encoding(Some(true), &[], pref) else {
            return;
        };
        assert_eq!(server.position_encoding(), expected_enc);

        // Non-BMP emoji (`😀` = 2 UTF-16 units, 4 UTF-8 bytes, 1 UTF-32 scalar) and CJK (`日本語`)
        // precede the error span on the exact same line so any encoding mismatch corrupts the edit.
        let uri = "file:///ws/EmojiFix.java";
        let src = "public class EmojiFix {\n    String tag = \"😀日本語\"; int x = \"42\";\n}\n";
        let _ = open_doc(&mut server, uri, src);

        let mut docs = BTreeMap::from([(uri.to_string(), src.to_string())]);
        apply_lsp_quickfix_and_verify(label, &mut server, &mut docs, uri, "Integer.parseInt", 2);
        assert!(
            docs[uri].contains("String tag = \"😀日本語\"; int x = Integer.parseInt(\"42\");"),
            "encoding={expected_enc:?} multi-edit corrupted emoji/CJK line:\n{}",
            docs[uri]
        );
    }
}

#[test]
fn lsp_cross_file_module_info_requires_and_exports_roundtrip() {
    // 1. Cross-file `requires m.lib;` patched into `m.app/module-info.java`.
    {
        let Some(mut server) = make_server(Some(false)) else {
            return;
        };
        let lib_mod_uri = "file:///ws/m.lib/module-info.java";
        let lib_mod_src = "module m.lib {\n    exports lib.api;\n}\n";
        let lib_api_uri = "file:///ws/m.lib/lib/api/Pub.java";
        let lib_api_src = "package lib.api;\npublic class Pub {}\n";
        let app_mod_uri = "file:///ws/m.app/module-info.java";
        let app_mod_src = "module m.app {\n}\n";
        let app_main_uri = "file:///ws/m.app/app/Main.java";
        let app_main_src =
            "package app;\nimport lib.api.Pub;\npublic class Main {\n    Pub p;\n}\n";

        let _ = open_doc(&mut server, lib_mod_uri, lib_mod_src);
        let _ = open_doc(&mut server, lib_api_uri, lib_api_src);
        let _ = open_doc(&mut server, app_mod_uri, app_mod_src);
        let _ = open_doc(&mut server, app_main_uri, app_main_src);

        let mut docs = BTreeMap::from([
            (lib_mod_uri.to_string(), lib_mod_src.to_string()),
            (lib_api_uri.to_string(), lib_api_src.to_string()),
            (app_mod_uri.to_string(), app_mod_src.to_string()),
            (app_main_uri.to_string(), app_main_src.to_string()),
        ]);
        apply_lsp_quickfix_and_verify(
            "lsp_jpms_requires",
            &mut server,
            &mut docs,
            app_main_uri,
            "requires m.lib;",
            2,
        );
        assert!(docs[app_mod_uri].contains("requires m.lib;"));
        let after_diags = pull_diagnostics(&mut server, 25, app_main_uri);
        assert!(
            after_diags.is_empty(),
            "expected 0 diagnostics after requires fix, got {after_diags:?}"
        );
    }

    // 2. Cross-file `exports lib.api;` patched into `m.lib/module-info.java`.
    {
        let Some(mut server) = make_server(Some(false)) else {
            return;
        };
        let lib_mod_uri = "file:///ws/m.lib/module-info.java";
        let lib_mod_src = "module m.lib {\n}\n";
        let lib_api_uri = "file:///ws/m.lib/lib/api/Pub.java";
        let lib_api_src = "package lib.api;\npublic class Pub {}\n";
        let app_mod_uri = "file:///ws/m.app/module-info.java";
        let app_mod_src = "module m.app {\n    requires m.lib;\n}\n";
        let app_main_uri = "file:///ws/m.app/app/Main.java";
        let app_main_src =
            "package app;\nimport lib.api.Pub;\npublic class Main {\n    Pub p;\n}\n";

        let _ = open_doc(&mut server, lib_mod_uri, lib_mod_src);
        let _ = open_doc(&mut server, lib_api_uri, lib_api_src);
        let _ = open_doc(&mut server, app_mod_uri, app_mod_src);
        let _ = open_doc(&mut server, app_main_uri, app_main_src);

        let mut docs = BTreeMap::from([
            (lib_mod_uri.to_string(), lib_mod_src.to_string()),
            (lib_api_uri.to_string(), lib_api_src.to_string()),
            (app_mod_uri.to_string(), app_mod_src.to_string()),
            (app_main_uri.to_string(), app_main_src.to_string()),
        ]);
        apply_lsp_quickfix_and_verify(
            "lsp_jpms_exports",
            &mut server,
            &mut docs,
            app_main_uri,
            "exports lib.api;",
            2,
        );
        assert!(docs[lib_mod_uri].contains("exports lib.api;"));
        let after_diags = pull_diagnostics(&mut server, 26, app_main_uri);
        assert!(
            after_diags.is_empty(),
            "expected 0 diagnostics after exports fix, got {after_diags:?}"
        );
    }
}

#[test]
fn lsp_inspections_unnecessary_tag_quickfix_and_config_toggle() {
    let Some(mut server) = make_server(Some(true)) else {
        return;
    };
    let uri = "file:///ws/InspDemo.java";
    let src = "import java.util.List;\npublic class InspDemo {\n    void f() {\n        int unused = 1;\n    }\n}\n";
    let _ = open_doc(&mut server, uri, src);

    let items = pull_diagnostics(&mut server, 30, uri);
    assert!(
        items
            .iter()
            .any(|d| d.get("code") == Some(&json!("J0410")) && d.get("tags") == Some(&json!([1]))),
        "expected J0410 with UNNECESSARY tag, got {items:?}"
    );
    assert!(
        items
            .iter()
            .any(|d| d.get("code") == Some(&json!("J0411")) && d.get("tags") == Some(&json!([1]))),
        "expected J0411 with UNNECESSARY tag, got {items:?}"
    );

    // Actually apply both J0410 and J0411 quick fixes via LSP `WorkspaceEdit` and compile-verify.
    let mut docs = BTreeMap::from([(uri.to_string(), src.to_string())]);
    apply_lsp_quickfix_and_verify(
        "lsp_insp_remove_unused_import",
        &mut server,
        &mut docs,
        uri,
        "remove unused import",
        2,
    );
    apply_lsp_quickfix_and_verify(
        "lsp_insp_remove_unused_local",
        &mut server,
        &mut docs,
        uri,
        "remove unused local variable",
        3,
    );
    assert!(
        pull_diagnostics(&mut server, 32, uri).is_empty(),
        "expected 0 diagnostics after applying both unused quick fixes, got {:?}",
        pull_diagnostics(&mut server, 33, uri)
    );

    // Re-open the original file and verify disabling inspections via didChangeConfiguration silences warnings.
    update_doc(&mut server, uri, 4, src);
    let restored_diags = pull_diagnostics(&mut server, 34, uri);
    assert!(
        !restored_diags.is_empty(),
        "expected inspection warnings before toggling inspections off"
    );
    let _ = server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: None,
        method: Some("workspace/didChangeConfiguration".to_string()),
        params: Some(json!({ "settings": { "inspections": false } })),
        result: None,
        error: None,
    });
    let items_off = pull_diagnostics(&mut server, 35, uri);
    assert!(
        items_off.is_empty(),
        "expected 0 warnings when inspections=false, got {items_off:?}"
    );
}

#[test]
fn lsp_organize_imports_roundtrip_and_idempotency() {
    let Some(mut server) = make_server(Some(true)) else {
        return;
    };
    let uri = "file:///ws/org/MessyImports.java";
    let src = concat!(
        "package org;\n\n",
        "import java.util.Set;\n",
        "import java.util.List;\n",
        "import java.util.List;\n",
        "import java.lang.String;\n",
        "import java.lang.reflect.Method;\n",
        "import java.io.*;\n",
        "import static java.lang.Math.min;\n",
        "import static java.lang.Math.max;\n",
        "import static java.util.Collections.*;\n",
        "import module java.base;\n\n",
        "public class MessyImports {\n",
        "    List<String> list;\n",
        "    Method method;\n",
        "    int m = max(1, 2);\n",
        "}\n",
    );
    let _ = open_doc(&mut server, uri, src);

    let resp = send_request(
        &mut server,
        40,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": uri },
            "range": full_range(src),
            "context": { "diagnostics": [], "only": ["source.organizeImports"] },
        }),
    );
    let arr = resp
        .result
        .as_ref()
        .and_then(Value::as_array)
        .expect("actions");
    let org_action = arr
        .iter()
        .find(|a| a.get("kind") == Some(&json!(CodeActionKind::SOURCE_ORGANIZE_IMPORTS)))
        .expect("Organize imports action");
    let edit: WorkspaceEdit =
        serde_json::from_value(org_action.get("edit").cloned().expect("edit")).expect("decode");

    let mut docs = BTreeMap::from([(uri.to_string(), src.to_string())]);
    docs = apply_workspace_edit(&docs, &edit, server.position_encoding());
    update_doc(&mut server, uri, 2, &docs[uri]);

    assert!(docs[uri].contains("import java.lang.reflect.Method;"));
    assert!(!docs[uri].contains("import java.util.Set;"));
    assert!(!docs[uri].contains("import java.lang.String;"));
    assert!(!docs[uri].contains("import static java.lang.Math.min;"));

    let diags = pull_diagnostics(&mut server, 41, uri);
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.get("severity").and_then(Value::as_u64) == Some(1))
        .collect();
    assert!(
        errors.is_empty(),
        "expected 0 errors after organize imports: {errors:#?}"
    );
    compile_and_verify_docs("lsp_organize_imports", &docs);

    // Idempotency: requesting `source.organizeImports` a second time returns no edit.
    let second = send_request(
        &mut server,
        42,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": uri },
            "range": full_range(&docs[uri]),
            "context": { "diagnostics": [], "only": ["source.organizeImports"] },
        }),
    );
    assert!(
        second
            .result
            .as_ref()
            .and_then(Value::as_array)
            .expect("second actions")
            .is_empty(),
        "Organize imports should be idempotent on already-organized file:\n{}",
        docs[uri]
    );
}

#[test]
fn lsp_quickfix_edit_shapes_crlf_and_bytecode_verify() {
    let cases: &[(&str, &str, &str, &[&str], &str)] = &[
        (
            "crlf_auto_import",
            "file:///ws/demo/CrlfImport.java",
            "package demo;\r\npublic class CrlfImport {\r\n    HashMap<String, Integer> m = new HashMap<>();\r\n}\r\n",
            &[],
            "Import 'java.util.HashMap'",
        ),
        (
            "crlf_duplicate_modifier",
            "file:///ws/DupCrlf.java",
            "public class DupCrlf {\r\n    public public int x = 1;\r\n}\r\n",
            &[],
            "remove duplicate `public` modifier",
        ),
        (
            "crlf_try_catch_multi_edit",
            "file:///ws/TryCrlf.java",
            "import java.io.IOException;\r\npublic class TryCrlf {\r\n    static void boom() throws IOException {}\r\n    void f() {\r\n        boom();\r\n    }\r\n}\r\n",
            &[],
            "surround with `try`/`catch",
        ),
        (
            "crlf_implement_abstract",
            "file:///ws/AbsCrlf.java",
            "interface Task { void runTask(int n); }\r\npublic class AbsCrlf implements Task {\r\n}\r\n",
            &[],
            "implement abstract method `runTask`",
        ),
        (
            "crlf_switch_missing_cases",
            "file:///ws/SwCrlf.java",
            "enum Kind { A, B, C }\r\npublic class SwCrlf {\r\n    int f(Kind k) {\r\n        return switch (k) {\r\n            case A -> 1;\r\n        };\r\n    }\r\n}\r\n",
            &[],
            "add the missing switch cases",
        ),
        (
            "crlf_copy_effectively_final_for_loop",
            "file:///ws/EffCrlf.java",
            "public class EffCrlf {\r\n    void f() {\r\n        for (int i = 0; i < 3; i++) {\r\n            Runnable r = () -> System.out.println(i);\r\n        }\r\n    }\r\n}\r\n",
            &[],
            "Copy `i` into effectively-final variable",
        ),
        (
            "crlf_remove_redundant_cast",
            "file:///ws/CastCrlf.java",
            "public class CastCrlf {\r\n    String f(String s) {\r\n        return(String)s;\r\n    }\r\n}\r\n",
            &["cast"],
            "remove redundant cast",
        ),
        (
            "crlf_remove_unused_private_method",
            "file:///ws/PrivCrlf.java",
            "public class PrivCrlf {\r\n    private void unused() {}\r\n    public int ok() { return 1; }\r\n}\r\n",
            &[],
            "remove unused private method `unused`",
        ),
    ];

    for &(label, uri, src, lints, title_substr) in cases {
        let Some(mut server) = make_server_with_encoding(Some(true), lints, None) else {
            return;
        };
        let _ = open_doc(&mut server, uri, src);
        let mut docs = BTreeMap::from([(uri.to_string(), src.to_string())]);
        apply_lsp_quickfix_and_verify(label, &mut server, &mut docs, uri, title_substr, 2);
    }
}

#[test]
fn lsp_completion_auto_import_roundtrip_multiline_and_single_line() {
    let cases = [
        (
            "completion_auto_import_multiline",
            "file:///ws/demo/CompMulti.java",
            "package demo;\n\npublic class CompMulti {\n    HashMa m;\n}\n",
            Position::new(3, 10),
            "HashMa",
            "HashMap",
        ),
        (
            "completion_auto_import_single_line",
            "file:///ws/demo/CompSingle.java",
            "package demo; public class CompSingle { HashMa m; }\n",
            Position::new(0, 46),
            "HashMa",
            "HashMap",
        ),
    ];

    for (label, uri, src, pos, prefix, target_label) in cases {
        let Some(mut server) = make_server(Some(false)) else {
            return;
        };
        let _ = open_doc(&mut server, uri, src);
        let resp = send_request(
            &mut server,
            60,
            "textDocument/completion",
            &json!({
                "textDocument": { "uri": uri },
                "position": pos,
            }),
        );
        let items = resp
            .result
            .as_ref()
            .and_then(|r| r.get("items"))
            .and_then(Value::as_array)
            .expect("completion items");
        let item = items
            .iter()
            .find(|i| {
                i.get("label").and_then(Value::as_str) == Some(target_label)
                    && i.get("detail").and_then(Value::as_str) == Some("java.util.HashMap")
            })
            .unwrap_or_else(|| panic!("[{label}] missing HashMap completion item: {items:#?}"));

        let extra_edits: Vec<TextEdit> = serde_json::from_value(
            item.get("additionalTextEdits")
                .cloned()
                .expect("additionalTextEdits"),
        )
        .expect("decode additionalTextEdits");

        // Apply both the completion identifier replacement and its auto-import `additionalTextEdits`.
        let mut all_edits = extra_edits;
        let prefix_len = u32::try_from(prefix.len()).expect("prefix len");
        all_edits.push(TextEdit {
            range: Range::new(Position::new(pos.line, pos.character - prefix_len), pos),
            new_text: target_label.to_string(),
        });
        let patched = apply_text_edits(src, &all_edits, server.position_encoding());
        update_doc(&mut server, uri, 2, &patched);

        let diags = pull_diagnostics(&mut server, 61, uri);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.get("severity").and_then(Value::as_u64) == Some(1))
            .collect();
        assert!(
            errors.is_empty(),
            "[{label}] completion auto-import left errors:\n{patched}\n{errors:#?}"
        );
        let docs = BTreeMap::from([(uri.to_string(), patched)]);
        compile_and_verify_docs(label, &docs);
    }
}
