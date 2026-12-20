//! Deterministic `OpenJDK` reference output caching and duration-balanced LPT sharding
//! for the conformance harness.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::{info, warn};

/// Schema tag mixed into every fixture hash so cache format changes invalidate automatically.
const REF_CACHE_SCHEMA_VERSION: &str = "rcache-v1";

/// Substrings in Java fixture sources that indicate wall-clock, random, network, process,
/// filesystem-temp, or host-environment dependence and therefore opt a case out of reference
/// caching automatically.
const NONDETERMINISTIC_PATTERNS: &[&str] = &[
    "System.currentTimeMillis",
    "System.nanoTime",
    "Instant.now",
    "LocalDate.now",
    "LocalTime.now",
    "LocalDateTime.now",
    "ZonedDateTime.now",
    "OffsetDateTime.now",
    "Clock.system",
    "new Date()",
    "Calendar.getInstance",
    "java.util.Random",
    "Math.random",
    "ThreadLocalRandom",
    "SecureRandom",
    "UUID.randomUUID",
    "ServerSocket",
    "SocketChannel",
    "ServerSocketChannel",
    "DatagramSocket",
    "DatagramChannel",
    "MulticastSocket",
    "SctpChannel",
    "SctpServerChannel",
    "SctpMultiChannel",
    "new Socket(",
    "HttpClient",
    "HttpURLConnection",
    "InetAddress",
    "NetworkInterface",
    "ProcessHandle",
    "ProcessBuilder",
    "Runtime.getRuntime().exec",
    "System.getenv",
    "ManagementFactory",
    "availableProcessors",
    "\"user.dir\"",
    "\"user.home\"",
    "\"user.name\"",
    "\"java.io.tmpdir\"",
    "createTempFile",
    "createTempDirectory",
    "Preferences.userRoot",
    "Preferences.systemRoot",
    "TimeZone.getDefault",
    "Locale.getDefault",
    "Charset.defaultCharset",
    "System.identityHashCode",
];

/// Serializable cached reference run matching `conformance::ReferenceRun`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedReferenceRun {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// On-disk JSON container for reference cache snapshots and per-shard update deltas.
#[derive(Debug, Default, Serialize, Deserialize)]
struct RefCacheFile {
    version: u32,
    entries: BTreeMap<String, Vec<CachedReferenceRun>>,
}

/// In-memory + disk-backed cache of deterministic `OpenJDK` reference outputs.
#[derive(Debug)]
pub struct ReferenceCache {
    cache_dir: Option<PathBuf>,
    updates_path: Option<PathBuf>,
    refresh: bool,
    entries: HashMap<String, Vec<CachedReferenceRun>>,
    updates: Mutex<BTreeMap<String, Vec<CachedReferenceRun>>>,
    hits: AtomicUsize,
    misses: AtomicUsize,
    bypassed: AtomicUsize,
}

impl ReferenceCache {
    /// Creates a new reference cache loaded from `cache_dir` (if enabled and not refreshing).
    #[must_use]
    pub fn load(cache_dir: Option<PathBuf>, updates_path: Option<PathBuf>, refresh: bool) -> Self {
        let mut entries = HashMap::new();
        if !refresh && let Some(dir) = &cache_dir {
            load_cache_dir(dir, &mut entries);
            if !entries.is_empty() {
                info!(
                    "Loaded {} cached OpenJDK reference entries from {}",
                    entries.len(),
                    dir.display()
                );
            }
        }
        Self {
            cache_dir,
            updates_path,
            refresh,
            entries,
            updates: Mutex::new(BTreeMap::new()),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
            bypassed: AtomicUsize::new(0),
        }
    }

