use super::effective_dependency;
use crate::metadata::RepositoryMetadata;
use crate::resolver::SYSTEM_REPOSITORY_ID;
use crate::resolver::materializer::{ChecksumDigester, merge_repository_policy, parse_checksum};
use crate::resolver::model::{
    activation_matches, active_profiles, add_project_properties, append_pom_repositories,
    artifact_type, dependency_from_pom, interpolate, interpolated_checksum_policy,
    interpolated_update_policy, jdk_matches, merge_dependencies, os_family_matches,
    os_version_matches, pom_checksum_policy, pom_update_policy, raw_project_coordinate,
};
use crate::resolver::session::{
    ResolutionSession, derive_scope, exclusion_matches, matching_override,
    record_selection_attempt, required_system_path, retain_repositories, same_repository_settings,
    selected_artifact_key, selected_constraint_version, system_file_url, system_repository,
    validate_metadata_key, validate_overrides,
};
use crate::resolver::{
    ArtifactSelection, Classpath, ConflictPolicy, ResolutionRequest, ResolutionRoot, Resolver,
};
use crate::{
    ArtifactCoordinate, ArtifactKey, Authentication, ChecksumPolicy, Mirror, NodeId,
    OverrideAction, OverrideRule, Proxy, RemoteRepository, RepositoryPolicy, ResolutionContext,
    SecretString, UpdatePolicy, Version,
};
use ristretto_pom::DependencyScope::{Compile, Provided, Runtime};
use ristretto_pom::{
    Activation, ActivationFile, ActivationOs, Dependencies, Dependency, DependencyScope, Exclusion,
    Parent, Profile, Profiles, Project, Repositories, Repository, RepositoryLayout,
};
use std::collections::{BTreeMap, BTreeSet};
use tempfile::TempDir;

#[test]
fn parses_common_checksum_sidecar_formats() {
    let checksum = "0123456789abcdef0123456789abcdef01234567";
    for sidecar in [
        checksum.to_string(),
        format!("{checksum}  artifact.jar"),
        format!("SHA1(artifact.jar)={checksum}"),
        format!("SHA1(artifact.jar) = {checksum}"),
    ] {
        assert_eq!(
            parse_checksum(sidecar.as_bytes(), "SHA-1").as_deref(),
            Some(checksum)
        );
    }
    assert!(parse_checksum(b"not-a-checksum", "SHA-1").is_none());
}

#[test]
fn exact_mirror_precedes_an_earlier_wildcard_and_preserves_policies() {
    let source = RemoteRepository::central();
    let wildcard = Mirror {
        repository: RemoteRepository::new("wildcard", "https://wildcard.example")
            .expect("wildcard mirror"),
        mirror_of: "*".to_string(),
    };
    let exact = Mirror {
        repository: RemoteRepository::new("exact", "https://exact.example").expect("exact mirror"),
        mirror_of: "central".to_string(),
    };
    let resolver = Resolver::builder()
        .repositories(vec![source.clone()])
        .mirror(wildcard)
        .mirror(exact)
        .build()
        .expect("resolver");

    let repositories = resolver.apply_mirrors(std::slice::from_ref(&source));
    assert_eq!(repositories.len(), 1);
    let repository = repositories.first().expect("exact mirror");
    assert_eq!(repository.id, "exact");
    assert_eq!(repository.releases, source.releases);
    assert_eq!(repository.snapshots, source.snapshots);
    assert_eq!(resolver.apply_mirrors(&repositories), repositories);

    let mut releases = source.clone();
    releases.snapshots.enabled = false;
    let mut snapshots = source;
    snapshots.releases.enabled = false;
    snapshots.snapshots.enabled = true;
    let merged = resolver.apply_mirrors(&[releases, snapshots]);
    assert_eq!(merged.len(), 1);
    assert!(
        merged
            .first()
            .is_some_and(|repository| repository.releases.enabled)
    );
    assert!(
        merged
            .first()
            .is_some_and(|repository| repository.snapshots.enabled)
    );
}

