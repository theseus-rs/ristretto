//! Native & WASI Class Data Sharing (CDS) archive format (`RCDS`).
//!
//! Persists immutable JDK bootstrap metadata across cold VM starts:
//! 1. Pre-indexed `jimage` package-to-module table (`modules`, `packages`), skipping the
//!    `ristretto_jimage::Image::package_modules()` scan.
//! 2. Pre-resolved JPMS boot [`ResolvedConfiguration`] (all system [`ModuleDescriptor`]s,
//!    direct/transitive readability edges, and package ownership), skipping reading and parsing
//!    every `module-info.class` and running module graph resolution.
//! 3. Contiguous raw classfile blob for loaded bootstrap classes, enabling O(1) slice lookups
//!    and parallel background `ClassFile::from_bytes` pre-parsing without per-class `jimage`
//!    hashing or decompression.
//!
//! Every archive is fingerprinted against the target JDK (`lib/modules` size + modification time +
//! Java version string) and verified with a 64-bit FNV-1a payload checksum so stale, mismatched,
//! or corrupted archives are safely rejected without crashing.

use crate::Error::InternalError;
use crate::Result;
use ahash::AHashMap;
use ristretto_classloader::module::{
    Exports, ModuleDescriptor, ModuleFlags, ModuleReference, ModuleSource, Opens, Provides,
    Requires, RequiresFlags, ResolvedConfiguration, ResolvedModule,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// Magic header identifying a Ristretto Class Data Sharing archive.
const CDS_MAGIC: &[u8; 8] = b"RCDS0001";

/// Binary format version for `RCDS` archives.
const CDS_FORMAT_VERSION: u32 = 1;

/// Class Data Sharing mode (matching `OpenJDK` `-Xshare:{off,auto,on,dump}`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ShareMode {
    /// Class Data Sharing disabled (default when no archive path is configured).
    #[default]
    Off,
    /// Use the configured archive when valid and matching the active JDK; fall back cleanly to
    /// standard cold startup otherwise.
    Auto,
    /// Require the configured archive to exist, pass integrity checks, and match the active JDK.
    On,
    /// Boot the VM normally and write a new CDS archive to the configured path.
    Dump,
}

/// Summary statistics returned after dumping a CDS archive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CdsArchiveStats {
    /// Number of indexed `jimage` modules.
    pub modules: usize,
    /// Number of indexed `jimage` packages.
    pub packages: usize,
    /// Number of resolved JPMS boot modules.
    pub resolved_modules: usize,
    /// Number of archived bootstrap classes.
    pub classes: usize,
    /// Total archive size in bytes written to disk.
    pub bytes: usize,
}

/// Immutable JDK `jimage` fingerprint recorded in the archive header.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct JdkFingerprint {
    pub(crate) jimage_size: u64,
    pub(crate) jimage_mtime_secs: u64,
    pub(crate) jimage_mtime_nanos: u32,
    pub(crate) java_version: String,
}

impl JdkFingerprint {
    /// Computes the fingerprint of `jimage_path` and `java_version`.
    pub(crate) fn for_jimage(jimage_path: &Path, java_version: &str) -> Result<Self> {
        let meta = fs::metadata(jimage_path).map_err(|error| {
            InternalError(format!(
                "Failed to read jimage metadata at {}: {error}",
                jimage_path.display()
            ))
        })?;
        let (mtime_secs, mtime_nanos) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
        Ok(Self {
            jimage_size: meta.len(),
            jimage_mtime_secs: mtime_secs,
            jimage_mtime_nanos: mtime_nanos,
            java_version: java_version.to_owned(),
        })
    }
}

/// Validated, deserialized CDS archive ready to seed the classloader and module system.
pub(crate) struct LoadedCdsArchive {
    pub(crate) modules: Vec<String>,
    pub(crate) packages: Vec<(String, u16)>,
    pub(crate) resolved_config: Arc<ResolvedConfiguration>,
    pub(crate) class_blob: Arc<[u8]>,
    pub(crate) class_entries: Vec<(String, usize, usize)>,
}