    /// Returns `true` when caching is enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.cache_dir.is_some() || self.updates_path.is_some()
    }

    /// Looks up a cached reference output by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Vec<CachedReferenceRun>> {
        if !self.is_enabled() || self.refresh {
            return None;
        }
        if let Some(runs) = self.entries.get(key) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Some(runs.clone());
        }
        None
    }

    /// Records a cache miss (and persists the newly computed reference runs for later flush).
    pub fn insert(&self, key: String, runs: Vec<CachedReferenceRun>) {
        self.misses.fetch_add(1, Ordering::Relaxed);
        if !self.is_enabled() {
            return;
        }
        if let Ok(mut guard) = self.updates.lock() {
            guard.insert(key, runs);
        }
    }

    /// Records a case that opted out of caching (non-deterministic, isolated, headful, etc.).
    pub fn record_bypass(&self) {
        self.bypassed.fetch_add(1, Ordering::Relaxed);
    }

    /// Writes newly computed reference entries to disk and logs hit/miss telemetry.
    pub fn flush(&self) {
        let hits = self.hits.load(Ordering::Relaxed);
        let misses = self.misses.load(Ordering::Relaxed);
        let bypassed = self.bypassed.load(Ordering::Relaxed);
        if self.is_enabled() {
            info!("OpenJDK reference cache: {hits} hits, {misses} misses, {bypassed} bypassed");
        }
        let updates = self
            .updates
            .lock()
            .map_or_default(|mut g| std::mem::take(&mut *g));
        if updates.is_empty() {
            return;
        }
        if let Some(updates_path) = &self.updates_path {
            let payload = RefCacheFile {
                version: 1,
                entries: updates,
            };
            if let Err(error) = write_json_atomic(updates_path, &payload) {
                warn!(
                    "Failed to write reference cache updates to {}: {error}",
                    updates_path.display()
                );
            }
            return;
        }
        if let Some(dir) = &self.cache_dir {
            let file_path = dir.join(format!(
                "{}-{}.json",
                std::env::consts::OS,
                std::env::consts::ARCH
            ));
            let mut merged: BTreeMap<String, Vec<CachedReferenceRun>> = if self.refresh {
                BTreeMap::new()
            } else {
                self.entries
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            };
            merged.extend(updates);
            let payload = RefCacheFile {
                version: 1,
                entries: merged,
            };
            if let Err(error) = write_json_atomic(&file_path, &payload) {
                warn!(
                    "Failed to persist reference cache to {}: {error}",
                    file_path.display()
                );
            }
        }
    }
}

fn load_cache_dir(dir: &Path, out: &mut HashMap<String, Vec<CachedReferenceRun>>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    for path in paths {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if let Ok(file) = serde_json::from_slice::<RefCacheFile>(&bytes)
            && file.version == 1
        {
            out.extend(file.entries);
        }
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, json)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Reads the exact JDK build version string (`version.txt` or `release`) for cache keying.
#[must_use]
pub fn read_jdk_identity(java_home: &Path, fallback: &str) -> String {
    let version_file = java_home.join("version.txt");
    if let Ok(text) = fs::read_to_string(version_file) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let release_file = java_home.join("release");
    if let Ok(text) = fs::read_to_string(release_file)
        && let Some(line) = text.lines().find(|l| l.starts_with("JAVA_VERSION="))
        && let Some(val) = line.split('=').next_back()
    {
        let cleaned = val.trim().trim_matches('"');
        if !cleaned.is_empty() {
            return cleaned.to_owned();
        }
    }
    fallback.to_owned()
}

/// Returns `true` if all `.java` sources under `source_dir` avoid non-deterministic APIs
/// (wall-clock, random, network, process, temp dirs, env/host properties).
#[must_use]
pub fn is_source_dir_deterministic(source_dir: &Path) -> bool {
    for entry in walkdir::WalkDir::new(source_dir) {
        let Ok(entry) = entry else {
            return false;
        };
        if entry.file_type().is_dir() {
            continue;
        }
        if entry.path().extension().is_some_and(|ext| ext == "java") {
            let Ok(text) = fs::read_to_string(entry.path()) else {
                return false;
            };
            if NONDETERMINISTIC_PATTERNS
                .iter()
                .any(|pattern| text.contains(pattern))
            {
                return false;
            }
        }
    }
    true
}

/// Returns `true` if any captured reference output embeds a runner-specific path that would not
/// match across different machines/checkouts.
#[must_use]
pub fn output_contains_machine_path(runs: &[CachedReferenceRun], paths: &[&Path]) -> bool {
    let mut needles = Vec::with_capacity(paths.len() * 2);
    for p in paths {
        let s = p.to_string_lossy();
        if !s.is_empty() {
            let owned = s.into_owned();
            let slash = owned.replace('\\', "/");
            if slash != owned {
                needles.push(slash);
            }
            needles.push(owned);
        }
    }
    for run in runs {
        for needle in &needles {
            if run.stdout.contains(needle.as_str()) || run.stderr.contains(needle.as_str()) {
                return true;
            }
        }
    }
    false
}

/// Computes a deterministic SHA-256 hex digest of all files in `dir` (ignoring `.class` and
/// `.compiled` build outputs).
#[must_use]
pub fn hash_directory(dir: &Path) -> String {
    let mut hasher = Sha256::new();
    if !dir.is_dir() {
        return hex_digest(hasher.finalize());
    }
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| !e.file_type().is_dir())
        .map(walkdir::DirEntry::into_path)
        .filter(|p| {
            p.extension().is_none_or(|ext| ext != "class")
                && p.file_name().is_none_or(|name| name != ".compiled")
        })
        .collect();
    files.sort();
    for path in files {
        if let Ok(rel) = path.strip_prefix(dir) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            hasher.update(rel_str.as_bytes());
            hasher.update(b"\0");
        }
        if let Ok(bytes) = fs::read(&path) {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
    }
    hex_digest(hasher.finalize())
}

