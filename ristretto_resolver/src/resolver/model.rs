use super::session::{ResolutionSession, exclusion_matches};
use super::{EffectiveDependency, EffectiveModel};
use crate::{
    ArtifactCoordinate, ArtifactKey, BoxFuture, ChecksumPolicy, Error, RemoteRepository,
    ResolutionContext, Result, UpdatePolicy, Version, VersionSpec,
};
use fancy_regex::RegexBuilder;
use ristretto_pom::{Activation, Dependencies, Dependency, DependencyScope, Project};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(target_family = "wasm"))]
use std::io::Cursor;
use std::sync::Arc;

impl ResolutionSession<'_> {
    pub(super) fn effective_model<'b>(
        &'b mut self,
        coordinate: &'b ArtifactCoordinate,
        repositories: &'b [RemoteRepository],
        stack: &'b mut Vec<ArtifactCoordinate>,
    ) -> BoxFuture<'b, Result<Arc<EffectiveModel>>> {
        Box::pin(async move {
            if let Some(model) = self.model_cache.get(coordinate) {
                return Ok(model.clone());
            }
            if stack.contains(coordinate) {
                return Err(Error::Cycle(format!(
                    "{} -> {coordinate}",
                    stack
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" -> ")
                )));
            }
            stack.push(coordinate.clone());
            let (project, repository_id) = self.fetch_project(coordinate, repositories).await?;
            let mut model = self
                .build_effective_model(
                    project,
                    Some(repository_id),
                    Some(coordinate.clone()),
                    repositories,
                    stack,
                )
                .await?;
            if !same_gav(&model.coordinate, coordinate) {
                return Err(Error::Model {
                    coordinate: coordinate.clone(),
                    message: format!(
                        "repository POM declares {}, which does not match the requested coordinate",
                        model.coordinate
                    ),
                });
            }
            if let Some(relocated) = model.relocation.clone()
                && relocated != model.coordinate
            {
                let mut relocated_model = (*self
                    .effective_model(&relocated, repositories, stack)
                    .await?)
                    .clone();
                relocated_model.relocation = Some(relocated_model.coordinate.clone());
                model = relocated_model;
            }
            drop(stack.pop());
            let model = Arc::new(model);
            self.model_cache.insert(coordinate.clone(), model.clone());
            Ok(model)
        })
    }

    pub(super) fn build_effective_model<'b>(
        &'b mut self,
        project: Project,
        repository_id: Option<String>,
        expected_coordinate: Option<ArtifactCoordinate>,
        repositories: &'b [RemoteRepository],
        stack: &'b mut Vec<ArtifactCoordinate>,
    ) -> BoxFuture<'b, Result<EffectiveModel>> {
        let mut context = self.request.context.clone();
        if repository_id.is_some() {
            context.base_directory = None;
        }
        Box::pin(async move {
            self.build_effective_model_with_context(
                project,
                repository_id,
                expected_coordinate,
                repositories,
                stack,
                &context,
            )
            .await
        })
    }

    /// Resolves a declared parent, preferring a matching local POM when available.
    async fn resolve_parent_model(
        &mut self,
        project: &Project,
        repositories: &[RemoteRepository],
        stack: &mut Vec<ArtifactCoordinate>,
        context: &ResolutionContext,
    ) -> Result<Option<Arc<EffectiveModel>>> {
        let Some(parent) = &project.parent else {
            return Ok(None);
        };
        let mut initial_properties = project.properties.clone();
        initial_properties.extend(context.properties.clone());
        let group = interpolate(&parent.group_id, &initial_properties, context)?;
        let artifact = interpolate(&parent.artifact_id, &initial_properties, context)?;
        let version = interpolate(&parent.version, &initial_properties, context)?;
        let parent_key = ArtifactKey::new(group, artifact)?.with_extension("pom")?;
        #[cfg(not(target_family = "wasm"))]
        if let Some(local_parent) = self
            .local_parent_model(
                parent.relative_path.as_deref().unwrap_or("../pom.xml"),
                &parent_key,
                &version.parse()?,
                repositories,
                stack,
                context,
            )
            .await?
        {
            return Ok(Some(local_parent));
        }

        let parent_coordinate = self
            .select_coordinate(&parent_key, &version, repositories, &mut Vec::new())
            .await?;
        Ok(Some(
            self.effective_model(&parent_coordinate, repositories, stack)
                .await?,
        ))
    }

    /// Loads a local parent only when both its raw and effective coordinates match.
    #[cfg(not(target_family = "wasm"))]
    async fn local_parent_model(
        &mut self,
        relative_path: &str,
        parent_key: &ArtifactKey,
        parent_specification: &VersionSpec,
        repositories: &[RemoteRepository],
        stack: &mut Vec<ArtifactCoordinate>,
        context: &ResolutionContext,
    ) -> Result<Option<Arc<EffectiveModel>>> {
        let Some(base_directory) = &context.base_directory else {
            return Ok(None);
        };
        if relative_path.is_empty() {
            return Ok(None);
        }
        let mut parent_path = base_directory.join(relative_path);
        if parent_path.is_dir() {
            parent_path = parent_path.join("pom.xml");
        }
        if !tokio::fs::try_exists(&parent_path).await? {
            return Ok(None);
        }
        let bytes = tokio::fs::read(&parent_path).await?;
        let parent_project: Project = quick_xml::de::from_reader(Cursor::new(bytes))?;
        let matches_parent = |coordinate: &ArtifactCoordinate| {
            coordinate.key.group_id == parent_key.group_id
                && coordinate.key.artifact_id == parent_key.artifact_id
                && parent_specification.matches(&Version::new(&coordinate.version))
        };
        let Some(candidate_coordinate) =
            raw_project_coordinate(&parent_project, context).filter(matches_parent)
        else {
            return Ok(None);
        };
        parent_project.validate()?;
        if stack.contains(&candidate_coordinate) {
            return Err(Error::Cycle(candidate_coordinate.to_string()));
        }
        stack.push(candidate_coordinate);
        let mut parent_context = context.clone();
        parent_context.base_directory = parent_path.parent().map(std::path::Path::to_path_buf);
        let parent_model = self
            .build_effective_model_with_context(
                parent_project,
                None,
                None,
                repositories,
                stack,
                &parent_context,
            )
            .await?;
        drop(stack.pop());
        Ok(matches_parent(&parent_model.coordinate).then(|| Arc::new(parent_model)))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "effective model construction follows the ordered parent/profile/BOM interpolation pipeline"
    )]
    pub(super) fn build_effective_model_with_context<'b>(
        &'b mut self,
        project: Project,
        repository_id: Option<String>,
        expected_coordinate: Option<ArtifactCoordinate>,
        repositories: &'b [RemoteRepository],
        stack: &'b mut Vec<ArtifactCoordinate>,
        context: &'b ResolutionContext,
    ) -> BoxFuture<'b, Result<EffectiveModel>> {
        Box::pin(async move {
            // Maven injects raw-model profiles and makes repositories from the
            // current model available before it attempts external parent
            // resolution. At this point parent properties are unavailable, but
            // project, user, and environment properties can still be expanded.
            let mut raw_properties = project.properties.clone();
            raw_properties.extend(context.properties.clone());
            let raw_packaging = interpolate(
                project.packaging.as_deref().unwrap_or("jar"),
                &raw_properties,
                context,
            )?;
            let raw_active_profiles =
                active_profiles(&project, &raw_packaging, context, &raw_properties);
            for profile in &raw_active_profiles {
                raw_properties.extend(profile.properties.clone());
            }
            let mut raw_model_repositories = Vec::new();
            append_pom_repositories(
                &mut raw_model_repositories,
                project.repositories.as_ref(),
                &raw_properties,
                context,
            )?;
            for profile in raw_active_profiles {
                append_pom_repositories(
                    &mut raw_model_repositories,
                    profile.repositories.as_ref(),
                    &raw_properties,
                    context,
                )?;
            }
            let may_use_declared_repositories =
                repository_id.is_none() || self.request.transitive_repositories;
            let parent_repositories = if may_use_declared_repositories {
                self.repositories_with_declared(repositories, &raw_model_repositories)
            } else {
                self.resolver.apply_mirrors(repositories)
            };

            let parent_model = self
                .resolve_parent_model(&project, &parent_repositories, stack, context)
                .await?;
            if let Some(parent) = &parent_model
                && parent.packaging != "pom"
            {
                return Err(Error::Model {
                    coordinate: parent.coordinate.clone(),
                    message: [
                        "parent POM must use 'pom' packaging, found '",
                        &parent.packaging,
                        "'",
                    ]
                    .concat(),
                });
            }

            let parent_coordinate = parent_model.as_ref().map(|model| &model.coordinate);
            let group_id = project
                .group_id
                .clone()
                .or_else(|| parent_coordinate.map(|coordinate| coordinate.key.group_id.clone()))
                .ok_or_else(|| Error::InvalidConfiguration("project has no groupId".to_string()))?;
            let version = project
                .version
                .clone()
                .or_else(|| parent_coordinate.map(|coordinate| coordinate.version.clone()))
                .ok_or_else(|| Error::InvalidConfiguration("project has no version".to_string()))?;

            let mut properties = parent_model
                .as_ref()
                .map_or_else(BTreeMap::new, |model| model.properties.clone());
            properties.extend(project.properties.clone());
            let preliminary_coordinate =
                ArtifactCoordinate::new(group_id, project.artifact_id.clone(), version)?;
            add_project_properties(&mut properties, &preliminary_coordinate, parent_coordinate);
            properties.extend(context.properties.clone());
            let preliminary_packaging = interpolate(
                project.packaging.as_deref().unwrap_or("jar"),
                &properties,
                context,
            )?;
            properties.insert(
                "project.packaging".to_string(),
                preliminary_packaging.clone(),
            );
            properties.insert("pom.packaging".to_string(), preliminary_packaging.clone());

            let active_profiles =
                active_profiles(&project, &preliminary_packaging, context, &properties);
            for profile in &active_profiles {
                properties.extend(profile.properties.clone());
            }

            let group_id = interpolate(&preliminary_coordinate.key.group_id, &properties, context)?;
            let artifact_id = interpolate(
                &preliminary_coordinate.key.artifact_id,
                &properties,
                context,
            )?;
            let version = interpolate(&preliminary_coordinate.version, &properties, context)?;
            let packaging = interpolate(
                &project
                    .packaging
                    .clone()
                    .unwrap_or_else(|| "jar".to_string()),
                &properties,
                context,
            )?;
            let key = if let Some(expected) = &expected_coordinate {
                let mut key = expected.key.clone();
                key.group_id = group_id;
                key.artifact_id = artifact_id;
                key
            } else {
                let extension = artifact_type(&packaging).0;
                ArtifactKey::new(group_id, artifact_id)?.with_extension(extension)?
            };
            let coordinate = ArtifactCoordinate::from_key(key, version)?;
            add_project_properties(&mut properties, &coordinate, parent_coordinate);

            let mut model_repositories = parent_model
                .as_ref()
                .map_or_else(Vec::new, |model| model.repositories.clone());
            append_pom_repositories(
                &mut model_repositories,
                project.repositories.as_ref(),
                &properties,
                context,
            )?;
            for profile in &active_profiles {
                append_pom_repositories(
                    &mut model_repositories,
                    profile.repositories.as_ref(),
                    &properties,
                    context,
                )?;
            }
            let import_repositories = if may_use_declared_repositories {
                self.repositories_with_declared(repositories, &model_repositories)
            } else {
                self.resolver.apply_mirrors(repositories)
            };

            let mut management = parent_model
                .as_ref()
                .map_or_else(BTreeMap::new, |model| model.dependency_management.clone());
            let mut imported_management = BTreeMap::new();
            let management_sources: Vec<_> = project
                .dependency_management
                .iter()
                .chain(
                    active_profiles
                        .iter()
                        .filter_map(|profile| profile.dependency_management.as_ref()),
                )
                .collect();

            for dependency in management_sources
                .iter()
                .flat_map(|source| &source.dependencies.dependencies)
            {
                let effective = dependency_from_pom(dependency, &properties, context)?;
                self.import_dependency_management(
                    &effective,
                    &coordinate,
                    &import_repositories,
                    stack,
                    &mut imported_management,
                )
                .await?;
            }
            // Entries imported in the current model outrank inherited
            // dependency management, while the first imported BOM wins when
            // multiple imports manage the same key.
            management.extend(imported_management);
            for dependency in management_sources
                .iter()
                .flat_map(|source| &source.dependencies.dependencies)
            {
                let effective = dependency_from_pom(dependency, &properties, context)?;
                let is_import =
                    effective.scope == DependencyScope::Import && effective.key.extension == "pom";
                management.extend((!is_import).then_some((effective.key.clone(), effective)));
            }

            let mut dependencies = parent_model
                .as_ref()
                .map_or_else(Vec::new, |model| model.dependencies.clone());
            merge_dependencies(
                &mut dependencies,
                &project.dependencies,
                &management,
                &properties,
                context,
            )?;
            for profile_dependencies in active_profiles
                .iter()
                .filter_map(|profile| profile.dependencies.as_ref())
            {
                merge_dependencies(
                    &mut dependencies,
                    profile_dependencies,
                    &management,
                    &properties,
                    context,
                )?;
            }

            let relocation = project
                .distribution_management
                .as_ref()
                .and_then(|management| management.relocation.as_ref())
                .map(|relocation| {
                    let group_id = relocation
                        .group_id
                        .as_deref()
                        .map(|value| interpolate(value, &properties, context))
                        .transpose()?
                        .unwrap_or_else(|| coordinate.key.group_id.clone());
                    let artifact_id = relocation
                        .artifact_id
                        .as_deref()
                        .map(|value| interpolate(value, &properties, context))
                        .transpose()?
                        .unwrap_or_else(|| coordinate.key.artifact_id.clone());
                    let version = relocation
                        .version
                        .as_deref()
                        .map(|value| interpolate(value, &properties, context))
                        .transpose()?
                        .unwrap_or_else(|| coordinate.version.clone());
                    ArtifactCoordinate::new(group_id, artifact_id, version)
                })
                .transpose()?;

            Ok(EffectiveModel {
                coordinate,
                packaging,
                properties,
                dependency_management: management,
                dependencies,
                repositories: model_repositories,
                relocation,
                repository_id,
            })
        })
    }

    /// Merges one imported BOM, preserving exclusions and first-import precedence.
    async fn import_dependency_management(
        &mut self,
        dependency: &EffectiveDependency,
        coordinate: &ArtifactCoordinate,
        repositories: &[RemoteRepository],
        stack: &mut Vec<ArtifactCoordinate>,
        imported_management: &mut BTreeMap<ArtifactKey, EffectiveDependency>,
    ) -> Result<()> {
        if dependency.scope != DependencyScope::Import || dependency.key.extension != "pom" {
            return Ok(());
        }
        let version = dependency.version.as_ref().ok_or_else(|| Error::Model {
            coordinate: coordinate.clone(),
            message: format!("imported BOM {} has no version", dependency.key),
        })?;
        let bom_coordinate = self
            .select_coordinate(&dependency.key, version, repositories, &mut Vec::new())
            .await?;
        let bom = self
            .effective_model(&bom_coordinate, repositories, stack)
            .await?;
        for (key, managed) in &bom.dependency_management {
            if !exclusion_matches(&dependency.exclusions, key) {
                imported_management
                    .entry(key.clone())
                    .or_insert_with(|| managed.clone());
            }
        }
        Ok(())
    }
}

