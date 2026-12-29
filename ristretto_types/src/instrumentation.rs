use crate::{Result, VM};
use portable_atomic::{AtomicBool, AtomicI64, Ordering};
use ristretto_classloader::Value;
use ristretto_gc::sync::RwLock;
use std::path::PathBuf;
use std::sync::Arc;

/// A `-javaagent:<jarpath>[=<options>]` specification configured on the VM.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JavaAgent {
    jar_path: PathBuf,
    options: Option<String>,
}

impl JavaAgent {
    /// Create a new Java agent configuration.
    #[must_use]
    pub fn new(jar_path: PathBuf, options: Option<String>) -> Self {
        Self { jar_path, options }
    }

    /// Return the path to the agent JAR file.
    #[must_use]
    pub fn jar_path(&self) -> &PathBuf {
        &self.jar_path
    }

    /// Return the optional agent options string passed after `=`.
    #[must_use]
    pub fn options(&self) -> Option<&str> {
        self.options.as_deref()
    }
}

/// Input arguments for running `ClassFileTransformer` chains on class file bytes.
#[derive(Debug)]
pub struct ClassTransformRequest<'a> {
    /// Java `ClassLoader` initiating or defining the class (`null` for bootstrap loader).
    pub class_loader: &'a Value,
    /// Java `Module` for the class (`null` on Java 8 or before module assignment).
    pub module: &'a Value,
    /// Internal binary class name using `/` separators (e.g. `"com/example/Foo"`).
    pub class_name: &'a str,
    /// Existing `Class<?>` mirror when redefining/retransforming, or `null` on initial load.
    pub class_being_redefined: &'a Value,
    /// `ProtectionDomain` for the class, or `null`.
    pub protection_domain: &'a Value,
    /// Raw class file bytes entering the transformation pipeline.
    pub classfile_buffer: Vec<u8>,
    /// `true` during `retransformClasses` or the retransformable phase of `redefineClasses`.
    pub is_retransform: bool,
}

/// Capabilities declared by an agent JAR manifest.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AgentCapabilities {
    /// Whether `Can-Redefine-Classes: true` is declared.
    pub can_redefine_classes: bool,
    /// Whether `Can-Retransform-Classes: true` is declared.
    pub can_retransform_classes: bool,
    /// Whether `Can-Set-Native-Method-Prefix: true` is declared.
    pub can_set_native_method_prefix: bool,
}

/// Per-agent native state backed by a handle stored in `InstrumentationImpl.mNativeAgent`.
#[derive(Debug)]
pub struct AgentEntry {
    handle: i64,
    jar_path: String,
    capabilities: AgentCapabilities,
    always_transform_non_retransformable: bool,
    has_transformers: AtomicBool,
    has_retransformable_transformers: AtomicBool,
    prefixes: RwLock<Vec<String>>,
    retransformable_prefixes: RwLock<Vec<String>>,
    instance: RwLock<Option<Value>>,
}

impl AgentEntry {
    /// Return the native agent handle stored in `InstrumentationImpl.mNativeAgent`.
    #[must_use]
    pub fn handle(&self) -> i64 {
        self.handle
    }

    /// Return the JAR path associated with this agent.
    #[must_use]
    pub fn jar_path(&self) -> &str {
        &self.jar_path
    }

    /// Return the capabilities declared by this agent.
    #[must_use]
    pub fn capabilities(&self) -> AgentCapabilities {
        self.capabilities
    }

    /// Return whether non-retransformable transformers should be invoked for this agent.
    #[must_use]
    pub fn has_transformers(&self) -> bool {
        self.always_transform_non_retransformable || self.has_transformers.load(Ordering::Acquire)
    }

    /// Return whether retransformable transformers should be invoked for this agent.
    #[must_use]
    pub fn has_retransformable_transformers(&self) -> bool {
        self.has_retransformable_transformers
            .load(Ordering::Acquire)
    }

    /// Return the GC-rooted `sun.instrument.InstrumentationImpl` Java instance, if initialized.
    #[must_use]
    pub fn instance(&self) -> Option<Value> {
        self.instance.read().clone()
    }

    /// Store the GC-rooted `sun.instrument.InstrumentationImpl` Java instance.
    pub fn set_instance(&self, instance: Option<Value>) {
        *self.instance.write() = instance;
    }
}

