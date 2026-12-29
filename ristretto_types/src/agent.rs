use crate::Error::ConfigurationError;
use crate::{Result, VM};
use ristretto_classloader::Value;
use ristretto_gc::sync::RwLock;
use std::fmt::{self, Debug, Display, Formatter};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Transport mechanism for a Java Debug Wire Protocol (JDWP) connection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JdwpTransport {
    /// TCP/IP socket transport (`dt_socket`).
    #[default]
    Socket,
    /// Shared memory transport (`dt_shmem`).
    Shmem,
}

impl Display for JdwpTransport {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socket => f.write_str("dt_socket"),
            Self::Shmem => f.write_str("dt_shmem"),
        }
    }
}

impl FromStr for JdwpTransport {
    type Err = crate::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "dt_socket" => Ok(Self::Socket),
            "dt_shmem" => Ok(Self::Shmem),
            _ => Err(ConfigurationError(format!(
                "Unsupported JDWP transport: {value}"
            ))),
        }
    }
}

/// Configuration options for the in-process JDWP agent (`-agentlib:jdwp=<opts>` or
/// `-Xrunjdwp:<opts>`).
#[expect(
    clippy::struct_excessive_bools,
    reason = "JDWP agent options expose several independent boolean flags defined by the JDWP spec"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JdwpOptions {
    /// Transport protocol (`dt_socket` or `dt_shmem`).
    pub transport: JdwpTransport,
    /// If `true`, listen for an incoming debugger connection; if `false`, attach to a listening
    /// debugger. Defaults to `false`.
    pub server: bool,
    /// If `true`, suspend the VM before invoking the main class until the debugger resumes it.
    /// Defaults to `true`.
    pub suspend: bool,
    /// Transport address (`port`, `host:port`, `*:port`, `0`, or shared memory name).
    pub address: Option<String>,
    /// Connection/accept timeout in milliseconds.
    pub timeout: Option<u64>,
    /// Fully qualified exception class name that triggers deferred debugging.
    pub onthrow: Option<String>,
    /// If `true`, trigger deferred debugging on uncaught exceptions.
    pub onuncaught: bool,
    /// External command to launch when deferred debugging triggers.
    pub launch: Option<String>,
    /// If `true`, suppress diagnostic startup messages such as the listening port banner.
    pub quiet: bool,
    /// Optional address allowlist (CIDR / host mask list) for incoming debugger connections.
    pub allow: Option<String>,
    /// If `true`, report virtual threads in `VirtualMachine.AllThreads`.
    pub include_virtual_threads: bool,
}

impl Default for JdwpOptions {
    fn default() -> Self {
        Self::new(JdwpTransport::Socket)
    }
}

impl JdwpOptions {
    /// Creates a new [`JdwpOptions`] instance for the given transport with standard JDWP defaults
    /// (`server = false`, `suspend = true`).
    #[must_use]
    pub fn new(transport: JdwpTransport) -> Self {
        Self {
            transport,
            server: false,
            suspend: true,
            address: None,
            timeout: None,
            onthrow: None,
            onuncaught: false,
            launch: None,
            quiet: false,
            allow: None,
            include_virtual_threads: false,
        }
    }

