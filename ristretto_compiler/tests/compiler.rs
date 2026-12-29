//! Single-binary comprehensive clean-room integration test suite for `ristretto_compiler`.
//!
//! All integration tests live as submodules of this single crate root so Cargo compiles and links
//! only ONE test binary for fast builds while sharing a cached JDK `ClassPathIndex`.
//!
//! # Module Organization
//!
//! - [`harness`]: Shared cached classpath index, exact multi-line `classic`/`annotated` error verifiers,
//!   and `OpenJDK` differential oracle helpers.
//! - [`errors_lexer`]: Lexical errors (`J0001` / `DiagnosticCode::LEX`).
//! - [`errors_parser`]: Syntax & literal decode errors (`J0002` / `DiagnosticCode::SYNTAX`).
//! - [`errors_versions`]: Language version gates (`J0003` / `DiagnosticCode::VERSION`) and
//!   `--release` `ct.sym` API gates.
//! - [`errors_names`]: Symbol resolution, duplicates, static access, and inheritance cycles
//!   (`J0100` `UNRESOLVED`, `J0101` `DUPLICATE`, `J0102` `ACCESS`, `J0103` `CYCLE`).
//! - [`errors_types`]: Type mismatches, conversions, numeric bounds, and operator typing
//!   (`J0200` / `DiagnosticCode::TYPE_MISMATCH`).
//! - [`errors_overload`]: Method/constructor overload resolution & method reference errors
//!   (`J0201` / `DiagnosticCode::OVERLOAD`).
//! - [`errors_hierarchy`]: Modifiers, overrides, abstract classes, sealed types, and
//!   `@FunctionalInterface` (`J0202` `OVERRIDE`, `J0203` `MODIFIER`, `J0204` `HIERARCHY`).
//! - [`errors_flow`]: Final-variable flow, reachability/missing return, checked exception /
//!   warning / general diagnostic codes, and multi-line renderer edge cases
//!   (`J0300` `FLOW`, `J0301` `REACHABILITY`, `J0302` `EXCEPTION`, `J0400` `WARNING`,
//!   `J0999` `GENERAL`).
//! - [`errors_options`]: CLI option parsing, `@argfile` expansion, `--release` validation,
//!   I/O failures, and annotation-processing guard errors (`Error::*`).
//! - [`edge_cases`]: Exhaustive clean-room positive & boundary edge cases across Java 1.4–25.
//! - [`oracle_positive`]: Layer 1 differential bytecode verification & runtime execution parity.
//! - [`oracle_negative`]: Layer 2 differential compile-fail parity against host `OpenJDK` 25 `javac`
//!   with exact multi-line `classic` and `annotated` verification.
//! - [`oracle_corpus`]: Layer 3 real-world JDK 25 `java.xml` & JLS conformance corpus compilation.
//! - [`semantics_and_codegen`]: Targeted semantic, flow, codegen, options, and driver conformance tests.
//! - [`workspace_lsp`]: Layer 4 incremental LSP `Workspace` & `Analysis` query tests.
//! - [`matrix`]: Independent language matrices, compiler API checks and JVM verification.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    reason = "comprehensive compiler test suite asserts exact diagnostics and bytecode parity"
)]

#[path = "compiler/abi_parity.rs"]
mod abi_parity;
#[path = "compiler/accuracy_parity.rs"]
mod accuracy_parity;
#[path = "compiler/bytecode_shapes.rs"]
mod bytecode_shapes;
#[path = "compiler/cascade_budget.rs"]
mod cascade_budget;
#[path = "compiler/coverage_api.rs"]
mod coverage_api;
#[path = "compiler/coverage_codegen_deep.rs"]
mod coverage_codegen_deep;
#[path = "compiler/coverage_final_96pct.rs"]
mod coverage_final_96pct;
#[path = "compiler/coverage_final_codegen.rs"]
mod coverage_final_codegen;
#[path = "compiler/coverage_final_deep_polish.rs"]
mod coverage_final_deep_polish;
#[path = "compiler/coverage_final_infra.rs"]
mod coverage_final_infra;
#[path = "compiler/coverage_final_sema_check.rs"]
mod coverage_final_sema_check;
#[path = "compiler/coverage_final_sema_env_flow.rs"]
mod coverage_final_sema_env_flow;
#[path = "compiler/coverage_final_types_classpath.rs"]
mod coverage_final_types_classpath;
#[path = "compiler/coverage_infra_deep.rs"]
mod coverage_infra_deep;
#[path = "compiler/coverage_sema_codegen.rs"]
mod coverage_sema_codegen;
#[path = "compiler/coverage_sema_deep.rs"]
mod coverage_sema_deep;
#[path = "compiler/coverage_stage2.rs"]
mod coverage_stage2;
#[path = "compiler/coverage_stage3.rs"]
mod coverage_stage3;
#[path = "compiler/diagnostic_ux.rs"]
mod diagnostic_ux;
#[path = "compiler/driver_review.rs"]
mod driver_review;
#[path = "compiler/edge_cases.rs"]
mod edge_cases;
#[path = "compiler/errors_flow.rs"]
mod errors_flow;
#[path = "compiler/errors_hierarchy.rs"]
mod errors_hierarchy;
#[path = "compiler/errors_lexer.rs"]
mod errors_lexer;
#[path = "compiler/errors_names.rs"]
mod errors_names;
#[path = "compiler/errors_options.rs"]
mod errors_options;
#[path = "compiler/errors_overload.rs"]
mod errors_overload;
#[path = "compiler/errors_parser.rs"]
mod errors_parser;
#[path = "compiler/errors_types.rs"]
mod errors_types;
#[path = "compiler/errors_versions.rs"]
mod errors_versions;
#[path = "compiler/flow_review.rs"]
mod flow_review;
#[path = "compiler/harness.rs"]
mod harness;
#[path = "compiler/inspections_and_diagnostics.rs"]
mod inspections_and_diagnostics;
#[path = "compiler/matrix.rs"]
mod matrix;
#[path = "compiler/oracle_corpus.rs"]
mod oracle_corpus;
#[path = "compiler/oracle_negative.rs"]
mod oracle_negative;
#[path = "compiler/oracle_positive.rs"]
mod oracle_positive;
#[path = "compiler/quickfix_roundtrip.rs"]
mod quickfix_roundtrip;
#[path = "compiler/regressions.rs"]
mod regressions;
#[path = "compiler/semantics_and_codegen.rs"]
mod semantics_and_codegen;
#[path = "compiler/semantics_review.rs"]
mod semantics_review;
#[path = "compiler/syntax_review.rs"]
mod syntax_review;
#[path = "compiler/workspace_lsp.rs"]
mod workspace_lsp;

#[path = "compiler/lsp_classpath_coverage.rs"]
mod lsp_classpath_coverage;
