use super::{ResolutionRequest, Resolver, SYSTEM_REPOSITORY_ID};
use crate::metadata::RepositoryMetadata;
use crate::{
    ArtifactCoordinate, ArtifactDestination, ArtifactTransaction, ChecksumPolicy, DownloadReport,
    DownloadedArtifact, Error, RemoteRepository, RepositoryPolicy, Resolution, ResolvedArtifact,
    ResourceKind, Result, TransportRequest, VerifiedChecksum,
};
use futures_util::StreamExt;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use std::fmt::Write;
use std::io::Cursor;
use std::sync::Arc;
use url::Url;

impl Resolver {
    /// Streams every selected artifact to a transactional destination.
    ///
    /// # Errors
    ///
    /// Returns an error after aborting the active transaction if transport, checksum validation, or
    /// destination writing fails. Earlier committed artifacts remain committed.
    #[expect(
        clippy::too_many_lines,
        reason = "download keeps repository fallback, checksum verification, cache, and destination transactions in one failure-safe pipeline"
    )]
    pub async fn download<D>(
        &self,
        resolution: &Resolution,
        destination: &D,
    ) -> Result<DownloadReport<D::Output>>
    where
        D: ArtifactDestination,
        D::Output: 'static,
        D::Transaction: 'static,
    {
        let mut report = DownloadReport {
            artifacts: Vec::new(),
            diagnostics: Vec::new(),
        };
        for artifact in &resolution.artifacts {
            drop(ArtifactCoordinate::from_key(
                artifact.coordinate.key.clone(),
                artifact.coordinate.version.clone(),
            )?);
            drop(ArtifactCoordinate::from_key(
                artifact.coordinate.key.clone(),
                artifact.file_version.clone(),
            )?);
            let preferred_repository = resolution
                .repositories
                .iter()
                .find(|repository| repository.id == artifact.repository_id)
                .ok_or_else(|| {
                    Error::InvalidConfiguration(
                        [
                            "resolution omitted repository '",
                            &artifact.repository_id,
                            "'",
                        ]
                        .concat(),
                    )
                })?;
            if preferred_repository.id == SYSTEM_REPOSITORY_ID {
                preferred_repository.validate_resource_url(&artifact.url)?;
            } else {
                let expected_url = preferred_repository.resource_url(
                    &artifact
                        .coordinate
                        .artifact_path_with_version(&artifact.file_version),
                )?;
                if artifact.url != expected_url {
                    return Err(Error::InvalidConfiguration(format!(
                        "artifact URL does not match {} in repository '{}'",
                        artifact.coordinate, preferred_repository.id
                    )));
                }
            }

            let mut candidate_repositories = vec![preferred_repository];
            if resolution.repository_fallback && preferred_repository.id != SYSTEM_REPOSITORY_ID {
                candidate_repositories.extend(resolution.repositories.iter().filter(
                    |repository| {
                        repository.id != preferred_repository.id
                            && repository.id != SYSTEM_REPOSITORY_ID
                            && repository.accepts_version(&artifact.coordinate.version)
                    },
                ));
            }
            let mut downloaded = None;
            let mut found_without_checksum = false;
            let mut last_failure = None;
            for repository in candidate_repositories {
                if repository.id != SYSTEM_REPOSITORY_ID
                    && !repository.accepts_version(&artifact.coordinate.version)
                {
                    continue;
                }
                let candidate = if repository.id == preferred_repository.id {
                    artifact.clone()
                } else {
                    match self.artifact_for_repository(artifact, repository).await {
                        Ok(candidate) => candidate,
                        Err(error) => {
                            last_failure = Some(error);
                            continue;
                        }
                    }
                };
                let policy = repository.policy_for(&candidate.coordinate.version);
                let expected = if policy.checksum == ChecksumPolicy::Ignore {
                    None
                } else {
                    match self.fetch_checksum(repository, &candidate.url).await {
                        Ok(checksum) => checksum,
                        Err(error) => {
                            last_failure = Some(error);
                            continue;
                        }
                    }
                };
                let response = match self
                    .fetch_stream(repository, &candidate.url, ResourceKind::Artifact)
                    .await
                {
                    Ok(Some(response)) => response,
                    Ok(None) => continue,
                    Err(error) => {
                        last_failure = Some(error);
                        continue;
                    }
                };
                if expected.is_none() && policy.checksum == ChecksumPolicy::Fail {
                    found_without_checksum = true;
                    continue;
                }
                match self
                    .deliver_candidate(
                        candidate.clone(),
                        repository,
                        expected,
                        response,
                        destination,
                    )
                    .await
                {
                    Ok(delivered) => {
                        if delivered.checksum.is_none() && policy.checksum == ChecksumPolicy::Warn {
                            report.diagnostics.push(format!(
                                "repository '{}' did not publish a supported checksum for {}",
                                repository.id, candidate.coordinate
                            ));
                        }
                        downloaded = Some(delivered);
                        break;
                    }
                    Err(error) => {
                        last_failure = Some(error);
                    }
                }
            }
            if let Some(downloaded) = downloaded {
                report.artifacts.push(downloaded);
            } else if let Some(error) = last_failure {
                return Err(error);
            } else if found_without_checksum {
                return Err(Error::MissingChecksum(artifact.coordinate.clone()));
            } else {
                return Err(Error::ArtifactNotFound(artifact.coordinate.clone()));
            }
        }
        Ok(report)
    }

    async fn deliver_candidate<D>(
        &self,
        artifact: ResolvedArtifact,
        repository: &RemoteRepository,
        expected: Option<VerifiedChecksum>,
        mut response: crate::TransportResponse,
        destination: &D,
    ) -> Result<DownloadedArtifact<D::Output>>
    where
        D: ArtifactDestination,
        D::Output: 'static,
        D::Transaction: 'static,
    {
        #[cfg(target_family = "wasm")]
        let _ = repository;
        let mut transaction = destination.begin(&artifact).await?;
        #[cfg(not(target_family = "wasm"))]
        let mut cache_transaction = if response.from_cache || repository.id == SYSTEM_REPOSITORY_ID
        {
            crate::cache::CacheTransaction::Disabled
        } else if let Some(cache) = &self.file_cache {
            cache.begin_artifact(&artifact, repository).await?
        } else {
            crate::cache::CacheTransaction::Disabled
        };
        let mut digester = expected
            .as_ref()
            .map(|checksum| ChecksumDigester::new(&checksum.algorithm));
        let expected_length = response.content_length;
        let mut received_length = 0u64;
        let transfer_result = async {
            while let Some(chunk) = response.body.next().await {
                let chunk = chunk?;
                received_length += chunk.len() as u64;
                if let Some(digester) = &mut digester {
                    digester.update(&chunk);
                }
                transaction.write(chunk.clone()).await?;
                #[cfg(not(target_family = "wasm"))]
                cache_transaction.write(chunk).await?;
            }
            if let Some(expected_length) = expected_length
                && expected_length != received_length
            {
                return Err(Error::Transport {
                    url: artifact.url.clone(),
                    message: format!(
                        "artifact response length mismatch: expected {expected_length}, received \
                         {received_length}"
                    ),
                });
            }
            Ok::<(), Error>(())
        }
        .await;
        if let Err(error) = transfer_result {
            drop(transaction.abort().await);
            #[cfg(not(target_family = "wasm"))]
            cache_transaction.abort().await;
            return Err(error);
        }
        let verified = if let (Some(expected), Some(digester)) = (expected, digester) {
            let actual = digester.finish();
            if !actual.eq_ignore_ascii_case(&expected.value) {
                drop(transaction.abort().await);
                #[cfg(not(target_family = "wasm"))]
                cache_transaction.abort().await;
                return Err(Error::ChecksumMismatch {
                    coordinate: artifact.coordinate.clone(),
                    expected: expected.value,
                    actual,
                });
            }
            Some(expected)
        } else {
            None
        };
        #[cfg(not(target_family = "wasm"))]
        if let Err(error) = cache_transaction.commit().await {
            drop(transaction.abort().await);
            return Err(error);
        }
        let output = transaction.commit().await?;
        Ok(DownloadedArtifact {
            artifact,
            output,
            checksum: verified,
        })
    }

    /// Resolves and then downloads a request.
    ///
    /// # Errors
    ///
    /// Returns any graph resolution or artifact download error.
    pub async fn resolve_and_download<D>(
        &self,
        request: &ResolutionRequest,
        destination: &D,
    ) -> Result<(Resolution, DownloadReport<D::Output>)>
    where
        D: ArtifactDestination,
        D::Output: 'static,
        D::Transaction: 'static,
    {
        let resolution = self.resolve(request).await?;
        let report = self.download(&resolution, destination).await?;
        Ok((resolution, report))
    }

    pub(super) fn apply_mirrors(&self, repositories: &[RemoteRepository]) -> Vec<RemoteRepository> {
        let mut result = Vec::new();
        for repository in repositories {
            let already_mirrored = self.mirrors.iter().any(|mirror| {
                mirror.repository.id == repository.id && mirror.repository.url == repository.url
            });
            let mirror = if already_mirrored {
                None
            } else {
                self.mirrors
                    .iter()
                    .find(|mirror| mirror.exactly_matches(repository))
                    .or_else(|| {
                        self.mirrors
                            .iter()
                            .find(|mirror| mirror.matches(repository))
                    })
            };
            let effective = mirror.map_or_else(
                || repository.clone(),
                |mirror| {
                    let mut effective = mirror.repository.clone();
                    effective.releases = repository.releases;
                    effective.snapshots = repository.snapshots;
                    effective
                },
            );
            if let Some(known) = result.iter_mut().find(|known: &&mut RemoteRepository| {
                known.id == effective.id && known.url == effective.url
            }) {
                merge_repository_policy(&mut known.releases, effective.releases);
                merge_repository_policy(&mut known.snapshots, effective.snapshots);
            } else {
                result.push(effective);
            }
        }
        result
    }

    pub(super) async fn fetch_small(
        &self,
        repository: &RemoteRepository,
        url: &str,
        kind: ResourceKind,
    ) -> Result<Option<Vec<u8>>> {
        repository.validate_resource_url(url)?;
        let cache_key = (repository.id.clone(), url.to_string());
        let cached = self
            .session_cache
            .lock()
            .map_err(|error| Error::InvalidConfiguration(error.to_string()))?
            .get(&cache_key)
            .cloned();
        if let Some(bytes) = cached {
            return Ok(Some((*bytes).clone()));
        }
        #[cfg(not(target_family = "wasm"))]
        if let Some(cache) = &self.file_cache
            && let Some(mut response) = cache.response(repository, url, kind, self.offline).await?
        {
            let expected_length = response.content_length;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.body.next().await {
                let chunk = chunk?;
                if bytes.len().saturating_add(chunk.len()) > 16 * 1024 * 1024 {
                    return Err(Error::Transport {
                        url: url.to_string(),
                        message: "metadata or POM exceeded the 16 MiB safety limit".to_string(),
                    });
                }
                bytes.extend_from_slice(&chunk);
            }
            validate_response_length(url, expected_length, bytes.len())?;
            self.session_cache
                .lock()
                .map_err(|error| Error::InvalidConfiguration(error.to_string()))?
                .insert(cache_key.clone(), Arc::new(bytes.clone()));
            return Ok(Some(bytes));
        }
        let Some(mut response) = self.fetch_stream(repository, url, kind).await? else {
            return Ok(None);
        };
        let expected_length = response.content_length;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.body.next().await {
            let chunk = chunk?;
            if bytes.len().saturating_add(chunk.len()) > 16 * 1024 * 1024 {
                return Err(Error::Transport {
                    url: url.to_string(),
                    message: "metadata or POM exceeded the 16 MiB safety limit".to_string(),
                });
            }
            bytes.extend_from_slice(&chunk);
        }
        validate_response_length(url, expected_length, bytes.len())?;
        self.session_cache
            .lock()
            .map_err(|error| Error::InvalidConfiguration(error.to_string()))?
            .insert(cache_key, Arc::new(bytes.clone()));
        #[cfg(not(target_family = "wasm"))]
        if let Some(cache) = &self.file_cache {
            cache.store_small(repository, url, &bytes).await?;
        }
        Ok(Some(bytes))
    }

    async fn fetch_stream(
        &self,
        repository: &RemoteRepository,
        url: &str,
        kind: ResourceKind,
    ) -> Result<Option<crate::TransportResponse>> {
        repository.validate_resource_url(url)?;
        #[cfg(not(target_family = "wasm"))]
        if let Some(cache) = &self.file_cache
            && let Some(response) = cache.response(repository, url, kind, self.offline).await?
        {
            return Ok(Some(response));
        }
        let scheme = Url::parse(url)?.scheme().to_string();
        if self.offline && scheme != "file" {
            return Err(Error::Offline(url.to_string()));
        }
        let transport = self
            .transports
            .iter()
            .rev()
            .find(|transport| transport.supports(&scheme))
            .ok_or_else(|| Error::UnsupportedTransport(scheme.clone()))?;
        transport
            .get(&TransportRequest {
                url: url.to_string(),
                repository: repository.clone(),
                kind,
            })
            .await
    }

    async fn fetch_checksum(
        &self,
        repository: &RemoteRepository,
        artifact_url: &str,
    ) -> Result<Option<VerifiedChecksum>> {
        for (extension, algorithm) in [
            ("sha512", "SHA-512"),
            ("sha256", "SHA-256"),
            ("sha1", "SHA-1"),
            ("md5", "MD5"),
        ] {
            let url = [artifact_url, ".", extension].concat();
            let bytes = match self
                .fetch_small(repository, &url, ResourceKind::Checksum)
                .await
            {
                Ok(bytes) => bytes,
                Err(Error::Offline(_)) => None,
                Err(error) => return Err(error),
            };
            if let Some(bytes) = bytes {
                let value = parse_checksum(&bytes, algorithm).ok_or_else(|| Error::Transport {
                    url,
                    message: ["malformed ", algorithm, " checksum"].concat(),
                })?;
                return Ok(Some(VerifiedChecksum {
                    algorithm: algorithm.to_string(),
                    value,
                }));
            }
        }
        Ok(None)
    }

    pub(super) async fn snapshot_file_version(
        &self,
        coordinate: &ArtifactCoordinate,
        repository: &RemoteRepository,
        extension: &str,
        classifier: Option<&str>,
    ) -> Result<String> {
        if !coordinate.version.ends_with("-SNAPSHOT") {
            return Ok(coordinate.version.clone());
        }
        let url = repository.resource_url(&coordinate.snapshot_metadata_path())?;
        let Some(bytes) = self
            .fetch_small(repository, &url, ResourceKind::SnapshotMetadata)
            .await?
        else {
            return Ok(coordinate.version.clone());
        };
        let metadata: RepositoryMetadata = quick_xml::de::from_reader(Cursor::new(bytes))?;
        if !metadata.matches_coordinate(coordinate) {
            return Err(Error::Transport {
                url,
                message: format!(
                    "snapshot metadata coordinates do not match requested artifact {coordinate}"
                ),
            });
        }
        let file_version = metadata
            .snapshot_version(&coordinate.version, extension, classifier)
            .unwrap_or_else(|| coordinate.version.clone());
        drop(ArtifactCoordinate::from_key(
            coordinate.key.clone(),
            file_version.clone(),
        )?);
        Ok(file_version)
    }

    async fn artifact_for_repository(
        &self,
        artifact: &ResolvedArtifact,
        repository: &RemoteRepository,
    ) -> Result<ResolvedArtifact> {
        let file_version = self
            .snapshot_file_version(
                &artifact.coordinate,
                repository,
                &artifact.coordinate.key.extension,
                artifact.coordinate.key.classifier.as_deref(),
            )
            .await?;
        let path = artifact
            .coordinate
            .artifact_path_with_version(&file_version);
        Ok(ResolvedArtifact {
            node: artifact.node,
            coordinate: artifact.coordinate.clone(),
            file_version,
            repository_id: repository.id.clone(),
            url: repository.resource_url(&path)?,
        })
    }
}

