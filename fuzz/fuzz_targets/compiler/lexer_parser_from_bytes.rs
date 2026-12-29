#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_compiler::diagnostic::{render_annotated, render_classic};
use ristretto_compiler::lexer::lex;
use ristretto_compiler::parser::parse;
use ristretto_compiler::{DiagnosticBag, FileId, SourceFile, SourceVersion};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if text.len() > 32 * 1024 {
        return;
    }
    for version in [
        SourceVersion::Java8,
        SourceVersion::Java17,
        SourceVersion::Java25,
    ] {
        let mut bag = DiagnosticBag::new();
        let tokens = lex(FileId(0), &text, version, &mut bag);
        let _unit = parse(FileId(0), &text, &tokens, version, &mut bag);
        let sf = SourceFile::new(FileId(0), "Fuzz.java", text.as_ref());
        let classic = render_classic(bag.items(), std::slice::from_ref(&sf));
        let annotated = render_annotated(bag.items(), &[sf], false);
        for diag in bag.items() {
            debug_assert!(!diag.message.contains("<error>"));
        }
        if !text.contains("<error>") {
            debug_assert!(!classic.contains("<error>"));
            debug_assert!(!annotated.contains("<error>"));
        }
    }
});
