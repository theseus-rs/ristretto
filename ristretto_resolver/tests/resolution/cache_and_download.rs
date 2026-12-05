use super::{
    EMPTY_DEPENDENCIES, MemoryDestination, artifact_directory, fixture_repository, pom, publish,
    resolver,
};
use md5::Md5;
use ristretto_resolver::{
    ArtifactCoordinate, ArtifactKey, ArtifactSelection, ChecksumPolicy, Error, FileCache,
    FileDestination, RemoteRepository, ResolutionRequest, Resolver, Result,
};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use std::fmt::Write;
use std::fs;
use tempfile::TempDir;
use url::Url;

#[tokio::test]
async fn handles_snapshot_metadata_fallback_and_coordinate_mismatch() -> Result<()> {
    let repository = fixture_repository()?;
    publish(
        repository.path(),
        "org.test",
        "plain-snapshot",
        "1.0-SNAPSHOT",
        &pom(
            "org.test",
            "plain-snapshot",
            "1.0-SNAPSHOT",
            "",
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "plain-snapshot",
            "1.0-SNAPSHOT",
        )?))
        .await?;
    assert_eq!(
        resolution
            .artifacts
            .first()
            .map(|artifact| artifact.file_version.as_str()),
        Some("1.0-SNAPSHOT")
    );

    publish(
        repository.path(),
        "org.test",
        "bad-snapshot",
        "1.0-SNAPSHOT",
        &pom(
            "org.test",
            "bad-snapshot",
            "1.0-SNAPSHOT",
            "",
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let directory = artifact_directory(
        repository.path(),
        "org.test",
        "bad-snapshot",
        "1.0-SNAPSHOT",
    );
    fs::write(
        directory.join("maven-metadata.xml"),
        "<metadata><groupId>org.other</groupId><artifactId>bad-snapshot</artifactId>\
         <version>1.0-SNAPSHOT</version><versioning/></metadata>",
    )?;
    assert!(
        resolver(repository.path(), None)?
            .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
                "org.test",
                "bad-snapshot",
                "1.0-SNAPSHOT",
            )?))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn lists_versions_and_downloads_to_file_destination() -> Result<()> {
    let repository = fixture_repository()?;
    let cache = TempDir::new()?;
    let destination = TempDir::new()?;
    let resolver = resolver(repository.path(), Some(cache.path()))?;

    let versions = resolver
        .available_versions(&ArtifactKey::new("org.test", "common")?)
        .await?;
    assert_eq!(
        versions
            .versions
            .iter()
            .map(|version| version.version.to_string())
            .collect::<Vec<_>>(),
        ["1.0", "1.5", "2.0", "3.0"]
    );

    let request = ResolutionRequest::new(ArtifactCoordinate::new("org.test", "app", "1.0")?);
    let (resolution, report) = resolver
        .resolve_and_download(&request, &FileDestination::new(destination.path()))
        .await?;
    assert_eq!(report.artifacts.len(), 4);
    assert_eq!(report.diagnostics, [] as [String; 0]);
    for downloaded in report.artifacts {
        assert!(downloaded.output.is_file());
        assert_eq!(
            downloaded
                .checksum
                .as_ref()
                .map(|checksum| checksum.algorithm.as_str()),
            Some("SHA-256")
        );
    }
    assert_eq!(resolution.transitive_dependencies().len(), 3);
    assert!(cache.path().join("org/test/app/1.0/app-1.0.jar").is_file());
    Ok(())
}

#[tokio::test]
async fn streams_to_a_caller_defined_destination() -> Result<()> {
    let repository = fixture_repository()?;
    let resolver = resolver(repository.path(), None)?;
    let resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test", "app", "1.0",
        )?))
        .await?;

    let report = resolver.download(&resolution, &MemoryDestination).await?;

    assert_eq!(report.artifacts.len(), 4);
    assert!(
        report
            .artifacts
            .iter()
            .all(|artifact| artifact.output.starts_with(b"fixture:org.test:"))
    );
    Ok(())
}