pub(super) fn merge_repository_policy(target: &mut RepositoryPolicy, candidate: RepositoryPolicy) {
    if !target.enabled && candidate.enabled {
        *target = candidate;
    }
}

fn validate_response_length(url: &str, expected: Option<u64>, actual: usize) -> Result<()> {
    let actual = actual as u64;
    if let Some(expected) = expected
        && expected != actual
    {
        return Err(Error::Transport {
            url: url.to_string(),
            message: format!("response length mismatch: expected {expected}, received {actual}"),
        });
    }
    Ok(())
}

pub(super) fn parse_checksum(bytes: &[u8], algorithm: &str) -> Option<String> {
    let length = match algorithm {
        "SHA-512" => 128,
        "SHA-256" => 64,
        "SHA-1" => 40,
        "MD5" => 32,
        _ => return None,
    };
    let value = String::from_utf8_lossy(bytes);
    let checksum = if let Some((_, checksum)) = value.split_once('=') {
        let candidates = checksum
            .split(|character: char| !character.is_ascii_hexdigit())
            .filter(|candidate| !candidate.is_empty())
            .collect::<Vec<_>>();
        candidates
            .iter()
            .copied()
            .find(|candidate| candidate.len() == length)
            .or_else(|| candidates.first().copied())?
    } else {
        value.split_whitespace().next()?
    };
    checksum
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit())
        .then(|| checksum.to_ascii_lowercase())
}

