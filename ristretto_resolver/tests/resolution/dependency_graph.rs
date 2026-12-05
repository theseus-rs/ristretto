use super::{
    EMPTY_DEPENDENCIES, dependency, fixture_repository, pom, publish, publish_metadata, resolver,
};
use ristretto_resolver::{
    ArtifactCoordinate, ArtifactKey, Classpath, Error, NodeStatus, OverrideAction, OverrideMatcher,
    OverrideRule, ResolutionContext, ResolutionEvent, ResolutionRequest, Result, Version,
};
use std::collections::BTreeSet;
use std::fs;
use std::process::Command;
use tempfile::TempDir;
use url::Url;

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end fixture verifies relocation mediation, cycles, roots, and ranges"
)]
async fn resolves_relocations_and_explains_dependency_cycles() -> Result<()> {
    let repository = fixture_repository()?;
    let relocation = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.test</groupId>
      <artifactId>legacy</artifactId><version>1.0</version>
      <distributionManagement><relocation><groupId>org.test</groupId>
        <artifactId>common</artifactId><version>2.0</version>
      </relocation></distributionManagement>
    </project>"#;
    publish(repository.path(), "org.test", "legacy", "1.0", relocation)?;
    publish_metadata(repository.path(), "org.test", "legacy", &["1.0"])?;
    let a_dependencies = dependency("org.test", "cycle-b", "1.0");
    let b_dependencies = dependency("org.test", "cycle-a", "1.0");
    publish(
        repository.path(),
        "org.test",
        "cycle-a",
        "1.0",
        &pom("org.test", "cycle-a", "1.0", "", &a_dependencies),
    )?;
    publish(
        repository.path(),
        "org.test",
        "cycle-b",
        "1.0",
        &pom("org.test", "cycle-b", "1.0", "", &b_dependencies),
    )?;
    let project = pom(
        "org.local",
        "relocation-cycle",
        "1.0",
        "",
        &format!(
            "{}{}{}",
            dependency("org.test", "legacy", "[1,2]"),
            dependency("org.test", "common", "2.0"),
            dependency("org.test", "cycle-a", "1.0")
        ),
    );

    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project))
        .await?;
    let relocated = resolution
        .nodes
        .iter()
        .find(|node| {
            node.events
                .iter()
                .any(|event| matches!(event, ResolutionEvent::Relocated { .. }))
        })
        .ok_or_else(|| Error::InvalidConfiguration("missing relocation event".to_string()))?;
    assert_eq!(relocated.coordinate.to_string(), "org.test:common:2.0");
    assert_eq!(
        resolution
            .nodes
            .iter()
            .filter(|node| node.coordinate.key.artifact_id == "common")
            .filter(|node| node.status == NodeStatus::Selected)
            .count(),
        1
    );
    assert_eq!(
        resolution
            .artifacts
            .iter()
            .filter(|artifact| artifact.coordinate.key.artifact_id == "common")
            .count(),
        1
    );
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "common"
            && matches!(node.status, NodeStatus::Conflict { .. })
    }));
    assert!(
        resolution
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::Cycle)
    );

    let root_resolution = resolver(repository.path(), None)?
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "legacy", "1.0")?)
                .with_root(ristretto_resolver::ResolutionRoot::Artifact(
                    ArtifactCoordinate::new("org.test", "common", "2.0")?,
                )),
        )
        .await?;
    assert_eq!(
        root_resolution
            .nodes
            .iter()
            .filter(|node| node.coordinate.key.artifact_id == "common")
            .filter(|node| node.status == NodeStatus::Selected)
            .count(),
        1
    );
    assert_eq!(root_resolution.artifacts.len(), 1);

    let ranged_relocation = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test", "legacy", "[1,2]",
        )?))
        .await?;
    let root = ranged_relocation
        .nodes
        .first()
        .ok_or_else(|| Error::InvalidConfiguration("missing relocated range root".to_string()))?;
    assert_eq!(root.coordinate.to_string(), "org.test:common:2.0");
    assert!(root.events.iter().any(|event| matches!(
        event,
        ResolutionEvent::VersionSelected {
            specification,
            selected
        } if specification == "[1,2]" && selected == "1.0"
    )));
    assert!(root.events.iter().any(|event| matches!(
        event,
        ResolutionEvent::Relocated { from, to }
            if from.to_string() == "org.test:legacy:1.0"
                && to.to_string() == "org.test:common:2.0"
    )));
    Ok(())
}

