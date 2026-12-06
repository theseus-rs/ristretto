//! Resolution orchestration from raw POMs through artifact materialization.
//!
//! [`ResolverBuilder`] configures repositories, mirrors, transports, caching, and offline mode.
//! [`ResolutionRequest`] then supplies roots, classpath, activation context, override rules, and
//! artifact selection for one graph. [`Resolver`] exposes both concise resolve/download methods
//! and the individual model-loading, effective-model, graph, and materialization stages.
//!
//! Resolution builds an annotated graph without writing binary artifacts. Materialization is a
//! separate transactional operation, so callers can inspect or lock the selected graph before any
//! download occurs.

mod materializer;
mod model;
mod session;
mod types;

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;

pub use types::{
    ArtifactSelection, Classpath, ConflictPolicy, EffectiveDependency, EffectiveModel, LoadedPom,
    ResolutionRequest, ResolutionRoot,
};

use crate::metadata::RepositoryMetadata;
use crate::{
    ArtifactCoordinate, ArtifactDestination, ArtifactKey, DownloadReport, Error, Mirror,
    RemoteRepository, Resolution, ResolutionContext, ResourceKind, Result, Transport,
    VersionListing,
};
use session::{ResolutionSession, validate_metadata_key, validate_overrides};
use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::sync::{Arc, Mutex};

const SYSTEM_REPOSITORY_ID: &str = "__system";

/// Configures a [`Resolver`].
#[derive(Debug)]
pub struct ResolverBuilder {
    repositories: Vec<RemoteRepository>,
    mirrors: Vec<Mirror>,
    transports: Vec<Arc<dyn Transport>>,
    offline: bool,
    #[cfg(not(target_family = "wasm"))]
    file_cache: Option<crate::FileCache>,
}

impl Default for ResolverBuilder {
    fn default() -> Self {
        let transports: Vec<Arc<dyn Transport>> = vec![
            #[cfg(not(target_family = "wasm"))]
            Arc::new(crate::HttpTransport::default()),
            #[cfg(not(target_family = "wasm"))]
            Arc::new(crate::FileTransport),
        ];
        Self {
            repositories: vec![RemoteRepository::central()],
            mirrors: Vec::new(),
            transports,
            offline: false,
            #[cfg(not(target_family = "wasm"))]
            file_cache: None,
        }
    }
}

impl ResolverBuilder {
    /// Creates a builder with Maven Central and session-only caching.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a repository after those already configured.
    #[must_use]
    pub fn repository(mut self, repository: RemoteRepository) -> Self {
        self.repositories.push(repository);
        self
    }

    /// Replaces the repository list.
    #[must_use]
    pub fn repositories(mut self, repositories: Vec<RemoteRepository>) -> Self {
        self.repositories = repositories;
        self
    }

    /// Adds a mirror selection rule.
    #[must_use]
    pub fn mirror(mut self, mirror: Mirror) -> Self {
        self.mirrors.push(mirror);
        self
    }

    /// Adds or replaces a transport for its supported schemes.
    #[must_use]
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transports.push(transport);
        self
    }

    /// Replaces the registered transport list.
    #[must_use]
    pub fn transports(mut self, transports: Vec<Arc<dyn Transport>>) -> Self {
        self.transports = transports;
        self
    }

    /// Enables or disables offline mode.
    #[must_use]
    pub fn offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    /// Enables an explicit native filesystem cache.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn file_cache(mut self, cache: crate::FileCache) -> Self {
        self.file_cache = Some(cache);
        self
    }

    /// Validates and constructs the resolver.
    ///
    /// # Errors
    ///
    /// Returns an error if no repository or transport is configured.
    pub fn build(self) -> Result<Resolver> {
        if self.repositories.is_empty() {
            return Err(Error::InvalidConfiguration(
                "at least one repository is required".to_string(),
            ));
        }
        if self.transports.is_empty() {
            return Err(Error::InvalidConfiguration(
                "at least one repository transport is required".to_string(),
            ));
        }
        if self
            .repositories
            .iter()
            .chain(self.mirrors.iter().map(|mirror| &mirror.repository))
            .any(|repository| repository.id == SYSTEM_REPOSITORY_ID)
        {
            return Err(Error::InvalidConfiguration(
                ["repository id '", SYSTEM_REPOSITORY_ID, "' is reserved"].concat(),
            ));
        }
        let mut repository_ids = BTreeMap::<&str, &RemoteRepository>::new();
        for repository in self
            .repositories
            .iter()
            .chain(self.mirrors.iter().map(|mirror| &mirror.repository))
        {
            repository.validate()?;
            if let Some(existing) = repository_ids.insert(&repository.id, repository)
                && existing != repository
            {
                return Err(Error::InvalidConfiguration(
                    [
                        "repository id '",
                        &repository.id,
                        "' is configured more than once with different settings",
                    ]
                    .concat(),
                ));
            }
        }
        Ok(Resolver {
            repositories: self.repositories,
            mirrors: self.mirrors,
            transports: self.transports,
            offline: self.offline,
            #[cfg(not(target_family = "wasm"))]
            file_cache: self.file_cache,
            session_cache: Mutex::new(HashMap::new()),
        })
    }
}