fn same_gav(left: &ArtifactCoordinate, right: &ArtifactCoordinate) -> bool {
    left.key.group_id == right.key.group_id
        && left.key.artifact_id == right.key.artifact_id
        && left.version == right.version
}

pub(super) fn raw_project_coordinate(
    project: &Project,
    context: &ResolutionContext,
) -> Option<ArtifactCoordinate> {
    let mut properties = project.properties.clone();
    properties.extend(context.properties.clone());
    let group_id = project.group_id.as_deref().or_else(|| {
        project
            .parent
            .as_ref()
            .map(|parent| parent.group_id.as_str())
    })?;
    let version = project.version.as_deref().or_else(|| {
        project
            .parent
            .as_ref()
            .map(|parent| parent.version.as_str())
    })?;
    ArtifactCoordinate::new(
        interpolate(group_id, &properties, context).ok()?,
        interpolate(&project.artifact_id, &properties, context).ok()?,
        interpolate(version, &properties, context).ok()?,
    )
    .ok()
}

pub(super) fn dependency_from_pom(
    dependency: &Dependency,
    properties: &BTreeMap<String, String>,
    context: &ResolutionContext,
) -> Result<EffectiveDependency> {
    let group_id = interpolate(&dependency.group_id, properties, context)?;
    let artifact_id = interpolate(&dependency.artifact_id, properties, context)?;
    let dependency_type = dependency
        .r#type
        .as_deref()
        .unwrap_or("jar")
        .to_ascii_lowercase();
    let (extension, default_classifier) = artifact_type(&dependency_type);
    let classifier = dependency
        .classifier
        .as_ref()
        .map(|value| interpolate(value, properties, context))
        .transpose()?
        .or_else(|| default_classifier.map(str::to_string));
    let mut key = ArtifactKey::new(group_id, artifact_id)?.with_extension(extension)?;
    if let Some(classifier) = classifier {
        key = key.with_classifier(classifier)?;
    }
    let version = dependency
        .version
        .as_ref()
        .map(|value| interpolate(value, properties, context))
        .transpose()?;
    let system_path = dependency
        .system_path
        .as_ref()
        .map(|value| interpolate(value, properties, context))
        .transpose()?;
    let exclusions = if let Some(exclusions) = &dependency.exclusions {
        exclusions
            .exclusions
            .iter()
            .map(|exclusion| {
                Ok((
                    interpolate(&exclusion.group_id, properties, context)?,
                    interpolate(&exclusion.artifact_id, properties, context)?,
                ))
            })
            .collect::<Result<BTreeSet<_>>>()?
    } else {
        BTreeSet::new()
    };
    let optional = dependency
        .optional_expression()
        .map(|value| {
            interpolate(value, properties, context)
                .map(|value| value.trim().eq_ignore_ascii_case("true"))
        })
        .transpose()?
        .unwrap_or(dependency.optional);
    let scope = dependency
        .scope_expression()
        .map(|value| {
            let value = interpolate(value, properties, context)?;
            value.parse::<DependencyScope>().map_err(Error::from)
        })
        .transpose()?
        .or(dependency.scope)
        .unwrap_or_default();
    Ok(EffectiveDependency {
        key,
        version,
        scope,
        scope_explicit: dependency.scope_expression().is_some(),
        system_path,
        optional,
        optional_explicit: dependency.optional_explicit,
        exclusions,
    })
}

