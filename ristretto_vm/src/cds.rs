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
//! Java version string) and verified with a 64-bit 4-lane word-parallel payload checksum so stale,
//! mismatched, or corrupted archives are safely rejected without crashing.

use crate::Error::InternalError;
use crate::Result;
use ahash::AHashMap;
use portable_atomic::AtomicU64;
use ristretto_classloader::module::{
    Exports, ModuleDescriptor, ModuleFlags, ModuleReference, ModuleSource, Opens, Provides,
    Requires, RequiresFlags, ResolvedConfiguration, ResolvedModule,
};
use ristretto_intrinsics::java::lang::invoke::lambdaproxyclassarchive::ArchivedLambdaProxy;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::UNIX_EPOCH;

/// Magic header identifying a Ristretto Class Data Sharing archive.
const CDS_MAGIC: &[u8; 8] = b"RCDS0001";

/// Binary format version for `RCDS` archives.
const CDS_FORMAT_VERSION: u32 = 6;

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
    /// Number of archived lambda proxy classes.
    pub lambda_proxies: usize,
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

/// Pre-resolved boot JPMS configuration decoded lazily on first access.
#[derive(Debug)]
pub(crate) enum PendingResolvedConfig {
    /// Already decoded configuration.
    Ready(Arc<ResolvedConfiguration>),
    /// Validated CDS archive backing buffer and byte range of Section 2, decoded on demand.
    Deferred {
        #[expect(
            clippy::rc_buffer,
            reason = "shares owned std::fs::read Vec with CdsClassBlob without copying"
        )]
        blob: Arc<Vec<u8>>,
        sec2_abs: usize,
        sec3_abs: usize,
    },
}

impl PendingResolvedConfig {
    /// Decodes (if deferred) and returns the [`ResolvedConfiguration`].
    pub(crate) fn resolve(&self) -> Result<Arc<ResolvedConfiguration>> {
        match self {
            Self::Ready(config) => Ok(Arc::clone(config)),
            Self::Deferred {
                blob,
                sec2_abs,
                sec3_abs,
            } => {
                let slice = blob
                    .get(*sec2_abs..*sec3_abs)
                    .ok_or_else(|| InternalError("CDS section 2 slice out of bounds".to_owned()))?;
                decode_section2(slice)
                    .map_err(|error| InternalError(format!("CDS section 2 decode failed: {error}")))
            }
        }
    }
}

/// Validated, deserialized CDS archive ready to seed the classloader and module system.
pub(crate) struct LoadedCdsArchive {
    pub(crate) modules: Vec<String>,
    pub(crate) package_count: usize,
    pub(crate) resolved_config: PendingResolvedConfig,
    #[expect(
        clippy::rc_buffer,
        reason = "reuses owned std::fs::read Vec without copying multi-megabyte CDS payload"
    )]
    pub(crate) class_blob: Arc<Vec<u8>>,
    pub(crate) class_entries: Vec<(String, usize, usize, u16, Vec<u16>)>,
    pub(crate) lambda_proxies: Vec<ArchivedLambdaProxy>,
}

/// Computes the deterministic default per-JDK RCDS cache file path under `~/.ristretto/cds/`
/// (or `$RISTRETTO_CDS_CACHE_DIR` when explicitly overridden), fingerprinted by `java_home` and
/// the `lib/modules` JDK fingerprint so distinct or updated JDKs never collide.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn default_archive_path(
    java_home: &Path,
    fingerprint: &JdkFingerprint,
) -> Option<PathBuf> {
    let cache_dir = if let Some(override_dir) = std::env::var_os("RISTRETTO_CDS_CACHE_DIR")
        && !override_dir.is_empty()
    {
        PathBuf::from(override_dir)
    } else {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty());
        #[cfg(target_os = "windows")]
        let home = home.or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()));
        PathBuf::from(home?).join(".ristretto").join("cds")
    };
    let mut key_buf = Vec::with_capacity(128);
    key_buf.extend_from_slice(&CDS_FORMAT_VERSION.to_le_bytes());
    key_buf.extend_from_slice(&fingerprint.jimage_size.to_le_bytes());
    key_buf.extend_from_slice(&fingerprint.jimage_mtime_secs.to_le_bytes());
    key_buf.extend_from_slice(&fingerprint.jimage_mtime_nanos.to_le_bytes());
    key_buf.extend_from_slice(fingerprint.java_version.as_bytes());
    key_buf.push(0);
    key_buf.extend_from_slice(java_home.to_string_lossy().as_bytes());
    let key_hash = checksum_64(&key_buf);
    Some(cache_dir.join(format!("rcds-v{CDS_FORMAT_VERSION}-{key_hash:016x}.rcds")))
}

#[cfg(target_family = "wasm")]
pub(crate) fn default_archive_path(
    _java_home: &Path,
    _fingerprint: &JdkFingerprint,
) -> Option<PathBuf> {
    None
}