/// Per-VM registry of loaded Java instrumentation agents and active transformer state.
#[derive(Debug)]
pub struct InstrumentationManager {
    next_handle: AtomicI64,
    agents: RwLock<Vec<Arc<AgentEntry>>>,
    has_active_transformers: AtomicBool,
    has_native_prefixes: AtomicBool,
}

impl Default for InstrumentationManager {
    fn default() -> Self {
        Self {
            next_handle: AtomicI64::new(1),
            agents: RwLock::new(Vec::new()),
            has_active_transformers: AtomicBool::new(false),
            has_native_prefixes: AtomicBool::new(false),
        }
    }
}

impl InstrumentationManager {
    /// Retrieve the per-VM instrumentation manager from `vm.resource_manager()`.
    ///
    /// # Errors
    /// Returns an error if the resource manager cannot be accessed.
    pub fn for_vm(vm: &impl VM) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Return the existing instrumentation manager without allocating one if no agents exist.
    #[must_use]
    pub fn try_for_vm(vm: &impl VM) -> Option<Arc<Self>> {
        vm.resource_manager().get::<Self>()
    }

    /// Register a new agent and return its entry with a unique native handle.
    pub fn register_agent(
        &self,
        jar_path: String,
        capabilities: AgentCapabilities,
        always_transform_non_retransformable: bool,
    ) -> Arc<AgentEntry> {
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        let entry = Arc::new(AgentEntry {
            handle,
            jar_path,
            capabilities,
            always_transform_non_retransformable,
            has_transformers: AtomicBool::new(false),
            has_retransformable_transformers: AtomicBool::new(false),
            prefixes: RwLock::new(Vec::new()),
            retransformable_prefixes: RwLock::new(Vec::new()),
            instance: RwLock::new(None),
        });
        self.agents.write().push(entry.clone());
        if always_transform_non_retransformable {
            self.has_active_transformers.store(true, Ordering::Release);
        }
        entry
    }

    /// Look up an agent entry by native handle.
    #[must_use]
    pub fn agent(&self, handle: i64) -> Option<Arc<AgentEntry>> {
        self.agents
            .read()
            .iter()
            .find(|entry| entry.handle == handle)
            .cloned()
    }

    /// Snapshot all registered agents in registration order.
    #[must_use]
    pub fn agents(&self) -> Vec<Arc<AgentEntry>> {
        self.agents.read().clone()
    }

    /// Fast lock-free check indicating whether any agent may have active class transformers.
    #[must_use]
    pub fn has_active_transformers(&self) -> bool {
        self.has_active_transformers.load(Ordering::Acquire)
    }

    /// Fast lock-free check indicating whether any native method prefixes are registered.
    #[must_use]
    pub fn has_native_prefixes(&self) -> bool {
        self.has_native_prefixes.load(Ordering::Acquire)
    }

    /// Update the non-retransformable transformer flag for an agent.
    pub fn set_has_transformers(&self, handle: i64, has: bool) {
        if let Some(entry) = self.agent(handle) {
            entry.has_transformers.store(has, Ordering::Release);
            self.recompute_active_transformers();
        }
    }

    /// Update the retransformable transformer flag for an agent.
    pub fn set_has_retransformable_transformers(&self, handle: i64, has: bool) {
        if let Some(entry) = self.agent(handle) {
            entry
                .has_retransformable_transformers
                .store(has, Ordering::Release);
            self.recompute_active_transformers();
        }
    }

    /// Update native method prefixes for an agent's non-retransformable or retransformable list.
    pub fn set_native_method_prefixes(
        &self,
        handle: i64,
        is_retransformable: bool,
        prefixes: Vec<String>,
    ) {
        if let Some(entry) = self.agent(handle) {
            if is_retransformable {
                *entry.retransformable_prefixes.write() = prefixes;
            } else {
                *entry.prefixes.write() = prefixes;
            }
            self.recompute_native_prefixes();
        }
    }

    /// Collect all non-empty native method prefixes across registered agents in order.
    #[must_use]
    pub fn all_native_method_prefixes(&self) -> Vec<String> {
        let mut result = Vec::new();
        for entry in self.agents.read().iter() {
            for prefix in entry.prefixes.read().iter() {
                if !prefix.is_empty() {
                    result.push(prefix.clone());
                }
            }
            for prefix in entry.retransformable_prefixes.read().iter() {
                if !prefix.is_empty() {
                    result.push(prefix.clone());
                }
            }
        }
        result
    }

