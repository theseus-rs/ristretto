#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use lsp_types::FormattingOptions;
use ristretto_compiler::{ClassPathIndex, CompilerOptions, SourceVersion};
use ristretto_lsp::{formatter, LspConfig, LspServer, PositionEncoding};
use std::sync::{Arc, OnceLock};

fn empty_cp() -> Arc<ClassPathIndex> {
    static CP: OnceLock<Arc<ClassPathIndex>> = OnceLock::new();
    Arc::clone(CP.get_or_init(|| Arc::new(ClassPathIndex::empty())))
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if text.len() > 8 * 1024 {
        return;
    }

    // 1. JSON-RPC raw dispatch must never panic on arbitrary input.
    let mut server = LspServer::with_classpath(
        CompilerOptions {
            source_version: SourceVersion::Java25,
            use_default_class_path: false,
            ..CompilerOptions::default()
        },
        empty_cp(),
        LspConfig {
            in_memory_only: true,
            ..LspConfig::default()
        },
    );
    let _ = server.handle_raw(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
    );
    let _ = server.handle_raw(&text);

    // 2. Formatter must never panic and must be idempotent: format(format(x)) == format(x).
    let opts = FormattingOptions {
        tab_size: 4,
        insert_spaces: true,
        ..FormattingOptions::default()
    };
    let once =
        formatter::format_document(&text, SourceVersion::Java25, &opts, PositionEncoding::Utf16);
    let f1 = once
        .first()
        .map_or_else(|| text.into_owned(), |e| e.new_text.clone());
    let twice =
        formatter::format_document(&f1, SourceVersion::Java25, &opts, PositionEncoding::Utf16);
    let f2 = twice
        .first()
        .map_or_else(|| f1.clone(), |e| e.new_text.clone());
    assert_eq!(f1, f2, "formatter idempotency violated");
});
