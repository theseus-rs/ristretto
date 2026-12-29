//! Comprehensive library tests for `ristretto_jmod` (runs under both `--all-features` and
//! `--no-default-features`).

use ristretto_classfile::attributes::{
    Attribute, Exports, ExportsFlags, ModuleAccessFlags, ModuleAttribute, Opens, OpensFlags,
    Provides, Requires, RequiresFlags,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_25};
use ristretto_jmod::{
    CompressionLevel, CreateOptions, DO_NOT_RESOLVE_BY_DEFAULT, EntryTimestamp, Error,
    ExcludePattern, HASH_ALGORITHM, HashOptions, JMOD_MAGIC, JmodArchive, JmodBuilder, JmodSection,
    ModuleDescription, ModuleHashes, ModuleInfoPatch, ModuleResolution, WARN_DEPRECATED,
    WARN_DEPRECATED_FOR_REMOVAL, WARN_INCUBATING, WarnIfResolved, check_magic, compute_jmod_hash,
    compute_modular_jar_hash, create_jmod, hash_modules, patch_module_info, validate_magic,
    validate_module_version,
};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::Path;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
    #[cfg(target_family = "wasm")]
    {
        tempfile::tempdir_in("/tmp")
    }
    #[cfg(not(target_family = "wasm"))]
    {
        tempfile::tempdir()
    }
}

fn minimal_class_bytes(internal_name: &str) -> Result<Vec<u8>, ristretto_classfile::Error> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[derive(Default)]
struct ModuleSpec<'a> {
    name: &'a str,
    version: Option<&'a str>,
    open: bool,
    requires: Vec<(&'a str, RequiresFlags)>,
    exports: Vec<(&'a str, Vec<&'a str>)>,
    opens: Vec<(&'a str, Vec<&'a str>)>,
    uses: Vec<&'a str>,
    provides: Vec<(&'a str, Vec<&'a str>)>,
}

fn build_module_info(spec: &ModuleSpec<'_>) -> Result<Vec<u8>, ristretto_classfile::Error> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info")?;
    let module_name_index = cp.add_module(spec.name)?;
    let version_index = match spec.version {
        Some(ver) => cp.add_utf8(ver)?,
        None => 0,
    };

    let mut requires = Vec::new();
    for (req_name, flags) in &spec.requires {
        let index = cp.add_module(req_name)?;
        requires.push(Requires {
            index,
            flags: *flags,
            version_index: 0,
        });
    }

    let mut exports = Vec::new();
    for (pkg, targets) in &spec.exports {
        let index = cp.add_package(pkg)?;
        let mut to_index = Vec::new();
        for target in targets {
            to_index.push(cp.add_module(target)?);
        }
        exports.push(Exports {
            index,
            flags: ExportsFlags::empty(),
            to_index,
        });
    }

    let mut opens = Vec::new();
    for (pkg, targets) in &spec.opens {
        let index = cp.add_package(pkg)?;
        let mut to_index = Vec::new();
        for target in targets {
            to_index.push(cp.add_module(target)?);
        }
        opens.push(Opens {
            index,
            flags: OpensFlags::empty(),
            to_index,
        });
    }

    let mut uses = Vec::new();
    for service in &spec.uses {
        uses.push(cp.add_class(service)?);
    }

    let mut provides = Vec::new();
    for (service, impls) in &spec.provides {
        let index = cp.add_class(service)?;
        let mut with_index = Vec::new();
        for impl_name in impls {
            with_index.push(cp.add_class(impl_name)?);
        }
        provides.push(Provides { index, with_index });
    }

    let attr_name = cp.add_utf8("Module")?;
    let flags = if spec.open {
        ModuleAccessFlags::OPEN
    } else {
        ModuleAccessFlags::empty()
    };

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        attributes: vec![Attribute::Module {
            name_index: attr_name,
            module: Box::new(ModuleAttribute {
                module_name_index,
                flags,
                version_index,
                requires,
                exports,
                opens,
                uses,
                provides,
            }),
        }],
        ..ClassFile::default()
    };

    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn write_raw_jmod_with_entries(
    entries: &[(&str, &[u8])],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut zip_buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut zip_buf);
        let opts = SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, opts)?;
            writer.write_all(data)?;
        }
        writer.finish()?;
    }
    let mut jmod = Vec::with_capacity(4 + zip_buf.get_ref().len());
    jmod.extend_from_slice(&JMOD_MAGIC);
    jmod.extend_from_slice(zip_buf.get_ref());
    Ok(jmod)
}

fn write_modular_jar(
    path: &Path,
    entries: &[(&str, &[u8])],
) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::create(path)?;
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for (name, data) in entries {
        if name.ends_with('/') {
            writer.add_directory(*name, opts)?;
        } else {
            writer.start_file(*name, opts)?;
            writer.write_all(data)?;
        }
    }
    writer.finish()?;
    Ok(())
}

#[test]
fn magic_header_and_version_validation() {
    assert_eq!(validate_magic(b"JM\x01\x00").unwrap(), (1, 0));
    assert_eq!(validate_magic(b"JM\x01\x00extra").unwrap(), (1, 0));

    assert!(matches!(validate_magic(b""), Err(Error::InvalidMagic)));
    assert!(matches!(
        validate_magic(b"JM\x01"),
        Err(Error::InvalidMagic)
    ));
    assert!(matches!(
        validate_magic(b"PK\x03\x04"),
        Err(Error::InvalidMagic)
    ));
    assert!(matches!(
        validate_magic(b"JM\x02\x00"),
        Err(Error::UnsupportedVersion { major: 2, minor: 0 })
    ));
    assert!(matches!(
        validate_magic(b"JM\x01\x01"),
        Err(Error::UnsupportedVersion { major: 1, minor: 1 })
    ));
    assert!(matches!(
        validate_magic(b"JM\x00\x00"),
        Err(Error::UnsupportedVersion { major: 0, minor: 0 })
    ));

    let dir = create_tempdir().unwrap();
    let valid_path = dir.path().join("valid.jmod");
    fs::write(&valid_path, b"JM\x01\x00rest").unwrap();
    assert_eq!(check_magic(&valid_path).unwrap(), (1, 0));

    let short_path = dir.path().join("short.jmod");
    fs::write(&short_path, b"JM").unwrap();
    assert!(matches!(check_magic(&short_path), Err(Error::InvalidMagic)));

    assert!(matches!(
        JmodArchive::from_slice(b"PK\x03\x04notjmod"),
        Err(Error::InvalidMagic)
    ));
}

#[test]
fn section_parsing_and_formatting() {
    for section in JmodSection::ALL {
        let dir = section.dir_name();
        assert_eq!(JmodSection::from_dir_name(dir), Some(section));
        assert_eq!(dir.parse::<JmodSection>().unwrap(), section);
        assert_eq!(section.to_string(), dir);

        let full = section.entry_path("sub/file.dat");
        assert_eq!(full, format!("{dir}/sub/file.dat"));
        assert_eq!(
            JmodSection::parse_entry_name(&full),
            Some((section, "sub/file.dat"))
        );
    }

    assert_eq!(JmodSection::from_dir_name("unknown"), None);
    assert!(matches!(
        "unknown".parse::<JmodSection>(),
        Err(Error::InvalidSection(_))
    ));
    assert_eq!(JmodSection::parse_entry_name("no_slash"), None);
    assert_eq!(JmodSection::parse_entry_name("other/foo"), None);
}

