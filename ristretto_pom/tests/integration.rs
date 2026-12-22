#![cfg(not(target_family = "wasm"))]

#[path = "integration/builder_tests.rs"]
mod builder_tests;

#[path = "integration/comprehensive_pom.rs"]
mod comprehensive_pom;

#[path = "integration/fixture_examples.rs"]
mod fixture_examples;

#[path = "integration/integration_valid.rs"]
mod integration_valid;

#[path = "integration/model_semantics_tests.rs"]
mod model_semantics_tests;

#[path = "integration/round_trip_tests.rs"]
mod round_trip_tests;

#[path = "integration/serde_tests.rs"]
mod serde_tests;

#[path = "integration/type_conversion_tests.rs"]
mod type_conversion_tests;

#[path = "integration/validation_tests.rs"]
mod validation_tests;
