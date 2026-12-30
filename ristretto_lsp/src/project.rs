//! Native workspace, source root, and Maven (`pom.xml`) project discovery.
//!
//! Reads `pom.xml` files using [`ristretto_pom`] and resolves cached JARs from `~/.m2/repository`
//! offline by default. When [`LspConfig::resolve_dependencies`] is explicitly enabled, missing
//! artifacts are fetched via [`ristretto_resolver`].

use crate::server::{DiscoveredProject, LspConfig};
use ristretto_compiler::SourceVersion;
use ristretto_pom::{Dependency, Project};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Directories ignored while scanning workspace folders for `.java` source files.
const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".gradle",
    ".idea",
    ".vscode",
    "build",
    "node_modules",
    "out",
    "target",
];

/// Maximum number of workspace `.java` files preloaded eagerly on startup.
const MAX_PRELOAD_FILES: usize = 4096;

/// Discover Java source roots, Java release version, Maven classpath JARs, and initial source files
/// across `roots`.
#[must_use]
pub fn discover_workspace(roots: &[PathBuf], config: &LspConfig) -> DiscoveredProject {
    let mut project = DiscoveredProject::default();
    let mut seen_class_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut seen_source_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut seen_files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut visited_poms: BTreeSet<PathBuf> = BTreeSet::new();
    let mut missing_coords: Vec<(String, String, String)> = Vec::new();
    let m2_repo = local_m2_repository();
    let empty_props = BTreeMap::new();
    let empty_managed = BTreeMap::new();

    for root in roots {
        if !root.exists() {
            continue;
        }
        // Check for Maven pom.xml at root (and declared submodules).
        let pom_path = root.join("pom.xml");
        if pom_path.is_file() {
            discover_maven_module(
                root,
                &pom_path,
                m2_repo.as_deref(),
                &empty_props,
                &empty_managed,
                &mut visited_poms,
                &mut project,
                &mut seen_class_paths,
                &mut seen_source_paths,
                &mut missing_coords,
            );
        } else {
            // Heuristic source roots for non-Maven Java workspaces.
            let mut found_std_root = false;
            for rel in ["src/main/java", "src/test/java", "src"] {
                let candidate = root.join(rel);
                if candidate.is_dir() && seen_source_paths.insert(candidate.clone()) {
                    project.source_path.push(candidate);
                    found_std_root = true;
                }
            }
            if !found_std_root && seen_source_paths.insert(root.clone()) {
                project.source_path.push(root.clone());
            }
        }
    }

    // Opt-in online Maven artifact resolution via `ristretto_resolver`.
    if config.resolve_dependencies
        && !missing_coords.is_empty()
        && let Some(repo_dir) = &m2_repo
    {
        for jar in resolve_missing_online(&missing_coords, repo_dir) {
            if seen_class_paths.insert(jar.clone()) {
                project.class_path.push(jar);
            }
        }
    }

    // Preload `.java` source files under discovered source paths (or workspace roots).
    let scan_roots: Vec<PathBuf> = if project.source_path.is_empty() {
        roots.to_vec()
    } else {
        project.source_path.clone()
    };

    for scan_root in &scan_roots {
        if !scan_root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(scan_root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                !(e.file_type().is_dir() && IGNORED_DIRS.contains(&name.as_ref()))
            })
            .flatten()
        {
            if project.source_files.len() >= MAX_PRELOAD_FILES {
                break;
            }
            #[expect(
                clippy::filetype_is_file,
                reason = "Only regular Java source files are preloaded; symlinks and special files are skipped"
            )]
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
                && seen_files.insert(path.clone())
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                project.source_files.push((path, text));
            }
        }
    }

    project
}

