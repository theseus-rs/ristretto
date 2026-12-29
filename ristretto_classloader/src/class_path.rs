use crate::Error::ClassNotFound;
use crate::Result;
use crate::class_path_entry::ClassPathEntry;
use ristretto_classfile::ClassFile;
use std::ffi::OsStr;
use std::fmt::Display;
use std::sync::Arc;
use tracing::info;

/// Represents a class path.
///
/// The class path is a list of directories and JAR files that contain class files.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassPath {
    class_path: Vec<ClassPathEntry>,
}

/// Implementation for `ClassPath`.
impl ClassPath {
    /// Creates a new `ClassPath` with the given class path.
    #[must_use]
    pub fn new(class_path: Vec<ClassPathEntry>) -> Self {
        Self { class_path }
    }

    /// Creates a new `ClassPath` from a string.
    ///
    /// # Errors
    ///
    /// if the class path is not valid.
    pub fn from<S>(class_path: &[S]) -> Self
    where
        S: AsRef<OsStr>,
    {
        let mut class_path_entries = Vec::new();
        for class_path in class_path {
            let class_path = class_path.as_ref();
            #[cfg(feature = "url")]
            let class_path = {
                let class_path = class_path.to_string_lossy().to_string();
                let class_path = class_path
                    .replace("http//", "http://")
                    .replace("https//", "https://");
                std::ffi::OsString::from(class_path)
            };
            class_path_entries.push(ClassPathEntry::new(class_path));
        }
        Self::new(class_path_entries)
    }

    /// Returns an iterator over the class path.
    pub fn iter(&self) -> impl Iterator<Item = &ClassPathEntry> {
        self.class_path.iter()
    }

    /// Resolves the runtime `jimage` path and owning system module for `class_name` without
    /// forcing full JPMS graph resolution.
    pub(crate) fn image_module_info_for_class(
        &self,
        class_name: &str,
    ) -> Option<(&std::path::Path, Arc<str>)> {
        for entry in &self.class_path {
            if let ClassPathEntry::Image(image) = entry
                && let Some(module_name) = image.module_name_for_class(class_name)
            {
                return Some((std::path::Path::new(image.name()), module_name));
            }
        }
        None
    }

    /// Returns the path of the first runtime `jimage` entry on this class path, if any.
    pub(crate) fn first_image_path(&self) -> Option<&std::path::Path> {
        for entry in &self.class_path {
            if let ClassPathEntry::Image(image) = entry {
                return Some(std::path::Path::new(image.name()));
            }
        }
        None
    }

