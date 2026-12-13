//! Canonical Java type representation, erasure, boxing, substitution, and JVM descriptors/signatures.

pub mod hierarchy;
pub mod inference;
mod model;

pub use model::{
    ClassType, Type, TypeArena, TypeArg, TypeArgs, TypeId, TypeVar, boxed_internal_name,
    boxed_internal_symbol, method_descriptor, unboxed_primitive, unboxed_primitive_sym,
};