pub(super) fn merge_dependencies(
    destination: &mut Vec<EffectiveDependency>,
    source: &Dependencies,
    management: &BTreeMap<ArtifactKey, EffectiveDependency>,
    properties: &BTreeMap<String, String>,
    context: &ResolutionContext,
) -> Result<()> {
    for dependency in &source.dependencies {
        let mut effective = dependency_from_pom(dependency, properties, context)?;
        let existing = destination
            .iter()
            .find(|candidate| candidate.key == effective.key)
            .cloned();
        if let Some(managed) = management.get(&effective.key) {
            if effective.version.is_none() {
                effective.version.clone_from(&managed.version);
            }
            if dependency.scope.is_none() && managed.scope_explicit {
                effective.scope = managed.scope;
            }
            if !dependency.optional_explicit && managed.optional_explicit {
                effective.optional = managed.optional;
            }
            effective.exclusions.extend(managed.exclusions.clone());
            if effective.system_path.is_none() {
                effective.system_path.clone_from(&managed.system_path);
            }
        }
        if let Some(existing) = &existing {
            if effective.version.is_none() {
                effective.version.clone_from(&existing.version);
            }
            if dependency.scope.is_none()
                && !management
                    .get(&effective.key)
                    .is_some_and(|managed| managed.scope_explicit)
            {
                effective.scope = existing.scope;
            }
            if !dependency.optional_explicit
                && !management
                    .get(&effective.key)
                    .is_some_and(|managed| managed.optional_explicit)
            {
                effective.optional = existing.optional;
            }
            effective.exclusions.extend(existing.exclusions.clone());
            if effective.system_path.is_none() {
                effective.system_path.clone_from(&existing.system_path);
            }
        }
        if let Some(existing) = destination
            .iter_mut()
            .find(|candidate| candidate.key == effective.key)
        {
            *existing = effective;
        } else {
            destination.push(effective);
        }
    }
    Ok(())
}

