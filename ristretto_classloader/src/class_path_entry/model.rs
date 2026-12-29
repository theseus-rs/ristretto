use crate::Result;
use crate::class_path_entry::directory::Directory;
use crate::class_path_entry::image::Image;
use crate::class_path_entry::jar::Jar;
use crate::class_path_entry::memory::Memory;
use ristretto_classfile::ClassFile;
use std::ffi::{OsStr, OsString};
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::Arc;

/// Represents a class path entry.
#[derive(Clone, Debug, PartialEq)]
pub enum ClassPathEntry {
    Directory(Directory),
    Image(Image),
    Jar(Jar),
    Memory(Memory),
}

/// Implementation for `ClassPathEntry`.
impl ClassPathEntry {
    /// Create a new class path entry.
    pub fn new<S: AsRef<OsStr>>(path: S) -> Self {
        let path = path.as_ref();

        #[cfg(feature = "url")]
        {
            let path_str = path.to_string_lossy();
            if path_str.starts_with("https://") || path_str.starts_with("http://") {
                return Self::Jar(Jar::from_url(path_str));
            }
        }

        let path_buf = PathBuf::from(path);
        if path_buf.is_file() {
            if let Some(file_name) = path_buf.file_name()
                && file_name == "modules"
                && let Ok(image) = Image::new(path)
            {
                return Self::Image(image);
            }
            Self::Jar(Jar::new(path))
        } else {
            Self::Directory(Directory::new(path))
        }
    }

    /// Get the name of the class path entry.
    #[must_use]
    pub fn name(&self) -> &OsString {
        match self {
            Self::Directory(directory) => directory.name(),
            Self::Image(image) => image.name(),
            Self::Jar(jar) => jar.name(),
            Self::Memory(memory) => memory.name(),
        }
    }

    /// Read raw class file bytes from this entry without mutating shared caches.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub async fn read_class_bytes<S: AsRef<str>>(&self, name: S) -> Result<Vec<u8>> {
        match self {
            Self::Directory(directory) => directory.read_class_bytes(name).await,
            Self::Image(image) => image.read_class_bytes(name).await,
            Self::Jar(jar) => jar.read_class_bytes(name).await,
            Self::Memory(memory) => memory.read_class_bytes(name).await,
        }
    }

    /// Read a class from the class path entry.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub async fn read_class<S: AsRef<str>>(&self, name: S) -> Result<ClassFile<'static>> {
        match self {
            Self::Directory(directory) => directory.read_class(name).await,
            Self::Image(image) => image.read_class(name).await,
            Self::Jar(jar) => jar.read_class(name).await,
            Self::Memory(memory) => memory.read_class(name).await,
        }
    }

    pub(crate) async fn read_class_shared<S: AsRef<str>>(
        &self,
        name: S,
    ) -> Result<Arc<ClassFile<'static>>> {
        match self {
            Self::Image(image) => image.read_class_shared(name).await,
            Self::Jar(jar) => jar.read_class_shared(name).await,
            _ => self.read_class(name).await.map(Arc::new),
        }
    }

    /// Read a resource from the class path entry.
    ///
    /// # Errors
    ///
    /// if the resource cannot be read.
    pub async fn read_resource<S: AsRef<str>>(
        &self,
        module: Option<&str>,
        name: S,
    ) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Directory(directory) => directory.read_resource(name).await,
            Self::Image(image) => image.read_resource(module, name).await,
            Self::Jar(jar) => jar.read_resource(name).await,
            Self::Memory(memory) => memory.read_resource(name).await,
        }
    }

    /// Get the class names in the class path entry.
    ///
    /// # Errors
    ///
    /// if the class names cannot be read.
    pub async fn class_names(&self) -> Result<Vec<String>> {
        match self {
            Self::Directory(directory) => directory.class_names().await,
            Self::Image(image) => image.class_names().await,
            Self::Jar(jar) => jar.class_names().await,
            Self::Memory(memory) => memory.class_names().await,
        }
    }
}

/// Represents a Jar manifest.
///
/// # References
/// - [JAR File Specification](https://docs.oracle.com/en/java/javase/22/docs/specs/jar/jar.html)
#[derive(Debug)]
struct Manifest {
    class_path: String,
    main_class: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    //
    // Directory Tests
    //

    #[test]
    fn test_new_directory() {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path_entry = ClassPathEntry::new(classes_directory.clone());

        assert!(matches!(class_path_entry, ClassPathEntry::Directory(_)));
        assert_eq!(
            class_path_entry.name().to_string_lossy(),
            classes_directory.to_string_lossy()
        );
    }

    #[tokio::test]
    async fn test_read_class_directory() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path_entry = ClassPathEntry::new(classes_directory.clone());
        let class_file = class_path_entry.read_class("HelloWorld").await?;