    /// Parses a comma-separated JDWP option string (e.g.
    /// `"transport=dt_socket,server=y,suspend=y,address=127.0.0.1:5005"`).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigurationError`] if `transport` is missing or unknown, a boolean option is not
    /// `y`/`n`, `timeout` is not a valid non-negative integer, or an unrecognized option is given.
    pub fn parse(spec: &str) -> Result<Self> {
        let mut transport: Option<JdwpTransport> = None;
        let mut options = Self::new(JdwpTransport::Socket);

        for raw_entry in split_jdwp_options(spec) {
            let entry = raw_entry.trim();
            if entry.is_empty() {
                continue;
            }
            let Some((raw_key, raw_value)) = entry.split_once('=') else {
                return Err(ConfigurationError(format!(
                    "Invalid JDWP option (expected key=value): {entry}"
                )));
            };
            let key = raw_key.trim();
            let value = unquote(raw_value.trim());

            match key {
                "transport" => {
                    transport = Some(JdwpTransport::from_str(value)?);
                }
                "server" => {
                    options.server = parse_jdwp_bool(key, value)?;
                }
                "suspend" => {
                    options.suspend = parse_jdwp_bool(key, value)?;
                }
                "address" => {
                    if value.is_empty() {
                        options.address = None;
                    } else {
                        options.address = Some(value.to_owned());
                    }
                }
                "timeout" => {
                    let parsed = value.parse::<u64>().map_err(|_| {
                        ConfigurationError(format!("Invalid JDWP timeout value: {value}"))
                    })?;
                    options.timeout = Some(parsed);
                }
                "onthrow" => {
                    if value.is_empty() {
                        return Err(ConfigurationError(
                            "JDWP option 'onthrow' requires a class name".to_string(),
                        ));
                    }
                    options.onthrow = Some(value.to_owned());
                }
                "onuncaught" => {
                    options.onuncaught = parse_jdwp_bool(key, value)?;
                }
                "launch" => {
                    if value.is_empty() {
                        return Err(ConfigurationError(
                            "JDWP option 'launch' requires a command".to_string(),
                        ));
                    }
                    options.launch = Some(value.to_owned());
                }
                "quiet" => {
                    options.quiet = parse_jdwp_bool(key, value)?;
                }
                "allow" => {
                    if value.is_empty() {
                        options.allow = None;
                    } else {
                        options.allow = Some(value.to_owned());
                    }
                }
                "includevirtualthreads" => {
                    options.include_virtual_threads = parse_jdwp_bool(key, value)?;
                }
                // Accepted standard compatibility flags that do not alter core transport state.
                "stdalloc" | "strict" | "mutf8" => {
                    let _ = parse_jdwp_bool(key, value)?;
                }
                _ => {
                    return Err(ConfigurationError(format!("Unknown JDWP option: {key}")));
                }
            }
        }

        let Some(transport) = transport else {
            return Err(ConfigurationError(
                "JDWP options must specify 'transport=dt_socket' or 'transport=dt_shmem'"
                    .to_string(),
            ));
        };
        options.transport = transport;
        Ok(options)
    }

    /// Sets whether the agent operates in server mode (`server=y|n`).
    #[must_use]
    pub fn with_server(mut self, server: bool) -> Self {
        self.server = server;
        self
    }

    /// Sets whether the VM suspends before running the main class (`suspend=y|n`).
    #[must_use]
    pub fn with_suspend(mut self, suspend: bool) -> Self {
        self.suspend = suspend;
        self
    }

    /// Sets the transport address (`address=<addr>`).
    #[must_use]
    pub fn with_address(mut self, address: impl Into<String>) -> Self {
        self.address = Some(address.into());
        self
    }

    /// Sets the connection/accept timeout in milliseconds (`timeout=<ms>`).
    #[must_use]
    pub fn with_timeout(mut self, timeout_ms: u64) -> Self {
        self.timeout = Some(timeout_ms);
        self
    }

    /// Sets whether startup diagnostics are suppressed (`quiet=y|n`).
    #[must_use]
    pub fn with_quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        self
    }

    /// Sets whether virtual threads are included in `VirtualMachine.AllThreads`.
    #[must_use]
    pub fn with_include_virtual_threads(mut self, include: bool) -> Self {
        self.include_virtual_threads = include;
        self
    }
}

fn parse_jdwp_bool(key: &str, value: &str) -> Result<bool> {
    match value {
        "y" | "Y" => Ok(true),
        "n" | "N" => Ok(false),
        _ => Err(ConfigurationError(format!(
            "Invalid boolean value for JDWP option '{key}': expected 'y' or 'n', got '{value}'"
        ))),
    }
}

