//! Pluggable virtual file system abstraction supporting native disks, in-memory compilation,
//! WASI browser mounts, and LSP unsaved overlays.

use ahash::AHashMap;
use parking_lot::RwLock;
use std::fmt::Debug;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Random-access input for archives, shared by disk and in-memory filesystems.
pub trait SeekableInput: io::Read + io::Seek + Send + Sync {}

impl<T: io::Read + io::Seek + Send + Sync> SeekableInput for T {}

/// Abstraction over file reads and directory traversal for batch compilation and LSP workspaces.
pub trait VirtualFileSystem: Debug + Send + Sync {
    /// Read the complete bytes of `path`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the file does not exist or cannot be read.
    fn read_bytes(&self, path: &Path) -> io::Result<Vec<u8>>;

    /// Open a seekable input without requiring native archives to fit into memory.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the file cannot be opened.
    fn open_seekable(&self, path: &Path) -> io::Result<Box<dyn SeekableInput>> {
        Ok(Box::new(io::Cursor::new(self.read_bytes(path)?)))
    }

    /// Read a UTF-8 text file at `path`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the file cannot be read or is not valid UTF-8.
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        let bytes = self.read_bytes(path)?;
        String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    /// Return `true` if `path` exists as a regular file.
    fn is_file(&self, path: &Path) -> bool;

    /// Return `true` if `path` exists as a directory.
    fn is_dir(&self, path: &Path) -> bool;

    /// List direct children of directory `path`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `path` is not a readable directory.
    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>>;

    /// List direct children of directory `path` as `(path, is_file, is_dir)` without extra `stat`
    /// syscalls where the underlying filesystem supplies entry types.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `path` is not a readable directory.
    fn read_dir_typed(&self, path: &Path) -> io::Result<Vec<(PathBuf, bool, bool)>> {
        let entries = self.read_dir(path)?;
        Ok(entries
            .into_iter()
            .map(|p| {
                let is_file = self.is_file(&p);
                let is_dir = !is_file && self.is_dir(&p);
                (p, is_file, is_dir)
            })
            .collect())
    }

    /// Return `true` when this filesystem is backed directly by the host OS filesystem.
    #[doc(hidden)]
    fn is_native_fs(&self) -> bool {
        false
    }
}

/// Host filesystem implementation backed by [`std::fs`].
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeFileSystem;

impl VirtualFileSystem for NativeFileSystem {
    fn is_native_fs(&self) -> bool {
        true
    }

    fn open_seekable(&self, path: &Path) -> io::Result<Box<dyn SeekableInput>> {
        Ok(Box::new(std::fs::File::open(path)?))
    }

    fn read_bytes(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(path)? {
            entries.push(entry?.path());
        }
        entries.sort();
        Ok(entries)
    }

    fn read_dir_typed(&self, path: &Path) -> io::Result<Vec<(PathBuf, bool, bool)>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let child = entry.path();
            let (is_file, is_dir) = match entry.file_type() {
                #[expect(
                    clippy::filetype_is_file,
                    reason = "Only regular files are compiled; symlinks fall back to path.is_file()"
                )]
                Ok(ft) if !ft.is_symlink() => (ft.is_file(), ft.is_dir()),
                _ => {
                    let f = child.is_file();
                    (f, !f && child.is_dir())
                }
            };
            entries.push((child, is_file, is_dir));
        }
        Ok(entries)
    }
}

/// Normalize a virtual path to forward-slash separators for consistent lookup across platforms.
pub(crate) fn normalize_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let replaced = raw.replace('\\', "/");
    // Preserve absolute paths and parent components. Source discovery commonly
    // joins a relative name to the default "." root.
    let mut key: String = if replaced.split('/').any(|component| component == ".") {
        replaced
            .split_inclusive('/')
            .filter(|part| !matches!(*part, "." | "./"))
            .collect()
    } else {
        replaced
    };
    let is_abs = key.starts_with('/');
    key.truncate(key.trim_end_matches('/').len());
    if is_abs && key.is_empty() {
        key.push('/');
    }
    key
}

fn dir_needle(prefix: &str) -> String {
    if prefix.is_empty() {
        String::new()
    } else if prefix == "/" {
        "/".to_string()
    } else {
        format!("{prefix}/")
    }
}

fn strip_cur_dir(path: PathBuf) -> PathBuf {
    let mut cur = path.as_path();
    while let Ok(stripped) = cur.strip_prefix(".") {
        cur = stripped;
    }
    if cur.as_os_str().is_empty() {
        path
    } else {
        cur.to_path_buf()
    }
}

