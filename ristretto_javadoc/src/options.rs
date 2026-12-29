use std::ffi::OsString;
use std::path::PathBuf;

/// Visibility threshold controlling which types and members are included in generated docs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Visibility {
    /// Show only `public` types and members (`-public`).
    Public,
    /// Show `protected` and `public` types and members (`-protected`, the `javadoc` default).
    #[default]
    Protected,
    /// Show package-private, `protected`, and `public` types and members (`-package`).
    Package,
    /// Show all types and members, including `private` (`-private`).
    Private,
}

impl Visibility {
    /// Return the corresponding `javadoc` command-line flag.
    #[must_use]
    pub fn as_flag(self) -> &'static str {
        match self {
            Self::Public => "-public",
            Self::Protected => "-protected",
            Self::Package => "-package",
            Self::Private => "-private",
        }
    }
}

/// Typed, builder-friendly options for invoking `javadoc`.
///
/// Convert into command-line arguments via [`JavadocOptions::to_arguments`] or pass directly to
/// [`crate::Javadoc::generate_with_options`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JavadocOptions {
    output_directory: Option<PathBuf>,
    source_path: Vec<PathBuf>,
    class_path: Vec<PathBuf>,
    module_path: Vec<PathBuf>,
    visibility: Option<Visibility>,
    doc_title: Option<String>,
    window_title: Option<String>,
    header: Option<String>,
    footer: Option<String>,
    author: bool,
    version: bool,
    links: Vec<String>,
    doclint: Option<String>,
    quiet: bool,
    extra_arguments: Vec<OsString>,
    packages: Vec<String>,
    source_files: Vec<PathBuf>,
}