/// Computes a fast 4-lane 64-bit word-parallel checksum over `data` (~15x faster than bytewise
/// FNV-1a on multi-megabyte CDS archives while catching single-bit/byte/truncation corruption).
fn checksum_64(data: &[u8]) -> u64 {
    const P1: u64 = 0x9e37_79b1_85eb_ca87;
    const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
    const P3: u64 = 0x1656_67b1_9e37_79f9;
    const P4: u64 = 0x85eb_ca77_c2b2_ae63;

    let mut s0 = P1 ^ (data.len() as u64);
    let mut s1 = P2;
    let mut s2 = P3;
    let mut s3 = P4;

    let (blocks, tail) = data.as_chunks::<32>();
    for block in blocks {
        let v0 = u64::from_le_bytes([
            block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7],
        ]);
        let v1 = u64::from_le_bytes([
            block[8], block[9], block[10], block[11], block[12], block[13], block[14], block[15],
        ]);
        let v2 = u64::from_le_bytes([
            block[16], block[17], block[18], block[19], block[20], block[21], block[22], block[23],
        ]);
        let v3 = u64::from_le_bytes([
            block[24], block[25], block[26], block[27], block[28], block[29], block[30], block[31],
        ]);
        s0 = (s0 ^ v0.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1);
        s1 = (s1 ^ v1.wrapping_mul(P3)).rotate_left(31).wrapping_mul(P2);
        s2 = (s2 ^ v2.wrapping_mul(P4)).rotate_left(31).wrapping_mul(P3);
        s3 = (s3 ^ v3.wrapping_mul(P1)).rotate_left(31).wrapping_mul(P4);
    }

    let mut hash = s0
        .rotate_left(1)
        .wrapping_add(s1.rotate_left(7))
        .wrapping_add(s2.rotate_left(12))
        .wrapping_add(s3.rotate_left(18));

    let (words, rem) = tail.as_chunks::<8>();
    for word in words {
        let v = u64::from_le_bytes(*word);
        hash ^= v.wrapping_mul(P2);
        hash = hash.rotate_left(27).wrapping_mul(P1);
    }
    for &byte in rem {
        hash ^= u64::from(byte).wrapping_mul(P3);
        hash = hash.rotate_left(11).wrapping_mul(P1);
    }

    hash ^= hash >> 33;
    hash = hash.wrapping_mul(P2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(P3);
    hash ^ (hash >> 32)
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
#[expect(
    clippy::too_many_lines,
    reason = "encodes all four RCDS v6 sections sequentially with section directory and checksum"
)]
pub(crate) fn encode_archive(
    fingerprint: &JdkFingerprint,
    modules: &[String],
    packages: &[(String, u16)],
    resolved_config: &ResolvedConfiguration,
    classes: &[(String, Vec<u8>, Vec<u16>)],
    lambda_proxies: &[ArchivedLambdaProxy],
) -> Result<(Vec<u8>, CdsArchiveStats)> {
    let class_blob_bytes: usize = classes.iter().map(|(_, bytes, _)| bytes.len()).sum();
    let proxy_blob_bytes: usize = lambda_proxies.iter().map(|p| p.class_bytes.len()).sum();
    let mut payload = Writer::with_capacity(
        class_blob_bytes + proxy_blob_bytes + packages.len() * 32 + 64 * 1024,
    );

    // Reserve 24-byte section offset directory (sec2_offset, sec3_offset, sec4_offset) relative
    // to payload start.
    payload.write_u64(0);
    payload.write_u64(0);
    payload.write_u64(0);

    // Section 1: Pre-indexed jimage modules & packages. Both tables remain encoded in RCDS v6
    // for wire-format compatibility and archive stats, while `decode_archive_owned` reads only
    // `modules` (bounded to `sec2_abs`) because Section 3 carries per-class `mod_idx` directly.
    payload.write_str_vec(modules)?;
    let pkg_len = u32::try_from(packages.len())
        .map_err(|_| InternalError("CDS package table overflow".to_owned()))?;
    payload.write_u32(pkg_len);
    for (pkg, mod_idx) in packages {
        payload.write_str(pkg)?;
        payload.write_u16(*mod_idx);
    }

    // Section 2: Pre-resolved boot JPMS module configuration.
    let sec2_offset = u64::try_from(payload.buf.len())
        .map_err(|_| InternalError("CDS section 2 offset overflow".to_owned()))?;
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
    let module_index_by_name: AHashMap<&str, u16> = modules
        .iter()
        .enumerate()
        .filter_map(|(idx, name)| u16::try_from(idx).ok().map(|i| (name.as_str(), i)))
        .collect();
    let sec3_offset = u64::try_from(payload.buf.len())
        .map_err(|_| InternalError("CDS section 3 offset overflow".to_owned()))?;
    let class_count = u32::try_from(classes.len())
        .map_err(|_| InternalError("CDS class count overflow".to_owned()))?;
    payload.write_u32(class_count);
    let mut offset = 0u32;
    for (name, bytes, warm_methods) in classes {
        let len = u32::try_from(bytes.len())
            .map_err(|_| InternalError("CDS class exceeds u32 byte length".to_owned()))?;
        let (package, _) = name.rsplit_once('/').unwrap_or(("", name.as_str()));
        let mod_idx = resolved_config
            .find_module_for_package(package)
            .and_then(|mod_name| module_index_by_name.get(mod_name).copied())
            .unwrap_or(u16::MAX);
        let warm_len = u16::try_from(warm_methods.len())
            .map_err(|_| InternalError("CDS warm method list exceeds u16 length".to_owned()))?;
        payload.write_str(name)?;
        payload.write_u32(offset);
        payload.write_u32(len);
        payload.write_u16(mod_idx);
        payload.write_u16(warm_len);
        for &method_idx in warm_methods {
            payload.write_u16(method_idx);
        }
        offset = offset
            .checked_add(len)
            .ok_or_else(|| InternalError("CDS class blob exceeds 4 GiB".to_owned()))?;
    }
    payload.write_u32(offset);
    for (_, bytes, _) in classes {
        payload.buf.extend_from_slice(bytes);
    }

    // Section 4: Archived lambda proxy classes (`LambdaProxyClassArchive`).
    let sec4_offset = u64::try_from(payload.buf.len())
        .map_err(|_| InternalError("CDS section 4 offset overflow".to_owned()))?;
    let proxy_count = u32::try_from(lambda_proxies.len())
        .map_err(|_| InternalError("CDS lambda proxy count overflow".to_owned()))?;
    payload.write_u32(proxy_count);
    let mut proxy_offset = 0u32;
    for proxy in lambda_proxies {
        let len = u32::try_from(proxy.class_bytes.len())
            .map_err(|_| InternalError("CDS lambda proxy exceeds u32 byte length".to_owned()))?;
        payload.write_str(&proxy.caller)?;
        payload.write_str(&proxy.interface_method_name)?;
        payload.write_str(&proxy.factory_type)?;
        payload.write_str(&proxy.interface_method_type)?;
        payload.write_str(&proxy.implementation_member)?;
        payload.write_str(&proxy.dynamic_method_type)?;
        payload.write_u64(proxy.caller_fingerprint);
        payload.write_u8(u8::from(proxy.is_bootstrap_caller));
        payload.write_u32(proxy_offset);
        payload.write_u32(len);
        proxy_offset = proxy_offset
            .checked_add(len)
            .ok_or_else(|| InternalError("CDS lambda proxy blob exceeds 4 GiB".to_owned()))?;
    }
    payload.write_u32(proxy_offset);
    for proxy in lambda_proxies {
        payload.buf.extend_from_slice(&proxy.class_bytes);
    }

    if let Some(slot) = payload.buf.get_mut(0..8) {
        slot.copy_from_slice(&sec2_offset.to_le_bytes());
    }
    if let Some(slot) = payload.buf.get_mut(8..16) {
        slot.copy_from_slice(&sec3_offset.to_le_bytes());
    }
    if let Some(slot) = payload.buf.get_mut(16..24) {
        slot.copy_from_slice(&sec4_offset.to_le_bytes());
    }

    let checksum = checksum_64(&payload.buf);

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
        lambda_proxies: lambda_proxies.len(),
        bytes: out.buf.len(),
    };
    Ok((out.buf, stats))
}

/// Decodes and validates a CDS archive from a borrowed slice against `expected` JDK fingerprint.
#[cfg(test)]
pub(crate) fn decode_archive(bytes: &[u8], expected: &JdkFingerprint) -> Result<LoadedCdsArchive> {
    decode_archive_owned(bytes.to_vec(), expected)
}

fn decode_section2(section_bytes: &[u8]) -> Result<Arc<ResolvedConfiguration>> {
    let mut r = Reader::new(section_bytes);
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
    if r.pos != section_bytes.len() {
        return Err(InternalError("CDS section 2 has trailing bytes".to_owned()));
    }
    Ok(Arc::new(ResolvedConfiguration::new(
        resolved,
        package_to_module,
        AHashMap::default(),
        AHashMap::default(),
    )))
}

