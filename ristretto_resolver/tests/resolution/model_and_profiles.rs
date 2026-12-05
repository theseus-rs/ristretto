use super::{
    EMPTY_DEPENDENCIES, artifact_directory, dependency, fixture_repository, pom, publish,
    publish_metadata, resolver,
};
use ristretto_resolver::{
    ArtifactCoordinate, Classpath, Error, FileDestination, NodeStatus, ResolutionContext,
    ResolutionRequest, Result,
};
use std::collections::BTreeSet;
use std::fs;
use tempfile::TempDir;
use url::Url;

#[tokio::test]
async fn rejects_parent_cycles_and_invalid_local_system_dependencies() -> Result<()> {
    let repository = fixture_repository()?;
    let parent_a = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion>
      <parent><groupId>org.test</groupId><artifactId>parent-b</artifactId>
        <version>1.0</version><relativePath/></parent>
      <groupId>org.test</groupId><artifactId>parent-a</artifactId><version>1.0</version>
      <packaging>pom</packaging>
    </project>"#;
    let parent_b = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion>
      <parent><groupId>org.test</groupId><artifactId>parent-a</artifactId>
        <version>1.0</version><relativePath/></parent>
      <groupId>org.test</groupId><artifactId>parent-b</artifactId><version>1.0</version>
      <packaging>pom</packaging>
    </project>"#;
    publish(repository.path(), "org.test", "parent-a", "1.0", parent_a)?;
    publish(repository.path(), "org.test", "parent-b", "1.0", parent_b)?;
    assert!(matches!(
        resolver(repository.path(), None)?
            .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
                "org.test", "parent-a", "1.0"
            )?))
            .await,
        Err(Error::Cycle(_))
    ));

    let invalid_dependencies = [
        "<dependency><groupId>org.local</groupId><artifactId>system</artifactId>\
         <version>[1,2]</version><scope>system</scope><systemPath>/missing</systemPath></dependency>",
        "<dependency><groupId>org.local</groupId><artifactId>system</artifactId>\
         <version>1</version><scope>system</scope></dependency>",
        "<dependency><groupId>org.local</groupId><artifactId>system</artifactId>\
         <version>1</version><scope>system</scope><systemPath>relative.jar</systemPath></dependency>",
        "<dependency><groupId>org.local</groupId><artifactId>system</artifactId>\
         <version>1</version><scope>system</scope><systemPath>/definitely/missing.jar</systemPath>\
         </dependency>",
    ];
    for (index, dependency) in invalid_dependencies.into_iter().enumerate() {
        let project = pom("org.local", "invalid-system", "1", "", dependency);
        let result = resolver(repository.path(), None)?
            .resolve(
                &ResolutionRequest::from_project_bytes(project).with_classpath(Classpath::Compile),
            )
            .await;
        assert!(
            matches!(result, Err(Error::Model { .. } | Error::Pom(_))),
            "system case {index}: {result:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn rejects_repository_pom_with_mismatched_coordinates() -> Result<()> {
    let repository = TempDir::new()?;
    let requested_directory =
        artifact_directory(repository.path(), "org.expected", "module", "1.0");
    fs::create_dir_all(&requested_directory)?;
    fs::write(
        requested_directory.join("module-1.0.pom"),
        pom("org.wrong", "module", "1.0", "", EMPTY_DEPENDENCIES),
    )?;
    let result = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.expected",
            "module",
            "1.0",
        )?))
        .await;
    assert!(matches!(result, Err(Error::Model { .. })));

    let malformed = ArtifactCoordinate::new("org.expected", "malformed", "1.0")?;
    let malformed_directory = artifact_directory(
        repository.path(),
        &malformed.key.group_id,
        &malformed.key.artifact_id,
        &malformed.version,
    );
    fs::create_dir_all(&malformed_directory)?;
    fs::write(
        malformed_directory.join("malformed-1.0.pom"),
        "<project><modelVersion>4.0.0</modelVersion></project>",
    )?;
    let result = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::new(malformed.clone()))
        .await;
    assert!(matches!(
        result,
        Err(Error::Model {
            coordinate,
            message
        }) if coordinate == malformed && message.contains("XML error")
    ));
    Ok(())
}