impl JavadocOptions {
    /// Create a new empty set of `javadoc` options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the destination directory for generated HTML files (`-d <directory>`).
    #[must_use]
    pub fn output_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.output_directory = Some(directory.into());
        self
    }

    /// Add a directory to the source path (`-sourcepath <path>`).
    #[must_use]
    pub fn source_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.source_path.push(path.into());
        self
    }

    /// Add multiple directories to the source path (`-sourcepath <path>`).
    #[must_use]
    pub fn source_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.source_path.extend(paths.into_iter().map(Into::into));
        self
    }

    /// Add an entry to the user class path (`-classpath <path>`).
    #[must_use]
    pub fn class_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.class_path.push(path.into());
        self
    }

    /// Add multiple entries to the user class path (`-classpath <path>`).
    #[must_use]
    pub fn class_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.class_path.extend(paths.into_iter().map(Into::into));
        self
    }

    /// Add an entry to the module path (`--module-path <path>`).
    #[must_use]
    pub fn module_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.module_path.push(path.into());
        self
    }

    /// Add multiple entries to the module path (`--module-path <path>`).
    #[must_use]
    pub fn module_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.module_path.extend(paths.into_iter().map(Into::into));
        self
    }

    /// Set the member/type visibility threshold (`-public`, `-protected`, `-package`, or
    /// `-private`).
    #[must_use]
    pub fn visibility(mut self, visibility: Visibility) -> Self {
        self.visibility = Some(visibility);
        self
    }

    /// Set the HTML title for the overview page (`-doctitle <html-code>`).
    #[must_use]
    pub fn doc_title(mut self, title: impl Into<String>) -> Self {
        self.doc_title = Some(title.into());
        self
    }

    /// Set the browser window title (`-windowtitle <text>`).
    #[must_use]
    pub fn window_title(mut self, title: impl Into<String>) -> Self {
        self.window_title = Some(title.into());
        self
    }

    /// Set the page header HTML (`-header <html-code>`).
    #[must_use]
    pub fn header(mut self, header: impl Into<String>) -> Self {
        self.header = Some(header.into());
        self
    }

    /// Set the page footer HTML (`-footer <html-code>`).
    #[must_use]
    pub fn footer(mut self, footer: impl Into<String>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    /// Include `@author` paragraphs (`-author`).
    #[must_use]
    pub fn author(mut self, enabled: bool) -> Self {
        self.author = enabled;
        self
    }

    /// Include `@version` paragraphs (`-version`).
    #[must_use]
    pub fn version(mut self, enabled: bool) -> Self {
        self.version = enabled;
        self
    }

    /// Add an external documentation URL to link against (`-link <url>`).
    #[must_use]
    pub fn link(mut self, url: impl Into<String>) -> Self {
        self.links.push(url.into());
        self
    }

    /// Add multiple external documentation URLs (`-link <url>`).
    #[must_use]
    pub fn links<I, S>(mut self, urls: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.links.extend(urls.into_iter().map(Into::into));
        self
    }

    /// Configure `-Xdoclint` checking.
    ///
    /// Pass `""` to emit `-Xdoclint`, a group/check specification such as `"none"` or
    /// `"all,-missing"` to emit `-Xdoclint:<spec>`, or a full `"-Xdoclint..."` flag verbatim.
    #[must_use]
    pub fn doclint(mut self, spec: impl Into<String>) -> Self {
        self.doclint = Some(spec.into());
        self
    }

    /// Suppress non-error status messages (`-quiet`).
    #[must_use]
    pub fn quiet(mut self, enabled: bool) -> Self {
        self.quiet = enabled;
        self
    }

    /// Append an extra raw argument to forward to `javadoc`.
    #[must_use]
    pub fn extra_argument(mut self, argument: impl Into<OsString>) -> Self {
        self.extra_arguments.push(argument.into());
        self
    }

    /// Append multiple extra raw arguments to forward to `javadoc`.
    #[must_use]
    pub fn extra_arguments<I, S>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.extra_arguments
            .extend(arguments.into_iter().map(Into::into));
        self
    }

    /// Add a package name to document.
    #[must_use]
    pub fn package(mut self, package: impl Into<String>) -> Self {
        self.packages.push(package.into());
        self
    }

    /// Add multiple package names to document.
    #[must_use]
    pub fn packages<I, S>(mut self, packages: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.packages.extend(packages.into_iter().map(Into::into));
        self
    }

    /// Add a Java source file to document.
    #[must_use]
    pub fn source_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.source_files.push(file.into());
        self
    }

    /// Add multiple Java source files to document.
    #[must_use]
    pub fn source_files<I, P>(mut self, files: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.source_files.extend(files.into_iter().map(Into::into));
        self
    }

    /// Convert these options into command-line arguments suitable for [`crate::Javadoc::generate`].
    #[must_use]
    pub fn to_arguments(&self) -> Vec<OsString> {
        let mut arguments = Vec::new();

        if let Some(directory) = &self.output_directory {
            arguments.push(OsString::from("-d"));
            arguments.push(directory.as_os_str().to_os_string());
        }
        if !self.source_path.is_empty() {
            arguments.push(OsString::from("-sourcepath"));
            arguments.push(join_path_list(&self.source_path));
        }
        if !self.class_path.is_empty() {
            arguments.push(OsString::from("-classpath"));
            arguments.push(join_path_list(&self.class_path));
        }
        if !self.module_path.is_empty() {
            arguments.push(OsString::from("--module-path"));
            arguments.push(join_path_list(&self.module_path));
        }
        if let Some(visibility) = self.visibility {
            arguments.push(OsString::from(visibility.as_flag()));
        }
        if let Some(doc_title) = &self.doc_title {
            arguments.push(OsString::from("-doctitle"));
            arguments.push(OsString::from(doc_title));
        }
        if let Some(window_title) = &self.window_title {
            arguments.push(OsString::from("-windowtitle"));
            arguments.push(OsString::from(window_title));
        }
        if let Some(header) = &self.header {
            arguments.push(OsString::from("-header"));
            arguments.push(OsString::from(header));
        }
        if let Some(footer) = &self.footer {
            arguments.push(OsString::from("-footer"));
            arguments.push(OsString::from(footer));
        }
        if self.author {
            arguments.push(OsString::from("-author"));
        }
        if self.version {
            arguments.push(OsString::from("-version"));
        }
        for link in &self.links {
            arguments.push(OsString::from("-link"));
            arguments.push(OsString::from(link));
        }
        if let Some(doclint) = &self.doclint {
            if doclint.is_empty() {
                arguments.push(OsString::from("-Xdoclint"));
            } else if doclint.starts_with("-Xdoclint") {
                arguments.push(OsString::from(doclint));
            } else {
                arguments.push(OsString::from(format!("-Xdoclint:{doclint}")));
            }
        }
        if self.quiet {
            arguments.push(OsString::from("-quiet"));
        }

        arguments.extend(self.extra_arguments.iter().cloned());
        arguments.extend(self.packages.iter().map(OsString::from));
        arguments.extend(
            self.source_files
                .iter()
                .map(|path| path.as_os_str().to_os_string()),
        );

        arguments
    }
}

