#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "assertions provide clearer diagnostics in integration tests"
)]

#[path = "resolution/cache_and_download.rs"]
mod cache_and_download;
#[path = "resolution/dependency_graph.rs"]
mod dependency_graph;
#[path = "resolution/model_and_profiles.rs"]
mod model_and_profiles;
#[path = "resolution/transport_and_config.rs"]
mod transport_and_config;

use bytes::Bytes;
use ristretto_resolver::{
    ArtifactDestination, ArtifactTransaction, BoxFuture, Error, FileCache, RemoteRepository,
    ResolvedArtifact, Resolver, Result,
};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use url::Url;

const EMPTY_DEPENDENCIES: &str = "";

#[derive(Debug, Default)]
struct MemoryDestination;

#[derive(Debug, Default)]
struct MemoryTransaction(Vec<u8>);

impl ArtifactDestination for MemoryDestination {
    type Transaction = MemoryTransaction;
    type Output = Vec<u8>;

    fn begin<'a>(
        &'a self,
        _artifact: &'a ResolvedArtifact,
    ) -> BoxFuture<'a, Result<Self::Transaction>> {
        Box::pin(async { Ok(MemoryTransaction::default()) })
    }
}

impl ArtifactTransaction for MemoryTransaction {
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

fn pom(
    group: &str,
    artifact: &str,
    version: &str,
    dependency_management: &str,
    dependencies: &str,
) -> String {
    format!(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>{group}</groupId>
  <artifactId>{artifact}</artifactId>
  <version>{version}</version>
  {dependency_management}
  <dependencies>{dependencies}</dependencies>
</project>"#
    )
}

fn dependency(group: &str, artifact: &str, version: &str) -> String {
    format!(
        "<dependency><groupId>{group}</groupId><artifactId>{artifact}</artifactId><version>{version}</version></dependency>"
    )
}

fn artifact_directory(root: &Path, group: &str, artifact: &str, version: &str) -> PathBuf {
    root.join(group.replace('.', "/"))
        .join(artifact)
        .join(version)
}

fn publish(root: &Path, group: &str, artifact: &str, version: &str, pom_xml: &str) -> Result<()> {
    let directory = artifact_directory(root, group, artifact, version);
    fs::create_dir_all(&directory)?;
    fs::write(directory.join(format!("{artifact}-{version}.pom")), pom_xml)?;
    let jar = format!("fixture:{group}:{artifact}:{version}").into_bytes();
    let jar_path = directory.join(format!("{artifact}-{version}.jar"));
    fs::write(&jar_path, &jar)?;
    let checksum =
        Sha256::digest(&jar)
            .iter()
            .fold(String::with_capacity(64), |mut checksum, byte| {
                let _ = write!(checksum, "{byte:02x}");
                checksum
            });
    fs::write(jar_path.with_extension("jar.sha256"), checksum)?;
    Ok(())
}

fn publish_metadata(root: &Path, group: &str, artifact: &str, versions: &[&str]) -> Result<()> {
    let directory = root.join(group.replace('.', "/")).join(artifact);
    fs::create_dir_all(&directory)?;
    let versions = versions.iter().fold(String::new(), |mut xml, version| {
        let _ = write!(xml, "<version>{version}</version>");
        xml
    });
    fs::write(
        directory.join("maven-metadata.xml"),
        format!(
            "<metadata><groupId>{group}</groupId><artifactId>{artifact}</artifactId>\
             <versioning><latest>3.0</latest><release>3.0</release>\
             <versions>{versions}</versions><lastUpdated>20260725000000</lastUpdated>\
             </versioning></metadata>"
        ),
    )?;
    Ok(())
}

fn fixture_repository() -> Result<TempDir> {
    let repository = TempDir::new()?;
    publish(
        repository.path(),
        "org.test",
        "common",
        "1.0",
        &pom("org.test", "common", "1.0", "", EMPTY_DEPENDENCIES),
    )?;
    publish(
        repository.path(),
        "org.test",
        "common",
        "1.5",
        &pom("org.test", "common", "1.5", "", EMPTY_DEPENDENCIES),
    )?;
    publish(
        repository.path(),
        "org.test",
        "common",
        "2.0",
        &pom("org.test", "common", "2.0", "", EMPTY_DEPENDENCIES),
    )?;
    publish(
        repository.path(),
        "org.test",
        "common",
        "3.0",
        &pom("org.test", "common", "3.0", "", EMPTY_DEPENDENCIES),
    )?;
    publish_metadata(
        repository.path(),
        "org.test",
        "common",
        &["1.0", "1.5", "2.0", "3.0"],
    )?;
    publish(
        repository.path(),
        "org.test",
        "alpha",
        "1.0",
        &pom(
            "org.test",
            "alpha",
            "1.0",
            "",
            &dependency("org.test", "common", "1.0"),
        ),
    )?;
    publish(
        repository.path(),
        "org.test",
        "beta",
        "1.0",
        &pom(
            "org.test",
            "beta",
            "1.0",
            "",
            &dependency("org.test", "common", "2.0"),
        ),
    )?;
    let management = format!(
        "<dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "common", "1.5")
    );
    let dependencies = format!(
        "{}{}",
        dependency("org.test", "alpha", "1.0"),
        dependency("org.test", "beta", "1.0")
    );
    publish(
        repository.path(),
        "org.test",
        "app",
        "1.0",
        &pom("org.test", "app", "1.0", &management, &dependencies),
    )?;
    Ok(repository)
}

fn resolver(repository: &Path, cache: Option<&Path>) -> Result<Resolver> {
    let repository_url = Url::from_directory_path(repository)
        .map_err(|()| {
            Error::InvalidConfiguration("fixture repository path is not absolute".to_string())
        })?
        .to_string();
    let builder =
        Resolver::builder().repositories(vec![RemoteRepository::new("fixture", repository_url)?]);
    let builder = if let Some(cache) = cache {
        builder.file_cache(FileCache::new(cache))
    } else {
        builder
    };
    builder.build()
}
