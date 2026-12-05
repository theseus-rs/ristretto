#[cfg(not(target_family = "wasm"))]
use super::SYSTEM_REPOSITORY_ID;
use super::{EffectiveDependency, EffectiveModel, ResolutionRequest, ResolutionRoot, Resolver};
#[cfg(not(target_family = "wasm"))]
use crate::ChecksumPolicy;
use crate::metadata::RepositoryMetadata;
use crate::{
    ArtifactCoordinate, ArtifactKey, DependencyEdge, DependencyNode, Error, NodeId, NodeStatus,
    OverrideAction, OverrideRule, RemoteRepository, Resolution, ResolutionEvent, ResolvedArtifact,
    ResourceKind, Result, Version, VersionListing, VersionSpec,
};
use ristretto_pom::{DependencyScope, Project};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Cursor;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use url::Url;

#[derive(Debug)]
pub(super) struct ResolutionSession<'a> {
    pub(super) resolver: &'a Resolver,
    pub(super) request: &'a ResolutionRequest,
    pub(super) model_cache: BTreeMap<ArtifactCoordinate, Arc<EffectiveModel>>,
    pub(super) forced_versions: BTreeMap<ArtifactKey, Version>,
}

impl<'a> ResolutionSession<'a> {
    pub(super) fn new(resolver: &'a Resolver, request: &'a ResolutionRequest) -> Self {
        Self {
            resolver,
            request,
            model_cache: BTreeMap::new(),
            forced_versions: BTreeMap::new(),
        }
    }