#[tokio::test]
async fn reports_unmanaged_versions_and_applies_replace_and_exclude_overrides() -> Result<()> {
    let repository = fixture_repository()?;
    let unmanaged = pom(
        "org.local",
        "unmanaged",
        "1",
        "",
        "<dependency><groupId>org.test</groupId><artifactId>common</artifactId></dependency>",
    );
    assert!(matches!(
        resolver(repository.path(), None)?
            .resolve(&ResolutionRequest::from_project_bytes(unmanaged))
            .await,
        Err(Error::Model { .. })
    ));

    publish(
        repository.path(),
        "org.test",
        "replacement",
        "1.0",
        &pom("org.test", "replacement", "1.0", "", EMPTY_DEPENDENCIES),
    )?;
    let replace = OverrideRule::new(
        OverrideMatcher::new("org.test", "common"),
        OverrideAction::Replace(ArtifactCoordinate::new("org.test", "replacement", "1.0")?),
    );
    let resolution = resolver(repository.path(), None)?
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "alpha", "1.0")?)
                .with_override(replace),
        )
        .await?;
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "replacement"
            && node
                .events
                .iter()
                .any(|event| matches!(event, ResolutionEvent::Override { .. }))
    }));

    let exclude = OverrideRule::new(
        OverrideMatcher::new("org.test", "common"),
        OverrideAction::Exclude,
    );
    let resolution = resolver(repository.path(), None)?
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "alpha", "1.0")?)
                .with_override(exclude),
        )
        .await?;
    assert!(
        resolution
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::OverriddenOut)
    );
    Ok(())
}

#[tokio::test]
async fn resolves_managed_transitives_and_retains_conflicts() -> Result<()> {
    let repository = fixture_repository()?;
    let resolver = resolver(repository.path(), None)?;
    let request = ResolutionRequest::new(ArtifactCoordinate::new("org.test", "app", "1.0")?);

    let resolution = resolver.resolve(&request).await?;
    let selected = resolution
        .selected_dependencies()
        .into_iter()
        .map(|node| node.coordinate.to_string())
        .collect::<Vec<_>>();

    assert_eq!(
        selected,
        [
            "org.test:app:1.0",
            "org.test:alpha:1.0",
            "org.test:beta:1.0",
            "org.test:common:1.5",
        ]
    );
    assert_eq!(resolution.artifacts.len(), 4);
    assert!(
        resolution
            .nodes
            .iter()
            .any(|node| matches!(node.status, NodeStatus::Conflict { .. }))
    );
    assert_eq!(
        resolution
            .paths_to(&ArtifactKey::new("org.test", "common")?)
            .len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn first_declared_root_wins_same_key_conflicts() -> Result<()> {
    let repository = fixture_repository()?;
    let request = ResolutionRequest::new(ArtifactCoordinate::new("org.test", "common", "1.0")?)
        .with_root(ristretto_resolver::ResolutionRoot::Artifact(
            ArtifactCoordinate::new("org.test", "common", "2.0")?,
        ));
    let resolution = resolver(repository.path(), None)?.resolve(&request).await?;

    assert_eq!(
        resolution
            .selected_dependencies()
            .iter()
            .filter(|node| node.coordinate.key.artifact_id == "common")
            .map(|node| node.coordinate.version.as_str())
            .collect::<Vec<_>>(),
        ["1.0"]
    );
    assert!(matches!(
        resolution.nodes.get(1).map(|node| &node.status),
        Some(NodeStatus::Conflict { .. })
    ));
    assert_eq!(resolution.artifacts.len(), 1);
    Ok(())
}

#[tokio::test]
async fn applies_transitive_version_override() -> Result<()> {
    let repository = fixture_repository()?;
    publish(
        repository.path(),
        "org.alternate",
        "replacement",
        "9.0",
        &pom(
            "org.alternate",
            "replacement",
            "9.0",
            "",
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let resolver = resolver(repository.path(), None)?;
    let request = ResolutionRequest::new(ArtifactCoordinate::new("org.test", "app", "1.0")?)
        .with_override(OverrideRule::new(
            OverrideMatcher::new("org.test", "common"),
            OverrideAction::ForceVersion(Version::new("3.0")),
        ));

    let resolution = resolver.resolve(&request).await?;
    let common = resolution
        .selected_dependencies()
        .into_iter()
        .find(|node| node.coordinate.key.artifact_id == "common")
        .ok_or_else(|| Error::InvalidConfiguration("common dependency not selected".to_string()))?;
    assert_eq!(common.coordinate.version, "3.0");
    assert!(
        common
            .events
            .iter()
            .any(|event| matches!(event, ResolutionEvent::Override { .. }))
    );

    let excluded = resolver
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "app", "1.0")?)
                .with_override(OverrideRule::new(
                    OverrideMatcher::new("org.test", "common"),
                    OverrideAction::Exclude,
                )),
        )
        .await?;
    assert!(
        excluded
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::OverriddenOut)
    );
    assert!(
        excluded
            .selected_dependencies()
            .iter()
            .all(|node| node.coordinate.key.artifact_id != "common")
    );

    let replaced = resolver
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "app", "1.0")?)
                .with_override(OverrideRule::new(
                    OverrideMatcher::new("org.test", "common"),
                    OverrideAction::Replace(ArtifactCoordinate::new(
                        "org.alternate",
                        "replacement",
                        "9.0",
                    )?),
                )),
        )
        .await?;
    assert!(
        replaced
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.alternate:replacement:9.0")
    );
    Ok(())
}