/// Asynchronous dependency resolver.
#[derive(Debug)]
pub struct Resolver {
    repositories: Vec<RemoteRepository>,
    mirrors: Vec<Mirror>,
    transports: Vec<Arc<dyn Transport>>,
    offline: bool,
    #[cfg(not(target_family = "wasm"))]
    file_cache: Option<crate::FileCache>,
    session_cache: Mutex<SessionCache>,
}

type SessionCache = HashMap<(String, String), Arc<Vec<u8>>>;

/// Metadata and raw-POM loading stage.
#[derive(Debug, Clone, Copy)]
pub struct ModelLoader<'a> {
    resolver: &'a Resolver,
}

impl ModelLoader<'_> {
    /// Lists repository-provenanced versions.
    ///
    /// # Errors
    ///
    /// Returns transport, metadata-validation, or version-parsing errors.
    pub async fn available_versions(&self, key: &ArtifactKey) -> Result<VersionListing> {
        self.resolver.available_versions(key).await
    }

    /// Selects a concrete version and loads its validated raw POM.
    ///
    /// # Errors
    ///
    /// Returns an error when version selection, transport, parsing, or POM
    /// validation fails.
    pub async fn load(&self, coordinate: &ArtifactCoordinate) -> Result<LoadedPom> {
        let request = ResolutionRequest::new(coordinate.clone());
        let session = ResolutionSession::new(self.resolver, &request);
        let coordinate = session
            .select_coordinate(
                &coordinate.key,
                &coordinate.version,
                &self.resolver.repositories,
                &mut Vec::new(),
            )
            .await?;
        let (project, repository_id) = session
            .fetch_project(&coordinate, &self.resolver.repositories)
            .await?;
        Ok(LoadedPom {
            coordinate,
            project,
            repository_id,
        })
    }
}

/// Effective-model construction stage.
#[derive(Debug, Clone, Copy)]
pub struct EffectiveModelBuilder<'a> {
    resolver: &'a Resolver,
}

impl EffectiveModelBuilder<'_> {
    /// Builds the dependency-relevant effective model for one root.
    ///
    /// # Errors
    ///
    /// Returns an error when the model, its parent, an imported BOM, interpolation,
    /// or profile evaluation is invalid.
    pub async fn build(
        &self,
        root: ResolutionRoot,
        context: ResolutionContext,
    ) -> Result<EffectiveModel> {
        let request = ResolutionRequest {
            roots: vec![root.clone()],
            classpath: Classpath::Runtime,
            context,
            overrides: Vec::new(),
            conflict_policy: ConflictPolicy::NearestFirst,
            transitive_repositories: true,
            artifacts: ArtifactSelection::default(),
        };
        let mut session = ResolutionSession::new(self.resolver, &request);
        let (model, _, _, _) = session.load_root(&root).await?;
        Ok((*model).clone())
    }
}

/// Dependency-graph and conflict-policy stage.
#[derive(Debug, Clone, Copy)]
pub struct DependencyGraphResolver<'a> {
    resolver: &'a Resolver,
}

impl DependencyGraphResolver<'_> {
    /// Resolves an annotated graph without materializing artifacts.
    ///
    /// # Errors
    ///
    /// Returns model-loading, version-selection, policy, or graph-validation errors.
    pub async fn resolve(&self, request: &ResolutionRequest) -> Result<Resolution> {
        self.resolver.resolve(request).await
    }
}

