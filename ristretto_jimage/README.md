# Ristretto JImage

[![Documentation](https://docs.rs/ristretto_jimage/badge.svg)](https://docs.rs/ristretto_jimage)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jimage.svg)](https://crates.io/crates/ristretto_jimage)
[![License](https://img.shields.io/crates/l/ristretto_jimage)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jimage` provides a Java compliant `JImage` (`lib/modules`) reader, writer, compression
engine, and `jimage` command-line utility both as a reusable Rust library and as an
OpenJDK-compatible CLI.

## CLI

```shell
cargo install ristretto_jimage
jimage info $JAVA_HOME/lib/modules
jimage list --verbose --include='/java.base/java/lang/Obj*.class' $JAVA_HOME/lib/modules
jimage extract --dir=./extracted $JAVA_HOME/lib/modules
jimage verify $JAVA_HOME/lib/modules
```

Supports all standard OpenJDK `jimage` subcommands (`extract`, `info`, `list`, `verify`) and
options (`--dir`, `--include` with glob/regex pattern lists, `--verbose`, `--help`, `-h`, `-?`,
`--version`, `--full-version`, `-J<vm-option>`, and `@argfile`).

## Library

```rust,no_run
use ristretto_jimage::{Compression, Endian, Image, ImageWriter};
use std::path::Path;

// Write an OpenJDK-compatible JImage (uncompressed or ZIP-compressed)
let mut writer = ImageWriter::new()
    .endian(Endian::Little)
    .compression(Compression::zip(6)?);
writer.add_resource("/my.mod/hello/World.txt", b"hello".to_vec())?;
writer.write_to_file(Path::new("modules"))?;

// Read resources back (transparently decompressing ZIP resources)
let image = Image::from_file(Path::new("modules"))?;
println!("{}", image.info());
let resource = image.get_resource("/my.mod/hello/World.txt")?;
assert_eq!(resource.data(), b"hello");
# Ok::<(), ristretto_jimage::Error>(())
```
