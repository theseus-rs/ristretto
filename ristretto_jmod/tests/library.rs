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
