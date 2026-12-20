//! Integration tests for the module system.

use ristretto_classloader::module::{
    AccessCheckResult, Exports, ModuleDescriptor, ModuleFlags, Opens, Provides, Requires,
    RequiresFlags,
};
use std::collections::BTreeSet;

#[test]
fn test_module_descriptor_new() {
    let desc = ModuleDescriptor::new("com.example.mymodule".to_string());
    assert_eq!(desc.name, "com.example.mymodule");
    assert!(!desc.is_open());
    assert_eq!(desc.requires, [] as [Requires; 0]);
    assert_eq!(desc.exports, [] as [Exports; 0]);
}

#[test]
fn test_module_descriptor_open() {
    let mut desc = ModuleDescriptor::new("com.example.open".to_string());
    desc.flags = ModuleFlags::OPEN;
    assert!(desc.is_open());
}

#[test]
fn test_requires_transitive() {
    let req = Requires {
        name: "java.logging".to_string(),
        flags: RequiresFlags::TRANSITIVE,
        version: None,
    };
    assert!(req.is_transitive());
    assert!(!req.is_static());
    assert!(!req.is_mandated());
}

#[test]
fn test_requires_static() {
    let req = Requires {
        name: "java.compiler".to_string(),
        flags: RequiresFlags::STATIC_PHASE,
        version: None,
    };
    assert!(!req.is_transitive());
    assert!(req.is_static());
}

#[test]
fn test_exports_unqualified() {
    let exp = Exports {
        package: "com/example/api".to_string(),
        targets: None,
    };
    assert!(!exp.is_qualified());
    assert!(exp.exports_to("any.module"));
    assert!(exp.exports_to("other.module"));
}

#[test]
fn test_exports_qualified() {
    let exp = Exports {
        package: "com/example/internal".to_string(),
        targets: Some(vec!["com.example.impl".to_string()]),
    };
    assert!(exp.is_qualified());
    assert!(exp.exports_to("com.example.impl"));
    assert!(!exp.exports_to("com.example.other"));
}

#[test]
fn test_opens_unqualified() {
    let opens = Opens {
        package: "com/example/reflect".to_string(),
        targets: None,
    };
    assert!(!opens.is_qualified());
    assert!(opens.opens_to("any.module"));
}

#[test]
fn test_opens_qualified() {
    let opens = Opens {
        package: "com/example/internal".to_string(),
        targets: Some(vec!["com.example.test".to_string()]),
    };
    assert!(opens.is_qualified());
    assert!(opens.opens_to("com.example.test"));
    assert!(!opens.opens_to("com.example.other"));
}

#[test]
fn test_provides() {
    let provides = Provides {
        service: "java/util/spi/LocaleServiceProvider".to_string(),
        implementations: vec!["com/example/MyLocaleProvider".to_string()],
    };
    assert_eq!(provides.service, "java/util/spi/LocaleServiceProvider");
    assert_eq!(provides.implementations.len(), 1);
}

#[test]
fn test_module_descriptor_exports_package() {
    let mut desc = ModuleDescriptor::new("com.example".to_string());
    desc.exports.push(Exports {
        package: "com/example/api".to_string(),
        targets: None,
    });
    desc.exports.push(Exports {
        package: "com/example/internal".to_string(),
        targets: Some(vec!["com.example.impl".to_string()]),
    });

    // Unqualified export
    assert!(desc.exports_package("com/example/api", None));
    assert!(desc.exports_package("com/example/api", Some("any.module")));

    // Qualified export
    assert!(!desc.exports_package("com/example/internal", None));
    assert!(desc.exports_package("com/example/internal", Some("com.example.impl")));
    assert!(!desc.exports_package("com/example/internal", Some("other.module")));

    // Non-exported package
    assert!(!desc.exports_package("com/example/private", None));
}

#[test]
fn test_module_descriptor_opens_package() {
    let mut desc = ModuleDescriptor::new("com.example".to_string());
    desc.packages.insert("com/example/reflect".to_string());
    desc.packages.insert("com/example/internal".to_string());

    desc.opens.push(Opens {
        package: "com/example/reflect".to_string(),
        targets: None,
    });
    desc.opens.push(Opens {
        package: "com/example/internal".to_string(),
        targets: Some(vec!["com.example.test".to_string()]),
    });

    // Unqualified open
    assert!(desc.opens_package("com/example/reflect", None));
    assert!(desc.opens_package("com/example/reflect", Some("any.module")));

    // Qualified open
    assert!(!desc.opens_package("com/example/internal", None));
    assert!(desc.opens_package("com/example/internal", Some("com.example.test")));
}

#[test]
fn test_open_module_opens_all_packages() {
    let mut desc = ModuleDescriptor::new("com.example.open".to_string());
    desc.flags = ModuleFlags::OPEN;
    desc.packages.insert("com/example/open/pkg1".to_string());
    desc.packages.insert("com/example/open/pkg2".to_string());

    // Open modules implicitly open all packages
    assert!(desc.opens_package("com/example/open/pkg1", None));
    assert!(desc.opens_package("com/example/open/pkg2", Some("any.module")));

    // But non-existent packages are not opened
    assert!(!desc.opens_package("com/example/open/nonexistent", None));
}