/// Computes a fast 64-bit FNV-1a checksum over `data`.
fn fnv1a_64(data: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &byte in data {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_str(&mut self, s: &str) -> Result<()> {
        let len = u32::try_from(s.len())
            .map_err(|_| InternalError("CDS string exceeds u32 length".to_owned()))?;
        self.write_u32(len);
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    fn write_opt_str(&mut self, s: Option<&str>) -> Result<()> {
        match s {
            Some(v) => {
                self.write_u8(1);
                self.write_str(v)?;
            }
            None => self.write_u8(0),
        }
        Ok(())
    }

    fn write_str_vec(&mut self, items: &[String]) -> Result<()> {
        let len = u32::try_from(items.len())
            .map_err(|_| InternalError("CDS vector exceeds u32 length".to_owned()))?;
        self.write_u32(len);
        for item in items {
            self.write_str(item)?;
        }
        Ok(())
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| InternalError("CDS archive offset overflow".to_owned()))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| InternalError("CDS archive truncated".to_owned()))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8> {
        self.read_bytes(1)?
            .first()
            .copied()
            .ok_or_else(|| InternalError("CDS u8 read failed".to_owned()))
    }

    fn read_u16(&mut self) -> Result<u16> {
        let bytes: [u8; 2] = self
            .read_bytes(2)?
            .try_into()
            .map_err(|_| InternalError("CDS u16 read failed".to_owned()))?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn read_u32(&mut self) -> Result<u32> {
        let bytes: [u8; 4] = self
            .read_bytes(4)?
            .try_into()
            .map_err(|_| InternalError("CDS u32 read failed".to_owned()))?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn read_u64(&mut self) -> Result<u64> {
        let bytes: [u8; 8] = self
            .read_bytes(8)?
            .try_into()
            .map_err(|_| InternalError("CDS u64 read failed".to_owned()))?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn read_str(&mut self) -> Result<String> {
        let len = usize::try_from(self.read_u32()?)
            .map_err(|_| InternalError("CDS string length overflow".to_owned()))?;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|error| InternalError(format!("CDS invalid UTF-8 string: {error}")))
    }

    fn read_opt_str(&mut self) -> Result<Option<String>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_str()?)),
            tag => Err(InternalError(format!("CDS invalid option tag: {tag}"))),
        }
    }

    fn read_str_vec(&mut self) -> Result<Vec<String>> {
        let len = usize::try_from(self.read_u32()?)
            .map_err(|_| InternalError("CDS vector length overflow".to_owned()))?;
        let mut out = Vec::with_capacity(len.min(65_536));
        for _ in 0..len {
            out.push(self.read_str()?);
        }
        Ok(out)
    }
}

fn write_module_descriptor(w: &mut Writer, desc: &ModuleDescriptor) -> Result<()> {
    w.write_str(&desc.name)?;
    w.write_u16(desc.flags.bits());
    w.write_opt_str(desc.version.as_deref())?;

    let req_len = u32::try_from(desc.requires.len())
        .map_err(|_| InternalError("CDS requires overflow".to_owned()))?;
    w.write_u32(req_len);
    for req in &desc.requires {
        w.write_str(&req.name)?;
        w.write_u16(req.flags.bits());
        w.write_opt_str(req.version.as_deref())?;
    }

    let exp_len = u32::try_from(desc.exports.len())
        .map_err(|_| InternalError("CDS exports overflow".to_owned()))?;
    w.write_u32(exp_len);
    for exp in &desc.exports {
        w.write_str(&exp.package)?;
        match &exp.targets {
            Some(targets) => {
                w.write_u8(1);
                w.write_str_vec(targets)?;
            }
            None => w.write_u8(0),
        }
    }

    let opens_len = u32::try_from(desc.opens.len())
        .map_err(|_| InternalError("CDS opens overflow".to_owned()))?;
    w.write_u32(opens_len);
    for open in &desc.opens {
        w.write_str(&open.package)?;
        match &open.targets {
            Some(targets) => {
                w.write_u8(1);
                w.write_str_vec(targets)?;
            }
            None => w.write_u8(0),
        }
    }

    w.write_str_vec(&desc.uses)?;

    let prov_len = u32::try_from(desc.provides.len())
        .map_err(|_| InternalError("CDS provides overflow".to_owned()))?;
    w.write_u32(prov_len);
    for prov in &desc.provides {
        w.write_str(&prov.service)?;
        w.write_str_vec(&prov.implementations)?;
    }

    let pkg_len = u32::try_from(desc.packages.len())
        .map_err(|_| InternalError("CDS descriptor packages overflow".to_owned()))?;
    w.write_u32(pkg_len);
    for pkg in &desc.packages {
        w.write_str(pkg)?;
    }

    w.write_opt_str(desc.main_class.as_deref())?;
    Ok(())
}

