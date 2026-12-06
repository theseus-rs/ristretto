#![expect(
    clippy::too_many_lines,
    reason = "coverage tests enumerate independent resolver boundary conditions"
)]

mod boundaries;
mod helpers;

use super::session::ResolutionSession;
use super::{EffectiveDependency, EffectiveModel, ResolutionRequest, Resolver};
use crate::{
    ArtifactCoordinate, ArtifactDestination, ArtifactKey, ArtifactTransaction, BoxFuture,
    DependencyNode, Error, NodeId, NodeStatus, RemoteRepository, Resolution, ResolutionContext,
    ResolvedArtifact, ResourceKind, Result, Transport, TransportRequest,
};
use bytes::Bytes;
use futures_util::stream;
use ristretto_pom::DependencyScope::Compile;
use ristretto_pom::Project;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
enum TestBehavior {
    Missing,
    TransportError,
    StreamError,
    Bytes,
    LengthMismatch,
    Oversized,
    MalformedChecksum,
    Metadata,
    InvalidSnapshot,
}

#[derive(Debug)]
struct TestTransport(TestBehavior);

impl Transport for TestTransport {
    fn supports(&self, scheme: &str) -> bool {
        scheme == "memory"
    }

    fn get<'a>(
        &'a self,
        request: &'a TransportRequest,
    ) -> BoxFuture<'a, Result<Option<crate::TransportResponse>>> {
        Box::pin(async move {
            match self.0 {
                TestBehavior::Missing => Ok(None),
                TestBehavior::TransportError => Err(Error::Transport {
                    url: request.url.clone(),
                    message: "scripted transport failure".to_string(),
                }),
                TestBehavior::StreamError => Ok(Some(crate::TransportResponse {
                    body: Box::pin(stream::once(async {
                        Err(Error::Destination("scripted stream failure".to_string()))
                    })),
                    content_length: None,
                    from_cache: false,
                })),
                TestBehavior::Bytes => Ok(Some(crate::TransportResponse {
                    body: Box::pin(stream::once(async { Ok(Bytes::from_static(b"artifact")) })),
                    content_length: Some(8),
                    from_cache: false,
                })),
                TestBehavior::LengthMismatch => Ok(Some(crate::TransportResponse {
                    body: Box::pin(stream::once(async { Ok(Bytes::from_static(b"artifact")) })),
                    content_length: Some(99),
                    from_cache: false,
                })),
                TestBehavior::Oversized => Ok(Some(crate::TransportResponse {
                    body: Box::pin(stream::once(async {
                        Ok(Bytes::from(vec![0u8; 16 * 1024 * 1024 + 1]))
                    })),
                    content_length: None,
                    from_cache: false,
                })),
                TestBehavior::MalformedChecksum => {
                    if request.kind == ResourceKind::Checksum {
                        Ok(Some(crate::TransportResponse {
                            body: Box::pin(stream::once(async {
                                Ok(Bytes::from_static(b"not-a-checksum"))
                            })),
                            content_length: None,
                            from_cache: false,
                        }))
                    } else {
                        Ok(None)
                    }
                }
                TestBehavior::Metadata => Ok(Some(crate::TransportResponse {
                    body: Box::pin(stream::once(async {
                        Ok(Bytes::from_static(
                            b"<metadata><groupId>org.example</groupId>\
                              <artifactId>demo</artifactId><versioning><versions>\
                              <version>1</version></versions></versioning></metadata>",
                        ))
                    })),
                    content_length: None,
                    from_cache: false,
                })),
                TestBehavior::InvalidSnapshot => {
                    if request.kind == ResourceKind::SnapshotMetadata {
                        Ok(Some(crate::TransportResponse {
                            body: Box::pin(stream::once(async {
                                Ok(Bytes::from_static(
                                    b"<metadata><groupId>org.example</groupId>\
                                      <artifactId>demo</artifactId>\
                                      <version>1-SNAPSHOT</version><versioning>\
                                      <snapshotVersions><snapshotVersion>\
                                      <extension>jar</extension><value>..</value>\
                                      </snapshotVersion></snapshotVersions>\
                                      </versioning></metadata>",
                                ))
                            })),
                            content_length: None,
                            from_cache: false,
                        }))
                    } else {
                        Ok(None)
                    }
                }
            }
        })
    }
}

