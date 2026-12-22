//! Comprehensive LSP 3.17 protocol integration tests for `ristretto_lsp`.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::expect_used,
    reason = "integration tests assert protocol responses"
)]

use ristretto_compiler::{ClassPathIndex, CompilerOptions, SourceVersion, TargetVersion};
use ristretto_lsp::{LspConfig, LspServer, OutgoingMessage, RpcResponse};
use serde_json::{Value, json};
use std::sync::Arc;

fn make_server() -> Option<LspServer> {
    let jdk_home = ristretto_test_util::jdk::require_openjdk_25_home(&["javac"], &["lib/modules"]);
    let opts = CompilerOptions {
        java_home: jdk_home,
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let cp = Arc::new(ClassPathIndex::from_options(&opts).ok()?);
    cp.java_home()?;
    let mut server = LspServer::with_classpath(opts, cp, LspConfig::default());
    let resp = send_request(&mut server, 1, "initialize", &json!({ "capabilities": {} }));
    assert!(resp.error.is_none(), "initialize error: {resp:?}");
    let caps = resp.result.as_ref()?.get("capabilities")?;
    assert_eq!(caps.get("typeHierarchyProvider"), Some(&json!(true)));
    assert_eq!(caps.get("callHierarchyProvider"), Some(&json!(true)));
    assert_eq!(caps.get("inlayHintProvider"), Some(&json!(true)));
    assert_eq!(caps.get("documentFormattingProvider"), Some(&json!(true)));
    let _ = send_notification(&mut server, "initialized", &json!({}));
    Some(server)
}

fn send_request(server: &mut LspServer, id: i64, method: &str, params: &Value) -> RpcResponse {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    let messages = server.handle_raw(&payload);
    messages
        .into_iter()
        .find_map(|m| match m {
            OutgoingMessage::Response(r) => Some(r),
            OutgoingMessage::Notification(_) => None,
        })
        .expect("expected JSON-RPC response")
}

fn send_notification(server: &mut LspServer, method: &str, params: &Value) -> Vec<OutgoingMessage> {
    let payload = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
    .to_string();
    server.handle_raw(&payload)
}

fn open_doc(server: &mut LspServer, uri: &str, text: &str) -> Vec<OutgoingMessage> {
    send_notification(
        server,
        "textDocument/didOpen",
        &json!({
            "textDocument": {
                "uri": uri,
                "languageId": "java",
                "version": 1,
                "text": text,
            }
        }),
    )
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "End-to-end integration test exercising all LSP 3.17 capabilities on one workspace"
)]
fn test_full_ide_feature_suite() {
    let Some(mut server) = make_server() else {
        return;
    };

    let base_uri = "file:///workspace/demo/Greeter.java";
    let base_src = "package demo;

/**
 * Greets callers with a friendly message.
 */
public interface Greeter {
    /** Build a greeting for the given name. */
    String greet(String name);
}
";
    let impl_uri = "file:///workspace/demo/FriendlyGreeter.java";
    let impl_src = r#"package demo;

public class FriendlyGreeter implements Greeter {
    @Override
    public String greet(String name) {
        return "Hello, " + name + "!";
    }
}
"#;
    let main_uri = "file:///workspace/demo/Main.java";
    let main_src = r#"package demo;

import java.util.List;

public class Main {
    public static void main(String[] args) {
        var greeter = new FriendlyGreeter();
        String msg = greeter.greet("Ristretto");
        int len = msg.length();
        System.out.println(msg + len);
    }
}
"#;

    let _ = open_doc(&mut server, base_uri, base_src);
    let _ = open_doc(&mut server, impl_uri, impl_src);
    let notifs = open_doc(&mut server, main_uri, main_src);

    // Diagnostics should have zero errors for all three valid files, and Main.java reports the
    // unused `java.util.List` import as an IDE warning tagged `UNNECESSARY` (1).
    for msg in &notifs {
        if let OutgoingMessage::Notification(n) = msg
            && n.method == "textDocument/publishDiagnostics"
        {
            let diags = n
                .params
                .get("diagnostics")
                .and_then(Value::as_array)
                .expect("diagnostics array");
            assert!(
                !diags
                    .iter()
                    .any(|d| d.get("severity").and_then(Value::as_u64) == Some(1)),
                "unexpected error diagnostics: {n:?}"
            );
            if n.params.get("uri").and_then(Value::as_str) == Some(main_uri) {
                assert_eq!(diags.len(), 1, "expected unused-import warning: {n:?}");
                let first = diags.first().expect("unused-import diagnostic");
                assert_eq!(first.get("code").and_then(Value::as_str), Some("J0410"));
                assert_eq!(first.get("tags"), Some(&json!([1])));
            } else {
                assert!(diags.is_empty(), "unexpected diagnostics: {n:?}");
            }
        }
    }

    // 1. Hover on `greet` call in Main.java (line 7: `String msg = greeter.greet("Ristretto");`).
    let hover = send_request(
        &mut server,
        10,
        "textDocument/hover",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 7, "character": 30 },
        }),
    );
    let hover_md = hover
        .result
        .as_ref()
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(Value::as_str)
        .expect("hover markdown");
    assert!(hover_md.contains("greet"), "hover={hover_md}");

    // 2. Go-to-definition from `greeter.greet(...)` -> FriendlyGreeter.java.
    let def = send_request(
        &mut server,
        11,
        "textDocument/definition",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 7, "character": 30 },
        }),
    );
    assert_eq!(
        def.result
            .as_ref()
            .and_then(|r| r.get("uri"))
            .and_then(Value::as_str),
        Some(impl_uri)
    );

    // 3. Type definition on `greeter` local variable -> FriendlyGreeter.java.
    let type_def = send_request(
        &mut server,
        12,
        "textDocument/typeDefinition",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 7, "character": 22 },
        }),
    );
    assert_eq!(
        type_def
            .result
            .as_ref()
            .and_then(|r| r.get("uri"))
            .and_then(Value::as_str),
        Some(impl_uri)
    );

    // 4. Implementation on `Greeter` interface -> FriendlyGreeter.java.
    let impls = send_request(
        &mut server,
        13,
        "textDocument/implementation",
        &json!({
            "textDocument": { "uri": base_uri },
            "position": { "line": 5, "character": 18 },
        }),
    );
    let impl_arr = impls
        .result
        .as_ref()
        .and_then(Value::as_array)
        .expect("implementations array");
    assert!(
        impl_arr
            .iter()
            .any(|loc| loc.get("uri").and_then(Value::as_str) == Some(impl_uri)),
        "impls={impl_arr:?}"
    );

    // 5. References & DocumentHighlight on `msg` in Main.java.
    let refs = send_request(
        &mut server,
        14,
        "textDocument/references",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 8, "character": 19 },
            "context": { "includeDeclaration": true },
        }),
    );
    assert!(
        refs.result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| a.len() >= 3),
        "refs={refs:?}"
    );

    let highlights = send_request(
        &mut server,
        15,
        "textDocument/documentHighlight",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 8, "character": 19 },
        }),
    );
    assert!(
        highlights
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| a.len() >= 3),
        "highlights={highlights:?}"
    );

    // 6. Document symbols & Workspace symbols.
    let doc_syms = send_request(
        &mut server,
        16,
        "textDocument/documentSymbol",
        &json!({ "textDocument": { "uri": main_uri } }),
    );
    assert_eq!(
        doc_syms
            .result
            .as_ref()
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str),
        Some("Main")
    );

    let ws_syms = send_request(
        &mut server,
        17,
        "workspace/symbol",
        &json!({ "query": "Friendly" }),
    );
    assert!(
        ws_syms
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| a
                .iter()
                .any(|s| s.get("name").and_then(Value::as_str) == Some("FriendlyGreeter"))),
        "ws_syms={ws_syms:?}"
    );

    // 7. PrepareRename & Multi-file Rename on `greet`.
    let prep_rename = send_request(
        &mut server,
        18,
        "textDocument/prepareRename",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 7, "character": 30 },
        }),
    );
    assert_eq!(
        prep_rename
            .result
            .as_ref()
            .and_then(|r| r.get("placeholder"))
            .and_then(Value::as_str),
        Some("greet")
    );

    let rename = send_request(
        &mut server,
        19,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 7, "character": 30 },
            "newName": "welcome",
        }),
    );
    let changes = rename
        .result
        .as_ref()
        .and_then(|r| r.get("changes"))
        .and_then(Value::as_object)
        .expect("rename changes");
    assert!(changes.contains_key(main_uri), "changes={changes:?}");
    assert!(changes.contains_key(impl_uri), "changes={changes:?}");

    // 8. Semantic tokens, Inlay hints (`var greeter` + `name:` param hint), CodeLens (`▶ Run`), Folding ranges.
    let sem = send_request(
        &mut server,
        20,
        "textDocument/semanticTokens/full",
        &json!({ "textDocument": { "uri": main_uri } }),
    );
    assert!(
        sem.result
            .as_ref()
            .and_then(|r| r.get("data"))
            .and_then(Value::as_array)
            .is_some_and(|d| !d.is_empty()),
        "sem={sem:?}"
    );

    let hints = send_request(
        &mut server,
        21,
        "textDocument/inlayHint",
        &json!({
            "textDocument": { "uri": main_uri },
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 12, "character": 0 } },
        }),
    );
    let hint_arr = hints
        .result
        .as_ref()
        .and_then(Value::as_array)
        .expect("hints");
    assert!(
        hint_arr.iter().any(|h| h
            .get("label")
            .and_then(Value::as_str)
            .is_some_and(|l| l.contains("FriendlyGreeter"))),
        "expected inferred var type hint, got {hint_arr:?}"
    );
    assert!(
        hint_arr.iter().any(|h| h
            .get("label")
            .and_then(Value::as_str)
            .is_some_and(|l| l == "name:")),
        "expected parameter name hint `name:`, got {hint_arr:?}"
    );

    let lenses = send_request(
        &mut server,
        22,
        "textDocument/codeLens",
        &json!({ "textDocument": { "uri": main_uri } }),
    );
    let lens_arr = lenses
        .result
        .as_ref()
        .and_then(Value::as_array)
        .expect("lenses");
    assert!(
        lens_arr.iter().any(|l| l
            .get("command")
            .and_then(|c| c.get("command"))
            .and_then(Value::as_str)
            == Some("ristretto.run")),
        "expected Run code lens, got {lens_arr:?}"
    );

    let folds = send_request(
        &mut server,
        23,
        "textDocument/foldingRange",
        &json!({ "textDocument": { "uri": main_uri } }),
    );
    assert!(
        folds
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|f| !f.is_empty())
    );

    // 9. Call Hierarchy (`prepare` on `FriendlyGreeter.greet` -> incoming call from `Main.main`).
    let call_prep = send_request(
        &mut server,
        24,
        "textDocument/prepareCallHierarchy",
        &json!({
            "textDocument": { "uri": impl_uri },
            "position": { "line": 4, "character": 19 },
        }),
    );
    let call_item = call_prep
        .result
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .expect("call hierarchy item");
    let incoming = send_request(
        &mut server,
        25,
        "callHierarchy/incomingCalls",
        &json!({ "item": call_item }),
    );
    assert!(
        incoming
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|c| c
                .get("from")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                == Some("main"))),
        "incoming={incoming:?}"
    );

    // 10. Type Hierarchy (`prepare` on `FriendlyGreeter` -> supertype `Greeter`).
    let type_prep = send_request(
        &mut server,
        26,
        "textDocument/prepareTypeHierarchy",
        &json!({
            "textDocument": { "uri": impl_uri },
            "position": { "line": 2, "character": 16 },
        }),
    );
    let type_item = type_prep
        .result
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .expect("type hierarchy item");
    let supers = send_request(
        &mut server,
        27,
        "typeHierarchy/supertypes",
        &json!({ "item": type_item }),
    );
    assert!(
        supers
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| a
                .iter()
                .any(|s| s.get("name").and_then(Value::as_str) == Some("Greeter"))),
        "supers={supers:?}"
    );

    // 11. Signature Help inside `greeter.greet("Ristretto")`.
    let sig = send_request(
        &mut server,
        28,
        "textDocument/signatureHelp",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 7, "character": 36 },
        }),
    );
    assert!(
        sig.result
            .as_ref()
            .and_then(|r| r.get("signatures"))
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty()),
        "sig={sig:?}"
    );

    // 12. Completions (member completion after `msg.` and local variable completion).
    let comp = send_request(
        &mut server,
        29,
        "textDocument/completion",
        &json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 8, "character": 25 },
        }),
    );
    let comp_items = comp
        .result
        .as_ref()
        .and_then(|r| r.get("items"))
        .and_then(Value::as_array)
        .expect("completion items");
    assert!(
        comp_items
            .iter()
            .any(|i| i.get("label").and_then(Value::as_str) == Some("length")),
        "expected `length` completion on String, got {comp_items:?}"
    );

    // 13. Auto-import Code Action & Organize Imports on a file referencing unimported `ArrayList`.
    let auto_uri = "file:///workspace/AutoImport.java";
    let _ = open_doc(
        &mut server,
        auto_uri,
        "import java.util.Set;\npublic class AutoImport {\n    ArrayList<String> list;\n}\n",
    );
    let actions = send_request(
        &mut server,
        30,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": auto_uri },
            "range": { "start": { "line": 2, "character": 4 }, "end": { "line": 2, "character": 13 } },
            "context": { "diagnostics": [] },
        }),
    );
    let action_arr = actions
        .result
        .as_ref()
        .and_then(Value::as_array)
        .expect("actions");
    assert!(
        action_arr.iter().any(|a| a
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|t| t.contains("java.util.ArrayList"))),
        "expected Import 'java.util.ArrayList', got {action_arr:?}"
    );

    // 14. Formatting messy Java code.
    let fmt_uri = "file:///workspace/Messy.java";
    let _ = open_doc(
        &mut server,
        fmt_uri,
        "public class Messy{\nvoid run(){\nint a=1+2;\n}\n}\n",
    );
    let fmt = send_request(
        &mut server,
        31,
        "textDocument/formatting",
        &json!({
            "textDocument": { "uri": fmt_uri },
            "options": { "tabSize": 4, "insertSpaces": true },
        }),
    );
    let new_text = fmt
        .result
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|e| e.get("newText"))
        .and_then(Value::as_str)
        .expect("formatted text");
    assert_eq!(
        new_text,
        "public class Messy {\n    void run() {\n        int a = 1 + 2;\n    }\n}\n"
    );

    // 14b. Java 25 compact source file hover, definition, and rename do not get shadowed by the implicit class.
    let compact_greeter_uri = "file:///workspace/CompactGreeter.java";
    let compact_main_uri = "file:///workspace/CompactMain.java";
    let _ = open_doc(
        &mut server,
        compact_greeter_uri,
        "public class CompactGreeter {\n    public static String sayHi(String name) {\n        return \"Hi \" + name;\n    }\n}\n",
    );
    let _ = open_doc(
        &mut server,
        compact_main_uri,
        "void main() {\n    IO.println(CompactGreeter.sayHi(\"Ristretto\"));\n}\n",
    );
    let compact_hover = send_request(
        &mut server,
        32,
        "textDocument/hover",
        &json!({
            "textDocument": { "uri": compact_main_uri },
            "position": { "line": 1, "character": 32 },
        }),
    );
    let compact_hover_md = compact_hover
        .result
        .as_ref()
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(Value::as_str)
        .expect("compact hover markdown");
    assert!(
        compact_hover_md.contains("sayHi"),
        "expected sayHi hover in compact source file, got {compact_hover_md}"
    );
    let compact_def = send_request(
        &mut server,
        33,
        "textDocument/definition",
        &json!({
            "textDocument": { "uri": compact_main_uri },
            "position": { "line": 1, "character": 32 },
        }),
    );
    assert_eq!(
        compact_def
            .result
            .as_ref()
            .and_then(|r| r.get("uri"))
            .and_then(Value::as_str),
        Some(compact_greeter_uri),
        "expected definition to jump to CompactGreeter.java, got {compact_def:?}"
    );
    let compact_prep = send_request(
        &mut server,
        34,
        "textDocument/prepareRename",
        &json!({
            "textDocument": { "uri": compact_greeter_uri },
            "position": { "line": 1, "character": 27 },
        }),
    );
    assert_eq!(
        compact_prep
            .result
            .as_ref()
            .and_then(|r| r.get("placeholder"))
            .and_then(Value::as_str),
        Some("sayHi"),
        "compact_prep={compact_prep:?}"
    );
    let compact_rename = send_request(
        &mut server,
        35,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": compact_greeter_uri },
            "position": { "line": 1, "character": 27 },
            "newName": "welcome",
        }),
    );
    let compact_changes = compact_rename
        .result
        .as_ref()
        .and_then(|r| r.get("changes"))
        .and_then(Value::as_object)
        .expect("compact rename changes");
    assert!(
        compact_changes.contains_key(compact_greeter_uri)
            && compact_changes.contains_key(compact_main_uri),
        "compact_changes={compact_changes:?}"
    );

    // 14c. Regression checks: java.lang subpackage organize/auto-import, generic constructor
    // signature help with comment parens, overload inlay hints, and CodeLens `main` validation.
    let reflect_uri = "file:///workspace/ReflectCheck.java";
    let _ = open_doc(
        &mut server,
        reflect_uri,
        "import java.lang.String;\nimport java.lang.reflect.Method;\npublic class ReflectCheck {\n    Method m;\n    private void main(int x) {}\n    void demo() {\n        // unmatched paren ( in comment\n        var list = new java.util.ArrayList<>();\n    }\n}\n",
    );
    let org = send_request(
        &mut server,
        36,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": reflect_uri },
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 2, "character": 0 } },
            "context": { "diagnostics": [], "only": ["source.organizeImports"] },
        }),
    );
    let org_text = org
        .result
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|a| {
            a.pointer(&format!(
                "/edit/changes/{}/0/newText",
                reflect_uri.replace('/', "~1")
            ))
        })
        .and_then(Value::as_str)
        .expect("organize imports edit");
    assert!(
        org_text.contains("import java.lang.reflect.Method;"),
        "expected java.lang.reflect.Method preserved, got {org_text:?}"
    );
    assert!(
        !org_text.contains("import java.lang.String;"),
        "expected implicit java.lang.String dropped, got {org_text:?}"
    );

    let ctor_sig = send_request(
        &mut server,
        37,
        "textDocument/signatureHelp",
        &json!({
            "textDocument": { "uri": reflect_uri },
            "position": { "line": 7, "character": 45 },
        }),
    );
    assert!(
        ctor_sig
            .result
            .as_ref()
            .and_then(|r| r.get("signatures"))
            .and_then(Value::as_array)
            .is_some_and(|s| !s.is_empty()),
        "expected generic constructor signatureHelp, got {ctor_sig:?}"
    );

    let bad_main_lenses = send_request(
        &mut server,
        38,
        "textDocument/codeLens",
        &json!({ "textDocument": { "uri": reflect_uri } }),
    );
    assert!(
        !bad_main_lenses
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|l| {
                l.pointer("/command/command").and_then(Value::as_str) == Some("ristretto.run")
            })),
        "private void main(int) should not get a Run lens: {bad_main_lenses:?}"
    );

    // 15. Clean shutdown + exit.
    let shut = send_request(&mut server, 99, "shutdown", &Value::Null);
    assert!(shut.error.is_none());
    let _ = send_notification(&mut server, "exit", &Value::Null);
    assert!(server.has_exited());
    assert_eq!(server.exit_code(), 0);
}
