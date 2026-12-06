use super::{
    EMPTY_DEPENDENCIES, MemoryDestination, dependency, fixture_repository, pom, publish, resolver,
};
use bytes::Bytes;
use ristretto_resolver::{
    ArtifactCoordinate, ArtifactKey, ArtifactSelection, Authentication, BoxFuture,
    CertificateEncoding, Error, HttpTransport, Mirror, Proxy, RemoteRepository, ResolutionContext,
    ResolutionRequest, Resolver, Result, SecretString, TlsConfiguration, Transport,
    TransportRequest, TransportResponse,
};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use url::Url;

#[test]
fn configures_tls_trust_through_the_public_transport_api() -> Result<()> {
    let configuration = TlsConfiguration::default()
        .with_pem_certificate(b"PEM certificate".to_vec())
        .with_der_certificate(vec![1, 2, 3])
        .only_configured_roots();
    let transport = HttpTransport::with_tls(configuration);
    assert!(!transport.tls().default_roots);
    assert_eq!(transport.tls().trust_anchors.len(), 2);
    assert_eq!(
        transport
            .tls()
            .trust_anchors
            .first()
            .map(|anchor| anchor.encoding),
        Some(CertificateEncoding::Pem)
    );
    Resolver::builder().transport(Arc::new(transport)).build()?;
    Ok(())
}

#[derive(Debug)]
struct RepositoryAwareTransport;

#[derive(Debug, Clone)]
struct RecordingTransport {
    repositories: Arc<Mutex<Vec<RemoteRepository>>>,
}

impl Transport for RecordingTransport {
    fn supports(&self, scheme: &str) -> bool {
        scheme == "memory"
    }

    fn get<'a>(
        &'a self,
        request: &'a TransportRequest,
    ) -> BoxFuture<'a, Result<Option<TransportResponse>>> {
        Box::pin(async move {
            self.repositories
                .lock()
                .map_err(|error| Error::InvalidConfiguration(error.to_string()))?
                .push(request.repository.clone());
            let xml = pom("org.test", "secured", "1.0", "", EMPTY_DEPENDENCIES);
            Ok(Some(TransportResponse {
                body: Box::pin(futures_util::stream::once(
                    async move { Ok(Bytes::from(xml)) },
                )),
                content_length: None,
                from_cache: false,
            }))
        })
    }
}

impl Transport for RepositoryAwareTransport {
    fn supports(&self, scheme: &str) -> bool {
        scheme == "memory"
    }

    fn get<'a>(
        &'a self,
        request: &'a TransportRequest,
    ) -> BoxFuture<'a, Result<Option<TransportResponse>>> {
        Box::pin(async move {
            let version = if request.repository.id == "tenant-a" {
                "1.0"
            } else {
                "2.0"
            };
            let xml = format!(
                "<metadata><groupId>org.test</groupId><artifactId>isolated</artifactId>\
                 <versioning><versions><version>{version}</version></versions></versioning></metadata>"
            );
            Ok(Some(TransportResponse {
                body: Box::pin(futures_util::stream::once(
                    async move { Ok(Bytes::from(xml)) },
                )),
                content_length: None,
                from_cache: false,
            }))
        })
    }
}

#[tokio::test]
async fn session_cache_is_isolated_by_repository_identity() -> Result<()> {
    let repositories = vec![
        RemoteRepository::new("tenant-a", "memory://repository/")?,
        RemoteRepository::new("tenant-b", "memory://repository/")?,
    ];
    let resolver = Resolver::builder()
        .repositories(repositories)
        .transport(Arc::new(RepositoryAwareTransport))
        .build()?;
    let listing = resolver
        .available_versions(&ArtifactKey::new("org.test", "isolated")?)
        .await?;

    assert_eq!(
        listing
            .versions
            .iter()
            .map(|version| version.version.to_string())
            .collect::<Vec<_>>(),
        ["1.0", "2.0"]
    );
    Ok(())
}

