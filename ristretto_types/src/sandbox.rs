//! VM-enforced sandbox policy for Applets and JNLP applications across all JDK versions
//! (including JDK 24/25 where `java.lang.SecurityManager` was permanently disabled by JEP 486).

use crate::{JavaError, Result};
use ristretto_gc::sync::RwLock;
use std::path::{Path, PathBuf};

/// Security execution mode for a Ristretto VM instance.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum SandboxMode {
    /// Standard unrestricted JVM execution (default for CLI `java` and embedded VMs).
    #[default]
    Unrestricted,
    /// Sandboxed execution for untrusted Applets and JNLP applications without
    /// `<all-permissions/>`.
    Sandboxed,
    /// Trusted execution for signed Applets / JNLP applications with verified
    /// `<all-permissions/>` or explicit user approval.
    Trusted,
}

/// Safe system properties readable by sandboxed Applets and JNLP applications per the Java
/// Applet & JNLP security specifications.
const SANDBOX_READABLE_PROPERTIES: &[&str] = &[
    "java.version",
    "java.vendor",
    "java.vendor.url",
    "java.class.version",
    "os.name",
    "os.version",
    "os.arch",
    "file.separator",
    "path.separator",
    "line.separator",
    "java.specification.version",
    "java.specification.vendor",
    "java.specification.name",
    "java.vm.specification.version",
    "java.vm.specification.vendor",
    "java.vm.specification.name",
    "java.vm.version",
    "java.vm.vendor",
    "java.vm.name",
    "java.awt.headless",
    "awt.toolkit",
    "swing.defaultlaf",
    "file.encoding",
    "user.language",
    "user.country",
    "user.timezone",
];

/// VM-level sandbox policy enforced directly at the intrinsic boundary.
///
/// Unlike `java.lang.SecurityManager` (removed in JDK 24/25 by JEP 486), this policy enforces
/// filesystem, network, process-execution, native-library, clipboard, `Robot`, property, and
/// `System.exit` restrictions uniformly on JDK 8, 11, 17, 21, and 25.
#[derive(Debug)]
#[expect(clippy::struct_excessive_bools)]
pub struct SandboxPolicy {
    mode: SandboxMode,
    codebase_host: Option<String>,
    codebase_port: Option<u16>,
    allowed_read_paths: RwLock<Vec<PathBuf>>,
    allowed_write_paths: RwLock<Vec<PathBuf>>,
    allow_exit: bool,
    allow_exec: bool,
    allow_native_load: bool,
    allow_clipboard: bool,
    allow_robot: bool,
    allow_print: bool,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self::unrestricted()
    }
}

impl SandboxPolicy {
    /// Creates an unrestricted policy (all operations permitted).
    #[must_use]
    pub fn unrestricted() -> Self {
        Self {
            mode: SandboxMode::Unrestricted,
            codebase_host: None,
            codebase_port: None,
            allowed_read_paths: RwLock::new(Vec::new()),
            allowed_write_paths: RwLock::new(Vec::new()),
            allow_exit: true,
            allow_exec: true,
            allow_native_load: true,
            allow_clipboard: true,
            allow_robot: true,
            allow_print: true,
        }
    }

    /// Creates a strict sandbox policy suitable for untrusted Applets and JNLP applications.
    #[must_use]
    pub fn sandboxed(codebase_host: Option<String>, codebase_port: Option<u16>) -> Self {
        Self {
            mode: SandboxMode::Sandboxed,
            codebase_host,
            codebase_port,
            allowed_read_paths: RwLock::new(Vec::new()),
            allowed_write_paths: RwLock::new(Vec::new()),
            allow_exit: false,
            allow_exec: false,
            allow_native_load: false,
            allow_clipboard: false,
            allow_robot: false,
            allow_print: true,
        }
    }

    /// Creates a trusted policy for verified signed Applets / JNLP `<all-permissions/>` apps.
    #[must_use]
    pub fn trusted(allow_exit: bool) -> Self {
        Self {
            mode: SandboxMode::Trusted,
            codebase_host: None,
            codebase_port: None,
            allowed_read_paths: RwLock::new(Vec::new()),
            allowed_write_paths: RwLock::new(Vec::new()),
            allow_exit,
            allow_exec: true,
            allow_native_load: true,
            allow_clipboard: true,
            allow_robot: true,
            allow_print: true,
        }
    }

