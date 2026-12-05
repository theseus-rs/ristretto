use crate::{ArtifactCoordinate, ArtifactKey, OverrideRule, RemoteRepository, ResolutionContext};
use ristretto_pom::{DependencyScope, Project};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Classpath being resolved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Classpath {
    /// Compile classpath.
    Compile,
    /// Runtime classpath.
    #[default]
    Runtime,
    /// Test classpath.
    Test,
}

/// Deterministic dependency conflict mediation strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum ConflictPolicy {
    /// Maven-compatible nearest-first mediation with declaration-order tie breaking.
    #[default]
    NearestFirst,
}

impl Classpath {
    pub(super) fn includes(self, scope: DependencyScope) -> bool {
        match self {
            Self::Compile => matches!(
                scope,
                DependencyScope::Compile | DependencyScope::Provided | DependencyScope::System
            ),
            Self::Runtime => {
                matches!(scope, DependencyScope::Compile | DependencyScope::Runtime)
            }
            Self::Test => !matches!(scope, DependencyScope::Import),
        }
    }
}

/// Root source for dependency resolution.
#[derive(Debug, Clone)]
pub enum ResolutionRoot {
    /// Published repository artifact.
    Artifact(ArtifactCoordinate),
    /// POM bytes. [`ResolutionContext::base_directory`] controls relative profile references.
    ProjectBytes {
        /// Raw POM XML.
        bytes: Vec<u8>,
        /// Whether the root's own artifact should be downloaded.
        include_artifact: bool,
    },
    /// POM file on a native filesystem.
    #[cfg(not(target_family = "wasm"))]
    ProjectFile(std::path::PathBuf),
}

/// Which artifact files a download operation should deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactSelection {
    /// Include the main artifact selected for each graph node.
    pub main_artifacts: bool,
    /// Include POM descriptors in addition to binaries.
    pub poms: bool,
    /// Additional classifier/extension pairs.
    pub attachments: Vec<(String, String)>,
}

impl Default for ArtifactSelection {
    fn default() -> Self {
        Self {
            main_artifacts: true,
            poms: false,
            attachments: Vec::new(),
        }
    }
}

/// Input for one graph resolution.
#[derive(Debug, Clone)]
pub struct ResolutionRequest {
    /// Roots resolved in declaration order.
    pub roots: Vec<ResolutionRoot>,
    /// Requested classpath.
    pub classpath: Classpath,
    /// Profile and interpolation inputs.
    pub context: ResolutionContext,
    /// Declarative transitive dependency overrides.
    pub overrides: Vec<OverrideRule>,
    /// Conflict mediation policy.
    pub conflict_policy: ConflictPolicy,
    /// Whether repositories declared by dependency POMs may be used.
    pub transitive_repositories: bool,
    /// Artifact files selected by download operations.
    pub artifacts: ArtifactSelection,
}

impl ResolutionRequest {
    /// Creates a runtime-classpath request for one published artifact.
    #[must_use]
    pub fn new(root: ArtifactCoordinate) -> Self {
        Self {
            roots: vec![ResolutionRoot::Artifact(root)],
            classpath: Classpath::Runtime,
            context: ResolutionContext::default(),
            overrides: Vec::new(),
            conflict_policy: ConflictPolicy::default(),
            transitive_repositories: true,
            artifacts: ArtifactSelection::default(),
        }
    }

    /// Creates a request from POM bytes.
    #[must_use]
    pub fn from_project_bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            roots: vec![ResolutionRoot::ProjectBytes {
                bytes: bytes.into(),
                include_artifact: false,
            }],
            classpath: Classpath::Runtime,
            context: ResolutionContext::default(),
            overrides: Vec::new(),
            conflict_policy: ConflictPolicy::default(),
            transitive_repositories: true,
            artifacts: ArtifactSelection::default(),
        }
    }

    /// Creates a request from a native POM path.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn from_project_file(path: impl Into<std::path::PathBuf>) -> Self {
        Self {
            roots: vec![ResolutionRoot::ProjectFile(path.into())],
            classpath: Classpath::Runtime,
            context: ResolutionContext::default(),
            overrides: Vec::new(),
            conflict_policy: ConflictPolicy::default(),
            transitive_repositories: true,
            artifacts: ArtifactSelection::default(),
        }
    }

    /// Adds an additional root.
    #[must_use]
    pub fn with_root(mut self, root: ResolutionRoot) -> Self {
        self.roots.push(root);
        self
    }

    /// Sets the requested classpath.
    #[must_use]
    pub fn with_classpath(mut self, classpath: Classpath) -> Self {
        self.classpath = classpath;
        self
    }

    /// Sets profile activation and interpolation inputs.
    #[must_use]
    pub fn with_context(mut self, context: ResolutionContext) -> Self {
        self.context = context;
        self
    }

    /// Adds a transitive dependency override.
    #[must_use]
    pub fn with_override(mut self, rule: OverrideRule) -> Self {
        self.overrides.push(rule);
        self
    }

    /// Sets the deterministic conflict mediation policy.
    #[must_use]
    pub fn with_conflict_policy(mut self, policy: ConflictPolicy) -> Self {
        self.conflict_policy = policy;
        self
    }

    /// Enables or disables repositories declared by published dependency POMs.
    ///
    /// Repositories declared by a caller-provided local project remain available.
    #[must_use]
    pub fn with_transitive_repositories(mut self, enabled: bool) -> Self {
        self.transitive_repositories = enabled;
        self
    }

    /// Selects the main, POM, and attached artifacts to materialize.
    #[must_use]
    pub fn with_artifacts(mut self, artifacts: ArtifactSelection) -> Self {
        self.artifacts = artifacts;
        self
    }
}

/// Raw POM loaded with repository provenance.
#[derive(Debug, Clone)]
pub struct LoadedPom {
    /// Concrete coordinate selected before loading.
    pub coordinate: ArtifactCoordinate,
    /// Parsed and validated project model.
    pub project: Project,
    /// Repository that supplied the POM.
    pub repository_id: String,
}

/// One dependency after interpolation, inheritance, and dependency management.
#[derive(Debug, Clone)]
pub struct EffectiveDependency {
    /// Conflict key after type/classifier mapping.
    pub key: ArtifactKey,
    /// Effective version requirement.
    pub version: Option<String>,
    /// Effective dependency scope.
    pub scope: DependencyScope,
    /// Whether the scope was explicitly declared.
    pub scope_explicit: bool,
    /// Interpolated path for a system dependency.
    pub system_path: Option<String>,
    /// Whether the dependency is optional.
    pub optional: bool,
    /// Whether optionality was explicitly declared.
    pub optional_explicit: bool,
    /// Effective `(groupId, artifactId)` exclusions.
    pub exclusions: BTreeSet<(String, String)>,
}

/// Dependency-relevant effective Maven model.
#[derive(Debug, Clone)]
pub struct EffectiveModel {
    /// Effective project coordinate.
    pub coordinate: ArtifactCoordinate,
    /// Effective packaging.
    pub packaging: String,
    /// Effective interpolated properties.
    pub properties: BTreeMap<String, String>,
    /// Effective dependency-management entries.
    pub dependency_management: BTreeMap<ArtifactKey, EffectiveDependency>,
    /// Effective direct dependencies.
    pub dependencies: Vec<EffectiveDependency>,
    /// Effective repositories after parent/profile merging.
    pub repositories: Vec<RemoteRepository>,
    /// Effective relocation, when declared.
    pub relocation: Option<ArtifactCoordinate>,
    /// Repository that supplied this model, if remote.
    pub repository_id: Option<String>,
}
