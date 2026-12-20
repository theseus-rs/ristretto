#[path = "integration/analyzer.rs"]
mod analyzer;

#[cfg(feature = "cli")]
#[path = "integration/cli.rs"]
mod cli;
