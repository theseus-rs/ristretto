use crate::Error::{ArchiveError, ClassNotFound, FileNotFound, ParseError};
use crate::Result;
use crate::class_path_entry::manifest::Manifest;
use ahash::RandomState;
use dashmap::DashMap;
use ristretto_classfile::ClassFile;
use std::ffi::{OsStr, OsString};
use std::fmt::Debug;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fs, io};
use tokio::sync::RwLock;
use zip::ZipArchive;

type JarClassCache = DashMap<Box<str>, Arc<ClassFile<'static>>, RandomState>;

/// A jar or zip in the class path.
///
/// # References
/// - [JAR File Specification](https://docs.oracle.com/en/java/javase/22/docs/specs/jar/jar.html)
#[derive(Debug)]
pub struct Jar {
    name: OsString,
    archive: Arc<RwLock<Archive>>,
    classes: Arc<JarClassCache>,
    no_classes: Arc<AtomicBool>,
}

/// Implement the `Jar` struct.
impl Jar {
    /// Create new jar from a path.
    pub fn new<S: AsRef<OsStr>>(path: S) -> Self {
        let path = path.as_ref();
        let archive = Archive::from_path(PathBuf::from(path));

        Self {
            name: path.to_os_string(),
            archive: Arc::new(RwLock::new(archive)),
            classes: Arc::new(DashMap::with_hasher(RandomState::new())),
            no_classes: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create new jar from url.
    #[cfg(feature = "url")]
    pub fn from_url<S: AsRef<str>>(url: S) -> Self {
        let url = url.as_ref();
        let archive = Archive::from_url(url);

        Self {
            name: OsString::from(url),
            archive: Arc::new(RwLock::new(archive)),
            classes: Arc::new(DashMap::with_hasher(RandomState::new())),
            no_classes: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create new jar from bytes.
    pub fn from_bytes<S: AsRef<OsStr>>(name: S, bytes: Vec<u8>) -> Self {
        let name = name.as_ref();
        let archive = Archive::from_bytes(bytes);

        Self {
            name: name.to_os_string(),
            archive: Arc::new(RwLock::new(archive)),
            classes: Arc::new(DashMap::with_hasher(RandomState::new())),
            no_classes: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Get the name of the jar.
    pub fn name(&self) -> &OsString {
        &self.name
    }

    /// Get the local filesystem path of the jar, if loaded from disk.
    pub async fn local_path(&self) -> Option<PathBuf> {
        let archive = self.archive.read().await;
        archive.path.clone()
    }

    /// Check whether this JAR archive contains signing-related files under `META-INF/`
    /// (`.SF`, `.DSA`, `.RSA`, or `.EC`).
    ///
    /// # Errors
    ///
    /// if the archive cannot be read.
    pub async fn has_signature_files(&self) -> Result<bool> {
        let mut archive = self.archive.write().await;
        archive.has_signature_files().await
    }

    /// Get the manifest of the jar.
    ///
    /// # Errors
    ///
    /// if the manifest cannot be read.
    pub async fn manifest(&self) -> Result<Manifest> {
        let file_name = "META-INF/MANIFEST.MF";
        let Some(file) = self.read_file(file_name).await? else {
            return Err(FileNotFound(file_name.to_string()));
        };
        let file = String::from_utf8(file).map_err(|error| ParseError(error.to_string()))?;
        let manifest = Manifest::from_str(file.as_str())?;
        Ok(manifest)
    }

    /// Read a file from the jar.
    ///
    /// # Errors
    ///
    /// if the file is not found or cannot be read.
    pub async fn read_file<S: AsRef<str>>(&self, name: S) -> Result<Option<Vec<u8>>> {
        let mut archive = self.archive.write().await;
        archive.load_file(name.as_ref()).await
    }

    /// Read raw class file bytes from the jar without mutating the cached class map.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    pub async fn read_class_bytes<S: AsRef<str>>(&self, name: S) -> Result<Vec<u8>> {
        let name = name.as_ref();
        let mut archive = self.archive.write().await;
        let entry_name = if archive.is_module().await? {
            format!("classes/{name}.class")
        } else {
            format!("{name}.class")
        };
        let Some(bytes) = archive.load_file(&entry_name).await? else {
            return Err(ClassNotFound(name.to_string()));
        };
        Ok(bytes)
    }

    /// Read a class from the jar.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    pub async fn read_class<S: AsRef<str>>(&self, name: S) -> Result<ClassFile<'static>> {
        Ok(Arc::unwrap_or_clone(self.read_class_shared(name).await?))
    }

    /// Reuse verified definitions while retaining loader-local runtime state.
    pub(crate) async fn read_class_shared<S: AsRef<str>>(
        &self,
        name: S,
    ) -> Result<Arc<ClassFile<'static>>> {
        let name = name.as_ref();
        if let Some(cached) = self.classes.get(name) {
            return Ok(Arc::clone(cached.value()));
        }
        if self.no_classes.load(Ordering::Acquire) {
            return Err(ClassNotFound(name.to_string()));
        }
        let mut archive = self.archive.write().await;
        if let Some(cached) = self.classes.get(name) {
            return Ok(Arc::clone(cached.value()));
        }
        let class_file = if archive.is_module().await? {
            let name = ["classes/", name].concat();
            archive.load_class_file(name.as_str()).await?
        } else {
            archive.load_class_file(name).await?
        };
        let Some(class_file) = class_file else {
            if archive.has_no_class_entries().await? {
                self.no_classes.store(true, Ordering::Release);
            }
            return Err(ClassNotFound(name.to_string()));
        };
        let class_file = Arc::new(class_file);
        self.classes
            .insert(Box::from(name), Arc::clone(&class_file));
        Ok(class_file)
    }

    /// Read a resource from the jar.
    ///
    /// # Errors
    ///
    /// if the resource cannot be read.
    pub async fn read_resource<S: AsRef<str>>(&self, name: S) -> Result<Option<Vec<u8>>> {
        let name = name.as_ref();
        let mut archive = self.archive.write().await;
        if archive.is_module().await? {
            let module_name = ["classes/", name].concat();
            if let Some(bytes) = archive.load_file(&module_name).await? {
                return Ok(Some(bytes));
            }
        }
        archive.load_file(name).await
    }

    /// Get the class names in the jar.
    ///
    /// # Errors
    ///
    /// if the class names cannot be read.
    pub async fn class_names(&self) -> Result<Vec<String>> {
        let mut archive = self.archive.write().await;
        let is_module = archive.is_module().await?;
        let zip_archive = archive.zip_archive().await?;
        let mut classes = Vec::new();
        for i in 0..zip_archive.len() {
            let file = zip_archive.by_index(i)?;
            let file_name = file.name()?;
            if file_name.ends_with("class") {
                let mut class_name = file_name.replace(".class", "");
                if is_module {
                    class_name = class_name
                        .strip_prefix("classes/")
                        .unwrap_or_default()
                        .to_string();
                }
                classes.push(class_name);
            }
        }
        Ok(classes)
    }
}

/// Implement the `PartialEq` trait for `Jar`.
impl PartialEq for Jar {
    /// Compare two jars by their paths.
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

/// Underlying seekable reader for a [`ZipArchive`], streaming local JAR files directly from the
/// OS page cache instead of pinning a full duplicate `Vec<u8>` in anonymous memory.
#[derive(Debug)]
enum ArchiveReader {
    #[cfg(not(target_family = "wasm"))]
    File(io::BufReader<fs::File>),
    Memory(io::Cursor<Vec<u8>>),
}

impl io::Read for ArchiveReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::File(file) => file.read(buf),
            Self::Memory(cursor) => cursor.read(buf),
        }
    }
}

impl io::Seek for ArchiveReader {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::File(file) => file.seek(pos),
            Self::Memory(cursor) => cursor.seek(pos),
        }
    }
}

