//! Fast, error-recovering recursive-descent + Pratt parser for Java 1.0–25.

mod decls;
mod engine;
mod exprs;
mod stmts;
mod types;

pub(crate) use engine::Parser;
pub use engine::parse;
