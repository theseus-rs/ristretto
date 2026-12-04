//! Error and result types for `ristretto_jlink`.

use std::path::PathBuf;

/// Result alias for `ristretto_jlink` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned while discovering modules, resolving module graphs, running plugins,
/// or assembling a custom Java runtime image.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Underlying filesystem or stream I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Error reading or writing a `JImage` (`lib/modules`) container.
    #[error("JImage error: {0}")]
    Jimage(#[from] ristretto_jimage::Error),

    /// Error reading or decoding a `JMOD` archive.
    #[error("JMOD error: {0}")]
    Jmod(#[from] ristretto_jmod::Error),

    /// Error decoding, transforming, or encoding a JVM `.class` file.
    #[error("class file error: {0}")]
    ClassFile(#[from] ristretto_classfile::Error),

    /// Error reading a modular `JAR` archive.
    #[error("ZIP archive error: {0}")]
    Zip(#[from] zip::result::ZipError),

    /// The `--output` directory option was not specified.
    #[error("--output must be specified")]
    MissingOutput,

    /// The target output directory already exists.
    #[error("directory already exists: {}", .0.display())]
    OutputExists(PathBuf),

    /// No root modules were specified (and no modules were requested).
    #[error("no modules specified to link (use --add-modules)")]
    NoRootModules,

    /// A required or requested module could not be found on the module path.
    #[error("{}", format_module_not_found(.module, .required_by.as_deref()))]
    ModuleNotFound {
        /// Missing module name.
        module: String,
        /// Optional module that declared a `requires` edge to the missing module.
        required_by: Option<String>,
    },

    /// An automatic (non-modular) `JAR` cannot be linked into a runtime image.
    #[error("automatic module cannot be used with jlink: {module} from {}", path.display())]
    AutomaticModule {
        /// Derived automatic module name.
        module: String,
        /// Filesystem path of the non-modular `JAR`.
        path: PathBuf,
    },

    /// Two module artifacts in the same directory declare the same module name.
    #[error(
        "two versions of module {module} found in same directory ({} and {})",
        first.display(),
        second.display()
    )]
    DuplicateModule {
        /// Conflicting module name.
        module: String,
        /// Path of the first module artifact.
        first: PathBuf,
        /// Path of the second module artifact.
        second: PathBuf,
    },

    /// Cyclic dependency detected in the resolved JPMS module graph.
    #[error("cyclic module dependency detected: {}", .0.join(" -> "))]
    ModuleCycle(Vec<String>),

    /// Two resolved modules both contain the same Java package.
    #[error("split package {package} found in modules {module_a} and {module_b}")]
    SplitPackage {
        /// Conflicting dotted Java package name.
        package: String,
        /// First module containing the package.
        module_a: String,
        /// Second module containing the package.
        module_b: String,
    },

    /// A signed modular `JAR` was encountered without `--ignore-signing-information`.
    #[error(
        "signed modular JAR {} is currently not supported, use --ignore-signing-information to suppress error",
        .0.display()
    )]
    SignedModularJar(PathBuf),

    /// A `--launcher` references a module that is not present in the resolved module graph.
    #[error("launcher {launcher}: module {module} is not in the resolved module graph")]
    LauncherModuleNotResolved {
        /// Launcher command name.
        launcher: String,
        /// Target module name.
        module: String,
    },

    /// A `--launcher` omitted `/<main-class>` and the module has no `ModuleMainClass` attribute.
    #[error(
        "module {module} does not have a ModuleMainClass attribute, use --launcher <name>=<module>/<main-class>"
    )]
    MissingMainClass {
        /// Target module name.
        module: String,
    },

    /// Invalid command-line or builder option value.
    #[error("{0}")]
    InvalidOption(String),

    /// Invalid glob or regular expression filter pattern.
    #[error("invalid pattern: {0}")]
    InvalidPattern(String),

    /// Malformed module archive or `module-info.class`.
    #[error("invalid module: {0}")]
    InvalidModule(String),

    /// Unsafe or malformed relative entry path (such as path traversal `..`).
    #[error("invalid entry path: {0}")]
    InvalidEntryPath(String),

    /// A linker plugin encountered an error while transforming the resource pool.
    #[error("plugin {plugin} failed: {message}")]
    Plugin {
        /// Plugin identifier.
        plugin: String,
        /// Diagnostic message.
        message: String,
    },
}

fn format_module_not_found(module: &str, required_by: Option<&str>) -> String {
    match required_by {
        Some(parent) => format!("Module {module} not found, required by {parent}"),
        None => format!("Module {module} not found"),
    }
}