#[tokio::test]
async fn selects_poms_and_attached_artifacts_independently_from_main_artifacts() -> Result<()> {
    let repository = fixture_repository()?;
    let directory = artifact_directory(repository.path(), "org.test", "common", "1.0");
    let sources = b"fixture sources";
    let sources_path = directory.join("common-1.0-sources.jar");
    fs::write(&sources_path, sources)?;
    let checksum =
        Sha256::digest(sources)
            .iter()
            .fold(String::with_capacity(64), |mut checksum, byte| {
                let _ = write!(checksum, "{byte:02x}");
                checksum
            });
    fs::write(sources_path.with_extension("jar.sha256"), checksum)?;

    let request = ResolutionRequest::new(ArtifactCoordinate::new("org.test", "common", "1.0")?)
        .with_artifacts(ArtifactSelection {
            main_artifacts: false,
            poms: true,
            attachments: vec![
                ("sources".to_string(), "jar".to_string()),
                ("sources".to_string(), "jar".to_string()),
            ],
        });
    let resolver = resolver(repository.path(), None)?;
    let resolution = resolver.resolve(&request).await?;
    assert_eq!(resolution.artifacts.len(), 2);
    assert!(
        resolution
            .artifacts
            .iter()
            .any(|artifact| artifact.coordinate.key.extension == "pom")
    );
    assert!(
        resolution
            .artifacts
            .iter()
            .any(|artifact| artifact.coordinate.key.classifier.as_deref() == Some("sources"))
    );

    let report = resolver.download(&resolution, &MemoryDestination).await?;
    assert_eq!(report.artifacts.len(), 2);
    assert!(
        report
            .artifacts
            .iter()
            .any(|artifact| artifact.output == sources)
    );
    Ok(())
}

#[tokio::test]
async fn serializes_and_materializes_a_resolution_lock() -> Result<()> {
    let repository = fixture_repository()?;
    let resolver = resolver(repository.path(), None)?;
    let resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test", "common", "1.0",
        )?))
        .await?;
    let repositories = resolution.repositories.clone();
    let json = serde_json::to_string_pretty(&resolution.to_lock()?).map_err(|error| {
        Error::InvalidConfiguration(format!("serialize resolution lock: {error}"))
    })?;
    assert!(!json.contains("authentication"));
    let lock = serde_json::from_str(&json).map_err(|error| {
        Error::InvalidConfiguration(format!("deserialize resolution lock: {error}"))
    })?;
    let restored = ristretto_resolver::ResolutionLock::attach_repositories(lock, repositories)?;

    let report = resolver.download(&restored, &MemoryDestination).await?;
    assert_eq!(report.artifacts.len(), 1);
    assert_eq!(
        report.artifacts.first().expect("locked artifact").output,
        b"fixture:org.test:common:1.0"
    );
    Ok(())
}

#[tokio::test]
async fn downloads_artifact_from_a_later_repository_when_descriptor_repository_lacks_it()
-> Result<()> {
    let descriptor_repository = TempDir::new()?;
    let artifact_repository = TempDir::new()?;
    let coordinate = ArtifactCoordinate::new("org.test", "split", "1.0")?;
    let pom_xml = pom("org.test", "split", "1.0", "", EMPTY_DEPENDENCIES);
    publish(
        descriptor_repository.path(),
        "org.test",
        "split",
        "1.0",
        &pom_xml,
    )?;
    let descriptor_directory =
        artifact_directory(descriptor_repository.path(), "org.test", "split", "1.0");
    fs::remove_file(descriptor_directory.join("split-1.0.jar"))?;
    fs::remove_file(descriptor_directory.join("split-1.0.jar.sha256"))?;

    publish(
        artifact_repository.path(),
        "org.test",
        "split",
        "1.0",
        &pom_xml,
    )?;
    fs::remove_file(
        artifact_directory(artifact_repository.path(), "org.test", "split", "1.0")
            .join("split-1.0.pom"),
    )?;

    let repositories = [
        ("descriptors", descriptor_repository.path()),
        ("artifacts", artifact_repository.path()),
    ]
    .into_iter()
    .map(|(id, path)| {
        let url = Url::from_directory_path(path).map_err(|()| {
            Error::InvalidConfiguration("fixture repository path is not absolute".to_string())
        })?;
        RemoteRepository::new(id, url.to_string())
    })
    .collect::<Result<Vec<_>>>()?;
    let resolver = Resolver::builder().repositories(repositories).build()?;
    let resolution = resolver
        .resolve(&ResolutionRequest::new(coordinate))
        .await?;
    assert_eq!(
        resolution
            .artifacts
            .first()
            .map(|artifact| artifact.repository_id.as_str()),
        Some("descriptors")
    );

    let report = resolver.download(&resolution, &MemoryDestination).await?;
    let downloaded = report.artifacts.first().ok_or_else(|| {
        Error::InvalidConfiguration("split artifact was not downloaded".to_string())
    })?;
    assert_eq!(downloaded.artifact.repository_id, "artifacts");
    assert_eq!(downloaded.output, b"fixture:org.test:split:1.0");
    Ok(())
}