#[tokio::test]
async fn exposes_the_staged_resolution_pipeline() -> Result<()> {
    let repository = fixture_repository()?;
    let resolver = resolver(repository.path(), None)?;
    let coordinate = ArtifactCoordinate::new("org.test", "app", "1.0")?;

    let loaded = resolver.model_loader().load(&coordinate).await?;
    assert_eq!(loaded.coordinate, coordinate);
    assert_eq!(loaded.project.artifact_id, "app");
    let versions = resolver
        .model_loader()
        .available_versions(&ArtifactKey::new("org.test", "common")?)
        .await?;
    assert_eq!(versions.versions.len(), 4);

    let model = resolver
        .effective_model_builder()
        .build(
            ristretto_resolver::ResolutionRoot::Artifact(coordinate.clone()),
            ResolutionContext::default(),
        )
        .await?;
    assert_eq!(model.coordinate, coordinate);
    assert!(!model.dependencies.is_empty());

    let request = ResolutionRequest::new(coordinate)
        .with_conflict_policy(ristretto_resolver::ConflictPolicy::NearestFirst);
    let resolution = resolver.graph_resolver().resolve(&request).await?;
    let report = resolver
        .materializer()
        .materialize(&resolution, &MemoryDestination)
        .await?;
    assert_eq!(report.artifacts.len(), resolution.artifacts.len());
    let repositories = resolution.repositories.clone();
    let (locked, report) = resolver
        .materializer()
        .materialize_lock(resolution.to_lock()?, repositories, &MemoryDestination)
        .await?;
    assert!(!locked.repository_fallback);
    assert_eq!(report.artifacts.len(), locked.artifacts.len());

    let local_model = pom(
        "org.test",
        "app",
        "1.0",
        "",
        &dependency("org.test", "alpha", "1.0"),
    );
    let local_request = ResolutionRequest::from_project_bytes(local_model)
        .with_artifacts(ArtifactSelection::default());
    let mut local_request = local_request;
    if let Some(ristretto_resolver::ResolutionRoot::ProjectBytes {
        include_artifact, ..
    }) = local_request.roots.first_mut()
    {
        *include_artifact = true;
    }
    let local_resolution = resolver.resolve(&local_request).await?;
    assert!(local_resolution.artifacts.iter().any(|artifact| {
        artifact.node == ristretto_resolver::NodeId(0)
            && artifact.coordinate.to_string() == "org.test:app:1.0"
    }));
    assert!(
        local_resolution
            .nodes
            .first()
            .is_some_and(|node| node.repository_id.is_some())
    );
    let downloaded = resolver
        .download(&local_resolution, &MemoryDestination)
        .await?;
    assert_eq!(downloaded.artifacts.len(), local_resolution.artifacts.len());
    Ok(())
}

#[tokio::test]
async fn validates_builder_requests_and_offline_transport_boundaries() -> Result<()> {
    assert!(
        Resolver::builder()
            .repositories(Vec::new())
            .build()
            .is_err()
    );
    assert!(Resolver::builder().transports(Vec::new()).build().is_err());
    assert!(
        Resolver::builder()
            .repositories(vec![RemoteRepository::new(
                "__system",
                "https://repo.example/"
            )?])
            .build()
            .is_err()
    );
    assert!(
        Resolver::builder()
            .repositories(vec![
                RemoteRepository::new("duplicate", "https://one.example/")?,
                RemoteRepository::new("duplicate", "https://two.example/")?,
            ])
            .build()
            .is_err()
    );

    let unsupported = Resolver::builder()
        .repositories(vec![RemoteRepository::new(
            "memory",
            "memory://repository/",
        )?])
        .build()?;
    assert!(matches!(
        unsupported
            .available_versions(&ArtifactKey::new("org.test", "missing")?)
            .await,
        Err(Error::UnsupportedTransport(_))
    ));

    let offline = Resolver::builder()
        .repositories(vec![RemoteRepository::new(
            "offline",
            "https://offline.example/",
        )?])
        .offline(true)
        .build()?;
    assert!(matches!(
        offline
            .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
                "org.test", "missing", "1.0"
            )?))
            .await,
        Err(Error::Offline(_))
    ));

    let mut empty = ResolutionRequest::from_project_bytes(
        b"<project><modelVersion>4.0.0</modelVersion><groupId>org.test</groupId>\
          <artifactId>empty</artifactId><version>1</version></project>"
            .to_vec(),
    )
    .with_context(ResolutionContext::default())
    .with_transitive_repositories(false)
    .with_artifacts(ArtifactSelection::default());
    empty.roots.clear();
    assert!(matches!(
        unsupported.resolve(&empty).await,
        Err(Error::InvalidConfiguration(_))
    ));
    Ok(())
}