#[test]
fn exclude_pattern_glob_and_regex_semantics() {
    // Plain glob (shorthand for glob:)
    let p1 = ExcludePattern::parse("*.tmp").unwrap();
    assert!(p1.matches("foo.tmp"));
    assert!(!p1.matches("dir/foo.tmp"));
    assert_eq!(p1.raw(), "*.tmp");

    // Cross-directory glob `**`
    let p2 = ExcludePattern::parse("glob:**/*.tmp").unwrap();
    assert!(!p2.matches("root.tmp"));
    assert!(p2.matches("dir/foo.tmp"));
    assert!(p2.matches("a/b/c.tmp"));
    assert!(p2.matches("a\\b\\c.tmp"));

    // Single char `?`, char classes `[...]`, negated `[!...]`, brace alternation `{a,b}`
    let p3 = ExcludePattern::parse("glob:pkg/file?.{txt,log}").unwrap();
    assert!(p3.matches("pkg/file1.txt"));
    assert!(p3.matches("pkg/fileA.log"));
    assert!(!p3.matches("pkg/file12.txt"));
    assert!(!p3.matches("pkg/file/.txt"));

    let p4 = ExcludePattern::parse("glob:[!0-9][a-z].dat").unwrap();
    assert!(p4.matches("ab.dat"));
    assert!(!p4.matches("1b.dat"));
    assert!(!p4.matches("/b.dat"));

    // Regex full match
    let p5 = ExcludePattern::parse(r"regex:.*\.bak").unwrap();
    assert!(p5.matches("a/b/file.bak"));
    assert!(!p5.matches("a/b/file.bak.keep"));

    // Comma-separated list preserving brace groups
    let list = ExcludePattern::parse_list("glob:**/*.{tmp,bak},regex:^secret/.*").unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().any(|p| p.matches("x/y.bak")));
    assert!(list.iter().any(|p| p.matches("secret/key")));
    assert!(!list.iter().any(|p| p.matches("public/key")));

    // Invalid patterns
    for bad in [
        "",
        "glob:",
        "regex:",
        "glob:[unclosed",
        "glob:{a,b",
        "glob:{a,{b}}",
        "glob:trail\\",
        "regex:[invalid",
    ] {
        assert!(
            ExcludePattern::parse(bad).is_err(),
            "expected error for {bad}"
        );
    }
    assert!(ExcludePattern::parse_list("").is_err());
}