#[test]
fn covers_request_builder_classpath_and_artifact_type_boundaries() {
    let coordinate = ArtifactCoordinate::new("org.example", "demo", "1").expect("coordinate");
    let context = ResolutionContext::default().with_property("revision", "1");
    let override_rule = OverrideRule::new(
        crate::OverrideMatcher::new("org.example", "demo"),
        OverrideAction::Exclude,
    );
    let selection = ArtifactSelection {
        main_artifacts: false,
        poms: true,
        attachments: vec![("sources".to_string(), "jar".to_string())],
    };
    let request = ResolutionRequest::new(coordinate.clone())
        .with_root(ResolutionRoot::ProjectBytes {
            bytes: b"<project/>".to_vec(),
            include_artifact: false,
        })
        .with_classpath(Classpath::Compile)
        .with_context(context.clone())
        .with_override(override_rule)
        .with_conflict_policy(ConflictPolicy::NearestFirst)
        .with_transitive_repositories(false)
        .with_artifacts(selection.clone());
    assert_eq!(request.roots.len(), 2);
    assert_eq!(request.context, context);
    assert_eq!(request.artifacts, selection);
    assert!(!request.transitive_repositories);
    assert!(Classpath::Compile.includes(Provided));
    assert!(!Classpath::Compile.includes(Runtime));
    assert!(Classpath::Runtime.includes(Runtime));
    assert!(!Classpath::Runtime.includes(DependencyScope::Test));
    assert!(Classpath::Test.includes(DependencyScope::System));
    assert!(!Classpath::Test.includes(DependencyScope::Import));

    let bytes_request = ResolutionRequest::from_project_bytes(b"<project/>".to_vec());
    assert!(matches!(
        bytes_request.roots.as_slice(),
        [ResolutionRoot::ProjectBytes { .. }]
    ));
    let path_request = ResolutionRequest::from_project_file("pom.xml");
    assert!(matches!(
        path_request.roots.as_slice(),
        [ResolutionRoot::ProjectFile(_)]
    ));

    for (kind, extension, classifier) in [
        ("test-jar", "jar", Some("tests")),
        ("java-source", "jar", Some("sources")),
        ("javadoc", "jar", Some("javadoc")),
        ("ejb-client", "jar", Some("client")),
        ("bundle", "jar", None),
        ("maven-plugin", "jar", None),
        ("ejb", "jar", None),
        ("classpath-jar", "jar", None),
        ("modular-jar", "jar", None),
        ("processor", "jar", None),
        ("classpath-processor", "jar", None),
        ("modular-processor", "jar", None),
        ("zip", "zip", None),
    ] {
        assert_eq!(
            artifact_type(kind),
            (extension.to_string(), classifier),
            "{kind}"
        );
    }
    assert_eq!(coordinate.key.extension, "jar");
}