#[tokio::test]
async fn routes_mirror_authentication_and_proxy_configuration_to_transport() -> Result<()> {
    let mut source = RemoteRepository::new("private", "memory://private/")?;
    source.snapshots = ristretto_resolver::RepositoryPolicy::disabled();

    let mut proxy = Proxy::new("https://proxy.example/")?;
    proxy.authentication = Some(Authentication::Basic {
        username: "proxy-user".to_string(),
        password: SecretString::new("proxy-secret"),
    });
    proxy.non_proxy_hosts = vec!["localhost|*.internal".to_string()];

    let mut mirror_repository = RemoteRepository::new("private-mirror", "memory://mirror/")?;
    mirror_repository.authentication = Some(Authentication::Bearer(SecretString::new("token")));
    mirror_repository.proxy = Some(proxy.clone());
    let mirror = Mirror {
        repository: mirror_repository,
        mirror_of: "private".to_string(),
    };
    let repositories = Arc::new(Mutex::new(Vec::new()));
    let transport = RecordingTransport {
        repositories: Arc::clone(&repositories),
    };
    let resolver = Resolver::builder()
        .repositories(vec![source.clone()])
        .mirror(mirror)
        .transport(Arc::new(transport))
        .build()?;

    let loaded = resolver
        .model_loader()
        .load(&ArtifactCoordinate::new("org.test", "secured", "1.0")?)
        .await?;

    assert_eq!(loaded.repository_id, "private-mirror");
    let repositories = repositories
        .lock()
        .map_err(|error| Error::InvalidConfiguration(error.to_string()))?;
    assert!(!repositories.is_empty());
    assert!(repositories.iter().all(|repository| {
        repository.id == "private-mirror"
            && repository.releases == source.releases
            && repository.snapshots == source.snapshots
            && repository.authentication == Some(Authentication::Bearer(SecretString::new("token")))
            && repository.proxy.as_ref() == Some(&proxy)
    }));
    Ok(())
}

#[tokio::test]
async fn retains_transitive_repositories_for_download() -> Result<()> {
    let primary = fixture_repository()?;
    let secondary = TempDir::new()?;
    publish(
        secondary.path(),
        "org.secondary",
        "child",
        "1.0",
        &pom("org.secondary", "child", "1.0", "", EMPTY_DEPENDENCIES),
    )?;
    let secondary_url = Url::from_directory_path(secondary.path()).map_err(|()| {
        Error::InvalidConfiguration("invalid secondary repository path".to_string())
    })?;
    let declaring_pom = format!(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion><groupId>org.test</groupId>
          <artifactId>repository-declarer</artifactId><version>1.0</version>
          <repositories><repository><id>fixture</id><url>{secondary_url}</url></repository></repositories>
          <dependencies>{}</dependencies>
        </project>"#,
        dependency("org.secondary", "child", "1.0")
    );
    publish(
        primary.path(),
        "org.test",
        "repository-declarer",
        "1.0",
        &declaring_pom,
    )?;
    publish(
        primary.path(),
        "org.test",
        "repository-app",
        "1.0",
        &pom(
            "org.test",
            "repository-app",
            "1.0",
            "",
            &dependency("org.test", "repository-declarer", "1.0"),
        ),
    )?;

    let resolver = resolver(primary.path(), None)?;
    let resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "repository-app",
            "1.0",
        )?))
        .await?;
    assert!(
        resolution
            .repositories
            .iter()
            .any(|repository| repository.id.starts_with("fixture~declared-"))
    );
    let report = resolver.download(&resolution, &MemoryDestination).await?;
    assert_eq!(report.artifacts.len(), 3);

    let disabled = resolver
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new(
                "org.test",
                "repository-app",
                "1.0",
            )?)
            .with_transitive_repositories(false),
        )
        .await;
    assert!(matches!(disabled, Err(Error::ArtifactNotFound(_))));

    let local = resolver
        .resolve(
            &ResolutionRequest::from_project_bytes(declaring_pom)
                .with_transitive_repositories(false),
        )
        .await?;
    assert!(
        local
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.secondary:child:1.0")
    );
    Ok(())
}