/// The source of the archive.
#[expect(clippy::struct_field_names)]
#[derive(Debug)]
struct Archive {
    path: Option<PathBuf>,
    url: Option<String>,
    bytes: Option<Arc<[u8]>>,
    zip_archive: Option<ZipArchive<ArchiveReader>>,
    is_module: Option<bool>,
    has_signature_files: Option<bool>,
    has_class_entries: Option<bool>,
}

/// Implement the `Archive` enum.
impl Archive {
    /// Create a new archive source from a path.
    fn from_path(path: PathBuf) -> Self {
        let path = Some(path);
        Self {
            path,
            url: None,
            bytes: None,
            zip_archive: None,
            is_module: None,
            has_signature_files: None,
            has_class_entries: None,
        }
    }

    /// Create a new archive source from a url.
    fn from_url<S: AsRef<str>>(url: S) -> Self {
        let url = url.as_ref().to_string();
        Self {
            path: None,
            url: Some(url),
            bytes: None,
            zip_archive: None,
            is_module: None,
            has_signature_files: None,
            has_class_entries: None,
        }
    }

    /// Create a new archive source from bytes.
    ///
    /// # Errors
    ///
    /// if the bytes cannot be read.
    fn from_bytes(bytes: Vec<u8>) -> Self {
        Self {
            path: None,
            url: None,
            bytes: Some(Arc::from(bytes)),
            zip_archive: None,
            is_module: None,
            has_signature_files: None,
            has_class_entries: None,
        }
    }