    /// Returns the active [`SandboxMode`].
    #[must_use]
    pub const fn mode(&self) -> SandboxMode {
        self.mode
    }

    /// Returns `true` when strict sandbox restrictions are active.
    #[must_use]
    pub const fn is_sandboxed(&self) -> bool {
        matches!(self.mode, SandboxMode::Sandboxed)
    }

    /// Grants read access to a specific file or directory (e.g., JDK home, cache, or user-picked
    /// file via `FileOpenService`).
    pub fn allow_read_path(&self, path: impl Into<PathBuf>) {
        let path = path.into();
        let mut allowed = self.allowed_read_paths.write();
        #[cfg(not(target_family = "wasm"))]
        if let Ok(canonical) = std::fs::canonicalize(&path)
            && canonical != path
        {
            allowed.push(canonical);
        }
        allowed.push(path);
    }

    /// Grants read access to the host platform's standard system font directories so sandboxed
    /// AWT/Swing applets and JNLP applications can load system fonts.
    pub fn allow_system_font_paths(&self) {
        #[cfg(target_os = "macos")]
        {
            self.allow_read_path("/System/Library/Fonts");
            self.allow_read_path("/Library/Fonts");
            self.allow_read_path("/System/Library/AssetsV2");
            if let Some(home) = std::env::var_os("HOME") {
                self.allow_read_path(PathBuf::from(home).join("Library").join("Fonts"));
            }
        }
        #[cfg(any(
            all(target_family = "unix", not(target_os = "macos")),
            target_family = "wasm"
        ))]
        {
            self.allow_read_path("/usr/share/fonts");
            self.allow_read_path("/usr/local/share/fonts");
            #[cfg(not(target_family = "wasm"))]
            if let Some(home) = std::env::var_os("HOME") {
                let home = PathBuf::from(home);
                self.allow_read_path(home.join(".local").join("share").join("fonts"));
                self.allow_read_path(home.join(".fonts"));
            }
        }
        #[cfg(target_os = "windows")]
        {
            self.allow_read_path(r"C:\Windows\Fonts");
            if let Some(root) =
                std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR"))
            {
                self.allow_read_path(PathBuf::from(root).join("Fonts"));
            }
            if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
                self.allow_read_path(
                    PathBuf::from(local_app_data)
                        .join("Microsoft")
                        .join("Windows")
                        .join("Fonts"),
                );
            }
        }
    }

    /// Grants read and write access to a specific file or directory (e.g., user-picked file via
    /// `FileSaveService` or app-scoped `PersistenceService` directory).
    pub fn allow_write_path(&self, path: impl Into<PathBuf>) {
        let path = path.into();
        #[cfg(not(target_family = "wasm"))]
        let canonical = std::fs::canonicalize(&path).ok().filter(|c| c != &path);
        {
            let mut read_allowed = self.allowed_read_paths.write();
            #[cfg(not(target_family = "wasm"))]
            if let Some(canon) = &canonical {
                read_allowed.push(canon.clone());
            }
            read_allowed.push(path.clone());
        }
        {
            let mut write_allowed = self.allowed_write_paths.write();
            #[cfg(not(target_family = "wasm"))]
            if let Some(canon) = canonical {
                write_allowed.push(canon);
            }
            write_allowed.push(path);
        }
    }

    /// Checks whether reading `path` is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_file_read(&self, path: &Path) -> Result<()> {
        if !self.is_sandboxed() {
            return Ok(());
        }
        let normalized = normalize_path(path);
        if normalized == Path::new("/dev/urandom") || normalized == Path::new("/dev/random") {
            return Ok(());
        }
        if path_is_allowed(path, &self.allowed_read_paths.read()) {
            return Ok(());
        }
        Err(JavaError::SecurityException(format!(
            "Sandbox denied file read access: {}",
            path.display()
        ))
        .into())
    }

    /// Checks whether writing to `path` is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_file_write(&self, path: &Path) -> Result<()> {
        if !self.is_sandboxed() {
            return Ok(());
        }
        if path_is_allowed(path, &self.allowed_write_paths.read()) {
            return Ok(());
        }
        Err(JavaError::SecurityException(format!(
            "Sandbox denied file write access: {}",
            path.display()
        ))
        .into())
    }

    /// Checks whether deleting `path` is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_file_delete(&self, path: &Path) -> Result<()> {
        if !self.is_sandboxed() {
            return Ok(());
        }
        if path_is_allowed(path, &self.allowed_write_paths.read()) {
            return Ok(());
        }
        Err(JavaError::SecurityException(format!(
            "Sandbox denied file delete access: {}",
            path.display()
        ))
        .into())
    }

    /// Checks whether connecting to `(host, port)` is permitted (only codebase origin in sandbox).
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_network_connect(&self, host: &str, port: u16) -> Result<()> {
        if !self.is_sandboxed() {
            return Ok(());
        }
        if let Some(allowed_host) = &self.codebase_host {
            let host_matches = host.eq_ignore_ascii_case(allowed_host);
            let port_matches = self.codebase_port.is_none_or(|p| p == port);
            if host_matches && port_matches {
                return Ok(());
            }
        }
        Err(JavaError::SecurityException(format!(
            "Sandbox denied network connection to {host}:{port}"
        ))
        .into())
    }

    /// Checks whether binding/listening on a local network port is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_network_listen(&self, port: u16) -> Result<()> {
        if !self.is_sandboxed() {
            return Ok(());
        }
        Err(JavaError::SecurityException(format!("Sandbox denied listening on port {port}")).into())
    }

    /// Checks whether spawning an external OS subprocess is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_exec(&self, command: &str) -> Result<()> {
        if self.allow_exec {
            return Ok(());
        }
        Err(
            JavaError::SecurityException(format!("Sandbox denied subprocess execution: {command}"))
                .into(),
        )
    }

    /// Checks whether loading a native JNI library is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_native_library(&self, library: &str) -> Result<()> {
        if self.allow_native_load {
            return Ok(());
        }
        Err(JavaError::SecurityException(format!(
            "Sandbox denied loading native library: {library}"
        ))
        .into())
    }

    /// Checks whether calling `System.exit` / `Runtime.halt` is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_exit(&self, status: i32) -> Result<()> {
        if self.allow_exit {
            return Ok(());
        }
        Err(JavaError::SecurityException(format!("Sandbox denied System.exit({status})")).into())
    }

    /// Checks whether reading a system property is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_property_read(&self, key: &str) -> Result<()> {
        if !self.is_sandboxed() {
            return Ok(());
        }
        if SANDBOX_READABLE_PROPERTIES.contains(&key)
            || key.starts_with("jnlp.")
            || key.starts_with("javaws.")
        {
            return Ok(());
        }
        Err(
            JavaError::SecurityException(format!("Sandbox denied reading system property '{key}'"))
                .into(),
        )
    }

    /// Checks whether mutating a system property is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_property_write(&self, key: &str) -> Result<()> {
        if !self.is_sandboxed() {
            return Ok(());
        }
        if key.starts_with("jnlp.") {
            return Ok(());
        }
        Err(
            JavaError::SecurityException(format!("Sandbox denied writing system property '{key}'"))
                .into(),
        )
    }

    /// Checks whether raw AWT `Robot` input/capture is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_robot(&self) -> Result<()> {
        if self.allow_robot {
            return Ok(());
        }
        Err(JavaError::SecurityException("Sandbox denied java.awt.Robot access".to_string()).into())
    }

    /// Checks whether direct AWT system clipboard access is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_clipboard(&self) -> Result<()> {
        if self.allow_clipboard {
            return Ok(());
        }
        Err(JavaError::SecurityException(
            "Sandbox denied direct system clipboard access".to_string(),
        )
        .into())
    }

    /// Checks whether printing is permitted.
    ///
    /// # Errors
    /// Returns [`JavaError::SecurityException`] if denied by the sandbox.
    pub fn check_print(&self) -> Result<()> {
        if self.allow_print {
            return Ok(());
        }
        Err(JavaError::SecurityException("Sandbox denied print access".to_string()).into())
    }
}