#[test]
fn compression_timestamp_version_and_resolution_parsing() {
    for n in 0..=9u8 {
        let s = format!("zip-{n}");
        let parsed: CompressionLevel = s.parse().unwrap();
        assert_eq!(parsed.level(), n);
        assert_eq!(parsed.to_string(), s);
    }
    for bad in ["zip-10", "zip-", "6", "gzip-6", "zip-a"] {
        assert!(bad.parse::<CompressionLevel>().is_err(), "bad={bad}");
    }
    assert!(CompressionLevel::new(10).is_err());

    // Timestamps
    let ts_offset = EntryTimestamp::parse_iso8601("2022-02-12T12:30:00-05:00").unwrap();
    assert_eq!(ts_offset.utc_parts(), (2022, 2, 12, 17, 30, 0));

    let ts_utc: EntryTimestamp = "2022-02-12T12:30:00Z".parse().unwrap();
    assert_eq!(ts_utc.utc_parts(), (2022, 2, 12, 12, 30, 0));

    let ts_zoned =
        EntryTimestamp::parse_iso8601("2022-02-12T12:30:00+02:00[Europe/Paris]").unwrap();
    assert_eq!(ts_zoned.utc_parts(), (2022, 2, 12, 10, 30, 0));

    // Range boundaries
    assert!(EntryTimestamp::parse_iso8601("1980-01-01T00:00:02Z").is_ok());
    assert!(EntryTimestamp::parse_iso8601("2099-12-31T23:59:59Z").is_ok());
    assert!(EntryTimestamp::parse_iso8601("1980-01-01T00:00:01Z").is_err());
    assert!(EntryTimestamp::parse_iso8601("2100-01-01T00:00:00Z").is_err());
    assert!(EntryTimestamp::parse_iso8601("not-a-date").is_err());

    // Module version validation
    for ok in ["1", "25.0.3", "1.2.3-rc.1+build42"] {
        assert!(validate_module_version(ok).is_ok());
    }
    for bad in ["", "alpha", "1.0-", "1.0+", "1.0-+build"] {
        assert!(validate_module_version(bad).is_err(), "bad={bad}");
    }

    // WarnIfResolved & ModuleResolution
    assert_eq!(
        "deprecated".parse::<WarnIfResolved>().unwrap(),
        WarnIfResolved::Deprecated
    );
    assert_eq!(
        "deprecated-for-removal".parse::<WarnIfResolved>().unwrap(),
        WarnIfResolved::DeprecatedForRemoval
    );
    assert_eq!(
        "incubating".parse::<WarnIfResolved>().unwrap(),
        WarnIfResolved::Incubating
    );
    assert!("invalid".parse::<WarnIfResolved>().is_err());

    let res = ModuleResolution::new(true, Some(WarnIfResolved::Incubating));
    assert_eq!(res.bits(), DO_NOT_RESOLVE_BY_DEFAULT | WARN_INCUBATING);
    assert!(res.do_not_resolve_by_default());
    assert!(res.warn_incubating());
    assert!(!res.warn_deprecated());
    assert!(!res.warn_deprecated_for_removal());
    assert_eq!(res.warn_if_resolved(), Some(WarnIfResolved::Incubating));

    assert_eq!(
        ModuleResolution::from_bits(WARN_DEPRECATED).warn_if_resolved(),
        Some(WarnIfResolved::Deprecated)
    );
    assert_eq!(
        ModuleResolution::from_bits(WARN_DEPRECATED_FOR_REMOVAL).warn_if_resolved(),
        Some(WarnIfResolved::DeprecatedForRemoval)
    );
    assert!(ModuleResolution::default().is_empty());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end JmodBuilder and JmodArchive roundtrip across all 7 sections and attributes"
)]
fn jmod_builder_and_archive_full_roundtrip() {
    let mod_info = build_module_info(&ModuleSpec {
        name: "com.example.full",
        version: None,
        open: true,
        requires: vec![
            ("java.base", RequiresFlags::MANDATED),
            (
                "java.logging",
                RequiresFlags::TRANSITIVE | RequiresFlags::STATIC_PHASE,
            ),
        ],
        exports: vec![
            ("com/example/api", vec![]),
            (
                "com/example/spi",
                vec!["com.example.ext", "com.example.app"],
            ),
        ],
        opens: vec![
            ("com/example/model", vec![]),
            ("com/example/secret", vec!["com.example.test"]),
        ],
        uses: vec!["java/lang/Runnable"],
        provides: vec![(
            "java/lang/Runnable",
            vec!["com/example/api/Main", "com/example/api/Aux"],
        )],
    })
    .unwrap();

    let main_class_bytes = minimal_class_bytes("com/example/api/Main").unwrap();
    let internal_class_bytes = minimal_class_bytes("com/example/internal/Hidden").unwrap();

    let mut hash_map = BTreeMap::new();
    hash_map.insert("com.example.app".to_string(), vec![0xAB; 32]);
    let hashes = ModuleHashes::new(HASH_ALGORITHM, hash_map);

    let ts = EntryTimestamp::parse_iso8601("2025-03-15T08:00:00Z").unwrap();

    let mut builder = JmodBuilder::new()
        .compression(CompressionLevel::new(9).unwrap())
        .date(ts)
        .main_class("com.example.api.Main")
        .module_version("2.5.0")
        .target_platform("linux-amd64")
        .do_not_resolve_by_default(true)
        .warn_if_resolved(WarnIfResolved::DeprecatedForRemoval)
        .hashes(hashes.clone());

    builder.set_module_info(mod_info);
    builder
        .add_entry(
            JmodSection::Classes,
            "com/example/api/Main.class",
            main_class_bytes.clone(),
        )
        .unwrap();
    builder
        .add_entry(
            JmodSection::Classes,
            "com/example/internal/Hidden.class",
            internal_class_bytes,
        )
        .unwrap();
    builder
        .add_entry(JmodSection::Conf, "app.properties", b"mode=prod\n".to_vec())
        .unwrap();
    builder
        .add_entry(
            JmodSection::Include,
            "example.h",
            b"#pragma once\n".to_vec(),
        )
        .unwrap();
    builder
        .add_entry(JmodSection::Legal, "LICENSE", b"MIT\n".to_vec())
        .unwrap();
    builder
        .add_entry(
            JmodSection::Man,
            "man1/example.1",
            b".TH EXAMPLE 1\n".to_vec(),
        )
        .unwrap();
    builder
        .add_entry_with_mode(
            JmodSection::Bin,
            "example",
            b"#!/bin/sh\n".to_vec(),
            Some(0o755),
        )
        .unwrap();
    builder
        .add_entry(JmodSection::Lib, "libexample.so", b"\x7fELF".to_vec())
        .unwrap();

    let bytes1 = builder.build_bytes().unwrap();
    let bytes2 = builder.build_bytes().unwrap();
    // Deterministic reproducible builds when `--date` is fixed!
    assert_eq!(bytes1, bytes2);
    assert_eq!(bytes1.get(0..4), Some(JMOD_MAGIC.as_slice()));
    // Embedded ZIP starts immediately at byte 4 with local file header `PK\x03\x04`.
    assert_eq!(bytes1.get(4..8), Some(b"PK\x03\x04".as_slice()));

    let mut archive = JmodArchive::from_bytes(bytes1).unwrap();
    assert_eq!(archive.header_version(), (1, 0));
    assert_eq!(archive.len(), 9);
    assert!(!archive.is_empty());
    assert!(archive.contains_entry("classes/module-info.class"));

    // Canonical OpenJDK section order: classes (module-info first), conf, include, legal, man, bin, lib
    assert_eq!(
        archive.entry_names().unwrap(),
        vec![
            "classes/module-info.class",
            "classes/com/example/api/Main.class",
            "classes/com/example/internal/Hidden.class",
            "conf/app.properties",
            "include/example.h",
            "legal/LICENSE",
            "man/man1/example.1",
            "bin/example",
            "lib/libexample.so",
        ]
    );

    assert_eq!(
        archive.section_entries(JmodSection::Classes).unwrap().len(),
        3
    );
    assert_eq!(archive.section_entries(JmodSection::Conf).unwrap().len(), 1);
    assert_eq!(archive.section_entries(JmodSection::Bin).unwrap().len(), 1);
    assert_eq!(
        archive
            .read_section_entry(JmodSection::Classes, "com/example/api/Main.class")
            .unwrap(),
        main_class_bytes
    );

    let desc = archive.module_description().unwrap();
    assert_eq!(desc.name, "com.example.full");
    assert_eq!(desc.version.as_deref(), Some("2.5.0"));
    assert!(desc.is_open());
    assert_eq!(desc.main_class.as_deref(), Some("com.example.api.Main"));
    assert_eq!(desc.target_platform.as_deref(), Some("linux-amd64"));
    assert_eq!(
        desc.resolution,
        Some(ModuleResolution::new(
            true,
            Some(WarnIfResolved::DeprecatedForRemoval)
        ))
    );
    assert_eq!(desc.hashes, Some(hashes));
    assert_eq!(desc.concealed_packages(), vec!["com.example.internal"]);

    let described = desc.describe().to_string();
    let expected_describe = "\
com.example.full@2.5.0 open
exports com.example.api
requires java.base mandated
requires java.logging static transitive
uses java.lang.Runnable
provides java.lang.Runnable with com.example.api.Aux com.example.api.Main
qualified exports com.example.spi to com.example.app com.example.ext
opens com.example.model
qualified opens com.example.secret to com.example.test
contains com.example.internal
main-class com.example.api.Main
platform linux-amd64
hashes com.example.app SHA-256 abababababababababababababababababababababababababababababababab
";
    assert_eq!(described, expected_describe);

    // Extract to directory and check files
    let dir = create_tempdir().unwrap();
    let out_dir = dir.path().join("extracted");
    let extracted = archive.extract_to(&out_dir).unwrap();
    assert_eq!(extracted.len(), 9);
    assert_eq!(
        fs::read(out_dir.join("conf/app.properties")).unwrap(),
        b"mode=prod\n"
    );
    assert_eq!(
        fs::read(out_dir.join("lib/libexample.so")).unwrap(),
        b"\x7fELF"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(out_dir.join("bin/example"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(
            mode & 0o111,
            0,
            "expected executable bit preserved on bin/example"
        );
    }

    // `write_file` refuses overwrite when overwrite=false
    let jmod_file = dir.path().join("out.jmod");
    builder.write_file(&jmod_file, false).unwrap();
    assert!(matches!(
        builder.write_file(&jmod_file, false),
        Err(Error::FileAlreadyExists(_))
    ));
    builder.write_file(&jmod_file, true).unwrap();
}

#[test]
fn patch_module_info_replaces_existing_attributes() {
    let raw = build_module_info(&ModuleSpec {
        name: "demo.patch",
        version: Some("1.0"),
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        ..ModuleSpec::default()
    })
    .unwrap();

    let mut first_hashes = BTreeMap::new();
    first_hashes.insert("dep.one".to_string(), vec![0x11; 32]);
    let patched1 = patch_module_info(
        &raw,
        &ModuleInfoPatch {
            module_version: Some("1.1".to_string()),
            main_class: Some("demo.First".to_string()),
            packages: Some(vec!["demo".to_string(), "demo.a".to_string()]),
            target_platform: Some("linux-amd64".to_string()),
            resolution: Some(ModuleResolution::new(
                true,
                Some(WarnIfResolved::Deprecated),
            )),
            hashes: Some(ModuleHashes::new(HASH_ALGORITHM, first_hashes)),
        },
    )
    .unwrap();

    let mut second_hashes = BTreeMap::new();
    second_hashes.insert("dep.two".to_string(), vec![0x22; 32]);
    let patched2 = patch_module_info(
        &patched1,
        &ModuleInfoPatch {
            module_version: Some("2.0".to_string()),
            main_class: Some("demo.Second".to_string()),
            packages: Some(vec!["demo".to_string(), "demo.b".to_string()]),
            target_platform: Some("macos-aarch64".to_string()),
            resolution: Some(ModuleResolution::new(
                false,
                Some(WarnIfResolved::Incubating),
            )),
            hashes: Some(ModuleHashes::new(HASH_ALGORITHM, second_hashes.clone())),
        },
    )
    .unwrap();

    let desc = ModuleDescription::from_bytes(&patched2).unwrap();
    assert_eq!(desc.version.as_deref(), Some("2.0"));
    assert_eq!(desc.main_class.as_deref(), Some("demo.Second"));
    assert_eq!(desc.packages, vec!["demo", "demo.b"]);
    assert_eq!(desc.target_platform.as_deref(), Some("macos-aarch64"));
    assert_eq!(
        desc.resolution,
        Some(ModuleResolution::new(
            false,
            Some(WarnIfResolved::Incubating)
        ))
    );
    assert_eq!(
        desc.hashes,
        Some(ModuleHashes::new(HASH_ALGORITHM, second_hashes))
    );

    // Non-module class fails with MissingModuleInfo
    let plain_class = minimal_class_bytes("demo/NotAModule").unwrap();
    assert!(matches!(
        ModuleDescription::from_bytes(&plain_class),
        Err(Error::MissingModuleInfo)
    ));
}

#[test]
fn extract_rejects_zip_slip_and_invalid_sections() {
    let dir = create_tempdir().unwrap();

    for malicious_entry in [
        "classes/../../evil.txt",
        "classes/../escape.txt",
        "classes/sub/../../escape.txt",
        "classes//double.txt",
        "classes/a\\b.txt",
        "classes/C:/drive.txt",
        "classes/./dot.txt",
    ] {
        let raw = write_raw_jmod_with_entries(&[(malicious_entry, b"pwned")]).unwrap();
        let mut archive = JmodArchive::from_bytes(raw).unwrap();
        let target = dir.path().join("safe_out");
        let res = archive.extract_to(&target);
        assert!(
            matches!(res, Err(Error::InvalidEntryPath(_))),
            "expected InvalidEntryPath for {malicious_entry}, got {res:?}"
        );
        assert!(!dir.path().join("evil.txt").exists());
        assert!(!dir.path().join("escape.txt").exists());
    }

    let bad_section = write_raw_jmod_with_entries(&[("bogus/file.txt", b"data")]).unwrap();
    let mut archive = JmodArchive::from_bytes(bad_section).unwrap();
    assert!(matches!(
        archive.extract_to(dir.path().join("safe_out2")),
        Err(Error::InvalidSection(_))
    ));

    // Builder also rejects unsafe relative paths
    let mut builder = JmodBuilder::new();
    for bad in ["", "/abs", "../up", "a/../b", "a\\b", "dir/"] {
        assert!(
            matches!(
                builder.add_entry(JmodSection::Classes, bad, vec![]),
                Err(Error::InvalidEntryPath(_))
            ),
            "expected builder rejection for {bad}"
        );
    }
}

#[test]
fn create_jmod_from_directories_and_jar_with_excludes_and_duplicates() {
    let dir = create_tempdir().unwrap();
    let cls_dir = dir.path().join("classes");
    let conf_dir = dir.path().join("conf");
    let jar_path = dir.path().join("extra.jar");

    fs::create_dir_all(cls_dir.join("pkg")).unwrap();
    fs::create_dir_all(&conf_dir).unwrap();

    let mi = build_module_info(&ModuleSpec {
        name: "demo.mixed",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        exports: vec![("pkg", vec![])],
        ..ModuleSpec::default()
    })
    .unwrap();
    let cls = minimal_class_bytes("pkg/One").unwrap();
    let cls2 = minimal_class_bytes("pkg/Two").unwrap();

    fs::write(cls_dir.join("module-info.class"), &mi).unwrap();
    fs::write(cls_dir.join("pkg/One.class"), &cls).unwrap();
    fs::write(cls_dir.join("pkg/skip.tmp"), b"skip me").unwrap();
    fs::write(conf_dir.join("settings.conf"), b"k=v").unwrap();
    // Stray module-info.class in non-classes section should warn and be ignored.
    fs::write(conf_dir.join("module-info.class"), &mi).unwrap();

    // JAR has duplicate pkg/One.class (should warn and keep directory copy) + unique pkg/Two.class.
    write_modular_jar(
        &jar_path,
        &[("pkg/One.class", b"duplicate"), ("pkg/Two.class", &cls2)],
    )
    .unwrap();

    let out_jmod = dir.path().join("demo.mixed.jmod");
    let report = create_jmod(
        &out_jmod,
        &CreateOptions {
            class_path: vec![cls_dir, jar_path],
            config: vec![conf_dir],
            excludes: ExcludePattern::parse_list("glob:**/*.tmp").unwrap(),
            ..CreateOptions::default()
        },
    )
    .unwrap();

    assert!(report.warnings.len() >= 2, "warnings={:?}", report.warnings);
    assert_eq!(report.entry_count, 4);

    let mut archive = JmodArchive::open(&out_jmod).unwrap();
    let names = archive.entry_names().unwrap();
    assert_eq!(
        names,
        vec![
            "classes/module-info.class",
            "classes/pkg/One.class",
            "classes/pkg/Two.class",
            "conf/settings.conf",
        ]
    );
    // First class-path entry won on duplicate pkg/One.class
    assert_eq!(archive.read_entry("classes/pkg/One.class").unwrap(), cls);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "tests diamond module graph hashing across JMODs, modular JARs, dry-run, and create"
)]
fn hash_modules_diamond_graph_with_jmods_and_modular_jar() {
    let dir = create_tempdir().unwrap();
    let mp = dir.path().join("mods");
    fs::create_dir_all(&mp).unwrap();

    // Diamond: m.a <- m.b (jmod), m.a <- m.c (jmod), (m.b, m.c) <- m.d (modular jar)
    let mi_a = build_module_info(&ModuleSpec {
        name: "m.a",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        exports: vec![("pa", vec![])],
        ..ModuleSpec::default()
    })
    .unwrap();
    let mi_b = build_module_info(&ModuleSpec {
        name: "m.b",
        requires: vec![
            ("java.base", RequiresFlags::MANDATED),
            ("m.a", RequiresFlags::empty()),
        ],
        exports: vec![("pb", vec![])],
        ..ModuleSpec::default()
    })
    .unwrap();
    let mi_c = build_module_info(&ModuleSpec {
        name: "m.c",
        requires: vec![
            ("java.base", RequiresFlags::MANDATED),
            ("m.a", RequiresFlags::empty()),
        ],
        exports: vec![("pc", vec![])],
        ..ModuleSpec::default()
    })
    .unwrap();
    let mi_d = build_module_info(&ModuleSpec {
        name: "m.d",
        requires: vec![
            ("java.base", RequiresFlags::MANDATED),
            ("m.b", RequiresFlags::empty()),
            ("m.c", RequiresFlags::empty()),
        ],
        exports: vec![("pd", vec![])],
        ..ModuleSpec::default()
    })
    .unwrap();

    for (name, mi, cls_path) in [
        ("m.a", mi_a, "pa/A.class"),
        ("m.b", mi_b, "pb/B.class"),
        ("m.c", mi_c, "pc/C.class"),
    ] {
        let mut b = JmodBuilder::new();
        b.set_module_info(mi);
        b.add_entry(
            JmodSection::Classes,
            cls_path,
            minimal_class_bytes(cls_path.trim_end_matches(".class")).unwrap(),
        )
        .unwrap();
        b.write_file(mp.join(format!("{name}.jmod")), false)
            .unwrap();
    }

    let jar_d = mp.join("m.d.jar");
    write_modular_jar(
        &jar_d,
        &[
            ("META-INF/", b""),
            ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
            ("module-info.class", &mi_d),
            ("pd/", b""),
            ("pd/D.class", &minimal_class_bytes("pd/D").unwrap()),
        ],
    )
    .unwrap();

    // Dry-run computes hashes without mutating m.a.jmod
    let dry = hash_modules(&HashOptions {
        module_path: vec![mp.clone()],
        hash_modules: r"m\..*".to_string(),
        dry_run: true,
    })
    .unwrap();
    assert_eq!(dry.recorded.keys().collect::<Vec<_>>(), vec!["m.a"]);
    let dry_a = dry.recorded.get("m.a").expect("m.a");
    assert_eq!(
        dry_a.hashes.keys().collect::<Vec<_>>(),
        vec!["m.b", "m.c", "m.d"]
    );
    assert_eq!(
        dry_a.hash_for("m.b"),
        Some(compute_jmod_hash(mp.join("m.b.jmod")).unwrap().as_slice())
    );
    assert_eq!(
        dry_a.hash_for("m.c"),
        Some(compute_jmod_hash(mp.join("m.c.jmod")).unwrap().as_slice())
    );
    assert_eq!(
        dry_a.hash_for("m.d"),
        Some(compute_modular_jar_hash(&jar_d).unwrap().as_slice())
    );

    // Verify m.a.jmod was NOT modified during dry-run
    assert!(
        JmodArchive::open(mp.join("m.a.jmod"))
            .unwrap()
            .module_description()
            .unwrap()
            .hashes
            .is_none()
    );

    // Partial match `m\.[cd]` records m.d into m.c only
    let partial = hash_modules(&HashOptions {
        module_path: vec![mp.clone()],
        hash_modules: r"m\.[cd]".to_string(),
        dry_run: true,
    })
    .unwrap();
    assert_eq!(partial.recorded.keys().collect::<Vec<_>>(), vec!["m.c"]);
    assert_eq!(
        partial
            .recorded
            .get("m.c")
            .expect("m.c")
            .hashes
            .keys()
            .collect::<Vec<_>>(),
        vec!["m.d"]
    );

    // Leaf-only match returns NoHashesRecorded
    assert!(matches!(
        hash_modules(&HashOptions {
            module_path: vec![mp.clone()],
            hash_modules: r"m\.d".to_string(),
            dry_run: true,
        }),
        Err(Error::NoHashesRecorded(_))
    ));

    // Real hash_modules updates m.a.jmod on disk
    let real = hash_modules(&HashOptions {
        module_path: vec![mp.clone()],
        hash_modules: r"m\..*".to_string(),
        dry_run: false,
    })
    .unwrap();
    assert_eq!(real, dry);

    let mut archive_a = JmodArchive::open(mp.join("m.a.jmod")).unwrap();
    let desc_a = archive_a.module_description().unwrap();
    assert_eq!(desc_a.hashes.as_ref(), Some(dry_a));
    // Non-module-info entries remain intact
    assert!(archive_a.contains_entry("classes/pa/A.class"));

    // Also test create_jmod with --hash-modules directly
    let cls_root = dir.path().join("cls_a2");
    fs::create_dir_all(cls_root.join("pa")).unwrap();
    let mi_a2 = build_module_info(&ModuleSpec {
        name: "m.a",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        exports: vec![("pa", vec![])],
        ..ModuleSpec::default()
    })
    .unwrap();
    fs::write(cls_root.join("module-info.class"), &mi_a2).unwrap();
    fs::write(
        cls_root.join("pa/A.class"),
        minimal_class_bytes("pa/A").unwrap(),
    )
    .unwrap();

    let created_hashed = dir.path().join("m.a.hashed.jmod");
    create_jmod(
        &created_hashed,
        &CreateOptions {
            class_path: vec![cls_root],
            module_path: vec![mp],
            hash_modules: Some(r"m\..*".to_string()),
            ..CreateOptions::default()
        },
    )
    .unwrap();
    let desc_created = JmodArchive::open(&created_hashed)
        .unwrap()
        .module_description()
        .unwrap();
    assert_eq!(desc_created.hashes.as_ref(), Some(dry_a));
}

#[test]
fn forged_uncompressed_size_in_jmod_does_not_oom() {
    let module_info = build_module_info(&ModuleSpec {
        name: "test.forged",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        ..ModuleSpec::default()
    })
    .unwrap();
    let mut builder = JmodBuilder::new();
    builder.set_module_info(module_info);
    let mut bytes = builder.build_bytes().unwrap();

    // Locate the Local File Header (PK\x03\x04) and Central Directory Header (PK\x01\x02)
    // and overwrite their 32-bit uncompressed size fields with u32::MAX.
    for pos in 4..bytes.len().saturating_sub(30) {
        if bytes.get(pos..pos + 4) == Some(b"PK\x03\x04") {
            if let Some(slot) = bytes.get_mut(pos + 22..pos + 26) {
                slot.copy_from_slice(&u32::MAX.to_le_bytes());
            }
        } else if bytes.get(pos..pos + 4) == Some(b"PK\x01\x02")
            && let Some(slot) = bytes.get_mut(pos + 24..pos + 28)
        {
            slot.copy_from_slice(&u32::MAX.to_le_bytes());
        }
    }

    let mut archive = JmodArchive::from_bytes(bytes).unwrap();
    let entries = archive.entries().unwrap();
    assert_eq!(
        entries.first().map(ristretto_jmod::JmodEntry::size),
        Some(u64::from(u32::MAX))
    );
    let _ = archive.read_entry("classes/module-info.class");
    let _ = archive.module_info_bytes();
}

#[test]
fn exclude_pattern_escapes_brackets_and_error_cases() {
    // parse_list preserving backslash escapes and brackets with commas
    let list = ExcludePattern::parse_list(r"glob:a\,b.txt,glob:[a,b].log,glob:foo\*.dat").unwrap();
    let [p0, p1, p2] = list.as_slice() else {
        panic!("expected 3 patterns, got {}", list.len());
    };
    assert!(p0.matches("a,b.txt"));
    assert!(p1.matches(",.log"));
    assert!(p1.matches("a.log"));
    assert!(p2.matches("foo*.dat"));
    assert!(!p2.matches("foox.dat"));

    // Standalone '}' and ',' outside brace group
    let p_brace = ExcludePattern::parse("glob:foo}bar,baz.txt").unwrap();
    assert!(p_brace.matches("foo}bar,baz.txt"));

    // Escaped characters in character class (both special and non-special) and leading '^'
    let p_cls = ExcludePattern::parse(r"glob:[\-\[\]\^\a]").unwrap();
    assert!(p_cls.matches("-"));
    assert!(p_cls.matches("["));
    assert!(p_cls.matches("]"));
    assert!(p_cls.matches("^"));
    assert!(p_cls.matches("a"));

    let p_caret = ExcludePattern::parse("glob:[^a].txt").unwrap();
    assert!(p_caret.matches("^.txt"));
    assert!(p_caret.matches("a.txt"));
    assert!(!p_caret.matches("b.txt"));

    // Explicit '/' in non-negated character class and unterminated escape in character class
    assert!(matches!(
        ExcludePattern::parse("glob:[a/b]"),
        Err(Error::InvalidPattern(_))
    ));
    assert!(matches!(
        ExcludePattern::parse(r"glob:[a\"),
        Err(Error::InvalidPattern(_))
    ));
}

#[test]
fn archive_debug_getters_directories_and_error_paths() {
    let dir = create_tempdir().unwrap();

    // Archive with directory entry, mode=0 entry, and no module-info.class
    let mut zip_buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut zip_buf);
        let dir_opts = SimpleFileOptions::default();
        writer.add_directory("classes/pkg/", dir_opts).unwrap();
        let zero_mode_opts = SimpleFileOptions::default().unix_permissions(0);
        writer
            .start_file("classes/pkg/Data.txt", zero_mode_opts)
            .unwrap();
        writer.write_all(b"hello").unwrap();
        writer.finish().unwrap();
    }
    let mut raw = Vec::with_capacity(4 + zip_buf.get_ref().len());
    raw.extend_from_slice(&JMOD_MAGIC);
    raw.extend_from_slice(zip_buf.get_ref());

    let mut archive = JmodArchive::from_bytes(raw).unwrap();
    assert!(format!("{archive:?}").contains("JmodArchive"));

    // Exercise all JmodEntry accessor methods
    let entries = archive.entries().unwrap();
    let [dir_entry, file_entry] = entries.as_slice() else {
        panic!("expected 2 entries, got {}", entries.len());
    };
    assert_eq!(dir_entry.section(), JmodSection::Classes);
    assert_eq!(dir_entry.name(), "pkg/");
    assert_eq!(dir_entry.full_name(), "classes/pkg/");
    assert_eq!(dir_entry.size(), 0);
    assert_eq!(dir_entry.compressed_size(), 0);
    assert!(dir_entry.is_dir());
    let _ = dir_entry.unix_mode();

    assert!(!file_entry.is_dir());
    assert_eq!(file_entry.size(), 5);

    // Missing classes/module-info.class
    assert!(matches!(
        archive.module_info_bytes(),
        Err(Error::MissingModuleInfo)
    ));

    // Hash skips directory entries under classes/
    let hash = archive.compute_module_hash().unwrap();
    assert_eq!(hash.len(), 32);

    // Extract handles directory entries and unix_mode == 0
    let out = dir.path().join("out");
    let extracted = archive.extract_to(&out).unwrap();
    assert_eq!(extracted.len(), 1);
    assert!(out.join("classes/pkg").is_dir());
    assert_eq!(
        fs::read(out.join("classes/pkg/Data.txt")).unwrap(),
        b"hello"
    );

    // Short slice (< 4 bytes) fails with InvalidMagic
    assert!(matches!(
        JmodArchive::from_slice(b"JM"),
        Err(Error::InvalidMagic)
    ));

    // entries() rejects invalid section prefix
    let bad_sec = write_raw_jmod_with_entries(&[("unknown/file.txt", b"x")]).unwrap();
    let mut bad_archive = JmodArchive::from_bytes(bad_sec).unwrap();
    assert!(matches!(
        bad_archive.entries(),
        Err(Error::InvalidSection(_))
    ));

    // Corrupt compressed stream in classes/module-info.class yields Error::Zip
    let mi = build_module_info(&ModuleSpec {
        name: "corrupt.zip",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        ..ModuleSpec::default()
    })
    .unwrap();
    let mut b = JmodBuilder::new();
    b.set_module_info(mi);
    let mut jmod_bytes = b.build_bytes().unwrap();
    // Mark classes/module-info.class as encrypted (flag bit 0 = 0x01) in LFH (+6) and CDH (+8)
    // so zip::ZipArchive::by_name returns Err(ZipError::UnsupportedArchive(PASSWORD_REQUIRED)).
    for pos in 4..jmod_bytes.len().saturating_sub(10) {
        if jmod_bytes.get(pos..pos + 4) == Some(b"PK\x03\x04") {
            if let Some(flag_lo) = jmod_bytes.get_mut(pos + 6) {
                *flag_lo |= 0x01;
            }
        } else if jmod_bytes.get(pos..pos + 4) == Some(b"PK\x01\x02")
            && let Some(flag_lo) = jmod_bytes.get_mut(pos + 8)
        {
            *flag_lo |= 0x01;
        }
    }
    let mut corrupt_archive = JmodArchive::from_bytes(jmod_bytes).unwrap();
    assert!(matches!(
        corrupt_archive.module_info_bytes(),
        Err(Error::Zip(_))
    ));
}