#[test]
fn covers_interpolation_and_activation_boundaries() {
    let coordinate = ArtifactCoordinate::new("org.example", "child", "2").expect("coordinate");
    let parent = ArtifactCoordinate::new("org.example", "parent", "1").expect("parent");
    let mut properties = BTreeMap::new();
    add_project_properties(&mut properties, &coordinate, Some(&parent));
    properties.insert("one".to_string(), "${two}".to_string());
    properties.insert("two".to_string(), "value".to_string());
    let temporary = TempDir::new().expect("temp directory");
    std::fs::write(temporary.path().join("present"), b"fixture").expect("fixture");
    let mut context = ResolutionContext {
        base_directory: Some(temporary.path().to_path_buf()),
        java_version: Some("17.0.2".to_string()),
        os_name: Some("Linux".to_string()),
        os_arch: Some("x86_64".to_string()),
        os_version: Some("6.8".to_string()),
        ..ResolutionContext::default()
    };
    context
        .environment
        .insert("CHANNEL".to_string(), "release".to_string());
    context
        .properties
        .insert("mode".to_string(), "release".to_string());
    assert_eq!(
        interpolate("${one}-${project.parent.version}", &properties, &context)
            .expect("interpolation"),
        "value-1"
    );
    assert_eq!(
        interpolate("${env.CHANNEL}", &properties, &context).expect("environment"),
        "release"
    );
    assert_eq!(
        interpolate("${basedir}", &properties, &context).expect("base directory"),
        temporary.path().to_string_lossy()
    );
    assert_eq!(
        interpolate("${unknown}", &properties, &context).expect("unresolved"),
        "${unknown}"
    );
    assert_eq!(
        interpolate("${unterminated", &properties, &context).expect("unterminated"),
        "${unterminated"
    );
    properties.insert("cycle".to_string(), "${cycle}".to_string());
    assert!(interpolate("${cycle}", &properties, &context).is_err());
    for index in 0..65 {
        properties.insert(format!("deep{index}"), format!("${{deep{}}}", index + 1));
    }
    assert!(interpolate("${deep0}", &properties, &context).is_err());

    let activation = Activation::builder()
        .jdk("[17,18)")
        .os(ActivationOs::builder()
            .name("linux")
            .family("unix")
            .arch("x86_64")
            .version("regex:6\\.[0-9]+")
            .build())
        .property("mode", Some("release".to_string()))
        .file(ActivationFile::exists("present"))
        .packaging("jar")
        .condition("true")
        .build();
    assert!(activation_matches(
        &activation,
        "jar",
        &context,
        &properties
    ));
    assert!(activation_matches(
        &Activation::property("mode", None),
        "jar",
        &context,
        &properties
    ));

    assert!(!activation_matches(
        &Activation::jdk("21"),
        "jar",
        &context,
        &properties
    ));
    assert!(!activation_matches(
        &Activation::builder().os(ActivationOs::windows()).build(),
        "jar",
        &context,
        &properties
    ));
    assert!(!activation_matches(
        &Activation::property("missing", None),
        "jar",
        &context,
        &properties
    ));
    assert!(!activation_matches(
        &Activation::property("mode", Some("!release".to_string())),
        "jar",
        &context,
        &properties
    ));
    assert!(!activation_matches(
        &Activation::builder()
            .file(ActivationFile::missing("present"))
            .build(),
        "jar",
        &context,
        &properties
    ));
    assert!(!activation_matches(
        &Activation::builder().packaging("war").build(),
        "jar",
        &context,
        &properties
    ));
    assert!(!activation_matches(
        &Activation::builder().condition("false").build(),
        "jar",
        &context,
        &properties
    ));
    let no_base = ResolutionContext::default();
    assert!(!activation_matches(
        &Activation::builder()
            .file(ActivationFile::exists("present"))
            .build(),
        "jar",
        &no_base,
        &properties
    ));

    let mut project = Project::new("org.example", "profiles", "1");
    let mut default_profile = Profile::new("default");
    default_profile.activation = Some(Activation::active_by_default());
    let mut explicit = Profile::new("explicit");
    explicit.activation = Some(Activation::default());
    project.profiles = Some(Profiles::from_vec(vec![default_profile, explicit]));
    assert_eq!(
        active_profiles(&project, "jar", &context, &properties)
            .first()
            .map(|profile| profile.id.as_str()),
        Some("default")
    );
    context.active_profiles.insert("explicit".to_string());
    assert_eq!(
        active_profiles(&project, "jar", &context, &properties)
            .first()
            .map(|profile| profile.id.as_str()),
        Some("explicit")
    );
    context.inactive_profiles.insert("explicit".to_string());
    assert_eq!(
        active_profiles(&Project::new("g", "a", "1"), "jar", &context, &properties),
        [] as [&Profile; 0]
    );
}