/// Thread-safe in-memory file system for browser playgrounds, tests, and LSP buffers.
#[derive(Clone, Debug, Default)]
pub struct MemoryFileSystem {
    files: Arc<RwLock<AHashMap<String, Vec<u8>>>>,
}

impl MemoryFileSystem {
    /// Create an empty [`MemoryFileSystem`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or overwrite a virtual file with raw bytes.
    pub fn set_bytes(&self, path: impl AsRef<Path>, bytes: Vec<u8>) {
        self.files
            .write()
            .insert(normalize_key(path.as_ref()), bytes);
    }

    /// Insert or overwrite a virtual UTF-8 text file.
    pub fn set_text(&self, path: impl AsRef<Path>, text: impl Into<String>) {
        self.set_bytes(path, text.into().into_bytes());
    }

    /// Remove a virtual file, returning `true` if it existed.
    pub fn remove(&self, path: impl AsRef<Path>) -> bool {
        self.files
            .write()
            .remove(&normalize_key(path.as_ref()))
            .is_some()
    }

    /// Return all stored file paths sorted lexicographically.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        let guard = self.files.read();
        let mut out: Vec<PathBuf> = guard.keys().map(PathBuf::from).collect();
        out.sort();
        out
    }
}

impl VirtualFileSystem for MemoryFileSystem {
    fn read_bytes(&self, path: &Path) -> io::Result<Vec<u8>> {
        let key = normalize_key(path);
        self.files.read().get(&key).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("file not found: {key}"))
        })
    }

    fn is_file(&self, path: &Path) -> bool {
        self.files.read().contains_key(&normalize_key(path))
    }

    fn is_dir(&self, path: &Path) -> bool {
        let prefix = normalize_key(path);
        let guard = self.files.read();
        if prefix.is_empty() {
            return guard.keys().any(|key| !key.starts_with('/'));
        }
        let needle = dir_needle(&prefix);
        guard.keys().any(|key| key.starts_with(&needle))
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let prefix = normalize_key(path);
        let needle = dir_needle(&prefix);
        let guard = self.files.read();
        let mut children = std::collections::BTreeSet::new();
        for key in guard.keys() {
            if let Some(rest) = key.strip_prefix(&needle) {
                let first = rest.split('/').next().unwrap_or(rest);
                if !first.is_empty() {
                    let child = format!("{needle}{first}");
                    children.insert(PathBuf::from(child));
                }
            }
        }
        Ok(children.into_iter().collect())
    }

    fn read_dir_typed(&self, path: &Path) -> io::Result<Vec<(PathBuf, bool, bool)>> {
        let prefix = normalize_key(path);
        let needle = dir_needle(&prefix);
        let guard = self.files.read();
        let mut children: AHashMap<String, (bool, bool)> = AHashMap::new();
        for key in guard.keys() {
            if let Some(rest) = key.strip_prefix(&needle) {
                let (first, is_sub) = match rest.split_once('/') {
                    Some((seg, _)) => (seg, true),
                    None => (rest, false),
                };
                if !first.is_empty() {
                    let child = format!("{needle}{first}");
                    let entry = children.entry(child).or_insert((false, false));
                    if is_sub {
                        entry.1 = true;
                    } else {
                        entry.0 = true;
                    }
                }
            }
        }
        Ok(children
            .into_iter()
            .map(|(k, (f, d))| (PathBuf::from(k), f, d))
            .collect())
    }
}

/// Overlay file system that checks an in-memory layer first and falls back to a base filesystem.
#[derive(Debug)]
pub struct OverlayFileSystem {
    overlay: MemoryFileSystem,
    base: Arc<dyn VirtualFileSystem>,
}

impl OverlayFileSystem {
    /// Create a new overlay layered over `base`.
    #[must_use]
    pub fn new(overlay: MemoryFileSystem, base: Arc<dyn VirtualFileSystem>) -> Self {
        Self { overlay, base }
    }

    /// Return a reference to the mutable in-memory overlay layer.
    #[must_use]
    pub fn overlay(&self) -> &MemoryFileSystem {
        &self.overlay
    }
}

impl VirtualFileSystem for OverlayFileSystem {
    fn open_seekable(&self, path: &Path) -> io::Result<Box<dyn SeekableInput>> {
        if self.overlay.is_file(path) {
            self.overlay.open_seekable(path)
        } else {
            self.base.open_seekable(path)
        }
    }

