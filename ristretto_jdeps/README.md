# Ristretto jdeps

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jdeps.svg)](https://crates.io/crates/ristretto_jdeps)
[![License](https://img.shields.io/crates/l/ristretto_jdeps)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jdeps` provides a Java compliant `jdeps` static bytecode dependency analyzer both as a
reusable, WebAssembly-compatible Rust library and as an OpenJDK-compatible `jdeps` command-line
program.

## CLI

```shell
cargo install ristretto_jdeps
jdeps -v app.jar
jdeps --print-module-deps --ignore-missing-deps app.jar
jdeps -jdkinternals app.jar
```

Supports standard OpenJDK `jdeps` options including `-s`/`-summary`, `-v`/`-verbose`,
`-verbose:package`, `-verbose:class`, `-P`/`-profile`, `-R`/`-recursive`/`--recursive`,
`-apionly`/`--api-only`, `-jdkinternals`/`--jdk-internals`,
`-cp`/`-classpath`/`-class-path`/`--class-path`, `--module-path`, `--upgrade-module-path`,
`--system`, `--add-modules`, `-m`/`--module`, `--multi-release`, `-p`/`-package`/`--package`,
`-e`/`-regex`/`--regex`, `--require`, `-f`/`-filter`, `-filter:package`, `-filter:archive`,
`-filter:module`, `-filter:none`, `-include`, `--missing-deps`, `--ignore-missing-deps`,
`--list-deps`, `--list-reduced-deps`, `--print-module-deps`, `--generate-module-info`,
`--generate-open-module`, `-dotoutput`/`--dot-output`, `--check`, `-q`/`-quiet`, `-I`/`--inverse`,
`-J<vm-option>`, and `@argfile`.

## Library

```rust,no_run
use ristretto_jdeps::{AnalysisOptions, Verbosity, analyze_bytes, format_report};

let bytes = std::fs::read("HelloWorld.class")?;
let options = AnalysisOptions::default().with_verbosity(Verbosity::Verbose);
let report = analyze_bytes(&bytes, &options)?;
println!("{}", format_report(&report, &options));
# Ok::<(), ristretto_jdeps::Error>(())
```