fn read_module_descriptor(r: &mut Reader<'_>) -> Result<ModuleDescriptor> {
    let name = r.read_str()?;
    let flags = ModuleFlags::from_bits_truncate(r.read_u16()?);
    let version = r.read_opt_str()?;

    let req_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS requires count overflow".to_owned()))?;
    let mut requires = Vec::with_capacity(req_len.min(1024));
    for _ in 0..req_len {
        let req_name = r.read_str()?;
        let req_flags = RequiresFlags::from_bits_truncate(r.read_u16()?);
        let req_version = r.read_opt_str()?;
        requires.push(Requires {
            name: req_name,
            flags: req_flags,
            version: req_version,
        });
    }

    let exp_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS exports count overflow".to_owned()))?;
    let mut exports = Vec::with_capacity(exp_len.min(4096));
    for _ in 0..exp_len {
        let package = r.read_str()?;
        let targets = match r.read_u8()? {
            0 => None,
            1 => Some(r.read_str_vec()?),
            tag => return Err(InternalError(format!("CDS invalid exports tag: {tag}"))),
        };
        exports.push(Exports { package, targets });
    }

    let opens_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS opens count overflow".to_owned()))?;
    let mut opens = Vec::with_capacity(opens_len.min(4096));
    for _ in 0..opens_len {
        let package = r.read_str()?;
        let targets = match r.read_u8()? {
            0 => None,
            1 => Some(r.read_str_vec()?),
            tag => return Err(InternalError(format!("CDS invalid opens tag: {tag}"))),
        };
        opens.push(Opens { package, targets });
    }

    let uses = r.read_str_vec()?;

    let prov_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS provides count overflow".to_owned()))?;
    let mut provides = Vec::with_capacity(prov_len.min(1024));
    for _ in 0..prov_len {
        let service = r.read_str()?;
        let implementations = r.read_str_vec()?;
        provides.push(Provides {
            service,
            implementations,
        });
    }

    let pkg_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS packages count overflow".to_owned()))?;
    let mut packages = BTreeSet::new();
    for _ in 0..pkg_len {
        packages.insert(r.read_str()?);
    }

    let main_class = r.read_opt_str()?;

    Ok(ModuleDescriptor {
        name,
        flags,
        version,
        requires,
        exports,
        opens,
        uses,
        provides,
        packages,
        main_class,
    })
}

/// Encodes the full CDS archive into a binary byte vector.
pub(crate) fn encode_archive(
    fingerprint: &JdkFingerprint,
    modules: &[String],
    packages: &[(String, u16)],
    resolved_config: &ResolvedConfiguration,
    classes: &[(String, Vec<u8>)],
) -> Result<(Vec<u8>, CdsArchiveStats)> {
    let class_blob_bytes: usize = classes.iter().map(|(_, bytes)| bytes.len()).sum();
    let mut payload = Writer::with_capacity(class_blob_bytes + packages.len() * 32 + 64 * 1024);

    // Section 1: Pre-indexed jimage modules & packages.
    payload.write_str_vec(modules)?;
    let pkg_len = u32::try_from(packages.len())
        .map_err(|_| InternalError("CDS package table overflow".to_owned()))?;
    payload.write_u32(pkg_len);
    for (pkg, mod_idx) in packages {
        payload.write_str(pkg)?;
        payload.write_u16(*mod_idx);
    }

    // Section 2: Pre-resolved boot JPMS module configuration.
    let mod_count = u32::try_from(resolved_config.len())
        .map_err(|_| InternalError("CDS resolved module count overflow".to_owned()))?;
    payload.write_u32(mod_count);
    for resolved_mod in resolved_config.modules() {
        write_module_descriptor(&mut payload, resolved_mod.descriptor())?;
        let reads_len = u32::try_from(resolved_mod.reads().len())
            .map_err(|_| InternalError("CDS reads count overflow".to_owned()))?;
        payload.write_u32(reads_len);
        for read_mod in resolved_mod.reads() {
            payload.write_str(read_mod)?;
        }
    }
    let mut resolved_pkgs: Vec<(&String, &String)> =
        resolved_config.package_to_module().iter().collect();
    resolved_pkgs.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let resolved_pkg_len = u32::try_from(resolved_pkgs.len())
        .map_err(|_| InternalError("CDS resolved package map overflow".to_owned()))?;
    payload.write_u32(resolved_pkg_len);
    for (pkg, mod_name) in resolved_pkgs {
        payload.write_str(pkg)?;
        payload.write_str(mod_name)?;
    }

    // Section 3: Contiguous bootstrap class directory + flat classfile byte blob.
    let class_count = u32::try_from(classes.len())
        .map_err(|_| InternalError("CDS class count overflow".to_owned()))?;
    payload.write_u32(class_count);
    let mut offset = 0u32;
    for (name, bytes) in classes {
        let len = u32::try_from(bytes.len())
            .map_err(|_| InternalError("CDS class exceeds u32 byte length".to_owned()))?;
        payload.write_str(name)?;
        payload.write_u32(offset);
        payload.write_u32(len);
        offset = offset
            .checked_add(len)
            .ok_or_else(|| InternalError("CDS class blob exceeds 4 GiB".to_owned()))?;
    }
    payload.write_u32(offset);
    for (_, bytes) in classes {
        payload.buf.extend_from_slice(bytes);
    }

    let checksum = fnv1a_64(&payload.buf);

    let mut out = Writer::with_capacity(64 + fingerprint.java_version.len() + payload.buf.len());
    out.buf.extend_from_slice(CDS_MAGIC);
    out.write_u32(CDS_FORMAT_VERSION);
    out.write_u32(0); // reserved flags
    out.write_u64(fingerprint.jimage_size);
    out.write_u64(fingerprint.jimage_mtime_secs);
    out.write_u32(fingerprint.jimage_mtime_nanos);
    out.write_str(&fingerprint.java_version)?;
    out.write_u64(checksum);
    out.buf.extend_from_slice(&payload.buf);

    let stats = CdsArchiveStats {
        modules: modules.len(),
        packages: packages.len(),
        resolved_modules: resolved_config.len(),
        classes: classes.len(),
        bytes: out.buf.len(),
    };
    Ok((out.buf, stats))
}