#[tokio::test]
async fn remote_profiles_do_not_use_the_consuming_projects_base_directory() -> Result<()> {
    let repository = fixture_repository()?;
    let remote = format!(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion><groupId>org.test</groupId>
          <artifactId>remote-profile</artifactId><version>1.0</version>
          <profiles><profile><id>local-file</id><activation><file>
            <exists>activate-remote.txt</exists></file></activation>
            <dependencies>{}</dependencies>
          </profile></profiles>
        </project>"#,
        dependency("org.test", "common", "1.0")
    );
    publish(
        repository.path(),
        "org.test",
        "remote-profile",
        "1.0",
        &remote,
    )?;
    let project = TempDir::new()?;
    fs::write(project.path().join("activate-remote.txt"), b"present")?;
    fs::write(
        project.path().join("pom.xml"),
        pom(
            "org.local",
            "consumer",
            "1.0",
            "",
            &dependency("org.test", "remote-profile", "1.0"),
        ),
    )?;

    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_file(
            project.path().join("pom.xml"),
        ))
        .await?;
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .all(|node| node.coordinate.key.artifact_id != "common")
    );
    Ok(())
}

#[tokio::test]
async fn rejects_system_dependencies_from_repository_poms() -> Result<()> {
    let repository = fixture_repository()?;
    let dependencies = "<dependency><groupId>org.local</groupId><artifactId>secret</artifactId>\
        <version>1.0</version><scope>system</scope><systemPath>/etc/passwd</systemPath></dependency>";
    publish(
        repository.path(),
        "org.test",
        "unsafe-system",
        "1.0",
        &pom("org.test", "unsafe-system", "1.0", "", dependencies),
    )?;
    let result = resolver(repository.path(), None)?
        .resolve(
            &ResolutionRequest::new(ArtifactCoordinate::new("org.test", "unsafe-system", "1.0")?)
                .with_classpath(Classpath::Test),
        )
        .await;
    assert!(matches!(result, Err(Error::Model { .. })));
    Ok(())
}

#[tokio::test]
async fn imports_bom_and_activates_dependency_profile() -> Result<()> {
    let repository = fixture_repository()?;
    let bom_management = format!(
        "<packaging>pom</packaging><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "common", "2.0")
    );
    publish(
        repository.path(),
        "org.test",
        "platform",
        "1.0",
        &pom(
            "org.test",
            "platform",
            "1.0",
            &bom_management,
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let import = "<dependencyManagement><dependencies><dependency>\
                  <groupId>org.test</groupId><artifactId>platform</artifactId>\
                  <version>1.0</version><type>pom</type><scope>import</scope>\
                  </dependency></dependencies></dependencyManagement>";
    publish(
        repository.path(),
        "org.test",
        "bom-app",
        "1.0",
        &pom(
            "org.test",
            "bom-app",
            "1.0",
            import,
            &dependency("org.test", "alpha", "1.0"),
        ),
    )?;
    let resolver = resolver(repository.path(), None)?;
    let resolution = resolver
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test", "bom-app", "1.0",
        )?))
        .await?;
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:common:2.0")
    );

    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>profile-app</artifactId><version>1.0</version>
      <profiles><profile><id>with-alpha</id>
        <activation><property><name>enable.alpha</name><value>true</value></property></activation>
        <properties><alpha.version>1.0</alpha.version></properties>
        <dependencies><dependency><groupId>org.test</groupId><artifactId>alpha</artifactId>
          <version>${alpha.version}</version></dependency></dependencies>
      </profile></profiles>
    </project>"#;
    let mut request = ResolutionRequest::from_project_bytes(project.as_bytes());
    request.context = ResolutionContext::default().with_property("enable.alpha", "true");
    let resolution = resolver.resolve(&request).await?;
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:alpha:1.0")
    );

    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>condition-app</artifactId><version>1.0</version>
      <profiles><profile><id>condition-profile</id>
        <activation><condition>${feature.mode} == enabled</condition></activation>
        <dependencies><dependency><groupId>org.test</groupId><artifactId>beta</artifactId>
          <version>1.0</version></dependency></dependencies>
      </profile></profiles>
    </project>"#;
    let mut request = ResolutionRequest::from_project_bytes(project.as_bytes());
    request.context = ResolutionContext::default().with_property("feature.mode", "enabled");
    let resolution = resolver.resolve(&request).await?;
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:beta:1.0")
    );
    Ok(())
}