/// Decodes and validates a CDS archive from an owned byte buffer against `expected` JDK
/// fingerprint, reusing `bytes` directly as the backing `class_blob` without copying the
/// contiguous classfile payload and deferring Section 1 package-table parsing and Section 2
/// (`ResolvedConfiguration`) decoding until actually needed.
#[expect(
    clippy::too_many_lines,
    reason = "sequential header, fingerprint, checksum, and section-offset archive decoder"
)]
pub(crate) fn decode_archive_owned(
    bytes: Vec<u8>,
    expected: &JdkFingerprint,
) -> Result<LoadedCdsArchive> {
    let (modules, package_count, sec2_abs, sec3_abs, class_entries, lambda_proxies) = {
        let mut r = Reader::new(&bytes);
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
        let flags = r.read_u32()?;
        if flags != 0 {
            return Err(InternalError(format!(
                "Unsupported CDS archive flags {flags:#x} (expected 0)"
            )));
        }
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
        let payload_start = r.pos;
        let payload_slice = bytes
            .get(payload_start..)
            .ok_or_else(|| InternalError("CDS archive missing payload".to_owned()))?;
        let actual_checksum = checksum_64(payload_slice);
        if actual_checksum != expected_checksum {
            return Err(InternalError(format!(
                "CDS archive checksum mismatch (expected {expected_checksum:#x}, got {actual_checksum:#x})"
            )));
        }

        let sec2_rel = usize::try_from(r.read_u64()?)
            .map_err(|_| InternalError("CDS section 2 offset overflow".to_owned()))?;
        let sec3_rel = usize::try_from(r.read_u64()?)
            .map_err(|_| InternalError("CDS section 3 offset overflow".to_owned()))?;
        let sec4_rel = usize::try_from(r.read_u64()?)
            .map_err(|_| InternalError("CDS section 4 offset overflow".to_owned()))?;
        if sec2_rel < 24
            || sec3_rel < sec2_rel
            || sec4_rel < sec3_rel
            || sec4_rel > payload_slice.len()
        {
            return Err(InternalError(
                "CDS archive section offsets out of bounds".to_owned(),
            ));
        }
        let sec2_abs = payload_start
            .checked_add(sec2_rel)
            .ok_or_else(|| InternalError("CDS section 2 offset overflow".to_owned()))?;
        let sec3_abs = payload_start
            .checked_add(sec3_rel)
            .ok_or_else(|| InternalError("CDS section 3 offset overflow".to_owned()))?;
        let sec4_abs = payload_start
            .checked_add(sec4_rel)
            .ok_or_else(|| InternalError("CDS section 4 offset overflow".to_owned()))?;

        // Section 1: read only the short module-name table strictly bounded to
        // `bytes[payload_start + 24..sec2_abs]`; per-class module indices in Section 3 make
        // eager Section-1 package-table parsing unnecessary on CDS hits.
        let sec1_slice = bytes
            .get(r.pos..sec2_abs)
            .ok_or_else(|| InternalError("CDS section 1 slice out of bounds".to_owned()))?;
        let mut sec1_reader = Reader::new(sec1_slice);
        let modules = sec1_reader.read_str_vec()?;
        let package_count = usize::try_from(sec1_reader.read_u32()?)
            .map_err(|_| InternalError("CDS package count overflow".to_owned()))?;

        // Jump straight to Section 3; Section 2 (`ResolvedConfiguration`) stays deferred until a
        // JPMS/module query actually needs it.
        r.pos = sec3_abs;
        let class_count = usize::try_from(r.read_u32()?)
            .map_err(|_| InternalError("CDS class count overflow".to_owned()))?;
        let mut class_entries = Vec::with_capacity(class_count.min(65_536));
        for _ in 0..class_count {
            let name = r.read_str()?;
            let offset = usize::try_from(r.read_u32()?)
                .map_err(|_| InternalError("CDS class offset overflow".to_owned()))?;
            let len = usize::try_from(r.read_u32()?)
                .map_err(|_| InternalError("CDS class length overflow".to_owned()))?;
            let mod_idx = r.read_u16()?;
            if mod_idx != u16::MAX && usize::from(mod_idx) >= modules.len() {
                return Err(InternalError(
                    "CDS class module index out of bounds".to_owned(),
                ));
            }
            let warm_len = usize::from(r.read_u16()?);
            let mut warm_methods = Vec::with_capacity(warm_len);
            for _ in 0..warm_len {
                warm_methods.push(r.read_u16()?);
            }
            class_entries.push((name, offset, len, mod_idx, warm_methods));
        }
        let blob_len = usize::try_from(r.read_u32()?)
            .map_err(|_| InternalError("CDS class blob length overflow".to_owned()))?;
        let blob_start = r.pos;
        let blob_slice = r.read_bytes(blob_len)?;
        if r.pos != sec4_abs {
            return Err(InternalError(
                "CDS archive section 3 does not match section 4 offset".to_owned(),
            ));
        }
        for (_, offset, len, _, _) in &mut class_entries {
            if offset
                .checked_add(*len)
                .is_none_or(|end| end > blob_slice.len())
            {
                return Err(InternalError(
                    "CDS class entry out of blob bounds".to_owned(),
                ));
            }
            *offset = blob_start
                .checked_add(*offset)
                .ok_or_else(|| InternalError("CDS class entry offset overflow".to_owned()))?;
        }

        // Section 4: Archived lambda proxy classes (`LambdaProxyClassArchive`).
        let proxy_count = usize::try_from(r.read_u32()?)
            .map_err(|_| InternalError("CDS lambda proxy count overflow".to_owned()))?;
        let mut proxy_headers = Vec::with_capacity(proxy_count.min(16_384));
        for _ in 0..proxy_count {
            let caller = r.read_str()?;
            let interface_method_name = r.read_str()?;
            let factory_type = r.read_str()?;
            let interface_method_type = r.read_str()?;
            let implementation_member = r.read_str()?;
            let dynamic_method_type = r.read_str()?;
            let caller_fingerprint = r.read_u64()?;
            let is_bootstrap_caller = match r.read_u8()? {
                0 => false,
                1 => true,
                tag => {
                    return Err(InternalError(format!(
                        "CDS invalid lambda proxy bootstrap flag: {tag}"
                    )));
                }
            };
            let offset = usize::try_from(r.read_u32()?)
                .map_err(|_| InternalError("CDS lambda proxy offset overflow".to_owned()))?;
            let len = usize::try_from(r.read_u32()?)
                .map_err(|_| InternalError("CDS lambda proxy length overflow".to_owned()))?;
            proxy_headers.push((
                caller,
                interface_method_name,
                factory_type,
                interface_method_type,
                implementation_member,
                dynamic_method_type,
                caller_fingerprint,
                is_bootstrap_caller,
                offset,
                len,
            ));
        }
        let proxy_blob_len = usize::try_from(r.read_u32()?)
            .map_err(|_| InternalError("CDS lambda proxy blob length overflow".to_owned()))?;
        let proxy_blob = r.read_bytes(proxy_blob_len)?;
        if r.pos != bytes.len() {
            return Err(InternalError(
                "CDS archive has trailing bytes after section 4".to_owned(),
            ));
        }
        let mut lambda_proxies = Vec::with_capacity(proxy_headers.len());
        for (
            caller,
            interface_method_name,
            factory_type,
            interface_method_type,
            implementation_member,
            dynamic_method_type,
            caller_fingerprint,
            is_bootstrap_caller,
            offset,
            len,
        ) in proxy_headers
        {
            let end = offset.checked_add(len).ok_or_else(|| {
                InternalError("CDS lambda proxy entry offset overflow".to_owned())
            })?;
            let slice = proxy_blob.get(offset..end).ok_or_else(|| {
                InternalError("CDS lambda proxy entry out of blob bounds".to_owned())
            })?;
            lambda_proxies.push(ArchivedLambdaProxy {
                caller,
                interface_method_name,
                factory_type,
                interface_method_type,
                implementation_member,
                dynamic_method_type,
                caller_fingerprint,
                is_bootstrap_caller,
                class_bytes: slice.to_vec(),
            });
        }

        (
            modules,
            package_count,
            sec2_abs,
            sec3_abs,
            class_entries,
            lambda_proxies,
        )
    };

    let class_blob = Arc::new(bytes);
    let resolved_config = PendingResolvedConfig::Deferred {
        blob: Arc::clone(&class_blob),
        sec2_abs,
        sec3_abs,
    };

    Ok(LoadedCdsArchive {
        modules,
        package_count,
        resolved_config,
        class_blob,
        class_entries,
        lambda_proxies,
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
    let loaded = if let Ok(loaded) = decode_archive_owned(bytes.to_vec(), &fp) {
        loaded
    } else {
        // Also wrap arbitrary bytes with a valid header + 64-bit checksum so fuzzers
        // reach all four payload sections directly.
        let checksum = checksum_64(bytes);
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
        decode_archive_owned(framed.buf, &fp)?
    };
    let resolved = loaded.resolved_config.resolve()?;
    Ok(CdsArchiveStats {
        modules: loaded.modules.len(),
        packages: loaded.package_count,
        resolved_modules: resolved.len(),
        classes: loaded.class_entries.len(),
        lambda_proxies: loaded.lambda_proxies.len(),
        bytes: bytes.len(),
    })
}

type CachedLambdaProxyEntry = (u64, u64, u32, Arc<Vec<ArchivedLambdaProxy>>);

static CACHED_LAMBDA_PROXIES: OnceLock<RwLock<AHashMap<PathBuf, CachedLambdaProxyEntry>>> =
    OnceLock::new();

fn file_stamp(path: &Path) -> Option<(u64, u64, u32)> {
    let meta = fs::metadata(path).ok()?;
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
    Some((meta.len(), secs, nanos))
}

/// Returns previously decoded Section 4 archived lambda proxies for `archive_path` when the
/// archive file on disk still matches its cached size and modification timestamp.
pub(crate) fn cached_lambda_proxies(archive_path: &Path) -> Option<Vec<ArchivedLambdaProxy>> {
    let stamp = file_stamp(archive_path)?;
    let map = CACHED_LAMBDA_PROXIES.get()?.read().ok()?;
    let (len, secs, nanos, proxies) = map.get(archive_path)?;
    ((*len, *secs, *nanos) == stamp).then(|| (**proxies).clone())
}

/// Reads and validates a CDS archive from `archive_path` against `jimage_path` and `java_version`.
pub(crate) fn load_archive_file(
    archive_path: &Path,
    jimage_path: &Path,
    java_version: &str,
) -> Result<LoadedCdsArchive> {
    let expected = JdkFingerprint::for_jimage(jimage_path, java_version)?;
    let stamp = file_stamp(archive_path);
    let bytes = fs::read(archive_path).map_err(|error| {
        InternalError(format!(
            "Failed to read CDS archive {}: {error}",
            archive_path.display()
        ))
    })?;
    let loaded = decode_archive_owned(bytes, &expected)?;
    if let Some((len, secs, nanos)) = stamp {
        let cache = CACHED_LAMBDA_PROXIES.get_or_init(|| RwLock::new(AHashMap::default()));
        if let Ok(mut map) = cache.write() {
            map.insert(
                archive_path.to_path_buf(),
                (len, secs, nanos, Arc::new(loaded.lambda_proxies.clone())),
            );
        }
    }
    Ok(loaded)
}

static ARCHIVE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(target_family = "wasm")]
const fn current_pid() -> u32 {
    0
}

#[cfg(not(target_family = "wasm"))]
fn current_pid() -> u32 {
    std::process::id()
}

fn next_sibling_temp_path(archive_path: &Path, suffix: &str) -> Result<PathBuf> {
    let Some(file_name) = archive_path.file_name() else {
        return Err(InternalError(format!(
            "Invalid CDS archive path {}",
            archive_path.display()
        )));
    };
    let pid = current_pid();
    let seq = ARCHIVE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(".{}.{pid}.{seq}.{suffix}", file_name.to_string_lossy());
    Ok(match archive_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    })
}