#[test]
fn covers_os_jdk_scope_override_and_checksum_helpers() {
    for (family, name) in [
        ("windows", "Windows 11"),
        ("os/2", "OS/2"),
        ("netware", "NetWare"),
        ("dos", "MS-DOS"),
        ("mac", "Mac OS X"),
        ("tandem", "NONSTOP_KERNEL"),
        ("unix", "Linux"),
        ("win9x", "Windows 98"),
        ("z/os", "OS/390"),
        ("os/400", "OS/400"),
        ("openvms", "OpenVMS"),
        ("haiku", "Haiku"),
    ] {
        assert!(os_family_matches(family, Some(name)), "{family}");
        assert!(!os_family_matches(&format!("!{family}"), Some(name)));
    }
    assert!(!os_family_matches("unix", None));
    assert!(os_version_matches(None, None));
    assert!(!os_version_matches(Some("1"), None));
    assert!(os_version_matches(Some("!2"), Some("1")));
    assert!(!os_version_matches(Some("regex:["), Some("1")));
    assert!(jdk_matches("[17,18)", "17.0.1"));
    assert!(jdk_matches("!8", "17"));
    assert!(jdk_matches("17", "17.0.1"));
    assert!(!jdk_matches("[invalid", "17"));

    assert_eq!(derive_scope(Compile, Compile), Some(Compile));
    assert_eq!(derive_scope(Compile, Runtime), Some(Runtime));
    assert_eq!(derive_scope(Runtime, Compile), Some(Runtime));
    assert_eq!(derive_scope(Provided, Compile), None);

    let key = ArtifactKey::new("org.example", "demo")
        .and_then(|key| key.with_extension("zip"))
        .expect("key");
    let broad = OverrideRule::new(
        crate::OverrideMatcher::new("org.example", "demo"),
        OverrideAction::Exclude,
    );
    let mut narrow_matcher = crate::OverrideMatcher::new("org.example", "demo");
    narrow_matcher.extension = Some("zip".to_string());
    let narrow = OverrideRule::new(narrow_matcher, OverrideAction::Exclude);
    assert_eq!(
        matching_override(&[broad.clone(), narrow.clone()], &key),
        Some(&narrow)
    );
    assert!(
        matching_override(
            std::slice::from_ref(&broad),
            &ArtifactKey::new("x", "y").expect("key")
        )
        .is_none()
    );
    assert!(validate_overrides(&[broad.clone(), narrow]).is_ok());
    assert!(validate_overrides(&[broad.clone(), broad]).is_err());

    let exact = BTreeSet::from([("org.example".to_string(), "demo".to_string())]);
    let wildcard = BTreeSet::from([("*".to_string(), "*".to_string())]);
    assert!(exclusion_matches(&exact, &key));
    assert!(exclusion_matches(&wildcard, &key));
    assert!(!exclusion_matches(&BTreeSet::new(), &key));

    for algorithm in ["SHA-512", "SHA-256", "SHA-1", "MD5"] {
        let expected_length = match algorithm {
            "SHA-512" => 128,
            "SHA-256" => 64,
            "SHA-1" => 40,
            _ => 32,
        };
        let mut digester = ChecksumDigester::new(algorithm);
        digester.update(b"fixture");
        assert_eq!(digester.finish().len(), expected_length);
        assert!(parse_checksum(&vec![b'a'; expected_length], algorithm).is_some());
    }
    assert!(parse_checksum(b"00", "unsupported").is_none());
    assert!(parse_checksum(b"", "MD5").is_none());

    let attempt_key = ArtifactKey::new("org.example", "attempt").expect("attempt key");
    let selection = BTreeMap::from([(attempt_key.clone(), Version::new("1"))]);
    let mut attempted = Vec::new();
    record_selection_attempt(
        (&mut attempted, &selection),
        (attempt_key.to_string(), vec!["[1,2)".to_string()]),
    )
    .expect("first attempt");
    assert!(
        record_selection_attempt(
            (&mut attempted, &selection),
            (attempt_key.to_string(), vec!["[1,2)".to_string()],),
        )
        .is_err()
    );

    assert!(selected_constraint_version(&BTreeMap::new(), &BTreeMap::new(), &attempt_key).is_err());
    assert!(
        selected_constraint_version(
            &BTreeMap::from([(attempt_key.clone(), NodeId(7))]),
            &BTreeMap::new(),
            &attempt_key,
        )
        .is_err()
    );

    let coordinate =
        ArtifactCoordinate::new("org.example", "system", "1").expect("system coordinate");
    let dependency = effective_dependency(coordinate.key.clone(), "1");
    assert!(required_system_path(&dependency, &coordinate).is_err());
    assert!(system_file_url(std::path::Path::new("relative"), &coordinate).is_err());
    assert!(selected_artifact_key(&coordinate, "/", None).is_err());
    assert!(selected_artifact_key(&coordinate, "jar", Some("/")).is_err());
}

