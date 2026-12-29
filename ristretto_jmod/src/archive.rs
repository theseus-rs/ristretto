//! Reading, inspecting, hashing, and safely extracting `JMOD` archives.

use crate::error::{Error, Result};
use crate::module_info::{DescribeOutput, ModuleDescription};
use crate::section::{
    JMOD_HEADER_LEN, JMOD_MAJOR_VERSION, JMOD_MINOR_VERSION, JmodEntry, JmodSection,
    validate_relative_path,
};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use zip::ZipArchive;

/// Upper bound on upfront buffer pre-allocation when reading ZIP entries from a `JMOD` archive.
const MAX_INITIAL_ENTRY_CAPACITY: usize = 64 * 1024;

/// Reader wrapper that shifts seek offsets by a fixed prefix (`JMOD_HEADER_LEN = 4`) so that
/// [`ZipArchive`] reads the embedded 0-based `ZIP` stream directly without copying the file.
pub(crate) struct OffsetReader<R> {
    inner: R,
    offset: u64,
}

impl<R: Read + Seek> OffsetReader<R> {
    pub(crate) fn new(mut inner: R, offset: u64) -> io::Result<Self> {
        inner.seek(SeekFrom::Start(offset))?;
        Ok(Self { inner, offset })
    }
}

impl<R: Read> Read for OffsetReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for OffsetReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let raw_pos = match pos {
            SeekFrom::Start(n) => {
                let target = self.offset.checked_add(n).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "seek position overflow")
                })?;
                self.inner.seek(SeekFrom::Start(target))?
            }
            SeekFrom::End(delta) => self.inner.seek(SeekFrom::End(delta))?,
            SeekFrom::Current(delta) => self.inner.seek(SeekFrom::Current(delta))?,
        };
        if raw_pos < self.offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek before JMOD ZIP payload start",
            ));
        }
        Ok(raw_pos - self.offset)
    }
}

/// Validate the 4-byte `JMOD` magic header (`JM\x01\x00`) and return `(major, minor)`.
///
/// # Errors
///
/// Returns [`Error::InvalidMagic`] if fewer than 4 bytes are present or the first two bytes are
/// not `b"JM"`, or [`Error::UnsupportedVersion`] if the version is not `1.0`.
pub fn validate_magic(header: &[u8]) -> Result<(u8, u8)> {
    let Some(magic) = header.get(0..JMOD_HEADER_LEN) else {
        return Err(Error::InvalidMagic);
    };
    if magic.get(0..2) != Some(b"JM".as_slice()) {
        return Err(Error::InvalidMagic);
    }
    let major = magic.get(2).copied().unwrap_or_default();
    let minor = magic.get(3).copied().unwrap_or_default();
    if major != JMOD_MAJOR_VERSION || minor != JMOD_MINOR_VERSION {
        return Err(Error::UnsupportedVersion { major, minor });
    }
    Ok((major, minor))
}

/// Open `path` and validate its 4-byte `JMOD` magic header.
///
/// # Errors
///
/// Returns [`Error::Io`] on I/O failure, [`Error::InvalidMagic`] if the file does not start with
/// `JM`, or [`Error::UnsupportedVersion`] if the container version is unsupported.
pub fn check_magic(path: impl AsRef<Path>) -> Result<(u8, u8)> {
    let mut file = File::open(path)?;
    let mut buf = [0u8; JMOD_HEADER_LEN];
    let mut read = 0usize;
    while read < JMOD_HEADER_LEN {
        let Some(slice) = buf.get_mut(read..) else {
            break;
        };
        let n = file.read(slice)?;
        if n == 0 {
            return Err(Error::InvalidMagic);
        }
        read += n;
    }
    validate_magic(&buf)
}