#[tokio::test]
async fn retries_a_later_repository_after_checksum_mismatch() -> Result<()> {
    let corrupted_repository = TempDir::new()?;
    let healthy_repository = TempDir::new()?;
    let pom_xml = pom("org.test", "fallback", "1.0", "", EMPTY_DEPENDENCIES);
    publish(
        corrupted_repository.path(),
        "org.test",
        "fallback",
        "1.0",
        &pom_xml,
    )?;
    publish(
        healthy_repository.path(),
        "org.test",
        "fallback",
        "1.0",
        &pom_xml,
    )?;
    fs::write(
        artifact_directory(corrupted_repository.path(), "org.test", "fallback", "1.0")
            .join("fallback-1.0.jar"),
        b"corrupted",
    )?;

    let repositories = [
        ("corrupted", corrupted_repository.path()),
        ("healthy", healthy_repository.path()),
    ]
    .into_iter()
    .map(|(id, path)| {
        let url = Url::from_directory_path(path).map_err(|()| {
            Error::InvalidConfiguration("fixture repository path is not absolute".to_string())
        })?;
        RemoteRepository::new(id, url.to_string())
    })
    .collect::<Result<Vec<_>>>()?;
    let resolver = Resolver::builder().repositories(repositories).build()?;
    let resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test", "fallback", "1.0",
        )?))
        .await?;

    let report = resolver.download(&resolution, &MemoryDestination).await?;
    let downloaded = report.artifacts.first().ok_or_else(|| {
        Error::InvalidConfiguration("fallback artifact was not downloaded".to_string())
    })?;
    assert_eq!(downloaded.artifact.repository_id, "healthy");
    assert_eq!(downloaded.output, b"fixture:org.test:fallback:1.0");
    Ok(())
}

#[tokio::test]
async fn rejects_tampered_artifact_urls_before_downloading() -> Result<()> {
    let repository = fixture_repository()?;
    let resolver = resolver(repository.path(), None)?;
    let mut resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test", "app", "1.0",
        )?))
        .await?;
    resolution
        .artifacts
        .first_mut()
        .ok_or_else(|| Error::InvalidConfiguration("root artifact is missing".to_string()))?
        .url = "file:///etc/passwd".to_string();

    let result = resolver.download(&resolution, &MemoryDestination).await;
    assert!(matches!(result, Err(Error::InvalidConfiguration(_))));
    Ok(())
}

#[tokio::test]
async fn resolves_timestamped_snapshot() -> Result<()> {
    let repository = TempDir::new()?;
    let directory = artifact_directory(repository.path(), "org.test", "snapshot", "1.0-SNAPSHOT");
    fs::create_dir_all(&directory)?;
    let timestamped = "1.0-20260725.120000-2";
    fs::write(
        directory.join("maven-metadata.xml"),
        format!(
            "<metadata><versioning><snapshot><timestamp>20260725.120000</timestamp>\
             <buildNumber>2</buildNumber></snapshot><snapshotVersions>\
             <snapshotVersion><extension>pom</extension><value>{timestamped}</value></snapshotVersion>\
             <snapshotVersion><extension>jar</extension><value>{timestamped}</value></snapshotVersion>\
             </snapshotVersions></versioning></metadata>"
        ),
    )?;
    fs::write(
        directory.join(format!("snapshot-{timestamped}.pom")),
        pom(
            "org.test",
            "snapshot",
            "1.0-SNAPSHOT",
            "",
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let jar = b"snapshot".to_vec();
    let jar_path = directory.join(format!("snapshot-{timestamped}.jar"));
    fs::write(&jar_path, &jar)?;
    let checksum =
        Sha256::digest(&jar)
            .iter()
            .fold(String::with_capacity(64), |mut checksum, byte| {
                let _ = write!(checksum, "{byte:02x}");
                checksum
            });
    fs::write(jar_path.with_extension("jar.sha256"), checksum)?;

    let resolver = resolver(repository.path(), None)?;
    let destination = TempDir::new()?;
    let (resolution, report) = resolver
        .resolve_and_download(
            &ResolutionRequest::new(ArtifactCoordinate::new(
                "org.test",
                "snapshot",
                "1.0-SNAPSHOT",
            )?),
            &FileDestination::new(destination.path()),
        )
        .await?;
    assert_eq!(
        resolution
            .artifacts
            .first()
            .ok_or_else(|| {
                Error::InvalidConfiguration("snapshot artifact was not resolved".to_string())
            })?
            .file_version,
        timestamped
    );
    assert!(
        report
            .artifacts
            .first()
            .ok_or_else(|| {
                Error::InvalidConfiguration("snapshot artifact was not downloaded".to_string())
            })?
            .output
            .is_file()
    );
    Ok(())
}

#[tokio::test]
async fn aborts_file_transaction_on_checksum_mismatch() -> Result<()> {
    let repository = fixture_repository()?;
    let jar = artifact_directory(repository.path(), "org.test", "app", "1.0").join("app-1.0.jar");
    fs::write(jar.with_extension("jar.sha256"), "0000")?;
    let resolver = resolver(repository.path(), None)?;
    let destination = TempDir::new()?;
    let result = resolver
        .resolve_and_download(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "app", "1.0")?),
            &FileDestination::new(destination.path()),
        )
        .await;
    assert!(matches!(result, Err(Error::ChecksumMismatch { .. })));
    assert!(
        !destination
            .path()
            .join("org/test/app/1.0/app-1.0.jar")
            .exists()
    );
    let entries = fs::read_dir(destination.path().join("org/test/app/1.0"))?
        .collect::<std::io::Result<Vec<_>>>()?;
    assert!(
        entries
            .iter()
            .all(|entry| !entry.path().to_string_lossy().contains(".part-"))
    );
    Ok(())
}

