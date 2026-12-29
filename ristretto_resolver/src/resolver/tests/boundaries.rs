use super::{
    Sink, TestBehavior, TestTransport, build_test_project, effective_dependency, effective_model,
    project, scripted_resolution, scripted_resolver,
};
use crate::resolver::session::ResolutionSession;
use crate::resolver::{Classpath, EffectiveModel, ResolutionRequest, ResolutionRoot, Resolver};
use crate::{
    ArtifactCoordinate, ArtifactKey, ChecksumPolicy, Error, NodeId, NodeStatus, OverrideAction,
    OverrideRule, RemoteRepository, ResolutionContext, ResolvedArtifact, ResourceKind, Transport,
    TransportRequest, Version, VersionSpec,
};
use ristretto_pom::DependencyScope::Compile;
use std::collections::BTreeMap;
use std::sync::Arc;
use tempfile::TempDir;

#[tokio::test]
async fn covers_graph_resolution_policy_boundaries() {
    let resolver = Resolver::builder().build().expect("resolver");
    let a = ArtifactCoordinate::new("org.example", "a", "1").expect("a coordinate");
    let b_key = ArtifactKey::new("org.example", "b").expect("b key");
    let b = ArtifactCoordinate::from_key(b_key.clone(), "1").expect("b coordinate");

    let managed_root = b"<project><modelVersion>4.0.0</modelVersion>
        <groupId>org.example</groupId><artifactId>root</artifactId><version>1</version>
        <dependencyManagement><dependencies><dependency>
        <groupId>org.example</groupId><artifactId>b</artifactId><version>1</version>
        <scope>runtime</scope></dependency></dependencies></dependencyManagement>
        <dependencies><dependency><groupId>org.example</groupId><artifactId>a</artifactId>
        <version>1</version></dependency></dependencies></project>";
    let request = ResolutionRequest::from_project_bytes(managed_root.to_vec())
        .with_classpath(Classpath::Compile);
    let mut session = ResolutionSession::new(&resolver, &request);
    session.model_cache.insert(
        a.clone(),
        effective_model(a.clone(), vec![effective_dependency(b_key.clone(), "1")]),
    );
    let resolution = session.resolve().await.expect("managed resolution");
    assert!(
        resolution
            .nodes
            .iter()
            .all(|node| node.coordinate.key != b_key)
    );

    let excluded_root = b"<project><modelVersion>4.0.0</modelVersion>
        <groupId>org.example</groupId><artifactId>excluded-root</artifactId><version>1</version>
        <dependencies><dependency><groupId>org.example</groupId><artifactId>a</artifactId>
        <version>1</version><exclusions><exclusion><groupId>org.example</groupId>
        <artifactId>b</artifactId></exclusion></exclusions></dependency></dependencies></project>";
    let request = ResolutionRequest::from_project_bytes(excluded_root.to_vec());
    let mut invalid_excluded = effective_dependency(b_key.clone(), "..");
    invalid_excluded.scope = Compile;
    let mut session = ResolutionSession::new(&resolver, &request);
    session.model_cache.insert(
        a.clone(),
        effective_model(a.clone(), vec![invalid_excluded]),
    );
    assert!(session.resolve().await.is_err());

    let published_root =
        ArtifactCoordinate::new("org.example", "published-root", "1").expect("root");
    let invalid_key = ArtifactKey::new("org.example", "invalid").expect("invalid key");
    let invalid_dependency = effective_dependency(invalid_key.clone(), "..");
    let request = ResolutionRequest::new(published_root.clone()).with_override(OverrideRule::new(
        crate::OverrideMatcher::new("org.example", "invalid"),
        OverrideAction::Exclude,
    ));
    let mut session = ResolutionSession::new(&resolver, &request);
    session.model_cache.insert(
        published_root.clone(),
        effective_model(published_root.clone(), vec![invalid_dependency]),
    );
    assert!(session.resolve().await.is_err());

    let mut optional = effective_dependency(invalid_key, "/");
    optional.optional = true;
    let request = ResolutionRequest::new(published_root.clone());
    let mut session = ResolutionSession::new(&resolver, &request);
    session.model_cache.insert(
        published_root.clone(),
        effective_model(published_root.clone(), vec![optional]),
    );
    assert!(session.resolve().await.is_err());

    let request = ResolutionRequest::new(published_root.clone());
    let mut session = ResolutionSession::new(&resolver, &request);
    session.model_cache.insert(
        published_root.clone(),
        effective_model(
            published_root.clone(),
            vec![
                effective_dependency(b_key.clone(), "1"),
                effective_dependency(b_key.clone(), "LATEST"),
            ],
        ),
    );
    session
        .model_cache
        .insert(b.clone(), effective_model(b.clone(), Vec::new()));
    let resolution = session.resolve().await.expect("dynamic winner");
    assert!(resolution.nodes.iter().any(|node| {
        node.requested
            .as_ref()
            .is_some_and(|requested| requested.version == "LATEST")
    }));

    let target = ArtifactCoordinate::new("org.example", "target", "1").expect("target coordinate");
    let old = ArtifactCoordinate::new("org.example", "old", "1").expect("old coordinate");
    let request = ResolutionRequest::new(published_root.clone());
    let mut session = ResolutionSession::new(&resolver, &request);
    session.model_cache.insert(
        published_root.clone(),
        effective_model(
            published_root,
            vec![
                effective_dependency(target.key.clone(), "1"),
                effective_dependency(old.key.clone(), "1"),
            ],
        ),
    );
    session
        .model_cache
        .insert(target.clone(), effective_model(target.clone(), Vec::new()));
    let mut relocated = (*effective_model(old.clone(), Vec::new())).clone();
    relocated.relocation = Some(target);
    session.model_cache.insert(old, Arc::new(relocated));
    let resolution = session.resolve().await.expect("relocation conflict");
    assert!(
        resolution
            .nodes
            .iter()
            .any(|node| matches!(node.status, NodeStatus::Conflict { .. }))
    );

    let range_root = b"<project><modelVersion>4.0.0</modelVersion>
        <groupId>org.example</groupId><artifactId>range-root</artifactId><version>1</version>
        <dependencies><dependency><groupId>org.example</groupId><artifactId>b</artifactId>
        <version>[2,3)</version></dependency></dependencies></project>";
    let request = ResolutionRequest::new(b.clone()).with_root(ResolutionRoot::ProjectBytes {
        bytes: range_root.to_vec(),
        include_artifact: false,
    });
    let mut session = ResolutionSession::new(&resolver, &request);
    session
        .model_cache
        .insert(b.clone(), effective_model(b, Vec::new()));
    assert!(matches!(
        session.resolve().await,
        Err(Error::VersionConflict { .. })
    ));
}