#[tokio::test]
async fn resolves_relative_parent_for_local_project() -> Result<()> {
    let repository = fixture_repository()?;
    let project = TempDir::new()?;
    let parent = format!(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
          <artifactId>parent</artifactId><version>1.0</version><packaging>pom</packaging>
          <dependencyManagement><dependencies>{}</dependencies></dependencyManagement>
        </project>"#,
        dependency("org.test", "alpha", "1.0")
    );
    fs::write(project.path().join("pom.xml"), parent)?;
    let child_directory = project.path().join("child");
    fs::create_dir_all(&child_directory)?;
    fs::write(
        child_directory.join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion>
          <parent><groupId>org.local</groupId><artifactId>parent</artifactId>
            <version>1.0</version><relativePath>../pom.xml</relativePath></parent>
          <artifactId>child</artifactId>
          <dependencies><dependency><groupId>org.test</groupId>
            <artifactId>alpha</artifactId></dependency></dependencies>
        </project>"#,
    )?;
    let resolver = resolver(repository.path(), None)?;
    let resolution = resolver
        .resolve(&ResolutionRequest::from_project_file(
            child_directory.join("pom.xml"),
        ))
        .await?;
    let root = resolution
        .roots
        .first()
        .copied()
        .ok_or_else(|| Error::InvalidConfiguration("root node id is missing".to_string()))?;
    assert_eq!(
        resolution
            .nodes
            .get(root.0)
            .ok_or_else(|| Error::InvalidConfiguration("root node is missing".to_string()))?
            .coordinate
            .to_string(),
        "org.local:child:1.0"
    );
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:alpha:1.0")
    );
    Ok(())
}

#[tokio::test]
async fn ignores_mismatched_relative_parent_and_resolves_declared_parent() -> Result<()> {
    let repository = fixture_repository()?;
    let remote_management = format!(
        "<packaging>pom</packaging><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "alpha", "1.0")
    );
    publish(
        repository.path(),
        "org.expected",
        "parent",
        "1.0",
        &pom(
            "org.expected",
            "parent",
            "1.0",
            &remote_management,
            EMPTY_DEPENDENCIES,
        ),
    )?;

    let project = TempDir::new()?;
    let mismatched_management = format!(
        "<packaging>pom</packaging><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "alpha", "9.0")
    );
    fs::write(
        project.path().join("pom.xml"),
        pom(
            "org.wrong",
            "parent",
            "1.0",
            &mismatched_management,
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let child_directory = project.path().join("child");
    fs::create_dir_all(&child_directory)?;
    fs::write(
        child_directory.join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion>
          <parent><groupId>org.expected</groupId><artifactId>parent</artifactId>
            <version>1.0</version></parent>
          <artifactId>child</artifactId>
          <dependencies><dependency><groupId>org.test</groupId>
            <artifactId>alpha</artifactId></dependency></dependencies>
        </project>"#,
    )?;

    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_file(
            child_directory.join("pom.xml"),
        ))
        .await?;
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:alpha:1.0")
    );
    Ok(())
}

#[tokio::test]
async fn resolves_parent_ranges_from_a_repository_declared_by_the_child() -> Result<()> {
    let primary = fixture_repository()?;
    let parent_repository = TempDir::new()?;
    let parent_management = format!(
        "<packaging>pom</packaging><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "common", "2.0")
    );
    publish(
        parent_repository.path(),
        "org.parent",
        "platform-parent",
        "1.0",
        &pom(
            "org.parent",
            "platform-parent",
            "1.0",
            &parent_management,
            EMPTY_DEPENDENCIES,
        ),
    )?;
    publish_metadata(
        parent_repository.path(),
        "org.parent",
        "platform-parent",
        &["1.0"],
    )?;
    let parent_url = Url::from_directory_path(parent_repository.path())
        .map_err(|()| Error::InvalidConfiguration("invalid parent repository path".to_string()))?;
    let project = format!(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion>
          <parent><groupId>org.parent</groupId><artifactId>platform-parent</artifactId>
            <version>[1,2)</version><relativePath/></parent>
          <artifactId>child</artifactId>
          <repositories><repository><id>parent-repository</id><url>{parent_url}</url>
          </repository></repositories>
          <dependencies><dependency><groupId>org.test</groupId>
            <artifactId>common</artifactId></dependency></dependencies>
        </project>"#
    );

    let resolution = resolver(primary.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project))
        .await?;
    let root = resolution
        .roots
        .first()
        .ok_or_else(|| Error::InvalidConfiguration("resolution has no root".to_string()))?;
    assert_eq!(
        resolution
            .nodes
            .get(root.0)
            .map(|node| node.coordinate.to_string())
            .as_deref(),
        Some("org.parent:child:1.0")
    );
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:common:2.0")
    );
    assert!(
        resolution
            .repositories
            .iter()
            .any(|repository| repository.id == "parent-repository")
    );
    Ok(())
}