/// Reader for an existing `JMOD` archive backed by any [`Read`] + [`Seek`] source.
///
/// Designed for reuse by tools such as `jmod` and `jlink`: provides zero-copy section iteration,
/// entry reading, structured `module-info.class` decoding, `OpenJDK`-compatible SHA-256 module
/// hashing, and path-traversal-safe extraction.
pub struct JmodArchive<R: Read + Seek> {
    zip: ZipArchive<OffsetReader<R>>,
    version: (u8, u8),
}

impl<R: Read + Seek> fmt::Debug for JmodArchive<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JmodArchive")
            .field("version", &self.version)
            .field("entries", &self.zip.len())
            .finish()
    }
}

impl JmodArchive<File> {
    /// Open a `.jmod` archive from a filesystem path.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the file cannot be opened, [`Error::InvalidMagic`] or
    /// [`Error::UnsupportedVersion`] if the 4-byte header is invalid, or [`Error::Zip`] if the
    /// embedded `ZIP` archive is corrupt.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path)?;
        Self::from_reader(file)
    }
}

impl JmodArchive<Cursor<Vec<u8>>> {
    /// Open a `.jmod` archive from an owned byte buffer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidMagic`], [`Error::UnsupportedVersion`], or [`Error::Zip`] if the
    /// bytes do not represent a valid `JMOD` archive.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_reader(Cursor::new(bytes))
    }
}

impl<'a> JmodArchive<Cursor<&'a [u8]>> {
    /// Open a `.jmod` archive from a borrowed byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidMagic`], [`Error::UnsupportedVersion`], or [`Error::Zip`] if the
    /// slice does not represent a valid `JMOD` archive.
    pub fn from_slice(bytes: &'a [u8]) -> Result<Self> {
        Self::from_reader(Cursor::new(bytes))
    }
}

impl<R: Read + Seek> JmodArchive<R> {
    /// Open a `.jmod` archive from any [`Read`] + [`Seek`] reader positioned at byte 0.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] on I/O failure, [`Error::InvalidMagic`] or
    /// [`Error::UnsupportedVersion`] if the 4-byte header is invalid, or [`Error::Zip`] if the
    /// embedded `ZIP` container is malformed.
    pub fn from_reader(mut reader: R) -> Result<Self> {
        reader.seek(SeekFrom::Start(0))?;
        let mut header = [0u8; JMOD_HEADER_LEN];
        let mut read = 0usize;
        while read < JMOD_HEADER_LEN {
            let Some(slice) = header.get_mut(read..) else {
                break;
            };
            let n = reader.read(slice)?;
            if n == 0 {
                return Err(Error::InvalidMagic);
            }
            read += n;
        }
        let version = validate_magic(&header)?;
        let offset_reader = OffsetReader::new(reader, JMOD_HEADER_LEN as u64)?;
        let zip = ZipArchive::new(offset_reader)?;
        Ok(Self { zip, version })
    }

    /// Return the `(major, minor)` `JMOD` format version parsed from the header.
    #[must_use]
    pub const fn header_version(&self) -> (u8, u8) {
        self.version
    }

    /// Return the total number of entries in the embedded `ZIP` archive.
    #[must_use]
    pub fn len(&self) -> usize {
        self.zip.len()
    }

