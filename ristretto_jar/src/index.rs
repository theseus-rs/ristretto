//! JAR Index (`META-INF/INDEX.LIST`) generation (`-i` / `--generate-index`).

use crate::error::Result;
use crate::manifest::{MANIFEST_ENTRY_NAME, META_INF_DIR, Manifest};
use crate::timestamp::JarTimestamp;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Standard archive entry path for the JAR index.
pub const INDEX_ENTRY_NAME: &str = "META-INF/INDEX.LIST";

/// Generate `META-INF/INDEX.LIST` bytes for a root JAR and any additional `Class-Path` JARs.
///
/// # Errors
///
/// Returns an error if any provided JAR buffer is not a valid ZIP archive.
pub fn generate_index_bytes(
    root_jar_name: &str,
    root_jar_bytes: &[u8],
    extra_jars: &[(&str, &[u8])],
) -> Result<Vec<u8>> {
    let mut out = String::from("JarIndex-Version: 1.0\n\n");
    write_jar_index_section(&mut out, root_jar_name, root_jar_bytes)?;
    for (name, bytes) in extra_jars {
        write_jar_index_section(&mut out, name, bytes)?;
    }
    Ok(out.into_bytes())
}

/// Generate and write `META-INF/INDEX.LIST` into an existing JAR file on disk.
///
/// Follows the `Class-Path` header in `META-INF/MANIFEST.MF` (if present) to also index referenced
/// sibling JARs relative to `jar_path`'s parent directory.
///
/// # Errors
///
/// Returns an error if `jar_path` cannot be read, is not a valid JAR archive, or cannot be
/// rewritten.
pub fn generate_index(
    jar_path: &Path,
    timestamp: Option<JarTimestamp>,
    no_compress: bool,
) -> Result<()> {
    let original_bytes = fs::read(jar_path)?;
    let root_name = jar_path.to_string_lossy().replace('\\', "/");

    // Read Class-Path entries from manifest if present.
    let class_path_entries = {
        let mut archive = ZipArchive::new(Cursor::new(&original_bytes))?;
        if let Ok(mut mf_entry) = archive.by_name(MANIFEST_ENTRY_NAME) {
            let mut mf_bytes = Vec::new();
            mf_entry.read_to_end(&mut mf_bytes)?;
            Manifest::from_bytes(&mf_bytes).map_or_default(|m| {
                m.class_path()
                    .into_iter()
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
        } else {
            Vec::new()
        }
    };

    let parent_dir = jar_path.parent().unwrap_or_else(|| Path::new("."));
    let mut visited = BTreeSet::new();
    visited.insert(root_name.clone());

    let mut extra_owned: Vec<(String, Vec<u8>)> = Vec::new();
    for cp_rel in class_path_entries {
        if !visited.insert(cp_rel.clone()) {
            continue;
        }
        let cp_path = parent_dir.join(&cp_rel);
        if cp_path.is_file()
            && let Ok(bytes) = fs::read(&cp_path)
        {
            extra_owned.push((cp_rel, bytes));
        }
    }

    let extra_refs: Vec<(&str, &[u8])> = extra_owned
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    let index_bytes = generate_index_bytes(&root_name, &original_bytes, &extra_refs)?;

    let updated =
        insert_index_into_jar_bytes(&original_bytes, &index_bytes, timestamp, no_compress)?;
    fs::write(jar_path, updated)?;
    Ok(())
}

/// Insert or replace `META-INF/INDEX.LIST` inside raw JAR bytes, placing it immediately after
/// `META-INF/MANIFEST.MF` (or at the start of `META-INF/` if no manifest exists).
///
/// # Errors
///
/// Returns an error if `jar_bytes` is not a valid ZIP archive.
pub fn insert_index_into_jar_bytes(
    jar_bytes: &[u8],
    index_bytes: &[u8],
    timestamp: Option<JarTimestamp>,
    no_compress: bool,
) -> Result<Vec<u8>> {
    let mut reader = ZipArchive::new(Cursor::new(jar_bytes))?;
    let mut out = Cursor::new(Vec::with_capacity(
        jar_bytes.len() + index_bytes.len() + 256,
    ));
    let mut writer = ZipWriter::new(&mut out);

    let index_method = if no_compress {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    };
    let mut index_opts = SimpleFileOptions::default().compression_method(index_method);
    if let Some(ts) = timestamp {
        index_opts = index_opts.last_modified_time(ts.to_zip_datetime());
    }

    let mut wrote_meta_inf = false;
    let mut wrote_index = false;
    let mut buf = Vec::new();

    for i in 0..reader.len() {
        let mut entry = reader.by_index(i)?;
        let name = entry.name()?.into_owned();
        if name == INDEX_ENTRY_NAME {
            continue;
        }

        let is_dir = entry.is_dir();
        if name == META_INF_DIR {
            wrote_meta_inf = true;
        }

        let method = if is_dir || no_compress {
            CompressionMethod::Stored
        } else {
            entry.compression()
        };
        let mut opts = SimpleFileOptions::default().compression_method(method);
        if let Some(ts) = timestamp {
            opts = opts.last_modified_time(ts.to_zip_datetime());
        } else if let Some(dt) = entry.last_modified() {
            opts = opts.last_modified_time(dt);
        }

        if is_dir {
            writer.add_directory(&name, opts)?;
        } else {
            buf.clear();
            entry.read_to_end(&mut buf)?;
            writer.start_file(&name, opts)?;
            writer.write_all(&buf)?;
        }

        if name == MANIFEST_ENTRY_NAME && !wrote_index {
            writer.start_file(INDEX_ENTRY_NAME, index_opts)?;
            writer.write_all(index_bytes)?;
            wrote_index = true;
        }
    }

    if !wrote_index {
        if !wrote_meta_inf {
            let mut dir_opts =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            if let Some(ts) = timestamp {
                dir_opts = dir_opts.last_modified_time(ts.to_zip_datetime());
            }
            writer.add_directory(META_INF_DIR, dir_opts)?;
        }
        writer.start_file(INDEX_ENTRY_NAME, index_opts)?;
        writer.write_all(index_bytes)?;
    }

    writer.finish()?;
    Ok(out.into_inner())
}

fn write_jar_index_section(out: &mut String, jar_name: &str, jar_bytes: &[u8]) -> Result<()> {
    let archive = ZipArchive::new(Cursor::new(jar_bytes))?;
    let mut entries = BTreeSet::new();

    for i in 0..archive.len() {
        let Some(Ok(name)) = archive.name_for_index(i) else {
            continue;
        };
        let name = name.as_ref();
        if name.starts_with("META-INF/") || name == "META-INF" {
            continue;
        }
        if name.ends_with('/') {
            let trimmed = name.trim_end_matches('/');
            if !trimmed.is_empty() {
                add_package_prefixes(trimmed, &mut entries);
            }
        } else if let Some((dir, _)) = name.rsplit_once('/') {
            if !dir.is_empty() {
                add_package_prefixes(dir, &mut entries);
            }
        } else {
            // Top-level resource or default-package class.
            entries.insert(name.to_string());
        }
    }

    let _ = writeln!(out, "{jar_name}");
    for item in entries {
        let _ = writeln!(out, "{item}");
    }
    out.push('\n');
    Ok(())
}

fn add_package_prefixes(dir: &str, entries: &mut BTreeSet<String>) {
    let mut prefix = String::new();
    for part in dir.split('/') {
        if part.is_empty() {
            continue;
        }
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        entries.insert(prefix.clone());
    }
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit tests assert generated JAR index contents"
)]
mod tests {
    use super::*;
    use crate::archive::JarBuilder;
    use crate::manifest::{CLASS_PATH, Manifest};

    #[test]
    fn test_generate_index_with_classpath_sibling() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;
        let dep_path = dir.path().join("dep.jar");
        let app_path = dir.path().join("app.jar");

        JarBuilder::new()
            .add_bytes("org/dep/Util.class", b"dep")
            .write_to_file(&dep_path)?;

        let mut mf = Manifest::default_jar();
        mf.set_attribute(CLASS_PATH, "dep.jar");
        JarBuilder::new()
            .manifest(mf)
            .add_bytes("com/app/Main.class", b"app")
            .add_bytes("README.txt", b"hi")
            .write_to_file(&app_path)?;

        generate_index(&app_path, None, false)?;

        let mut archive = ZipArchive::new(fs::File::open(&app_path)?)?;
        let mut index_text = String::new();
        archive
            .by_name(INDEX_ENTRY_NAME)?
            .read_to_string(&mut index_text)?;
        assert!(index_text.starts_with("JarIndex-Version: 1.0\n\n"));
        assert!(index_text.contains("com\ncom/app\n"));
        assert!(index_text.contains("README.txt\n"));
        assert!(index_text.contains("dep.jar\norg\norg/dep\n"));
        Ok(())
    }

    #[test]
    fn test_generate_index_options_no_manifest_duplicates_and_reindexing() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;

        let ts = JarTimestamp::parse_iso8601("2023-05-01T10:00:00Z")?;

        // 1. JAR without manifest (also without META-INF/) with timestamp and no_compress=true.
        let nomf_path = dir.path().join("nomf.jar");
        JarBuilder::new()
            .no_manifest(true)
            .add_bytes("pkg/One.class", b"one")
            .write_to_file(&nomf_path)?;
        generate_index(&nomf_path, Some(ts), true)?;
        {
            let mut archive = ZipArchive::new(fs::File::open(&nomf_path)?)?;
            let index_entry = archive.by_name(INDEX_ENTRY_NAME)?;
            assert_eq!(index_entry.compression(), CompressionMethod::Stored);
            assert_eq!(index_entry.last_modified(), Some(ts.to_zip_datetime()));
        }

        // Re-indexing replaces the existing META-INF/INDEX.LIST cleanly (and now META-INF/ exists
        // without MANIFEST.MF, exercising wrote_meta_inf=true && !wrote_index).
        generate_index(&nomf_path, None, false)?;
        let archive = ZipArchive::new(fs::File::open(&nomf_path)?)?;
        let index_count = (0..archive.len())
            .filter(|&i| {
                archive
                    .name_for_index(i)
                    .and_then(std::result::Result::ok)
                    .is_some_and(|n| n == INDEX_ENTRY_NAME)
            })
            .count();
        assert_eq!(index_count, 1);

        // 2. Class-Path with duplicate and missing sibling JARs.
        let dep_path = dir.path().join("dep.jar");
        let app_path = dir.path().join("app.jar");
        JarBuilder::new()
            .add_bytes("dep/A.class", b"a")
            .write_to_file(&dep_path)?;
        let mut mf = Manifest::default_jar();
        mf.set_attribute(CLASS_PATH, "dep.jar dep.jar missing.jar");
        JarBuilder::new()
            .manifest(mf)
            .add_bytes("app/B.class", b"b")
            .write_to_file(&app_path)?;
        generate_index(&app_path, Some(ts), true)?;
        let mut archive = ZipArchive::new(fs::File::open(&app_path)?)?;
        let mut text = String::new();
        archive
            .by_name(INDEX_ENTRY_NAME)?
            .read_to_string(&mut text)?;
        assert_eq!(text.matches("dep.jar\n").count(), 1);
        assert!(!text.contains("missing.jar"));
        Ok(())
    }

    #[test]
    fn test_index_handles_unusual_zip_entry_names_and_missing_timestamps() -> Result<()> {
        // Craft a raw ZIP containing "/", "/root.class", "com//foo/Bar.class", and a non-UTF-8 name.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            zip.add_directory("/", opts)?;
            zip.start_file("/root.class", opts)?;
            zip.write_all(b"r")?;
            zip.start_file("com//foo/Bar.class", opts)?;
            zip.write_all(b"b")?;
            zip.start_file("x.txt", opts)?;
            zip.write_all(b"x")?;
            zip.finish()?;
        }
        let mut raw = cursor.into_inner();
        // Zero out the central directory DOS timestamp of the first entry so last_modified() is None,
        // and corrupt "x.txt" to invalid UTF-8 with flag bit 11 set in the central directory.
        let cd_sig = [0x50u8, 0x4B, 0x01, 0x02];
        let mut patched_ts = false;
        let mut pos = 0usize;
        while pos + 46 <= raw.len() {
            if raw.get(pos..pos + 4) == Some(cd_sig.as_slice()) {
                if !patched_ts && let Some(ts_slot) = raw.get_mut(pos + 12..pos + 16) {
                    ts_slot.fill(0);
                    patched_ts = true;
                }
                let name_len = usize::from(u16::from_le_bytes([
                    raw.get(pos + 28).copied().unwrap_or(0),
                    raw.get(pos + 29).copied().unwrap_or(0),
                ]));
                if raw.get(pos + 46..pos + 46 + name_len) == Some(b"x.txt".as_slice()) {
                    if let Some(flags) = raw.get_mut(pos + 8..pos + 10) {
                        let f = u16::from_le_bytes([
                            flags.first().copied().unwrap_or(0),
                            flags.get(1).copied().unwrap_or(0),
                        ]) | 0x0800;
                        flags.copy_from_slice(&f.to_le_bytes());
                    }
                    if let Some(byte) = raw.get_mut(pos + 46) {
                        *byte = 0xFF;
                    }
                }
                pos += 46;
            } else {
                pos += 1;
            }
        }

        let index_bytes = generate_index_bytes("weird.jar", &raw, &[])?;
        let index_text = String::from_utf8(index_bytes)
            .map_err(|_| crate::error::Error::InvalidManifest("non-utf8 index".to_string()))?;
        assert!(index_text.contains("com\ncom/foo\n"));

        // Exercise insert_index_into_jar_bytes with timestamp=None on an entry whose
        // last_modified() is None (use a clean zip with zeroed CD timestamp).
        let mut clean = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut clean);
            zip.start_file("a.txt", SimpleFileOptions::default())?;
            zip.write_all(b"a")?;
            zip.finish()?;
        }
        let mut clean_raw = clean.into_inner();
        let mut p = 0usize;
        while p + 46 <= clean_raw.len() {
            if clean_raw.get(p..p + 4) == Some(cd_sig.as_slice())
                && let Some(ts_slot) = clean_raw.get_mut(p + 12..p + 16)
            {
                ts_slot.fill(0);
                break;
            }
            p += 1;
        }
        let updated =
            insert_index_into_jar_bytes(&clean_raw, b"JarIndex-Version: 1.0\n\n", None, false)?;
        let archive = ZipArchive::new(Cursor::new(updated))?;
        assert!(archive.len() >= 2);
        Ok(())
    }
}
