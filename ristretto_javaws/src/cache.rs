//! Local disk cache, offline resolution, and optional remote resource downloader for JNLP.

use crate::error::{JavaWsError, Result};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Manages locally cached JNLP descriptors, JAR archives, icons, and extracted native libraries.
#[derive(Clone, Debug)]
pub struct JnlpCache {
    root: PathBuf,
    offline: bool,
    allow_remote_fetch: bool,
}

impl JnlpCache {
    /// Creates a cache rooted at `root`.
    #[must_use]
    pub fn new(root: PathBuf, offline: bool, allow_remote_fetch: bool) -> Self {
        Self {
            root,
            offline,
            allow_remote_fetch,
        }
    }

    /// Returns the default cache directory (`~/.ristretto/javaws/cache`, or `/tmp/ristretto-javaws-cache`).
    #[must_use]
    pub fn default_root() -> PathBuf {
        #[cfg(not(target_family = "wasm"))]
        if let Some(home) = dirs::home_dir() {
            return home.join(".ristretto").join("javaws").join("cache");
        }
        PathBuf::from("/tmp/ristretto-javaws-cache")
    }

    /// Returns the cache root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Deletes all cached files under [`Self::root`] (`javaws -Xclearcache`).
    ///
    /// # Errors
    /// Returns an I/O error if clearing the directory fails.
    pub fn clear(&self) -> Result<()> {
        if self.root.exists() {
            std::fs::remove_dir_all(&self.root)?;
        }
        Ok(())
    }

    /// Computes a deterministic cache path for a resource URL + optional JNLP version string.
    #[must_use]
    pub fn cache_path_for(&self, url: &str, version: Option<&str>) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(url.as_bytes());
        if let Some(v) = version {
            hasher.update(b"@");
            hasher.update(v.as_bytes());
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(16);
        for b in digest.iter().take(8) {
            let _ = write!(hex, "{b:02x}");
        }
        let file_name = url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty() && !s.contains('?'))
            .unwrap_or("resource.bin");
        self.root.join(format!("{hex}-{file_name}"))
    }

    /// Resolves a JNLP resource `href` relative to `codebase` and optional local `base_dir`,
    /// returning a local filesystem path (copying/caching remote fetches if permitted).
    ///
    /// # Errors
    /// Returns [`JavaWsError::RemoteFetchBlocked`] or [`JavaWsError::ResourceUnavailable`] if the
    /// resource cannot be obtained.
    pub async fn resolve_resource(
        &self,
        href: &str,
        version: Option<&str>,
        codebase: Option<&str>,
        base_dir: Option<&Path>,
    ) -> Result<PathBuf> {
        let resolved_url = resolve_url(codebase, href);

        // 1. Local file path or file:// URL
        if let Some(local) = try_local_path(&resolved_url, href, base_dir)
            && local.exists()
        {
            return Ok(local);
        }

        // 2. Check existing cache entry
        let cached = self.cache_path_for(&resolved_url, version);
        if cached.exists() {
            return Ok(cached);
        }

        // 3. Remote HTTP(S) fetch if online and permitted
        if resolved_url.starts_with("http://") || resolved_url.starts_with("https://") {
            if self.offline {
                return Err(JavaWsError::RemoteFetchBlocked(
                    resolved_url,
                    "javaws is running in -offline mode and resource is not cached".to_string(),
                ));
            }
            if !self.allow_remote_fetch {
                return Err(JavaWsError::RemoteFetchBlocked(
                    resolved_url,
                    "remote URL fetching is disabled (local-only mode)".to_string(),
                ));
            }
            return Self::download_to_cache(&resolved_url, &cached).await;
        }

        Err(JavaWsError::ResourceUnavailable(
            resolved_url,
            "file not found locally and not in cache".to_string(),
        ))
    }

    #[cfg(all(not(target_family = "wasm"), feature = "remote-fetch"))]
    async fn download_to_cache(url: &str, dest: &Path) -> Result<PathBuf> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let resp = reqwest::get(url)
            .await
            .map_err(|e| JavaWsError::ResourceUnavailable(url.to_string(), e.to_string()))?;
        if !resp.status().is_success() {
            return Err(JavaWsError::ResourceUnavailable(
                url.to_string(),
                format!("HTTP {}", resp.status()),
            ));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| JavaWsError::ResourceUnavailable(url.to_string(), e.to_string()))?;
        std::fs::write(dest, &bytes)?;
        Ok(dest.to_path_buf())
    }

    #[cfg(not(all(not(target_family = "wasm"), feature = "remote-fetch")))]
    fn download_to_cache(url: &str, _dest: &Path) -> std::future::Ready<Result<PathBuf>> {
        std::future::ready(Err(JavaWsError::RemoteFetchBlocked(
            url.to_string(),
            "remote-fetch feature is not enabled in this build".to_string(),
        )))
    }

    /// Extracts native libraries from a `<nativelib>` JAR into a cached extraction directory.
    ///
    /// # Errors
    /// Returns an I/O error if the JAR cannot be opened or extracted.
    pub fn extract_nativelib(&self, jar_path: &Path) -> Result<PathBuf> {
        let dir = self.root.join("nativelibs");
        std::fs::create_dir_all(&dir)?;
        let file = std::fs::File::open(jar_path)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| {
            JavaWsError::ResourceUnavailable(jar_path.display().to_string(), e.to_string())
        })?;
        for idx in 0..archive.len() {
            let mut entry = archive.by_index(idx).map_err(|e| {
                JavaWsError::ResourceUnavailable(jar_path.display().to_string(), e.to_string())
            })?;
            let Some(enclosed) = entry.enclosed_name() else {
                continue;
            };
            if entry.is_dir() || enclosed.starts_with("META-INF") {
                continue;
            }
            let out_path = dir.join(enclosed);
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out)?;
        }
        Ok(dir)
    }
}

/// Resolves `href` against an optional `codebase`.
#[must_use]
pub fn resolve_url(codebase: Option<&str>, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("file:") {
        return href.to_string();
    }
    let Some(cb) = codebase else {
        return href.to_string();
    };
    if cb.ends_with('/') {
        format!("{cb}{href}")
    } else {
        format!("{cb}/{href}")
    }
}

fn try_local_path(resolved: &str, raw_href: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = resolved.strip_prefix("file://") {
        let p = PathBuf::from(rest);
        if p.exists() {
            return Some(p);
        }
    }
    let direct = PathBuf::from(resolved);
    if direct.exists() {
        return Some(direct);
    }
    if let Some(base) = base_dir {
        let rel = base.join(raw_href);
        if rel.exists() {
            return Some(rel);
        }
        let rel2 = base.join(resolved);
        if rel2.exists() {
            return Some(rel2);
        }
    }
    None
}