    /// Return `true` if the archive contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.zip.is_empty()
    }

    /// Return all entry full names in archive order (matching `jmod list`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Zip`] if an entry name cannot be decoded as UTF-8.
    pub fn entry_names(&self) -> Result<Vec<String>> {
        self.zip
            .file_names()
            .map(|name| Ok(name?.into_owned()))
            .collect()
    }

    /// Return structured [`JmodEntry`] metadata for every entry in archive order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Zip`] if an entry header cannot be read or [`Error::InvalidSection`] if
    /// an entry does not reside under a recognized `JMOD` section.
    pub fn entries(&mut self) -> Result<Vec<JmodEntry>> {
        let count = self.zip.len();
        let mut list = Vec::with_capacity(count);
        for index in 0..count {
            let file = self.zip.by_index_raw(index)?;
            let full_name = file.name()?.into_owned();
            let is_dir = file.is_dir();
            let size = file.size();
            let compressed_size = file.compressed_size();
            let unix_mode = file.unix_mode();
            drop(file);

            let (section, rel) = JmodSection::parse_entry_name(&full_name)
                .ok_or_else(|| Error::InvalidSection(full_name.clone()))?;
            list.push(JmodEntry {
                section,
                name: rel.to_string(),
                full_name,
                size,
                compressed_size,
                is_dir,
                unix_mode,
            });
        }
        Ok(list)
    }

    /// Return all entries belonging to `section` in archive order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Zip`] if an entry header cannot be read or [`Error::InvalidSection`] if
    /// an entry has an unrecognized section prefix.
    pub fn section_entries(&mut self, section: JmodSection) -> Result<Vec<JmodEntry>> {
        let all = self.entries()?;
        Ok(all
            .into_iter()
            .filter(|entry| entry.section == section)
            .collect())
    }

    /// Return `true` if an entry with `full_name` exists in the archive.
    #[must_use]
    pub fn contains_entry(&self, full_name: &str) -> bool {
        self.zip.index_for_name(full_name).is_some()
    }

    /// Read and return the uncompressed bytes of the entry named `full_name`
    /// (for example, `"classes/module-info.class"`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Zip`] if the entry does not exist or cannot be decompressed, or
    /// [`Error::Io`] on read failure.
    pub fn read_entry(&mut self, full_name: &str) -> Result<Vec<u8>> {
        let mut file = self.zip.by_name(full_name)?;
        let cap = usize::try_from(file.size())
            .unwrap_or(0)
            .min(MAX_INITIAL_ENTRY_CAPACITY);
        let mut bytes = Vec::with_capacity(cap);
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Read and return the uncompressed bytes of an entry inside `section` by its section-relative
    /// `name` (for example, `(JmodSection::Classes, "module-info.class")`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Zip`] if the entry does not exist or cannot be decompressed, or
    /// [`Error::Io`] on read failure.
    pub fn read_section_entry(&mut self, section: JmodSection, name: &str) -> Result<Vec<u8>> {
        let full_name = section.entry_path(name);
        self.read_entry(&full_name)
    }

    /// Read the raw bytes of `classes/module-info.class`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MissingModuleInfo`] if `classes/module-info.class` is not present, or
    /// [`Error::Zip`] / [`Error::Io`] on decompression or read failure.
    pub fn module_info_bytes(&mut self) -> Result<Vec<u8>> {
        match self.zip.by_name("classes/module-info.class") {
            Ok(mut file) => {
                let cap = usize::try_from(file.size())
                    .unwrap_or(0)
                    .min(MAX_INITIAL_ENTRY_CAPACITY);
                let mut bytes = Vec::with_capacity(cap);
                file.read_to_end(&mut bytes)?;
                Ok(bytes)
            }
            Err(zip::result::ZipError::FileNotFound) => Err(Error::MissingModuleInfo),
            Err(err) => Err(Error::Zip(err)),
        }
    }

    /// Read and decode `classes/module-info.class` into a structured [`ModuleDescription`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::MissingModuleInfo`], [`Error::ClassFile`], [`Error::InvalidModuleInfo`],
    /// [`Error::Zip`], or [`Error::Io`].
    pub fn module_description(&mut self) -> Result<ModuleDescription> {
        let bytes = self.module_info_bytes()?;
        ModuleDescription::from_bytes(&bytes)
    }

    /// Read `classes/module-info.class` and return an `OpenJDK` [`DescribeOutput`] formatter.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::module_description`].
    pub fn describe(&mut self) -> Result<DescribeOutput> {
        Ok(self.module_description()?.describe())
    }

    /// Compute the `OpenJDK`-compatible SHA-256 module hash for this `JMOD` archive.
    ///
    /// Matches `jdk.internal.module.ModuleHashes.computeHash` over `JModModuleReader`: hashes
    /// every non-directory entry in `classes/` sorted lexicographically by its section-relative
    /// name (with `"classes/"` stripped), feeding each entry's UTF-8 name bytes followed by its
    /// uncompressed content bytes into SHA-256.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Zip`] or [`Error::Io`] if any class entry cannot be read.
    pub fn compute_module_hash(&mut self) -> Result<Vec<u8>> {
        let mut class_entries: Vec<(String, String)> = Vec::new();
        for name_res in self.zip.file_names() {
            let full_name = name_res?;
            let Some(rel) = full_name.strip_prefix("classes/") else {
                continue;
            };
            if rel.is_empty() || rel.ends_with('/') {
                continue;
            }
            class_entries.push((rel.to_string(), full_name.into_owned()));
        }
        class_entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut hasher = Sha256::new();
        for (rel_name, full_name) in class_entries {
            hasher.update(rel_name.as_bytes());
            let content = self.read_entry(&full_name)?;
            hasher.update(&content);
        }
        Ok(hasher.finalize().to_vec())
    }

    /// Extract all entries from this archive into `dest_dir`, rejecting any path-traversal
    /// (`zip-slip`) attempts.
    ///
    /// Returns the list of extracted file paths.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidEntryPath`] if any entry escapes `dest_dir` or is malformed,
    /// [`Error::InvalidSection`] if an entry has an unknown section prefix, or [`Error::Io`] /
    /// [`Error::Zip`] on extraction failure.
    pub fn extract_to(&mut self, dest_dir: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
        let dest_root = dest_dir.as_ref();
        fs::create_dir_all(dest_root)?;

        // Pre-validate every entry path before writing anything to disk.
        let count = self.zip.len();
        let mut validated = Vec::with_capacity(count);
        for index in 0..count {
            let file = self.zip.by_index_raw(index)?;
            let full_name = file.name()?.into_owned();
            let is_dir = file.is_dir();
            drop(file);

            let (section, rel) = JmodSection::parse_entry_name(&full_name)
                .ok_or_else(|| Error::InvalidSection(full_name.clone()))?;
            validate_relative_path(rel, is_dir)?;
            validated.push((index, section, rel.to_string(), is_dir));
        }

        let mut extracted_files = Vec::new();
        for (index, section, rel, is_dir) in validated {
            let mut target = dest_root.join(section.dir_name());
            for segment in rel.trim_end_matches('/').split('/') {
                if !segment.is_empty() {
                    target.push(segment);
                }
            }

            if is_dir {
                fs::create_dir_all(&target)?;
                continue;
            }

            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }

            let unix_mode = {
                let mut entry = self.zip.by_index(index)?;
                let unix_mode = entry.unix_mode();
                let mut out_file = File::create(&target)?;
                io::copy(&mut entry, &mut out_file)?;
                unix_mode
            };

            #[cfg(unix)]
            if let Some(mode) = unix_mode {
                use std::os::unix::fs::PermissionsExt;
                let perms = mode & 0o777;
                if perms != 0 {
                    fs::set_permissions(&target, fs::Permissions::from_mode(perms))?;
                }
            }
            #[cfg(not(unix))]
            let _ = unix_mode;

            extracted_files.push(target);
        }

        Ok(extracted_files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_reader_seek_modes_and_errors() {
        let data = b"JM\x01\x00hello world".to_vec();
        let mut reader = OffsetReader::new(Cursor::new(data), 4).unwrap();

        let mut buf = [0u8; 5];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"hello");

        // SeekFrom::Current forward and backward within payload
        assert_eq!(reader.seek(SeekFrom::Current(1)).unwrap(), 6);
        assert_eq!(reader.seek(SeekFrom::Current(-6)).unwrap(), 0);

        // SeekFrom::Start overflow
        let err = reader.seek(SeekFrom::Start(u64::MAX)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Seek before payload start via Current and End
        let err = reader.seek(SeekFrom::Current(-2)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let err = reader.seek(SeekFrom::End(-14)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