struct TempFileGuard {
    path: PathBuf,
    remove_on_drop: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            remove_on_drop: true,
        }
    }

    fn persist(&mut self) {
        self.remove_on_drop = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.remove_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(any(windows, all(test, not(target_family = "wasm"))))]
fn is_retryable_windows_replace_error(error: &std::io::Error) -> bool {
    const WIN32_ERROR_ACCESS_DENIED: i32 = 5;
    const WIN32_ERROR_SHARING_VIOLATION: i32 = 32;
    error.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(
            error.raw_os_error(),
            Some(WIN32_ERROR_ACCESS_DENIED | WIN32_ERROR_SHARING_VIOLATION)
        )
}

#[cfg(any(windows, all(test, not(target_family = "wasm"))))]
fn retry_atomic_replace_with_sleep<F, S>(mut op: F, mut sleep_ms: S) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    S: FnMut(u64),
{
    const BACKOFF_MS: [u64; 8] = [1, 2, 4, 8, 16, 32, 64, 128];
    for delay_ms in BACKOFF_MS {
        match op() {
            Ok(()) => return Ok(()),
            Err(error) if is_retryable_windows_replace_error(&error) => {
                sleep_ms(delay_ms);
            }
            Err(error) => return Err(error),
        }
    }
    op()
}

#[cfg(windows)]
fn replace_archive_file(temp_path: &Path, archive_path: &Path) -> std::io::Result<()> {
    // Rust's `std::fs::rename` on Windows uses `SetFileInformationByHandle` (`FileRenameInfoEx`
    // with `FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS`, falling back
    // to `FileRenameInfo` with `ReplaceIfExists`). Retry atomic replacement directly with bounded
    // exponential backoff on transient sharing/access-denied errors without ever moving
    // `archive_path` out of the way first (which would create a missing-file window and concurrent
    // writer rollback hazards).
    retry_atomic_replace_with_sleep(
        || fs::rename(temp_path, archive_path),
        |delay_ms| std::thread::sleep(std::time::Duration::from_millis(delay_ms)),
    )
}

#[cfg(not(windows))]
fn replace_archive_file(temp_path: &Path, archive_path: &Path) -> std::io::Result<()> {
    fs::rename(temp_path, archive_path)
}

