use crate::Error::ClassNotFound;
use crate::Result;
use ristretto_classfile::ClassFile;
use std::ffi::{OsStr, OsString};
use std::fmt::Debug;
use std::io;
use std::path::PathBuf;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use walkdir::WalkDir;

/// A directory in the class path.
#[derive(Clone, Debug)]
pub struct Directory {
    name: OsString,
    path: PathBuf,
}

/// Implement the `Directory` struct.
impl Directory {
    /// Create a new directory from a path.
    pub fn new<S: AsRef<OsStr>>(path: S) -> Self {
        let path = path.as_ref();
        Self {
            name: path.to_os_string(),
            path: PathBuf::from(path),
        }
    }

    /// Get the name of the directory.
    pub fn name(&self) -> &OsString {
        &self.name
    }

    /// Read raw class file bytes from the directory without caching.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    #[cfg_attr(
        target_family = "wasm",
        expect(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    pub async fn read_class_bytes<S: AsRef<str>>(&self, name: S) -> Result<Vec<u8>> {
        let name = name.as_ref();
        let parts = name.split(['.', '/']).collect::<Vec<_>>();
        let path = self.path.clone();
        let path = parts.iter().fold(path, |path, part| path.join(part));
        let path = path.with_extension("class");

        #[cfg(not(target_family = "wasm"))]
        let bytes = tokio::fs::read(path).await.map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ClassNotFound(name.to_string())
            } else {
                crate::Error::IoError(error)
            }
        })?;

        #[cfg(target_family = "wasm")]
        let bytes = std::fs::read(path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ClassNotFound(name.to_string())
            } else {
                crate::Error::IoError(error)
            }
        })?;

        Ok(bytes)
    }

    /// Read a class from the directory.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    pub async fn read_class<S: AsRef<str>>(&self, name: S) -> Result<ClassFile<'static>> {
        let bytes = self.read_class_bytes(name).await?;
        let class_file = ClassFile::from_bytes(&bytes)?;
        Ok(class_file)
    }

    /// Read a resource from the directory.
    ///
    /// # Errors
    ///
    /// if the resource cannot be read.
    #[cfg_attr(
        target_family = "wasm",
        expect(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    pub async fn read_resource<S: AsRef<str>>(&self, name: S) -> Result<Option<Vec<u8>>> {
        let name = name.as_ref();
        let path = self.path.join(name);

        #[cfg(not(target_family = "wasm"))]
        let bytes = match tokio::fs::read(path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(crate::Error::IoError(error)),
        };

        #[cfg(target_family = "wasm")]
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(crate::Error::IoError(error)),
        };

        Ok(Some(bytes))
    }

    /// Get the class names in the directory.
    ///
    /// # Errors
    ///
    /// if the class names cannot be read.
    #[expect(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn class_names(&self) -> Result<Vec<String>> {
        let path = self.path.clone();
        #[cfg_attr(all(target_family = "wasm", target_os = "unknown"), expect(unused_mut))]
        let mut classes = Vec::new();
        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        for entry in WalkDir::new(path)
            .follow_links(true)
            .into_iter()
            .filter_map(Result::ok)
        {
            let file_name = entry.file_name().to_string_lossy();
            if file_name.ends_with(".class") {
                let class_name = file_name.replace(".class", "");
                classes.push(class_name);
            }
        }
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        let _ = path;
        Ok(classes)
    }
}

/// Implement the `PartialEq` trait for `Directory`.
impl PartialEq for Directory {
    /// Compare two directories.
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new() {
        let directory = Directory::new("test");
        assert_eq!("test", directory.name());
    }

    #[test]
    fn test_equality() {
        let directory1 = Directory::new("test");
        let directory2 = Directory::new("test");
        assert_eq!(directory1, directory2);
    }

    #[test]
    fn test_inequality() {
        let directory1 = Directory::new("test1");
        let directory2 = Directory::new("test2");
        assert_ne!(directory1, directory2);
    }

    #[tokio::test]
    async fn test_read_class_invalid_directory() {
        let directory = Directory::new("foo");
        let result = directory.read_class("HelloWorld").await;
        assert!(matches!(result, Err(ClassNotFound(_))));
    }

    #[tokio::test]
    async fn test_read_class() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let directory = Directory::new(classes_directory);
        // Read the class file twice to test caching
        for _ in 0..2 {
            let class_file = directory.read_class("HelloWorld").await?;
            assert_eq!("HelloWorld", class_file.class_name()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_read_class_invalid_class_name() {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let directory = Directory::new(classes_directory);
        let result = directory.read_class("Foo").await;
        assert!(matches!(result, Err(ClassNotFound(_))));
    }

    #[tokio::test]
    async fn test_read_resource() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let directory = Directory::new(classes_directory);
        assert!(directory.read_resource("HelloWorld.class").await?.is_some());
        assert!(directory.read_resource("missing.resource").await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_class_names() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let directory = Directory::new(classes_directory);
        let class_names = directory.class_names().await?;
        assert!(class_names.contains(&"HelloWorld".to_string()));
        Ok(())
    }
}
