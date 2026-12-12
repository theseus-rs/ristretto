//! In-memory SQLite JDBC CRUD showcase running on an embedded Ristretto JVM via JNI.
//!
//! Resolves `org.xerial:sqlite-jdbc` directly from `pom.xml` using `ristretto_resolver`, compiles
//! `SqliteCrud.java` with `ristretto_javac::Compiler`, and executes `CREATE TABLE`, `INSERT`,
//! `SELECT`, `UPDATE`, and `DELETE` against `jdbc:sqlite::memory:` inside `ristretto_vm::VM`.
//!
//! ```text
//! cargo run --release -p sqlite_jdbc
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::print_stdout,
        clippy::print_stderr,
        reason = "Example binary prints setup progress and JDBC output to stdout/stderr"
    )
)]

#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(not(target_family = "wasm"))]
mod native_app {
    use ristretto_javac::Compiler;
    use ristretto_resolver::{
        Error as ResolverError, FileCache, FileDestination, RemoteRepository, ResolutionRequest,
        Resolver,
    };
    use ristretto_vm::{ClassPath, ConfigurationBuilder, VM};
    use std::env;
    use std::error::Error;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use url::Url;

    pub(crate) type ExampleResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

    #[derive(Debug, Clone)]
    pub(crate) struct Options {
        pub(crate) cache_dir: PathBuf,
        pub(crate) local_m2: bool,
        pub(crate) offline: bool,
        pub(crate) interpreted: bool,
    }

    pub(crate) enum ParseOutcome {
        Run(Options),
        Help,
    }

    impl Options {
        pub(crate) fn default_cache_dir() -> PathBuf {
            env::temp_dir().join("ristretto-sqlite-jdbc-cache")
        }

        pub(crate) fn usage() -> &'static str {
            "Usage: sqlite_jdbc [OPTIONS]\n\n\
             Options:\n\
               --cache-dir <DIRECTORY>  Persistent Maven artifact cache directory\n\
               --local-m2               Prefer ~/.m2/repository before Maven Central\n\
               --offline                Resolve Maven dependencies offline from local caches only\n\
               --interpreted            Run the Ristretto VM in interpreted mode instead of JIT\n\
               -h, --help               Print help"
        }

