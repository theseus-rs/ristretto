# Ristretto ClassLoader

[![Documentation](https://docs.rs/ristretto_classloader/badge.svg)](https://docs.rs/ristretto_classloader)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_classloader.svg)](https://crates.io/crates/ristretto_classloader)
[![License](https://img.shields.io/crates/l/ristretto_classloader)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

Implementation of a [JVM Class Loader](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html)
that is used to load Java classes. Classes can be loaded from the file system, memory, or a URL;
JARs, JMODs, and JImage modules are supported. Loaded classes compute flat, packed instance and
array layouts allocated directly on `ristretto_gc`'s Generational Immix heap. A runtime Java class
loader can be created from any LTS version of [AWS Corretto](https://github.com/corretto) (Java 8,
11, 17, 21, and 25); the runtime class loader will download and install the requested version of
Corretto and create a class loader that can be used to load Java classes.

The AWS Corretto runtime is cached in the following directory:

- Unix: `$HOME/.ristretto/<os>-<arch>/<version>`
- Windows: `%USERPROFILE%\.ristretto\<os>-<arch>\<version>`

# Examples

```rust,no_run
use ristretto_classloader::{JavaStr, Result, runtime};

#[tokio::main]
async fn main() -> Result<()> {
    let (_java_home, java_version, class_loader) = runtime::version_class_loader("21").await?;
    let class_name = "java.util.HashMap";
    println!("Loading {class_name} from Java runtime {java_version}");
    let class = class_loader.load(JavaStr::try_from_str(class_name)?).await?;
    println!("{class:?}");
    Ok(())
}
```

Classes can also be retained and loaded entirely in memory:

```rust,no_run
use ristretto_classloader::{ClassLoader, ClassPath, ClassPathEntry, JavaStr, Memory, Result};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let class_bytes = std::fs::read("HelloWorld.class")?;
    let memory = Memory::new("memory");
    memory.add_class(&class_bytes).await?;
    let class_path = ClassPath::new(vec![ClassPathEntry::Memory(memory)]);
    let class_loader = ClassLoader::new("memory", class_path);
    let class = class_loader.load(JavaStr::try_from_str("HelloWorld")?).await?;
    println!("{class:?}");
    Ok(())
}
```

## Feature flags

`ristretto_classloader` uses feature flags to address compile time and binary size uses.

The following features are available:

| Name                       | Description                                    | Default? |
|----------------------------|------------------------------------------------|----------|
| `tls-native-tls`           | Enables Native TLS support                     | No       |
| `tls-rustls-aws-lc-rs`     | Enables Rustls with the AWS-LC crypto provider | No       |
| `tls-rustls-ring`          | Enables Rustls with the Ring crypto provider   | Yes      |
| `url`                      | Enables URL class path entries on native hosts | No       |

The TLS backend features are alternatives. To select a non-default backend without compiling Ring,
disable default features and enable `tls-native-tls` or `tls-rustls-aws-lc-rs`.