#[tokio::test]
async fn annotates_optional_and_excluded_dependencies() -> Result<()> {
    let repository = fixture_repository()?;
    let dependencies = "<dependency><groupId>org.test</groupId><artifactId>alpha</artifactId>\
        <version>1.0</version><exclusions><exclusion><groupId>org.test</groupId>\
        <artifactId>common</artifactId></exclusion></exclusions></dependency>\
        <dependency><groupId>org.test</groupId><artifactId>beta</artifactId>\
        <version>1.0</version><optional>true</optional></dependency>";
    publish(
        repository.path(),
        "org.test",
        "filtered-app",
        "1.0",
        &pom("org.test", "filtered-app", "1.0", "", dependencies),
    )?;
    let resolver = resolver(repository.path(), None)?;

    let resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "filtered-app",
            "1.0",
        )?))
        .await?;

    assert!(resolution.nodes.iter().any(
        |node| node.coordinate.key.artifact_id == "beta" && node.status == NodeStatus::Optional
    ));
    assert!(
        resolution
            .nodes
            .iter()
            .any(|node| node.coordinate.key.artifact_id == "common"
                && node.status == NodeStatus::Excluded)
    );
    Ok(())
}

#[tokio::test]
async fn optional_dynamic_transitives_do_not_require_metadata() -> Result<()> {
    let repository = fixture_repository()?;
    let dependencies = "<dependency><groupId>org.missing</groupId>\
        <artifactId>optional-range</artifactId><version>[9,10]</version>\
        <optional>true</optional></dependency>";
    publish(
        repository.path(),
        "org.test",
        "optional-app",
        "1.0",
        &pom("org.test", "optional-app", "1.0", "", dependencies),
    )?;

    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "optional-app",
            "1.0",
        )?))
        .await?;
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "optional-range" && node.status == NodeStatus::Optional
    }));
    Ok(())
}

#[tokio::test]
async fn provided_dependencies_are_direct_only() -> Result<()> {
    let repository = fixture_repository()?;
    let dependencies = "<dependency><groupId>org.test</groupId><artifactId>alpha</artifactId>\
        <version>1.0</version><scope>provided</scope></dependency>";
    publish(
        repository.path(),
        "org.test",
        "provided-app",
        "1.0",
        &pom("org.test", "provided-app", "1.0", "", dependencies),
    )?;

    let resolution = resolver(repository.path(), None)?
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "provided-app", "1.0")?)
                .with_classpath(Classpath::Test),
        )
        .await?;
    assert!(resolution.selected_dependencies().iter().any(|node| {
        node.coordinate.key.artifact_id == "alpha"
            && node.scope == ristretto_pom::DependencyScope::Provided
    }));
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .all(|node| node.coordinate.key.artifact_id != "common")
    );
    Ok(())
}