    /// Create a new archive source from a path.
    ///
    /// # Errors
    ///
    /// if the archive cannot be read.
    #[cfg_attr(
        target_family = "wasm",
        expect(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    async fn zip_archive(&mut self) -> Result<&mut ZipArchive<ArchiveReader>> {
        if let Some(ref mut zip_archive) = self.zip_archive {
            return Ok(zip_archive);
        }

        if let Some(path) = &self.path {
            #[cfg(not(target_family = "wasm"))]
            let archive = {
                let file = fs::File::open(path)?;
                ZipArchive::new(ArchiveReader::File(io::BufReader::new(file)))?
            };
            #[cfg(target_family = "wasm")]
            let archive = {
                // On WASI/JS each `File::read`/`seek` allocates a new JS `readViaStream` handle
                // and chunk buffers; read the archive once into Wasm memory so `ZipArchive`
                // parses entries without hostcall churn or V8 heap exhaustion.
                let bytes = fs::read(path)?;
                ZipArchive::new(ArchiveReader::Memory(io::Cursor::new(bytes)))?
            };
            self.zip_archive = Some(archive);
        } else if let Some(url) = &self.url {
            #[cfg(not(target_family = "wasm"))]
            {
                let client = crate::tls::reqwest_client()?;
                let response = client.get(url).send().await?.error_for_status()?;
                let bytes = response.bytes().await?.to_vec();
                let cursor = io::Cursor::new(bytes);
                let archive = ZipArchive::new(ArchiveReader::Memory(cursor))?;
                self.zip_archive = Some(archive);
            }
            #[cfg(target_family = "wasm")]
            return Err(ArchiveError(
                ["URL based archives are not supported on wasm: ", url].concat(),
            ));
        } else if let Some(bytes) = &self.bytes {
            let bytes = bytes.to_vec();
            let cursor = io::Cursor::new(bytes);
            let archive = ZipArchive::new(ArchiveReader::Memory(cursor))?;
            self.bytes = None;
            self.zip_archive = Some(archive);
        }

        if let Some(ref mut zip_archive) = self.zip_archive {
            Ok(zip_archive)
        } else {
            Err(ArchiveError("No archive source provided".to_string()))
        }
    }

    /// Load class file from a jar.
    ///
    /// # Errors
    ///
    /// if the jar cannot be read or the class file cannot be loaded.
    async fn load_class_file(&mut self, class_name: &str) -> Result<Option<ClassFile<'static>>> {
        let class_file_name = [class_name, ".class"].concat();
        let file = self.load_file(&class_file_name).await?;
        if let Some(bytes) = file {
            let class_file = ClassFile::from_bytes(&bytes)?;
            class_file.verify()?;
            return Ok(Some(class_file));
        }
        Ok(None)
    }

    /// Load file from a jar.
    ///
    /// # Errors
    ///
    /// if the jar cannot be read or the class file cannot be loaded.
    async fn load_file(&mut self, file_name: &str) -> Result<Option<Vec<u8>>> {
        let zip_archive = self.zip_archive().await?;
        if let Some(index) = zip_archive.index_for_name(file_name) {
            let mut file = zip_archive.by_index(index)?;
            let file_size = usize::try_from(file.size())?;
            let mut bytes = Vec::with_capacity(file_size);
            io::copy(&mut file, &mut bytes)?;
            return Ok(Some(bytes));
        }
        Ok(None)
    }