#[test]
fn test_automatic_module_from_jar_name() {
    let packages: BTreeSet<String> = std::iter::once("com/example/lib".to_string()).collect();

    let desc = ModuleDescriptor::automatic_from_jar_name("my-library-1.0.0.jar", None, packages)
        .expect("should create automatic module");

    assert_eq!(desc.name, "my.library");

    // Automatic modules export all packages
    assert!(desc.exports_package("com/example/lib", None));

    // Automatic modules open all packages
    assert!(desc.opens_package("com/example/lib", None));

    // Automatic modules require java.base
    assert!(desc.requires_module("java.base"));
}

#[test]
fn test_automatic_module_with_manifest_name() {
    let packages: BTreeSet<String> = std::iter::once("com/example/lib".to_string()).collect();

    let desc = ModuleDescriptor::automatic_from_jar_name(
        "ugly-jar-name.jar",
        Some("com.example.beautiful.name"),
        packages,
    )
    .expect("should create automatic module");

    // Manifest name takes precedence
    assert_eq!(desc.name, "com.example.beautiful.name");
}

#[test]
fn test_automatic_module_name_derivation() {
    // Test various JAR name patterns
    let test_cases = [
        ("foo.jar", "foo"),
        ("foo-bar.jar", "foo.bar"),
        ("foo-bar-1.0.jar", "foo.bar"),
        ("foo-bar-1.0.0.jar", "foo.bar"),
        ("foo_bar.jar", "foo.bar"),
        ("foo-bar-baz.jar", "foo.bar.baz"),
    ];

    for (jar_name, expected) in test_cases {
        let packages = BTreeSet::new();
        let desc = ModuleDescriptor::automatic_from_jar_name(jar_name, None, packages)
            .unwrap_or_else(|_| panic!("should create automatic module from {jar_name}"));
        assert_eq!(
            desc.name, expected,
            "JAR {jar_name} should derive module name {expected}"
        );
    }
}

#[test]
fn test_access_check_result() {
    assert!(AccessCheckResult::Allowed.is_allowed());
    assert!(!AccessCheckResult::Allowed.is_denied());

    assert!(!AccessCheckResult::NotReadable.is_allowed());
    assert!(AccessCheckResult::NotReadable.is_denied());

    assert!(!AccessCheckResult::NotExported.is_allowed());
    assert!(AccessCheckResult::NotExported.is_denied());

    assert!(!AccessCheckResult::NotOpened.is_allowed());
    assert!(AccessCheckResult::NotOpened.is_denied());
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "compares the OpenJDK module descriptors"
)]
async fn openjdk_service_module_preserves_its_descriptor_on_the_upgrade_path()
-> Result<(), Box<dyn std::error::Error>> {
    use ristretto_classloader::module::{ModuleFinder, ModulePathFinder, ModuleSource};
    use ristretto_test_util::jdk::{find_openjdk_25_bin, tool_in_bin};
    use std::{fs, process::Command};

    let Some(bin) = find_openjdk_25_bin(&["javac", "jar"]) else {
        return Ok(());
    };
    let temp = tempfile::tempdir()?;
    let src = temp.path().join("src");
    let classes = temp.path().join("classes");
    let jar = temp.path().join("distribution.jar");
    let mut javac = Command::new(tool_in_bin(&bin, "javac"));
    javac.arg("-d").arg(&classes);
    for (name, code) in [
        (
            "module-info.java",
            "module fixture.service { exports fixture.api; provides java.lang.Runnable with fixture.impl.Worker; }",
        ),
        (
            "fixture/api/Marker.java",
            "package fixture.api; public interface Marker {}",
        ),
        (
            "fixture/impl/Worker.java",
            "package fixture.impl; public class Worker implements Runnable { public void run() {} public static void main(String[] args) {} }",
        ),
    ] {
        let file = src.join(name);
        fs::create_dir_all(file.parent().ok_or("missing source directory")?)?;
        fs::write(&file, code)?;
        javac.arg(file);
    }
    let compiled = javac.output()?;
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let packed = Command::new(tool_in_bin(&bin, "jar"))
        .args(["--create", "--file"])
        .arg(&jar)
        .args(["--main-class", "fixture.impl.Worker", "-C"])
        .arg(&classes)
        .arg(".")
        .output()?;
    assert!(
        packed.status.success(),
        "{}",
        String::from_utf8_lossy(&packed.stderr)
    );

    let exploded = ModulePathFinder::new(std::slice::from_ref(&classes)).await?;
    let upgraded = ModulePathFinder::from_upgrade_path(std::slice::from_ref(&jar)).await?;
    let original = exploded
        .find("fixture.service")
        .ok_or("missing exploded module")?;
    let replacement = upgraded
        .find("fixture.service")
        .ok_or("missing upgraded module")?;
    assert_eq!(original.source(), &ModuleSource::ModulePath);
    assert_eq!(replacement.source(), &ModuleSource::Upgrade);
    assert_eq!(replacement.location(), Some(&jar));
    let descriptor = replacement.descriptor();
    assert_eq!(
        descriptor.packages,
        ["fixture/api".to_owned(), "fixture/impl".to_owned()].into()
    );
    assert_eq!(descriptor.packages, original.descriptor().packages);
    assert_eq!(descriptor.exports, original.descriptor().exports);
    assert_eq!(
        descriptor.provides,
        [Provides {
            service: "java/lang/Runnable".to_owned(),
            implementations: vec!["fixture/impl/Worker".to_owned()],
        }]
    );
    assert_eq!(descriptor.provides, original.descriptor().provides);
    assert_eq!(
        descriptor.main_class.as_deref(),
        Some("fixture/impl/Worker")
    );
    assert!(original.descriptor().main_class.is_none());
    Ok(())
}