#[tokio::test]
async fn mediates_all_hard_version_ranges() -> Result<()> {
    let repository = fixture_repository()?;
    for (artifact, range) in [
        ("wide-range", "[1.0,4.0)"),
        ("narrow-range", "[1.0,2.0]"),
        ("low-range", "[1.0,2.0)"),
        ("high-range", "[2.0,3.0)"),
    ] {
        publish(
            repository.path(),
            "org.test",
            artifact,
            "1.0",
            &pom(
                "org.test",
                artifact,
                "1.0",
                "",
                &dependency("org.test", "common", range),
            ),
        )?;
    }
    publish(
        repository.path(),
        "org.test",
        "compatible-ranges",
        "1.0",
        &pom(
            "org.test",
            "compatible-ranges",
            "1.0",
            "",
            &format!(
                "{}{}",
                dependency("org.test", "wide-range", "1.0"),
                dependency("org.test", "narrow-range", "1.0")
            ),
        ),
    )?;
    let resolver = resolver(repository.path(), None)?;
    let resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "compatible-ranges",
            "1.0",
        )?))
        .await?;
    let common = resolution
        .selected_dependencies()
        .into_iter()
        .find(|node| node.coordinate.key.artifact_id == "common")
        .ok_or_else(|| Error::InvalidConfiguration("common was not selected".to_string()))?;
    assert_eq!(common.coordinate.version, "2.0");

    publish(
        repository.path(),
        "org.test",
        "incompatible-ranges",
        "1.0",
        &pom(
            "org.test",
            "incompatible-ranges",
            "1.0",
            "",
            &format!(
                "{}{}",
                dependency("org.test", "low-range", "1.0"),
                dependency("org.test", "high-range", "1.0")
            ),
        ),
    )?;
    let error = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "incompatible-ranges",
            "1.0",
        )?))
        .await
        .expect_err("incompatible hard ranges must fail");
    assert!(matches!(error, Error::VersionConflict { .. }));
    Ok(())
}

#[tokio::test]
async fn mediates_ranges_declared_on_roots_with_transitive_ranges() -> Result<()> {
    let repository = fixture_repository()?;
    let ranged_dependency = "<dependency><groupId>org.test</groupId>\
        <artifactId>common</artifactId><version>[1,2]</version></dependency>";
    publish(
        repository.path(),
        "org.test",
        "range-consumer",
        "1.0",
        &pom("org.test", "range-consumer", "1.0", "", ranged_dependency),
    )?;
    let request = ResolutionRequest::new(ArtifactCoordinate::new("org.test", "common", "[1,4]")?)
        .with_root(ristretto_resolver::ResolutionRoot::Artifact(
            ArtifactCoordinate::new("org.test", "range-consumer", "1.0")?,
        ));

    let resolution = resolver(repository.path(), None)?.resolve(&request).await?;
    assert!(resolution.selected_dependencies().iter().any(|node| {
        node.coordinate.key.artifact_id == "common" && node.coordinate.version == "2.0"
    }));
    Ok(())
}

#[tokio::test]
async fn dependency_management_does_not_default_transitive_scope_or_optional() -> Result<()> {
    let repository = fixture_repository()?;
    let child_dependencies = "<dependency><groupId>org.test</groupId>\
        <artifactId>common</artifactId><version>1.0</version><scope>runtime</scope>\
        <optional>true</optional></dependency>";
    publish(
        repository.path(),
        "org.test",
        "managed-child",
        "1.0",
        &pom("org.test", "managed-child", "1.0", "", child_dependencies),
    )?;
    let management = "<dependencyManagement><dependencies><dependency>\
        <groupId>org.test</groupId><artifactId>common</artifactId><version>1.0</version>\
        </dependency></dependencies></dependencyManagement>";
    publish(
        repository.path(),
        "org.test",
        "management-app",
        "1.0",
        &pom(
            "org.test",
            "management-app",
            "1.0",
            management,
            &dependency("org.test", "managed-child", "1.0"),
        ),
    )?;

    let resolution = resolver(repository.path(), None)?
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new(
                "org.test",
                "management-app",
                "1.0",
            )?)
            .with_classpath(Classpath::Test),
        )
        .await?;
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "common"
            && node.scope == ristretto_pom::DependencyScope::Runtime
            && node.status == NodeStatus::Optional
    }));
    Ok(())
}

#[tokio::test]
async fn dependency_management_can_explicitly_clear_transitive_optional() -> Result<()> {
    let repository = fixture_repository()?;
    let child_dependencies = "<dependency><groupId>org.test</groupId>\
        <artifactId>common</artifactId><version>1.0</version>\
        <optional>true</optional></dependency>";
    publish(
        repository.path(),
        "org.test",
        "managed-child",
        "1.0",
        &pom("org.test", "managed-child", "1.0", "", child_dependencies),
    )?;
    let management = "<dependencyManagement><dependencies><dependency>\
        <groupId>org.test</groupId><artifactId>common</artifactId><version>1.0</version>\
        <optional>false</optional></dependency></dependencies></dependencyManagement>";
    publish(
        repository.path(),
        "org.test",
        "management-app",
        "1.0",
        &pom(
            "org.test",
            "management-app",
            "1.0",
            management,
            &dependency("org.test", "managed-child", "1.0"),
        ),
    )?;

    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "management-app",
            "1.0",
        )?))
        .await?;
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "common" && node.status == NodeStatus::Selected
    }));
    Ok(())
}

