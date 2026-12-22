//! Unit and integration tests for the `ristretto_javap` library API.

#[path = "../formatter/attributes.rs"]
mod attributes;
#[path = "../formatter/bytecode.rs"]
mod bytecode;
#[path = "../formatter/constants.rs"]
mod constants;

use indoc::indoc;
use ristretto_classfile::attributes::{
    Attribute, Exports, ExportsFlags, ModuleAccessFlags, ModuleAttribute, Opens, OpensFlags,
    Provides, Requires, RequiresFlags,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, Constant, ConstantPool, JAVA_25};
use ristretto_javap::{
    ClassMetadata, Disassembler, Error, Options, format_bytes, format_bytes_with_metadata,
    format_class_file, format_class_file_with_metadata,
};

#[test]
fn format_minimum_class_default_and_verbose() {
    let bytes = include_bytes!("../../../classes/Minimum.class");

    let default_out = format_bytes(bytes, &Options::default()).unwrap();
    assert_eq!(
        indoc! {r#"
            Compiled from "Minimum.java"
            public class Minimum {
              public Minimum();
            }
        "#},
        default_out
    );

    let metadata = ClassMetadata::from_bytes(bytes).with_source("/tmp/Minimum.class");
    let verbose_out =
        format_bytes_with_metadata(bytes, Some(&metadata), &Options::verbose()).unwrap();
    assert!(verbose_out.starts_with("Classfile /tmp/Minimum.class\n"));
    assert!(verbose_out.contains("  size "));
    assert!(verbose_out.contains("  SHA-256 checksum "));
    assert!(verbose_out.contains("  Compiled from \"Minimum.java\"\n"));
    assert!(verbose_out.contains("  minor version: 0\n  major version: 52\n"));
    assert!(verbose_out.contains("  flags: (0x0021) ACC_PUBLIC, ACC_SUPER\n"));
    assert!(verbose_out.contains("  this_class: #7                          // Minimum\n"));
    assert!(
        verbose_out.contains("  super_class: #2                         // java/lang/Object\n")
    );
    assert!(verbose_out.contains("Constant pool:\n"));
    assert!(verbose_out.contains("      stack=1, locals=1, args_size=1\n"));
    assert!(verbose_out.contains(
        "         1: invokespecial #1                  // Method java/lang/Object.\"<init>\":()V\n"
    ));
    assert!(verbose_out.contains("SourceFile: \"Minimum.java\"\n"));
}

#[test]
fn format_module_default_and_verbose() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info").unwrap();
    let mod_name = cp.add_module("com.example.app").unwrap();
    let mod_ver = cp.add_utf8("1.0").unwrap();
    let req_mod = cp.add_module("java.base").unwrap();
    let req_ver = cp.add_utf8("25").unwrap();
    let pkg = cp.add_package("com/example/api").unwrap();
    let svc = cp.add_class("java/lang/Runnable").unwrap();
    let impl_cls = cp.add_class("com/example/api/Task").unwrap();
    let mod_attr_name = cp.add_utf8("Module").unwrap();
    let mp_attr_name = cp.add_utf8("ModulePackages").unwrap();
    let mmc_attr_name = cp.add_utf8("ModuleMainClass").unwrap();

    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        super_class: 0,
        interfaces: vec![],
        fields: vec![],
        methods: vec![],
        attributes: vec![
            Attribute::Module {
                name_index: mod_attr_name,
                module: Box::new(ModuleAttribute {
                    module_name_index: mod_name,
                    flags: ModuleAccessFlags::OPEN,
                    version_index: mod_ver,
                    requires: vec![Requires {
                        index: req_mod,
                        flags: RequiresFlags::MANDATED | RequiresFlags::TRANSITIVE,
                        version_index: req_ver,
                    }],
                    exports: vec![Exports {
                        index: pkg,
                        flags: ExportsFlags::empty(),
                        to_index: vec![req_mod],
                    }],
                    opens: vec![Opens {
                        index: pkg,
                        flags: OpensFlags::empty(),
                        to_index: vec![],
                    }],
                    uses: vec![svc],
                    provides: vec![Provides {
                        index: svc,
                        with_index: vec![impl_cls],
                    }],
                }),
            },
            Attribute::ModulePackages {
                name_index: mp_attr_name,
                package_indexes: vec![pkg],
            },
            Attribute::ModuleMainClass {
                name_index: mmc_attr_name,
                main_class_index: impl_cls,
            },
        ],
        code_source_url: None,
    };

    let def = format_class_file(&class_file, &Options::default()).unwrap();
    assert_eq!(
        indoc! {"
            open module com.example.app@1.0 {
              requires transitive java.base;
              exports com.example.api to
                java.base;
              opens com.example.api;
              uses java.lang.Runnable;
              provides  java.lang.Runnable with
                com.example.api.Task;
            }
        "},
        def
    );

    let verbose = format_class_file(&class_file, &Options::verbose()).unwrap();
    assert!(verbose.contains("open module com.example.app@1.0\n"));
    assert!(verbose.contains("Module:\n"));
    assert!(verbose.contains("ModulePackages:\n"));
    assert!(verbose.contains("// com.example.api\n"));
    assert!(verbose.contains("ModuleMainClass:"));
    assert!(verbose.contains("// com.example.api.Task\n"));
}

