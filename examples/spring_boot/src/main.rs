//! End-to-end Spring Boot 4.2.0 + embedded PostgreSQL 19.0.0 showcase running on Ristretto.
//!
//! This example starts an embedded PostgreSQL 19.0.0 database with `postgresql_embedded`,
//! resolves Spring Boot dependencies directly from `pom.xml` with `ristretto_resolver`,
//! compiles both the server and client Java sources with `ristretto_javac::Compiler`, runs
//! Spring Boot and a Java `HttpClient` concurrently in two isolated `ristretto_vm::VM`
//! instances inside the same Tokio process, streams `[server]` and `[client]` output to
//! stdout/stderr, and shuts down cleanly.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::print_stdout,
        clippy::print_stderr,
        reason = "Showcase CLI writes progress and diagnostics to stdout and stderr"
    )
)]

#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(not(target_family = "wasm"))]
mod options;
#[cfg(not(target_family = "wasm"))]
mod stream;

#[cfg(not(target_family = "wasm"))]
use options::{Options, ParseOutcome};
#[cfg(not(target_family = "wasm"))]
use postgresql_embedded::{PostgreSQL, SettingsBuilder, VersionReq};
#[cfg(not(target_family = "wasm"))]
use ristretto_javac::Compiler;
#[cfg(not(target_family = "wasm"))]
use ristretto_resolver::{
    Error as ResolverError, FileCache, FileDestination, RemoteRepository, ResolutionRequest,
    Resolver,
};
#[cfg(not(target_family = "wasm"))]
use ristretto_vm::{ClassPath, ConfigurationBuilder, VM};
#[cfg(not(target_family = "wasm"))]
use std::env;
#[cfg(not(target_family = "wasm"))]
use std::error::Error;
#[cfg(not(target_family = "wasm"))]
use std::ffi::OsString;
#[cfg(not(target_family = "wasm"))]
use std::fs;
#[cfg(not(target_family = "wasm"))]
use std::io;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::sync::{Arc, Mutex as StdMutex};
#[cfg(not(target_family = "wasm"))]
use std::time::Duration;
#[cfg(not(target_family = "wasm"))]
use stream::PrefixedWriter;
#[cfg(not(target_family = "wasm"))]
use tokio::net::{TcpListener, TcpStream};
#[cfg(not(target_family = "wasm"))]
use tokio::sync::Mutex;
#[cfg(not(target_family = "wasm"))]
use tokio::time::{Instant, sleep};
#[cfg(not(target_family = "wasm"))]
use url::Url;

#[cfg(not(target_family = "wasm"))]
type ShowcaseResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

#[cfg(not(target_family = "wasm"))]
const POSTGRES_VERSION: &str = "19.0.0";
#[cfg(not(target_family = "wasm"))]
const DATABASE_NAME: &str = "tasks";
#[cfg(not(target_family = "wasm"))]
const SERVER_MAIN_CLASS: &str = "org.theseus.ristretto.springboot.ShowcaseServer";
#[cfg(not(target_family = "wasm"))]
const CLIENT_MAIN_CLASS: &str = "org.theseus.ristretto.springboot.client.ShowcaseClient";

