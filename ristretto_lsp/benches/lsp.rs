//! Criterion benchmarks for `ristretto_lsp` on a realistic 100-file multi-package Java workspace:
//! keystroke `didChange` + incremental diagnostics, completion, hover, go-to-definition,
//! find-references, and workspace symbol search.

use criterion::{Criterion, criterion_group, criterion_main};
use ristretto_compiler::{ClassPathIndex, CompilerOptions, SourceVersion, TargetVersion};
use ristretto_lsp::{LspConfig, LspServer, OutgoingMessage};
use serde_json::json;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

fn send_request(server: &mut LspServer, id: i64, method: &str, params: &serde_json::Value) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    let messages = server.handle_raw(&payload);
    let has_response = messages
        .into_iter()
        .any(|m| matches!(m, OutgoingMessage::Response(r) if r.error.is_none()));
    assert!(has_response, "LSP request {method} failed");
}

fn send_notification(server: &mut LspServer, method: &str, params: &serde_json::Value) -> usize {
    let payload = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
    .to_string();
    server.handle_raw(&payload).len()
}

fn build_workspace_server() -> LspServer {
    let opts = CompilerOptions {
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let cp = Arc::new(ClassPathIndex::empty());
    let mut server = LspServer::with_classpath(opts, cp, LspConfig::default());
    send_request(&mut server, 1, "initialize", &json!({ "capabilities": {} }));
    let _ = send_notification(&mut server, "initialized", &json!({}));

    // Populate 100 interconnected Java files across 10 packages.
    for pkg in 0..10 {
        for idx in 0..10 {
            let class_num = pkg * 10 + idx;
            let uri = format!("file:///workspace/src/p{pkg}/Service{class_num}.java");
            let dep_import = if class_num > 0 {
                let prev = class_num - 1;
                let prev_pkg = prev / 10;
                format!("import p{prev_pkg}.Service{prev};\n")
            } else {
                String::new()
            };
            let dep_field = if class_num > 0 {
                let prev = class_num - 1;
                format!("    private Service{prev} upstream;\n")
            } else {
                String::new()
            };
            let text = format!(
                "package p{pkg};\n{dep_import}public class Service{class_num} {{\n{dep_field}\
                 \x20   public int compute(int x) {{ return helper(x) + {class_num}; }}\n\
                 \x20   public int helper(int v) {{ return v * 2 + 1; }}\n\
                 }}\n"
            );
            let _ = send_notification(
                &mut server,
                "textDocument/didOpen",
                &json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": "java",
                        "version": 1,
                        "text": text,
                    }
                }),
            );
        }
    }
    server
}

fn bench_lsp(criterion: &mut Criterion) {
    let mut server = build_workspace_server();
    let hot_uri = "file:///workspace/src/p9/Service99.java";
    let mut version = 2i64;
    let mut req_id = 100i64;

    let mut group = criterion.benchmark_group("ristretto_lsp/workspace_100_files");

    group.bench_function("did_change_incremental_diagnostics", |b| {
        let mut toggle = false;
        b.iter(|| {
            toggle = !toggle;
            version += 1;
            let delta = if toggle { 1 } else { 2 };
            let text = format!(
                "package p9;\nimport p9.Service98;\npublic class Service99 {{\n\
                 \x20   private Service98 upstream;\n\
                 \x20   public int compute(int x) {{ return helper(x) + {delta}; }}\n\
                 \x20   public int helper(int v) {{ return v * 2 + 1; }}\n\
                 }}\n"
            );
            let count = send_notification(
                &mut server,
                "textDocument/didChange",
                &json!({
                    "textDocument": { "uri": hot_uri, "version": version },
                    "contentChanges": [{ "text": text }],
                }),
            );
            black_box(count)
        });
    });

    group.bench_function("hover_on_method", |b| {
        b.iter(|| {
            req_id += 1;
            send_request(
                &mut server,
                req_id,
                "textDocument/hover",
                &json!({
                    "textDocument": { "uri": hot_uri },
                    "position": { "line": 4, "character": 38 },
                }),
            );
        });
    });

    group.bench_function("goto_definition", |b| {
        b.iter(|| {
            req_id += 1;
            send_request(
                &mut server,
                req_id,
                "textDocument/definition",
                &json!({
                    "textDocument": { "uri": hot_uri },
                    "position": { "line": 4, "character": 38 },
                }),
            );
        });
    });

    group.bench_function("completion_member", |b| {
        b.iter(|| {
            req_id += 1;
            send_request(
                &mut server,
                req_id,
                "textDocument/completion",
                &json!({
                    "textDocument": { "uri": hot_uri },
                    "position": { "line": 4, "character": 40 },
                }),
            );
        });
    });

    group.bench_function("workspace_symbol_query", |b| {
        b.iter(|| {
            req_id += 1;
            send_request(
                &mut server,
                req_id,
                "workspace/symbol",
                &json!({ "query": "Service5" }),
            );
        });
    });

    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_lsp
}
criterion_main!(benches);
