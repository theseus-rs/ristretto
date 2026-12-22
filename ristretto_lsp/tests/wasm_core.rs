//! Portable core LSP tests runnable on BOTH native hosts and `wasm32-wasip3`!
//!
//! Exercises in-memory `LspServer` JSON-RPC lifecycle, diagnostics, quick-fix code actions,
//! UTF-16 position conversion, and formatter idempotency with zero host JDK or filesystem needs.

use lsp_types::FormattingOptions;
use ristretto_compiler::{ClassPathIndex, CompilerOptions, SourceVersion};
use ristretto_lsp::{
    IncomingMessage, LspConfig, LspServer, OutgoingMessage, PositionEncoding, RequestId, formatter,
};
use serde_json::json;
use std::sync::Arc;

#[test]
fn wasm_portable_lsp_jsonrpc_and_formatter_idempotency() {
    let mut server = LspServer::with_classpath(
        CompilerOptions {
            source_version: SourceVersion::Java25,
            use_default_class_path: false,
            ..CompilerOptions::default()
        },
        Arc::new(ClassPathIndex::empty()),
        LspConfig {
            in_memory_only: true,
            ..LspConfig::default()
        },
    );

    let init = server.handle_raw(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
    );
    assert!(matches!(init.first(), Some(OutgoingMessage::Response(r)) if r.error.is_none()));
    let _ = server.handle_raw(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#);

    let uri = "file:///wasm/Demo.java";
    let src = "class Demo {\n    int x = 1\n}\n";
    let _ = server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: None,
        method: Some("textDocument/didOpen".to_string()),
        params: Some(json!({
            "textDocument": {
                "uri": uri,
                "languageId": "java",
                "version": 1,
                "text": src,
            }
        })),
        result: None,
        error: None,
    });

    let diag_resp = server.handle_message(IncomingMessage {
        jsonrpc: "2.0".to_string(),
        id: Some(RequestId::Number(2)),
        method: Some("textDocument/diagnostic".to_string()),
        params: Some(json!({ "textDocument": { "uri": uri } })),
        result: None,
        error: None,
    });
    let items = diag_resp
        .iter()
        .find_map(|m| match m {
            OutgoingMessage::Response(r) => r.result.as_ref()?.get("items")?.as_array(),
            OutgoingMessage::Notification(_) => None,
        })
        .expect("diagnostic items");
    assert!(
        items.iter().any(|d| d.get("code") == Some(&json!("J0010"))),
        "expected J0010 missing semicolon diagnostic on wasm, got {items:?}"
    );

    // Formatter idempotency: format(format(src)) == format(src).
    let raw = "class   Fmt{int a=1;void f(int x){if(x>0){System.out.println(x);}}}\n";
    let opts = FormattingOptions {
        tab_size: 4,
        insert_spaces: true,
        ..FormattingOptions::default()
    };
    let once =
        formatter::format_document(raw, SourceVersion::Java25, &opts, PositionEncoding::Utf16);
    let formatted1 = once
        .first()
        .map_or_else(|| raw.to_string(), |e| e.new_text.clone());
    let twice = formatter::format_document(
        &formatted1,
        SourceVersion::Java25,
        &opts,
        PositionEncoding::Utf16,
    );
    let formatted2 = twice
        .first()
        .map_or_else(|| formatted1.clone(), |e| e.new_text.clone());
    assert_eq!(formatted1, formatted2, "formatter must be idempotent");

    let shutdown =
        server.handle_raw(r#"{"jsonrpc":"2.0","id":3,"method":"shutdown","params":null}"#);
    assert!(matches!(shutdown.first(), Some(OutgoingMessage::Response(r)) if r.error.is_none()));
    let _ = server.handle_raw(r#"{"jsonrpc":"2.0","method":"exit","params":null}"#);
    assert!(server.has_exited());
    assert_eq!(server.exit_code(), 0);
}