#[derive(Debug)]
pub(super) enum ChecksumDigester {
    Sha512(Sha512),
    Sha256(Sha256),
    Sha1(Sha1),
    Md5(md5::Md5),
}

impl ChecksumDigester {
    pub(super) fn new(algorithm: &str) -> Self {
        match algorithm {
            "SHA-512" => Self::Sha512(Sha512::new()),
            "SHA-256" => Self::Sha256(Sha256::new()),
            "SHA-1" => Self::Sha1(Sha1::new()),
            _ => Self::Md5(md5::Md5::new()),
        }
    }

    pub(super) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha512(digester) => digester.update(bytes),
            Self::Sha256(digester) => digester.update(bytes),
            Self::Sha1(digester) => digester.update(bytes),
            Self::Md5(digester) => digester.update(bytes),
        }
    }

    pub(super) fn finish(self) -> String {
        let bytes = match self {
            Self::Sha512(digester) => digester.finalize().to_vec(),
            Self::Sha256(digester) => digester.finalize().to_vec(),
            Self::Sha1(digester) => digester.finalize().to_vec(),
            Self::Md5(digester) => digester.finalize().to_vec(),
        };
        bytes.iter().fold(
            String::with_capacity(bytes.len().saturating_mul(2)),
            |mut output, byte| {
                let _ = write!(output, "{byte:02x}");
                output
            },
        )
    }
}