    fn read_bytes(&self, path: &Path) -> io::Result<Vec<u8>> {
        if self.overlay.is_file(path) {
            self.overlay.read_bytes(path)
        } else {
            self.base.read_bytes(path)
        }
    }

    fn is_file(&self, path: &Path) -> bool {
        self.overlay.is_file(path) || self.base.is_file(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.overlay.is_dir(path) || self.base.is_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut merged = std::collections::BTreeMap::new();
        if let Ok(base_entries) = self.base.read_dir(path) {
            for entry in base_entries {
                let normalized = strip_cur_dir(entry);
                merged.insert(normalize_key(&normalized), normalized);
            }
        }
        if let Ok(overlay_entries) = self.overlay.read_dir(path) {
            for entry in overlay_entries {
                let normalized = strip_cur_dir(entry);
                merged
                    .entry(normalize_key(&normalized))
                    .or_insert(normalized);
            }
        }
        Ok(merged.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_memory_vfs() {
        let vfs = MemoryFileSystem::new();
        vfs.set_text("src/example/Main.java", "class Main {}");
        assert!(vfs.is_file(Path::new("src/example/Main.java")));
        assert!(vfs.is_dir(Path::new("src/example")));
        assert_eq!(
            vfs.read_to_string(Path::new("src/example/Main.java"))
                .expect("read"),
            "class Main {}"
        );
        let children = vfs.read_dir(Path::new("src")).expect("read_dir");
        assert_eq!(children, vec![PathBuf::from("src/example")]);
    }

    #[test]
    fn test_memory_vfs_root_and_overlay_cur_dir_dedup() {
        #[derive(Debug)]
        struct DotPrefixedBase;
        impl VirtualFileSystem for DotPrefixedBase {
            fn read_bytes(&self, _: &Path) -> io::Result<Vec<u8>> {
                Ok(Vec::new())
            }
            fn is_file(&self, _: &Path) -> bool {
                true
            }
            fn is_dir(&self, _: &Path) -> bool {
                true
            }
            fn read_dir(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
                Ok(vec![
                    PathBuf::from("./Foo.java"),
                    PathBuf::from("./BaseOnly.java"),
                ])
            }
        }

        let vfs = MemoryFileSystem::new();
        vfs.set_text("/Top.java", "class Top {}");
        vfs.set_text("/pkg/Sub.java", "package pkg; class Sub {}");
        vfs.set_text("rel/Rel.java", "package rel; class Rel {}");

        assert!(vfs.is_dir(Path::new("/")));
        assert!(vfs.is_dir(Path::new(".")));
        assert_eq!(
            vfs.read_dir(Path::new("/")).expect("root read_dir"),
            vec![PathBuf::from("/Top.java"), PathBuf::from("/pkg")]
        );
        let mut typed = vfs
            .read_dir_typed(Path::new("/"))
            .expect("root read_dir_typed");
        typed.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            typed,
            vec![
                (PathBuf::from("/Top.java"), true, false),
                (PathBuf::from("/pkg"), false, true),
            ]
        );
        assert_eq!(
            vfs.read_dir(Path::new(".")).expect("dot read_dir"),
            vec![PathBuf::from("rel")]
        );

        // OverlayFileSystem deduplicates `./Foo.java` from base against `Foo.java` from overlay.
        let ov_mem = MemoryFileSystem::new();
        ov_mem.set_text("Foo.java", "class Foo {}");
        ov_mem.set_text("OverlayOnly.java", "class OverlayOnly {}");
        let overlay = OverlayFileSystem::new(ov_mem, Arc::new(DotPrefixedBase));
        assert_eq!(
            overlay.read_dir(Path::new(".")).expect("overlay read_dir"),
            vec![
                PathBuf::from("BaseOnly.java"),
                PathBuf::from("Foo.java"),
                PathBuf::from("OverlayOnly.java"),
            ]
        );
        // Exercise DotPrefixedBase methods and OverlayFileSystem::open_seekable
        assert!(DotPrefixedBase.is_file(Path::new("x")));
        assert!(DotPrefixedBase.is_dir(Path::new("x")));
        assert!(DotPrefixedBase.read_bytes(Path::new("x")).is_ok());
        assert!(overlay.open_seekable(Path::new("Foo.java")).is_ok());
        assert!(overlay.open_seekable(Path::new("BaseOnly.java")).is_ok());
    }
}