#[tokio::test]
async fn enforces_missing_checksum_policies_and_supported_algorithms() -> Result<()> {
    let coordinate = ArtifactCoordinate::new("org.test", "verified", "1.0")?;
    for (extension, algorithm, checksum) in [
        (
            "sha512",
            "SHA-512",
            Sha512::digest(b"fixture:org.test:verified:1.0").to_vec(),
        ),
        (
            "sha1",
            "SHA-1",
            Sha1::digest(b"fixture:org.test:verified:1.0").to_vec(),
        ),
        (
            "md5",
            "MD5",
            Md5::digest(b"fixture:org.test:verified:1.0").to_vec(),
        ),
    ] {
        let repository = TempDir::new()?;
        publish(
            repository.path(),
            "org.test",
            "verified",
            "1.0",
            &pom("org.test", "verified", "1.0", "", EMPTY_DEPENDENCIES),
        )?;
        let jar = artifact_directory(repository.path(), "org.test", "verified", "1.0")
            .join("verified-1.0.jar");
        fs::remove_file(jar.with_extension("jar.sha256"))?;
        let checksum = checksum.iter().fold(String::new(), |mut output, byte| {
            let _ = write!(output, "{byte:02x}");
            output
        });
        fs::write(jar.with_extension(format!("jar.{extension}")), checksum)?;
        let resolver = resolver(repository.path(), None)?;
        let resolution = resolver
            .resolve(&ResolutionRequest::new(coordinate.clone()))
            .await?;
        let report = resolver.download(&resolution, &MemoryDestination).await?;
        assert_eq!(
            report
                .artifacts
                .first()
                .and_then(|artifact| artifact.checksum.as_ref())
                .map(|checksum| checksum.algorithm.as_str()),
            Some(algorithm)
        );
    }

    let repository = TempDir::new()?;
    publish(
        repository.path(),
        "org.test",
        "verified",
        "1.0",
        &pom("org.test", "verified", "1.0", "", EMPTY_DEPENDENCIES),
    )?;
    let jar = artifact_directory(repository.path(), "org.test", "verified", "1.0")
        .join("verified-1.0.jar");
    fs::remove_file(jar.with_extension("jar.sha256"))?;
    let url = Url::from_directory_path(repository.path())
        .map_err(|()| Error::InvalidConfiguration("invalid repository path".to_string()))?;

    let mut strict_repository = RemoteRepository::new("strict", url.to_string())?;
    strict_repository.releases.checksum = ChecksumPolicy::Fail;
    let strict = Resolver::builder()
        .repositories(vec![strict_repository])
        .build()?;
    let resolution = strict
        .resolve(&ResolutionRequest::new(coordinate.clone()))
        .await?;
    assert!(matches!(
        strict.download(&resolution, &MemoryDestination).await,
        Err(Error::MissingChecksum(_))
    ));

    let mut warning_repository = RemoteRepository::new("warning", url.to_string())?;
    warning_repository.releases.checksum = ChecksumPolicy::Warn;
    let warning = Resolver::builder()
        .repositories(vec![warning_repository])
        .build()?;
    let resolution = warning
        .resolve(&ResolutionRequest::new(coordinate.clone()))
        .await?;
    let report = warning.download(&resolution, &MemoryDestination).await?;
    assert_eq!(report.diagnostics.len(), 1);

    let mut ignored_repository = RemoteRepository::new("ignored", url.to_string())?;
    ignored_repository.releases.checksum = ChecksumPolicy::Ignore;
    fs::write(&jar, b"changed without a checksum")?;
    let ignored = Resolver::builder()
        .repositories(vec![ignored_repository])
        .build()?;
    let resolution = ignored.resolve(&ResolutionRequest::new(coordinate)).await?;
    let report = ignored.download(&resolution, &MemoryDestination).await?;
    let downloaded = report
        .artifacts
        .first()
        .ok_or_else(|| Error::InvalidConfiguration("artifact was not downloaded".to_string()))?;
    assert!(downloaded.checksum.is_none());
    assert_eq!(downloaded.output, b"changed without a checksum");
    Ok(())
}