        pub(crate) fn parse_env() -> Result<ParseOutcome, String> {
            let mut options = Self {
                cache_dir: Self::default_cache_dir(),
                local_m2: false,
                offline: false,
                interpreted: false,
            };
            let mut args = env::args().skip(1);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(ParseOutcome::Help),
                    "--local-m2" => options.local_m2 = true,
                    "--offline" => options.offline = true,
                    "--interpreted" => options.interpreted = true,
                    "--cache-dir" => {
                        let Some(dir) = args.next() else {
                            return Err("missing value for --cache-dir".to_string());
                        };
                        options.cache_dir = PathBuf::from(dir);
                    }
                    other => return Err(format!("unrecognized argument: {other}")),
                }
            }
            Ok(ParseOutcome::Run(options))
        }
    }

    fn resolve_home_dir() -> Option<PathBuf> {
        env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
    }

    fn local_maven_repository() -> Result<RemoteRepository, ResolverError> {
        let home = resolve_home_dir().ok_or_else(|| {
            ResolverError::InvalidConfiguration(
                "home directory could not be determined (set HOME or USERPROFILE)".to_string(),
            )
        })?;
        let path = home.join(".m2").join("repository");
        if !path.is_dir() {
            return Err(ResolverError::InvalidConfiguration(format!(
                "local Maven repository does not exist: {}",
                path.display()
            )));
        }
        let url = Url::from_directory_path(&path).map_err(|()| {
            ResolverError::InvalidConfiguration(format!(
                "cannot convert local Maven repository path to URL: {}",
                path.display()
            ))
        })?;
        RemoteRepository::new("maven-local", url.as_str())
    }

    async fn resolve_dependencies(
        example_dir: &Path,
        options: &Options,
    ) -> ExampleResult<Vec<PathBuf>> {
        println!(
            "[setup] Resolving sqlite-jdbc dependencies from pom.xml (cache: {})",
            options.cache_dir.display()
        );
        let mut builder = Resolver::builder()
            .file_cache(FileCache::new(options.cache_dir.join("repository")))
            .offline(options.offline);
        if options.local_m2 {
            builder =
                builder.repositories(vec![local_maven_repository()?, RemoteRepository::central()]);
        }
        let resolver = builder.build()?;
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

        let jars: Vec<PathBuf> = download
            .artifacts
            .into_iter()
            .map(|artifact| artifact.output)
            .filter(|path| path.extension().is_some_and(|ext| ext == "jar"))
            .collect();
        println!("[setup] Resolved {} JAR artifact(s)", jars.len());
        Ok(jars)
    }

    pub(crate) async fn run_crud(
        options: &Options,
        configuration_builder: ConfigurationBuilder,
    ) -> ExampleResult {
        let example_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let jar_paths = resolve_dependencies(&example_dir, options).await?;
        let classes_dir = tempfile::tempdir()?;

        let compiler = Compiler::default().await?;
        let joined_cp = env::join_paths(&jar_paths)?;
        let source_file = example_dir.join("SqliteCrud.java");
        let javac_args = vec![
            OsString::from("-cp"),
            joined_cp,
            OsString::from("-d"),
            classes_dir.path().as_os_str().to_owned(),
            source_file.as_os_str().to_owned(),
        ];
        compiler.compile(&javac_args).await?;
        compiler.shutdown().await?;

        let mut cp_entries = vec![classes_dir.path().to_path_buf()];
        cp_entries.extend(jar_paths);
        let class_path = ClassPath::from(&cp_entries);

        let mut builder = configuration_builder
            .class_path(class_path)
            .add_runtime_argument("--enable-native-access=ALL-UNNAMED")
            .main_class("SqliteCrud");
        if options.interpreted {
            builder = builder.interpreted(true);
        }
        let configuration = builder.build()?;
        let vm = VM::new(configuration).await?;
        let parameters = Vec::<&str>::new();
        let _ = vm.invoke_main(&parameters).await?;
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn main() -> native_app::ExampleResult {
    let options = match native_app::Options::parse_env() {
        Ok(native_app::ParseOutcome::Run(options)) => options,
        Ok(native_app::ParseOutcome::Help) => {
            println!("{}", native_app::Options::usage());
            return Ok(());
        }
        Err(message) => {
            eprintln!("error: {message}");
            return Err(message.into());
        }
    };
    Box::pin(native_app::run_crud(
        &options,
        ristretto_vm::ConfigurationBuilder::new(),
    ))
    .await
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::native_app::{Options, run_crud};
    use ristretto_vm::ConfigurationBuilder;
    use std::io::Cursor;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_sqlite_jdbc_in_memory_crud() {
        let stdout = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let cache_dir = tempfile::tempdir().expect("temp cache dir");
        let options = Options {
            cache_dir: cache_dir.path().to_path_buf(),
            local_m2: false,
            offline: false,
            interpreted: false,
        };
        let builder = ConfigurationBuilder::new().stdout(stdout.clone());

        if let Err(error) = Box::pin(run_crud(&options, builder)).await {
            panic!("sqlite_jdbc example failed: {error}");
        }

        let captured = stdout.lock().await;
        let output = String::from_utf8_lossy(captured.get_ref());
        assert!(
            output.contains("ITEM:1:espresso:10")
                && output.contains("ITEM:2:ristretto:25")
                && output.contains("ITEM:3:cortado:5"),
            "missing INSERT rows:\n{output}"
        );
        assert!(
            output.contains("Updated rows: 1") && output.contains("ITEM:2:ristretto:42"),
            "missing UPDATE row:\n{output}"
        );
        assert!(
            output.contains("Deleted rows: 1"),
            "missing DELETE count:\n{output}"
        );
        let after_delete = output
            .split("=== After DELETE ===")
            .nth(1)
            .unwrap_or_default();
        assert!(
            after_delete.contains("ITEM:1:espresso:10")
                && after_delete.contains("ITEM:2:ristretto:42")
                && !after_delete.contains("cortado"),
            "unexpected rows after DELETE:\n{output}"
        );
    }
}