#[tokio::test]
async fn covers_local_system_and_artifact_selection_boundaries() {
    let resolver = Resolver::builder().build().expect("resolver");
    let missing_path = b"<project><modelVersion>4.0.0</modelVersion>
        <groupId>org.example</groupId><artifactId>system-root</artifactId><version>1</version>
        <dependencies><dependency><groupId>org.example</groupId><artifactId>system</artifactId>
        <version>1</version><scope>system</scope></dependency></dependencies></project>";
    assert!(
        resolver
            .resolve(
                &ResolutionRequest::from_project_bytes(missing_path.to_vec())
                    .with_classpath(Classpath::Test)
            )
            .await
            .is_err()
    );

    let directory = TempDir::new().expect("system directory");
    let system_path = directory.path().join("system.jar");
    std::fs::write(&system_path, b"system").expect("system artifact");
    let system_project = |artifact: &str| {
        format!(
            "<project><modelVersion>4.0.0</modelVersion>\
             <groupId>org.example</groupId><artifactId>{artifact}</artifactId><version>1</version>\
             <dependencies><dependency><groupId>org.example</groupId>\
             <artifactId>system</artifactId><version>1</version><scope>system</scope>\
             <systemPath>{}</systemPath></dependency></dependencies></project>",
            system_path.display()
        )
        .into_bytes()
    };
    let request = ResolutionRequest::from_project_bytes(system_project("first"))
        .with_root(ResolutionRoot::ProjectBytes {
            bytes: system_project("second"),
            include_artifact: false,
        })
        .with_classpath(Classpath::Test);
    let resolution = resolver.resolve(&request).await.expect("system conflict");
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "system"
            && matches!(node.status, NodeStatus::Conflict { .. })
    }));

    let root =
        ArtifactCoordinate::new("org.example", "artifact-root", "1").expect("root coordinate");
    let request = ResolutionRequest::new(root);
    let session = ResolutionSession::new(&resolver, &request);
    let unavailable = EffectiveModel {
        coordinate: ArtifactCoordinate::new("org.example", "unavailable", "1")
            .expect("unavailable"),
        packaging: "jar".to_string(),
        properties: BTreeMap::new(),
        dependency_management: BTreeMap::new(),
        dependencies: Vec::new(),
        repositories: Vec::new(),
        relocation: None,
        repository_id: Some("missing".to_string()),
    };
    assert_eq!(
        session
            .artifacts_for(NodeId(0), &unavailable, &[])
            .await
            .expect("empty artifact selection"),
        [] as [ResolvedArtifact; 0]
    );
}