pub(super) fn artifact_type(value: &str) -> (String, Option<&'static str>) {
    match value {
        "test-jar" => ("jar".to_string(), Some("tests")),
        "java-source" => ("jar".to_string(), Some("sources")),
        "javadoc" => ("jar".to_string(), Some("javadoc")),
        "ejb-client" => ("jar".to_string(), Some("client")),
        "jar"
        | "bundle"
        | "maven-plugin"
        | "ejb"
        | "classpath-jar"
        | "modular-jar"
        | "processor"
        | "classpath-processor"
        | "modular-processor" => ("jar".to_string(), None),
        other => (other.to_string(), None),
    }
}

pub(super) fn add_project_properties(
    properties: &mut BTreeMap<String, String>,
    coordinate: &ArtifactCoordinate,
    parent: Option<&ArtifactCoordinate>,
) {
    for prefix in ["project", "pom"] {
        properties.insert(
            [prefix, ".groupId"].concat(),
            coordinate.key.group_id.clone(),
        );
        properties.insert(
            [prefix, ".artifactId"].concat(),
            coordinate.key.artifact_id.clone(),
        );
        properties.insert([prefix, ".version"].concat(), coordinate.version.clone());
        if let Some(parent) = parent {
            properties.insert(
                [prefix, ".parent.groupId"].concat(),
                parent.key.group_id.clone(),
            );
            properties.insert(
                [prefix, ".parent.artifactId"].concat(),
                parent.key.artifact_id.clone(),
            );
            properties.insert([prefix, ".parent.version"].concat(), parent.version.clone());
        }
    }
}

