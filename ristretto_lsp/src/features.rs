//! LSP 3.17 language feature providers backed by `ristretto_compiler::Analysis`.

pub mod code_action;
pub mod code_lens;
pub mod common;
pub mod completion;
pub mod diagnostics;
pub mod folding;
pub mod hierarchy;
pub mod hover;
pub mod inlay_hints;
pub mod navigation;
pub mod rename;
pub mod semantic;
pub mod signature;
pub mod symbols;

pub use common::{
    extract_javadoc, format_internal_name, ident_range_at, is_implicit_java_lang,
    short_type_display, span_to_location,
};