#[tokio::test]
async fn covers_effective_model_failure_boundaries() {
    let context = ResolutionContext::default();

    let raw_packaging_cycle = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>raw-packaging</artifactId><version>1</version>
          <packaging>${loop}</packaging><properties><loop>${loop}</loop></properties></project>",
    );
    assert!(
        build_test_project(raw_packaging_cycle, context.clone(), Vec::new())
            .await
            .is_err()
    );

    let raw_repository_error = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>raw-repository</artifactId><version>1</version><repositories>
          <repository><id>legacy</id><url>https://repo.example</url>
          <layout>legacy</layout></repository></repositories></project>",
    );
    assert!(
        build_test_project(raw_repository_error, context.clone(), Vec::new())
            .await
            .is_err()
    );

    let mut active = context.clone();
    active.active_profiles.insert("active".to_string());
    let raw_profile_repository_error = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>raw-profile-repository</artifactId><version>1</version><profiles>
          <profile><id>active</id><repositories><repository><id>legacy</id>
          <url>https://repo.example</url><layout>legacy</layout></repository>
          </repositories></profile></profiles></project>",
    );
    assert!(
        build_test_project(raw_profile_repository_error, active.clone(), Vec::new())
            .await
            .is_err()
    );

    let profile_packaging_cycle = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>profile-packaging</artifactId><version>1</version>
          <packaging>${kind}</packaging><properties><kind>jar</kind></properties><profiles>
          <profile><id>active</id><properties><kind>${kind}</kind></properties>
          </profile></profiles></project>",
    );
    assert!(
        build_test_project(profile_packaging_cycle, active.clone(), Vec::new())
            .await
            .is_err()
    );

    let profile_artifact_cycle = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>${name}</artifactId><version>1</version>
          <properties><name>profile-artifact</name></properties><profiles>
          <profile><id>active</id><properties><name>${name}</name></properties>
          </profile></profiles></project>",
    );
    assert!(
        build_test_project(profile_artifact_cycle, active.clone(), Vec::new())
            .await
            .is_err()
    );

    let final_packaging_cycle = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>final-packaging</artifactId><version>1</version>
          <packaging>${project.packaging}</packaging></project>",
    );
    assert!(
        build_test_project(final_packaging_cycle, context.clone(), Vec::new())
            .await
            .is_err()
    );

    let dependency_cycle = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>dependency-cycle</artifactId><version>1</version>
          <properties><loop>${loop}</loop></properties><dependencies><dependency>
          <groupId>${loop}</groupId><artifactId>child</artifactId><version>1</version>
          </dependency></dependencies></project>",
    );
    assert!(
        build_test_project(dependency_cycle, context.clone(), Vec::new())
            .await
            .is_err()
    );

    let profile_dependency_cycle = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>profile-dependency-cycle</artifactId><version>1</version>
          <properties><loop>${loop}</loop></properties><profiles><profile><id>active</id>
          <dependencies><dependency><groupId>${loop}</groupId><artifactId>child</artifactId>
          <version>1</version></dependency></dependencies></profile></profiles></project>",
    );
    assert!(
        build_test_project(profile_dependency_cycle, active.clone(), Vec::new())
            .await
            .is_err()
    );

    let profile_management = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>profile-management</artifactId><version>1</version><profiles>
          <profile><id>active</id><dependencyManagement><dependencies><dependency>
          <groupId>org.example</groupId><artifactId>managed</artifactId><version>1</version>
          </dependency></dependencies></dependencyManagement></profile></profiles></project>",
    );
    let model = build_test_project(profile_management, active.clone(), Vec::new())
        .await
        .expect("profile management");
    assert_eq!(model.dependency_management.len(), 1);

    let mut bom_without_version = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>missing-bom-version</artifactId><version>1</version>
          <dependencyManagement><dependencies><dependency><groupId>org.example</groupId>
          <artifactId>bom</artifactId><version>1</version><type>pom</type><scope>import</scope>
          </dependency></dependencies></dependencyManagement></project>",
    );
    bom_without_version
        .dependency_management
        .as_mut()
        .expect("dependency management")
        .dependencies
        .dependencies
        .first_mut()
        .expect("BOM dependency")
        .version = None;
    assert!(
        build_test_project(bom_without_version, context.clone(), Vec::new())
            .await
            .is_err()
    );

    let directory = TempDir::new().expect("parent directory");
    let child_directory = directory.path().join("child");
    std::fs::create_dir_all(&child_directory).expect("child directory");
    let mut parent_context = context.clone();
    parent_context.base_directory = Some(child_directory.clone());

    let empty_relative_parent = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          <relativePath></relativePath></parent><artifactId>empty-relative</artifactId></project>",
    );
    assert!(
        build_test_project(empty_relative_parent, parent_context.clone(), Vec::new())
            .await
            .is_err()
    );

    std::fs::create_dir_all(directory.path().join("parent")).expect("parent path directory");
    let directory_parent = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          <relativePath>../parent</relativePath></parent><artifactId>directory-parent</artifactId>
          </project>",
    );
    assert!(
        build_test_project(directory_parent, parent_context.clone(), Vec::new())
            .await
            .is_err()
    );

    let parent_file = directory.path().join("parent.xml");
    std::fs::write(
        &parent_file,
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>parent</artifactId><version>1</version><packaging>pom</packaging></project>",
    )
    .expect("parent POM");
    let cyclic_parent = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          <relativePath>../parent.xml</relativePath></parent><artifactId>cyclic-parent</artifactId>
          </project>",
    );
    assert!(matches!(
        build_test_project(
            cyclic_parent,
            parent_context.clone(),
            vec![ArtifactCoordinate::new("org.example", "parent", "1").expect("parent coordinate")]
        )
        .await,
        Err(Error::Cycle(_))
    ));

    std::fs::write(
        &parent_file,
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>${name}</artifactId><version>1</version><packaging>pom</packaging>
          <properties><name>parent</name></properties><profiles><profile><id>active</id>
          <properties><name>other</name></properties></profile></profiles></project>",
    )
    .expect("mismatched parent POM");
    let mismatched_parent = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          <relativePath>../parent.xml</relativePath></parent>
          <artifactId>mismatched-parent</artifactId></project>",
    );
    assert!(
        build_test_project(
            mismatched_parent,
            {
                let mut context = parent_context.clone();
                context.active_profiles.insert("active".to_string());
                context
            },
            Vec::new()
        )
        .await
        .is_err()
    );

    std::fs::write(
        &parent_file,
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>parent</artifactId><version>1</version><packaging>pom</packaging>
          <properties><kind>${kind}</kind></properties></project>",
    )
    .expect("packaging parent POM");
    let inherited_packaging_cycle = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          <relativePath>../parent.xml</relativePath></parent>
          <artifactId>inherited-packaging</artifactId><packaging>${kind}</packaging></project>",
    );
    assert!(
        build_test_project(
            inherited_packaging_cycle,
            parent_context.clone(),
            Vec::new()
        )
        .await
        .is_err()
    );

    std::fs::write(
        &parent_file,
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>parent</artifactId><version>1</version><packaging>pom</packaging>
          <properties><bad>with space</bad></properties></project>",
    )
    .expect("property parent POM");
    let invalid_inherited_repository = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          <relativePath>../parent.xml</relativePath></parent><artifactId>invalid-repo</artifactId>
          <repositories><repository><id>${bad}</id><url>https://repo.example</url>
          </repository></repositories></project>",
    );
    assert!(
        build_test_project(
            invalid_inherited_repository,
            parent_context.clone(),
            Vec::new()
        )
        .await
        .is_err()
    );

    let invalid_profile_repository = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          <relativePath>../parent.xml</relativePath></parent>
          <artifactId>invalid-profile-repo</artifactId><profiles><profile><id>active</id>
          <repositories><repository><id>${bad}</id><url>https://repo.example</url>
          </repository></repositories></profile></profiles></project>",
    );
    let mut inherited_active = parent_context;
    inherited_active
        .active_profiles
        .insert("active".to_string());
    assert!(
        build_test_project(invalid_profile_repository, inherited_active, Vec::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn covers_metadata_and_materialization_failure_boundaries() {
    let mut disabled =
        RemoteRepository::new("disabled", "memory://repository/").expect("disabled repository");
    disabled.releases.enabled = false;
    disabled.snapshots.enabled = false;
    let (resolver, _) = scripted_resolver(disabled, TestBehavior::Missing);
    assert!(matches!(
        resolver
            .available_versions(&ArtifactKey::new("org.example", "demo").expect("key"))
            .await,
        Err(Error::MetadataNotFound(_))
    ));

    let repository = RemoteRepository::new("memory", "memory://repository/").expect("repository");
    let coordinate = ArtifactCoordinate::new("org.example", "demo", "1").expect("coordinate");
    let (missing_metadata_resolver, _) =
        scripted_resolver(repository.clone(), TestBehavior::Missing);
    assert!(
        missing_metadata_resolver
            .available_versions(&coordinate.key)
            .await
            .is_err()
    );
    let (metadata_resolver, metadata_repository) =
        scripted_resolver(repository.clone(), TestBehavior::Metadata);
    let listing = metadata_resolver
        .available_versions(&coordinate.key)
        .await
        .expect("available versions");
    assert_eq!(listing.versions.len(), 1);
    let metadata_request = TransportRequest {
        repository: metadata_repository,
        url: "memory://repository/artifact.jar".to_string(),
        kind: ResourceKind::Artifact,
    };
    assert!(
        TestTransport(TestBehavior::MalformedChecksum)
            .get(&metadata_request)
            .await
            .expect("malformed transport artifact")
            .is_none()
    );

    let (resolver, repository) = scripted_resolver(repository, TestBehavior::Missing);
    let resolution = scripted_resolution(repository.clone(), coordinate.clone());
    assert!(matches!(
        resolver.download(&resolution, &Sink).await,
        Err(Error::ArtifactNotFound(_))
    ));

    let mut omitted = resolution.clone();
    omitted.repositories.clear();
    assert!(matches!(
        resolver.download(&omitted, &Sink).await,
        Err(Error::InvalidConfiguration(_))
    ));

    let mut invalid = resolution.clone();
    invalid
        .artifacts
        .first_mut()
        .expect("invalid artifact")
        .coordinate
        .version = "..".to_string();
    assert!(resolver.download(&invalid, &Sink).await.is_err());
    let mut invalid_file = resolution.clone();
    invalid_file
        .artifacts
        .first_mut()
        .expect("invalid file artifact")
        .file_version = "..".to_string();
    assert!(resolver.download(&invalid_file, &Sink).await.is_err());

    let mut invalid_repository = resolution.clone();
    invalid_repository
        .repositories
        .first_mut()
        .expect("invalid repository")
        .url = "not a URL".to_string();
    assert!(resolver.download(&invalid_repository, &Sink).await.is_err());

    let mut disabled_repository = resolution.clone();
    disabled_repository
        .repositories
        .first_mut()
        .expect("disabled repository")
        .releases
        .enabled = false;
    assert!(matches!(
        resolver.download(&disabled_repository, &Sink).await,
        Err(Error::ArtifactNotFound(_))
    ));

    let mut fallback_failure = resolution.clone();
    let mut invalid_fallback = RemoteRepository::new("invalid-fallback", "memory://fallback/")
        .expect("fallback repository");
    invalid_fallback.url = "not a URL".to_string();
    fallback_failure.repositories.push(invalid_fallback);
    assert!(resolver.download(&fallback_failure, &Sink).await.is_err());

    let (resolver, repository) =
        scripted_resolver(repository.clone(), TestBehavior::TransportError);
    let mut transport_error_resolution =
        scripted_resolution(repository.clone(), coordinate.clone());
    transport_error_resolution
        .repositories
        .first_mut()
        .expect("transport error repository")
        .releases
        .checksum = ChecksumPolicy::Ignore;
    assert!(
        resolver
            .download(&transport_error_resolution, &Sink)
            .await
            .is_err()
    );
    let strict_transport_resolution = scripted_resolution(repository.clone(), coordinate.clone());
    assert!(
        resolver
            .download(&strict_transport_resolution, &Sink)
            .await
            .is_err()
    );

    let mut length_repository = repository.clone();
    length_repository.releases.checksum = ChecksumPolicy::Ignore;
    let (resolver, length_repository) =
        scripted_resolver(length_repository, TestBehavior::LengthMismatch);
    assert!(
        resolver
            .available_versions(&ArtifactKey::new("org.example", "demo").expect("key"))
            .await
            .is_err()
    );
    assert!(
        resolver
            .download(
                &scripted_resolution(length_repository, coordinate.clone()),
                &Sink,
            )
            .await
            .is_err()
    );

    let (resolver, mut repository) =
        scripted_resolver(repository.clone(), TestBehavior::StreamError);
    repository.releases.checksum = ChecksumPolicy::Ignore;
    assert!(
        resolver
            .download(
                &scripted_resolution(repository.clone(), coordinate.clone()),
                &Sink,
            )
            .await
            .is_err()
    );

    let mut checksum_repository = repository.clone();
    checksum_repository.releases.checksum = ChecksumPolicy::Fail;
    let (resolver, checksum_repository) =
        scripted_resolver(checksum_repository, TestBehavior::MalformedChecksum);
    assert!(
        resolver
            .download(
                &scripted_resolution(checksum_repository, coordinate.clone()),
                &Sink
            )
            .await
            .is_err()
    );

    let mut no_artifact_repository = repository.clone();
    no_artifact_repository.releases.checksum = ChecksumPolicy::Warn;
    let (resolver, no_artifact_repository) =
        scripted_resolver(no_artifact_repository, TestBehavior::MalformedChecksum);
    assert!(
        resolver
            .download(
                &scripted_resolution(no_artifact_repository, coordinate.clone()),
                &Sink
            )
            .await
            .is_err()
    );

    let mut successful_repository = repository.clone();
    successful_repository.releases.checksum = ChecksumPolicy::Ignore;
    let (resolver, successful_repository) =
        scripted_resolver(successful_repository, TestBehavior::Bytes);
    let report = resolver
        .download(
            &scripted_resolution(successful_repository, coordinate.clone()),
            &Sink,
        )
        .await
        .expect("successful scripted materialization");
    assert_eq!(
        report
            .artifacts
            .first()
            .map(|artifact| artifact.output.as_slice()),
        Some(b"artifact".as_slice())
    );

    let cache_directory = TempDir::new().expect("cache directory");
    let mut cached_repository = repository.clone();
    cached_repository.releases.checksum = ChecksumPolicy::Ignore;
    let cache_target = cache_directory.path().join(coordinate.artifact_path());
    std::fs::create_dir_all(&cache_target).expect("cache target directory");
    let resolver = Resolver::builder()
        .repositories(vec![cached_repository.clone()])
        .transports(vec![Arc::new(TestTransport(TestBehavior::Bytes))])
        .file_cache(crate::FileCache::new(cache_directory.path()))
        .build()
        .expect("cached resolver");
    assert!(
        resolver
            .download(
                &scripted_resolution(cached_repository, coordinate.clone()),
                &Sink,
            )
            .await
            .is_err()
    );

    let (resolver, oversized_repository) = scripted_resolver(repository, TestBehavior::Oversized);
    let metadata_url = oversized_repository
        .resource_url(
            &ArtifactKey::new("org.example", "demo")
                .expect("key")
                .metadata_path(),
        )
        .expect("metadata URL");
    assert!(
        resolver
            .fetch_small(&oversized_repository, &metadata_url, ResourceKind::Metadata,)
            .await
            .is_err()
    );

    let cache_directory = TempDir::new().expect("oversized cache directory");
    let cache = crate::FileCache::new(cache_directory.path());
    cache
        .store_small(
            &oversized_repository,
            &metadata_url,
            &vec![0u8; 16 * 1024 * 1024 + 1],
        )
        .await
        .expect("oversized cache fixture");
    let resolver = Resolver::builder()
        .repositories(vec![oversized_repository.clone()])
        .transports(vec![Arc::new(TestTransport(TestBehavior::Missing))])
        .file_cache(cache)
        .offline(true)
        .build()
        .expect("offline oversized resolver");
    assert!(
        resolver
            .fetch_small(&oversized_repository, &metadata_url, ResourceKind::Metadata)
            .await
            .is_err()
    );

    let snapshot = ArtifactCoordinate::new("org.example", "demo", "1-SNAPSHOT").expect("snapshot");
    let snapshot_repository =
        RemoteRepository::new("snapshot", "memory://snapshot/").expect("snapshot repository");
    let (snapshot_resolver, snapshot_repository) =
        scripted_resolver(snapshot_repository, TestBehavior::InvalidSnapshot);
    assert!(
        snapshot_resolver
            .snapshot_file_version(&snapshot, &snapshot_repository, "jar", None)
            .await
            .is_err()
    );
    let non_snapshot_request = TransportRequest {
        repository: snapshot_repository,
        url: "memory://snapshot/artifact.jar".to_string(),
        kind: ResourceKind::Artifact,
    };
    assert!(
        TestTransport(TestBehavior::InvalidSnapshot)
            .get(&non_snapshot_request)
            .await
            .expect("invalid snapshot non-metadata request")
            .is_none()
    );
}

#[tokio::test]
async fn covers_version_selection_repository_boundaries() {
    let mut disabled =
        RemoteRepository::new("disabled", "memory://repository/").expect("repository");
    disabled.releases.enabled = false;
    disabled.snapshots.enabled = false;
    let (resolver, disabled) = scripted_resolver(disabled, TestBehavior::Missing);
    let root = ArtifactCoordinate::new("org.example", "root", "1").expect("root coordinate");
    let request = ResolutionRequest::new(root);
    let session = ResolutionSession::new(&resolver, &request);
    let coordinate = ArtifactCoordinate::new("org.example", "demo", "1").expect("coordinate");
    assert!(
        session
            .fetch_project(&coordinate, std::slice::from_ref(&disabled))
            .await
            .is_err()
    );
    let mut events = Vec::new();
    assert!(
        session
            .select_coordinate(
                &coordinate.key,
                "LATEST",
                std::slice::from_ref(&disabled),
                &mut events,
            )
            .await
            .is_err()
    );
    let constraints = vec![(
        "[1,2)".to_string(),
        "[1,2)".parse::<VersionSpec>().expect("constraint"),
    )];
    assert!(
        session
            .select_version_matching_all(
                &coordinate.key,
                &constraints,
                std::slice::from_ref(&disabled),
            )
            .await
            .expect("disabled selection")
            .is_none()
    );

    let enabled =
        RemoteRepository::new("enabled", "memory://enabled/").expect("enabled repository");
    let (resolver, enabled) = scripted_resolver(enabled, TestBehavior::Missing);
    let request =
        ResolutionRequest::new(ArtifactCoordinate::new("org.example", "root", "1").expect("root"));
    let session = ResolutionSession::new(&resolver, &request);
    assert!(
        session
            .select_version_matching_all(
                &coordinate.key,
                &constraints,
                std::slice::from_ref(&enabled),
            )
            .await
            .expect("missing metadata selection")
            .is_none()
    );

    let repository = RemoteRepository::new("metadata", "memory://metadata/").expect("repository");
    let (resolver, repository) = scripted_resolver(repository, TestBehavior::Metadata);
    let request =
        ResolutionRequest::new(ArtifactCoordinate::new("org.example", "root", "1").expect("root"));
    let session = ResolutionSession::new(&resolver, &request);
    assert_eq!(
        session
            .select_version_matching_all(
                &coordinate.key,
                &constraints,
                std::slice::from_ref(&repository),
            )
            .await
            .expect("matching selection"),
        Some(Version::new("1"))
    );
}

#[tokio::test]
async fn covers_imported_bom_exclusion_boundary() {
    let resolver = Resolver::builder().offline(true).build().expect("resolver");
    let request = ResolutionRequest::from_project_bytes(b"<project/>".to_vec());
    let repositories = resolver.repositories.clone();
    let mut session = ResolutionSession::new(&resolver, &request);
    let bom_key = ArtifactKey::new("org.example", "bom")
        .and_then(|key| key.with_extension("pom"))
        .expect("BOM key");
    let bom_coordinate =
        ArtifactCoordinate::from_key(bom_key.clone(), "1").expect("BOM coordinate");
    let managed_key = ArtifactKey::new("org.example", "managed").expect("managed key");
    let mut management = BTreeMap::new();
    management.insert(managed_key.clone(), effective_dependency(managed_key, "1"));
    session.model_cache.insert(
        bom_coordinate.clone(),
        Arc::new(EffectiveModel {
            coordinate: bom_coordinate,
            packaging: "pom".to_string(),
            properties: BTreeMap::new(),
            dependency_management: management,
            dependencies: Vec::new(),
            repositories: Vec::new(),
            relocation: None,
            repository_id: Some(crate::CENTRAL_REPOSITORY_ID.to_string()),
        }),
    );
    let project = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>bom-root</artifactId><version>1</version>
          <dependencyManagement><dependencies><dependency><groupId>org.example</groupId>
          <artifactId>bom</artifactId><version>1</version><type>pom</type><scope>import</scope>
          <exclusions><exclusion><groupId>org.example</groupId><artifactId>managed</artifactId>
          </exclusion></exclusions></dependency></dependencies></dependencyManagement></project>",
    );
    let model = session
        .build_effective_model(project, None, None, &repositories, &mut Vec::new())
        .await
        .expect("excluded BOM management");
    assert!(model.dependency_management.is_empty());

    // Also cover non-import management entry and non-excluded BOM management entry in unit test
    let project_with_import = project_helper(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>bom-root2</artifactId><version>1</version>
          <dependencyManagement><dependencies>
            <dependency><groupId>org.example</groupId><artifactId>plain</artifactId><version>1</version></dependency>
            <dependency><groupId>org.example</groupId><artifactId>bom</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
          </dependencies></dependencyManagement></project>",
    );
    let model = session
        .build_effective_model(
            project_with_import,
            None,
            None,
            &repositories,
            &mut Vec::new(),
        )
        .await
        .expect("imported BOM management");
    assert_eq!(model.dependency_management.len(), 2);
}

fn project_helper(xml: &str) -> ristretto_pom::Project {
    project(xml)
}

#[tokio::test]
async fn covers_model_relocation_missing_coords_and_local_parent() {
    let context = ResolutionContext::default();

    // Missing groupId (line 270) and missing version (line 275)
    let mut missing_group = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>no-group</artifactId><version>1</version></project>",
    );
    missing_group.group_id = None;
    assert!(
        build_test_project(missing_group, context.clone(), Vec::new())
            .await
            .is_err()
    );

    let mut missing_version = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>no-ver</artifactId><version>1</version></project>",
    );
    missing_version.version = None;
    assert!(
        build_test_project(missing_version, context.clone(), Vec::new())
            .await
            .is_err()
    );

    // Relocation with omitted fields (hits unwrap_or_else closures) and explicit interpolated fields
    let reloc_defaults = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>reloc-default</artifactId><version>1</version>
          <distributionManagement><relocation/></distributionManagement></project>",
    );
    let model = build_test_project(reloc_defaults, context.clone(), Vec::new())
        .await
        .expect("default relocation");
    assert_eq!(
        model
            .relocation
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("org.example:reloc-default:1")
    );

    let reloc_explicit = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>reloc-explicit</artifactId><version>1</version>
          <properties><ng>org.new</ng><na>new-art</na><nv>2</nv></properties>
          <distributionManagement><relocation><groupId>${ng}</groupId><artifactId>${na}</artifactId><version>${nv}</version></relocation></distributionManagement></project>",
    );
    let model = build_test_project(reloc_explicit, context.clone(), Vec::new())
        .await
        .expect("explicit relocation");
    assert_eq!(
        model
            .relocation
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("org.new:new-art:2")
    );

    let reloc_invalid = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>reloc-bad</artifactId><version>1</version>
          <distributionManagement><relocation><version>..</version></relocation></distributionManagement></project>",
    );
    assert!(
        build_test_project(reloc_invalid, context.clone(), Vec::new())
            .await
            .is_err()
    );

    // Local parent with base_directory = None (line 150) and valid local parent directory (line 172)
    let with_parent = project(
        "<project><modelVersion>4.0.0</modelVersion><parent>
          <groupId>org.example</groupId><artifactId>parent</artifactId><version>1</version>
          </parent><artifactId>child</artifactId></project>",
    );
    assert!(
        build_test_project(with_parent.clone(), context.clone(), Vec::new())
            .await
            .is_err()
    );

    let dir = TempDir::new().expect("tempdir");
    let child_dir = dir.path().join("child");
    std::fs::create_dir_all(&child_dir).expect("child dir");
    std::fs::write(
        dir.path().join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>parent</artifactId><version>1</version><packaging>pom</packaging></project>",
    )
    .expect("parent pom");
    let mut local_ctx = context.clone();
    local_ctx.base_directory = Some(child_dir);
    let child_model = build_test_project(with_parent, local_ctx, Vec::new())
        .await
        .expect("local parent model");
    assert_eq!(child_model.coordinate.to_string(), "org.example:child:1");

    // expected_coordinate = Some(...) (line 316)
    let resolver = Resolver::builder().build().expect("resolver");
    let req = ResolutionRequest::from_project_bytes(b"<project/>".to_vec());
    let repos = resolver.repositories.clone();
    let mut session = ResolutionSession::new(&resolver, &req);
    let expected = ArtifactCoordinate::new("org.example", "child", "1").expect("expected");
    let p = project(
        "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
          <artifactId>child</artifactId><version>1</version></project>",
    );
    let model = session
        .build_effective_model_with_context(
            p,
            None,
            Some(expected),
            &repos,
            &mut Vec::new(),
            &context,
        )
        .await
        .expect("expected coordinate model");
    assert_eq!(model.coordinate.to_string(), "org.example:child:1");
}