pub(super) fn interpolate(
    value: &str,
    properties: &BTreeMap<String, String>,
    context: &ResolutionContext,
) -> Result<String> {
    let mut result = value.to_string();
    let mut seen = BTreeSet::new();
    for _ in 0..64 {
        if !seen.insert(result.clone()) {
            return Err(Error::Interpolation(
                ["property cycle while expanding '", value, "'"].concat(),
            ));
        }
        let Some(start) = result.find("${") else {
            return Ok(result);
        };
        let Some(relative_end) = result.get(start + 2..).and_then(|tail| tail.find('}')) else {
            return Ok(result);
        };
        let end = start + 2 + relative_end;
        let key = result
            .get(start + 2..end)
            .ok_or_else(|| Error::Interpolation(value.to_string()))?;
        let base_directory;
        let replacement = match key {
            "basedir" | "project.basedir" | "project.rootDirectory" => {
                base_directory = context
                    .base_directory
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned());
                base_directory.as_ref()
            }
            _ => key
                .strip_prefix("env.")
                .and_then(|name| context.environment.get(name))
                .or_else(|| context.properties.get(key))
                .or_else(|| properties.get(key)),
        };
        let Some(replacement) = replacement else {
            return Ok(result);
        };
        result.replace_range(start..=end, replacement);
    }
    Err(Error::Interpolation(
        ["expansion depth exceeded for '", value, "'"].concat(),
    ))
}