#[test]
fn verify_reports_errors_and_disassembler_supports_metadata() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("Broken").unwrap();
    // Invalid constant pool reference inside a Class entry triggers verification failure.
    cp.push(Constant::Class(u16::MAX));
    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        ..ClassFile::default()
    };

    let disassembler = Disassembler::new(Options::new().with_verify(true));
    assert!(disassembler.options().verify);
    let err = disassembler
        .disassemble_class_file(&class_file, None)
        .unwrap_err();
    assert!(matches!(err, Error::Verification(_)));

    let mut out = String::new();
    let err = disassembler
        .write_class_file(&mut out, &class_file, None)
        .unwrap_err();
    assert!(matches!(err, Error::Verification(_)));
    assert!(out.contains("public class Broken {"));

    let meta = ClassMetadata::default().with_source("mem://Broken.class");
    let plain = format_class_file_with_metadata(
        &class_file,
        Some(&meta),
        &Options::new().with_sysinfo(true),
    )
    .unwrap();
    assert!(plain.starts_with("Classfile mem://Broken.class\n"));
}

#[test]
fn options_builders_metadata_months_and_bytes_helpers() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let opts = Options::new()
        .with_verbose(true)
        .with_disassembled(true)
        .with_line_and_local_variable_tables(true)
        .with_descriptors(true)
        .with_sysinfo(true)
        .with_constants(true)
        .with_verify(false);
    assert!(opts.verbose);
    assert!(opts.show_disassembled);
    assert!(opts.show_line_and_local_variable_tables);
    assert!(opts.show_descriptors);
    assert!(opts.show_sysinfo);
    assert!(opts.show_constants);

    // Exercise `write_bytes` auto-computed metadata path (metadata = None, sysinfo = true)
    let min_bytes = include_bytes!("../../../classes/Minimum.class");
    let auto_meta_out = format_bytes(min_bytes, &Options::verbose()).unwrap();
    assert!(auto_meta_out.contains("SHA-256 checksum "));
    assert!(auto_meta_out.contains("size "));

    // Exercise `format_last_modified` across all 12 months plus pre-epoch timestamp and size=None
    let cf = ClassFile::from_slice(min_bytes).unwrap();
    // 15th of each month in 2024 (~30.4 days apart from Jan 15, 2024 = 1705320000)
    let month_timestamps: &[u64] = &[
        1_705_320_000, // Jan
        1_708_000_000, // Feb
        1_710_500_000, // Mar
        1_713_200_000, // Apr
        1_715_800_000, // May
        1_718_450_000, // Jun
        1_721_050_000, // Jul
        1_723_750_000, // Aug
        1_726_400_000, // Sep
        1_729_000_000, // Oct
        1_731_650_000, // Nov
        1_734_250_000, // Dec
    ];
    for (idx, secs) in month_timestamps.iter().enumerate() {
        let mut meta =
            ClassMetadata::default().with_last_modified(UNIX_EPOCH + Duration::from_secs(*secs));
        if idx % 2 == 0 {
            meta.size = Some(min_bytes.len());
        }
        let out =
            format_class_file_with_metadata(&cf, Some(&meta), &Options::new().with_sysinfo(true))
                .unwrap();
        assert!(out.contains("Last modified "));
    }
    // Pre-epoch timestamp (Dec 1969)
    let pre_epoch = ClassMetadata::default()
        .with_last_modified(SystemTime::UNIX_EPOCH - Duration::from_hours(120));
    let pre_out =
        format_class_file_with_metadata(&cf, Some(&pre_epoch), &Options::new().with_sysinfo(true))
            .unwrap();
    assert!(pre_out.contains("Last modified Dec"));
}