#[test]
fn covers_pom_repository_conversion_and_builder_validation() {
    let properties = BTreeMap::from([
        ("repo.id".to_string(), "declared".to_string()),
        (
            "repo.url".to_string(),
            "https://repo.example/maven".to_string(),
        ),
        ("enabled".to_string(), "true".to_string()),
        ("update".to_string(), "interval:15".to_string()),
        ("checksum".to_string(), "fail".to_string()),
    ]);
    let context = ResolutionContext::default();
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "Maven POM XML property placeholders use ${name} syntax"
    )]
    let policy: ristretto_pom::RepositoryPolicy = quick_xml::de::from_str(
        "<releases><enabled>${enabled}</enabled><updatePolicy>${update}</updatePolicy>\
         <checksumPolicy>${checksum}</checksumPolicy></releases>",
    )
    .expect("policy");
    let repository = Repository::builder("${repo.id}", "${repo.url}")
        .layout(RepositoryLayout::Default)
        .releases(policy.clone())
        .snapshots(policy)
        .build();
    let mut converted = Vec::new();
    append_pom_repositories(
        &mut converted,
        Some(&Repositories::from_vec(vec![repository.clone()])),
        &properties,
        &context,
    )
    .expect("repositories");
    let first = converted.first().expect("converted repository");
    assert_eq!(first.id, "declared");
    assert_eq!(first.releases.update, UpdatePolicy::IntervalMinutes(15));
    assert_eq!(first.snapshots.checksum, ChecksumPolicy::Fail);
    append_pom_repositories(
        &mut converted,
        Some(&Repositories::from_vec(vec![repository])),
        &properties,
        &context,
    )
    .expect("replace repository");
    assert_eq!(converted.len(), 1);
    append_pom_repositories(&mut converted, None, &properties, &context).expect("none");

    let legacy = Repository::builder("legacy", "https://repo.example")
        .layout(RepositoryLayout::Legacy)
        .build();
    assert!(
        append_pom_repositories(
            &mut Vec::new(),
            Some(&Repositories::from_vec(vec![legacy])),
            &properties,
            &context,
        )
        .is_err()
    );

    for (pom, expected) in [
        (ristretto_pom::UpdatePolicy::Always, UpdatePolicy::Always),
        (ristretto_pom::UpdatePolicy::Daily, UpdatePolicy::Daily),
        (ristretto_pom::UpdatePolicy::Never, UpdatePolicy::Never),
        (
            ristretto_pom::UpdatePolicy::Interval("interval:5".to_string()),
            UpdatePolicy::IntervalMinutes(5),
        ),
    ] {
        assert_eq!(pom_update_policy(Some(&pom)).expect("policy"), expected);
    }
    assert_eq!(
        pom_update_policy(None).expect("default"),
        UpdatePolicy::Daily
    );
    assert!(
        pom_update_policy(Some(&ristretto_pom::UpdatePolicy::Interval(
            "invalid".to_string()
        )))
        .is_err()
    );
    assert_eq!(
        pom_checksum_policy(Some(&ristretto_pom::ChecksumPolicy::Fail)),
        ChecksumPolicy::Fail
    );
    assert_eq!(
        pom_checksum_policy(Some(&ristretto_pom::ChecksumPolicy::Ignore)),
        ChecksumPolicy::Ignore
    );
    assert_eq!(
        pom_checksum_policy(Some(&ristretto_pom::ChecksumPolicy::Warn)),
        ChecksumPolicy::Warn
    );
    assert_eq!(pom_checksum_policy(None), ChecksumPolicy::Warn);

    let invalid_update: ristretto_pom::RepositoryPolicy =
        quick_xml::de::from_str("<releases><updatePolicy>${missing}</updatePolicy></releases>")
            .expect("expression");
    assert!(interpolated_update_policy(&invalid_update, &properties, &context).is_err());
    let invalid_checksum: ristretto_pom::RepositoryPolicy =
        quick_xml::de::from_str("<releases><checksumPolicy>${missing}</checksumPolicy></releases>")
            .expect("expression");
    assert!(interpolated_checksum_policy(&invalid_checksum, &properties, &context).is_err());

    let reserved = RemoteRepository::new(SYSTEM_REPOSITORY_ID, "file:///").expect("reserved");
    assert!(
        Resolver::builder()
            .repositories(vec![reserved])
            .build()
            .is_err()
    );
    let first = RemoteRepository::new("duplicate", "https://one.example").expect("first");
    let second = RemoteRepository::new("duplicate", "https://two.example").expect("second");
    assert!(
        Resolver::builder()
            .repositories(vec![first, second])
            .build()
            .is_err()
    );
    let source = RemoteRepository::new("source", "https://source.example").expect("source");
    assert!(
        Resolver::builder()
            .repository(source.clone())
            .build()
            .is_ok()
    );
    let reserved_mirror = Mirror {
        repository: RemoteRepository::new(SYSTEM_REPOSITORY_ID, "file:///")
            .expect("reserved mirror"),
        mirror_of: "*".to_string(),
    };
    assert!(
        Resolver::builder()
            .repositories(vec![source])
            .mirror(reserved_mirror)
            .build()
            .is_err()
    );
    assert!(system_repository().expect("system").releases.enabled);

    let mut disabled = RepositoryPolicy::disabled();
    let enabled = RepositoryPolicy {
        update: UpdatePolicy::Always,
        ..RepositoryPolicy::enabled()
    };
    merge_repository_policy(&mut disabled, enabled);
    assert_eq!(disabled.update, UpdatePolicy::Always);

    let key = ArtifactKey::new("org.example", "demo").expect("key");
    let mismatched: RepositoryMetadata = quick_xml::de::from_str(
        "<metadata><groupId>other</groupId><artifactId>demo</artifactId></metadata>",
    )
    .expect("metadata");
    assert!(validate_metadata_key(&mismatched, &key, "memory://metadata").is_err());
}