#[expect(
    clippy::too_many_arguments,
    reason = "Recursive Maven discovery threads inherited parent properties, dependency management, and deduplication sets"
)]
fn discover_maven_module(
    module_dir: &Path,
    pom_path: &Path,
    m2_repo: Option<&Path>,
    inherited_props: &BTreeMap<String, String>,
    inherited_managed: &BTreeMap<(String, String), String>,
    visited_poms: &mut BTreeSet<PathBuf>,
    out: &mut DiscoveredProject,
    seen_class_paths: &mut BTreeSet<PathBuf>,
    seen_source_paths: &mut BTreeSet<PathBuf>,
    missing_coords: &mut Vec<(String, String, String)>,
) {
    let canonical_pom = std::fs::canonicalize(pom_path).unwrap_or_else(|_| pom_path.to_path_buf());
    if !visited_poms.insert(canonical_pom) {
        return;
    }

    let Ok(pom) = Project::from_file(pom_path) else {
        tracing::warn!("Failed to parse Maven POM at {}", pom_path.display());
        return;
    };

    // Merge parent properties with module-local properties (module overrides parent).
    let mut merged_props = inherited_props.clone();
    for (k, v) in &pom.properties {
        merged_props.insert(k.clone(), v.clone());
    }

    // Extract Java source/release version from merged properties.
    if out.java_version.is_none() {
        out.java_version = detect_pom_java_version(&pom, &merged_props);
    }

    // Collect source roots and compiled class output directories.
    let mut src_candidates = vec![
        module_dir.join("src/main/java"),
        module_dir.join("src/test/java"),
    ];
    if let Some(build) = &pom.build {
        if let Some(src_dir) = &build.source_directory {
            src_candidates.push(module_dir.join(src_dir));
        }
        if let Some(test_dir) = &build.test_source_directory {
            src_candidates.push(module_dir.join(test_dir));
        }
    }
    for dir in src_candidates {
        if dir.is_dir() && seen_source_paths.insert(dir.clone()) {
            out.source_path.push(dir);
        }
    }
    for classes_rel in ["target/classes", "target/test-classes"] {
        let dir = module_dir.join(classes_rel);
        if dir.is_dir() && seen_class_paths.insert(dir.clone()) {
            out.class_path.push(dir);
        }
    }

    // Merge inherited `<dependencyManagement>` with module-local managed versions.
    let mut managed_versions = inherited_managed.clone();
    if let Some(dm) = &pom.dependency_management {
        for dep in &dm.dependencies.dependencies {
            if let Some(v) = &dep.version {
                let resolved = interpolate_properties(v, &merged_props, &pom);
                managed_versions.insert((dep.group_id.clone(), dep.artifact_id.clone()), resolved);
            }
        }
    }

    // Resolve declared dependencies offline against `~/.m2/repository`.
    for dep in &pom.dependencies.dependencies {
        if let Some((group, artifact, version, classifier)) =
            resolve_dependency_coords(dep, &pom, &merged_props, &managed_versions)
            && let Some(repo) = m2_repo
            && let Some(jar) = m2_jar_path(repo, &group, &artifact, &version, classifier.as_deref())
        {
            if jar.is_file() {
                if seen_class_paths.insert(jar.clone()) {
                    out.class_path.push(jar);
                }
            } else {
                missing_coords.push((group, artifact, version));
            }
        }
    }

    // Recurse into declared `<modules>` for multi-module Maven workspaces.
    if let Some(modules) = &pom.modules {
        for module_rel in &modules.modules {
            let sub_dir = module_dir.join(module_rel);
            let sub_pom = sub_dir.join("pom.xml");
            if sub_pom.is_file() {
                discover_maven_module(
                    &sub_dir,
                    &sub_pom,
                    m2_repo,
                    &merged_props,
                    &managed_versions,
                    visited_poms,
                    out,
                    seen_class_paths,
                    seen_source_paths,
                    missing_coords,
                );
            }
        }
    }
}

fn detect_pom_java_version(
    pom: &Project,
    props: &BTreeMap<String, String>,
) -> Option<SourceVersion> {
    for key in [
        "maven.compiler.release",
        "maven.compiler.source",
        "maven.compiler.target",
        "java.version",
    ] {
        if let Some(raw) = props.get(key) {
            let value = interpolate_properties(raw, props, pom);
            if let Ok(ver) = value.trim().parse::<SourceVersion>() {
                return Some(ver);
            }
        }
    }
    None
}