/// Atomically writes `archive_bytes` to `archive_path` (creating parent directories if needed)
/// via a uniquely named sibling temporary file followed by rename.
pub(crate) fn write_archive_file(archive_path: &Path, archive_bytes: &[u8]) -> Result<()> {
    if archive_path.file_name().is_none() {
        return Err(InternalError(format!(
            "Invalid CDS archive path {}",
            archive_path.display()
        )));
    }
    if archive_path.is_dir() {
        return Err(InternalError(format!(
            "Failed to write CDS archive {}: target is a directory",
            archive_path.display()
        )));
    }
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

    let (temp_path, mut file) = loop {
        let candidate = next_sibling_temp_path(archive_path, "tmp")?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(InternalError(format!(
                    "Failed to create temporary CDS archive {}: {error}",
                    candidate.display()
                )));
            }
        }
    };
    let mut temp_guard = TempFileGuard::new(temp_path);

    let write_result = file
        .write_all(archive_bytes)
        .and_then(|()| file.flush())
        .and_then(|()| match file.sync_all() {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => Ok(()),
            Err(error) => Err(error),
        });
    drop(file);
    write_result.map_err(|error| {
        InternalError(format!(
            "Failed to write temporary CDS archive {}: {error}",
            temp_guard.path.display()
        ))
    })?;

    replace_archive_file(&temp_guard.path, archive_path).map_err(|error| {
        InternalError(format!(
            "Failed to install CDS archive {}: {error}",
            archive_path.display()
        ))
    })?;
    temp_guard.persist();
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
            (
                "java/lang/Object".to_owned(),
                vec![0xCA, 0xFE, 0xBA, 0xBE],
                vec![0u16, 2u16],
            ),
            (
                "java/lang/String".to_owned(),
                vec![1, 2, 3, 4, 5, 6],
                vec![],
            ),
        ];

        let proxies = vec![ArchivedLambdaProxy {
            caller: "java.time.format.DateTimeFormatter".to_owned(),
            interface_method_name: "queryFrom".to_owned(),
            factory_type: "()Ljava/time/temporal/TemporalQuery;".to_owned(),
            interface_method_type: "(Ljava/time/temporal/TemporalAccessor;)Ljava/lang/Object;"
                .to_owned(),
            implementation_member:
                "java.time.format.DateTimeFormatter.lambda$static$0:(Ljava/time/temporal/TemporalAccessor;)Ljava/time/Period;#100663306"
                    .to_owned(),
            dynamic_method_type: "(Ljava/time/temporal/TemporalAccessor;)Ljava/time/Period;"
                .to_owned(),
            caller_fingerprint: 0,
            is_bootstrap_caller: true,
            class_bytes: vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69],
        }];

        let (encoded, stats) =
            encode_archive(&fp, &modules, &packages, &resolved, &classes, &proxies)?;
        assert_eq!(stats.modules, 2);
        assert_eq!(stats.packages, 2);
        assert_eq!(stats.resolved_modules, 1);
        assert_eq!(stats.classes, 2);
        assert_eq!(stats.lambda_proxies, 1);
        assert_eq!(stats.bytes, encoded.len());

        // Valid decode.
        let decoded = decode_archive(&encoded, &fp)?;
        let decoded_resolved = decoded.resolved_config.resolve()?;
        assert_eq!(decoded.modules, modules);
        assert_eq!(decoded.lambda_proxies, proxies);
        assert_eq!(decoded_resolved.len(), 1);
        assert_eq!(
            decoded_resolved.find_module_for_package("java/lang"),
            Some("java.base")
        );
        assert!(decoded_resolved.exports("java.base", "jdk/internal/misc", "java.logging"));
        assert!(decoded_resolved.opens("java.base", "java/lang/reflect", "java.logging"));
        let base_mod = decoded_resolved.get("java.base").expect("java.base module");
        assert_eq!(base_mod.descriptor().requires.len(), 1);
        assert_eq!(
            base_mod.descriptor().main_class.as_deref(),
            Some("jdk/internal/misc/Main")
        );
        assert_eq!(decoded.class_entries.len(), 2);
        let (name0, off0, len0, mod_idx0, warm0) =
            decoded.class_entries.first().expect("first class entry");
        assert_eq!(name0, "java/lang/Object");
        assert_eq!(*mod_idx0, 0);
        assert_eq!(warm0, &[0u16, 2u16]);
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

    #[expect(
        clippy::too_many_lines,
        reason = "covers invalid tag, count, and out-of-bounds offset rejection across RCDS sections"
    )]
    #[test]
    fn cds_invalid_tags_and_oob_class_entries_rejected() -> Result<()> {
        let fp = sample_fingerprint();
        let write_framed_sections = |sec1: &[u8], sec2: &[u8], sec3: &[u8]| -> Result<Vec<u8>> {
            let mut empty_sec4 = Writer::with_capacity(8);
            empty_sec4.write_u32(0); // proxy_count
            empty_sec4.write_u32(0); // proxy_blob_len
            let sec2_off = (24 + sec1.len()) as u64;
            let sec3_off = (24 + sec1.len() + sec2.len()) as u64;
            let sec4_off = (24 + sec1.len() + sec2.len() + sec3.len()) as u64;
            let mut payload = Writer::with_capacity(
                24 + sec1.len() + sec2.len() + sec3.len() + empty_sec4.buf.len(),
            );
            payload.write_u64(sec2_off);
            payload.write_u64(sec3_off);
            payload.write_u64(sec4_off);
            payload.buf.extend_from_slice(sec1);
            payload.buf.extend_from_slice(sec2);
            payload.buf.extend_from_slice(sec3);
            payload.buf.extend_from_slice(&empty_sec4.buf);
            let checksum = checksum_64(&payload.buf);
            let mut out = Writer::with_capacity(64 + payload.buf.len());
            out.buf.extend_from_slice(CDS_MAGIC);
            out.write_u32(CDS_FORMAT_VERSION);
            out.write_u32(0);
            out.write_u64(fp.jimage_size);
            out.write_u64(fp.jimage_mtime_secs);
            out.write_u32(fp.jimage_mtime_nanos);
            out.write_str(&fp.java_version)?;
            out.write_u64(checksum);
            out.buf.extend_from_slice(&payload.buf);
            Ok(out.buf)
        };

        let mut empty_sec1 = Writer::with_capacity(8);
        empty_sec1.write_u32(0); // modules
        empty_sec1.write_u32(0); // packages
        let mut empty_sec2 = Writer::with_capacity(8);
        empty_sec2.write_u32(0); // resolved modules
        empty_sec2.write_u32(0); // resolved packages
        let mut empty_sec3 = Writer::with_capacity(8);
        empty_sec3.write_u32(0); // class_count
        empty_sec3.write_u32(0); // blob_len

        // Invalid UTF-8 string in modules list.
        let mut bad_utf8 = Writer::with_capacity(32);
        bad_utf8.write_u32(1);
        bad_utf8.write_u32(2);
        bad_utf8.buf.extend_from_slice(&[0xFF, 0xFE]);
        assert!(
            decode_archive(
                &write_framed_sections(&bad_utf8.buf, &empty_sec2.buf, &empty_sec3.buf)?,
                &fp
            )
            .is_err()
        );

        // Invalid option tag on module descriptor version.
        let mut bad_opt = Writer::with_capacity(64);
        bad_opt.write_u32(1); // resolved modules
        bad_opt.write_str("m")?;
        bad_opt.write_u16(0);
        bad_opt.write_u8(9); // invalid option tag
        let decoded_opt = decode_archive(
            &write_framed_sections(&empty_sec1.buf, &bad_opt.buf, &empty_sec3.buf)?,
            &fp,
        )?;
        assert!(decoded_opt.resolved_config.resolve().is_err());

        // Invalid exports target tag.
        let mut bad_exp = Writer::with_capacity(64);
        bad_exp.write_u32(1);
        bad_exp.write_str("m")?;
        bad_exp.write_u16(0);
        bad_exp.write_u8(0); // version = None
        bad_exp.write_u32(0); // requires
        bad_exp.write_u32(1); // exports
        bad_exp.write_str("pkg")?;
        bad_exp.write_u8(7); // invalid exports tag
        let decoded_exp = decode_archive(
            &write_framed_sections(&empty_sec1.buf, &bad_exp.buf, &empty_sec3.buf)?,
            &fp,
        )?;
        assert!(decoded_exp.resolved_config.resolve().is_err());

        // Invalid opens target tag.
        let mut bad_opens = Writer::with_capacity(64);
        bad_opens.write_u32(1);
        bad_opens.write_str("m")?;
        bad_opens.write_u16(0);
        bad_opens.write_u8(0); // version = None
        bad_opens.write_u32(0); // requires
        bad_opens.write_u32(0); // exports
        bad_opens.write_u32(1); // opens
        bad_opens.write_str("pkg")?;
        bad_opens.write_u8(7); // invalid opens tag
        let decoded_opens = decode_archive(
            &write_framed_sections(&empty_sec1.buf, &bad_opens.buf, &empty_sec3.buf)?,
            &fp,
        )?;
        assert!(decoded_opens.resolved_config.resolve().is_err());

        // Class entry pointing past end of blob.
        let mut bad_oob = Writer::with_capacity(64);
        bad_oob.write_u32(1); // class_count
        bad_oob.write_str("java/lang/Object")?;
        bad_oob.write_u32(4); // offset
        bad_oob.write_u32(8); // len -> 12 > blob_len 4
        bad_oob.write_u16(0); // mod_idx
        bad_oob.write_u16(0); // warm_methods count
        bad_oob.write_u32(4); // blob_len
        bad_oob.buf.extend_from_slice(&[1, 2, 3, 4]);
        assert!(
            decode_archive(
                &write_framed_sections(&empty_sec1.buf, &empty_sec2.buf, &bad_oob.buf)?,
                &fp
            )
            .is_err()
        );

        Ok(())
    }

    #[test]
    fn cds_oob_mod_idx_rejected() -> Result<()> {
        let fp = sample_fingerprint();
        let mut sec1 = Writer::with_capacity(16);
        sec1.write_str_vec(&["java.base".to_owned()])?;
        sec1.write_u32(0);
        let mut sec2 = Writer::with_capacity(8);
        sec2.write_u32(0);
        let mut sec3 = Writer::with_capacity(32);
        sec3.write_u32(1); // 1 class
        sec3.write_str("java/lang/Object")?;
        sec3.write_u32(0); // offset
        sec3.write_u32(0); // len
        sec3.write_u16(99); // OOB mod_idx (only 1 module)
        sec3.write_u16(0); // warm_len
        sec3.write_u32(0); // blob_len

        let mut sec4 = Writer::with_capacity(8);
        sec4.write_u32(0);
        sec4.write_u32(0);

        let sec2_off = (24 + sec1.buf.len()) as u64;
        let sec3_off = (24 + sec1.buf.len() + sec2.buf.len()) as u64;
        let sec4_off = (24 + sec1.buf.len() + sec2.buf.len() + sec3.buf.len()) as u64;
        let mut payload = Writer::with_capacity(
            24 + sec1.buf.len() + sec2.buf.len() + sec3.buf.len() + sec4.buf.len(),
        );
        payload.write_u64(sec2_off);
        payload.write_u64(sec3_off);
        payload.write_u64(sec4_off);
        payload.buf.extend_from_slice(&sec1.buf);
        payload.buf.extend_from_slice(&sec2.buf);
        payload.buf.extend_from_slice(&sec3.buf);
        payload.buf.extend_from_slice(&sec4.buf);
        let checksum = checksum_64(&payload.buf);

        let mut out = Writer::with_capacity(64 + payload.buf.len());
        out.buf.extend_from_slice(CDS_MAGIC);
        out.write_u32(CDS_FORMAT_VERSION);
        out.write_u32(0);
        out.write_u64(fp.jimage_size);
        out.write_u64(fp.jimage_mtime_secs);
        out.write_u32(fp.jimage_mtime_nanos);
        out.write_str(&fp.java_version)?;
        out.write_u64(checksum);
        out.buf.extend_from_slice(&payload.buf);
        assert!(decode_archive(&out.buf, &fp).is_err());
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
            &[("java/lang/Object".to_owned(), vec![1, 2, 3], vec![])],
            &[],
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
        // Writing through a file parent or over an existing directory fails cleanly and leaves no
        // temporary sibling files behind.
        assert!(write_archive_file(&fake_jimage.join("child.rcds"), &encoded).is_err());
        assert!(write_archive_file(dir.path(), &encoded).is_err());
        assert!(write_archive_file(Path::new(""), &encoded).is_err());

        // Overwriting an existing archive atomically replaces it and leaves no temp files behind.
        let (encoded_v2, _) = encode_archive(
            &fp,
            &["java.base".to_owned()],
            &[("java/lang".to_owned(), 0)],
            &sample_resolved_config(),
            &[
                ("java/lang/Object".to_owned(), vec![4, 5, 6, 7], vec![]),
                ("java/lang/String".to_owned(), vec![8, 9], vec![]),
            ],
            &[],
        )?;
        write_archive_file(&nested_archive, &encoded_v2)?;
        let loaded_v2 = load_archive_file(&nested_archive, &fake_jimage, "25.0.5")?;
        assert_eq!(loaded_v2.class_entries.len(), 2);

        let cache_dir = nested_archive
            .parent()
            .ok_or_else(|| InternalError("nested archive parent missing".to_owned()))?;
        let entries: Vec<_> = fs::read_dir(cache_dir)?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("app.rcds")]);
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
        let classes = vec![(
            "java/lang/Object".to_owned(),
            vec![0xCA, 0xFE, 0xBA, 0xBE],
            vec![],
        )];
        let (encoded, _) = encode_archive(&fp, &modules, &packages, &resolved, &classes, &[])?;

        // Full RCDS archive takes the direct decode path.
        let full_stats = validate_cds_archive_bytes(&encoded)?;
        assert_eq!(full_stats.modules, 1);
        assert_eq!(full_stats.packages, 1);
        assert_eq!(full_stats.resolved_modules, 1);
        assert_eq!(full_stats.classes, 1);
        assert_eq!(full_stats.lambda_proxies, 0);
        assert_eq!(full_stats.bytes, encoded.len());

        // Raw payload (without header + checksum) takes the checksum-wrapped framing path.
        let header_len = CDS_MAGIC.len() + 4 + 4 + 8 + 8 + 4 + (4 + fp.java_version.len()) + 8;
        let raw_payload = encoded.get(header_len..).expect("payload slice");
        let raw_stats = validate_cds_archive_bytes(raw_payload)?;
        assert_eq!(raw_stats.modules, 1);
        assert_eq!(raw_stats.packages, 1);
        assert_eq!(raw_stats.resolved_modules, 1);
        assert_eq!(raw_stats.classes, 1);
        assert_eq!(raw_stats.lambda_proxies, 0);
        assert_eq!(raw_stats.bytes, raw_payload.len());

        // Arbitrary invalid bytes fail both direct and framed decoding.
        assert!(validate_cds_archive_bytes(b"invalid-cds-payload").is_err());
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn cds_write_archive_file_concurrent_writers_and_readers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let fake_jimage = dir.path().join("modules");
        fs::write(&fake_jimage, b"jimage-content")?;

        let fp = JdkFingerprint::for_jimage(&fake_jimage, "25.0.5")?;
        let (archive_a, _) = encode_archive(
            &fp,
            &["java.base".to_owned()],
            &[("java/lang".to_owned(), 0)],
            &sample_resolved_config(),
            &[("java/lang/Object".to_owned(), vec![0xAA; 64 * 1024], vec![])],
            &[],
        )?;
        let (archive_b, _) = encode_archive(
            &fp,
            &["java.base".to_owned()],
            &[("java/lang".to_owned(), 0)],
            &sample_resolved_config(),
            &[
                ("java/lang/Object".to_owned(), vec![0xBB; 64 * 1024], vec![]),
                ("java/lang/String".to_owned(), vec![0xCC; 32 * 1024], vec![]),
            ],
            &[],
        )?;

        let shared_archive = dir.path().join("shared.rcds");
        write_archive_file(&shared_archive, &archive_a)?;

        let archive_a = Arc::new(archive_a);
        let archive_b = Arc::new(archive_b);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let mut writers = Vec::new();
        for w in 0..2 {
            let path = shared_archive.clone();
            let payload = if w == 0 {
                Arc::clone(&archive_a)
            } else {
                Arc::clone(&archive_b)
            };
            writers.push(std::thread::spawn(move || -> Result<()> {
                for _ in 0..20 {
                    write_archive_file(&path, &payload)?;
                }
                Ok(())
            }));
        }

        let mut readers = Vec::new();
        for _ in 0..2 {
            let path = shared_archive.clone();
            let jimage = fake_jimage.clone();
            let stop_flag = Arc::clone(&stop);
            readers.push(std::thread::spawn(move || -> Result<()> {
                while !stop_flag.load(Ordering::Acquire) {
                    let loaded = load_archive_file(&path, &jimage, "25.0.5")?;
                    assert!(
                        loaded.class_entries.len() == 1 || loaded.class_entries.len() == 2,
                        "unexpected class entry count: {}",
                        loaded.class_entries.len()
                    );
                }
                Ok(())
            }));
        }

        for writer in writers {
            writer
                .join()
                .map_err(|_| InternalError("writer thread panicked".to_owned()))??;
        }
        stop.store(true, Ordering::Release);
        for reader in readers {
            reader
                .join()
                .map_err(|_| InternalError("reader thread panicked".to_owned()))??;
        }

        let remaining: Vec<_> = fs::read_dir(dir.path())?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| {
                Path::new(name).extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("tmp") || ext.eq_ignore_ascii_case("bak")
                })
            })
            .collect();
        assert!(
            remaining.is_empty(),
            "leftover temporary CDS files found: {remaining:?}"
        );
        Ok(())
    }

    #[test]
    fn cds_pending_ready_section_bounds_and_fingerprint_mismatches() -> Result<()> {
        let ready = PendingResolvedConfig::Ready(Arc::new(sample_resolved_config()));
        assert_eq!(ready.resolve()?.len(), 1);

        let bad_deferred = PendingResolvedConfig::Deferred {
            blob: Arc::new(vec![0u8; 4]),
            sec2_abs: 2,
            sec3_abs: 10,
        };
        assert!(bad_deferred.resolve().is_err());

        let fp = sample_fingerprint();
        let (encoded, _) = encode_archive(
            &fp,
            &["java.base".to_owned()],
            &[("java/lang".to_owned(), 0)],
            &sample_resolved_config(),
            &[],
            &[],
        )?;

        let mut wrong_secs = fp.clone();
        wrong_secs.jimage_mtime_secs += 1;
        assert!(decode_archive(&encoded, &wrong_secs).is_err());

        let mut wrong_nanos = fp.clone();
        wrong_nanos.jimage_mtime_nanos += 1;
        assert!(decode_archive(&encoded, &wrong_nanos).is_err());

        let mut wrong_ver = fp.clone();
        wrong_ver.java_version = "21.0.1".to_owned();
        assert!(decode_archive(&encoded, &wrong_ver).is_err());

        // Craft archives with invalid section offsets (sec2 < 24, sec3 < sec2, sec4 < sec3,
        // sec4 > payload, and sec2 == 24 leaving Section 1 empty).
        for (sec2_rel, sec3_rel, sec4_rel) in [
            (8u64, 24u64, 24u64),
            (32u64, 24u64, 32u64),
            (24u64, 32u64, 24u64),
            (24u64, 24u64, 9999u64),
            (24u64, 24u64, 24u64),
        ] {
            let mut payload = Writer::with_capacity(40);
            payload.write_u64(sec2_rel);
            payload.write_u64(sec3_rel);
            payload.write_u64(sec4_rel);
            payload.write_u32(0);
            let checksum = checksum_64(&payload.buf);
            let mut out = Writer::with_capacity(64 + payload.buf.len());
            out.buf.extend_from_slice(CDS_MAGIC);
            out.write_u32(CDS_FORMAT_VERSION);
            out.write_u32(0);
            out.write_u64(fp.jimage_size);
            out.write_u64(fp.jimage_mtime_secs);
            out.write_u32(fp.jimage_mtime_nanos);
            out.write_str(&fp.java_version)?;
            out.write_u64(checksum);
            out.buf.extend_from_slice(&payload.buf);
            assert!(decode_archive(&out.buf, &fp).is_err());
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn windows_atomic_replace_retries_with_bounded_exponential_backoff() {
        // 1. Transient PermissionDenied / sharing violations succeed with exponential backoff.
        let mut attempts = 0usize;
        let mut delays = Vec::new();
        let res = retry_atomic_replace_with_sleep(
            || {
                attempts += 1;
                if attempts <= 3 {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "busy",
                    ))
                } else {
                    Ok(())
                }
            },
            |ms| delays.push(ms),
        );
        assert!(res.is_ok());
        assert_eq!(attempts, 4);
        assert_eq!(delays, vec![1, 2, 4]);

        // 2. Persistent PermissionDenied exhausts the bounded backoff schedule cleanly.
        let mut exhausted_attempts = 0usize;
        let mut exhausted_delays = Vec::new();
        let res = retry_atomic_replace_with_sleep(
            || {
                exhausted_attempts += 1;
                Err(std::io::Error::from_raw_os_error(32))
            },
            |ms| exhausted_delays.push(ms),
        );
        assert!(res.is_err());
        assert_eq!(exhausted_attempts, 9);
        assert_eq!(exhausted_delays, vec![1, 2, 4, 8, 16, 32, 64, 128]);

        // 3. Non-retryable errors abort immediately without sleeping.
        let mut non_retryable_attempts = 0usize;
        let mut non_retryable_delays = Vec::new();
        let res = retry_atomic_replace_with_sleep(
            || {
                non_retryable_attempts += 1;
                Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"))
            },
            |ms| non_retryable_delays.push(ms),
        );
        assert_eq!(
            res.expect_err("not found").kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(non_retryable_attempts, 1);
        assert_eq!(non_retryable_delays, Vec::<u64>::new());
    }

    #[test]
    fn cds_rejects_nonzero_flags_and_trailing_bytes() -> Result<()> {
        let fp = sample_fingerprint();
        let modules = vec!["java.base".to_owned()];
        let packages = vec![("java/lang".to_owned(), 0u16)];
        let resolved = sample_resolved_config();
        let classes = vec![("java/lang/Object".to_owned(), vec![1, 2, 3, 4], vec![])];
        let (encoded, _) = encode_archive(&fp, &modules, &packages, &resolved, &classes, &[])?;

        // 1. Non-zero reserved flags must be rejected.
        let mut bad_flags = encoded.clone();
        if let Some(slot) = bad_flags.get_mut(12..16) {
            slot.copy_from_slice(&1u32.to_le_bytes());
        }
        assert!(decode_archive(&bad_flags, &fp).is_err());

        // 2. Trailing bytes after Section 3 (with updated checksum) must be rejected.
        let payload_start = 8 + 4 + 4 + 8 + 8 + 4 + 4 + fp.java_version.len() + 8;
        let mut with_trailing = encoded.clone();
        with_trailing.push(0xAA);
        let new_checksum = checksum_64(
            with_trailing
                .get(payload_start..)
                .expect("payload slice exists"),
        );
        if let Some(slot) = with_trailing.get_mut(payload_start - 8..payload_start) {
            slot.copy_from_slice(&new_checksum.to_le_bytes());
        }
        assert!(decode_archive(&with_trailing, &fp).is_err());

        // 3. Trailing bytes inside Section 2 must be rejected on `resolve()`.
        let decoded = decode_archive(&encoded, &fp)?;
        let PendingResolvedConfig::Deferred {
            blob,
            sec2_abs,
            sec3_abs,
        } = decoded.resolved_config
        else {
            panic!("expected deferred section 2");
        };
        let mut sec2_bytes = blob
            .get(sec2_abs..sec3_abs)
            .expect("section 2 slice")
            .to_vec();
        sec2_bytes.push(0x55);
        assert!(decode_section2(&sec2_bytes).is_err());
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        clippy::indexing_slicing,
        clippy::unwrap_in_result,
        reason = "tests structural CDS archive corruption at exact byte offsets"
    )]
    #[test]
    fn cds_reader_eof_module_descriptor_roundtrip_and_corruption_paths() -> Result<()> {
        use ristretto_classloader::module::{Exports, Opens, Provides, Requires, RequiresFlags};

        // 1. Truncated Reader error paths
        let mut r_empty = Reader::new(&[]);
        assert!(r_empty.read_u8().is_err());
        assert!(r_empty.read_u16().is_err());
        assert!(r_empty.read_u32().is_err());
        assert!(r_empty.read_u64().is_err());
        assert!(r_empty.read_bytes(1).is_err());
        assert!(r_empty.read_str().is_err());
        assert!(r_empty.read_str_vec().is_err());

        // 2. Full ModuleDescriptor write + read roundtrip with requires/exports/opens/uses/provides/packages
        let desc = ModuleDescriptor {
            name: "com.full.mod".to_owned(),
            version: Some("1.2.3".to_owned()),
            flags: ModuleFlags::OPEN,
            main_class: Some("com/full/Main".to_owned()),
            requires: vec![Requires {
                name: "java.base".to_owned(),
                flags: RequiresFlags::MANDATED,
                version: Some("25".to_owned()),
            }],
            exports: vec![
                Exports {
                    package: "com/full/api".to_owned(),
                    targets: None,
                },
                Exports {
                    package: "com/full/internal".to_owned(),
                    targets: Some(vec!["com.friend".to_owned()]),
                },
            ],
            opens: vec![
                Opens {
                    package: "com/full/open".to_owned(),
                    targets: None,
                },
                Opens {
                    package: "com/full/qopen".to_owned(),
                    targets: Some(vec!["com.friend".to_owned()]),
                },
            ],
            uses: vec!["com/full/Spi".to_owned()],
            provides: vec![Provides {
                service: "com/full/Spi".to_owned(),
                implementations: vec!["com/full/SpiImpl".to_owned()],
            }],
            packages: ["com/full/api".to_owned(), "com/full/open".to_owned()]
                .into_iter()
                .collect(),
        };
        let mut w = Writer::with_capacity(256);
        write_module_descriptor(&mut w, &desc)?;
        let mut r = Reader::new(&w.buf);
        let decoded_desc = read_module_descriptor(&mut r)?;
        assert_eq!(decoded_desc.name, "com.full.mod");
        assert_eq!(decoded_desc.requires.len(), 1);
        assert_eq!(decoded_desc.exports.len(), 2);
        assert_eq!(decoded_desc.opens.len(), 2);
        assert_eq!(decoded_desc.uses.len(), 1);
        assert_eq!(decoded_desc.provides.len(), 1);
        assert_eq!(decoded_desc.packages.len(), 2);

        // 3. Path / I/O helpers: default_archive_path, next_sibling_temp_path, load_archive_file missing, write_archive_file bad dir
        #[cfg(target_family = "wasm")]
        let tmp = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let tmp = tempfile::tempdir()?;
        let _ = default_archive_path(tmp.path(), &sample_fingerprint());
        let p = tmp.path().join("test.jsa");
        let _ = next_sibling_temp_path(&p, "tmp");
        assert!(load_archive_file(&p, &tmp.path().join("modules"), "25").is_err());
        // Writing to a path whose parent is a file fails cleanly
        let blocker = tmp.path().join("blocker");
        fs::write(&blocker, b"x")?;
        assert!(write_archive_file(&blocker.join("child.jsa"), b"data").is_err());
        // Invalid archive path without filename (`/` -> `next_sibling_temp_path` error)
        assert!(next_sibling_temp_path(Path::new("/"), "tmp").is_err());
        // Replacing a directory path with a file fails cleanly in `write_archive_file`
        let dir_target = tmp.path().join("target_is_dir");
        fs::create_dir_all(&dir_target)?;
        assert!(write_archive_file(&dir_target, b"data").is_err());

        // Corrupted section 4 lambda proxy tag / OOB offset rejected in `decode_archive_owned`.
        let fp = sample_fingerprint();
        let modules = vec!["java.base".to_owned()];
        let packages = vec![("java/lang".to_owned(), 0u16)];
        let resolved = sample_resolved_config();
        let classes = vec![("java/lang/Object".to_owned(), vec![1, 2, 3, 4], vec![])];
        let lambdas = vec![ArchivedLambdaProxy {
            caller: "Test".to_owned(),
            interface_method_name: "run".to_owned(),
            interface_method_type: "()V".to_owned(),
            factory_type: "()Ljava/lang/Runnable;".to_owned(),
            implementation_member: "Test.lambda$0:()V#6".to_owned(),
            dynamic_method_type: "()V".to_owned(),
            caller_fingerprint: 0,
            is_bootstrap_caller: false,
            class_bytes: vec![0xCA, 0xFE, 0xBA, 0xBE],
        }];
        let (encoded, _) = encode_archive(&fp, &modules, &packages, &resolved, &classes, &lambdas)?;
        let decoded = decode_archive(&encoded, &fp)?;
        assert_eq!(decoded.lambda_proxies.len(), 1);

        // Helper to resign payload checksum after mutating payload bytes so we reach structural checks.
        let payload_start = CDS_MAGIC.len() + 4 + 4 + 8 + 8 + 4 + 4 + fp.java_version.len() + 8;
        let checksum_off = payload_start - 8;
        let resign = |buf: &mut [u8]| {
            let cs = checksum_64(&buf[payload_start..]);
            buf[checksum_off..payload_start].copy_from_slice(&cs.to_le_bytes());
        };

        // Bad magic, bad version, bad flags, fingerprint mismatch, checksum mismatch.
        let mut bad_magic = encoded.clone();
        bad_magic[0] ^= 0xFF;
        assert!(decode_archive(&bad_magic, &fp).is_err());

        let mut bad_ver = encoded.clone();
        bad_ver[8..12].copy_from_slice(&999u32.to_le_bytes());
        assert!(decode_archive(&bad_ver, &fp).is_err());

        let mut bad_flags = encoded.clone();
        bad_flags[12..16].copy_from_slice(&1u32.to_le_bytes());
        assert!(decode_archive(&bad_flags, &fp).is_err());

        let mut wrong_fp = fp.clone();
        wrong_fp.jimage_size += 1;
        assert!(decode_archive(&encoded, &wrong_fp).is_err());

        let mut bad_cs = encoded.clone();
        bad_cs[payload_start] ^= 1;
        assert!(decode_archive(&bad_cs, &fp).is_err());

        // Section offsets out of bounds (`sec2_rel < 24`).
        let mut bad_sec_off = encoded.clone();
        bad_sec_off[payload_start..payload_start + 8].copy_from_slice(&8u64.to_le_bytes());
        resign(&mut bad_sec_off);
        assert!(decode_archive(&bad_sec_off, &fp).is_err());

        // Trailing bytes after section 4.
        let mut trailing = encoded.clone();
        trailing.push(0x99);
        resign(&mut trailing);
        assert!(decode_archive(&trailing, &fp).is_err());

        // Read section 3 & section 4 offsets from the valid payload header.
        let sec3_rel = usize::try_from(u64::from_le_bytes(
            encoded[payload_start + 8..payload_start + 16]
                .try_into()
                .expect("sec3"),
        ))
        .expect("sec3 usize");
        let sec4_rel = usize::try_from(u64::from_le_bytes(
            encoded[payload_start + 16..payload_start + 24]
                .try_into()
                .expect("sec4"),
        ))
        .expect("sec4 usize");
        let sec3_abs = payload_start + sec3_rel;
        let sec4_abs = payload_start + sec4_rel;

        // Class module index out of bounds (in section 3: count(4) + name_len(4) + "java/lang/Object"(16) + off(4) + len(4) -> mod_idx(2)).
        let class_mod_idx_off = sec3_abs + 4 + 4 + "java/lang/Object".len() + 4 + 4;
        let mut bad_mod_idx = encoded.clone();
        bad_mod_idx[class_mod_idx_off..class_mod_idx_off + 2].copy_from_slice(&5u16.to_le_bytes());
        resign(&mut bad_mod_idx);
        assert!(decode_archive(&bad_mod_idx, &fp).is_err());

        // Class entry out of blob bounds (`len` > blob_len).
        let class_len_off = sec3_abs + 4 + 4 + "java/lang/Object".len() + 4;
        let mut bad_cls_len = encoded.clone();
        bad_cls_len[class_len_off..class_len_off + 4].copy_from_slice(&999u32.to_le_bytes());
        resign(&mut bad_cls_len);
        assert!(decode_archive(&bad_cls_len, &fp).is_err());

        // Section 3 does not match section 4 offset (bump sec4_rel by 1 while keeping payload valid? Shrink blob_len by 1).
        let blob_len_off = class_mod_idx_off + 2 + 2;
        let mut bad_sec3_end = encoded.clone();
        bad_sec3_end[blob_len_off..blob_len_off + 4].copy_from_slice(&3u32.to_le_bytes());
        resign(&mut bad_sec3_end);
        assert!(decode_archive(&bad_sec3_end, &fp).is_err());

        // Section 4 invalid lambda proxy bootstrap flag (`2`) and OOB lambda proxy entry.
        let mut p_off = sec4_abs + 4; // skip proxy_count
        for s in [
            "Test",
            "run",
            "()Ljava/lang/Runnable;",
            "()V",
            "Test.lambda$0:()V#6",
            "()V",
        ] {
            p_off += 4 + s.len();
        }
        p_off += 8; // caller_fingerprint
        let mut bad_proxy_flag = encoded.clone();
        bad_proxy_flag[p_off] = 2;
        resign(&mut bad_proxy_flag);
        assert!(decode_archive(&bad_proxy_flag, &fp).is_err());

        let mut bad_proxy_len = encoded;
        bad_proxy_len[p_off + 5..p_off + 9].copy_from_slice(&999u32.to_le_bytes());
        resign(&mut bad_proxy_len);
        assert!(decode_archive(&bad_proxy_len, &fp).is_err());
        Ok(())
    }
}