/// Decodes and validates a CDS archive against `expected` JDK fingerprint.
#[expect(
    clippy::too_many_lines,
    reason = "sequential header, fingerprint, checksum, and 3-section binary archive decoder"
)]
pub(crate) fn decode_archive(bytes: &[u8], expected: &JdkFingerprint) -> Result<LoadedCdsArchive> {
    let mut r = Reader::new(bytes);
    let magic = r.read_bytes(CDS_MAGIC.len())?;
    if magic != CDS_MAGIC {
        return Err(InternalError("Invalid CDS archive magic header".to_owned()));
    }
    let version = r.read_u32()?;
    if version != CDS_FORMAT_VERSION {
        return Err(InternalError(format!(
            "Unsupported CDS archive version {version} (expected {CDS_FORMAT_VERSION})"
        )));
    }
    let _flags = r.read_u32()?;
    let jimage_size = r.read_u64()?;
    let jimage_mtime_secs = r.read_u64()?;
    let jimage_mtime_nanos = r.read_u32()?;
    let java_version = r.read_str()?;

    if jimage_size != expected.jimage_size
        || jimage_mtime_secs != expected.jimage_mtime_secs
        || jimage_mtime_nanos != expected.jimage_mtime_nanos
        || java_version != expected.java_version
    {
        return Err(InternalError(format!(
            "CDS archive JDK fingerprint mismatch (archive Java {java_version}, size {jimage_size}; active Java {}, size {})",
            expected.java_version, expected.jimage_size
        )));
    }

    let expected_checksum = r.read_u64()?;
    let payload_slice = bytes
        .get(r.pos..)
        .ok_or_else(|| InternalError("CDS archive missing payload".to_owned()))?;
    let actual_checksum = fnv1a_64(payload_slice);
    if actual_checksum != expected_checksum {
        return Err(InternalError(format!(
            "CDS archive checksum mismatch (expected {expected_checksum:#x}, got {actual_checksum:#x})"
        )));
    }

    // Section 1: jimage modules & packages.
    let modules = r.read_str_vec()?;
    let pkg_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS package table length overflow".to_owned()))?;
    let mut packages = Vec::with_capacity(pkg_len.min(65_536));
    for _ in 0..pkg_len {
        let pkg = r.read_str()?;
        let mod_idx = r.read_u16()?;
        packages.push((pkg, mod_idx));
    }

    // Section 2: Pre-resolved boot JPMS configuration.
    let mod_count = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS resolved modules length overflow".to_owned()))?;
    let mut resolved = BTreeMap::new();
    for _ in 0..mod_count {
        let descriptor = read_module_descriptor(&mut r)?;
        let mod_name = descriptor.name.clone();
        let reads_len = usize::try_from(r.read_u32()?)
            .map_err(|_| InternalError("CDS reads length overflow".to_owned()))?;
        let mut reads = BTreeSet::new();
        for _ in 0..reads_len {
            reads.insert(r.read_str()?);
        }
        let reference = ModuleReference::new(descriptor, ModuleSource::System, None);
        resolved.insert(mod_name, ResolvedModule::with_reads(reference, reads));
    }
    let resolved_pkg_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS resolved packages length overflow".to_owned()))?;
    let mut package_to_module = AHashMap::with_capacity(resolved_pkg_len.min(65_536));
    for _ in 0..resolved_pkg_len {
        let pkg = r.read_str()?;
        let mod_name = r.read_str()?;
        package_to_module.insert(pkg, mod_name);
    }
    let resolved_config = Arc::new(ResolvedConfiguration::new(
        resolved,
        package_to_module,
        AHashMap::default(),
        AHashMap::default(),
    ));

    // Section 3: Contiguous bootstrap class directory + flat byte blob.
    let class_count = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS class count overflow".to_owned()))?;
    let mut class_entries = Vec::with_capacity(class_count.min(65_536));
    for _ in 0..class_count {
        let name = r.read_str()?;
        let offset = usize::try_from(r.read_u32()?)
            .map_err(|_| InternalError("CDS class offset overflow".to_owned()))?;
        let len = usize::try_from(r.read_u32()?)
            .map_err(|_| InternalError("CDS class length overflow".to_owned()))?;
        class_entries.push((name, offset, len));
    }
    let blob_len = usize::try_from(r.read_u32()?)
        .map_err(|_| InternalError("CDS class blob length overflow".to_owned()))?;
    let blob_slice = r.read_bytes(blob_len)?;
    for &(_, offset, len) in &class_entries {
        if offset
            .checked_add(len)
            .is_none_or(|end| end > blob_slice.len())
        {
            return Err(InternalError(
                "CDS class entry out of blob bounds".to_owned(),
            ));
        }
    }
    let class_blob: Arc<[u8]> = Arc::from(blob_slice);

    Ok(LoadedCdsArchive {
        modules,
        packages,
        resolved_config,
        class_blob,
        class_entries,
    })
}