    /// Check if the archive is a module.
    ///
    /// # Errors
    ///
    /// if the module information cannot be read.
    async fn is_module(&mut self) -> Result<bool> {
        if let Some(is_module) = self.is_module {
            Ok(is_module)
        } else {
            let module_info = self.load_class_file("classes/module-info").await?;
            let is_module = module_info.is_some();
            self.is_module = Some(is_module);
            Ok(is_module)
        }
    }

    fn is_signing_related_entry(name: &str) -> bool {
        let Some(rest) = name.get(..9).and_then(|prefix| {
            prefix
                .eq_ignore_ascii_case("META-INF/")
                .then(|| name.get(9..))
                .flatten()
        }) else {
            return false;
        };
        if rest.is_empty() || rest.contains('/') {
            return false;
        }
        std::path::Path::new(rest).extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("SF")
                || ext.eq_ignore_ascii_case("DSA")
                || ext.eq_ignore_ascii_case("RSA")
                || ext.eq_ignore_ascii_case("EC")
        })
    }

    async fn has_no_class_entries(&mut self) -> Result<bool> {
        if let Some(has_classes) = self.has_class_entries {
            return Ok(!has_classes);
        }
        let zip_archive = self.zip_archive().await?;
        let mut has_classes = false;
        for i in 0..zip_archive.len() {
            if let Ok(file) = zip_archive.by_index(i)
                && let Ok(name) = file.name()
                && name.ends_with(".class")
            {
                has_classes = true;
                break;
            }
        }
        self.has_class_entries = Some(has_classes);
        Ok(!has_classes)
    }

    async fn has_signature_files(&mut self) -> Result<bool> {
        if let Some(has_sig) = self.has_signature_files {
            return Ok(has_sig);
        }
        let zip_archive = self.zip_archive().await?;
        let mut has_sig = false;
        for i in 0..zip_archive.len() {
            if let Ok(file) = zip_archive.by_index(i)
                && let Ok(name) = file.name()
                && Self::is_signing_related_entry(&name)
            {
                has_sig = true;
                break;
            }
        }
        self.has_signature_files = Some(has_sig);
        Ok(has_sig)
    }
}

impl Clone for Jar {
    /// Clone the jar.
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            archive: Arc::clone(&self.archive),
            classes: Arc::clone(&self.classes),
            no_classes: Arc::clone(&self.no_classes),
        }
    }
}

#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
mod tests {
    use super::*;
    use crate::Error::ClassFileError;
    use crate::class_path_entry::manifest::{MAIN_CLASS, MANIFEST_VERSION};
    use ristretto_classfile::attributes::{Attribute, ModuleAccessFlags, Requires, RequiresFlags};
    use ristretto_classfile::{ClassAccessFlags, ConstantPool, JAVA_17};
    use std::fs;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use zip::write::SimpleFileOptions;

    fn make_tempdir() -> io::Result<tempfile::TempDir> {
        ristretto_test_util::init_wasi_tempdir();
        tempfile::tempdir()
    }

    #[test]
    fn test_new() {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar = Jar::new(classes_jar);
        assert!(jar.name().to_string_lossy().ends_with("classes.jar"));
    }

    #[tokio::test]
    async fn test_from_bytes() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let bytes = fs::read(classes_jar)?;
        let jar = Jar::from_bytes("test", bytes);
        assert_eq!("test", jar.name().to_string_lossy());
        let class_file = jar.read_class("HelloWorld").await?;
        assert_eq!("HelloWorld", class_file.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_shared_definitions_and_owned_reads_are_isolated() -> Result<()> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../classes/classes.jar");
        let jar = Jar::new(path);
        let shared = jar.read_class_shared("HelloWorld").await?;
        let cloned_jar = jar.clone();
        let repeated = cloned_jar.read_class_shared("HelloWorld").await?;
        assert!(Arc::ptr_eq(&shared, &repeated));
        let mut owned = jar.read_class("HelloWorld").await?;
        owned.methods.clear();
        owned.code_source_url = Some("file:/different.jar".to_owned());
        assert_ne!(shared.methods.len(), 0);
        assert_eq!(None, shared.code_source_url);
        assert_eq!(*shared, *jar.read_class_shared("HelloWorld").await?);
        for _ in 0..2 {
            assert!(jar.read_class_shared("missing").await.is_err());
        }
        assert_eq!(1, jar.classes.len());
        Ok(())
    }

