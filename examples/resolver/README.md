# Dependency Resolver Example

Demonstrates asynchronously resolving a Maven dependency graph and optionally downloading all
selected artifacts using [`ristretto_resolver`](../../ristretto_resolver).

By default, the example resolves `org.springframework.boot:spring-boot-starter-web:3.5.4` from
Maven Central and prints its complete annotated dependency tree.

## What It Demonstrates

- Configuring a `Resolver` with `Resolver::builder`, custom repository lists (`RemoteRepository`),
  and offline mode (`offline(true)`)
- Creating a `ResolutionRequest` from an `ArtifactCoordinate`
- Traversing the annotated dependency graph (`Resolution::roots`, `Resolution::nodes`,
  `Resolution::edges`) with cycle protection to render a dependency tree showing each node's scope
  and mediation status
- Reporting non-fatal `Resolution::diagnostics` and download diagnostics
- Materializing every selected artifact to disk with `Resolver::download` and `FileDestination`

## CLI Options

```text
Usage: resolver [OPTIONS]

Options:
  --spring-boot-version <VERSION>  Spring Boot version (default: 3.5.4)
  --local-m2                       Prefer ~/.m2/repository, then Maven Central
  --local-m2-only                  Resolve only from ~/.m2/repository in offline mode
  --download-to <DIRECTORY>        Download every selected artifact
  -h, --help                       Print this help
```

## Running the Example

Resolve from Maven Central (requires network access):

```shell
cargo run -p resolver
```

Resolve a specific Spring Boot version:

```shell
cargo run -p resolver -- --spring-boot-version 3.5.4
```

Prefer artifacts already present in `~/.m2/repository`, falling back to Maven Central for anything
missing:

```shell
cargo run -p resolver -- --local-m2
```

Resolve strictly offline using only `~/.m2/repository`:

```shell
cargo run -p resolver -- --local-m2-only
```

Download every selected JAR into a target directory after printing the tree:

```shell
cargo run -p resolver -- --download-to target/spring-boot-jars
```

## Expected Output

```text
Spring Boot 3.5.4 dependency tree
└── org.springframework.boot:spring-boot-starter-web:jar:3.5.4 [Compile, Selected]
    ├── org.springframework.boot:spring-boot-starter:jar:3.5.4 [Compile, Selected]
    │   ├── org.springframework.boot:spring-boot:jar:3.5.4 [Compile, Selected]
    │   │   ├── org.springframework:spring-core:jar:6.2.9 [Compile, Selected]
    ...
    └── org.springframework:spring-webmvc:jar:6.2.9 [Compile, Selected]
        ...
```

When `--download-to <DIRECTORY>` is provided, the example also prints a download summary:

```text
Downloaded <N> selected artifacts to <DIRECTORY>
```

## Running the Tests

The integration test queries Maven Central and is marked `#[ignore = "requires network access"]`:

```shell
cargo test -p resolver -- --ignored
```

## Notes

- `--local-m2` and `--local-m2-only` locate the local Maven repository via `$HOME/.m2/repository`
  and return a configuration error if `HOME` is unset or that directory does not exist.
- On WebAssembly (`wasm`) targets, `src/main.rs` compiles to a no-op stub because
  `ristretto_resolver` does not bundle a built-in network transport on WASM and expects callers to
  register a custom `Transport`.