/// Inputs that uniquely determine the expected `OpenJDK` reference output for a case.
pub struct FixtureHashInput<'a> {
    pub id: &'a str,
    pub suite: &'a str,
    pub java_version: &'a str,
    pub java_release: Option<&'a str>,
    pub oracle: &'a str,
    pub main_module: Option<&'a str>,
    pub javac_args: &'a [String],
    pub jvm_args: &'a [String],
    pub system_properties: &'a [(String, String)],
    pub argument_sets: &'a [Vec<String>],
    pub stdin: Option<&'a str>,
    pub source_dir: &'a Path,
    pub global_support_hash: &'a str,
    pub suite_support_hash: &'a str,
}

/// Computes the deterministic cache key `(case_id, jdk_identity, os, arch, fixture_hash)`.
#[must_use]
pub fn compute_reference_cache_key(jdk_identity: &str, input: &FixtureHashInput<'_>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(REF_CACHE_SCHEMA_VERSION.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.id.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.suite.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.java_version.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.java_release.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(input.oracle.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.main_module.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    for arg in input.javac_args {
        hasher.update(arg.as_bytes());
        hasher.update(b"\x1f");
    }
    hasher.update(b"\0");
    for arg in input.jvm_args {
        hasher.update(arg.as_bytes());
        hasher.update(b"\x1f");
    }
    hasher.update(b"\0");
    for (k, v) in input.system_properties {
        hasher.update(k.as_bytes());
        hasher.update(b"=");
        hasher.update(v.as_bytes());
        hasher.update(b"\x1f");
    }
    hasher.update(b"\0");
    for set in input.argument_sets {
        for arg in set {
            hasher.update(arg.as_bytes());
            hasher.update(b"\x1e");
        }
        hasher.update(b"\x1f");
    }
    hasher.update(b"\0");
    hasher.update(input.stdin.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(input.global_support_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.suite_support_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(hash_directory(input.source_dir).as_bytes());
    let fixture_hash = hex_digest(hasher.finalize());
    format!(
        "{}|{}|{}|{}|{}",
        input.id,
        jdk_identity,
        std::env::consts::OS,
        std::env::consts::ARCH,
        fixture_hash
    )
}

fn hex_digest(bytes: impl AsRef<[u8]>) -> String {
    let slice = bytes.as_ref();
    let mut out = String::with_capacity(slice.len() * 2);
    for &b in slice {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Minimal view of a previous `results-*.json` file used for duration-weighted sharding.
#[derive(Deserialize)]
struct TimingReport {
    records: Vec<TimingRecord>,
}

#[derive(Deserialize)]
struct TimingRecord {
    id: String,
    java: String,
    duration_ms: u64,
}

/// Loads per-`(id, java)` duration weights (in milliseconds) from either a compact
/// `timings.json` map (`{"ID@java25": 420}`), a single `results-*.json` report, or a directory
/// of `results-*.json` reports.
#[must_use]
pub fn load_timing_weights(path: &Path) -> HashMap<(String, String), u64> {
    let mut weights: HashMap<(String, String), u64> = HashMap::new();
    if path.is_dir() {
        if let Ok(read_dir) = fs::read_dir(path) {
            let mut files: Vec<PathBuf> = read_dir
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "json"))
                .collect();
            files.sort();
            for file in files {
                ingest_timing_file(&file, &mut weights);
            }
        }
    } else if path.is_file() {
        ingest_timing_file(path, &mut weights);
    }
    weights
}

fn ingest_timing_file(path: &Path, weights: &mut HashMap<(String, String), u64>) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    if let Ok(report) = serde_json::from_slice::<TimingReport>(&bytes) {
        for rec in report.records {
            let entry = weights.entry((rec.id, rec.java)).or_insert(0);
            *entry = entry.saturating_add(rec.duration_ms.max(1));
        }
        return;
    }
    if let Ok(map) = serde_json::from_slice::<HashMap<String, u64>>(&bytes) {
        for (key, ms) in map {
            if let Some((id, java)) = key.rsplit_once("@java") {
                weights.insert((id.to_owned(), java.to_owned()), ms.max(1));
            }
        }
    }
}