    /// Read a class from the class path.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    pub async fn read_class<S: AsRef<str>>(&self, name: S) -> Result<ClassFile<'static>> {
        Ok(Arc::unwrap_or_clone(
            self.read_class_with_code_source(name, true).await?,
        ))
    }

    /// Compute the canonical `file:` code source URL for a class path entry, if applicable.
    #[must_use]
    pub fn code_source_url_for_entry(entry: &ClassPathEntry) -> Option<String> {
        let source = entry.name().to_string_lossy();
        match entry {
            ClassPathEntry::Directory(_) | ClassPathEntry::Image(_) | ClassPathEntry::Jar(_) => {
                if source.starts_with("http://") || source.starts_with("https://") {
                    return Some(source.into_owned());
                }
                let path = std::path::Path::new(source.as_ref())
                    .canonicalize()
                    .unwrap_or_else(|_| std::path::PathBuf::from(source.as_ref()));
                let is_directory = path.is_dir();
                let raw = path.to_string_lossy();
                let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
                let normalized = stripped.replace('\\', "/");
                let mut url = String::with_capacity(
                    "file:/".len() + normalized.len() + usize::from(is_directory),
                );
                url.push_str("file:");
                if !normalized.starts_with('/') {
                    url.push('/');
                }
                url.push_str(&normalized);
                if is_directory && !url.ends_with('/') {
                    url.push('/');
                }
                Some(url)
            }
            ClassPathEntry::Memory(_) => None,
        }
    }

    /// Return the local filesystem path of the signed JAR entry matching `code_source_url`, if
    /// any entry on this classpath is a local JAR containing signature files under `META-INF/`.
    pub async fn signed_jar_path_for_code_source(
        &self,
        code_source_url: &str,
    ) -> Option<std::path::PathBuf> {
        if code_source_url.ends_with('/') {
            return None;
        }
        for entry in self.iter() {
            if let ClassPathEntry::Jar(jar) = entry
                && Self::code_source_url_for_entry(entry).as_deref() == Some(code_source_url)
                && let Some(local_path) = jar.local_path().await
                && jar.has_signature_files().await.unwrap_or(false)
            {
                return Some(local_path);
            }
        }
        None
    }

    /// Read raw class file bytes and optional code source URL from the class path without mutating
    /// shared caches (used when `ClassFileTransformer`s are active).
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    pub async fn read_class_bytes_with_code_source<S: AsRef<str>>(
        &self,
        name: S,
        include_code_source: bool,
    ) -> Result<(Vec<u8>, Option<String>)> {
        let name = name.as_ref();
        for class_path_entry in self.iter() {
            if let Ok(bytes) = class_path_entry.read_class_bytes(name).await {
                let code_source_url = if include_code_source {
                    Self::code_source_url_for_entry(class_path_entry)
                } else {
                    None
                };
                return Ok((bytes, code_source_url));
            }
        }
        Err(ClassNotFound(name.to_string()))
    }

    /// Read a class, optionally resolving its code source URL.
    ///
    /// Root class loaders omit code sources, so they can skip the filesystem queries used to
    /// construct a URL that would otherwise be discarded.
    pub(crate) async fn read_class_with_code_source<S: AsRef<str>>(
        &self,
        name: S,
        include_code_source: bool,
    ) -> Result<Arc<ClassFile<'static>>> {
        let name = name.as_ref();

        for class_path_entry in self.iter() {
            if let Ok(mut class_file) = class_path_entry.read_class_shared(name).await {
                let source = class_path_entry.name().to_string_lossy();
                info!("load class {name} source: {source}");
                if !include_code_source {
                    if class_file.code_source_url.is_some() {
                        Arc::make_mut(&mut class_file).code_source_url = None;
                    }
                    return Ok(class_file);
                }
                let code_source_url = Self::code_source_url_for_entry(class_path_entry);
                if class_file.code_source_url != code_source_url {
                    Arc::make_mut(&mut class_file).code_source_url = code_source_url;
                }
                return Ok(class_file);
            }
        }

        Err(ClassNotFound(name.to_string()))
    }

    /// Read a resource from the class path.
    ///
    /// # Errors
    ///
    /// if a matching resource cannot be read.
    pub async fn read_resource<S: AsRef<str>>(
        &self,
        module: Option<&str>,
        name: S,
    ) -> Result<Option<Vec<u8>>> {
        let name = name.as_ref();
        for class_path_entry in self.iter() {
            if let Some(bytes) = class_path_entry.read_resource(module, name).await? {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }

    /// Get the class names in the class path.
    ///
    /// # Errors
    ///
    /// if the class names cannot be read.
    pub async fn class_names(&self) -> Result<Vec<String>> {
        let mut classes = Vec::new();
        for class_path_entry in self.iter() {
            let class_names = class_path_entry.class_names().await?;
            classes.extend(class_names);
        }
        classes.sort();
        Ok(classes)
    }
}

/// Into iterator for `ClassPath`.
impl IntoIterator for ClassPath {
    type Item = ClassPathEntry;
    type IntoIter = std::vec::IntoIter<ClassPathEntry>;

    fn into_iter(self) -> Self::IntoIter {
        self.class_path.into_iter()
    }
}

impl Display for ClassPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(target_os = "windows")]
        let path_separator = ";";
        #[cfg(not(target_os = "windows"))]
        let path_separator = ":";

        let class_path = self
            .class_path
            .iter()
            .map(|entry| entry.name().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(path_separator);
        write!(f, "{class_path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Result;
    use std::path::PathBuf;

    #[cfg(all(feature = "url", target_family = "wasm"))]
    #[tokio::test]
    async fn url_archives_report_the_wasm_platform_limit() {
        use crate::Error::{ArchiveError, ClassNotFound};

        let url = "https://example.invalid/classes.jar";
        let entry = ClassPathEntry::new(url);
        assert!(matches!(entry, ClassPathEntry::Jar(_)));
        let reason = format!("URL based archives are not supported on wasm: {url}");
        assert!(
            matches!(entry.class_names().await, Err(ArchiveError(message)) if message == reason)
        );
        assert!(
            matches!(entry.read_class("Remote").await, Err(ArchiveError(message)) if message == reason)
        );
        let path = ClassPath::new(vec![entry]);
        assert!(
            matches!(path.class_names().await, Err(ArchiveError(message)) if message == reason)
        );
        assert!(
            matches!(path.read_class("Remote").await, Err(ClassNotFound(name)) if name == "Remote")
        );
    }

    #[cfg(target_os = "windows")]
    const PATH_SEPARATOR: &str = ";";
    #[cfg(not(target_os = "windows"))]
    const PATH_SEPARATOR: &str = ":";

    #[test]
    fn test_new() {
        let class_path = ClassPath::new(vec![ClassPathEntry::new("."), ClassPathEntry::new("..")]);
        assert_eq!(format!(".{PATH_SEPARATOR}.."), class_path.to_string());
    }

    #[test]
    fn test_from() {
        let class_path = ClassPath::from(&[".", ".."]);
        assert_eq!(format!(".{PATH_SEPARATOR}.."), class_path.to_string());
    }

    #[test]
    fn test_iter() {
        let class_path = ClassPath::from(&[".", ".."]);
        let mut iter = class_path.iter();
        assert_eq!(
            ".",
            iter.next()
                .expect("next")
                .name()
                .to_string_lossy()
                .to_string()
        );
        assert_eq!(
            "..",
            iter.next()
                .expect("next")
                .name()
                .to_string_lossy()
                .to_string()
        );
    }

    #[test]
    fn test_into_iter() {
        let class_path = ClassPath::from(&[".", ".."]);
        let mut iter = class_path.into_iter();
        assert_eq!(
            ".",
            iter.next()
                .expect("next")
                .name()
                .to_string_lossy()
                .to_string()
        );
        assert_eq!(
            "..",
            iter.next()
                .expect("next")
                .name()
                .to_string_lossy()
                .to_string()
        );
    }

    #[tokio::test]
    async fn test_read_class() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");

        let class_path_entries = [
            classes_directory.to_string_lossy().to_string(),
            classes_jar.to_string_lossy().to_string(),
            #[cfg(all(feature = "url", not(target_family = "wasm")))]
            crate::test_jar::serve_jar()
                .await?
                .replace("http://", "http//"),
        ];

        let class_path_entry = ClassPath::from(&class_path_entries);

        let class_file = class_path_entry.read_class("HelloWorld").await?;
        assert_eq!("HelloWorld", class_file.class_name()?);
        assert!(
            class_file
                .code_source_url
                .as_deref()
                .is_some_and(|url| url.starts_with("file:") && url.ends_with('/'))
        );

        #[cfg(all(feature = "url", not(target_family = "wasm")))]
        {
            let class_file = class_path_entry.read_class("fixture/Remote").await?;
            assert_eq!("fixture/Remote", class_file.class_name()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_read_class_from_memory() -> Result<()> {
        let memory = crate::Memory::new("generated");
        memory
            .add_class(include_bytes!("../../classes/Minimum.class"))
            .await?;
        let class_path = ClassPath::new(vec![ClassPathEntry::Memory(memory)]);

        let class_file = class_path.read_class("Minimum").await?;

        assert_eq!("Minimum", class_file.class_name()?);
        assert_eq!(None, class_file.code_source_url);
        Ok(())
    }

    #[tokio::test]
    async fn test_read_resource() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let missing_directory = cargo_manifest.join("missing");
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path = ClassPath::new(vec![
            ClassPathEntry::new(missing_directory),
            ClassPathEntry::new(classes_directory),
        ]);
        assert!(
            class_path
                .read_resource(None, "HelloWorld.class")
                .await?
                .is_some()
        );
        assert!(
            class_path
                .read_resource(None, "missing.resource")
                .await?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_class_names() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");

        let class_path_entries = [
            classes_directory.to_string_lossy().to_string(),
            classes_jar.to_string_lossy().to_string(),
            #[cfg(all(feature = "url", not(target_family = "wasm")))]
            crate::test_jar::serve_jar()
                .await?
                .replace("http://", "http//"),
        ];

        let class_path_entry = ClassPath::from(&class_path_entries);

        let class_names = class_path_entry.class_names().await?;
        assert!(class_names.contains(&"HelloWorld".to_string()));

        #[cfg(all(feature = "url", not(target_family = "wasm")))]
        {
            assert!(class_names.contains(&"fixture/Remote".to_string()));
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_signed_jar_detection_and_code_source_lookup() -> Result<()> {
        use std::io::Write;

        let dir = tempfile::tempdir()?;
        let unsigned_path = dir.path().join("unsigned.jar");
        {
            let file = std::fs::File::create(&unsigned_path)?;
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("META-INF/MANIFEST.MF", options)?;
            zip.write_all(b"Manifest-Version: 1.0\r\n")?;
            zip.finish()?;
        }

        let signed_path = dir.path().join("signed.jar");
        {
            let file = std::fs::File::create(&signed_path)?;
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("META-INF/MANIFEST.MF", options)?;
            zip.write_all(b"Manifest-Version: 1.0\r\n")?;
            zip.start_file("META-INF/SIGNER.SF", options)?;
            zip.write_all(b"Signature-Version: 1.0\r\n")?;
            zip.start_file("META-INF/SIGNER.RSA", options)?;
            zip.write_all(&[0x30, 0x00])?;
            zip.finish()?;
        }

        let unsigned_entry = ClassPathEntry::new(&unsigned_path);
        let signed_entry = ClassPathEntry::new(&signed_path);
        let unsigned_url =
            ClassPath::code_source_url_for_entry(&unsigned_entry).expect("unsigned url");
        let signed_url = ClassPath::code_source_url_for_entry(&signed_entry).expect("signed url");
        assert!(unsigned_url.starts_with("file:/"));
        assert!(signed_url.starts_with("file:/"));

        let class_path = ClassPath::new(vec![unsigned_entry, signed_entry]);
        assert!(
            class_path
                .signed_jar_path_for_code_source(&unsigned_url)
                .await
                .is_none()
        );
        let found = class_path
            .signed_jar_path_for_code_source(&signed_url)
            .await
            .expect("signed jar path");
        assert_eq!(
            std::fs::canonicalize(&found)?,
            std::fs::canonicalize(&signed_path)?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_class_path_image_path_code_source_and_bytes_edges() -> Result<()> {
        let empty_cp = ClassPath::new(Vec::new());
        assert!(empty_cp.first_image_path().is_none());
        assert!(
            empty_cp
                .signed_jar_path_for_code_source("file:///tmp/dir/")
                .await
                .is_none()
        );

        // Non-existent relative path hits canonicalize() fallback and prepends '/'.
        let rel_entry = ClassPathEntry::new("nonexistent/relative/classes");
        let rel_url = ClassPath::code_source_url_for_entry(&rel_entry).expect("rel url");
        assert!(rel_url.starts_with("file:/nonexistent/relative/classes"));

        #[cfg(feature = "url")]
        {
            let http_entry = ClassPathEntry::new("http://example.invalid/app.jar");
            assert_eq!(
                ClassPath::code_source_url_for_entry(&http_entry).as_deref(),
                Some("http://example.invalid/app.jar")
            );
        }

        // read_class_bytes_with_code_source (with and without code source).
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let cp = ClassPath::new(vec![ClassPathEntry::new(&classes_jar)]);
        let (bytes_with, url_with) = cp
            .read_class_bytes_with_code_source("HelloWorld", true)
            .await?;
        assert_ne!(bytes_with.len(), 0);
        assert!(url_with.is_some());
        let (bytes_without, url_without) = cp
            .read_class_bytes_with_code_source("HelloWorld", false)
            .await?;
        assert_eq!(bytes_with, bytes_without);
        assert!(url_without.is_none());
        let loaded = cp.read_class_with_code_source("HelloWorld", false).await?;
        assert!(loaded.code_source_url.is_none());
        Ok(())
    }
}
