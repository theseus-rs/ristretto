#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use arbitrary::Arbitrary;
use ristretto_compiler::{ClassPathIndex, CompilerOptions, SourceVersion, TextRange, Workspace};
use std::path::Path;
use std::sync::{Arc, OnceLock};

#[derive(Arbitrary, Debug)]
enum EditOp {
    SetA(String),
    SetB(String),
    RemoveB,
    QueryAt(u16),
}

fn empty_cp() -> Arc<ClassPathIndex> {
    static CP: OnceLock<Arc<ClassPathIndex>> = OnceLock::new();
    Arc::clone(CP.get_or_init(|| Arc::new(ClassPathIndex::empty())))
}

fuzz_target!(|ops: Vec<EditOp>| {
    let mut opts = CompilerOptions {
        source_version: SourceVersion::Java25,
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    opts.lint.enable_ide_inspections();
    let mut ws = Workspace::with_classpath(opts, empty_cp());
    ws.set_file("A.java", "class A { int x = 1; }\n");

    for op in ops.into_iter().take(16) {
        match op {
            EditOp::SetA(text) if text.len() <= 4096 => {
                ws.set_file("A.java", text);
            }
            EditOp::SetB(text) if text.len() <= 4096 => {
                ws.set_file("B.java", text);
            }
            EditOp::RemoveB => {
                ws.remove_file(Path::new("B.java"));
            }
            EditOp::QueryAt(pos) => {
                let analysis = ws.analysis();
                if let Some(fid) = analysis.file_id(Path::new("A.java")) {
                    let text_len = analysis.file(fid).map_or(0, |f| f.text.len());
                    let off = u32::from(pos).min(u32::try_from(text_len).unwrap_or(0));
                    let _ = analysis.diagnostics(fid);
                    let _ = analysis.hover_at(fid, off);
                    let _ = analysis.definition_at(fid, off);
                    let _ = analysis.completions_at(fid, off);
                    let _ = analysis.semantic_tokens(fid);
                    let actions = analysis.code_actions_in_range(
                        fid,
                        TextRange::new(0, u32::try_from(text_len).unwrap_or(0)),
                    );
                    for action in actions {
                        for edit in action.edits {
                            if let Some(sf) = analysis.file(edit.span.file) {
                                let s = edit.span.range.start as usize;
                                let e = edit.span.range.end as usize;
                                assert!(s <= e && e <= sf.text.len());
                                assert!(sf.text.is_char_boundary(s) && sf.text.is_char_boundary(e));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
});