#[tokio::test]
async fn rejects_a_non_pom_parent_model() -> Result<()> {
    let repository = fixture_repository()?;
    publish(
        repository.path(),
        "org.parent",
        "invalid-parent",
        "1.0",
        &pom(
            "org.parent",
            "invalid-parent",
            "1.0",
            "",
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion>
      <parent><groupId>org.parent</groupId><artifactId>invalid-parent</artifactId>
        <version>1.0</version><relativePath/></parent>
      <artifactId>child</artifactId>
    </project>"#;

    let result = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project))
        .await;
    assert!(matches!(result, Err(Error::Model { .. })));
    Ok(())
}

#[tokio::test]
async fn resolves_imported_bom_from_importing_model_repository() -> Result<()> {
    let primary = fixture_repository()?;
    let bom_repository = TempDir::new()?;
    let bom_management = format!(
        "<packaging>pom</packaging><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "common", "2.0")
    );
    publish(
        bom_repository.path(),
        "org.platform",
        "bom",
        "1.0",
        &pom(
            "org.platform",
            "bom",
            "1.0",
            &bom_management,
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let bom_url = Url::from_directory_path(bom_repository.path())
        .map_err(|()| Error::InvalidConfiguration("invalid BOM repository path".to_string()))?;
    let import = format!(
        "<repositories><repository><id>bom-repository</id><url>{bom_url}</url>\
         <releases><updatePolicy>always</updatePolicy></releases></repository></repositories>\
         <dependencyManagement><dependencies><dependency><groupId>org.platform</groupId>\
         <artifactId>bom</artifactId><version>1.0</version><type>pom</type>\
         <scope>import</scope></dependency></dependencies></dependencyManagement>"
    );
    publish(
        primary.path(),
        "org.test",
        "bom-repository-app",
        "1.0",
        &pom(
            "org.test",
            "bom-repository-app",
            "1.0",
            &import,
            &dependency("org.test", "common", ""),
        )
        .replace("<version></version>", ""),
    )?;

    let resolution = resolver(primary.path(), None)?
        .resolve(&ResolutionRequest::new(ArtifactCoordinate::new(
            "org.test",
            "bom-repository-app",
            "1.0",
        )?))
        .await?;
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:common:2.0")
    );
    Ok(())
}

#[tokio::test]
async fn current_model_bom_management_overrides_inherited_management() -> Result<()> {
    let repository = fixture_repository()?;
    let parent_management = format!(
        "<packaging>pom</packaging><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "common", "1.0")
    );
    publish(
        repository.path(),
        "org.platform",
        "parent",
        "1.0",
        &pom(
            "org.platform",
            "parent",
            "1.0",
            &parent_management,
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let bom_management = format!(
        "<packaging>pom</packaging><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>",
        dependency("org.test", "common", "2.0")
    );
    publish(
        repository.path(),
        "org.platform",
        "bom",
        "1.0",
        &pom(
            "org.platform",
            "bom",
            "1.0",
            &bom_management,
            EMPTY_DEPENDENCIES,
        ),
    )?;
    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion>
      <parent><groupId>org.platform</groupId><artifactId>parent</artifactId>
        <version>1.0</version><relativePath/></parent>
      <artifactId>child</artifactId>
      <dependencyManagement><dependencies><dependency>
        <groupId>org.platform</groupId><artifactId>bom</artifactId><version>1.0</version>
        <type>pom</type><scope>import</scope>
      </dependency></dependencies></dependencyManagement>
      <dependencies><dependency><groupId>org.test</groupId><artifactId>common</artifactId>
      </dependency></dependencies>
    </project>"#;

    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project))
        .await?;
    assert!(
        resolution
            .selected_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.test:common:2.0")
    );
    Ok(())
}

#[tokio::test]
async fn evaluates_maven4_condition_profiles() -> Result<()> {
    let repository = fixture_repository()?;
    let base = TempDir::new()?;
    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>condition-functions</artifactId><version>1.0</version>
      <profiles>
        <profile><id>true-functions</id>
          <activation><condition>contains(${feature.mode}, 'enabled') &amp;&amp; length(${user.name}) &gt; 5</condition></activation>
          <dependencies><dependency><groupId>org.test</groupId><artifactId>alpha</artifactId>
            <version>1.0</version></dependency></dependencies>
        </profile>
        <profile><id>false-match</id>
          <activation><condition>matches(${feature.mode}, 'disabled-.*')</condition></activation>
          <dependencies><dependency><groupId>org.test</groupId><artifactId>beta</artifactId>
            <version>1.0</version></dependency></dependencies>
        </profile>
        <profile><id>missing-file</id>
          <activation><condition>missing('not-created.txt')</condition></activation>
          <dependencies><dependency><groupId>org.test</groupId><artifactId>common</artifactId>
            <version>3.0</version></dependency></dependencies>
        </profile>
      </profiles>
    </project>"#;
    let mut request = ResolutionRequest::from_project_bytes(project.as_bytes());
    request.context = ResolutionContext::default()
        .with_property("feature.mode", "resolver-enabled")
        .with_property("user.name", "Ristretto");
    request.context.base_directory = Some(base.path().to_path_buf());
    let resolution = resolver(repository.path(), None)?.resolve(&request).await?;
    let selected = resolution
        .selected_dependencies()
        .into_iter()
        .map(|node| node.coordinate.to_string())
        .collect::<BTreeSet<_>>();
    assert!(selected.contains("org.test:alpha:1.0"));
    assert!(selected.contains("org.test:common:3.0"));
    assert!(!selected.contains("org.test:beta:1.0"));
    Ok(())
}

#[tokio::test]
async fn interpolates_dependency_and_repository_policy_booleans() -> Result<()> {
    let artifact_repository = fixture_repository()?;
    let initial_repository = TempDir::new()?;
    let artifact_url = Url::from_directory_path(artifact_repository.path()).map_err(|()| {
        Error::InvalidConfiguration("fixture repository path is not absolute".to_string())
    })?;
    let project = format!(
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
          <modelVersion>4.0.0</modelVersion><groupId>org.test</groupId>
          <artifactId>expressions</artifactId><version>1.0</version>
          <properties><repository.enabled>true</repository.enabled>
          <repository.update>always</repository.update>
          <repository.checksum>ignore</repository.checksum>
          <repository.layout>default</repository.layout>
          <dependency.optional>false</dependency.optional>
          <dependency.scope>runtime</dependency.scope></properties>
          <repositories><repository><id>expressions</id><url>{artifact_url}</url>
          <layout>${{repository.layout}}</layout>
          <releases><enabled>${{repository.enabled}}</enabled>
          <updatePolicy>${{repository.update}}</updatePolicy>
          <checksumPolicy>${{repository.checksum}}</checksumPolicy></releases>
          <snapshots><enabled>false</enabled></snapshots></repository></repositories>
          <dependencies><dependency><groupId>org.test</groupId><artifactId>common</artifactId>
          <version>1.0</version><optional>${{dependency.optional}}</optional>
          <scope>${{dependency.scope}}</scope>
          </dependency></dependencies>
        </project>"#
    );
    let resolution = resolver(initial_repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project))
        .await?;
    let common = resolution
        .nodes
        .iter()
        .find(|node| node.coordinate.key.artifact_id == "common")
        .ok_or_else(|| Error::InvalidConfiguration("common was not resolved".to_string()))?;
    assert!(!common.optional);
    assert_eq!(common.scope, ristretto_pom::DependencyScope::Runtime);
    assert_eq!(common.repository_id.as_deref(), Some("expressions"));
    Ok(())
}