#[test]
fn module_info_warn_and_hashes_accessors() {
    assert_eq!(WarnIfResolved::Deprecated.as_str(), "deprecated");
    assert_eq!(
        WarnIfResolved::DeprecatedForRemoval.as_str(),
        "deprecated-for-removal"
    );
    assert_eq!(WarnIfResolved::Incubating.as_str(), "incubating");
    assert_eq!(WarnIfResolved::Deprecated.to_string(), "deprecated");
    assert_eq!(
        WarnIfResolved::DeprecatedForRemoval.to_string(),
        "deprecated-for-removal"
    );
    assert_eq!(WarnIfResolved::Incubating.to_string(), "incubating");

    let mut map = BTreeMap::new();
    map.insert("dep.a".to_string(), vec![0x01, 0xAB, 0xFF]);
    let hashes = ModuleHashes::new(HASH_ALGORITHM, map);
    assert_eq!(hashes.algorithm(), "SHA-256");
    assert_eq!(hashes.hex_hash("dep.a").as_deref(), Some("01abff"));
    assert_eq!(hashes.hex_hash("missing"), None);
}

#[test]
fn module_info_modifiers_unknown_attrs_and_patch_edges() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info").unwrap();
    let module_name_index = cp.add_module("demo.mods").unwrap();
    let attr_name = cp.add_utf8("Module").unwrap();
    let req_idx = cp.add_module("java.base").unwrap();
    let req_ver = cp.add_utf8("25").unwrap();
    let exp_pkg = cp.add_package("demo/exp").unwrap();
    let open_pkg = cp.add_package("demo/open").unwrap();
    let custom_attr = cp.add_utf8("CustomUnknownAttr").unwrap();
    let target_attr = cp.add_utf8("ModuleTarget").unwrap();
    let hashes_attr = cp.add_utf8("ModuleHashes").unwrap();
    let algo_idx = cp.add_utf8("SHA-256").unwrap();

    let mut empty_hashes_info = Vec::new();
    empty_hashes_info.extend_from_slice(&algo_idx.to_be_bytes());
    empty_hashes_info.extend_from_slice(&0u16.to_be_bytes());

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        attributes: vec![
            Attribute::Unknown {
                name_index: custom_attr,
                info: vec![1, 2, 3],
            },
            Attribute::Module {
                name_index: attr_name,
                module: Box::new(ModuleAttribute {
                    module_name_index,
                    flags: ModuleAccessFlags::empty(),
                    version_index: 0,
                    requires: vec![Requires {
                        index: req_idx,
                        flags: RequiresFlags::MANDATED | RequiresFlags::SYNTHETIC,
                        version_index: req_ver,
                    }],
                    exports: vec![Exports {
                        index: exp_pkg,
                        flags: ExportsFlags::MANDATED | ExportsFlags::SYNTHETIC,
                        to_index: vec![],
                    }],
                    opens: vec![Opens {
                        index: open_pkg,
                        flags: OpensFlags::MANDATED | OpensFlags::SYNTHETIC,
                        to_index: vec![],
                    }],
                    uses: vec![],
                    provides: vec![],
                }),
            },
            Attribute::Unknown {
                name_index: target_attr,
                info: vec![0, 0],
            },
            Attribute::Unknown {
                name_index: hashes_attr,
                info: empty_hashes_info,
            },
        ],
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes).unwrap();

    let desc = ModuleDescription::from_bytes(&bytes).unwrap();
    assert_eq!(desc.name_and_version(), "demo.mods");
    assert_eq!(desc.target_platform.as_deref(), Some(""));
    assert!(desc.hashes.as_ref().is_some_and(ModuleHashes::is_empty));

    let describe = ristretto_jmod::DescribeOutput::new(desc.clone());
    assert_eq!(describe.description(), &desc);
    let rendered = describe.to_string();
    assert!(rendered.contains("demo.mods\n"));
    assert!(rendered.contains("exports demo.exp mandated synthetic\n"));
    assert!(rendered.contains("requires java.base mandated synthetic\n"));
    assert!(rendered.contains("opens demo.open mandated synthetic\n"));
    assert!(!rendered.contains("platform "));

    let patched = patch_module_info(
        &bytes,
        &ModuleInfoPatch {
            module_version: Some("1.0".to_string()),
            packages: Some(vec![String::new()]),
            ..ModuleInfoPatch::default()
        },
    )
    .unwrap();
    let patched_desc = ModuleDescription::from_bytes(&patched).unwrap();
    assert_eq!(patched_desc.version.as_deref(), Some("1.0"));
}

