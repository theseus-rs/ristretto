#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion,
};
use std::ffi::OsString;
use std::sync::{Arc, OnceLock};

fn empty_cp() -> Arc<ClassPathIndex> {
    static CP: OnceLock<Arc<ClassPathIndex>> = OnceLock::new();
    Arc::clone(CP.get_or_init(|| Arc::new(ClassPathIndex::empty())))
}

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let args: Vec<OsString> = text.split_whitespace().map(OsString::from).collect();
        let _ = ristretto_javadoc::split_vm_options(&args);

        // Also fuzz Javadoc doc-comment & HTML tag lexing/parsing inside a Java compilation unit.
        let safe_doc = text.replace("*/", "* /");
        let source = format!("/**\n{safe_doc}\n*/\npublic class DocFuzz {{}}\n");
        let compiler = Compiler::with_classpath(
            CompilerOptions {
                source_version: SourceVersion::Java25,
                error_format: ErrorFormat::Classic,
                color_mode: ColorMode::Never,
                use_default_class_path: false,
                ..CompilerOptions::default()
            },
            empty_cp(),
        );
        let _ = compiler.compile_sources(&[SourceUnit::new("DocFuzz.java", source.as_str())]);
    }
});