fn unquote(value: &str) -> &str {
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        value.get(1..value.len() - 1).unwrap_or(value)
    } else {
        value
    }
}

fn split_jdwp_options(spec: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote: Option<u8> = None;
    let bytes = spec.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        match quote {
            Some(q) if byte == q => {
                quote = None;
            }
            None if byte == b'"' || byte == b'\'' => {
                quote = Some(byte);
            }
            None if byte == b',' => {
                if let Some(slice) = spec.get(start..index) {
                    parts.push(slice);
                }
                start = index + 1;
            }
            _ => {}
        }
    }
    if let Some(tail) = spec.get(start..)
        && !tail.is_empty()
    {
        parts.push(tail);
    }
    parts
}

/// Specifies how a native JVMTI agent library is located.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JvmtiAgentKind {
    /// Logical library name from `-agentlib:<name>[=<options>]` resolved via the platform
    /// library search path and standard shared library naming rules.
    Library(String),
    /// Explicit shared library path from `-agentpath:<path>[=<options>]`.
    Path(PathBuf),
}

/// Specification of a native JVMTI agent configured via `-agentlib` or `-agentpath`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JvmtiAgentSpec {
    kind: JvmtiAgentKind,
    options: Option<String>,
}

/// Type alias for [`JvmtiAgentSpec`].
pub type NativeAgent = JvmtiAgentSpec;

impl JvmtiAgentSpec {
    /// Creates a new native agent specification from `-agentlib:<name>[=<options>]`.
    #[must_use]
    pub fn from_agentlib(name: impl Into<String>, options: Option<String>) -> Self {
        Self {
            kind: JvmtiAgentKind::Library(name.into()),
            options,
        }
    }

    /// Creates a new native agent specification from `-agentpath:<path>[=<options>]`.
    #[must_use]
    pub fn from_agentpath(path: impl Into<PathBuf>, options: Option<String>) -> Self {
        Self {
            kind: JvmtiAgentKind::Path(path.into()),
            options,
        }
    }

    /// Parses the payload following `-agentlib:` (i.e. `<name>[=<options>]`).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigurationError`] if the library name is empty.
    pub fn parse_agentlib(spec: &str) -> Result<Self> {
        let (name, options) = match spec.split_once('=') {
            Some((name, opts)) => (name, Some(opts.to_owned())),
            None => (spec, None),
        };
        if name.is_empty() {
            return Err(ConfigurationError(
                "Missing library name in -agentlib option".to_string(),
            ));
        }
        Ok(Self::from_agentlib(name, options))
    }

    /// Parses the payload following `-agentpath:` (i.e. `<path>[=<options>]`).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigurationError`] if the library path is empty.
    pub fn parse_agentpath(spec: &str) -> Result<Self> {
        let (path, options) = match spec.split_once('=') {
            Some((path, opts)) => (path, Some(opts.to_owned())),
            None => (spec, None),
        };
        if path.is_empty() {
            return Err(ConfigurationError(
                "Missing library path in -agentpath option".to_string(),
            ));
        }
        Ok(Self::from_agentpath(PathBuf::from(path), options))
    }

    /// Returns the agent lookup kind (`Library` or `Path`).
    #[must_use]
    pub fn kind(&self) -> &JvmtiAgentKind {
        &self.kind
    }

    /// Returns the optional agent options string passed after `=`.
    #[must_use]
    pub fn options(&self) -> Option<&str> {
        self.options.as_deref()
    }

    /// Returns `true` if this agent was specified with `-agentlib:`.
    #[must_use]
    pub fn is_library(&self) -> bool {
        matches!(self.kind, JvmtiAgentKind::Library(_))
    }

    /// Returns the logical library name if specified via `-agentlib:`.
    #[must_use]
    pub fn library_name(&self) -> Option<&str> {
        match &self.kind {
            JvmtiAgentKind::Library(name) => Some(name.as_str()),
            JvmtiAgentKind::Path(_) => None,
        }
    }