#[test]
fn patch_module_info_rejects_non_module_class() {
    let plain = minimal_class_bytes("demo/Plain").unwrap();
    assert!(matches!(
        patch_module_info(
            &plain,
            &ModuleInfoPatch {
                module_version: Some("1.0".to_string()),
                ..ModuleInfoPatch::default()
            }
        ),
        Err(Error::MissingModuleInfo)
    ));
    assert!(matches!(
        patch_module_info(
            &plain,
            &ModuleInfoPatch {
                main_class: Some("demo.Plain".to_string()),
                ..ModuleInfoPatch::default()
            }
        ),
        Err(Error::MissingModuleInfo)
    ));
}

#[test]
fn builder_missing_module_info_and_non_package_entries() {
    let dir = create_tempdir().unwrap();

    let empty_builder = JmodBuilder::new();
    assert!(!empty_builder.contains_entry(JmodSection::Classes, "module-info.class"));
    assert!(matches!(
        empty_builder.build_bytes(),
        Err(Error::MissingModuleInfo)
    ));
    let partial_out = dir.path().join("nested/should_not_exist.jmod");
    assert!(matches!(
        empty_builder.write_file(&partial_out, false),
        Err(Error::MissingModuleInfo)
    ));
    assert!(!partial_out.exists());

    let mi = build_module_info(&ModuleSpec {
        name: "demo.edge",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        ..ModuleSpec::default()
    })
    .unwrap();
    let mut builder = JmodBuilder::new();
    builder
        .add_entry(JmodSection::Classes, "module-info.class", mi)
        .unwrap();
    assert!(builder.contains_entry(JmodSection::Classes, "module-info.class"));
    builder
        .add_entry(
            JmodSection::Classes,
            "META-INF/MANIFEST.MF",
            b"k: v\n".to_vec(),
        )
        .unwrap();
    builder
        .add_entry(JmodSection::Classes, "readme.txt", b"hi".to_vec())
        .unwrap();
    let bytes = builder.build_bytes().unwrap();
    let mut arch = JmodArchive::from_bytes(bytes).unwrap();
    assert_eq!(
        arch.module_description().unwrap().packages,
        Vec::<String>::new()
    );
}