        assert!(matches!(class_path_entry, ClassPathEntry::Directory(_)));
        assert_eq!(
            class_path_entry.name().to_string_lossy(),
            classes_directory.to_string_lossy()
        );
        assert_eq!("HelloWorld", class_file.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_read_resource_entries() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let directory = ClassPathEntry::new(classes_directory);
        assert!(
            directory
                .read_resource(None, "HelloWorld.class")
                .await?
                .is_some()
        );

        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let jar = ClassPathEntry::new(classes_jar);
        assert!(jar.read_resource(None, "HelloWorld.class").await?.is_some());

        let (java_home, _java_version, _class_loader) =
            crate::runtime::default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        if image_path.exists() {
            let image = ClassPathEntry::Image(Image::new(image_path)?);
            assert!(
                image
                    .read_resource(Some("java.base"), "java/lang/Object.class")
                    .await?
                    .is_some()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_memory_entry_dispatch() -> Result<()> {
        let bytes = include_bytes!("../../../classes/Minimum.class");
        let memory = Memory::new("generated");
        memory.add_class(bytes).await?;
        let entry = ClassPathEntry::Memory(memory);

        assert_eq!(OsStr::new("generated"), entry.name());
        assert_eq!("Minimum", entry.read_class("Minimum").await?.class_name()?);
        assert_eq!(
            Some(bytes.as_slice()),
            entry
                .read_resource(Some("ignored.module"), "Minimum.class")
                .await?
                .as_deref()
        );
        assert_eq!(["Minimum"], entry.class_names().await?.as_slice());
        Ok(())
    }

    #[tokio::test]
    async fn test_class_names_directory() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path_entry = ClassPathEntry::new(classes_directory);
        let class_names = class_path_entry.class_names().await?;
        assert!(class_names.contains(&"HelloWorld".to_string()));
        Ok(())
    }

    //
    // Jar Tests
    //

    #[test]
    fn test_new_jar() {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let class_path_entry = ClassPathEntry::new(classes_jar.clone());

        assert!(matches!(class_path_entry, ClassPathEntry::Jar(_)));
        assert_eq!(
            class_path_entry.name().to_string_lossy(),
            classes_jar.to_string_lossy()
        );
    }

    #[tokio::test]
    async fn test_read_class_jar() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let class_path_entry = ClassPathEntry::new(classes_jar.clone());
        let class_file = class_path_entry.read_class("HelloWorld").await?;

        assert!(matches!(class_path_entry, ClassPathEntry::Jar(_)));
        assert_eq!(
            class_path_entry.name().to_string_lossy(),
            classes_jar.to_string_lossy()
        );
        assert_eq!("HelloWorld", class_file.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_class_names_jar() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_jar = cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar");
        let class_path_entry = ClassPathEntry::new(classes_jar);
        let class_names = class_path_entry.class_names().await?;
        assert!(class_names.contains(&"HelloWorld".to_string()));
        Ok(())
    }

    //
    // Url Tests
    //

    #[cfg(feature = "url")]
    #[test]
    fn test_new_url() {
        let url = "https://example.invalid/classes.jar";
        let class_path_entry = ClassPathEntry::new(url);

        assert!(matches!(class_path_entry, ClassPathEntry::Jar(_)));
        assert_eq!(class_path_entry.name(), url);
    }

    #[cfg(all(feature = "url", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_read_class_url() -> Result<()> {
        let url = crate::test_jar::serve_jar().await?;
        let class_path_entry = ClassPathEntry::new(&url);
        let class_file = class_path_entry.read_class("fixture/Remote").await?;

        assert!(matches!(class_path_entry, ClassPathEntry::Jar(_)));
        assert_eq!(class_path_entry.name(), url.as_str());
        assert_eq!("fixture/Remote", class_file.class_name()?);
        Ok(())
    }

    #[cfg(all(feature = "url", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_class_names_url() -> Result<()> {
        let url = crate::test_jar::serve_jar().await?;
        let class_path_entry = ClassPathEntry::new(&url);
        let class_names = class_path_entry.class_names().await?;
        assert!(class_names.contains(&"fixture/Remote".to_string()));
        Ok(())
    }

    #[tokio::test]
    async fn test_read_class_bytes_and_image_dispatch() -> Result<()> {
        let bytes = include_bytes!("../../../classes/Minimum.class");
        let memory = Memory::new("mem-bytes");
        memory.add_class(bytes).await?;
        let mem_entry = ClassPathEntry::Memory(memory);
        assert_eq!(mem_entry.read_class_bytes("Minimum").await?, bytes);
        assert!(mem_entry.read_class_bytes("Missing").await.is_err());

        let (java_home, _version, _loader) = crate::runtime::default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        if image_path.exists() {
            let image_entry = ClassPathEntry::Image(Image::new(image_path)?);
            let obj_bytes = image_entry.read_class_bytes("java/lang/Object").await?;
            assert_ne!(obj_bytes.len(), 0);
            let obj_cf = image_entry.read_class("java/lang/Object").await?;
            assert_eq!(obj_cf.class_name()?, "java/lang/Object");
        }
        Ok(())
    }
}
