#[cfg(not(target_family = "wasm"))]
#[path = "utilities/jar.rs"]
mod jar;

#[path = "integration/annotation_syntax.rs"]
mod annotation_syntax;

#[path = "integration/bootstrap_method_validation.rs"]
mod bootstrap_method_validation;

#[path = "integration/class_only_metadata.rs"]
mod class_only_metadata;

#[path = "integration/class_tests.rs"]
mod class_tests;

#[path = "integration/code_metadata_offsets.rs"]
mod code_metadata_offsets;

#[path = "integration/constructor_exception_handlers.rs"]
mod constructor_exception_handlers;

#[path = "integration/exception_table_boundaries.rs"]
mod exception_table_boundaries;

#[path = "integration/fast_path_anchors.rs"]
mod fast_path_anchors;

#[path = "integration/inner_classes_validation.rs"]
mod inner_classes_validation;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/jar_tests.rs"]
mod jar_tests;

#[path = "integration/java6_stack_map_fallback.rs"]
mod java6_stack_map_fallback;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/java8_runtime_test.rs"]
mod java8_runtime_test;

#[path = "integration/local_analysis.rs"]
mod local_analysis;

#[path = "integration/member_access_policy.rs"]
mod member_access_policy;

#[path = "integration/modified_utf8_decoding.rs"]
mod modified_utf8_decoding;

#[path = "integration/module_attributes.rs"]
mod module_attributes;

#[path = "integration/module_names.rs"]
mod module_names;

#[path = "integration/parser_regressions.rs"]
mod parser_regressions;

#[path = "integration/signed_offsets.rs"]
mod signed_offsets;

#[path = "integration/spec_regressions.rs"]
mod spec_regressions;

#[path = "integration/stack_analysis.rs"]
mod stack_analysis;

#[path = "integration/verifier_java_identity.rs"]
mod verifier_java_identity;

#[path = "integration/verifier_tests.rs"]
mod verifier_tests;

#[path = "integration/wide_branch_offsets.rs"]
mod wide_branch_offsets;