#[test]
fn create_jmod_invalid_paths_and_errors() {
    let dir = create_tempdir().unwrap();

    assert!(matches!(
        create_jmod(
            dir.path().join("err1.jmod"),
            &CreateOptions {
                hash_modules: Some(".*".to_string()),
                ..CreateOptions::default()
            }
        ),
        Err(Error::InvalidOption(_))
    ));

    assert!(matches!(
        create_jmod(
            dir.path().join("err2.jmod"),
            &CreateOptions {
                class_path: vec![dir.path().join("no_such_dir")],
                ..CreateOptions::default()
            }
        ),
        Err(Error::InvalidOption(_))
    ));

    let txt_file = dir.path().join("not_a_jar.txt");
    fs::write(&txt_file, b"hello").unwrap();
    assert!(matches!(
        create_jmod(
            dir.path().join("err3.jmod"),
            &CreateOptions {
                class_path: vec![txt_file.clone()],
                ..CreateOptions::default()
            }
        ),
        Err(Error::InvalidOption(_))
    ));

    assert!(matches!(
        create_jmod(
            dir.path().join("err4.jmod"),
            &CreateOptions {
                config: vec![dir.path().join("no_such_conf")],
                ..CreateOptions::default()
            }
        ),
        Err(Error::InvalidOption(_))
    ));
    assert!(matches!(
        create_jmod(
            dir.path().join("err5.jmod"),
            &CreateOptions {
                config: vec![txt_file],
                ..CreateOptions::default()
            }
        ),
        Err(Error::InvalidOption(_))
    ));

    let empty_cls = dir.path().join("empty_cls");
    fs::create_dir_all(&empty_cls).unwrap();
    assert!(matches!(
        create_jmod(
            dir.path().join("err6.jmod"),
            &CreateOptions {
                class_path: vec![empty_cls],
                ..CreateOptions::default()
            }
        ),
        Err(Error::MissingModuleInfo)
    ));

    #[cfg(unix)]
    {
        let sym_dir = dir.path().join("sym_cls");
        fs::create_dir_all(&sym_dir).unwrap();
        std::os::unix::fs::symlink(dir.path().join("dangling_target"), sym_dir.join("broken"))
            .unwrap();
        assert!(matches!(
            create_jmod(
                dir.path().join("err7.jmod"),
                &CreateOptions {
                    class_path: vec![sym_dir],
                    ..CreateOptions::default()
                }
            ),
            Err(Error::Io(_))
        ));
    }
}

