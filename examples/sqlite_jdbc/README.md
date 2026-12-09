# SQLite JDBC CRUD Example (`sqlite_jdbc`)

Demonstrates running the real [`org.xerial:sqlite-jdbc`](https://github.com/xerial/sqlite-jdbc)
native JNI JDBC driver inside an embedded [`ristretto_vm`](../../ristretto_vm) JVM to perform
in-memory (`jdbc:sqlite::memory:`) SQLite CRUD operations (`CREATE TABLE`, `INSERT`, `SELECT`,
`UPDATE`, `DELETE`) — with no external JDK or Maven installation required.

## What It Demonstrates

1. **Maven Dependency Resolution (`ristretto_resolver`)**: Reads [`pom.xml`](pom.xml) and resolves
   `org.xerial:sqlite-jdbc` (which bundles platform native SQLite JNI libraries) and `slf4j-nop`.
2. **Embedded Java Compilation (`ristretto_javac`)**: Compiles [`SqliteCrud.java`](SqliteCrud.java)
   against the resolved JDBC classpath.
3. **Real-World JNI Execution (`ristretto_vm`)**: Boots Ristretto with
   `--enable-native-access=ALL-UNNAMED`, lets `sqlite-jdbc` extract and `System.load(...)` its
   native SQLite shared library, and executes prepared-statement CRUD operations via standard JDBC.

## Usage

From the workspace root:

```shell
cargo run --release -p sqlite_jdbc
```

Optional CLI flags (pass after `--`):

```text
--cache-dir <DIRECTORY>  Persistent Maven artifact cache directory
--local-m2               Prefer ~/.m2/repository before Maven Central
--offline                Resolve Maven dependencies offline from local caches only
--interpreted            Run the Ristretto VM in interpreted mode instead of JIT
-h, --help               Print help
```

## Running the Tests

The end-to-end integration test downloads `sqlite-jdbc` from Maven Central (cached locally) and is
marked `#[ignore = "requires network access"]`:

```shell
cargo test --profile release-tests -p sqlite_jdbc -- --ignored --nocapture
```

> **WebAssembly note:** On `wasm` targets, `sqlite_jdbc` compiles to a no-op stub because
> `sqlite-jdbc` loads a native JNI shared library and `ristretto_resolver` requires a custom
> `Transport` on WebAssembly.
