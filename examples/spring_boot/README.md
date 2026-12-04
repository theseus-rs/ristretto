# Spring Boot + PostgreSQL 19.0.0 Showcase

An end-to-end showcase running a **Spring Boot 4.2.0** REST API and a separate **Java HTTP client** concurrently in two isolated **Ristretto** JVMs (Java 25) inside a single Rust/Tokio process, backed by **PostgreSQL 19.0.0** via [`postgresql_embedded`](https://crates.io/crates/postgresql_embedded) — with no external JDK or Maven installation required.

## What It Demonstrates

1. **Embedded PostgreSQL 19.0.0 (`postgresql_embedded`)**: Downloads/reuses cached PostgreSQL 19.0.0 binaries and starts a fresh temporary database instance.
2. **Native POM & Dependency Resolution (`ristretto_pom` + `ristretto_resolver`)**: Reads [pom.xml](pom.xml) directly, resolves Spring Boot 4.2.0 (`spring-boot-starter-webmvc`, `spring-boot-starter-jdbc`, `org.postgresql:postgresql`), and caches artifacts locally.
3. **Embedded Java Compilation (`ristretto_javac::Compiler`)**: Compiles the Spring Boot server sources and the Java HTTP client sources under `src/main/java`.
4. **Concurrent Multi-VM Execution (`ristretto_vm::VM`)**:
   - **Server VM (`[server]`)**: Runs Spring Boot with embedded Tomcat and `JdbcClient` against PostgreSQL 19.0.0, serving `/api/tasks` CRUD endpoints (`POST`, `GET`, `PUT`, `DELETE`).
   - **Client VM (`[client]`)**: Runs an isolated second Ristretto VM using `java.net.http.HttpClient` to exercise every CRUD operation and verify `404` handling.
5. **Live Prefixed Output & Clean Shutdown**: Streams both VMs' `stdout` and `stderr` live with `[server]` and `[client]` prefixes, then gracefully closes the Spring context and stops PostgreSQL.

## Usage

Run the full showcase:

```shell
cargo run --release -p spring_boot
```

Pass optional flags after `--` (for example, `cargo run --release -p spring_boot -- --port 8080`):

```text
--port <PORT>            HTTP port for Spring Boot (default: auto-selected free port)
--cache-dir <DIRECTORY>  Persistent Maven artifact cache directory
--local-m2               Prefer ~/.m2/repository before Maven Central
--offline                Resolve Maven dependencies offline from local caches only
--interpreted            Run the Ristretto VMs in interpreted mode instead of JIT
-h, --help               Print help
```

`--local-m2` locates the user home directory from `HOME`, then `USERPROFILE` (Windows), and finally
the platform home directory fallback (`dirs::home_dir()`).

Run the offline unit tests:

```shell
cargo test -p spring_boot
```

Run the ignored end-to-end integration test:

```shell
cargo test --profile release-tests -p spring_boot -- --ignored --nocapture
```

> **WebAssembly note:** On `wasm` targets, `spring_boot` compiles to a no-op stub so workspace
> WebAssembly checks succeed (`postgresql_embedded` targets native hosts and `ristretto_resolver`
> requires a custom `Transport` on WebAssembly).