pub(super) fn active_profiles<'a>(
    project: &'a Project,
    packaging: &str,
    context: &ResolutionContext,
    properties: &BTreeMap<String, String>,
) -> Vec<&'a ristretto_pom::Profile> {
    let Some(profiles) = &project.profiles else {
        return Vec::new();
    };
    let mut active = profiles
        .profiles
        .iter()
        .filter(|profile| !context.inactive_profiles.contains(&profile.id))
        .filter(|profile| {
            context.active_profiles.contains(&profile.id)
                || profile.activation.as_ref().is_some_and(|activation| {
                    !activation.active_by_default
                        && has_activation_criteria(activation)
                        && activation_matches(activation, packaging, context, properties)
                })
        })
        .collect::<Vec<_>>();
    if active.is_empty() {
        active.extend(
            profiles
                .profiles
                .iter()
                .filter(|profile| !context.inactive_profiles.contains(&profile.id))
                .filter(|profile| {
                    profile
                        .activation
                        .as_ref()
                        .is_some_and(|activation| activation.active_by_default)
                }),
        );
    }
    active
}

fn has_activation_criteria(activation: &Activation) -> bool {
    activation.jdk.is_some()
        || activation.os.is_some()
        || activation.property.is_some()
        || activation.file.is_some()
        || activation.packaging.is_some()
        || activation.condition.is_some()
}

pub(super) fn activation_matches(
    activation: &Activation,
    packaging: &str,
    context: &ResolutionContext,
    properties: &BTreeMap<String, String>,
) -> bool {
    if let Some(jdk) = &activation.jdk
        && !context
            .java_version
            .as_ref()
            .is_some_and(|version| jdk_matches(jdk, version))
    {
        return false;
    }
    if let Some(os) = &activation.os
        && (!optional_match(os.name.as_deref(), context.os_name.as_deref())
            || !optional_match(os.arch.as_deref(), context.os_arch.as_deref())
            || !os_version_matches(os.version.as_deref(), context.os_version.as_deref())
            || !os
                .family
                .as_ref()
                .is_none_or(|family| os_family_matches(family, context.os_name.as_deref())))
    {
        return false;
    }
    if let Some(property) = &activation.property {
        let negated_name = property.name.starts_with('!');
        let name = property.name.trim_start_matches('!');
        let actual = if name == "packaging" {
            Some(packaging)
        } else {
            name.strip_prefix("env.")
                .and_then(|name| context.environment.get(name))
                .or_else(|| context.properties.get(name))
                .map(String::as_str)
        };
        if negated_name == actual.is_some() {
            return false;
        }
        if let Some(expected) = &property.value {
            let negated_value = expected.starts_with('!');
            let expected = expected.trim_start_matches('!');
            let expected = interpolate(expected, &BTreeMap::new(), context)
                .unwrap_or_else(|_| expected.to_string());
            if actual.is_some_and(|actual| actual == expected) == negated_value {
                return false;
            }
        }
    }
    if let Some(file) = &activation.file {
        let Some(base) = &context.base_directory else {
            return false;
        };
        let exists = file.exists.as_ref().and_then(|path| {
            interpolate(path, &BTreeMap::new(), context)
                .ok()
                .map(|path| base.join(path).exists())
        });
        let missing = file.missing.as_ref().and_then(|path| {
            interpolate(path, &BTreeMap::new(), context)
                .ok()
                .map(|path| !base.join(path).exists())
        });
        if exists == Some(false)
            || file.exists.is_some() && exists.is_none()
            || missing == Some(false)
            || file.missing.is_some() && missing.is_none()
        {
            return false;
        }
    }
    if activation
        .packaging
        .as_ref()
        .is_some_and(|expected| expected != packaging)
    {
        return false;
    }
    if let Some(condition) = &activation.condition
        && !condition_matches(condition, context, properties)
    {
        return false;
    }
    true
}