#[tokio::test]
async fn covers_materializer_and_session_unit_instantiation_paths() {
    use crate::resolver::materializer::ChecksumDigester;
    use crate::resolver::{ArtifactSelection, SYSTEM_REPOSITORY_ID};
    use crate::transport::TransportResponse;
    use bytes::Bytes;
    use futures_util::stream;

    #[derive(Debug)]
    struct MapTransport(BTreeMap<String, Vec<u8>>);

    impl Transport for MapTransport {
        fn supports(&self, scheme: &str) -> bool {
            scheme == "memory"
        }

        fn get<'a>(
            &'a self,
            request: &'a TransportRequest,
        ) -> crate::BoxFuture<'a, crate::Result<Option<TransportResponse>>> {
            let found = self.0.get(&request.url).cloned();
            Box::pin(async move {
                Ok(found.map(|bytes| {
                    let len = bytes.len() as u64;
                    TransportResponse {
                        body: Box::pin(stream::once(async move { Ok(Bytes::from(bytes)) })),
                        content_length: Some(len),
                        from_cache: false,
                    }
                }))
            })
        }
    }

    let coord = ArtifactCoordinate::new("org.example", "demo", "1").expect("coord");
    let repo1 = RemoteRepository::new("repo1", "memory://repo1/").expect("repo1");
    let mut repo2 = RemoteRepository::new("repo2", "memory://repo2/").expect("repo2");
    repo2.releases.checksum = ChecksumPolicy::Fail;
    let jar_bytes = b"hello-jar".to_vec();
    let mut digester = ChecksumDigester::new("SHA-1");
    digester.update(&jar_bytes);
    let sha1_hex = digester.finish();
    let url2 = repo2.resource_url(&coord.artifact_path()).expect("url2");
    let url2_sha1 = format!("{url2}.sha1");
    let pom_url = repo1.resource_url(&coord.pom_path()).expect("pom url");
    let meta_url = repo1
        .resource_url(&coord.key.metadata_path())
        .expect("meta url");
    let snap = ArtifactCoordinate::new("org.example", "demo", "1-SNAPSHOT").expect("snap");
    let snap_meta_url = repo1
        .resource_url(&snap.snapshot_metadata_path())
        .expect("snap meta");

    let mut files = BTreeMap::new();
    files.insert(url2.clone(), jar_bytes.clone());
    files.insert(url2_sha1.clone(), sha1_hex.into_bytes());
    files.insert(
        pom_url.clone(),
        b"<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>demo</artifactId><version>1</version></project>".to_vec(),
    );
    files.insert(
        meta_url.clone(),
        b"<metadata><groupId>org.example</groupId><artifactId>demo</artifactId><versioning><versions><version>1</version><version>2</version></versions></versioning></metadata>".to_vec(),
    );
    files.insert(
        snap_meta_url,
        b"<metadata><groupId>org.example</groupId><artifactId>demo</artifactId><version>1-SNAPSHOT</version><versioning><snapshotVersions/></versioning></metadata>".to_vec(),
    );

    let cache_dir = TempDir::new().expect("cache dir");
    let resolver = Resolver::builder()
        .repositories(vec![repo1.clone(), repo2.clone()])
        .transports(vec![Arc::new(MapTransport(files.clone()))])
        .file_cache(crate::FileCache::new(cache_dir.path()))
        .build()
        .expect("resolver");

    // 1. Download via fallback (repo1 misses -> falls back to repo2 with verified SHA1 + cache commit)
    let mut resolution = scripted_resolution(repo1.clone(), coord.clone());
    resolution.repositories.push(repo2.clone());
    let report = resolver
        .download(&resolution, &Sink)
        .await
        .expect("fallback download with checksum");
    assert_eq!(report.artifacts.len(), 1);
    assert!(
        report
            .artifacts
            .first()
            .and_then(|a| a.checksum.as_ref())
            .is_some()
    );

    // 2. Second download hits file cache (response.from_cache == true)
    let report2 = resolver
        .download(&resolution, &Sink)
        .await
        .expect("cached download");
    assert_eq!(report2.artifacts.len(), 1);

    // 3. fetch_small: store_small, session_cache hit, and file_cache hit on fresh resolver
    let fetched1 = resolver
        .fetch_small(&repo1, &pom_url, ResourceKind::Pom)
        .await
        .expect("fetch_small 1");
    assert!(fetched1.is_some());
    let fetched2 = resolver
        .fetch_small(&repo1, &pom_url, ResourceKind::Pom)
        .await
        .expect("fetch_small session cache");
    assert_eq!(fetched1, fetched2);
    let fresh_resolver = Resolver::builder()
        .repositories(vec![repo1.clone()])
        .transports(vec![Arc::new(TestTransport(TestBehavior::Missing))])
        .file_cache(crate::FileCache::new(cache_dir.path()))
        .offline(true)
        .build()
        .expect("fresh offline resolver");
    let fetched3 = fresh_resolver
        .fetch_small(&repo1, &pom_url, ResourceKind::Pom)
        .await
        .expect("fetch_small file cache");
    assert_eq!(fetched1, fetched3);

    // 4. Offline checksum fetch returns None, warn emits diagnostic, fail returns MissingChecksum
    let mut files_no_sum = BTreeMap::new();
    let url1 = repo1.resource_url(&coord.artifact_path()).expect("url1");
    files_no_sum.insert(url1.clone(), jar_bytes.clone());
    let warn_resolver = Resolver::builder()
        .repositories(vec![repo1.clone()])
        .transports(vec![Arc::new(MapTransport(files_no_sum.clone()))])
        .build()
        .expect("warn resolver");
    let mut warn_res = scripted_resolution(repo1.clone(), coord.clone());
    warn_res
        .repositories
        .first_mut()
        .expect("repo")
        .releases
        .checksum = ChecksumPolicy::Warn;
    let warn_report = warn_resolver
        .download(&warn_res, &Sink)
        .await
        .expect("warn download");
    assert_ne!(warn_report.diagnostics.len(), 0);

    let mut fail_res = scripted_resolution(repo1.clone(), coord.clone());
    fail_res
        .repositories
        .first_mut()
        .expect("repo")
        .releases
        .checksum = ChecksumPolicy::Fail;
    assert!(matches!(
        warn_resolver.download(&fail_res, &Sink).await,
        Err(Error::MissingChecksum(_))
    ));

    // Checksum mismatch
    let mut files_bad_sum = files_no_sum;
    files_bad_sum.insert(format!("{url1}.sha1"), vec![b'0'; 40]);
    let bad_sum_resolver = Resolver::builder()
        .repositories(vec![repo1.clone()])
        .transports(vec![Arc::new(MapTransport(files_bad_sum))])
        .build()
        .expect("bad sum resolver");
    assert!(matches!(
        bad_sum_resolver.download(&fail_res, &Sink).await,
        Err(Error::ChecksumMismatch { .. })
    ));

    // Mismatched artifact URL & SYSTEM_REPOSITORY_ID validation
    let mut bad_url_res = scripted_resolution(repo1.clone(), coord.clone());
    bad_url_res.artifacts.first_mut().expect("artifact").url =
        "memory://repo1/wrong/path.jar".to_string();
    assert!(matches!(
        warn_resolver.download(&bad_url_res, &Sink).await,
        Err(Error::InvalidConfiguration(_))
    ));
    let sys_file = cache_dir.path().join("sys.jar");
    std::fs::write(&sys_file, b"sys").expect("sys jar");
    let sys_url = url::Url::from_file_path(&sys_file)
        .expect("sys url")
        .to_string();
    let sys_repo = RemoteRepository::new(SYSTEM_REPOSITORY_ID, "file:///").expect("sys repo");
    let mut sys_res = scripted_resolution(sys_repo.clone(), coord.clone());
    sys_res.artifacts.first_mut().expect("artifact").url = sys_url;
    let sys_resolver = Resolver::builder().build().expect("sys resolver");
    assert!(sys_resolver.download(&sys_res, &Sink).await.is_ok());

    // Offline fetch_checksum path via offline resolver with file-cached artifact
    let offline_artifact_res = scripted_resolution(repo2.clone(), coord.clone());
    let offline_resolver = Resolver::builder()
        .repositories(vec![repo2.clone()])
        .file_cache(crate::FileCache::new(cache_dir.path()))
        .offline(true)
        .build()
        .expect("offline resolver");
    let _ = offline_resolver
        .download(&offline_artifact_res, &Sink)
        .await;

    // snapshot_file_version fallback when metadata lacks matching snapshot entry (line 485)
    let fallback_ver = resolver
        .snapshot_file_version(&snap, &repo1, "jar", None)
        .await
        .expect("snapshot fallback");
    assert_eq!(fallback_ver, "1-SNAPSHOT");

    // Session unit-instantiation paths: fetch_project Ok, select_coordinate exact & range,
    // artifacts_for with repository_id = None, poms = true, attachments, and resolve_pass edges
    let req = ResolutionRequest::new(coord.clone()).with_artifacts(ArtifactSelection {
        main_artifacts: true,
        poms: true,
        attachments: vec![("sources".to_string(), "jar".to_string())],
    });
    let session = ResolutionSession::new(&resolver, &req);
    let (fetched_proj, repo_id) = session
        .fetch_project(&coord, std::slice::from_ref(&repo1))
        .await
        .expect("fetch_project ok");
    assert_eq!(fetched_proj.artifact_id, "demo");
    assert_eq!(repo_id, "repo1");

    let mut events = Vec::new();
    let exact_selected = session
        .select_coordinate(&coord.key, "1", std::slice::from_ref(&repo1), &mut events)
        .await
        .expect("exact select");
    assert_eq!(exact_selected.version, "1");
    let range_selected = session
        .select_coordinate(
            &coord.key,
            "[1,2]",
            std::slice::from_ref(&repo1),
            &mut events,
        )
        .await
        .expect("range select");
    assert_eq!(range_selected.version, "2");

    let mut no_repo_model = (*effective_model(coord.clone(), Vec::new())).clone();
    no_repo_model.repository_id = None;
    let selected_artifacts = session
        .artifacts_for(NodeId(0), &no_repo_model, std::slice::from_ref(&repo1))
        .await
        .expect("artifacts_for");
    assert_eq!(selected_artifacts.len(), 3);

    // resolve_pass edge cases:
    // 1. Local project with include_artifact: true (line 154)
    let local_inc = b"<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
        <artifactId>demo</artifactId><version>1</version></project>";
    let mut inc_req = ResolutionRequest::from_project_bytes(local_inc.to_vec());
    inc_req.roots = vec![ResolutionRoot::ProjectBytes {
        bytes: local_inc.to_vec(),
        include_artifact: true,
    }];
    let res = resolver
        .resolve(&inc_req)
        .await
        .expect("local include_artifact");
    assert_ne!(res.artifacts.len(), 0);

    // 2. Managed optional_explicit (line 197), excluded with None version (line 223),
    //    override ForceVersion/Replace/Exclude with None version (line 266), missing version error
    let a = ArtifactCoordinate::new("org.example", "a", "1").expect("a");
    let b_key = ArtifactKey::new("org.example", "b").expect("b");
    let c_key = ArtifactKey::new("org.example", "c").expect("c");
    let d_key = ArtifactKey::new("org.example", "d").expect("d");
    let e_key = ArtifactKey::new("org.example", "e").expect("e");
    let f_key = ArtifactKey::new("org.example", "f").expect("f");
    let root_xml = b"<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
        <artifactId>root</artifactId><version>1</version>
        <dependencyManagement><dependencies><dependency>
          <groupId>org.example</groupId><artifactId>b</artifactId><version>1</version><optional>true</optional>
        </dependency></dependencies></dependencyManagement>
        <dependencies><dependency><groupId>org.example</groupId><artifactId>a</artifactId><version>1</version>
          <exclusions><exclusion><groupId>org.example</groupId><artifactId>c</artifactId></exclusion></exclusions>
        </dependency></dependencies></project>";
    let mut dep_c = effective_dependency(c_key, "1");
    dep_c.version = None;
    let mut dep_d = effective_dependency(d_key.clone(), "1");
    dep_d.version = None;
    let dep_e = effective_dependency(e_key.clone(), "1");
    let dep_f = effective_dependency(f_key.clone(), "1");
    let f_repl = ArtifactCoordinate::new("org.example", "f-repl", "2").expect("f-repl");
    let req_rich = ResolutionRequest::from_project_bytes(root_xml.to_vec())
        .with_override(OverrideRule::new(
            crate::OverrideMatcher::new("org.example", "d"),
            OverrideAction::Exclude,
        ))
        .with_override(OverrideRule::new(
            crate::OverrideMatcher::new("org.example", "e"),
            OverrideAction::ForceVersion(Version::new("9")),
        ))
        .with_override(OverrideRule::new(
            crate::OverrideMatcher::new("org.example", "f"),
            OverrideAction::Replace(f_repl.clone()),
        ));
    let mut rich_session = ResolutionSession::new(&resolver, &req_rich);
    rich_session.model_cache.insert(
        a.clone(),
        effective_model(
            a.clone(),
            vec![effective_dependency(b_key, "1"), dep_c, dep_d, dep_e, dep_f],
        ),
    );
    let e9 = ArtifactCoordinate::new("org.example", "e", "9").expect("e9");
    rich_session
        .model_cache
        .insert(e9.clone(), effective_model(e9, Vec::new()));
    rich_session
        .model_cache
        .insert(f_repl.clone(), effective_model(f_repl, Vec::new()));
    let rich_res = rich_session.resolve().await.expect("rich session resolve");
    assert!(
        rich_res
            .nodes
            .iter()
            .any(|n| n.status == NodeStatus::Optional)
    );
    assert!(
        rich_res
            .nodes
            .iter()
            .any(|n| n.status == NodeStatus::Excluded)
    );
    assert!(
        rich_res
            .nodes
            .iter()
            .any(|n| n.status == NodeStatus::OverriddenOut)
    );

    // 3. System dependency errors: repository POM declaring system scope, relative path without base_dir, missing file, non-exact version, main_artifacts=false
    let mut repo_sys_dep =
        effective_dependency(ArtifactKey::new("org.example", "sys").expect("sys"), "1");
    repo_sys_dep.scope = ristretto_pom::DependencyScope::System;
    let sys_err_req = ResolutionRequest::new(a.clone()).with_classpath(Classpath::Test);
    let mut sys_err_session = ResolutionSession::new(&resolver, &sys_err_req);
    sys_err_session
        .model_cache
        .insert(a.clone(), effective_model(a, vec![repo_sys_dep]));
    assert!(sys_err_session.resolve().await.is_err());

    let rel_sys_xml = b"<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
        <artifactId>sys-rel</artifactId><version>1</version><dependencies><dependency>
        <groupId>org.example</groupId><artifactId>s</artifactId><version>1</version>
        <scope>system</scope><systemPath>libs/missing.jar</systemPath>
        </dependency></dependencies></project>";
    assert!(
        resolver
            .resolve(
                &ResolutionRequest::from_project_bytes(rel_sys_xml.to_vec())
                    .with_classpath(Classpath::Test)
            )
            .await
            .is_err()
    );
    let ctx_with_base = ResolutionContext {
        base_directory: Some(cache_dir.path().to_path_buf()),
        ..ResolutionContext::default()
    };
    assert!(
        resolver
            .resolve(
                &ResolutionRequest::from_project_bytes(rel_sys_xml.to_vec())
                    .with_classpath(Classpath::Test)
                    .with_context(ctx_with_base.clone())
            )
            .await
            .is_err()
    );
    let range_sys_xml = b"<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
        <artifactId>sys-rng</artifactId><version>1</version><dependencies><dependency>
        <groupId>org.example</groupId><artifactId>s</artifactId><version>[1,2)</version>
        <scope>system</scope><systemPath>sys.jar</systemPath>
        </dependency></dependencies></project>";
    assert!(
        resolver
            .resolve(
                &ResolutionRequest::from_project_bytes(range_sys_xml.to_vec())
                    .with_classpath(Classpath::Test)
                    .with_context(ctx_with_base.clone())
            )
            .await
            .is_err()
    );
    let valid_rel_sys_xml =
        b"<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId>
        <artifactId>sys-ok</artifactId><version>1</version><dependencies><dependency>
        <groupId>org.example</groupId><artifactId>s</artifactId><version>1</version>
        <scope>system</scope><systemPath>sys.jar</systemPath>
        </dependency></dependencies></project>";
    let ok_sys_res = resolver
        .resolve(
            &ResolutionRequest::from_project_bytes(valid_rel_sys_xml.to_vec())
                .with_classpath(Classpath::Test)
                .with_context(ctx_with_base)
                .with_artifacts(ArtifactSelection {
                    main_artifacts: false,
                    poms: false,
                    attachments: Vec::new(),
                }),
        )
        .await
        .expect("relative system path with main_artifacts=false");
    assert_eq!(ok_sys_res.artifacts.len(), 0);

    // 4. Cycle detection + range constraint restart
    let cyc_a = ArtifactCoordinate::new("org.example", "cyc-a", "1").expect("cyc-a");
    let cyc_b = ArtifactCoordinate::new("org.example", "cyc-b", "1").expect("cyc-b");
    let cyc_req = ResolutionRequest::new(cyc_a.clone());
    let mut cyc_session = ResolutionSession::new(&resolver, &cyc_req);
    cyc_session.model_cache.insert(
        cyc_a.clone(),
        effective_model(
            cyc_a.clone(),
            vec![effective_dependency(cyc_b.key.clone(), "1")],
        ),
    );
    cyc_session.model_cache.insert(
        cyc_b.clone(),
        effective_model(cyc_b, vec![effective_dependency(cyc_a.key, "1")]),
    );
    let cycle_outcome = cyc_session.resolve().await.expect("cycle resolution");
    assert!(
        cycle_outcome
            .nodes
            .iter()
            .any(|n| n.status == NodeStatus::Cycle)
    );

    // Range constraint restart (demo selected as 2, then constrained by [1,1] -> restart with forced 1)
    let r_a = ArtifactCoordinate::new("org.example", "ra", "1").expect("ra");
    let r_b = ArtifactCoordinate::new("org.example", "rb", "1").expect("rb");
    let demo1 = ArtifactCoordinate::new("org.example", "demo", "1").expect("demo1");
    let demo2 = ArtifactCoordinate::new("org.example", "demo", "2").expect("demo2");
    let rng_req = ResolutionRequest::new(r_a.clone());
    let mut rng_session = ResolutionSession::new(&resolver, &rng_req);
    rng_session.model_cache.insert(
        r_a.clone(),
        effective_model(
            r_a,
            vec![
                effective_dependency(demo2.key.clone(), "[1,2]"),
                effective_dependency(r_b.key.clone(), "1"),
            ],
        ),
    );
    rng_session.model_cache.insert(
        r_b.clone(),
        effective_model(r_b, vec![effective_dependency(demo1.key.clone(), "[1,1]")]),
    );
    rng_session
        .model_cache
        .insert(demo1.clone(), effective_model(demo1, Vec::new()));
    rng_session
        .model_cache
        .insert(demo2.clone(), effective_model(demo2, Vec::new()));
    let range_outcome = rng_session.resolve().await.expect("range restart resolve");
    assert!(
        range_outcome
            .nodes
            .iter()
            .any(|n| n.coordinate.to_string() == "org.example:demo:1")
    );
}