    /// Returns the filesystem path if specified via `-agentpath:`.
    #[must_use]
    pub fn library_path(&self) -> Option<&Path> {
        match &self.kind {
            JvmtiAgentKind::Path(path) => Some(path.as_path()),
            JvmtiAgentKind::Library(_) => None,
        }
    }
}

/// Callback receiver implemented by the VM's JVMTI manager.
///
/// Intrinsic methods in `ristretto_intrinsics` use this hook to emit thread and virtual-thread
/// lifecycle notifications without depending directly on `ristretto_vm`.
pub trait JvmtiNotifier: Send + Sync + Debug {
    /// Invoked when a platform thread starts executing.
    fn on_thread_start(&self, thread_id: u64, thread_object: Value);

    /// Invoked when a platform thread finishes executing.
    fn on_thread_end(&self, thread_id: u64, thread_object: Value);

    /// Invoked from `VirtualThread.notifyJvmtiStart()`.
    fn on_virtual_thread_start(&self, carrier_thread_id: u64, virtual_thread: Value);

    /// Invoked from `VirtualThread.notifyJvmtiEnd()`.
    fn on_virtual_thread_end(&self, carrier_thread_id: u64, virtual_thread: Value);

    /// Invoked from `VirtualThread.notifyJvmtiMount(boolean)`.
    fn on_virtual_thread_mount(&self, carrier_thread_id: u64, virtual_thread: Value, hide: bool);

    /// Invoked from `VirtualThread.notifyJvmtiUnmount(boolean)`.
    fn on_virtual_thread_unmount(&self, carrier_thread_id: u64, virtual_thread: Value, hide: bool);

    /// Invoked from `VirtualThread.notifyJvmtiDisableSuspend(boolean)`.
    fn on_virtual_thread_disable_suspend(&self, carrier_thread_id: u64, enter: bool);

    /// Invoked from `VirtualThread.notifyJvmtiHideFrames(boolean)`.
    fn on_virtual_thread_hide_frames(&self, carrier_thread_id: u64, hide: bool);
}

/// Per-VM registry bridging intrinsic JVMTI notifications into the VM's JVMTI runtime with a
/// lock-free inactive fast path.
pub struct JvmtiHookRegistry {
    active: AtomicBool,
    notifier: RwLock<Option<Arc<dyn JvmtiNotifier>>>,
}

impl Default for JvmtiHookRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl Debug for JvmtiHookRegistry {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JvmtiHookRegistry")
            .field("active", &self.active.load(Ordering::Relaxed))
            .field("has_notifier", &self.notifier.read().is_some())
            .finish()
    }
}