fn condition_matches(
    condition: &str,
    context: &ResolutionContext,
    properties: &BTreeMap<String, String>,
) -> bool {
    crate::condition::matches(condition, context, properties)
}

fn optional_match(expected: Option<&str>, actual: Option<&str>) -> bool {
    expected.is_none_or(|expected| {
        let negated = expected.starts_with('!');
        let expected = expected.trim_start_matches('!');
        actual.is_some_and(|actual| actual.eq_ignore_ascii_case(expected)) != negated
    })
}

pub(super) fn os_family_matches(family: &str, os_name: Option<&str>) -> bool {
    let Some(os_name) = os_name else {
        return false;
    };
    let negated = family.starts_with('!');
    let family = family.trim_start_matches('!');
    let os_name = os_name.to_ascii_lowercase();
    let matches = match family.to_ascii_lowercase().as_str() {
        "windows" => os_name.contains("windows"),
        "os/2" => os_name.contains("os/2"),
        "netware" => os_name.contains("netware"),
        "dos" => os_name.contains("dos") && !os_name.contains("windows"),
        "mac" => os_name.contains("mac"),
        "tandem" => os_name.contains("nonstop_kernel"),
        "unix" => {
            !os_name.contains("windows")
                && !os_name.contains("openvms")
                && (!os_name.contains("mac") || os_name.ends_with('x') || os_name == "macos")
        }
        "win9x" => {
            os_name.contains("windows")
                && ["95", "98", "me", "ce"]
                    .iter()
                    .any(|version| os_name.contains(version))
        }
        "z/os" => os_name.contains("z/os") || os_name.contains("os/390"),
        "os/400" => os_name.contains("os/400"),
        "openvms" => os_name.contains("openvms"),
        other => os_name.contains(other),
    };
    matches != negated
}

pub(super) fn os_version_matches(expected: Option<&str>, actual: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    let Some(actual) = actual else {
        return false;
    };
    if let Some(pattern) = expected.strip_prefix("regex:") {
        let mut builder = RegexBuilder::new(pattern);
        builder.backtrack_limit(1_000_000);
        let actual = actual.to_ascii_lowercase();
        builder
            .build()
            .ok()
            .and_then(|regex| regex.find(&actual).ok())
            .flatten()
            .is_some_and(|found| found.start() == 0 && found.end() == actual.len())
    } else {
        optional_match(Some(expected), Some(actual))
    }
}

pub(super) fn jdk_matches(specification: &str, version: &str) -> bool {
    if specification.starts_with(['[', '(']) {
        specification
            .parse::<VersionSpec>()
            .is_ok_and(|range| range.matches(&Version::new(version)))
    } else if let Some(excluded) = specification.strip_prefix('!') {
        !version.starts_with(excluded)
    } else {
        version.starts_with(specification)
    }
}

pub(super) fn append_pom_repositories(
    destination: &mut Vec<RemoteRepository>,
    repositories: Option<&ristretto_pom::Repositories>,
    properties: &BTreeMap<String, String>,
    context: &ResolutionContext,
) -> Result<()> {
    let Some(repositories) = repositories else {
        return Ok(());
    };
    for repository in &repositories.repositories {
        let layout = repository
            .layout
            .as_ref()
            .map(ToString::to_string)
            .map(|layout| interpolate(&layout, properties, context))
            .transpose()?;
        if layout.as_deref().is_some_and(|layout| layout != "default") {
            return Err(Error::InvalidConfiguration(
                [
                    "repository '",
                    &repository.id,
                    "' uses unsupported layout '",
                    &layout.unwrap_or_default(),
                    "'",
                ]
                .concat(),
            ));
        }
        let id = interpolate(&repository.id, properties, context)?;
        let url = interpolate(&repository.url, properties, context)?;
        let mut converted = RemoteRepository::new(id, url)?;
        if let Some(releases) = &repository.releases {
            converted.releases.enabled =
                interpolated_policy_enabled(releases, properties, context)?;
            converted.releases.update = interpolated_update_policy(releases, properties, context)?;
            converted.releases.checksum =
                interpolated_checksum_policy(releases, properties, context)?;
        }
        if let Some(snapshots) = &repository.snapshots {
            converted.snapshots.enabled =
                interpolated_policy_enabled(snapshots, properties, context)?;
            converted.snapshots.update =
                interpolated_update_policy(snapshots, properties, context)?;
            converted.snapshots.checksum =
                interpolated_checksum_policy(snapshots, properties, context)?;
        }
        if let Some(existing) = destination
            .iter_mut()
            .find(|existing| existing.id == converted.id)
        {
            *existing = converted;
        } else {
            destination.push(converted);
        }
    }
    Ok(())
}