#[tokio::test]
async fn activates_profiles_by_project_packaging() -> Result<()> {
    let repository = fixture_repository()?;
    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>packaging-activation</artifactId><version>1.0</version>
      <profiles>
        <profile><id>jar-profile</id><activation><packaging>jar</packaging></activation>
          <dependencies><dependency><groupId>org.test</groupId><artifactId>alpha</artifactId>
            <version>1.0</version></dependency></dependencies>
        </profile>
        <profile><id>war-profile</id><activation><packaging>war</packaging></activation>
          <dependencies><dependency><groupId>missing</groupId><artifactId>must-not-resolve</artifactId>
            <version>1.0</version></dependency></dependencies>
        </profile>
        <profile><id>packaging-property</id><activation><property>
          <name>packaging</name><value>jar</value>
        </property></activation><dependencies><dependency>
          <groupId>org.test</groupId><artifactId>beta</artifactId><version>1.0</version>
        </dependency></dependencies></profile>
      </profiles>
    </project>"#;
    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project.as_bytes()))
        .await?;
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "alpha" && node.status == NodeStatus::Selected
    }));
    assert!(
        !resolution
            .nodes
            .iter()
            .any(|node| node.coordinate.key.artifact_id == "must-not-resolve")
    );
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "beta" && node.status == NodeStatus::Selected
    }));
    Ok(())
}

