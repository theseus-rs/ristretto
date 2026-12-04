# Ristretto jlink

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jlink.svg)](https://crates.io/crates/ristretto_jlink)
[![License](https://img.shields.io/crates/l/ristretto_jlink)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jlink` provides a pure-Rust, Java compliant `jlink` custom runtime image linker both
as a reusable library (`#![forbid(unsafe_code)]`) and as an OpenJDK-compatible `jlink` command-line
tool.

## CLI

```shell
cargo install ristretto_jlink
jlink \
  --module-path "$JAVA_HOME/jmods" \
  --add-modules java.base,java.logging \
  --strip-debug \
  --compress=zip-6 \
  --no-header-files \
  --no-man-pages \
  --output ./custom-jre
```

Supports standard OpenJDK `jlink` options including `-p`/`--module-path`, `--add-modules`
(including `ALL-MODULE-PATH`), `--limit-modules`, `--bind-services`, `--suggest-providers`,
`--output`, `--launcher`, `--compress` (`zip-0`..`zip-9` and legacy `0`/`1`/`2`), `-G`/`--strip-debug`,
`--strip-java-debug-attributes`, `--no-header-files`, `--no-man-pages`, `--exclude-jmod-section`,
`--strip-native-commands`, `--exclude-files`, `--exclude-resources`, `--include-locales`,
`--add-options`, `--vendor-version`, `--vendor-bug-url`, `--vendor-vm-bug-url`,
`--dedup-legal-notices`, `--disable-plugin`, `--list-plugins`, `--endian`,
`--ignore-signing-information`, `--save-opts`, `-v`/`--verbose`, `-h`/`--help`/`-?`, `--version`,
and `@argfile`.

## Library

```rust,no_run
use ristretto_jimage::Compression;
use ristretto_jlink::{ImageLinker, JlinkBuilder};

let options = JlinkBuilder::new()
    .module_path("/path/to/jdk/jmods")
    .add_modules(["java.base", "java.logging"])
    .strip_debug(true)
    .compression(Compression::ZIP_DEFAULT)
    .no_header_files(true)
    .no_man_pages(true)
    .output("./custom-jre")
    .build()?;

let report = ImageLinker::new(options).link()?;
println!(
    "Linked {} modules ({} JImage resources) into {}",
    report.modules.len(),
    report.jimage_resources,
    report.output_dir.display(),
);
# Ok::<(), ristretto_jlink::Error>(())
```