#[test]
fn create_jmod_duplicates_jar_entries_and_unmatched_hashes() {
    let dir = create_tempdir().unwrap();
    let mi = build_module_info(&ModuleSpec {
        name: "demo.dup",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        ..ModuleSpec::default()
    })
    .unwrap();

    let cp1 = dir.path().join("cp1");
    let cp2 = dir.path().join("cp2");
    let mp_empty = dir.path().join("mp_empty");
    fs::create_dir_all(cp1.join("pkg")).unwrap();
    fs::create_dir_all(cp2.join("pkg")).unwrap();
    fs::create_dir_all(&mp_empty).unwrap();

    let cls_bytes = minimal_class_bytes("pkg/A").unwrap();
    fs::write(cp1.join("module-info.class"), &mi).unwrap();
    fs::write(cp1.join("pkg/A.class"), &cls_bytes).unwrap();
    fs::write(cp2.join("module-info.class"), &mi).unwrap();
    fs::write(cp2.join("pkg/A.class"), &cls_bytes).unwrap();

    let jar_dup = dir.path().join("dup.jar");
    write_modular_jar(
        &jar_dup,
        &[
            ("pkg/", b""),
            ("module-info.class", &mi),
            ("META-INF/versions/17/module-info.class", &mi),
            ("pkg/B.class", &minimal_class_bytes("pkg/B").unwrap()),
        ],
    )
    .unwrap();

    let out_dup = dir.path().join("dup.jmod");
    let report = create_jmod(
        &out_dup,
        &CreateOptions {
            class_path: vec![cp1, cp2, jar_dup],
            module_path: vec![mp_empty],
            hash_modules: Some("no_such_module_.*".to_string()),
            ..CreateOptions::default()
        },
    )
    .unwrap();
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("duplicate entry module-info.class"))
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("duplicate entry pkg/A.class"))
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("No hashes recorded"))
    );
}