#[test]
fn covers_raw_coordinates_and_dependency_merge_precedence() {
    let context = ResolutionContext::default();
    let inherited = Project::builder("child")
        .parent(Parent::new("org.example", "parent", "1"))
        .build_project();
    assert_eq!(
        raw_project_coordinate(&inherited, &context)
            .expect("inherited coordinate")
            .to_string(),
        "org.example:child:1"
    );
    assert!(raw_project_coordinate(&Project::builder("child").build_project(), &context).is_none());

    let source = Dependencies::from_vec(vec![
        Dependency::builder("org.example", "demo")
            .r#type("test-jar")
            .exclusion(Exclusion::new("org.excluded", "direct"))
            .build(),
    ]);
    // Type participates in the management key, so use a matching managed
    // test-jar entry to exercise every inherited technical value.
    let managed_test = dependency_from_pom(
        &Dependency::builder("org.example", "demo")
            .version("2")
            .r#type("test-jar")
            .scope(Runtime)
            .optional(true)
            .system_path("/managed")
            .exclusion(Exclusion::new("org.excluded", "managed"))
            .build(),
        &BTreeMap::new(),
        &context,
    )
    .expect("managed test dependency");
    let management = BTreeMap::from([(managed_test.key.clone(), managed_test)]);
    let mut destination = Vec::new();
    merge_dependencies(
        &mut destination,
        &source,
        &management,
        &BTreeMap::new(),
        &context,
    )
    .expect("managed merge");
    let merged = destination.first().expect("merged dependency");
    assert_eq!(merged.version.as_deref(), Some("2"));
    assert_eq!(merged.scope, Runtime);
    assert!(merged.optional);
    assert_eq!(merged.system_path.as_deref(), Some("/managed"));
    assert_eq!(merged.key.classifier.as_deref(), Some("tests"));

    let replacement = Dependencies::from_vec(vec![
        Dependency::builder("org.example", "demo")
            .version("3")
            .r#type("test-jar")
            .build(),
    ]);
    merge_dependencies(
        &mut destination,
        &replacement,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &context,
    )
    .expect("replacement merge");
    assert_eq!(destination.len(), 1);
    let merged = destination.first().expect("replaced dependency");
    assert_eq!(merged.version.as_deref(), Some("3"));
    assert_eq!(merged.scope, Runtime);
    assert!(merged.optional);

    let inherited_version = Dependencies::from_vec(vec![
        Dependency::builder("org.example", "demo")
            .r#type("test-jar")
            .build(),
    ]);
    merge_dependencies(
        &mut destination,
        &inherited_version,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &context,
    )
    .expect("inherit existing version");
    assert_eq!(
        destination
            .first()
            .expect("inherited dependency")
            .version
            .as_deref(),
        Some("3")
    );

    let mut repositories = vec![RemoteRepository::central()];
    retain_repositories(
        &mut repositories,
        &[
            RemoteRepository::central(),
            RemoteRepository::new("other", "https://other.example").expect("other"),
        ],
    );
    assert_eq!(repositories.len(), 2);

    let base = RemoteRepository::new("same", "https://one.example").expect("base");
    assert!(same_repository_settings(&base, &base));
    let mut different = base.clone();
    different.releases.enabled = false;
    assert!(!same_repository_settings(&base, &different));
    let mut different = base.clone();
    different.snapshots.enabled = false;
    assert!(!same_repository_settings(&base, &different));
    let mut different = base.clone();
    different.authentication = Some(Authentication::Bearer(SecretString::new("token")));
    assert!(!same_repository_settings(&base, &different));
    let mut different = base.clone();
    different.proxy = Some(Proxy::new("http://proxy.example").expect("proxy"));
    assert!(!same_repository_settings(&base, &different));

    let resolver = Resolver::builder()
        .repositories(vec![base.clone()])
        .build()
        .expect("resolver");
    let request = ResolutionRequest::new(
        ArtifactCoordinate::new("org.example", "root", "1").expect("root coordinate"),
    );
    let session = ResolutionSession::new(&resolver, &request);
    let same_url = RemoteRepository::new("alternate", "https://one.example").expect("same URL");
    assert_eq!(
        session
            .repositories_with_declared(std::slice::from_ref(&base), &[same_url])
            .len(),
        1
    );
    let occupied =
        RemoteRepository::new("same~declared-1", "https://occupied.example").expect("occupied");
    let declared =
        RemoteRepository::new("same", "https://two.example").expect("declared duplicate");
    let repositories = session.repositories_with_declared(&[base, occupied], &[declared]);
    assert!(repositories.iter().any(|repository| {
        repository.id == "same~declared-2" && repository.url == "https://two.example/"
    }));
    let known = repositories.first().expect("known repository").clone();
    assert_eq!(
        session
            .repositories_with_declared(&repositories, &[known])
            .len(),
        repositories.len()
    );
}