fn path_is_allowed(candidate: &Path, allowed: &[PathBuf]) -> bool {
    let normalized = normalize_path(candidate);
    allowed.iter().any(|root| {
        let normalized_root = normalize_path(root);
        #[cfg(windows)]
        {
            windows_path_starts_with(&normalized, &normalized_root)
        }
        #[cfg(not(windows))]
        {
            normalized == normalized_root || normalized.starts_with(&normalized_root)
        }
    })
}

fn strip_windows_verbatim(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

#[cfg(any(windows, test))]
fn windows_path_starts_with(candidate: &Path, root: &Path) -> bool {
    use std::path::Component;
    let cand_comps: Vec<Component<'_>> = candidate.components().collect();
    let root_comps: Vec<Component<'_>> = root.components().collect();
    if root_comps.is_empty() || cand_comps.len() < root_comps.len() {
        return false;
    }
    cand_comps
        .iter()
        .zip(root_comps.iter())
        .all(|(c, r)| match (c, r) {
            (Component::Normal(a), Component::Normal(b)) => {
                a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
            }
            (Component::Prefix(a), Component::Prefix(b)) => {
                a.as_os_str().to_string_lossy().to_lowercase()
                    == b.as_os_str().to_string_lossy().to_lowercase()
            }
            _ => c == r,
        })
}

fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let cleaned = if cfg!(windows) {
        strip_windows_verbatim(path)
    } else {
        path.to_path_buf()
    };
    let mut out = PathBuf::new();
    for component in cleaned.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unrestricted_allows_all() {
        let policy = SandboxPolicy::unrestricted();
        assert!(!policy.is_sandboxed());
        assert!(policy.check_file_read(Path::new("/etc/passwd")).is_ok());
        assert!(policy.check_file_write(Path::new("/tmp/a")).is_ok());
        assert!(policy.check_network_connect("example.com", 443).is_ok());
        assert!(policy.check_exec("sh").is_ok());
        assert!(policy.check_native_library("foo").is_ok());
        assert!(policy.check_exit(0).is_ok());
        assert!(policy.check_robot().is_ok());
        assert!(policy.check_clipboard().is_ok());
    }

    #[test]
    fn test_sandboxed_restricts_and_grants() {
        let policy = SandboxPolicy::sandboxed(Some("example.com".to_string()), Some(443));
        assert!(policy.is_sandboxed());
        assert!(policy.check_file_read(Path::new("/etc/passwd")).is_err());
        assert!(policy.check_file_read(Path::new("/dev/urandom")).is_ok());
        assert!(
            policy
                .check_file_read(Path::new("/dev/../etc/passwd"))
                .is_err()
        );
        policy.allow_read_path("/opt/jdk");
        assert!(
            policy
                .check_file_read(Path::new("/opt/jdk/lib/modules"))
                .is_ok()
        );
        assert!(
            policy
                .check_file_read(Path::new("/opt/jdk/../etc/passwd"))
                .is_err()
        );
        assert!(
            policy
                .check_file_write(Path::new("/opt/jdk/lib/modules"))
                .is_err()
        );

        policy.allow_write_path("/tmp/jnlp-persist");
        assert!(
            policy
                .check_file_write(Path::new("/tmp/jnlp-persist/data"))
                .is_ok()
        );
        assert!(
            policy
                .check_file_delete(Path::new("/tmp/jnlp-persist/data"))
                .is_ok()
        );

        assert!(policy.check_network_connect("example.com", 443).is_ok());
        assert!(policy.check_network_connect("example.com", 80).is_err());
        assert!(policy.check_network_connect("evil.com", 443).is_err());
        assert!(policy.check_network_listen(8080).is_err());
        assert!(policy.check_exec("ls").is_err());
        assert!(policy.check_native_library("libc.so").is_err());
        assert!(policy.check_exit(1).is_err());
        assert!(policy.check_property_read("java.version").is_ok());
        assert!(policy.check_property_read("jnlp.custom").is_ok());
        assert!(policy.check_property_read("user.home").is_err());
        assert!(policy.check_robot().is_err());
        assert!(policy.check_clipboard().is_err());
    }

    #[test]
    fn test_windows_verbatim_strip_and_case_insensitive_prefix() {
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\C:\Windows\Fonts")),
            PathBuf::from(r"C:\Windows\Fonts")
        );
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\UNC\server\share\fonts")),
            PathBuf::from(r"\\server\share\fonts")
        );
        assert!(windows_path_starts_with(
            Path::new("/Windows/Fonts/arial.ttf"),
            Path::new("/windows/fonts")
        ));
        assert!(!windows_path_starts_with(
            Path::new("/Windows/Fonts2/arial.ttf"),
            Path::new("/Windows/Fonts")
        ));
        assert!(!windows_path_starts_with(
            Path::new("/Windows/System32/cmd.exe"),
            Path::new("/Windows/Fonts")
        ));
        assert_eq!(
            strip_windows_verbatim(Path::new("/plain/path")),
            PathBuf::from("/plain/path")
        );
        assert!(!windows_path_starts_with(Path::new("/a"), Path::new("")));
        assert!(!windows_path_starts_with(
            Path::new("/a"),
            Path::new("/a/b/c")
        ));
        assert_eq!(
            normalize_path(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
    }

    #[test]
    fn test_sandbox_modes_fonts_properties_and_print() -> Result<()> {
        let default_policy = SandboxPolicy::default();
        assert_eq!(default_policy.mode(), SandboxMode::Unrestricted);
        assert!(
            default_policy
                .check_file_delete(Path::new("/tmp/x"))
                .is_ok()
        );
        assert!(default_policy.check_network_listen(8080).is_ok());
        assert!(default_policy.check_property_read("user.home").is_ok());
        assert!(default_policy.check_property_write("user.home").is_ok());
        assert!(default_policy.check_print().is_ok());

        let trusted_no_exit = SandboxPolicy::trusted(false);
        assert_eq!(trusted_no_exit.mode(), SandboxMode::Trusted);
        assert!(!trusted_no_exit.is_sandboxed());
        assert!(trusted_no_exit.check_exit(0).is_err());
        assert!(trusted_no_exit.check_exec("ls").is_ok());

        let trusted_exit = SandboxPolicy::trusted(true);
        assert!(trusted_exit.check_exit(0).is_ok());

        let mut strict = SandboxPolicy::sandboxed(Some("example.com".to_string()), None);
        assert_eq!(strict.mode(), SandboxMode::Sandboxed);
        assert!(strict.check_network_connect("EXAMPLE.COM", 8080).is_ok());
        assert!(strict.check_file_delete(Path::new("/tmp/denied")).is_err());
        assert!(strict.check_property_read("javaws.cfg").is_ok());
        assert!(strict.check_property_write("jnlp.flag").is_ok());
        assert!(strict.check_property_write("user.home").is_err());
        assert!(strict.check_print().is_ok());
        strict.allow_print = false;
        assert!(strict.check_print().is_err());

        strict.allow_system_font_paths();
        #[cfg(all(target_family = "unix", not(target_os = "macos")))]
        assert!(
            strict
                .check_file_read(Path::new("/usr/share/fonts/a.ttf"))
                .is_ok()
        );

        // Canonicalization branch via symlink inside a temporary directory.
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir()?;
            let real_dir = dir.path().join("real");
            std::fs::create_dir_all(&real_dir)?;
            let link_dir = dir.path().join("link");
            std::os::unix::fs::symlink(&real_dir, &link_dir)?;
            strict.allow_read_path(&link_dir);
            assert!(strict.check_file_read(&real_dir.join("a.txt")).is_ok());
            strict.allow_write_path(&link_dir);
            assert!(strict.check_file_write(&real_dir.join("b.txt")).is_ok());
        }

        // Sandboxed with no codebase host denies all network connections.
        let no_net = SandboxPolicy::sandboxed(None, None);
        assert!(no_net.check_network_connect("localhost", 80).is_err());

        // Path normalization, Windows verbatim stripping, and case-insensitive prefix matching.
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\UNC\server\share\file.txt")),
            PathBuf::from(r"\\server\share\file.txt")
        );
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\C:\dir\file.txt")),
            PathBuf::from(r"C:\dir\file.txt")
        );
        assert_eq!(
            strip_windows_verbatim(Path::new("/regular/path")),
            PathBuf::from("/regular/path")
        );
        assert!(!windows_path_starts_with(Path::new("/a"), Path::new("")));
        assert!(!windows_path_starts_with(
            Path::new("/a"),
            Path::new("/a/b/c")
        ));
        assert!(windows_path_starts_with(
            Path::new("/Foo/Bar/baz.txt"),
            Path::new("/foo/bar")
        ));
        assert!(!windows_path_starts_with(
            Path::new("/Foo/Other"),
            Path::new("/foo/bar")
        ));
        assert_eq!(
            normalize_path(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
        Ok(())
    }
}