#[test]
fn hash_modules_discovery_and_error_paths() {
    let dir = create_tempdir().unwrap();

    // Empty module_path
    assert!(matches!(
        hash_modules(&HashOptions {
            module_path: vec![],
            hash_modules: ".*".to_string(),
            dry_run: true,
        }),
        Err(Error::InvalidOption(_))
    ));

    // Invalid regex
    assert!(matches!(
        hash_modules(&HashOptions {
            module_path: vec![dir.path().to_path_buf()],
            hash_modules: "[invalid".to_string(),
            dry_run: true,
        }),
        Err(Error::InvalidPattern(_))
    ));

    // Nonexistent module_path entry
    assert!(matches!(
        hash_modules(&HashOptions {
            module_path: vec![dir.path().join("missing")],
            hash_modules: ".*".to_string(),
            dry_run: true,
        }),
        Err(Error::InvalidOption(_))
    ));

    // Direct .jmod file paths on module_path + directory containing non-module files (subdir,
    // extensionless file, .txt file, and non-modular .jar without module-info.class).
    let mods = dir.path().join("mixed_mods");
    fs::create_dir_all(mods.join("nested_subdir")).unwrap();
    fs::write(mods.join("README"), b"no extension").unwrap();
    fs::write(mods.join("notes.txt"), b"ignored ext").unwrap();
    let plain_jar = mods.join("plain.jar");
    write_modular_jar(&plain_jar, &[("pkg/Plain.class", b"bytes")]).unwrap();

    let mi_base = build_module_info(&ModuleSpec {
        name: "direct.base",
        requires: vec![("java.base", RequiresFlags::MANDATED)],
        ..ModuleSpec::default()
    })
    .unwrap();
    let mi_app = build_module_info(&ModuleSpec {
        name: "direct.app",
        requires: vec![
            ("java.base", RequiresFlags::MANDATED),
            ("direct.base", RequiresFlags::empty()),
        ],
        ..ModuleSpec::default()
    })
    .unwrap();

    let base_jmod = dir.path().join("direct.base.jmod");
    let app_jmod = dir.path().join("direct.app.jmod");
    let mut b1 = JmodBuilder::new();
    b1.set_module_info(mi_base);
    b1.write_file(&base_jmod, false).unwrap();
    let mut b2 = JmodBuilder::new();
    b2.set_module_info(mi_app);
    b2.write_file(&app_jmod, false).unwrap();

    let res = hash_modules(&HashOptions {
        module_path: vec![mods, base_jmod, app_jmod],
        hash_modules: r"direct\..*".to_string(),
        dry_run: true,
    })
    .unwrap();
    assert!(res.recorded.contains_key("direct.base"));

    // Encrypted module-info.class inside a JAR yields Error::Zip during module discovery
    let enc_jar = dir.path().join("encrypted.jar");
    write_modular_jar(&enc_jar, &[("module-info.class", b"dummy")]).unwrap();
    let mut enc_bytes = fs::read(&enc_jar).unwrap();
    for pos in 0..enc_bytes.len().saturating_sub(10) {
        if enc_bytes.get(pos..pos + 4) == Some(b"PK\x03\x04") {
            if let Some(flag_lo) = enc_bytes.get_mut(pos + 6) {
                *flag_lo |= 0x01;
            }
        } else if enc_bytes.get(pos..pos + 4) == Some(b"PK\x01\x02")
            && let Some(flag_lo) = enc_bytes.get_mut(pos + 8)
        {
            *flag_lo |= 0x01;
        }
    }
    fs::write(&enc_jar, enc_bytes).unwrap();
    assert!(matches!(
        hash_modules(&HashOptions {
            module_path: vec![enc_jar],
            hash_modules: ".*".to_string(),
            dry_run: true,
        }),
        Err(Error::Zip(_))
    ));
}