    pub(super) async fn resolve(&mut self) -> Result<Resolution> {
        let mut attempted_selections = Vec::new();
        loop {
            match self.resolve_pass().await? {
                ResolutionPass::Complete(resolution) => return Ok(resolution),
                ResolutionPass::Restart { artifact, versions } => {
                    let restart = (artifact, versions);
                    let state = (&mut attempted_selections, &self.forced_versions);
                    record_selection_attempt(state, restart)?;
                }
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "breadth-first graph collection keeps mediation state and annotation updates together"
    )]
    async fn resolve_pass(&mut self) -> Result<ResolutionPass> {
        let mut resolution = Resolution {
            roots: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            artifacts: Vec::new(),
            repositories: self.resolver.apply_mirrors(&self.resolver.repositories),
            diagnostics: Vec::new(),
            repository_fallback: true,
        };
        let mut queue = VecDeque::new();
        let mut selected = BTreeMap::<ArtifactKey, NodeId>::new();
        let mut selected_versions = BTreeMap::<ArtifactKey, Version>::new();
        let mut fixed_root_keys = BTreeSet::<ArtifactKey>::new();
        let mut range_constraints = BTreeMap::<ArtifactKey, Vec<(String, VersionSpec)>>::new();
        let mut constraint_repositories = BTreeMap::<ArtifactKey, Vec<RemoteRepository>>::new();
        for root in &self.request.roots {
            let (model, include_artifact, local_project, selected_root) =
                self.load_root(root).await?;
            let node_id = NodeId(resolution.nodes.len());
            let requested_root = match root {
                ResolutionRoot::Artifact(coordinate) => Some(coordinate.clone()),
                ResolutionRoot::ProjectBytes { .. } => Some(model.coordinate.clone()),
                #[cfg(not(target_family = "wasm"))]
                ResolutionRoot::ProjectFile(_) => Some(model.coordinate.clone()),
            };
            let mut root_events = Vec::new();
            if let Some(requested) = &requested_root
                && requested.version != selected_root.version
            {
                root_events.push(ResolutionEvent::VersionSelected {
                    specification: requested.version.clone(),
                    selected: selected_root.version.clone(),
                });
            }
            if selected_root != model.coordinate {
                root_events.push(ResolutionEvent::Relocated {
                    from: selected_root.clone(),
                    to: model.coordinate.clone(),
                });
            }
            let selection_keys = vec![selected_root.key.clone(), model.coordinate.key.clone()];
            let winner = selection_keys
                .iter()
                .find_map(|key| selected.get(key).copied());
            if let Some(winner) = winner {
                root_events.push(ResolutionEvent::Mediated { winner });
            } else {
                for key in selection_keys {
                    let version = if key == selected_root.key {
                        &selected_root.version
                    } else {
                        &model.coordinate.version
                    };
                    selected.insert(key.clone(), node_id);
                    selected_versions.insert(key, Version::new(version));
                }
            }
            if let ResolutionRoot::Artifact(requested) = root {
                let specification: VersionSpec = requested.version.parse()?;
                if matches!(specification, VersionSpec::Ranges(_)) {
                    range_constraints
                        .entry(requested.key.clone())
                        .or_default()
                        .push((requested.version.clone(), specification));
                    retain_repositories(
                        constraint_repositories
                            .entry(requested.key.clone())
                            .or_default(),
                        &self.resolver.repositories,
                    );
                } else if winner.is_none() && specification.exact().is_some() {
                    fixed_root_keys.insert(requested.key.clone());
                }
            }
            resolution.roots.push(node_id);
            resolution.nodes.push(DependencyNode {
                id: node_id,
                coordinate: model.coordinate.clone(),
                requested: requested_root,
                scope: DependencyScope::Compile,
                optional: false,
                depth: 0,
                status: winner.map_or(NodeStatus::Selected, |winner| NodeStatus::Conflict {
                    winner,
                }),
                events: root_events,
                repository_id: model.repository_id.clone(),
            });
            if winner.is_none() && include_artifact {
                let artifacts = self
                    .artifacts_for(node_id, &model, &resolution.repositories)
                    .await?;
                if let Some(repository_id) = artifacts
                    .first()
                    .map(|artifact| artifact.repository_id.clone())
                    && let Some(node) = resolution.nodes.get_mut(node_id.0)
                {
                    node.repository_id = Some(repository_id);
                }
                resolution.artifacts.extend(artifacts);
            }
            let repositories = if local_project || self.request.transitive_repositories {
                self.repositories_with_declared(&resolution.repositories, &model.repositories)
            } else {
                self.resolver.apply_mirrors(&resolution.repositories)
            };
            retain_repositories(&mut resolution.repositories, &repositories);
            if winner.is_none() {
                for dependency in &model.dependencies {
                    queue.push_back(PendingDependency {
                        parent: node_id,
                        dependency: dependency.clone(),
                        depth: 1,
                        parent_scope: DependencyScope::Compile,
                        exclusions: BTreeSet::new(),
                        ancestry: vec![model.coordinate.clone()],
                        repositories: repositories.clone(),
                        override_eligible: !local_project,
                        management: model.dependency_management.clone(),
                    });
                }
            }
        }

        while let Some(pending) = queue.pop_front() {
            let excluded_by_parent =
                exclusion_matches(&pending.exclusions, &pending.dependency.key);
            let mut dependency = pending.dependency.clone();
            let requested = dependency.version.as_ref().and_then(|version| {
                ArtifactCoordinate::from_key(dependency.key.clone(), version.clone()).ok()
            });
            let mut events = Vec::new();
            if pending.depth > 1
                && let Some(managed) = pending.management.get(&dependency.key)
            {
                if let Some(version) = &managed.version {
                    events.push(ResolutionEvent::Managed {
                        requested: dependency.version.clone(),
                        selected: version.clone(),
                    });
                    dependency.version = Some(version.clone());
                }
                if managed.scope_explicit {
                    dependency.scope = managed.scope;
                }
                if managed.optional_explicit {
                    dependency.optional = managed.optional;
                }
                dependency.exclusions.extend(managed.exclusions.clone());
            }
            let scope = if pending.depth == 1 || !pending.override_eligible {
                dependency.scope
            } else {
                let Some(scope) = derive_scope(pending.parent_scope, dependency.scope) else {
                    continue;
                };
                scope
            };
            if !self.request.classpath.includes(scope) {
                continue;
            }
            if excluded_by_parent {
                let coordinate = ArtifactCoordinate::from_key(
                    dependency.key.clone(),
                    dependency
                        .version
                        .clone()
                        .unwrap_or_else(|| "*".to_string()),
                )?;
                let node_id = NodeId(resolution.nodes.len());
                resolution.edges.push(DependencyEdge {
                    from: pending.parent,
                    to: node_id,
                });
                resolution.nodes.push(DependencyNode {
                    id: node_id,
                    coordinate,
                    requested,
                    scope,
                    optional: dependency.optional,
                    depth: pending.depth,
                    status: NodeStatus::Excluded,
                    events,
                    repository_id: None,
                });
                continue;
            }
            if pending.override_eligible
                && let Some(rule) = matching_override(&self.request.overrides, &dependency.key)
            {
                match &rule.action {
                    OverrideAction::ForceVersion(version) => {
                        dependency.version = Some(version.to_string());
                        events.push(ResolutionEvent::Override {
                            action: ["forced version ", version.as_str()].concat(),
                        });
                    }
                    OverrideAction::Replace(coordinate) => {
                        dependency.key = coordinate.key.clone();
                        dependency.version = Some(coordinate.version.clone());
                        events.push(ResolutionEvent::Override {
                            action: format!("replaced with {coordinate}"),
                        });
                    }
                    OverrideAction::Exclude => {
                        let coordinate = ArtifactCoordinate::from_key(
                            dependency.key.clone(),
                            dependency
                                .version
                                .clone()
                                .unwrap_or_else(|| "*".to_string()),
                        )?;
                        let node_id = NodeId(resolution.nodes.len());
                        events.push(ResolutionEvent::Override {
                            action: "excluded".to_string(),
                        });
                        resolution.edges.push(DependencyEdge {
                            from: pending.parent,
                            to: node_id,
                        });
                        resolution.nodes.push(DependencyNode {
                            id: node_id,
                            coordinate,
                            requested,
                            scope,
                            optional: dependency.optional,
                            depth: pending.depth,
                            status: NodeStatus::OverriddenOut,
                            events,
                            repository_id: None,
                        });
                        continue;
                    }
                }
            }
            let Some(specification) = dependency.version.clone() else {
                let parent = graph_node_coordinate(&resolution, pending.parent)?;
                return Err(Error::Model {
                    coordinate: parent,
                    message: format!("dependency {} has no managed version", dependency.key),
                });
            };
            if scope == DependencyScope::System {
                if pending.override_eligible {
                    let parent = graph_node_coordinate(&resolution, pending.parent)?;
                    return Err(Error::Model {
                        coordinate: parent,
                        message: format!(
                            "repository POM declares system-scoped dependency {}",
                            dependency.key
                        ),
                    });
                }
                #[cfg(target_family = "wasm")]
                return Err(Error::UnsupportedTransport("file".to_string()));
                #[cfg(not(target_family = "wasm"))]
                {
                    let specification_value: VersionSpec = specification.parse()?;
                    let parent_coordinate = graph_node_coordinate(&resolution, pending.parent)?;
                    let version = specification_value.exact().ok_or_else(|| Error::Model {
                        coordinate: parent_coordinate,
                        message: format!(
                            "system dependency {} must use an exact version",
                            dependency.key
                        ),
                    })?;
                    let coordinate =
                        ArtifactCoordinate::from_key(dependency.key.clone(), version.to_string())?;
                    let system_path = required_system_path(&dependency, &coordinate)?;
                    let mut path = std::path::PathBuf::from(system_path);
                    if path.is_relative() {
                        let base =
                            self.request
                                .context
                                .base_directory
                                .as_ref()
                                .ok_or_else(|| Error::Model {
                                    coordinate: coordinate.clone(),
                                    message: [
                                        "relative systemPath '",
                                        system_path,
                                        "' has no base directory",
                                    ]
                                    .concat(),
                                })?;
                        path = base.join(path);
                    }
                    if !path.is_file() {
                        return Err(Error::Model {
                            coordinate: coordinate.clone(),
                            message: format!("systemPath '{}' is not a file", path.display()),
                        });
                    }
                    let url = system_file_url(&path, &coordinate)?;
                    let node_id = NodeId(resolution.nodes.len());
                    let mut node = DependencyNode {
                        id: node_id,
                        coordinate: coordinate.clone(),
                        requested,
                        scope,
                        optional: dependency.optional,
                        depth: pending.depth,
                        status: NodeStatus::Selected,
                        events,
                        repository_id: Some(SYSTEM_REPOSITORY_ID.to_string()),
                    };
                    resolution.edges.push(DependencyEdge {
                        from: pending.parent,
                        to: node_id,
                    });
                    if let Some(winner) = selected.get(&coordinate.key).copied() {
                        node.status = NodeStatus::Conflict { winner };
                        node.events.push(ResolutionEvent::Mediated { winner });
                    } else {
                        selected.insert(coordinate.key.clone(), node_id);
                        selected_versions
                            .insert(coordinate.key.clone(), Version::new(&coordinate.version));
                        let repository = system_repository()?;
                        if !resolution
                            .repositories
                            .iter()
                            .any(|known| known.id == repository.id)
                        {
                            resolution.repositories.push(repository);
                        }
                        if self.request.artifacts.main_artifacts {
                            resolution.artifacts.push(ResolvedArtifact {
                                node: node_id,
                                coordinate,
                                file_version: version.to_string(),
                                repository_id: SYSTEM_REPOSITORY_ID.to_string(),
                                url: url.to_string(),
                            });
                        }
                    }
                    resolution.nodes.push(node);
                    continue;
                }
            }
            let specification_value: VersionSpec = specification.parse()?;
            if dependency.optional && pending.override_eligible {
                let coordinate = ArtifactCoordinate::from_key(
                    dependency.key.clone(),
                    specification_value.to_string(),
                )?;
                let node_id = NodeId(resolution.nodes.len());
                resolution.edges.push(DependencyEdge {
                    from: pending.parent,
                    to: node_id,
                });
                resolution.nodes.push(DependencyNode {
                    id: node_id,
                    coordinate,
                    requested,
                    scope,
                    optional: true,
                    depth: pending.depth,
                    status: NodeStatus::Optional,
                    events,
                    repository_id: None,
                });
                continue;
            }
            if matches!(specification_value, VersionSpec::Ranges(_)) {
                let constraints = range_constraints.entry(dependency.key.clone()).or_default();
                if !constraints.iter().any(|(known, _)| known == &specification) {
                    constraints.push((specification.clone(), specification_value.clone()));
                }
                let repositories = constraint_repositories
                    .entry(dependency.key.clone())
                    .or_default();
                retain_repositories(repositories, &pending.repositories);
            }
            let coordinate = if let Some(version) = self.forced_versions.get(&dependency.key) {
                events.push(ResolutionEvent::VersionSelected {
                    specification: specification.clone(),
                    selected: version.to_string(),
                });
                ArtifactCoordinate::from_key(dependency.key.clone(), version.to_string())?
            } else if specification_value.exact().is_none()
                && let Some(winner) = selected.get(&dependency.key)
                && let Some(winner) = resolution.nodes.get(winner.0)
            {
                events.push(ResolutionEvent::VersionSelected {
                    specification: specification.clone(),
                    selected: winner.coordinate.version.clone(),
                });
                coordinate_with_version(&dependency.key, &winner.coordinate.version)?
            } else {
                self.select_coordinate(
                    &dependency.key,
                    &specification,
                    &pending.repositories,
                    &mut events,
                )
                .await?
            };
            let node_id = NodeId(resolution.nodes.len());
            let mut node = DependencyNode {
                id: node_id,
                coordinate: coordinate.clone(),
                requested,
                scope,
                optional: dependency.optional,
                depth: pending.depth,
                status: NodeStatus::Selected,
                events,
                repository_id: None,
            };
            resolution.edges.push(DependencyEdge {
                from: pending.parent,
                to: node_id,
            });
            if pending.ancestry.contains(&coordinate) {
                node.status = NodeStatus::Cycle;
                resolution.nodes.push(node);
                continue;
            }
            if let Some(winner) = selected.get(&coordinate.key).copied() {
                node.status = NodeStatus::Conflict { winner };
                node.events.push(ResolutionEvent::Mediated { winner });
                resolution.nodes.push(node);
                continue;
            }

            let model = self
                .effective_model(
                    &coordinate,
                    &pending.repositories,
                    &mut pending.ancestry.clone(),
                )
                .await?;
            if let Some(relocated) = &model.relocation {
                node.events.push(ResolutionEvent::Relocated {
                    from: coordinate.clone(),
                    to: relocated.clone(),
                });
                node.coordinate = relocated.clone();
            }
            node.repository_id = model.repository_id.clone();
            if let Some(winner) = selected.get(&node.coordinate.key).copied() {
                node.status = NodeStatus::Conflict { winner };
                node.events.push(ResolutionEvent::Mediated { winner });
                resolution.nodes.push(node);
                continue;
            }
            selected.insert(coordinate.key.clone(), node_id);
            selected.insert(node.coordinate.key.clone(), node_id);
            selected_versions.insert(coordinate.key.clone(), Version::new(&coordinate.version));
            if node.coordinate.key != coordinate.key {
                selected_versions.insert(
                    node.coordinate.key.clone(),
                    Version::new(&node.coordinate.version),
                );
            }
            resolution.nodes.push(node);
            resolution.artifacts.extend(
                self.artifacts_for(node_id, &model, &pending.repositories)
                    .await?,
            );
            let mut exclusions = pending.exclusions;
            exclusions.extend(dependency.exclusions);
            let mut ancestry = pending.ancestry;
            ancestry.push(model.coordinate.clone());
            let repositories = self.repositories_for_model(&pending.repositories, &model);
            retain_repositories(&mut resolution.repositories, &repositories);
            for child in &model.dependencies {
                queue.push_back(PendingDependency {
                    parent: node_id,
                    dependency: child.clone(),
                    depth: pending.depth + 1,
                    parent_scope: scope,
                    exclusions: exclusions.clone(),
                    ancestry: ancestry.clone(),
                    repositories: repositories.clone(),
                    override_eligible: true,
                    management: pending.management.clone(),
                });
            }
        }
        for (key, constraints) in range_constraints {
            let selected_version =
                selected_constraint_version(&selected, &selected_versions, &key)?;
            if constraints
                .iter()
                .all(|(_, constraint)| constraint.matches(&selected_version))
            {
                continue;
            }
            let versions = constraints
                .iter()
                .map(|(text, _)| text.clone())
                .collect::<Vec<_>>();
            if fixed_root_keys.contains(&key) {
                return Err(Error::VersionConflict {
                    artifact: key.to_string(),
                    versions,
                });
            }
            let repositories = constraint_repositories
                .get(&key)
                .map_or_default(Vec::as_slice);
            let candidate = self
                .select_version_matching_all(&key, &constraints, repositories)
                .await?
                .ok_or_else(|| Error::VersionConflict {
                    artifact: key.to_string(),
                    versions: versions.clone(),
                })?;
            self.forced_versions.insert(key.clone(), candidate);
            return Ok(ResolutionPass::Restart {
                artifact: key.to_string(),
                versions,
            });
        }
        Ok(ResolutionPass::Complete(resolution))
    }

    pub(super) async fn load_root(
        &mut self,
        root: &ResolutionRoot,
    ) -> Result<(Arc<EffectiveModel>, bool, bool, ArtifactCoordinate)> {
        match root {
            ResolutionRoot::Artifact(coordinate) => {
                let selected_coordinate =
                    if let Some(version) = self.forced_versions.get(&coordinate.key) {
                        ArtifactCoordinate::from_key(coordinate.key.clone(), version.to_string())?
                    } else {
                        self.select_coordinate(
                            &coordinate.key,
                            &coordinate.version,
                            &self.resolver.repositories,
                            &mut Vec::new(),
                        )
                        .await?
                    };
                let model = self
                    .effective_model(
                        &selected_coordinate,
                        &self.resolver.repositories,
                        &mut Vec::new(),
                    )
                    .await?;
                Ok((model, true, false, selected_coordinate))
            }
            ResolutionRoot::ProjectBytes {
                bytes,
                include_artifact,
            } => {
                let project = Project::from_reader(Cursor::new(bytes))?;
                let model = self
                    .build_effective_model(
                        project,
                        None,
                        None,
                        &self.resolver.repositories,
                        &mut Vec::new(),
                    )
                    .await?;
                let coordinate = model.coordinate.clone();
                Ok((Arc::new(model), *include_artifact, true, coordinate))
            }
            #[cfg(not(target_family = "wasm"))]
            ResolutionRoot::ProjectFile(path) => {
                let bytes = tokio::fs::read(path).await?;
                let project = Project::from_reader(Cursor::new(bytes))?;
                let mut context = self.request.context.clone();
                context.base_directory = path.parent().map(std::path::Path::to_path_buf);
                let model = self
                    .build_effective_model_with_context(
                        project,
                        None,
                        None,
                        &self.resolver.repositories,
                        &mut Vec::new(),
                        &context,
                    )
                    .await?;
                let coordinate = model.coordinate.clone();
                Ok((Arc::new(model), false, true, coordinate))
            }
        }
    }

    pub(super) async fn fetch_project(
        &self,
        coordinate: &ArtifactCoordinate,
        repositories: &[RemoteRepository],
    ) -> Result<(Project, String)> {
        let repositories = self.resolver.apply_mirrors(repositories);
        for repository in repositories {
            if !repository.accepts_version(&coordinate.version) {
                continue;
            }
            let file_version = self
                .snapshot_file_version(coordinate, &repository, "pom", None)
                .await?;
            let path = coordinate.pom_path_with_version(&file_version);
            let url = repository.resource_url(&path)?;
            if let Some(bytes) = self
                .resolver
                .fetch_small(&repository, &url, ResourceKind::Pom)
                .await?
            {
                let project =
                    Project::from_reader(Cursor::new(bytes)).map_err(|error| Error::Model {
                        coordinate: coordinate.clone(),
                        message: error.to_string(),
                    })?;
                return Ok((project, repository.id));
            }
        }
        Err(Error::ArtifactNotFound(coordinate.clone()))
    }

    pub(super) async fn select_coordinate(
        &self,
        key: &ArtifactKey,
        specification: &str,
        repositories: &[RemoteRepository],
        events: &mut Vec<ResolutionEvent>,
    ) -> Result<ArtifactCoordinate> {
        let specification_value: VersionSpec = specification.parse()?;
        if let Some(version) = specification_value.exact() {
            return ArtifactCoordinate::from_key(key.clone(), version.to_string());
        }
        let mut listing = VersionListing::default();
        for repository in self.resolver.apply_mirrors(repositories) {
            if !repository.releases.enabled && !repository.snapshots.enabled {
                continue;
            }
            let url = repository.resource_url(&key.metadata_path())?;
            let Some(bytes) = self
                .resolver
                .fetch_small(&repository, &url, ResourceKind::Metadata)
                .await?
            else {
                continue;
            };
            let metadata: RepositoryMetadata = quick_xml::de::from_reader(Cursor::new(bytes))?;
            validate_metadata_key(&metadata, key, &url)?;
            listing.merge(&repository, metadata);
        }
        let selected =
            listing
                .select(&specification_value)
                .ok_or_else(|| Error::VersionConflict {
                    artifact: key.to_string(),
                    versions: vec![specification.to_string()],
                })?;
        events.push(ResolutionEvent::VersionSelected {
            specification: specification.to_string(),
            selected: selected.to_string(),
        });
        ArtifactCoordinate::from_key(key.clone(), selected.to_string())
    }

    pub(super) async fn select_version_matching_all(
        &self,
        key: &ArtifactKey,
        constraints: &[(String, VersionSpec)],
        repositories: &[RemoteRepository],
    ) -> Result<Option<Version>> {
        let mut listing = VersionListing::default();
        for repository in self.resolver.apply_mirrors(repositories) {
            if !repository.releases.enabled && !repository.snapshots.enabled {
                continue;
            }
            let url = repository.resource_url(&key.metadata_path())?;
            let Some(bytes) = self
                .resolver
                .fetch_small(&repository, &url, ResourceKind::Metadata)
                .await?
            else {
                continue;
            };
            let metadata: RepositoryMetadata = quick_xml::de::from_reader(Cursor::new(bytes))?;
            validate_metadata_key(&metadata, key, &url)?;
            listing.merge(&repository, metadata);
        }
        Ok(listing
            .versions
            .iter()
            .rev()
            .find(|available| {
                constraints
                    .iter()
                    .all(|(_, constraint)| constraint.matches(&available.version))
            })
            .map(|available| available.version.clone()))
    }

    async fn snapshot_file_version(
        &self,
        coordinate: &ArtifactCoordinate,
        repository: &RemoteRepository,
        extension: &str,
        classifier: Option<&str>,
    ) -> Result<String> {
        self.resolver
            .snapshot_file_version(coordinate, repository, extension, classifier)
            .await
    }

    pub(super) async fn artifacts_for(
        &self,
        node: NodeId,
        model: &EffectiveModel,
        repositories: &[RemoteRepository],
    ) -> Result<Vec<ResolvedArtifact>> {
        let repositories = self.resolver.apply_mirrors(repositories);
        let repository = model.repository_id.as_ref().map_or_else(
            || {
                repositories
                    .iter()
                    .find(|repository| repository.accepts_version(&model.coordinate.version))
            },
            |repository_id| {
                repositories
                    .iter()
                    .find(|repository| &repository.id == repository_id)
            },
        );
        let Some(repository) = repository else {
            return Ok(Vec::new());
        };
        let mut selections = Vec::new();
        if self.request.artifacts.main_artifacts && model.packaging != "pom" {
            selections.push(model.coordinate.key.clone());
        }
        if self.request.artifacts.poms {
            let key = selected_artifact_key(&model.coordinate, "pom", None)?;
            if !selections.contains(&key) {
                selections.push(key);
            }
        }
        for (classifier, extension) in &self.request.artifacts.attachments {
            let key =
                selected_artifact_key(&model.coordinate, extension, Some(classifier.as_str()))?;
            if !selections.contains(&key) {
                selections.push(key);
            }
        }
        let mut artifacts = Vec::new();
        for key in selections {
            let coordinate = ArtifactCoordinate::from_key(key, model.coordinate.version.clone())?;
            let file_version = self
                .snapshot_file_version(
                    &coordinate,
                    repository,
                    &coordinate.key.extension,
                    coordinate.key.classifier.as_deref(),
                )
                .await?;
            let path = coordinate.artifact_path_with_version(&file_version);
            artifacts.push(ResolvedArtifact {
                node,
                coordinate,
                file_version,
                repository_id: repository.id.clone(),
                url: repository.resource_url(&path)?,
            });
        }
        Ok(artifacts)
    }

    fn repositories_for_model(
        &self,
        current: &[RemoteRepository],
        model: &EffectiveModel,
    ) -> Vec<RemoteRepository> {
        if self.request.transitive_repositories {
            self.repositories_with_declared(current, &model.repositories)
        } else {
            self.resolver.apply_mirrors(current)
        }
    }

    pub(super) fn repositories_with_declared(
        &self,
        current: &[RemoteRepository],
        declared: &[RemoteRepository],
    ) -> Vec<RemoteRepository> {
        let mut repositories = self.resolver.apply_mirrors(current);
        for mut repository in self.resolver.apply_mirrors(declared) {
            if repositories
                .iter()
                .any(|known| known.id == repository.id && known.url == repository.url)
            {
                // Keep caller-supplied credentials and proxy state for the
                // same logical repository.
                continue;
            }
            if repositories
                .iter()
                .any(|known| same_repository_settings(known, &repository))
            {
                continue;
            }
            if repositories.iter().any(|known| known.id == repository.id) {
                // Artifact provenance must identify one concrete repository.
                // Preserve both same-id declarations under a deterministic,
                // credential-free internal alias instead of silently binding a
                // downloaded artifact to the wrong URL.
                let original_id = repository.id.clone();
                let mut suffix = 1u64;
                loop {
                    let candidate = format!("{original_id}~declared-{suffix}");
                    if !repositories.iter().any(|known| known.id == candidate) {
                        repository.id = candidate;
                        break;
                    }
                    suffix = suffix.saturating_add(1);
                }
            }
            repositories.push(repository);
        }
        repositories
    }
}

enum ResolutionPass {
    Complete(Resolution),
    Restart {
        artifact: String,
        versions: Vec<String>,
    },
}

#[derive(Debug, Clone)]
struct PendingDependency {
    parent: NodeId,
    dependency: EffectiveDependency,
    depth: usize,
    parent_scope: DependencyScope,
    exclusions: BTreeSet<(String, String)>,
    ancestry: Vec<ArtifactCoordinate>,
    repositories: Vec<RemoteRepository>,
    override_eligible: bool,
    management: BTreeMap<ArtifactKey, EffectiveDependency>,
}

pub(super) fn retain_repositories(
    destination: &mut Vec<RemoteRepository>,
    repositories: &[RemoteRepository],
) {
    for repository in repositories {
        if !destination.iter().any(|known| known.id == repository.id) {
            destination.push(repository.clone());
        }
    }
}

pub(super) fn same_repository_settings(left: &RemoteRepository, right: &RemoteRepository) -> bool {
    left.url == right.url
        && left.releases == right.releases
        && left.snapshots == right.snapshots
        && left.authentication == right.authentication
        && left.proxy == right.proxy
}

fn graph_node_coordinate(resolution: &Resolution, node: NodeId) -> Result<ArtifactCoordinate> {
    resolution
        .nodes
        .get(node.0)
        .map(|node| node.coordinate.clone())
        .ok_or_else(|| Error::InvalidConfiguration(format!("missing graph node {}", node.0)))
}

fn coordinate_with_version(key: &ArtifactKey, version: &str) -> Result<ArtifactCoordinate> {
    ArtifactCoordinate::from_key(key.clone(), version)
}

pub(super) fn record_selection_attempt(
    state: (
        &mut Vec<BTreeMap<ArtifactKey, Version>>,
        &BTreeMap<ArtifactKey, Version>,
    ),
    restart: (String, Vec<String>),
) -> Result<()> {
    let (attempted, selected) = state;
    if attempted.contains(selected) {
        let (artifact, versions) = restart;
        Err(Error::VersionConflict { artifact, versions })
    } else {
        attempted.push(selected.clone());
        Ok(())
    }
}

pub(super) fn selected_constraint_version(
    selected: &BTreeMap<ArtifactKey, NodeId>,
    versions: &BTreeMap<ArtifactKey, Version>,
    key: &ArtifactKey,
) -> Result<Version> {
    let winner = selected.get(key).copied().ok_or_else(|| {
        Error::InvalidConfiguration(format!(
            "missing selected graph node for constrained artifact {key}"
        ))
    })?;
    let version = versions.get(key).cloned().ok_or_else(|| {
        Error::InvalidConfiguration(format!(
            "missing selected version for graph node {}",
            winner.0
        ))
    })?;
    Ok(version)
}

pub(super) fn selected_artifact_key(
    coordinate: &ArtifactCoordinate,
    extension: &str,
    classifier: Option<&str>,
) -> Result<ArtifactKey> {
    let key = ArtifactKey::new(&coordinate.key.group_id, &coordinate.key.artifact_id)?
        .with_extension(extension)?;
    match classifier {
        Some(classifier) => key.with_classifier(classifier),
        None => Ok(key),
    }
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn required_system_path<'a>(
    dependency: &'a EffectiveDependency,
    coordinate: &ArtifactCoordinate,
) -> Result<&'a str> {
    dependency
        .system_path
        .as_deref()
        .ok_or_else(|| Error::Model {
            coordinate: coordinate.clone(),
            message: "system dependency has no systemPath".to_string(),
        })
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn system_file_url(
    path: &std::path::Path,
    coordinate: &ArtifactCoordinate,
) -> Result<Url> {
    Url::from_file_path(path).map_err(|()| Error::Model {
        coordinate: coordinate.clone(),
        message: format!(
            "systemPath '{}' could not be converted to a file URL",
            path.display()
        ),
    })
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn system_repository() -> Result<RemoteRepository> {
    let mut repository = RemoteRepository::new(SYSTEM_REPOSITORY_ID, "file:///")?;
    repository.releases.checksum = ChecksumPolicy::Ignore;
    repository.snapshots.checksum = ChecksumPolicy::Ignore;
    Ok(repository)
}

pub(super) fn derive_scope(
    parent: DependencyScope,
    child: DependencyScope,
) -> Option<DependencyScope> {
    use DependencyScope::{Compile, Runtime};
    match (parent, child) {
        (Compile, Compile) => Some(Compile),
        (Compile, Runtime) | (Runtime, Compile | Runtime) => Some(Runtime),
        _ => None,
    }
}

pub(super) fn matching_override<'a>(
    rules: &'a [OverrideRule],
    key: &ArtifactKey,
) -> Option<&'a OverrideRule> {
    rules
        .iter()
        .filter(|rule| rule.matcher.matches(key))
        .max_by_key(|rule| rule.matcher.specificity())
}

pub(super) fn exclusion_matches(
    exclusions: &BTreeSet<(String, String)>,
    key: &ArtifactKey,
) -> bool {
    exclusions.iter().any(|(group_id, artifact_id)| {
        (group_id == "*" || group_id == &key.group_id)
            && (artifact_id == "*" || artifact_id == &key.artifact_id)
    })
}

pub(super) fn validate_overrides(rules: &[OverrideRule]) -> Result<()> {
    for (index, left) in rules.iter().enumerate() {
        for right in rules.iter().skip(index + 1) {
            if left.matcher == right.matcher {
                return Err(Error::InvalidConfiguration(
                    [
                        "duplicate override matcher for ",
                        &left.matcher.group_id,
                        ":",
                        &left.matcher.artifact_id,
                    ]
                    .concat(),
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_metadata_key(
    metadata: &RepositoryMetadata,
    key: &ArtifactKey,
    url: &str,
) -> Result<()> {
    if metadata.matches_key(key) {
        Ok(())
    } else {
        Err(Error::Transport {
            url: url.to_string(),
            message: format!("metadata coordinates do not match requested artifact {key}"),
        })
    }
}