fn join_path_list(paths: &[PathBuf]) -> OsString {
    #[cfg(not(target_os = "wasi"))]
    if let Ok(joined) = std::env::join_paths(paths) {
        return joined;
    }

    let separator = if cfg!(windows) { ";" } else { ":" };
    let mut joined = OsString::new();
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            joined.push(separator);
        }
        joined.push(path.as_os_str());
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_visibility_flags() {
        assert_eq!("-public", Visibility::Public.as_flag());
        assert_eq!("-protected", Visibility::Protected.as_flag());
        assert_eq!("-package", Visibility::Package.as_flag());
        assert_eq!("-private", Visibility::Private.as_flag());
        assert_eq!(Visibility::Protected, Visibility::default());
    }

    #[test]
    fn test_options_to_arguments_full() {
        let options = JavadocOptions::new()
            .output_directory("docs/api")
            .source_path("src/main/java")
            .source_path("src/gen/java")
            .class_path("libs/a.jar")
            .module_path("mods")
            .visibility(Visibility::Private)
            .doc_title("My API")
            .window_title("My API Docs")
            .header("Header")
            .footer("Footer")
            .author(true)
            .version(true)
            .link("https://docs.oracle.com/en/java/javase/25/docs/api/")
            .doclint("all,-missing")
            .quiet(true)
            .extra_argument("-notimestamp")
            .package("com.example")
            .source_file("src/Extra.java");

        let args = options.to_arguments();
        let strings: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        let expected_sourcepath = join_path_list(&[
            PathBuf::from("src/main/java"),
            PathBuf::from("src/gen/java"),
        ])
        .to_string_lossy()
        .into_owned();

        assert_eq!(
            vec![
                "-d",
                "docs/api",
                "-sourcepath",
                &expected_sourcepath,
                "-classpath",
                "libs/a.jar",
                "--module-path",
                "mods",
                "-private",
                "-doctitle",
                "My API",
                "-windowtitle",
                "My API Docs",
                "-header",
                "Header",
                "-footer",
                "Footer",
                "-author",
                "-version",
                "-link",
                "https://docs.oracle.com/en/java/javase/25/docs/api/",
                "-Xdoclint:all,-missing",
                "-quiet",
                "-notimestamp",
                "com.example",
                "src/Extra.java",
            ],
            strings
        );
    }

    #[test]
    fn test_doclint_variants() {
        assert_eq!(
            vec![OsString::from("-Xdoclint")],
            JavadocOptions::new().doclint("").to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-Xdoclint:none")],
            JavadocOptions::new().doclint("none").to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-Xdoclint:all")],
            JavadocOptions::new()
                .doclint("-Xdoclint:all")
                .to_arguments()
        );
    }

    #[test]
    fn test_plural_builders() {
        let options = JavadocOptions::new()
            .source_paths(["src1", "src2"])
            .class_paths(["cp1.jar"])
            .module_paths(["m1"])
            .links(["https://a.example", "https://b.example"])
            .extra_arguments(["-use", "-splitindex"])
            .packages(["pkg.a", "pkg.b"])
            .source_files(["A.java", "B.java"]);
        let args: Vec<String> = options
            .to_arguments()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"-use".to_string()));
        assert!(args.contains(&"-splitindex".to_string()));
        assert!(args.contains(&"pkg.a".to_string()));
        assert!(args.contains(&"B.java".to_string()));
    }

    #[test]
    fn test_join_path_list_fallback_when_env_join_paths_fails() {
        let disallowed = if cfg!(windows) { "\"" } else { ":" };
        let separator = if cfg!(windows) { ";" } else { ":" };
        let first = format!("a{disallowed}b");
        let second = format!("c{disallowed}d");
        let joined = join_path_list(&[PathBuf::from(&first), PathBuf::from(&second)]);
        assert_eq!(
            OsString::from(format!("{first}{separator}{second}")),
            joined
        );
    }
}