impl JvmtiHookRegistry {
    /// Creates an inactive hook registry with no registered notifier.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            notifier: RwLock::new(None),
        }
    }

    /// Retrieves or initializes the per-VM [`JvmtiHookRegistry`] in `vm.resource_manager()`.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource manager cannot be accessed.
    pub fn for_vm(vm: &impl VM) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::new)
    }

    /// Returns the existing [`JvmtiHookRegistry`] without allocating one when no JVMTI agent has
    /// registered hooks.
    #[must_use]
    pub fn try_for_vm(vm: &impl VM) -> Option<Arc<Self>> {
        vm.resource_manager().get::<Self>()
    }

    /// Fast lock-free check indicating whether JVMTI notifications are active.
    #[inline]
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// Installs or clears the JVMTI notifier and updates the fast-path active flag.
    pub fn set_notifier(&self, notifier: Option<Arc<dyn JvmtiNotifier>>) {
        let has_notifier = notifier.is_some();
        *self.notifier.write() = notifier;
        self.active.store(has_notifier, Ordering::Release);
    }

    /// Updates the fast-path active flag without removing the installed notifier.
    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Release);
    }

    /// Forwards a platform thread start notification if JVMTI hooks are active.
    pub fn notify_thread_start(&self, thread_id: u64, thread_object: Value) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_thread_start(thread_id, thread_object);
        }
    }

    /// Forwards a platform thread end notification if JVMTI hooks are active.
    pub fn notify_thread_end(&self, thread_id: u64, thread_object: Value) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_thread_end(thread_id, thread_object);
        }
    }

    /// Forwards `VirtualThread.notifyJvmtiStart()`.
    pub fn notify_virtual_thread_start(&self, carrier_thread_id: u64, virtual_thread: Value) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_virtual_thread_start(carrier_thread_id, virtual_thread);
        }
    }

    /// Forwards `VirtualThread.notifyJvmtiEnd()`.
    pub fn notify_virtual_thread_end(&self, carrier_thread_id: u64, virtual_thread: Value) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_virtual_thread_end(carrier_thread_id, virtual_thread);
        }
    }

    /// Forwards `VirtualThread.notifyJvmtiMount(boolean)`.
    pub fn notify_virtual_thread_mount(
        &self,
        carrier_thread_id: u64,
        virtual_thread: Value,
        hide: bool,
    ) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_virtual_thread_mount(carrier_thread_id, virtual_thread, hide);
        }
    }

    /// Forwards `VirtualThread.notifyJvmtiUnmount(boolean)`.
    pub fn notify_virtual_thread_unmount(
        &self,
        carrier_thread_id: u64,
        virtual_thread: Value,
        hide: bool,
    ) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_virtual_thread_unmount(carrier_thread_id, virtual_thread, hide);
        }
    }

    /// Forwards `VirtualThread.notifyJvmtiDisableSuspend(boolean)`.
    pub fn notify_virtual_thread_disable_suspend(&self, carrier_thread_id: u64, enter: bool) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_virtual_thread_disable_suspend(carrier_thread_id, enter);
        }
    }

    /// Forwards `VirtualThread.notifyJvmtiHideFrames(boolean)`.
    pub fn notify_virtual_thread_hide_frames(&self, carrier_thread_id: u64, hide: bool) {
        if !self.is_active() {
            return;
        }
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier.on_virtual_thread_hide_frames(carrier_thread_id, hide);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn test_jdwp_options_parse_defaults() -> Result<()> {
        let opts = JdwpOptions::parse("transport=dt_socket")?;
        assert_eq!(opts.transport, JdwpTransport::Socket);
        assert!(!opts.server);
        assert!(opts.suspend);
        assert_eq!(opts.address, None);
        assert_eq!(opts.timeout, None);
        assert_eq!(opts.onthrow, None);
        assert!(!opts.onuncaught);
        assert_eq!(opts.launch, None);
        assert!(!opts.quiet);
        assert_eq!(opts.allow, None);
        assert!(!opts.include_virtual_threads);
        Ok(())
    }

    #[test]
    fn test_jdwp_options_parse_full() -> Result<()> {
        let opts = JdwpOptions::parse(
            "transport=dt_socket,server=y,suspend=n,address=*:5005,timeout=3000,\
             onthrow=java.lang.IllegalStateException,onuncaught=y,launch=\"/bin/dbg\",\
             quiet=y,allow=127.0.0.1/32,includevirtualthreads=y,stdalloc=y,strict=n",
        )?;
        assert_eq!(opts.transport, JdwpTransport::Socket);
        assert!(opts.server);
        assert!(!opts.suspend);
        assert_eq!(opts.address.as_deref(), Some("*:5005"));
        assert_eq!(opts.timeout, Some(3000));
        assert_eq!(
            opts.onthrow.as_deref(),
            Some("java.lang.IllegalStateException")
        );
        assert!(opts.onuncaught);
        assert_eq!(opts.launch.as_deref(), Some("/bin/dbg"));
        assert!(opts.quiet);
        assert_eq!(opts.allow.as_deref(), Some("127.0.0.1/32"));
        assert!(opts.include_virtual_threads);
        Ok(())
    }

    #[test]
    fn test_jdwp_options_parse_shmem() -> Result<()> {
        let opts = JdwpOptions::parse("transport=dt_shmem,address=mydebug,server=y,suspend=y")?;
        assert_eq!(opts.transport, JdwpTransport::Shmem);
        assert_eq!(opts.transport.to_string(), "dt_shmem");
        assert_eq!(opts.address.as_deref(), Some("mydebug"));
        assert!(opts.server);
        assert!(opts.suspend);
        Ok(())
    }

    #[test]
    fn test_jdwp_options_parse_errors() {
        assert!(JdwpOptions::parse("server=y,address=5005").is_err());
        assert!(JdwpOptions::parse("transport=dt_unknown").is_err());
        assert!(JdwpOptions::parse("transport=dt_socket,server=yes").is_err());
        assert!(JdwpOptions::parse("transport=dt_socket,timeout=abc").is_err());
        assert!(JdwpOptions::parse("transport=dt_socket,unknown=1").is_err());
        assert!(JdwpOptions::parse("transport=dt_socket,malformed").is_err());
        assert!(JdwpOptions::parse("transport=dt_socket,onthrow=").is_err());
        assert!(JdwpOptions::parse("transport=dt_socket,launch=").is_err());
    }

    #[test]
    fn test_jvmti_agent_spec() -> Result<()> {
        let lib = JvmtiAgentSpec::parse_agentlib("myagent=foo=bar")?;
        assert!(lib.is_library());
        assert_eq!(lib.library_name(), Some("myagent"));
        assert_eq!(lib.library_path(), None);
        assert_eq!(lib.options(), Some("foo=bar"));

        let path = JvmtiAgentSpec::parse_agentpath("/opt/libagent.so")?;
        assert!(!path.is_library());
        assert_eq!(path.library_name(), None);
        assert_eq!(path.library_path(), Some(Path::new("/opt/libagent.so")));
        assert_eq!(path.options(), None);

        assert!(JvmtiAgentSpec::parse_agentlib("").is_err());
        assert!(JvmtiAgentSpec::parse_agentpath("=opts").is_err());
        Ok(())
    }

    #[derive(Debug, Default)]
    struct CountingNotifier {
        events: AtomicUsize,
    }

    impl JvmtiNotifier for CountingNotifier {
        fn on_thread_start(&self, _: u64, _: Value) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn on_thread_end(&self, _: u64, _: Value) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn on_virtual_thread_start(&self, _: u64, _: Value) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn on_virtual_thread_end(&self, _: u64, _: Value) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn on_virtual_thread_mount(&self, _: u64, _: Value, _: bool) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn on_virtual_thread_unmount(&self, _: u64, _: Value, _: bool) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn on_virtual_thread_disable_suspend(&self, _: u64, _: bool) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
        fn on_virtual_thread_hide_frames(&self, _: u64, _: bool) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn test_jvmti_hook_registry() {
        let registry = JvmtiHookRegistry::new();
        assert!(!registry.is_active());
        registry.notify_thread_start(1, Value::Object(None));

        let counter = Arc::new(CountingNotifier::default());
        registry.set_notifier(Some(counter.clone()));
        assert!(registry.is_active());

        registry.notify_thread_start(1, Value::Object(None));
        registry.notify_thread_end(1, Value::Object(None));
        registry.notify_virtual_thread_start(1, Value::Object(None));
        registry.notify_virtual_thread_end(1, Value::Object(None));
        registry.notify_virtual_thread_mount(1, Value::Object(None), false);
        registry.notify_virtual_thread_unmount(1, Value::Object(None), true);
        registry.notify_virtual_thread_disable_suspend(1, true);
        registry.notify_virtual_thread_hide_frames(1, true);
        assert_eq!(counter.events.load(Ordering::Relaxed), 8);

        registry.set_active(false);
        registry.notify_thread_start(1, Value::Object(None));
        assert_eq!(counter.events.load(Ordering::Relaxed), 8);
    }

    #[test]
    fn test_jdwp_options_builders_quoting_and_edge_cases() -> Result<()> {
        assert_eq!(JdwpTransport::Socket.to_string(), "dt_socket");
        let opts = JdwpOptions::default()
            .with_server(true)
            .with_suspend(false)
            .with_address("127.0.0.1:5005")
            .with_timeout(1500)
            .with_quiet(true)
            .with_include_virtual_threads(true);
        assert_eq!(opts.transport, JdwpTransport::Socket);
        assert!(opts.server);
        assert!(!opts.suspend);
        assert_eq!(opts.address.as_deref(), Some("127.0.0.1:5005"));
        assert_eq!(opts.timeout, Some(1500));
        assert!(opts.quiet);
        assert!(opts.include_virtual_threads);

        // Trailing/empty segments, empty address/allow, single quotes, commas inside quotes, uppercase Y/N.
        let parsed = JdwpOptions::parse(
            ",transport=dt_socket,,server=Y,suspend=N,address=,allow=,\
             launch='/bin/cmd,arg',mutf8=Y,",
        )?;
        assert!(parsed.server);
        assert!(!parsed.suspend);
        assert_eq!(parsed.address, None);
        assert_eq!(parsed.allow, None);
        assert_eq!(parsed.launch.as_deref(), Some("/bin/cmd,arg"));

        let lib = JvmtiAgentSpec::parse_agentlib("simple")?;
        assert_eq!(lib.kind(), &JvmtiAgentKind::Library("simple".to_string()));
        assert_eq!(lib.options(), None);
        let path_with_opts = JvmtiAgentSpec::parse_agentpath("/opt/liba.so=x=1")?;
        assert_eq!(
            path_with_opts.kind(),
            &JvmtiAgentKind::Path(PathBuf::from("/opt/liba.so"))
        );
        assert_eq!(path_with_opts.options(), Some("x=1"));
        Ok(())
    }

    #[test]
    fn test_jvmti_hook_registry_vm_integration_and_inactive_paths() -> Result<()> {
        let vm = crate::test_utils::MockVm::new(ristretto_classfile::JAVA_21);
        assert!(JvmtiHookRegistry::try_for_vm(&*vm).is_none());
        let reg = JvmtiHookRegistry::for_vm(&*vm)?;
        assert!(JvmtiHookRegistry::try_for_vm(&*vm).is_some());
        assert!(format!("{reg:?}").contains("JvmtiHookRegistry"));

        let def = JvmtiHookRegistry::default();
        assert!(!def.is_active());
        // Exercise all inactive fast-path early returns.
        def.notify_thread_start(1, Value::Object(None));
        def.notify_thread_end(1, Value::Object(None));
        def.notify_virtual_thread_start(1, Value::Object(None));
        def.notify_virtual_thread_end(1, Value::Object(None));
        def.notify_virtual_thread_mount(1, Value::Object(None), false);
        def.notify_virtual_thread_unmount(1, Value::Object(None), false);
        def.notify_virtual_thread_disable_suspend(1, true);
        def.notify_virtual_thread_hide_frames(1, true);

        // Active flag set without a notifier installed must safely no-op.
        def.set_active(true);
        def.notify_thread_start(1, Value::Object(None));
        def.notify_thread_end(1, Value::Object(None));
        def.notify_virtual_thread_start(1, Value::Object(None));
        def.notify_virtual_thread_end(1, Value::Object(None));
        def.notify_virtual_thread_mount(1, Value::Object(None), false);
        def.notify_virtual_thread_unmount(1, Value::Object(None), false);
        def.notify_virtual_thread_disable_suspend(1, true);
        def.notify_virtual_thread_hide_frames(1, true);

        // Quoted comma inside JDWP options preserves the quoted segment intact.
        assert_eq!(
            split_jdwp_options("transport=dt_socket,address=\"127.0.0.1,8000\",suspend=n"),
            vec![
                "transport=dt_socket",
                "address=\"127.0.0.1,8000\"",
                "suspend=n"
            ]
        );
        Ok(())
    }
}