fn interpolated_policy_enabled(
    policy: &ristretto_pom::RepositoryPolicy,
    properties: &BTreeMap<String, String>,
    context: &ResolutionContext,
) -> Result<bool> {
    policy
        .enabled_expression()
        .map(|value| {
            interpolate(value, properties, context)
                .map(|value| value.trim().eq_ignore_ascii_case("true"))
        })
        .transpose()
        .map(|enabled| enabled.unwrap_or(policy.enabled))
}

pub(super) fn pom_update_policy(
    policy: Option<&ristretto_pom::UpdatePolicy>,
) -> Result<UpdatePolicy> {
    Ok(match policy {
        Some(ristretto_pom::UpdatePolicy::Always) => UpdatePolicy::Always,
        Some(ristretto_pom::UpdatePolicy::Never) => UpdatePolicy::Never,
        Some(ristretto_pom::UpdatePolicy::Interval(value)) => value
            .strip_prefix("interval:")
            .and_then(|minutes| minutes.parse().ok())
            .map(UpdatePolicy::IntervalMinutes)
            .ok_or_else(|| {
                Error::InvalidConfiguration(
                    ["invalid repository update policy '", value, "'"].concat(),
                )
            })?,
        Some(ristretto_pom::UpdatePolicy::Daily) | None => UpdatePolicy::Daily,
    })
}

pub(super) fn interpolated_update_policy(
    policy: &ristretto_pom::RepositoryPolicy,
    properties: &BTreeMap<String, String>,
    context: &ResolutionContext,
) -> Result<UpdatePolicy> {
    if let Some(expression) = policy.update_policy_expression() {
        let value = interpolate(expression, properties, context)?;
        return match value.to_ascii_lowercase().as_str() {
            "always" => Ok(UpdatePolicy::Always),
            "daily" => Ok(UpdatePolicy::Daily),
            "never" => Ok(UpdatePolicy::Never),
            _ => value
                .strip_prefix("interval:")
                .and_then(|minutes| minutes.parse().ok())
                .map(UpdatePolicy::IntervalMinutes)
                .ok_or_else(|| {
                    Error::InvalidConfiguration(
                        ["invalid repository update policy '", &value, "'"].concat(),
                    )
                }),
        };
    }
    pom_update_policy(policy.update_policy.as_ref())
}

pub(super) fn pom_checksum_policy(
    policy: Option<&ristretto_pom::ChecksumPolicy>,
) -> ChecksumPolicy {
    match policy {
        Some(ristretto_pom::ChecksumPolicy::Fail) => ChecksumPolicy::Fail,
        Some(ristretto_pom::ChecksumPolicy::Ignore) => ChecksumPolicy::Ignore,
        Some(ristretto_pom::ChecksumPolicy::Warn) | None => ChecksumPolicy::Warn,
    }
}

pub(super) fn interpolated_checksum_policy(
    policy: &ristretto_pom::RepositoryPolicy,
    properties: &BTreeMap<String, String>,
    context: &ResolutionContext,
) -> Result<ChecksumPolicy> {
    if let Some(expression) = policy.checksum_policy_expression() {
        let value = interpolate(expression, properties, context)?;
        return match value.to_ascii_lowercase().as_str() {
            "fail" => Ok(ChecksumPolicy::Fail),
            "ignore" => Ok(ChecksumPolicy::Ignore),
            "warn" => Ok(ChecksumPolicy::Warn),
            _ => Err(Error::InvalidConfiguration(
                ["invalid repository checksum policy '", &value, "'"].concat(),
            )),
        };
    }
    Ok(pom_checksum_policy(policy.checksum_policy.as_ref()))
}