/// Partitions `weights.len()` items across `shard_total` shards using deterministic Longest
/// Processing Time first (LPT) greedy bin packing and returns the item indices assigned to
/// 1-based `shard_idx`, ordered heaviest-first to avoid parallel tail stragglers.
#[must_use]
pub fn select_lpt_shard(weights: &[u64], shard_idx: usize, shard_total: usize) -> Vec<usize> {
    if shard_total <= 1 {
        return (0..weights.len()).collect();
    }
    let mut order: Vec<(usize, u64)> = weights
        .iter()
        .copied()
        .enumerate()
        .map(|(idx, w)| (idx, w.max(1)))
        .collect();
    // Deterministic sort: heaviest items first, breaking ties by original index.
    order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut bin_loads = vec![0u64; shard_total];
    let target_bin = shard_idx.saturating_sub(1);
    let mut selected = Vec::new();
    for (idx, weight) in order {
        let mut best_bin = 0usize;
        let mut best_load = u64::MAX;
        for (bin, &load) in bin_loads.iter().enumerate() {
            if load < best_load {
                best_load = load;
                best_bin = bin;
            }
        }
        if let Some(slot) = bin_loads.get_mut(best_bin) {
            *slot = slot.saturating_add(weight);
        }
        if best_bin == target_bin {
            selected.push(idx);
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn lpt_sharding_is_disjoint_complete_and_balanced() {
        let weights = vec![
            12_000, 9_500, 8_000, 5_000, 4_200, 3_100, 2_500, 1_800, 1_200, 900, 750, 600, 500,
            400, 350, 300, 250, 200, 150, 100,
        ];
        let shards = 5;
        let mut seen = BTreeSet::new();
        let mut loads = Vec::new();
        for s in 1..=shards {
            let picked = select_lpt_shard(&weights, s, shards);
            let mut load = 0u64;
            for idx in picked {
                assert!(seen.insert(idx), "duplicate index {idx} across shards");
                load += weights.get(idx).copied().unwrap_or(0);
            }
            loads.push(load);
        }
        assert_eq!(seen.len(), weights.len());
        let min_load = loads.iter().copied().min().unwrap_or(0);
        let max_load = loads.iter().copied().max().unwrap_or(0);
        // LPT balances well even when one item dominates.
        assert!(
            max_load <= min_load + 3_000,
            "unexpected shard skew: loads={loads:?}"
        );
    }

    #[test]
    fn reference_cache_roundtrip_and_refresh() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("ref-cache");
        let cache = ReferenceCache::load(Some(cache_dir.clone()), None, false);
        assert!(cache.get("k1").is_none());
        let runs = vec![CachedReferenceRun {
            exit_code: Some(0),
            stdout: "ok\n".to_owned(),
            stderr: String::new(),
        }];
        cache.insert("k1".to_owned(), runs.clone());
        cache.flush();

        let reloaded = ReferenceCache::load(Some(cache_dir.clone()), None, false);
        assert_eq!(reloaded.get("k1"), Some(runs));

        let refreshing = ReferenceCache::load(Some(cache_dir), None, true);
        assert!(refreshing.get("k1").is_none());
    }

    #[test]
    fn nondeterministic_source_detection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pure = dir.path().join("pure");
        fs::create_dir_all(&pure).expect("mkdir");
        fs::write(
            pure.join("Test.java"),
            "public class Test { public static void main(String[] a) { System.out.println(2+2); } }",
        )
        .expect("write");
        assert!(is_source_dir_deterministic(&pure));

        let timed = dir.path().join("timed");
        fs::create_dir_all(&timed).expect("mkdir");
        fs::write(
            timed.join("Test.java"),
            "public class Test { public static void main(String[] a) { System.out.println(System.currentTimeMillis()); } }",
        )
        .expect("write");
        assert!(!is_source_dir_deterministic(&timed));
    }

    #[test]
    fn timing_weights_loads_map_and_report() {
        let dir = tempfile::tempdir().expect("tempdir");
        let map_path = dir.path().join("timings.json");
        fs::write(&map_path, r#"{"JVMS.1@java25": 750}"#).expect("write");
        let w = load_timing_weights(&map_path);
        assert_eq!(w.get(&("JVMS.1".to_owned(), "25".to_owned())), Some(&750));

        let report_path = dir.path().join("results.json");
        fs::write(
            &report_path,
            r#"{"records":[{"id":"JVMS.2","java":"11","duration_ms":300},{"id":"JVMS.2","java":"11","duration_ms":450}]}"#,
        )
        .expect("write");
        let w2 = load_timing_weights(&report_path);
        assert_eq!(w2.get(&("JVMS.2".to_owned(), "11".to_owned())), Some(&750));
    }
}
