//! Parallel JVM bytecode and `.class` file generator backed by `ristretto_classfile`.

pub mod code;
pub mod cp;
pub mod emit_body;
pub mod emit_class;
pub mod jni_header;
mod pipeline;
pub mod private_access;

pub use emit_class::EmittedClass;
pub use pipeline::{emit_all, emit_all_batches, emit_all_streaming};

// The declaration, constructor and every reader must agree, including when the
// class is an enclosing instance several levels up the lexical chain.
fn synthetic_field_name(
    class: &crate::sema::env::ClassSymbol,
    base: &'static str,
) -> std::borrow::Cow<'static, str> {
    let mut name = std::borrow::Cow::Borrowed(base);
    while class.fields.iter().any(|field| field.name == name.as_ref()) {
        name.to_mut().push('$');
    }
    name
}