#[test]
fn covers_additional_model_policy_dependency_and_checksum_branches() {
    let mut properties = BTreeMap::from([
        ("cls".to_string(), "linux".to_string()),
        ("ver".to_string(), "1.2.3".to_string()),
        ("sys".to_string(), "/opt/lib.jar".to_string()),
        ("opt".to_string(), "true".to_string()),
        ("sc".to_string(), "runtime".to_string()),
        ("eg".to_string(), "org.excl".to_string()),
        ("ea".to_string(), "excl-art".to_string()),
        ("cycle".to_string(), "${cycle}".to_string()),
    ]);
    let mut context = ResolutionContext::default();
    context
        .environment
        .insert("CHANNEL".to_string(), "release".to_string());
    context
        .properties
        .insert("mode".to_string(), "release".to_string());

    // dependency_from_pom with XML-parsed expressions for classifier, version, systemPath, optional, scope, exclusions
    let xml_dep: Dependency = quick_xml::de::from_str(
        "<dependency><groupId>org.example</groupId><artifactId>demo</artifactId>\
         <version>${ver}</version><classifier>${cls}</classifier><systemPath>${sys}</systemPath>\
         <optional>${opt}</optional><scope>${sc}</scope>\
         <exclusions><exclusion><groupId>${eg}</groupId><artifactId>${ea}</artifactId></exclusion></exclusions>\
         </dependency>",
    )
    .expect("xml dep");
    let effective = dependency_from_pom(&xml_dep, &properties, &context).expect("effective dep");
    assert_eq!(effective.key.classifier.as_deref(), Some("linux"));
    assert_eq!(effective.version.as_deref(), Some("1.2.3"));
    assert_eq!(effective.system_path.as_deref(), Some("/opt/lib.jar"));
    assert!(effective.optional);
    assert!(effective.optional_explicit);
    assert_eq!(effective.scope, Runtime);
    assert!(effective.scope_explicit);

    // Trigger interpolation errors in classifier, version, systemPath, exclusions, optional, scope
    for xml in [
        "<dependency><groupId>g</groupId><artifactId>a</artifactId><classifier>${cycle}</classifier></dependency>",
        "<dependency><groupId>g</groupId><artifactId>a</artifactId><version>${cycle}</version></dependency>",
        "<dependency><groupId>g</groupId><artifactId>a</artifactId><systemPath>${cycle}</systemPath></dependency>",
        "<dependency><groupId>g</groupId><artifactId>a</artifactId><exclusions><exclusion><groupId>${cycle}</groupId><artifactId>b</artifactId></exclusion></exclusions></dependency>",
        "<dependency><groupId>g</groupId><artifactId>a</artifactId><optional>${cycle}</optional></dependency>",
        "<dependency><groupId>g</groupId><artifactId>a</artifactId><scope>${cycle}</scope></dependency>",
    ] {
        let dep: Dependency = quick_xml::de::from_str(xml).expect("cycle dep");
        assert!(dependency_from_pom(&dep, &properties, &context).is_err());
    }

    // raw_project_coordinate with group_id present but version missing
    let no_ver = Project::builder("child")
        .group_id("org.example")
        .build_project();
    assert!(raw_project_coordinate(&no_ver, &context).is_none());

    // merge_dependencies: managed with explicit scope/optional/system_path/exclusions AND existing with system_path
    let managed_xml: Dependency = quick_xml::de::from_str(
        "<dependency><groupId>org.example</groupId><artifactId>managed</artifactId>\
         <version>1.0</version><scope>runtime</scope><optional>true</optional>\
         <systemPath>/managed.jar</systemPath>\
         <exclusions><exclusion><groupId>x</groupId><artifactId>y</artifactId></exclusion></exclusions>\
         </dependency>",
    )
    .expect("managed xml");
    let managed_eff = dependency_from_pom(&managed_xml, &properties, &context).expect("managed");
    let management = BTreeMap::from([(managed_eff.key.clone(), managed_eff)]);
    let mut dest = Vec::new();
    let bare = Dependencies::from_vec(vec![Dependency::builder("org.example", "managed").build()]);
    merge_dependencies(&mut dest, &bare, &management, &properties, &context)
        .expect("merge managed");
    let merged = dest.first().expect("merged");
    assert_eq!(merged.scope, Runtime);
    assert!(merged.optional);
    assert_eq!(merged.system_path.as_deref(), Some("/managed.jar"));

    // Existing entry inherits system_path/scope/optional when management lacks explicit flags
    let unexplicit_mgmt = BTreeMap::from([(
        merged.key.clone(),
        super::EffectiveDependency {
            key: merged.key.clone(),
            version: None,
            scope: Compile,
            scope_explicit: false,
            system_path: None,
            optional: false,
            optional_explicit: false,
            exclusions: BTreeSet::new(),
        },
    )]);
    merge_dependencies(&mut dest, &bare, &unexplicit_mgmt, &properties, &context)
        .expect("merge existing");
    let merged = dest.first().expect("merged existing");
    assert_eq!(merged.scope, Runtime);
    assert!(merged.optional);
    assert_eq!(merged.system_path.as_deref(), Some("/managed.jar"));

    // activation_matches: packaging property, env property, and cyclic property value fallback
    assert!(activation_matches(
        &Activation::property("packaging", Some("jar".to_string())),
        "jar",
        &context,
        &properties
    ));
    assert!(activation_matches(
        &Activation::property("env.CHANNEL", Some("release".to_string())),
        "jar",
        &context,
        &properties
    ));
    context
        .properties
        .insert("cycle".to_string(), "${cycle}".to_string());
    assert!(!activation_matches(
        &Activation::property("mode", Some("${cycle}".to_string())),
        "jar",
        &context,
        &properties
    ));

    // append_pom_repositories with cyclic layout expression
    let bad_layout_repo = Repository::builder("bad", "https://repo.example")
        .layout(RepositoryLayout::Other("${cycle}".to_string()))
        .build();
    assert!(
        append_pom_repositories(
            &mut Vec::new(),
            Some(&Repositories::from_vec(vec![bad_layout_repo])),
            &properties,
            &context,
        )
        .is_err()
    );

    // interpolated_update_policy and interpolated_checksum_policy all branches in one instantiation
    for (raw, expected) in [
        ("always", UpdatePolicy::Always),
        ("daily", UpdatePolicy::Daily),
        ("never", UpdatePolicy::Never),
        ("interval:10", UpdatePolicy::IntervalMinutes(10)),
    ] {
        let p: ristretto_pom::RepositoryPolicy = quick_xml::de::from_str(&format!(
            "<releases><updatePolicy>{raw}</updatePolicy></releases>"
        ))
        .expect("update policy");
        assert_eq!(
            interpolated_update_policy(&p, &properties, &context).expect("update"),
            expected
        );
    }
    assert_eq!(
        interpolated_update_policy(
            &ristretto_pom::RepositoryPolicy::default(),
            &properties,
            &context
        )
        .expect("default update"),
        UpdatePolicy::Daily
    );

    for (raw, expected) in [
        ("fail", ChecksumPolicy::Fail),
        ("ignore", ChecksumPolicy::Ignore),
        ("warn", ChecksumPolicy::Warn),
    ] {
        let p: ristretto_pom::RepositoryPolicy = quick_xml::de::from_str(&format!(
            "<releases><checksumPolicy>{raw}</checksumPolicy></releases>"
        ))
        .expect("checksum policy");
        assert_eq!(
            interpolated_checksum_policy(&p, &properties, &context).expect("checksum"),
            expected
        );
    }
    assert_eq!(
        interpolated_checksum_policy(
            &ristretto_pom::RepositoryPolicy::default(),
            &properties,
            &context
        )
        .expect("default checksum"),
        ChecksumPolicy::Warn
    );

    // parse_checksum with '=' format falling back to first candidate when length differs
    assert_eq!(
        parse_checksum(b"SHA1(demo.jar) = deadbeef", "SHA-1").as_deref(),
        Some("deadbeef")
    );

    // apply_mirrors wildcard fallback (no exact match)
    let repo = RemoteRepository::new("other-repo", "https://other.example").expect("other");
    let wildcard = Mirror {
        repository: RemoteRepository::new("mirror-all", "https://mirror.example").expect("mirror"),
        mirror_of: "*".to_string(),
    };
    let resolver = Resolver::builder()
        .repositories(vec![repo.clone()])
        .mirror(wildcard)
        .build()
        .expect("resolver");
    let mirrored = resolver.apply_mirrors(&[repo]);
    assert_eq!(mirrored.first().map(|r| r.id.as_str()), Some("mirror-all"));
    properties.clear();
}