#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Default)]
struct CapturedOutput {
    server: Arc<StdMutex<Vec<u8>>>,
    client: Arc<StdMutex<Vec<u8>>>,
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn main() -> ShowcaseResult {
    let options = match Options::parse_env() {
        Ok(ParseOutcome::Run(options)) => options,
        Ok(ParseOutcome::Help) => {
            println!("{}", Options::usage());
            return Ok(());
        }
        Err(message) => {
            eprintln!("error: {message}");
            return Err(message.into());
        }
    };

    let _output = run_showcase(&options).await?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn run_showcase(options: &Options) -> ShowcaseResult<CapturedOutput> {
    let example_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let jar_paths = resolve_dependencies(&example_dir, options).await?;

    let compiled_dir = tempfile::tempdir()?;
    let server_classes_dir = compiled_dir.path().join("server");
    let client_classes_dir = compiled_dir.path().join("client");
    fs::create_dir_all(&server_classes_dir)?;
    fs::create_dir_all(&client_classes_dir)?;

    compile_java_sources(
        &example_dir,
        &jar_paths,
        &server_classes_dir,
        &client_classes_dir,
        options.interpreted,
    )
    .await?;

    let postgresql = start_postgres().await?;
    let output = CapturedOutput::default();
    let run_result = run_server_and_client(
        &example_dir,
        &jar_paths,
        &server_classes_dir,
        &client_classes_dir,
        &postgresql,
        options,
        &output,
    )
    .await;

    println!("[setup] Stopping embedded PostgreSQL {POSTGRES_VERSION}");
    let stop_result = postgresql.stop().await;
    run_result?;
    stop_result?;
    Ok(output)
}

#[cfg(not(target_family = "wasm"))]
async fn start_postgres() -> ShowcaseResult<PostgreSQL> {
    println!("[setup] Starting embedded PostgreSQL {POSTGRES_VERSION}...");
    let version = VersionReq::parse(&format!("={POSTGRES_VERSION}"))?;
    let settings = SettingsBuilder::new()
        .version(version)
        .temporary(true)
        .build();
    let mut postgresql = PostgreSQL::new(settings);
    postgresql.setup().await?;
    postgresql.start().await?;
    postgresql.create_database(DATABASE_NAME).await?;

    let settings = postgresql.settings();
    println!(
        "[setup] PostgreSQL {POSTGRES_VERSION} listening on {}:{} (database: {DATABASE_NAME})",
        settings.host, settings.port
    );
    Ok(postgresql)
}

#[cfg(not(target_family = "wasm"))]
async fn resolve_dependencies(
    example_dir: &Path,
    options: &Options,
) -> ShowcaseResult<Vec<PathBuf>> {
    println!(
        "[setup] Resolving Spring Boot dependencies from pom.xml (cache: {})",
        options.cache_dir.display()
    );
    let resolver = build_resolver(options)?;
    let pom_path = example_dir.join("pom.xml");
    let request = ResolutionRequest::from_project_file(&pom_path);
    let destination = FileDestination::new(options.cache_dir.join("libs"));
    let (resolution, download) = resolver
        .resolve_and_download(&request, &destination)
        .await?;

    for diagnostic in &resolution.diagnostics {
        eprintln!("[setup] resolution warning: {diagnostic}");
    }
    for diagnostic in &download.diagnostics {
        eprintln!("[setup] download warning: {diagnostic}");
    }

    let jar_paths = download
        .artifacts
        .into_iter()
        .map(|artifact| artifact.output)
        .filter(|path| path.extension().is_some_and(|ext| ext == "jar"))
        .collect::<Vec<_>>();
    println!("[setup] Resolved {} JAR artifact(s)", jar_paths.len());
    Ok(jar_paths)
}

#[cfg(not(target_family = "wasm"))]
fn build_resolver(options: &Options) -> Result<Resolver, ResolverError> {
    let mut builder = Resolver::builder()
        .file_cache(FileCache::new(options.cache_dir.join("repository")))
        .offline(options.offline);
    if options.local_m2 {
        builder =
            builder.repositories(vec![local_maven_repository()?, RemoteRepository::central()]);
    }
    builder.build()
}

#[cfg(not(target_family = "wasm"))]
fn resolve_home_dir() -> Option<PathBuf> {
    resolve_home_dir_from(
        env::var_os("HOME"),
        env::var_os("USERPROFILE"),
        dirs::home_dir,
    )
}

#[cfg(not(target_family = "wasm"))]
fn resolve_home_dir_from(
    home: Option<OsString>,
    user_profile: Option<OsString>,
    fallback: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    home.filter(|value| !value.is_empty())
        .or_else(|| user_profile.filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .or_else(fallback)
}

#[cfg(not(target_family = "wasm"))]
fn local_maven_repository() -> Result<RemoteRepository, ResolverError> {
    let home = resolve_home_dir().ok_or_else(|| {
        ResolverError::InvalidConfiguration(
            "home directory could not be determined (set HOME or USERPROFILE); cannot locate ~/.m2/repository"
                .to_string(),
        )
    })?;
    local_maven_repository_at(&home)
}

#[cfg(not(target_family = "wasm"))]
fn local_maven_repository_at(home: &Path) -> Result<RemoteRepository, ResolverError> {
    let path = home.join(".m2").join("repository");
    if !path.is_dir() {
        return Err(ResolverError::InvalidConfiguration(format!(
            "local Maven repository does not exist: {}",
            path.display()
        )));
    }
    let url = Url::from_directory_path(&path).map_err(|()| {
        ResolverError::InvalidConfiguration(format!(
            "cannot convert local Maven repository to a file URL: {}",
            path.display()
        ))
    })?;
    RemoteRepository::new("maven-local", url.as_str())
}

#[cfg(not(target_family = "wasm"))]
async fn compile_java_sources(
    example_dir: &Path,
    jar_paths: &[PathBuf],
    server_classes_dir: &Path,
    client_classes_dir: &Path,
    interpreted: bool,
) -> ShowcaseResult {
    println!(
        "[setup] Compiling Spring Boot server and Java client with ristretto_javac::Compiler..."
    );
    let compiler = Compiler::builder().interpreted(interpreted).build().await?;

    let java_root = example_dir
        .join("src")
        .join("main")
        .join("java")
        .join("org")
        .join("theseus")
        .join("ristretto")
        .join("springboot");
    let server_sources = [
        java_root.join("TaskRecord.java"),
        java_root.join("TaskStorage.java"),
        java_root.join("ShowcaseServer.java"),
    ];
    let client_source = java_root.join("client").join("ShowcaseClient.java");

    let joined_classpath = env::join_paths(jar_paths)?;
    let mut server_args = vec![
        OsString::from("-cp"),
        joined_classpath,
        OsString::from("-parameters"),
        OsString::from("-d"),
        server_classes_dir.as_os_str().to_owned(),
    ];
    for source in &server_sources {
        server_args.push(source.as_os_str().to_owned());
    }

    let client_args = vec![
        OsString::from("-d"),
        client_classes_dir.as_os_str().to_owned(),
        client_source.into_os_string(),
    ];

    let server_compile = compiler.compile(&server_args).await;
    let client_compile = if server_compile.is_ok() {
        compiler.compile(&client_args).await
    } else {
        Ok(())
    };
    let shutdown_result = compiler.shutdown().await;

    server_compile?;
    client_compile?;
    shutdown_result?;
    println!("[setup] Java compilation finished");
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn run_server_and_client(
    example_dir: &Path,
    jar_paths: &[PathBuf],
    server_classes_dir: &Path,
    client_classes_dir: &Path,
    postgresql: &PostgreSQL,
    options: &Options,
    output: &CapturedOutput,
) -> ShowcaseResult {
    let http_port = resolve_http_port(options.port).await?;
    let pg_settings = postgresql.settings();
    let jdbc_url = format!(
        "jdbc:postgresql://{}:{}/{DATABASE_NAME}",
        pg_settings.host, pg_settings.port
    );

    let resources_dir = example_dir.join("src").join("main").join("resources");
    let mut server_cp_entries = vec![server_classes_dir.to_path_buf(), resources_dir];
    server_cp_entries.extend(jar_paths.iter().cloned());

    let server_stdout = Arc::new(Mutex::new(
        PrefixedWriter::new("[server]", io::stdout()).with_mirror(output.server.clone()),
    ));
    let server_stderr = Arc::new(Mutex::new(
        PrefixedWriter::new("[server]", io::stderr()).with_mirror(output.server.clone()),
    ));

    let server_config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&server_cp_entries))
        .main_class(SERVER_MAIN_CLASS)
        .interpreted(options.interpreted)
        .stdout(server_stdout)
        .stderr(server_stderr)
        .build()?;

    println!("[setup] Starting Spring Boot server VM on http://127.0.0.1:{http_port}...");
    let server_vm = VM::new(server_config).await?;
    let server_args = [
        "--server.address=127.0.0.1".to_string(),
        format!("--server.port={http_port}"),
        format!("--spring.datasource.url={jdbc_url}"),
        format!("--spring.datasource.username={}", pg_settings.username),
        format!("--spring.datasource.password={}", pg_settings.password),
        "--spring.datasource.driver-class-name=org.postgresql.Driver".to_string(),
    ];
    let server_arg_refs = server_args.iter().map(String::as_str).collect::<Vec<_>>();
    let startup_result = server_vm
        .invoke_main(&server_arg_refs)
        .await
        .map_err(|error| format!("Spring Boot server failed to start: {error}"));
    if let Err(error) = startup_result {
        drop(server_vm);
        return Err(error.into());
    }

    let client_result = run_client_after_ready(
        http_port,
        client_classes_dir,
        options.interpreted,
        output.client.clone(),
    )
    .await;

    println!("[setup] Shutting down Spring Boot server VM...");
    let shutdown_result = server_vm
        .invoke(SERVER_MAIN_CLASS, "shutdown()V", &[] as &[i32])
        .await
        .map_err(|error| format!("Spring Boot shutdown failed: {error}"));
    let wait_result = server_vm
        .wait_for_non_daemon_threads()
        .await
        .map_err(|error| format!("Waiting for Spring Boot server threads failed: {error}"));
    drop(server_vm);

    client_result?;
    shutdown_result?;
    wait_result?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn run_client_after_ready(
    http_port: u16,
    client_classes_dir: &Path,
    interpreted: bool,
    client_mirror: Arc<StdMutex<Vec<u8>>>,
) -> ShowcaseResult {
    wait_for_port(http_port, Duration::from_secs(30)).await?;

    let client_stdout = Arc::new(Mutex::new(
        PrefixedWriter::new("[client]", io::stdout()).with_mirror(client_mirror.clone()),
    ));
    let client_stderr = Arc::new(Mutex::new(
        PrefixedWriter::new("[client]", io::stderr()).with_mirror(client_mirror),
    ));

    let client_config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[client_classes_dir]))
        .main_class(CLIENT_MAIN_CLASS)
        .interpreted(interpreted)
        .stdout(client_stdout)
        .stderr(client_stderr)
        .build()?;

    println!("[setup] Launching isolated Java HTTP client VM...");
    let client_vm = VM::new(client_config).await?;
    let base_url = format!("http://127.0.0.1:{http_port}/api/tasks");
    let invoke_result = client_vm
        .invoke_main(&[base_url.as_str()])
        .await
        .map_err(|error| format!("Java HTTP client failed: {error}"));
    let wait_result = client_vm
        .wait_for_non_daemon_threads()
        .await
        .map_err(|error| format!("Waiting for Java HTTP client threads failed: {error}"));
    drop(client_vm);

    invoke_result?;
    wait_result?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn resolve_http_port(explicit_port: Option<u16>) -> ShowcaseResult<u16> {
    if let Some(port) = explicit_port {
        return Ok(port);
    }
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

#[cfg(not(target_family = "wasm"))]
async fn wait_for_port(port: u16, timeout: Duration) -> ShowcaseResult {
    let deadline = Instant::now() + timeout;
    let address = format!("127.0.0.1:{port}");
    loop {
        if TcpStream::connect(&address).await.is_ok() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for Spring Boot on {address}").into());
        }
        sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[expect(
    clippy::panic_in_result_fn,
    reason = "integration test uses assertions while propagating showcase errors"
)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_home_dir_from_fallback_order() {
        assert_eq!(
            resolve_home_dir_from(
                Some(OsString::from("/unix/home")),
                Some(OsString::from(r"C:\Users\dev")),
                || Some(PathBuf::from("/fallback")),
            ),
            Some(PathBuf::from("/unix/home"))
        );
        assert_eq!(
            resolve_home_dir_from(
                Some(OsString::new()),
                Some(OsString::from(r"C:\Users\dev")),
                || Some(PathBuf::from("/fallback")),
            ),
            Some(PathBuf::from(r"C:\Users\dev"))
        );
        assert_eq!(
            resolve_home_dir_from(None, Some(OsString::new()), || {
                Some(PathBuf::from("/fallback"))
            }),
            Some(PathBuf::from("/fallback"))
        );
        assert_eq!(resolve_home_dir_from(None, None, || None), None);
    }

    #[test]
    fn test_local_maven_repository_at() -> ShowcaseResult {
        let temp_home = tempfile::tempdir()?;
        assert!(local_maven_repository_at(temp_home.path()).is_err());

        let m2_repo = temp_home.path().join(".m2").join("repository");
        fs::create_dir_all(&m2_repo)?;
        let repository = local_maven_repository_at(temp_home.path())?;
        assert_eq!(repository.id, "maven-local");
        assert!(repository.url.starts_with("file://"));
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires network access"]
    async fn test_spring_boot_crud_showcase() -> ShowcaseResult {
        let options = Options {
            port: None,
            cache_dir: Options::default_cache_dir(),
            local_m2: false,
            offline: false,
            interpreted: false,
        };

        let output = run_showcase(&options).await?;

        let server_bytes = output
            .server
            .lock()
            .map_err(|_| "server output lock poisoned")?
            .clone();
        let client_bytes = output
            .client
            .lock()
            .map_err(|_| "client output lock poisoned")?
            .clone();
        let server_log = String::from_utf8_lossy(&server_bytes);
        let client_log = String::from_utf8_lossy(&client_bytes);

        let expected_pg_major_minor = POSTGRES_VERSION
            .rsplit_once('.')
            .map_or(POSTGRES_VERSION, |(major_minor, _)| major_minor);
        assert!(
            server_log.contains("PostgreSQL ready:")
                && server_log.contains(expected_pg_major_minor),
            "expected PostgreSQL {expected_pg_major_minor} readiness log in server output:\n{server_log}"
        );
        assert!(
            server_log.contains("POST /api/tasks -> 201"),
            "expected POST log in server output:\n{server_log}"
        );
        assert!(
            client_log.contains("CRUD verification succeeded for all operations."),
            "expected client CRUD verification output:\n{client_log}"
        );
        Ok(())
    }
}
