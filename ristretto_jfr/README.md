# Ristretto JFR

[![Documentation](https://docs.rs/ristretto_jfr/badge.svg)](https://docs.rs/ristretto_jfr)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jfr.svg)](https://crates.io/crates/ristretto_jfr)
[![License](https://img.shields.io/crates/l/ristretto_jfr)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jfr` provides a pure-Rust Java Flight Recorder (JFR) v2 binary recording reader,
metadata and constant-pool decoder, `.jfc` configuration editor, recording scrubber/splitter/assembler,
and OpenJDK-compatible `jfr` command-line utility both as a reusable Rust library and as a CLI.

## CLI

```shell
cargo install ristretto_jfr
jfr summary recording.jfr
jfr print --events 'jdk.JVMInformation,jdk.ActiveRecording' recording.jfr
jfr print --json --stack-depth 10 recording.jfr
jfr print --xml --categories 'Java Application' recording.jfr
jfr metadata --events 'jdk.Thread*' recording.jfr
jfr view hot-methods recording.jfr
jfr view events-by-count recording.jfr
jfr scrub --exclude-events 'jdk.InitialEnvironmentVariable' recording.jfr scrubbed.jfr
jfr disassemble --max-chunks 2 --output ./chunks recording.jfr
jfr assemble ./chunks combined.jfr
jfr configure gc=high method-profiling=high --output high.jfc
```

Supports all standard OpenJDK `jfr` subcommands (`print`, `summary`, `metadata`, `assemble`,
`disassemble`, `scrub`, `view`, `configure`, `version`, and `help`).

## Library

```rust,no_run
use ristretto_jfr::{EventFilter, OutputFormat, PrintOptions, Recording, format_summary, summarize};

let recording = Recording::open("recording.jfr")?;
let summary = summarize(&recording)?;
println!("{}", format_summary(&summary));

for event in recording.events()? {
    println!("{} ({} bytes)", event.type_name, event.byte_size);
}

let mut out = String::new();
let options = PrintOptions {
    format: OutputFormat::Json,
    exact: false,
    stack_depth: 5,
    filter: EventFilter::default(),
};
ristretto_jfr::format_events(&recording, &options, &mut out)?;
# Ok::<(), ristretto_jfr::Error>(())
```