#[test]
fn format_class_file_verbose_without_metadata_omits_orphaned_indent() {
    let min_bytes = include_bytes!("../../../classes/Minimum.class");
    let cf = ClassFile::from_slice(min_bytes).unwrap();

    // `metadata == None` in `-v` mode: no `Classfile ...` header, so `Compiled from` must not be indented.
    let verbose_no_meta = format_class_file(&cf, &Options::verbose()).unwrap();
    assert!(
        verbose_no_meta.starts_with("Compiled from \"Minimum.java\"\npublic class Minimum\n"),
        "unexpected verbose output without metadata:\n{verbose_no_meta}"
    );
    assert!(!verbose_no_meta.contains("  Compiled from \"Minimum.java\""));

    // `metadata == None` in `-sysinfo` mode: likewise unindented.
    let sysinfo_no_meta =
        format_class_file_with_metadata(&cf, None, &Options::new().with_sysinfo(true)).unwrap();
    assert!(
        sysinfo_no_meta.starts_with("Compiled from \"Minimum.java\"\npublic class Minimum {"),
        "unexpected sysinfo output without metadata:\n{sysinfo_no_meta}"
    );

    // `format_bytes` without `source`: no `Classfile` header, so `size`, `SHA-256`, and `Compiled from`
    // align consistently at column 0.
    let bytes_no_source = format_bytes(min_bytes, &Options::verbose()).unwrap();
    assert!(bytes_no_source.starts_with(&format!("size {} bytes\n", min_bytes.len())));
    assert!(bytes_no_source.contains("\nSHA-256 checksum "));
    assert!(bytes_no_source.contains("\nCompiled from \"Minimum.java\"\npublic class Minimum\n"));
}

#[test]
fn disassemble_bytes_fills_missing_size_and_sha256_on_partial_metadata() {
    use std::time::{Duration, UNIX_EPOCH};

    let min_bytes = include_bytes!("../../../classes/Minimum.class");
    let full = ClassMetadata::from_bytes(min_bytes);
    let expected_sha256 = full.sha256.as_deref().unwrap();

    // Partial metadata with only `source`: `size` and `sha256` are auto-filled while keeping `source`.
    let partial = ClassMetadata::default().with_source("X.class");
    let disassembler = Disassembler::new(Options::verbose());
    let out = disassembler
        .disassemble_bytes(min_bytes, Some(&partial))
        .unwrap();
    assert!(out.starts_with("Classfile X.class\n"), "out:\n{out}");
    assert!(
        out.contains(&format!("  size {} bytes\n", min_bytes.len())),
        "out:\n{out}"
    );
    assert!(
        out.contains(&format!("  SHA-256 checksum {expected_sha256}\n")),
        "out:\n{out}"
    );
    assert!(
        out.contains("  Compiled from \"Minimum.java\"\n"),
        "out:\n{out}"
    );

    // Partial metadata with `source`, `last_modified`, and custom `size` preserves all provided fields
    // and fills only the missing `sha256`.
    let mut with_size = ClassMetadata::default()
        .with_source("Custom.class")
        .with_last_modified(UNIX_EPOCH + Duration::from_hours(473_700));
    with_size.size = Some(999);
    let size_out = format_bytes_with_metadata(
        min_bytes,
        Some(&with_size),
        &Options::new().with_sysinfo(true),
    )
    .unwrap();
    assert!(size_out.starts_with("Classfile Custom.class\n"));
    assert!(size_out.contains("  Last modified Jan "));
    assert!(size_out.contains("; size 999 bytes\n"));
    assert!(size_out.contains(&format!("  SHA-256 checksum {expected_sha256}\n")));

    // Partial metadata with caller-provided `sha256` only preserves `sha256` and fills `size`.
    let with_sha = ClassMetadata {
        source: Some("Hashed.class".to_string()),
        last_modified: None,
        size: None,
        sha256: Some("deadbeef".to_string()),
    };
    let sha_out = format_bytes_with_metadata(
        min_bytes,
        Some(&with_sha),
        &Options::new().with_sysinfo(true),
    )
    .unwrap();
    assert!(sha_out.starts_with("Classfile Hashed.class\n"));
    assert!(sha_out.contains(&format!("  size {} bytes\n", min_bytes.len())));
    assert!(sha_out.contains("  SHA-256 checksum deadbeef\n"));
}