    #[test]
    fn test_equality() {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar1 = Jar::new(classes_jar.clone());
        let jar2 = Jar::new(classes_jar);
        assert_eq!(jar1, jar2);
    }

    #[tokio::test]
    async fn test_read_class() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar = Jar::new(classes_jar);
        // Read the class file twice to test caching
        for _ in 0..2 {
            let class_file = jar.read_class("HelloWorld").await?;
            assert_eq!("HelloWorld", class_file.class_name()?);
        }

        // Test class file initialization
        let result = jar.read_class("Foo").await;
        assert!(matches!(result, Err(ClassNotFound(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_read_manifest() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar = Jar::new(classes_jar);
        let manifest = jar.manifest().await?;
        assert_eq!(Some("1.0"), manifest.attribute(MANIFEST_VERSION));
        assert_eq!(Some("HelloWorld"), manifest.attribute(MAIN_CLASS));
        Ok(())
    }

    #[tokio::test]
    async fn test_read_class_invalid_class_name() {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar = Jar::new(classes_jar);
        let result = jar.read_class("Foo").await;
        assert!(matches!(result, Err(ClassNotFound(_))));
    }

    #[tokio::test]
    async fn test_read_resource() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar = Jar::new(classes_jar);
        assert!(jar.read_resource("HelloWorld.class").await?.is_some());
        assert!(jar.read_resource("missing.resource").await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_read_resource_from_modular_jar() -> Result<()> {
        let temp_dir = make_tempdir()?;
        let jar_path = temp_dir.path().join("module.jar");
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class("module-info")?;
        let module = Attribute::Module {
            name_index: constant_pool.add_utf8("Module")?,
            module: Box::new(ristretto_classfile::attributes::ModuleAttribute {
                module_name_index: constant_pool.add_module("test.module")?,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![Requires {
                    index: constant_pool.add_module("java.base")?,
                    flags: RequiresFlags::MANDATED,
                    version_index: 0,
                }],
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            }),
        };
        let module_info = ClassFile {
            version: JAVA_17,
            constant_pool,
            access_flags: ClassAccessFlags::MODULE,
            this_class,
            attributes: vec![module],
            ..Default::default()
        };
        let mut module_info_bytes = Vec::new();
        module_info.to_bytes(&mut module_info_bytes)?;

        let mut archive = zip::ZipWriter::new(fs::File::create(&jar_path)?);
        archive.start_file("classes/module-info.class", SimpleFileOptions::default())?;
        archive.write_all(&module_info_bytes)?;
        archive.start_file("classes/resource.txt", SimpleFileOptions::default())?;
        archive.write_all(b"module resource")?;
        archive.finish()?;

        let jar = Jar::new(jar_path);
        assert_eq!(
            Some(b"module resource".to_vec()),
            jar.read_resource("resource.txt").await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_class_names() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar = Jar::new(classes_jar);
        let class_names = jar.class_names().await?;
        assert!(class_names.contains(&"HelloWorld".to_string()));
        Ok(())
    }

    #[tokio::test]
    async fn test_bad_class_file() -> Result<()> {
        let temp_dir = make_tempdir()?;

        // Create a jar with a bad class file
        let jar_path = temp_dir.path().join("invalid.jar");
        let mut archive = zip::ZipWriter::new(fs::File::create(&jar_path)?);
        archive.start_file("HelloWorld.class", SimpleFileOptions::default())?;
        archive.write_all(&[0x00, 0x01, 0x02])?;
        archive.finish()?;

        // Test reading the class file
        let jar = Jar::new(jar_path);
        let result = jar.read_class("HelloWorld").await;
        assert!(matches!(result, Err(ClassFileError(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_invalid_class_file() -> Result<()> {
        let temp_dir = make_tempdir()?;

        // Create an invalid class file
        let class_file = ClassFile {
            this_class: 42,
            ..Default::default()
        };
        let mut bytes = Vec::new();
        class_file.to_bytes(&mut bytes)?;

        // Create a jar with an invalid class file
        let jar_path = temp_dir.path().join("invalid.jar");
        let mut archive = zip::ZipWriter::new(fs::File::create(&jar_path)?);
        archive.start_file("HelloWorld.class", SimpleFileOptions::default())?;
        archive.write_all(bytes.as_slice())?;
        archive.finish()?;

        // Test reading the class file
        let jar = Jar::new(jar_path);
        let result = jar.read_class("HelloWorld").await;
        assert!(matches!(result, Err(ClassFileError(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_archive_zip_archive_error() {
        let mut archive = Archive {
            path: None,
            url: None,
            bytes: None,
            zip_archive: None,
            is_module: None,
            has_signature_files: None,
            has_class_entries: None,
        };
        let result = archive.zip_archive().await;
        assert!(matches!(result, Err(ArchiveError(_))));
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_archive_from_url() -> Result<()> {
        let mut archive = Archive::from_url(crate::test_jar::serve_jar().await?);
        assert!(!archive.zip_archive().await?.is_empty());
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_archive_http_error() -> Result<()> {
        let url =
            crate::test_jar::serve_response("503 Service Unavailable", b"offline".to_vec()).await?;
        let mut archive = Archive::from_url(url);
        assert!(
            matches!(archive.zip_archive().await, Err(crate::Error::RequestError(message)) if message.contains("503"))
        );
        Ok(())
    }

    #[cfg(all(feature = "url", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_from_url_read_class() -> Result<()> {
        let jar = Jar::from_url(crate::test_jar::serve_jar().await?);
        // Read the class file twice to test caching
        for _ in 0..2 {
            let class_file = jar.read_class("fixture/Remote").await?;
            assert_eq!("fixture/Remote", class_file.class_name()?);
        }

        // Test class file initialization
        let result = jar.read_class("Foo").await;
        assert!(matches!(result, Err(ClassNotFound(_))));
        Ok(())
    }

    #[cfg(all(feature = "url", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_from_url_read_names() -> Result<()> {
        let jar = Jar::from_url(crate::test_jar::serve_jar().await?);
        let class_names = jar.class_names().await?;
        assert!(class_names.contains(&"fixture/Remote".to_string()));
        Ok(())
    }

    #[tokio::test]
    async fn test_jmod_classes_prefix_and_missing_manifest() -> Result<()> {
        let mut cp = ConstantPool::new();
        let this_class = cp.add_class("module-info")?;
        let module = Attribute::Module {
            name_index: cp.add_utf8("Module")?,
            module: Box::new(ristretto_classfile::attributes::ModuleAttribute {
                module_name_index: cp.add_module("test.jmod")?,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![Requires {
                    index: cp.add_module("java.base")?,
                    flags: RequiresFlags::MANDATED,
                    version_index: 0,
                }],
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            }),
        };
        let mod_cf = ClassFile {
            version: JAVA_17,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class,
            attributes: vec![module],
            ..Default::default()
        };
        let mut mod_bytes = Vec::new();
        mod_cf.to_bytes(&mut mod_bytes)?;
        let min_bytes = include_bytes!("../../../classes/Minimum.class");

        let cursor = io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let opts = SimpleFileOptions::default();
        writer.start_file("classes/module-info.class", opts)?;
        writer.write_all(&mod_bytes)?;
        writer.start_file("classes/Minimum.class", opts)?;
        writer.write_all(min_bytes)?;
        let archive_bytes = writer.finish()?.into_inner();

        let jar = Jar::from_bytes("test.jmod", archive_bytes);
        // No manifest present -> FileNotFound.
        assert!(matches!(jar.manifest().await, Err(FileNotFound(_))));
        // Module layout strips/prepends `classes/`.
        assert_eq!(jar.read_class_bytes("Minimum").await?, min_bytes);
        assert_eq!(jar.read_class("Minimum").await?.class_name()?, "Minimum");
        assert_eq!(
            jar.read_resource("classes/Minimum.class").await?.as_deref(),
            Some(min_bytes.as_slice())
        );
        let names = jar.class_names().await?;
        assert!(names.contains(&"Minimum".to_string()));
        Ok(())
    }
}
