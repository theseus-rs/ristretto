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

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string());
            tempfile::tempdir_in(base)
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[test]
    fn default_root_root_clear_and_cache_path() -> Result<()> {
        let default = JnlpCache::default_root();
        assert!(!default.as_os_str().is_empty());

        let tmp = create_tempdir()?;
        let root = tmp.path().join("cache-root");
        let cache = JnlpCache::new(root.clone(), false, false);
        assert_eq!(cache.root(), root.as_path());

        // Clearing nonexistent directory is Ok
        cache.clear()?;

        // Clearing existing directory removes it
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("dummy.bin"), b"abc")?;
        cache.clear()?;
        assert!(!root.exists());

        // cache_path_for with and without version, plus query/trailing-slash fallback
        let p1 = cache.cache_path_for("https://example.org/app/demo.jar", None);
        let p2 = cache.cache_path_for("https://example.org/app/demo.jar", Some("1.0"));
        assert_ne!(p1, p2);
        assert!(p1.to_string_lossy().ends_with("-demo.jar"));

        let p_query = cache.cache_path_for("https://example.org/app/demo.jar?v=1", None);
        assert!(p_query.to_string_lossy().ends_with("-resource.bin"));
        let p_slash = cache.cache_path_for("https://example.org/app/", None);
        assert!(p_slash.to_string_lossy().ends_with("-resource.bin"));
        Ok(())
    }

    #[test]
    fn resolve_url_variants() {
        assert_eq!(
            resolve_url(Some("https://a.org/"), "https://b.org/x.jar"),
            "https://b.org/x.jar"
        );
        assert_eq!(
            resolve_url(Some("https://a.org/"), "http://b.org/x.jar"),
            "http://b.org/x.jar"
        );
        assert_eq!(
            resolve_url(Some("https://a.org/"), "file:///tmp/x.jar"),
            "file:///tmp/x.jar"
        );
        assert_eq!(resolve_url(None, "x.jar"), "x.jar");
        assert_eq!(
            resolve_url(Some("https://a.org/app/"), "x.jar"),
            "https://a.org/app/x.jar"
        );
        assert_eq!(
            resolve_url(Some("https://a.org/app"), "x.jar"),
            "https://a.org/app/x.jar"
        );
    }

    #[tokio::test]
    async fn resolve_resource_local_cached_and_remote_errors() -> Result<()> {
        let tmp = create_tempdir()?;
        let base = tmp.path();
        let direct_file = base.join("direct.jar");
        std::fs::write(&direct_file, b"jar")?;
        let sub_dir = base.join("sub");
        std::fs::create_dir_all(&sub_dir)?;
        let sub_file = sub_dir.join("nested.jar");
        std::fs::write(&sub_file, b"nested")?;

        let cache_root = base.join("cache");
        let cache = JnlpCache::new(cache_root.clone(), false, false);

        // 1a. file:// URL (both existing and missing)
        let file_url = format!("file://{}", direct_file.display());
        let got = cache.resolve_resource(&file_url, None, None, None).await?;
        assert_eq!(got, direct_file);
        assert!(
            cache
                .resolve_resource("file:///nonexistent/missing.jar", None, None, None)
                .await
                .is_err()
        );

        // 1b. direct absolute path
        let got = cache
            .resolve_resource(&direct_file.to_string_lossy(), None, None, None)
            .await?;
        assert_eq!(got, direct_file);

        // 1c. base_dir + raw_href
        let got = cache
            .resolve_resource("direct.jar", None, Some("https://example.org/"), Some(base))
            .await?;
        assert_eq!(got, direct_file);

        // 1d. base_dir + resolved (relative codebase + relative href)
        let got = cache
            .resolve_resource("nested.jar", None, Some("sub"), Some(base))
            .await?;
        assert_eq!(got, sub_file);

        // 2. Existing cache entry
        let remote_url = "https://example.org/app/cached.jar";
        let cached_path = cache.cache_path_for(remote_url, Some("2.0"));
        std::fs::create_dir_all(&cache_root)?;
        std::fs::write(&cached_path, b"cached-bytes")?;
        let got = cache
            .resolve_resource(
                "cached.jar",
                Some("2.0"),
                Some("https://example.org/app/"),
                None,
            )
            .await?;
        assert_eq!(got, cached_path);

        // 3a. Remote fetch blocked in offline mode
        let offline_cache = JnlpCache::new(cache_root.clone(), true, true);
        let err = offline_cache
            .resolve_resource("missing.jar", None, Some("https://example.org/"), None)
            .await;
        assert!(matches!(err, Err(JavaWsError::RemoteFetchBlocked(_, _))));

        // 3b. Remote fetch blocked when allow_remote_fetch = false
        let err = cache
            .resolve_resource("missing.jar", None, Some("http://example.org/"), None)
            .await;
        assert!(matches!(err, Err(JavaWsError::RemoteFetchBlocked(_, _))));

        // 3c. Remote fetch with allow_remote_fetch = true (hits download_to_cache)
        let remote_cache = JnlpCache::new(cache_root, false, true);
        let err = remote_cache
            .resolve_resource("missing.jar", None, Some("https://example.invalid/"), None)
            .await;
        assert!(err.is_err());

        // 4. Non-HTTP missing local file -> ResourceUnavailable
        let err = cache
            .resolve_resource("does-not-exist.jar", None, None, Some(base))
            .await;
        assert!(matches!(err, Err(JavaWsError::ResourceUnavailable(_, _))));
        Ok(())
    }

    #[test]
    #[expect(clippy::unwrap_in_result)]
    fn extract_nativelib_extracts_files_and_skips_meta_inf_and_dirs() -> Result<()> {
        let tmp = create_tempdir()?;
        let cache = JnlpCache::new(tmp.path().join("cache"), true, false);

        // Missing jar -> Io error
        let missing = cache.extract_nativelib(&tmp.path().join("missing.jar"));
        assert!(matches!(missing, Err(JavaWsError::Io(_))));

        // Non-zip file -> ResourceUnavailable
        let bad_jar = tmp.path().join("bad.jar");
        std::fs::write(&bad_jar, b"not a zip")?;
        let bad = cache.extract_nativelib(&bad_jar);
        assert!(matches!(bad, Err(JavaWsError::ResourceUnavailable(_, _))));

        // Valid nativelib jar with directory, META-INF, path-traversal entry, and nested native lib
        let good_jar = tmp.path().join("native.jar");
        {
            let f = std::fs::File::create(&good_jar)?;
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.add_directory("lib/", opts).expect("add lib dir");
            zw.start_file("META-INF/MANIFEST.MF", opts)
                .expect("start manifest");
            zw.write_all(b"Manifest-Version: 1.0\r\n")?;
            zw.start_file("../escape.so", opts).expect("start escape");
            zw.write_all(b"ignored")?;
            zw.start_file("lib/libdemo.so", opts)
                .expect("start libdemo");
            zw.write_all(b"ELF-stub")?;
            zw.finish().expect("finish zip");
        }

        let dir = cache.extract_nativelib(&good_jar)?;
        assert!(dir.join("lib/libdemo.so").exists());
        assert!(!dir.join("META-INF/MANIFEST.MF").exists());
        Ok(())
    }
}