#[tokio::test]
async fn explicit_dependency_optional_false_overrides_management() -> Result<()> {
    let repository = fixture_repository()?;
    let management = "<dependencyManagement><dependencies><dependency>\
        <groupId>org.test</groupId><artifactId>common</artifactId><version>1.0</version>\
        <optional>true</optional></dependency></dependencies></dependencyManagement>";
    let dependencies = "<dependency><groupId>org.test</groupId><artifactId>common</artifactId>\
        <optional>false</optional></dependency>";
    publish(
        repository.path(),
        "org.test",
        "optional-app",
        "1.0",
        &pom("org.test", "optional-app", "1.0", management, dependencies),
    )?;

    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "optional-app",
            "1.0",
        )?))
        .await?;
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "common"
            && !node.optional
            && node.status == NodeStatus::Selected
    }));
    Ok(())
}

#[tokio::test]
#[ignore = "requires Apache Maven 3.9.16 and network access for the dependency-tree plugin"]
async fn matches_maven_3_9_16_dependency_tree() -> Result<()> {
    let version_output = Command::new("mvn").arg("--version").output()?;
    let version = String::from_utf8_lossy(&version_output.stdout);
    if !version_output.status.success() || !version.contains("Apache Maven 3.9.16") {
        return Err(Error::InvalidConfiguration(
            "compatibility test requires Apache Maven 3.9.16".to_string(),
        ));
    }

    let repository = fixture_repository()?;
    let project_directory = TempDir::new()?;
    let repository_url = Url::from_directory_path(repository.path())
        .map_err(|()| {
            Error::InvalidConfiguration("fixture repository path is not absolute".to_string())
        })?
        .to_string();
    let management = format!(
        "<dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "common", "1.5")
    );
    let dependencies = format!(
        "{}{}",
        dependency("org.test", "alpha", "1.0"),
        dependency("org.test", "beta", "1.0")
    );
    let project = format!(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion><groupId>org.compat</groupId>
          <artifactId>app</artifactId><version>1.0</version>
          <repositories><repository><id>fixture</id><url>{repository_url}</url>
          </repository></repositories>{management}
          <dependencies>{dependencies}</dependencies>
        </project>"#
    );
    let project_path = project_directory.path().join("pom.xml");
    fs::write(&project_path, &project)?;
    let local_repository = project_directory.path().join("local-repository");
    let tree_path = project_directory.path().join("tree.txt");
    let output = Command::new("mvn")
        .arg("--batch-mode")
        .arg("--no-transfer-progress")
        .arg("--file")
        .arg(&project_path)
        .arg(format!("-Dmaven.repo.local={}", local_repository.display()))
        .arg("org.apache.maven.plugins:maven-dependency-plugin:3.8.1:tree")
        .arg("-Dscope=runtime")
        .arg(format!("-DoutputFile={}", tree_path.display()))
        .output()?;
    if !output.status.success() {
        return Err(Error::InvalidConfiguration(format!(
            "Maven compatibility command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }

    let resolver = resolver(repository.path(), None)?;
    let mut request = ResolutionRequest::from_project_bytes(project.as_bytes());
    request.context = ResolutionContext::default();
    let actual = resolver
        .resolve(&request)
        .await?
        .transitive_dependencies()
        .iter()
        .map(|node| node.coordinate.to_string())
        .collect::<BTreeSet<_>>();
    let expected = parse_maven_tree(&fs::read_to_string(tree_path)?);
    assert_eq!(actual, expected);
    Ok(())
}

fn parse_maven_tree(tree: &str) -> BTreeSet<String> {
    tree.lines()
        .filter_map(|line| {
            let start = line.find("org.test:")?;
            let mut fields = line.get(start..)?.split(':');
            let group = fields.next()?;
            let artifact = fields.next()?;
            let _extension = fields.next()?;
            let version = fields.next()?;
            Some(format!("{group}:{artifact}:{version}"))
        })
        .collect()
}