/// Validates raw CDS archive bytes (both as a complete archive and as a checksum-wrapped
/// payload) for fuzzing and integrity testing.
///
/// # Errors
///
/// Returns an error if the bytes do not form a valid `RCDS` archive.
#[doc(hidden)]
pub fn validate_cds_archive_bytes(bytes: &[u8]) -> Result<CdsArchiveStats> {
    let fp = JdkFingerprint {
        jimage_size: 0,
        jimage_mtime_secs: 0,
        jimage_mtime_nanos: 0,
        java_version: "25".to_owned(),
    };
    let loaded = if let Ok(loaded) = decode_archive(bytes, &fp) {
        loaded
    } else {
        // Also wrap arbitrary bytes with a valid header + FNV-1a checksum so fuzzers
        // reach all three payload sections directly.
        let checksum = fnv1a_64(bytes);
        let mut framed = Writer::with_capacity(64 + bytes.len());
        framed.buf.extend_from_slice(CDS_MAGIC);
        framed.write_u32(CDS_FORMAT_VERSION);
        framed.write_u32(0);
        framed.write_u64(fp.jimage_size);
        framed.write_u64(fp.jimage_mtime_secs);
        framed.write_u32(fp.jimage_mtime_nanos);
        framed.write_str(&fp.java_version)?;
        framed.write_u64(checksum);
        framed.buf.extend_from_slice(bytes);
        decode_archive(&framed.buf, &fp)?
    };
    Ok(CdsArchiveStats {
        modules: loaded.modules.len(),
        packages: loaded.packages.len(),
        resolved_modules: loaded.resolved_config.len(),
        classes: loaded.class_entries.len(),
        bytes: bytes.len(),
    })
}

/// Reads and validates a CDS archive from `archive_path` against `jimage_path` and `java_version`.
pub(crate) fn load_archive_file(
    archive_path: &Path,
    jimage_path: &Path,
    java_version: &str,
) -> Result<LoadedCdsArchive> {
    let expected = JdkFingerprint::for_jimage(jimage_path, java_version)?;
    let bytes = fs::read(archive_path).map_err(|error| {
        InternalError(format!(
            "Failed to read CDS archive {}: {error}",
            archive_path.display()
        ))
    })?;
    decode_archive(&bytes, &expected)
}