#[tokio::test]
async fn reuses_file_cache_in_offline_mode() -> Result<()> {
    let repository = fixture_repository()?;
    let cache = TempDir::new()?;
    let first_destination = TempDir::new()?;
    let request = ResolutionRequest::new(ArtifactCoordinate::new("org.test", "app", "1.0")?);
    let online = resolver(repository.path(), Some(cache.path()))?;
    drop(
        online
            .resolve_and_download(&request, &FileDestination::new(first_destination.path()))
            .await?,
    );

    let offline_repository =
        RemoteRepository::new("fixture", "https://offline.invalid/repository/")?;
    let offline = Resolver::builder()
        .repositories(vec![offline_repository])
        .file_cache(FileCache::new(cache.path()))
        .offline(true)
        .build()?;
    let second_destination = TempDir::new()?;
    let (_, report) = offline
        .resolve_and_download(&request, &FileDestination::new(second_destination.path()))
        .await?;
    assert_eq!(report.artifacts.len(), 4);
    Ok(())
}

#[tokio::test]
async fn file_cache_does_not_serve_another_repositorys_artifact() -> Result<()> {
    let repository_a = TempDir::new()?;
    let repository_b = TempDir::new()?;
    let model = pom("org.test", "cache-origin", "1.0", "", EMPTY_DEPENDENCIES);
    publish(
        repository_a.path(),
        "org.test",
        "cache-origin",
        "1.0",
        &model,
    )?;
    publish(
        repository_b.path(),
        "org.test",
        "cache-origin",
        "1.0",
        &model,
    )?;
    let repository_b_jar =
        artifact_directory(repository_b.path(), "org.test", "cache-origin", "1.0")
            .join("cache-origin-1.0.jar");
    fs::write(&repository_b_jar, b"repository-b")?;
    let repository_b_checksum = Sha256::digest(b"repository-b").iter().fold(
        String::with_capacity(64),
        |mut checksum, byte| {
            let _ = write!(checksum, "{byte:02x}");
            checksum
        },
    );
    fs::write(
        repository_b_jar.with_extension("jar.sha256"),
        repository_b_checksum,
    )?;

    let first_repository_url = Url::from_directory_path(repository_a.path())
        .map_err(|()| Error::InvalidConfiguration("invalid repository A path".to_string()))?
        .to_string();
    let second_repository_url = Url::from_directory_path(repository_b.path())
        .map_err(|()| Error::InvalidConfiguration("invalid repository B path".to_string()))?
        .to_string();
    let cache = TempDir::new()?;
    let request =
        ResolutionRequest::new(ArtifactCoordinate::new("org.test", "cache-origin", "1.0")?);

    for (id, url) in [
        ("repository-a", first_repository_url.clone()),
        ("repository-b", second_repository_url),
    ] {
        let resolver = Resolver::builder()
            .repositories(vec![RemoteRepository::new(id, url)?])
            .file_cache(FileCache::new(cache.path()))
            .build()?;
        let destination = TempDir::new()?;
        drop(
            resolver
                .resolve_and_download(&request, &FileDestination::new(destination.path()))
                .await?,
        );
    }

    drop(repository_a);
    let offline_a = Resolver::builder()
        .repositories(vec![RemoteRepository::new(
            "repository-a",
            first_repository_url,
        )?])
        .file_cache(FileCache::new(cache.path()))
        .offline(true)
        .build()?;
    let error = offline_a
        .resolve(&request)
        .await
        .expect_err("repository B cache content must not be attributed to repository A");
    assert!(matches!(error, Error::ArtifactNotFound(_)));
    Ok(())
}