fn resolve_dependency_coords(
    dep: &Dependency,
    pom: &Project,
    props: &BTreeMap<String, String>,
    managed: &BTreeMap<(String, String), String>,
) -> Option<(String, String, String, Option<String>)> {
    if dep.r#type.as_deref().is_some_and(|t| t != "jar") {
        return None;
    }
    let group = interpolate_properties(&dep.group_id, props, pom);
    let artifact = interpolate_properties(&dep.artifact_id, props, pom);
    let version = dep
        .version
        .as_deref()
        .map(|v| interpolate_properties(v, props, pom))
        .or_else(|| managed.get(&(group.clone(), artifact.clone())).cloned())?;
    if group.contains("${") || artifact.contains("${") || version.contains("${") {
        return None;
    }
    let classifier = dep
        .classifier
        .as_deref()
        .map(|c| interpolate_properties(c, props, pom));
    Some((group, artifact, version, classifier))
}

fn interpolate_properties(input: &str, props: &BTreeMap<String, String>, pom: &Project) -> String {
    let mut out = input.to_string();
    for _ in 0..4 {
        if !out.contains("${") {
            break;
        }
        let mut next = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(start) = rest.find("${") {
            next.push_str(rest.get(..start).unwrap_or(""));
            let after = rest.get(start + 2..).unwrap_or("");
            if let Some(end) = after.find('}') {
                let key = after.get(..end).unwrap_or("");
                let replacement = match key {
                    "project.version" | "pom.version" => pom
                        .version
                        .as_deref()
                        .or_else(|| pom.parent.as_ref().map(|p| p.version.as_str())),
                    "project.groupId" | "pom.groupId" => pom
                        .group_id
                        .as_deref()
                        .or_else(|| pom.parent.as_ref().map(|p| p.group_id.as_str())),
                    _ => props.get(key).map(String::as_str),
                };
                if let Some(val) = replacement {
                    next.push_str(val);
                } else {
                    next.push_str("${");
                    next.push_str(key);
                    next.push('}');
                }
                rest = after.get(end + 1..).unwrap_or("");
            } else {
                next.push_str(rest.get(start..).unwrap_or(""));
                rest = "";
                break;
            }
        }
        next.push_str(rest);
        if next == out {
            break;
        }
        out = next;
    }
    out
}

/// Construct the standard Maven 2 local repository path for an artifact JAR, rejecting unsafe
/// path-traversal coordinates.
#[must_use]
pub fn m2_jar_path(
    repo: &Path,
    group_id: &str,
    artifact_id: &str,
    version: &str,
    classifier: Option<&str>,
) -> Option<PathBuf> {
    if !is_safe_m2_segment(artifact_id) || !is_safe_m2_segment(version) {
        return None;
    }
    if let Some(c) = classifier
        && !c.is_empty()
        && !is_safe_m2_segment(c)
    {
        return None;
    }
    let mut path = repo.to_path_buf();
    let mut saw_group = false;
    for seg in group_id.split('.') {
        if !is_safe_m2_segment(seg) {
            return None;
        }
        saw_group = true;
        path.push(seg);
    }
    if !saw_group {
        return None;
    }
    path.push(artifact_id);
    path.push(version);
    let filename = match classifier {
        Some(c) if !c.is_empty() => format!("{artifact_id}-{version}-{c}.jar"),
        _ => format!("{artifact_id}-{version}.jar"),
    };
    path.push(filename);
    Some(path)
}

fn is_safe_m2_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('/')
        && !seg.contains('\\')
        && !seg.contains('\0')
}

fn local_m2_repository() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os("RISTRETTO_M2_REPOSITORY") {
        return Some(PathBuf::from(override_dir));
    }
    dirs::home_dir().map(|home| home.join(".m2").join("repository"))
}

#[cfg(not(target_family = "wasm"))]
fn resolve_missing_online(coords: &[(String, String, String)], repo_dir: &Path) -> Vec<PathBuf> {
    // If already executing inside a Tokio runtime, isolate `block_on` onto a dedicated helper
    // thread to avoid a nested-runtime panic.
    if tokio::runtime::Handle::try_current().is_ok() {
        let coords_owned = coords.to_vec();
        let repo_owned = repo_dir.to_path_buf();
        return std::thread::spawn(move || {
            resolve_missing_online_inner(&coords_owned, &repo_owned)
        })
        .join()
        .unwrap_or_default();
    }
    resolve_missing_online_inner(coords, repo_dir)
}