#[tokio::test]
async fn activates_profiles_with_negated_os_family_and_version_regex() -> Result<()> {
    let repository = fixture_repository()?;
    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>os-activation</artifactId><version>1.0</version>
      <profiles><profile><id>matching-os</id><activation><os>
        <family>!windows</family><version>regex:6\..*</version>
      </os></activation><dependencies><dependency>
        <groupId>org.test</groupId><artifactId>alpha</artifactId><version>1.0</version>
      </dependency></dependencies></profile></profiles>
    </project>"#;
    let mut request = ResolutionRequest::from_project_bytes(project.as_bytes());
    request.context.os_name = Some("Linux".to_string());
    request.context.os_arch = Some("x86_64".to_string());
    request.context.os_version = Some("6.8.12".to_string());
    let resolution = resolver(repository.path(), None)?.resolve(&request).await?;
    assert!(resolution.nodes.iter().any(|node| {
        node.coordinate.key.artifact_id == "alpha" && node.status == NodeStatus::Selected
    }));
    Ok(())
}

#[tokio::test]
async fn empty_profile_activation_is_not_implicitly_active() -> Result<()> {
    let repository = fixture_repository()?;
    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>empty-activation</artifactId><version>1.0</version>
      <profiles><profile><id>inactive</id><activation/>
        <dependencies><dependency><groupId>missing</groupId>
          <artifactId>must-not-resolve</artifactId><version>1.0</version>
        </dependency></dependencies>
      </profile></profiles>
    </project>"#;
    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project.as_bytes()))
        .await?;
    assert_eq!(resolution.nodes.len(), 1);
    Ok(())
}

#[tokio::test]
async fn pom_properties_do_not_implicitly_activate_profiles() -> Result<()> {
    let repository = fixture_repository()?;
    let project = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>pom-property-activation</artifactId><version>1.0</version>
      <properties><activate.profile>true</activate.profile></properties>
      <profiles><profile><id>inactive</id>
        <activation><property><name>activate.profile</name><value>true</value></property></activation>
        <dependencies><dependency><groupId>missing</groupId>
          <artifactId>must-not-resolve</artifactId><version>1.0</version>
        </dependency></dependencies>
      </profile></profiles>
    </project>"#;
    let resolution = resolver(repository.path(), None)?
        .resolve(&ResolutionRequest::from_project_bytes(project.as_bytes()))
        .await?;
    assert_eq!(resolution.nodes.len(), 1);
    Ok(())
}

#[tokio::test]
async fn resolves_local_system_dependency() -> Result<()> {
    let repository = fixture_repository()?;
    let project = TempDir::new()?;
    let library_directory = project.path().join("lib files");
    fs::create_dir_all(&library_directory)?;
    fs::write(
        library_directory.join("system.jar"),
        b"local-system-artifact",
    )?;
    let project_xml = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
      <modelVersion>4.0.0</modelVersion><groupId>org.local</groupId>
      <artifactId>system-app</artifactId><version>1.0</version>
      <properties><system.file>lib files/system.jar</system.file></properties>
      <dependencies><dependency><groupId>org.local</groupId><artifactId>system-lib</artifactId>
        <version>1.0</version><scope>system</scope>
        <systemPath>${system.file}</systemPath></dependency></dependencies>
    </project>"#;
    let mut request = ResolutionRequest::from_project_bytes(project_xml.as_bytes())
        .with_classpath(Classpath::Compile);
    request.context.base_directory = Some(project.path().to_path_buf());
    let resolver = resolver(repository.path(), None)?;
    let destination = TempDir::new()?;

    let (resolution, report) = resolver
        .resolve_and_download(&request, &FileDestination::new(destination.path()))
        .await?;

    assert!(
        resolution
            .transitive_dependencies()
            .iter()
            .any(|node| node.coordinate.to_string() == "org.local:system-lib:1.0")
    );
    assert_eq!(report.artifacts.len(), 1);
    let artifact = report
        .artifacts
        .first()
        .ok_or_else(|| Error::InvalidConfiguration("system artifact is missing".to_string()))?;
    assert_eq!(fs::read(&artifact.output)?, b"local-system-artifact");
    assert!(resolution.to_lock().is_err());
    Ok(())
}
