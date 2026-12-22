//! Multi-phase parallel semantic analyzer (Enter -> Resolve Headers -> Hierarchy/Bridges ->
//! Parallel Body Type-Checking -> Control Flow).

pub mod check;
pub mod const_eval;
pub mod enter;
pub mod env;
pub mod flow;
pub mod hierarchy_check;
pub mod inspections;
mod pipeline;

pub use env::{
    BridgeMethod, ClassKind, ClassSymbol, FieldSymbol, FunctionalTarget, ImportScope,
    MethodRefKind, MethodRefTarget, MethodResolution, MethodSymbol, RecordCompSymbol, Resolution,
    SymbolTable, TypeParamSymbol, UnitSema,
};
pub use pipeline::{SemanticResult, analyze, analyze_with_options};
pub(crate) use pipeline::{
    analyze_configured, analyze_headers_configured, apply_anon_super_overrides, check_single_unit,
};