#[cfg(not(target_family = "wasm"))]
fn resolve_missing_online_inner(
    coords: &[(String, String, String)],
    repo_dir: &Path,
) -> Vec<PathBuf> {
    use ristretto_resolver::{ArtifactCoordinate, FileDestination, ResolutionRequest, Resolver};

    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Vec::new();
    };
    let Ok(resolver) = Resolver::builder().build() else {
        return Vec::new();
    };
    let dest = FileDestination::new(repo_dir);
    let mut jars = Vec::new();

    for (group, artifact, version) in coords {
        let Ok(coord) = ArtifactCoordinate::new(group, artifact, version) else {
            continue;
        };
        let req = ResolutionRequest::new(coord);
        let result = rt.block_on(async {
            let resolution = resolver.resolve(&req).await?;
            resolver
                .materializer()
                .materialize(&resolution, &dest)
                .await
        });
        match result {
            Ok(report) => {
                for downloaded in report.artifacts {
                    jars.push(downloaded.output);
                }
            }
            Err(err) => {
                tracing::warn!(
                    "Could not resolve Maven dependency {group}:{artifact}:{version}: {err}"
                );
            }
        }
    }
    jars
}

#[cfg(target_family = "wasm")]
fn resolve_missing_online(_coords: &[(String, String, String)], _repo_dir: &Path) -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_project_discovery_custom_dirs_duplicates_m2_and_online_invalid_coords() {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp").expect("preopened temporary directory");
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        // Multi-module/custom-source POM with dependencyManagement, missing dep, and self module duplicate
        let pom = "<project>
            <modelVersion>4.0.0</modelVersion>
            <groupId>com.example</groupId>
            <artifactId>app</artifactId>
            <version>1.0.0</version>
            <properties><java.version>21</java.version><lib.ver>2.0</lib.ver></properties>
            <build>
                <sourceDirectory>custom-src</sourceDirectory>
                <testSourceDirectory>custom-test</testSourceDirectory>
            </build>
            <dependencyManagement>
                <dependencies>
                    <dependency>
                        <groupId>org.managed</groupId>
                        <artifactId>lib</artifactId>
                        <version>${lib.ver}</version>
                    </dependency>
                </dependencies>
            </dependencyManagement>
            <dependencies>
                <dependency>
                    <groupId>org.managed</groupId>
                    <artifactId>lib</artifactId>
                </dependency>
            </dependencies>
            <modules><module>.</module></modules>
        </project>";
        std::fs::write(root.join("pom.xml"), pom).expect("pom");
        std::fs::create_dir_all(root.join("custom-src")).expect("custom-src");
        std::fs::create_dir_all(root.join("custom-test")).expect("custom-test");
        std::fs::write(root.join("custom-src/App.java"), "class App {}").expect("java");

        let cfg = LspConfig::default();
        let discovered =
            discover_workspace(&[root.to_path_buf(), root.join("nonexistent_root")], &cfg);
        assert!(discovered.source_path.contains(&root.join("custom-src")));
        assert!(discovered.source_path.contains(&root.join("custom-test")));
        assert_eq!(discovered.source_files.len(), 1);

        // m2_jar_path edge cases: bad classifier and empty group
        assert!(m2_jar_path(root, "com.example", "a", "1", Some("../bad")).is_none());
        assert!(m2_jar_path(root, "", "a", "1", None).is_none());

        // resolve_missing_online with invalid coordinate ("..") exercises runtime creation &
        // ArtifactCoordinate::new error continue without making any network requests.
        let invalid_coords = vec![("..".to_string(), "a".to_string(), "1".to_string())];
        assert_eq!(
            resolve_missing_online(&invalid_coords, root),
            Vec::<PathBuf>::new()
        );

        // Also test inside an active Tokio runtime (spawns helper thread branch)
        #[cfg(not(target_family = "wasm"))]
        {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("rt");
            let res = rt.block_on(async { resolve_missing_online(&invalid_coords, root) });
            assert_eq!(res, Vec::<PathBuf>::new());
        }
    }
}