/// Writes `archive_bytes` to `archive_path` (creating parent directories if needed).
pub(crate) fn write_archive_file(archive_path: &Path, archive_bytes: &[u8]) -> Result<()> {
    if let Some(parent) = archive_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            InternalError(format!(
                "Failed to create CDS archive directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    fs::write(archive_path, archive_bytes).map_err(|error| {
        InternalError(format!(
            "Failed to write CDS archive {}: {error}",
            archive_path.display()
        ))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_fingerprint() -> JdkFingerprint {
        JdkFingerprint {
            jimage_size: 123_456_789,
            jimage_mtime_secs: 1_700_000_000,
            jimage_mtime_nanos: 42,
            java_version: "25.0.5.1.2".to_owned(),
        }
    }

    fn sample_resolved_config() -> ResolvedConfiguration {
        let mut desc = ModuleDescriptor::new("java.base".to_owned());
        desc.flags = ModuleFlags::MANDATED;
        desc.version = Some("25.0.5".to_owned());
        desc.main_class = Some("jdk/internal/misc/Main".to_owned());
        desc.requires.push(Requires {
            name: "java.logging".to_owned(),
            flags: RequiresFlags::TRANSITIVE,
            version: Some("25".to_owned()),
        });
        desc.exports.push(Exports {
            package: "java/lang".to_owned(),
            targets: None,
        });
        desc.exports.push(Exports {
            package: "jdk/internal/misc".to_owned(),
            targets: Some(vec!["java.logging".to_owned()]),
        });
        desc.opens.push(Opens {
            package: "java/util".to_owned(),
            targets: None,
        });
        desc.opens.push(Opens {
            package: "java/lang/reflect".to_owned(),
            targets: Some(vec!["java.logging".to_owned()]),
        });
        desc.uses
            .push("java/nio/charset/spi/CharsetProvider".to_owned());
        desc.provides.push(Provides {
            service: "java/nio/file/spi/FileSystemProvider".to_owned(),
            implementations: vec!["sun/nio/fs/DefaultFileSystemProvider".to_owned()],
        });
        desc.packages.insert("java/lang".to_owned());
        desc.packages.insert("java/util".to_owned());

        let reference = ModuleReference::new(desc, ModuleSource::System, None);
        let mut reads = BTreeSet::new();
        reads.insert("java.base".to_owned());
        let mut resolved = BTreeMap::new();
        resolved.insert(
            "java.base".to_owned(),
            ResolvedModule::with_reads(reference, reads),
        );
        let mut package_to_module = AHashMap::default();
        package_to_module.insert("java/lang".to_owned(), "java.base".to_owned());
        package_to_module.insert("java/util".to_owned(), "java.base".to_owned());
        ResolvedConfiguration::new(
            resolved,
            package_to_module,
            AHashMap::default(),
            AHashMap::default(),
        )
    }

    #[test]
    fn cds_roundtrip_and_integrity_checks() -> Result<()> {
        let fp = sample_fingerprint();
        let modules = vec!["java.base".to_owned(), "java.logging".to_owned()];
        let packages = vec![
            ("java/lang".to_owned(), 0u16),
            ("java/util/logging".to_owned(), 1u16),
        ];
        let resolved = sample_resolved_config();
        let classes = vec![
            ("java/lang/Object".to_owned(), vec![0xCA, 0xFE, 0xBA, 0xBE]),
            ("java/lang/String".to_owned(), vec![1, 2, 3, 4, 5, 6]),
        ];

        let (encoded, stats) = encode_archive(&fp, &modules, &packages, &resolved, &classes)?;
        assert_eq!(stats.modules, 2);
        assert_eq!(stats.packages, 2);
        assert_eq!(stats.resolved_modules, 1);
        assert_eq!(stats.classes, 2);
        assert_eq!(stats.bytes, encoded.len());

        // Valid decode.
        let decoded = decode_archive(&encoded, &fp)?;
        assert_eq!(decoded.modules, modules);
        assert_eq!(decoded.packages, packages);
        assert_eq!(decoded.resolved_config.len(), 1);
        assert_eq!(
            decoded.resolved_config.find_module_for_package("java/lang"),
            Some("java.base")
        );
        assert!(
            decoded
                .resolved_config
                .exports("java.base", "jdk/internal/misc", "java.logging")
        );
        assert!(
            decoded
                .resolved_config
                .opens("java.base", "java/lang/reflect", "java.logging")
        );
        let base_mod = decoded
            .resolved_config
            .get("java.base")
            .expect("java.base module");
        assert_eq!(base_mod.descriptor().requires.len(), 1);
        assert_eq!(
            base_mod.descriptor().main_class.as_deref(),
            Some("jdk/internal/misc/Main")
        );
        assert_eq!(decoded.class_entries.len(), 2);
        let (name0, off0, len0) = decoded.class_entries.first().expect("first class entry");
        assert_eq!(name0, "java/lang/Object");
        assert_eq!(
            decoded.class_blob.get(*off0..*off0 + *len0),
            Some(&[0xCA, 0xFE, 0xBA, 0xBE][..])
        );

        // Mismatched JDK fingerprint must fail cleanly.
        let mut wrong_fp = fp.clone();
        wrong_fp.jimage_size += 1;
        assert!(decode_archive(&encoded, &wrong_fp).is_err());

        // Unsupported format version must fail cleanly.
        let mut bad_version = encoded.clone();
        if let Some(slot) = bad_version.get_mut(8..12) {
            slot.copy_from_slice(&99u32.to_le_bytes());
        }
        assert!(decode_archive(&bad_version, &fp).is_err());

        // Truncated header must fail cleanly.
        assert!(decode_archive(b"RCDS", &fp).is_err());

        // Corrupted payload byte must fail checksum cleanly.
        let mut corrupted = encoded.clone();
        if let Some(last) = corrupted.last_mut() {
            *last ^= 0xFF;
        }
        assert!(decode_archive(&corrupted, &fp).is_err());

        // Corrupted magic header must fail cleanly.
        let mut bad_magic = encoded;
        if let Some(first) = bad_magic.first_mut() {
            *first = b'X';
        }
        assert!(decode_archive(&bad_magic, &fp).is_err());

        Ok(())
    }

    #[test]
    fn cds_invalid_tags_and_oob_class_entries_rejected() -> Result<()> {
        let fp = sample_fingerprint();
        let write_framed = |payload: &[u8]| -> Result<Vec<u8>> {
            let checksum = fnv1a_64(payload);
            let mut out = Writer::with_capacity(64 + payload.len());
            out.buf.extend_from_slice(CDS_MAGIC);
            out.write_u32(CDS_FORMAT_VERSION);
            out.write_u32(0);
            out.write_u64(fp.jimage_size);
            out.write_u64(fp.jimage_mtime_secs);
            out.write_u32(fp.jimage_mtime_nanos);
            out.write_str(&fp.java_version)?;
            out.write_u64(checksum);
            out.buf.extend_from_slice(payload);
            Ok(out.buf)
        };

        // Invalid UTF-8 string in modules list.
        let mut bad_utf8 = Writer::with_capacity(32);
        bad_utf8.write_u32(1);
        bad_utf8.write_u32(2);
        bad_utf8.buf.extend_from_slice(&[0xFF, 0xFE]);
        assert!(decode_archive(&write_framed(&bad_utf8.buf)?, &fp).is_err());

        // Invalid option tag on module descriptor version.
        let mut bad_opt = Writer::with_capacity(64);
        bad_opt.write_u32(0); // modules
        bad_opt.write_u32(0); // packages
        bad_opt.write_u32(1); // resolved modules
        bad_opt.write_str("m")?;
        bad_opt.write_u16(0);
        bad_opt.write_u8(9); // invalid option tag
        assert!(decode_archive(&write_framed(&bad_opt.buf)?, &fp).is_err());

        // Invalid exports target tag.
        let mut bad_exp = Writer::with_capacity(64);
        bad_exp.write_u32(0);
        bad_exp.write_u32(0);
        bad_exp.write_u32(1);
        bad_exp.write_str("m")?;
        bad_exp.write_u16(0);
        bad_exp.write_u8(0); // version = None
        bad_exp.write_u32(0); // requires
        bad_exp.write_u32(1); // exports
        bad_exp.write_str("pkg")?;
        bad_exp.write_u8(7); // invalid exports tag
        assert!(decode_archive(&write_framed(&bad_exp.buf)?, &fp).is_err());

        // Invalid opens target tag.
        let mut bad_opens = Writer::with_capacity(64);
        bad_opens.write_u32(0);
        bad_opens.write_u32(0);
        bad_opens.write_u32(1);
        bad_opens.write_str("m")?;
        bad_opens.write_u16(0);
        bad_opens.write_u8(0); // version = None
        bad_opens.write_u32(0); // requires
        bad_opens.write_u32(0); // exports
        bad_opens.write_u32(1); // opens
        bad_opens.write_str("pkg")?;
        bad_opens.write_u8(7); // invalid opens tag
        assert!(decode_archive(&write_framed(&bad_opens.buf)?, &fp).is_err());

        // Class entry pointing past end of blob.
        let mut bad_oob = Writer::with_capacity(64);
        bad_oob.write_u32(0); // modules
        bad_oob.write_u32(0); // packages
        bad_oob.write_u32(0); // resolved modules
        bad_oob.write_u32(0); // resolved packages
        bad_oob.write_u32(1); // class_count
        bad_oob.write_str("java/lang/Object")?;
        bad_oob.write_u32(4); // offset
        bad_oob.write_u32(8); // len -> 12 > blob_len 4
        bad_oob.write_u32(4); // blob_len
        bad_oob.buf.extend_from_slice(&[1, 2, 3, 4]);
        assert!(decode_archive(&write_framed(&bad_oob.buf)?, &fp).is_err());

        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn cds_file_io_helpers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let fake_jimage = dir.path().join("modules");
        fs::write(&fake_jimage, b"jimage-content")?;

        let fp = JdkFingerprint::for_jimage(&fake_jimage, "25.0.5")?;
        let (encoded, _) = encode_archive(
            &fp,
            &["java.base".to_owned()],
            &[("java/lang".to_owned(), 0)],
            &sample_resolved_config(),
            &[("java/lang/Object".to_owned(), vec![1, 2, 3])],
        )?;

        let nested_archive = dir.path().join("nested").join("cache").join("app.rcds");
        write_archive_file(&nested_archive, &encoded)?;
        let loaded = load_archive_file(&nested_archive, &fake_jimage, "25.0.5")?;
        assert_eq!(loaded.class_entries.len(), 1);

        // Missing archive file and missing jimage both fail cleanly.
        assert!(
            load_archive_file(&dir.path().join("missing.rcds"), &fake_jimage, "25.0.5").is_err()
        );
        assert!(
            load_archive_file(&nested_archive, &dir.path().join("no_modules"), "25.0.5").is_err()
        );
        // Writing through a file parent or over an existing directory fails cleanly.
        assert!(write_archive_file(&fake_jimage.join("child.rcds"), &encoded).is_err());
        assert!(write_archive_file(dir.path(), &encoded).is_err());
        Ok(())
    }

    #[test]
    fn validate_cds_archive_bytes_accepts_full_and_raw_payloads() -> Result<()> {
        let fp = JdkFingerprint {
            jimage_size: 0,
            jimage_mtime_secs: 0,
            jimage_mtime_nanos: 0,
            java_version: "25".to_owned(),
        };
        let modules = vec!["java.base".to_owned()];
        let packages = vec![("java/lang".to_owned(), 0u16)];
        let resolved = sample_resolved_config();
        let classes = vec![("java/lang/Object".to_owned(), vec![0xCA, 0xFE, 0xBA, 0xBE])];
        let (encoded, _) = encode_archive(&fp, &modules, &packages, &resolved, &classes)?;

        // Full RCDS archive takes the direct decode path.
        let full_stats = validate_cds_archive_bytes(&encoded)?;
        assert_eq!(full_stats.modules, 1);
        assert_eq!(full_stats.packages, 1);
        assert_eq!(full_stats.resolved_modules, 1);
        assert_eq!(full_stats.classes, 1);
        assert_eq!(full_stats.bytes, encoded.len());

        // Raw payload (without header + checksum) takes the checksum-wrapped framing path.
        let header_len = CDS_MAGIC.len() + 4 + 4 + 8 + 8 + 4 + (4 + fp.java_version.len()) + 8;
        let raw_payload = encoded.get(header_len..).expect("payload slice");
        let raw_stats = validate_cds_archive_bytes(raw_payload)?;
        assert_eq!(raw_stats.modules, 1);
        assert_eq!(raw_stats.packages, 1);
        assert_eq!(raw_stats.resolved_modules, 1);
        assert_eq!(raw_stats.classes, 1);
        assert_eq!(raw_stats.bytes, raw_payload.len());

        // Arbitrary invalid bytes fail both direct and framed decoding.
        assert!(validate_cds_archive_bytes(b"invalid-cds-payload").is_err());
        Ok(())
    }
}