    /// Release all GC-rooted `InstrumentationImpl` instances before VM shutdown.
    pub fn clear(&self) {
        let mut agents = self.agents.write();
        for entry in agents.iter() {
            entry.set_instance(None);
        }
        agents.clear();
        self.has_active_transformers.store(false, Ordering::Release);
        self.has_native_prefixes.store(false, Ordering::Release);
    }

    fn recompute_active_transformers(&self) {
        let any_active = self
            .agents
            .read()
            .iter()
            .any(|entry| entry.has_transformers() || entry.has_retransformable_transformers());
        self.has_active_transformers
            .store(any_active, Ordering::Release);
    }

    fn recompute_native_prefixes(&self) {
        let any_prefix = self.agents.read().iter().any(|entry| {
            entry.prefixes.read().iter().any(|p| !p.is_empty())
                || entry
                    .retransformable_prefixes
                    .read()
                    .iter()
                    .any(|p| !p.is_empty())
        });
        self.has_native_prefixes
            .store(any_prefix, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils;
    use ristretto_classfile::JAVA_21;

    #[test]
    fn test_java_agent_and_instrumentation_manager() -> Result<()> {
        let agent = JavaAgent::new(PathBuf::from("/opt/agent.jar"), Some("k=v".to_string()));
        assert_eq!(agent.jar_path(), &PathBuf::from("/opt/agent.jar"));
        assert_eq!(agent.options(), Some("k=v"));

        let vm = test_utils::MockVm::new(JAVA_21);
        assert!(InstrumentationManager::try_for_vm(&*vm).is_none());
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        assert!(InstrumentationManager::try_for_vm(&*vm).is_some());
        assert!(!mgr.has_active_transformers());
        assert!(!mgr.has_native_prefixes());
        assert!(mgr.agents().is_empty());

        let caps = AgentCapabilities {
            can_redefine_classes: true,
            can_retransform_classes: true,
            can_set_native_method_prefix: true,
        };
        let entry1 = mgr.register_agent("a.jar".to_string(), caps, false);
        assert_eq!(entry1.jar_path(), "a.jar");
        assert_eq!(entry1.capabilities(), caps);
        assert!(!entry1.has_transformers());
        assert!(!entry1.has_retransformable_transformers());
        assert_eq!(entry1.instance(), None);
        entry1.set_instance(Some(Value::Int(7)));
        assert_eq!(entry1.instance(), Some(Value::Int(7)));

        mgr.set_has_transformers(entry1.handle(), true);
        assert!(mgr.has_active_transformers());
        mgr.set_has_transformers(entry1.handle(), false);
        assert!(!mgr.has_active_transformers());

        mgr.set_has_retransformable_transformers(entry1.handle(), true);
        assert!(entry1.has_retransformable_transformers());
        assert!(mgr.has_active_transformers());
        mgr.set_has_retransformable_transformers(999, true);
        mgr.set_has_transformers(999, true);

        let entry2 = mgr.register_agent("b.jar".to_string(), AgentCapabilities::default(), true);
        assert!(entry2.has_transformers());
        assert_eq!(mgr.agents().len(), 2);
        assert!(mgr.agent(entry2.handle()).is_some());
        assert!(mgr.agent(999).is_none());

        mgr.set_native_method_prefixes(
            entry1.handle(),
            false,
            vec![String::new(), "wrap_".to_string()],
        );
        mgr.set_native_method_prefixes(
            entry1.handle(),
            true,
            vec!["retrans_".to_string(), String::new()],
        );
        mgr.set_native_method_prefixes(999, false, vec!["ignored_".to_string()]);
        assert!(mgr.has_native_prefixes());
        assert_eq!(
            mgr.all_native_method_prefixes(),
            vec!["wrap_".to_string(), "retrans_".to_string()]
        );

        mgr.set_native_method_prefixes(entry1.handle(), false, Vec::new());
        assert!(mgr.has_native_prefixes());
        mgr.set_native_method_prefixes(entry1.handle(), true, Vec::new());
        assert!(!mgr.has_native_prefixes());

        mgr.clear();
        assert!(mgr.agents().is_empty());
        assert!(!mgr.has_active_transformers());
        assert!(!mgr.has_native_prefixes());
        assert_eq!(entry1.instance(), None);
        Ok(())
    }
}