/// Artifact materialization stage.
#[derive(Debug, Clone, Copy)]
pub struct ArtifactMaterializer<'a> {
    resolver: &'a Resolver,
}

impl ArtifactMaterializer<'_> {
    /// Materializes a live resolved graph into a caller-provided transactional store.
    ///
    /// # Errors
    ///
    /// Returns transport, content-verification, cache, or destination errors.
    pub async fn materialize<D>(
        &self,
        resolution: &Resolution,
        destination: &D,
    ) -> Result<DownloadReport<D::Output>>
    where
        D: ArtifactDestination,
        D::Output: 'static,
        D::Transaction: 'static,
    {
        self.resolver.download(resolution, destination).await
    }

    /// Reattaches runtime repositories to a lock and materializes it.
    ///
    /// # Errors
    ///
    /// Returns lock-validation, transport, content-verification, cache, or
    /// destination errors.
    pub async fn materialize_lock<D>(
        &self,
        lock: crate::ResolutionLock,
        repositories: Vec<RemoteRepository>,
        destination: &D,
    ) -> Result<(Resolution, DownloadReport<D::Output>)>
    where
        D: ArtifactDestination,
        D::Output: 'static,
        D::Transaction: 'static,
    {
        let resolution = lock.attach_repositories(repositories)?;
        let report = self.materialize(&resolution, destination).await?;
        Ok((resolution, report))
    }
}

impl Resolver {
    /// Creates a resolver builder.
    #[must_use]
    pub fn builder() -> ResolverBuilder {
        ResolverBuilder::new()
    }

    /// Returns the metadata and POM loading stage.
    #[must_use]
    pub fn model_loader(&self) -> ModelLoader<'_> {
        ModelLoader { resolver: self }
    }

    /// Returns the effective-model construction stage.
    #[must_use]
    pub fn effective_model_builder(&self) -> EffectiveModelBuilder<'_> {
        EffectiveModelBuilder { resolver: self }
    }

    /// Returns the dependency-graph and policy stage.
    #[must_use]
    pub fn graph_resolver(&self) -> DependencyGraphResolver<'_> {
        DependencyGraphResolver { resolver: self }
    }

    /// Returns the artifact materialization stage.
    #[must_use]
    pub fn materializer(&self) -> ArtifactMaterializer<'_> {
        ArtifactMaterializer { resolver: self }
    }

    /// Returns all versions advertised for an artifact.
    ///
    /// # Errors
    ///
    /// Returns an error if transport or metadata parsing fails. A missing metadata file in one
    /// repository is not an error when another repository provides metadata.
    pub async fn available_versions(&self, key: &ArtifactKey) -> Result<VersionListing> {
        let mut listing = VersionListing::default();
        let repositories = self.apply_mirrors(&self.repositories);
        for repository in repositories {
            if !repository.releases.enabled && !repository.snapshots.enabled {
                continue;
            }
            let url = repository.resource_url(&key.metadata_path())?;
            let Some(bytes) = self
                .fetch_small(&repository, &url, ResourceKind::Metadata)
                .await?
            else {
                continue;
            };
            let metadata: RepositoryMetadata =
                quick_xml::de::from_reader(Cursor::new(bytes.as_slice()))?;
            validate_metadata_key(&metadata, key, &url)?;
            listing.merge(&repository, metadata);
        }
        if listing.versions.is_empty() {
            return Err(Error::MetadataNotFound(key.to_string()));
        }
        Ok(listing)
    }

    /// Resolves an annotated graph without downloading selected binary artifacts.
    ///
    /// # Errors
    ///
    /// Returns an error for missing descriptors, invalid effective models, or unsatisfied versions.
    pub async fn resolve(&self, request: &ResolutionRequest) -> Result<Resolution> {
        if request.roots.is_empty() {
            return Err(Error::InvalidConfiguration(
                "at least one resolution root is required".to_string(),
            ));
        }
        validate_overrides(&request.overrides)?;
        let mut session = ResolutionSession::new(self, request);
        match request.conflict_policy {
            ConflictPolicy::NearestFirst => session.resolve().await,
        }
    }
}