#[derive(Debug, Default)]
struct Sink;

#[derive(Debug, Default)]
struct SinkTransaction(Vec<u8>);

impl ArtifactDestination for Sink {
    type Transaction = SinkTransaction;
    type Output = Vec<u8>;

    fn begin<'a>(
        &'a self,
        _artifact: &'a ResolvedArtifact,
    ) -> BoxFuture<'a, Result<Self::Transaction>> {
        Box::pin(async { Ok(SinkTransaction::default()) })
    }
}

impl ArtifactTransaction for SinkTransaction {
    type Output = Vec<u8>;

    fn write(&mut self, chunk: Bytes) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.0.extend_from_slice(&chunk);
            Ok(())
        })
    }

    fn commit(self) -> BoxFuture<'static, Result<Self::Output>> {
        Box::pin(async move { Ok(self.0) })
    }

    fn abort(self) -> BoxFuture<'static, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[expect(
    clippy::expect_used,
    reason = "the scripted resolver fixture must use a valid test configuration"
)]
fn scripted_resolver(
    repository: RemoteRepository,
    behavior: TestBehavior,
) -> (Resolver, RemoteRepository) {
    let resolver = Resolver::builder()
        .repositories(vec![repository.clone()])
        .transports(vec![Arc::new(TestTransport(behavior))])
        .build()
        .expect("scripted resolver");
    (resolver, repository)
}

#[expect(
    clippy::expect_used,
    reason = "the scripted resolution fixture must construct a valid artifact URL"
)]
fn scripted_resolution(repository: RemoteRepository, coordinate: ArtifactCoordinate) -> Resolution {
    let artifact = ResolvedArtifact {
        node: NodeId(0),
        file_version: coordinate.version.clone(),
        repository_id: repository.id.clone(),
        url: repository
            .resource_url(&coordinate.artifact_path())
            .expect("artifact URL"),
        coordinate: coordinate.clone(),
    };
    Resolution {
        roots: vec![NodeId(0)],
        nodes: vec![DependencyNode {
            id: NodeId(0),
            requested: Some(coordinate.clone()),
            coordinate,
            scope: Compile,
            optional: false,
            depth: 0,
            status: NodeStatus::Selected,
            events: Vec::new(),
            repository_id: Some(repository.id.clone()),
        }],
        edges: Vec::new(),
        artifacts: vec![artifact],
        repositories: vec![repository],
        diagnostics: Vec::new(),
        repository_fallback: true,
    }
}

fn effective_dependency(key: ArtifactKey, version: impl Into<String>) -> EffectiveDependency {
    EffectiveDependency {
        key,
        version: Some(version.into()),
        scope: Compile,
        scope_explicit: false,
        system_path: None,
        optional: false,
        optional_explicit: false,
        exclusions: BTreeSet::new(),
    }
}

fn effective_model(
    coordinate: ArtifactCoordinate,
    dependencies: Vec<EffectiveDependency>,
) -> Arc<EffectiveModel> {
    Arc::new(EffectiveModel {
        coordinate,
        packaging: "jar".to_string(),
        properties: BTreeMap::new(),
        dependency_management: BTreeMap::new(),
        dependencies,
        repositories: Vec::new(),
        relocation: None,
        repository_id: Some(crate::CENTRAL_REPOSITORY_ID.to_string()),
    })
}

#[expect(
    clippy::expect_used,
    reason = "test project fixtures must contain valid POM XML"
)]
fn project(xml: &str) -> Project {
    Project::from_reader(Cursor::new(xml.as_bytes())).expect("test project")
}

#[expect(
    clippy::expect_used,
    reason = "the effective-model fixture must use a valid resolver configuration"
)]
async fn build_test_project(
    project: Project,
    context: ResolutionContext,
    mut stack: Vec<ArtifactCoordinate>,
) -> Result<EffectiveModel> {
    let resolver = Resolver::builder().build().expect("resolver");
    let request =
        ResolutionRequest::from_project_bytes(b"<project/>".to_vec()).with_context(context.clone());
    let repositories = resolver.repositories.clone();
    let mut session = ResolutionSession::new(&resolver, &request);
    session
        .build_effective_model_with_context(
            project,
            None,
            None,
            &repositories,
            &mut stack,
            &context,
        )
        .await
}
