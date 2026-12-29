//! Unit tests for `ristretto_jlink` library APIs (JPMS graph resolution, module sources,
//! classfile debug stripping & `VersionProps` patching, plugins, launchers, `release` metadata,
//! endianness, and compression).

use crate::*;
use ristretto_classfile::attributes::{
    Attribute, Instruction, LineNumber, LocalVariableTable, LocalVariableTypeTable,
    MethodParameter, MethodParameterAccessFlags, ModuleAccessFlags, ModuleAttribute, Provides,
    Requires, RequiresFlags,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_25, Method,
    MethodAccessFlags,
};
use ristretto_jimage::Image;
use ristretto_jmod::{
    CreateOptions, DO_NOT_RESOLVE_BY_DEFAULT, ModuleInfoPatch, ModuleResolution, WarnIfResolved,
    create_jmod, patch_module_info,
};
use std::fs::{self, File};
use std::io::Write;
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

struct ModuleSpec<'a> {
    name: &'a str,
    version: Option<&'a str>,
    requires: &'a [(&'a str, RequiresFlags)],
    uses: &'a [&'a str],
    provides: &'a [(&'a str, &'a [&'a str])],
    packages: &'a [&'a str],
    main_class: Option<&'a str>,
    target_platform: Option<&'a str>,
    resolution: Option<ModuleResolution>,
}

fn build_module_info(spec: &ModuleSpec<'_>) -> Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info")?;
    let attr_name = cp.add_utf8("Module")?;
    let mod_name_idx = cp.add_module(spec.name)?;
    let ver_idx = match spec.version {
        Some(v) => cp.add_utf8(v)?,
        None => 0,
    };

    let mut requires = Vec::new();
    for &(req_name, flags) in spec.requires {
        let req_idx = cp.add_module(req_name)?;
        requires.push(Requires {
            index: req_idx,
            flags,
            version_index: 0,
        });
    }

    let mut uses = Vec::new();
    for &svc in spec.uses {
        uses.push(cp.add_class(svc.replace('.', "/"))?);
    }

    let mut provides = Vec::new();
    for &(svc, impls) in spec.provides {
        let svc_idx = cp.add_class(svc.replace('.', "/"))?;
        let mut with_indexes = Vec::new();
        for &imp in impls {
            with_indexes.push(cp.add_class(imp.replace('.', "/"))?);
        }
        provides.push(Provides {
            index: svc_idx,
            with_index: with_indexes,
        });
    }

    let mut attributes = vec![Attribute::Module {
        name_index: attr_name,
        module: Box::new(ModuleAttribute {
            module_name_index: mod_name_idx,
            flags: ModuleAccessFlags::empty(),
            version_index: ver_idx,
            requires,
            exports: Vec::new(),
            opens: Vec::new(),
            uses,
            provides,
        }),
    }];

    if !spec.packages.is_empty() {
        let pkg_attr_name = cp.add_utf8("ModulePackages")?;
        let mut package_indexes = Vec::new();
        for &pkg in spec.packages {
            package_indexes.push(cp.add_package(pkg.replace('.', "/"))?);
        }
        attributes.push(Attribute::ModulePackages {
            name_index: pkg_attr_name,
            package_indexes,
        });
    }

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        super_class: 0,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        attributes,
        code_source_url: None,
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;

    let patch = ModuleInfoPatch {
        module_version: None,
        main_class: spec.main_class.map(str::to_string),
        packages: None,
        target_platform: spec.target_platform.map(str::to_string),
        resolution: spec.resolution,
        hashes: None,
    };
    if !patch.is_empty() {
        bytes = patch_module_info(&bytes, &patch)?;
    }

    Ok(bytes)
}

fn build_class_with_debug_info(internal_name: &str) -> Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;

    let method_name = cp.add_utf8("compute")?;
    let method_desc = cp.add_utf8("(I)I")?;
    let code_attr_name = cp.add_utf8("Code")?;
    let line_table_name = cp.add_utf8("LineNumberTable")?;
    let local_var_name = cp.add_utf8("LocalVariableTable")?;
    let local_type_name = cp.add_utf8("LocalVariableTypeTable")?;
    let mp_name = cp.add_utf8("MethodParameters")?;
    let var_name = cp.add_utf8("x")?;
    let int_desc = cp.add_utf8("I")?;
    let src_attr_name = cp.add_utf8("SourceFile")?;
    let src_file = cp.add_utf8("Demo.java")?;
    let sde_attr_name = cp.add_utf8("SourceDebugExtension")?;

    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: method_name,
        descriptor_index: method_desc,
        attributes: vec![
            Attribute::Code {
                name_index: code_attr_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Iload_0, Instruction::Ireturn],
                exception_table: Vec::new(),
                attributes: vec![
                    Attribute::LineNumberTable {
                        name_index: line_table_name,
                        line_numbers: vec![LineNumber {
                            start_pc: 0,
                            line_number: 42,
                        }],
                    },
                    Attribute::LocalVariableTable {
                        name_index: local_var_name,
                        variables: vec![LocalVariableTable {
                            start_pc: 0,
                            length: 2,
                            name_index: var_name,
                            descriptor_index: int_desc,
                            index: 0,
                        }],
                    },
                    Attribute::LocalVariableTypeTable {
                        name_index: local_type_name,
                        variable_types: vec![LocalVariableTypeTable {
                            start_pc: 0,
                            length: 2,
                            name_index: var_name,
                            signature_index: int_desc,
                            index: 0,
                        }],
                    },
                ],
            },
            Attribute::MethodParameters {
                name_index: mp_name,
                parameters: vec![MethodParameter {
                    name_index: var_name,
                    access_flags: MethodParameterAccessFlags::FINAL,
                }],
            },
        ],
    };

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: vec![method],
        attributes: vec![
            Attribute::SourceFile {
                name_index: src_attr_name,
                source_file_index: src_file,
            },
            Attribute::SourceDebugExtension {
                name_index: sde_attr_name,
                debug_extension: "SMAP\nDemo.java\nJava\n*E\n".to_string(),
            },
        ],
        code_source_url: None,
    };
    cf.verify()?;
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn build_synthetic_version_props() -> Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("java/lang/VersionProps")?;
    let super_class = cp.add_class("java/lang/Object")?;

    let str_desc = cp.add_utf8("Ljava/lang/String;")?;
    let ver_name_idx = cp.add_utf8("VENDOR_VERSION")?;
    let bug_name_idx = cp.add_utf8("VENDOR_URL_BUG")?;
    let vm_bug_name_idx = cp.add_utf8("VENDOR_URL_VM_BUG")?;

    let ver_field_ref = cp.add_field_ref(this_class, "VENDOR_VERSION", "Ljava/lang/String;")?;
    let bug_field_ref = cp.add_field_ref(this_class, "VENDOR_URL_BUG", "Ljava/lang/String;")?;
    let vm_bug_field_ref =
        cp.add_field_ref(this_class, "VENDOR_URL_VM_BUG", "Ljava/lang/String;")?;

    let orig_ver = cp.add_string("OrigVendor")?;
    let orig_bug = cp.add_string("https://orig.example/bug")?;

    let clinit_name = cp.add_utf8("<clinit>")?;
    let clinit_desc = cp.add_utf8("()V")?;
    let code_name = cp.add_utf8("Code")?;
    let lnt_name = cp.add_utf8("LineNumberTable")?;

    let orig_ver_u8 = u8::try_from(orig_ver).map_err(|_| Error::InvalidModule("cp".to_string()))?;
    let orig_bug_u8 = u8::try_from(orig_bug).map_err(|_| Error::InvalidModule("cp".to_string()))?;

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: vec![
            Field {
                access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC,
                name_index: ver_name_idx,
                descriptor_index: str_desc,
                field_type: FieldType::Object("java/lang/String".into()),
                attributes: Vec::new(),
            },
            Field {
                access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC,
                name_index: bug_name_idx,
                descriptor_index: str_desc,
                field_type: FieldType::Object("java/lang/String".into()),
                attributes: Vec::new(),
            },
            Field {
                access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC,
                name_index: vm_bug_name_idx,
                descriptor_index: str_desc,
                field_type: FieldType::Object("java/lang/String".into()),
                attributes: Vec::new(),
            },
        ],
        methods: vec![Method {
            access_flags: MethodAccessFlags::STATIC,
            name_index: clinit_name,
            descriptor_index: clinit_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 0,
                code: vec![
                    Instruction::Ldc(orig_ver_u8),
                    Instruction::Putstatic(ver_field_ref),
                    Instruction::Ldc(orig_bug_u8),
                    Instruction::Putstatic(bug_field_ref),
                    Instruction::Ldc(orig_bug_u8),
                    Instruction::Putstatic(vm_bug_field_ref),
                    Instruction::Return,
                ],
                exception_table: Vec::new(),
                attributes: vec![Attribute::LineNumberTable {
                    name_index: lnt_name,
                    line_numbers: vec![
                        LineNumber {
                            start_pc: 0,
                            line_number: 10,
                        },
                        LineNumber {
                            start_pc: 5,
                            line_number: 11,
                        },
                        LineNumber {
                            start_pc: 10,
                            line_number: 12,
                        },
                    ],
                }],
            }],
        }],
        attributes: Vec::new(),
        code_source_url: None,
    };
    cf.verify()?;
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn write_exploded_module(
    dir: &Path,
    spec: &ModuleSpec<'_>,
    extra_files: &[(&str, &[u8])],
) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join("module-info.class"), build_module_info(spec)?)?;
    for &(rel, bytes) in extra_files {
        let target = dir.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, bytes)?;
    }
    Ok(())
}

fn write_modular_jar(
    jar_path: &Path,
    spec: &ModuleSpec<'_>,
    extra_entries: &[(&str, &[u8])],
) -> Result<()> {
    let file = File::create(jar_path)?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    zip.start_file("module-info.class", opts)?;
    zip.write_all(&build_module_info(spec)?)?;
    for &(name, data) in extra_entries {
        zip.start_file(name, opts)?;
        zip.write_all(data)?;
    }
    zip.finish()?;
    Ok(())
}

fn write_jmod_module(
    jmod_path: &Path,
    spec: &ModuleSpec<'_>,
    stage_dir: &Path,
    with_sections: bool,
) -> Result<()> {
    let classes_dir = stage_dir.join("classes");
    fs::create_dir_all(&classes_dir)?;
    fs::write(
        classes_dir.join("module-info.class"),
        build_module_info(spec)?,
    )?;

    if spec.name == "java.base" {
        let vp_path = classes_dir.join("java/lang/VersionProps.class");
        if let Some(p) = vp_path.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&vp_path, build_synthetic_version_props()?)?;
    }

    for &pkg in spec.packages {
        let internal = format!("{}/Sample", pkg.replace('.', "/"));
        let cls_path = classes_dir.join(format!("{internal}.class"));
        if let Some(p) = cls_path.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&cls_path, build_class_with_debug_info(&internal)?)?;
    }

    let mut create_opts = CreateOptions {
        class_path: vec![classes_dir],
        ..CreateOptions::default()
    };

    if with_sections {
        let bin_dir = stage_dir.join("bin");
        let lib_dir = stage_dir.join("lib");
        let conf_dir = stage_dir.join("conf");
        let inc_dir = stage_dir.join("include");
        let man_dir = stage_dir.join("man/man1");
        let legal_dir = stage_dir.join("legal");
        for d in [
            &bin_dir, &lib_dir, &conf_dir, &inc_dir, &man_dir, &legal_dir,
        ] {
            fs::create_dir_all(d)?;
        }
        fs::write(bin_dir.join("java"), b"#!/bin/sh\necho java\n")?;
        fs::write(lib_dir.join("jvm.cfg"), b"-server KNOWN\n")?;
        fs::write(lib_dir.join("unused.bak"), b"backup")?;
        fs::write(conf_dir.join("net.properties"), b"http.keepAlive=true\n")?;
        fs::write(inc_dir.join("jni.h"), b"/* JNI header */\n")?;
        fs::write(man_dir.join("java.1"), b".TH JAVA 1\n")?;
        fs::write(legal_dir.join("LICENSE"), b"Apache-2.0\n")?;

        create_opts.cmds = vec![bin_dir];
        create_opts.libs = vec![lib_dir];
        create_opts.config = vec![conf_dir];
        create_opts.header_files = vec![inc_dir];
        create_opts.man_pages = vec![stage_dir.join("man")];
        create_opts.legal_notices = vec![legal_dir];
    }

    let _ = create_jmod(jmod_path, &create_opts)?;
    Ok(())
}

#[test]
fn test_strip_debug_attributes_shrinks_and_verifies() -> Result<()> {
    let original = build_class_with_debug_info("com/example/Debugged")?;
    let (stripped, changed) = strip_debug_attributes(&original)?;
    assert!(changed);
    assert!(stripped.len() < original.len());

    let parsed = ClassFile::from_slice(&stripped)?;
    parsed.verify()?;

    assert!(!parsed.attributes.iter().any(|a| matches!(
        a,
        Attribute::SourceFile { .. } | Attribute::SourceDebugExtension { .. }
    )));
    for method in &parsed.methods {
        assert!(
            !method
                .attributes
                .iter()
                .any(|a| matches!(a, Attribute::MethodParameters { .. }))
        );
        for attr in &method.attributes {
            if let Attribute::Code { attributes, .. } = attr {
                assert!(!attributes.iter().any(|a| matches!(
                    a,
                    Attribute::LineNumberTable { .. }
                        | Attribute::LocalVariableTable { .. }
                        | Attribute::LocalVariableTypeTable { .. }
                )));
            }
        }
    }

    // Running again is a no-op.
    let (second, changed2) = strip_debug_attributes(&stripped)?;
    assert!(!changed2);
    assert_eq!(second, stripped);
    Ok(())
}

#[test]
fn test_patch_version_props_and_verify() -> Result<()> {
    let orig = build_synthetic_version_props()?;
    let (patched, changed) = patch_version_props(
        &orig,
        Some("Ristretto-25"),
        Some("https://bugs.ristretto.dev"),
        Some("https://vm-bugs.ristretto.dev"),
    )?;
    assert!(changed);

    let cf = ClassFile::from_slice(&patched)?;
    cf.verify()?;

    // Verify new string constants exist in the constant pool.
    let mut found_ver = false;
    let mut found_bug = false;
    let mut found_vm_bug = false;
    for constant in &cf.constant_pool {
        if let ristretto_classfile::Constant::Utf8(s) = constant {
            let text = s.to_str_lossy();
            if text == "Ristretto-25" {
                found_ver = true;
            } else if text == "https://bugs.ristretto.dev" {
                found_bug = true;
            } else if text == "https://vm-bugs.ristretto.dev" {
                found_vm_bug = true;
            }
        }
    }
    assert!(found_ver && found_bug && found_vm_bug);
    Ok(())
}

#[test]
fn vendor_version_widening_preserves_the_other_property_and_source_lines() -> Result<()> {
    let bytes = build_synthetic_version_props()?;
    let mut template = ClassFile::from_slice(&bytes)?.into_owned();
    for index in 0..256 {
        template.constant_pool.add_utf8(format!("unused-{index}"))?;
    }
    let mut original = Vec::new();
    template.to_bytes(&mut original)?;
    let (patched, changed) =
        patch_version_props(&original, Some("Release A"), None, Some("VM issue tracker"))?;
    assert!(changed);
    let class = ClassFile::from_slice(&patched)?;
    class.verify()?;
    let [method] = class.methods.as_slice() else {
        panic!("expected only the class initializer");
    };
    let [
        Attribute::Code {
            code, attributes, ..
        },
    ] = method.attributes.as_slice()
    else {
        panic!("missing initializer code");
    };
    let [
        Instruction::Ldc_w(version),
        Instruction::Putstatic(_),
        Instruction::Ldc(bug),
        Instruction::Putstatic(_),
        Instruction::Ldc_w(vm_bug),
        Instruction::Putstatic(_),
        Instruction::Return,
    ] = code.as_slice()
    else {
        panic!("unexpected initializer instructions: {code:?}");
    };
    for (index, expected) in [
        (*version, "Release A"),
        (u16::from(*bug), "https://orig.example/bug"),
        (*vm_bug, "VM issue tracker"),
    ] {
        assert_eq!(
            class.constant_pool.try_get_string(index)?.to_str_lossy(),
            expected
        );
    }
    let [Attribute::LineNumberTable { line_numbers, .. }] = attributes.as_slice() else {
        panic!("missing source lines");
    };
    assert_eq!(
        line_numbers
            .iter()
            .map(|line| (line.start_pc, line.line_number))
            .collect::<Vec<_>>(),
        [(0, 10), (6, 11), (11, 12)]
    );
    Ok(())
}

#[test]
fn pool_edits_are_scoped_to_the_resource_kind_and_module() {
    let mut pool = ResourcePool::new(vec!["java.base".into(), "demo".into()]);
    assert!(pool.is_empty());
    assert_eq!(pool.resolved_modules(), &["java.base", "demo"]);
    assert!(pool.has_module("demo"));
    assert!(!pool.has_module("missing"));

    let notice = ResourcePoolEntry::new("demo", "LICENSE", ResourceKind::LegalNotice, vec![1]);
    let base = ResourcePoolEntry::new("java.base", "LICENSE", ResourceKind::LegalNotice, vec![2]);
    let config = ResourcePoolEntry::new("demo", "LICENSE", ResourceKind::Config, vec![3]);
    let class = ResourcePoolEntry::new(
        "demo",
        "/demo/LICENSE",
        ResourceKind::ClassOrResource,
        vec![4],
    );
    let top = ResourcePoolEntry::new("", "release", ResourceKind::Top, vec![5]);
    for (entry, pool_path, image_path) in [
        (&notice, "/demo/legal/LICENSE", "legal/demo/LICENSE"),
        (&base, "/java.base/legal/LICENSE", "legal/java.base/LICENSE"),
        (&config, "/demo/conf/LICENSE", "conf/LICENSE"),
        (&class, "/demo/LICENSE", "/demo/LICENSE"),
        (&top, "/release", "release"),
    ] {
        assert_eq!(entry.pool_path(), pool_path);
        assert_eq!(entry.image_relative_path(), image_path);
        assert!(pool.insert(entry.clone()).is_none());
    }
    let mut replacement = notice.clone();
    replacement.data = vec![6];
    assert_eq!(pool.insert(replacement.clone()), Some(notice.clone()));
    pool.get_mut(&config.key()).expect("config").data.push(7);
    pool.get_class_or_resource_mut("demo", "/demo/LICENSE")
        .expect("class resource")
        .data
        .push(8);
    assert!(
        pool.get_class_or_resource("java.base", "/demo/LICENSE")
            .is_none()
    );
    assert_eq!(
        pool.get_class_or_resource("demo", "/demo/LICENSE")
            .expect("class resource")
            .data,
        [4, 8]
    );
    assert_eq!(pool.get(&base.key()), Some(&base));
    assert_eq!(
        pool.get(&config.key()).expect("updated config").data,
        [3, 7]
    );
    assert_eq!(pool.remove(&notice.key()), Some(replacement));
    pool.retain(|entry| entry.module == "demo");
    assert_eq!(
        pool.entries()
            .map(ResourcePoolEntry::key)
            .collect::<Vec<_>>(),
        [config.key(), class.key()]
    );
}

#[test]
fn module_source_reports_the_same_descriptor_in_each_container() -> Result<()> {
    let tmp = create_tempdir()?;
    let root = tmp.path().join("space #1");
    fs::create_dir_all(&root)?;
    let spec = ModuleSpec {
        name: "demo",
        version: Some("2.1"),
        requires: &[],
        uses: &[],
        provides: &[],
        packages: &["demo.api"],
        main_class: None,
        target_platform: None,
        resolution: None,
    };
    let dir = root.join("exploded");
    let jar = root.join("demo.jar");
    let jmod = root.join("demo.jmod");
    write_exploded_module(&dir, &spec, &[])?;
    write_modular_jar(&jar, &spec, &[])?;
    write_jmod_module(&jmod, &spec, &tmp.path().join("stage"), false)?;
    for (path, kind, suffix) in [
        (&dir, ModuleSourceKind::Exploded, "/space%20%231/exploded/"),
        (&jar, ModuleSourceKind::ModularJar, "/space%20%231/demo.jar"),
        (&jmod, ModuleSourceKind::Jmod, "/space%20%231/demo.jmod"),
    ] {
        let source = ModuleSource::from_path(path)?;
        assert_eq!(source.name, spec.name);
        assert_eq!(source.description.version.as_deref(), spec.version);
        assert!(source.packages.contains("demo.api"));
        assert_eq!(source.kind, kind);
        assert!(!source.is_signed);
        let uri = source.location_uri();
        assert!(
            uri.starts_with("file:///") && uri.ends_with(suffix),
            "{uri}"
        );
    }
    let automatic = root.join("auto-lib-1.0.jar");
    ZipWriter::new(File::create(&automatic)?).finish()?;
    assert!(matches!(ModuleSource::from_path(&automatic),
        Err(Error::AutomaticModule { module, path }) if module == "auto.lib" && path == automatic));
    assert!(matches!(
        ModuleSource::from_path(tmp.path()),
        Err(Error::InvalidModule(_))
    ));
    assert!(matches!(
        ModuleSource::from_path(root.join("demo.zip")),
        Err(Error::InvalidModule(_))
    ));
    Ok(())
}

#[test]
#[expect(clippy::too_many_lines)]
fn test_jpms_resolution_transitive_services_limit_and_all_module_path() -> Result<()> {
    let tmp = create_tempdir()?;
    let mp = tmp.path().join("mods");
    fs::create_dir_all(&mp)?;

    write_exploded_module(
        &mp.join("java.base"),
        &ModuleSpec {
            name: "java.base",
            version: Some("25.0.3"),
            requires: &[],
            uses: &["com.svc.Greeter"],
            provides: &[],
            packages: &["java.lang"],
            main_class: None,
            target_platform: Some("linux-amd64"),
            resolution: None,
        },
        &[],
    )?;

    write_exploded_module(
        &mp.join("com.core"),
        &ModuleSpec {
            name: "com.core",
            version: Some("1.0"),
            requires: &[
                ("java.base", RequiresFlags::MANDATED),
                ("com.opt", RequiresFlags::STATIC_PHASE),
            ],
            uses: &[],
            provides: &[],
            packages: &["com.core"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;

    write_exploded_module(
        &mp.join("com.app"),
        &ModuleSpec {
            name: "com.app",
            version: Some("1.0"),
            requires: &[("com.core", RequiresFlags::empty())],
            uses: &[],
            provides: &[],
            packages: &["com.app"],
            main_class: Some("com.app.Main"),
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;

    write_exploded_module(
        &mp.join("com.provider"),
        &ModuleSpec {
            name: "com.provider",
            version: Some("1.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[("com.svc.Greeter", &["com.provider.HelloGreeter"])],
            packages: &["com.provider"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;

    write_exploded_module(
        &mp.join("com.hidden"),
        &ModuleSpec {
            name: "com.hidden",
            version: Some("1.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[("com.svc.Greeter", &["com.hidden.HiddenGreeter"])],
            packages: &["com.hidden"],
            main_class: None,
            target_platform: None,
            resolution: Some(ModuleResolution::from_bits(DO_NOT_RESOLVE_BY_DEFAULT)),
        },
        &[],
    )?;

    write_exploded_module(
        &mp.join("com.deprecated"),
        &ModuleSpec {
            name: "com.deprecated",
            version: Some("1.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[],
            packages: &["com.deprecated"],
            main_class: None,
            target_platform: None,
            resolution: Some(ModuleResolution::new(
                false,
                Some(WarnIfResolved::Deprecated),
            )),
        },
        &[],
    )?;

    let discovery = discover_modules(std::slice::from_ref(&mp))?;

    // 1. Transitive requires closure (requires static com.opt is NOT pulled in).
    let g1 = ModuleGraph::resolve(&discovery, &["com.app".to_string()], &[], false)?;
    assert_eq!(g1.modules, vec!["java.base", "com.core", "com.app"]);

    // 2. --bind-services pulls com.provider, NOT com.hidden (DO_NOT_RESOLVE_BY_DEFAULT).
    let g2 = ModuleGraph::resolve(&discovery, &["com.app".to_string()], &[], true)?;
    assert!(g2.contains("com.provider"));
    assert!(!g2.contains("com.hidden"));
    assert_eq!(g2.service_bindings.len(), 1);
    assert_eq!(
        g2.service_bindings
            .first()
            .map(|b| b.provider_module.as_str()),
        Some("com.provider")
    );

    // 3. --limit-modules java.base prevents binding com.provider even with --bind-services.
    let g3 = ModuleGraph::resolve(
        &discovery,
        &["com.app".to_string()],
        &["java.base".to_string()],
        true,
    )?;
    assert!(!g3.contains("com.provider"));

    // 4. ALL-MODULE-PATH pulls all observable modules.
    let g4 = ModuleGraph::resolve(&discovery, &[ALL_MODULE_PATH.to_string()], &[], false)?;
    assert_eq!(g4.modules.len(), 6);
    assert!(g4.warnings.iter().any(|w| w.contains("com.deprecated")));

    // 5. --suggest-providers suggests providers for com.svc.Greeter.
    let suggestions = suggest_providers(&discovery, &["com.svc.Greeter".to_string()], &[], &[]);
    assert_eq!(suggestions.len(), 2);
    for include_provider in [true, false] {
        let output = tmp.path().join(format!("image-{include_provider}"));
        let mut limits = vec!["com.app"];
        if include_provider {
            limits.push("com.provider");
        }
        let options = JlinkBuilder::new()
            .module_path(&mp)
            .add_module("com.app")
            .limit_modules(limits)
            .bind_services(true)
            .release_property("DISTRIBUTION", "Service runtime")
            .output(&output)
            .build()?;
        let report = ImageLinker::new(options).link()?;
        let image = Image::from_file(&output.join("lib/modules"))?;
        assert_eq!(
            image.module_names()?.contains("com.provider"),
            include_provider
        );
        assert_eq!(
            report
                .service_bindings
                .iter()
                .any(|b| b.provider_module == "com.provider"),
            include_provider
        );
        assert!(!image.module_names()?.contains("com.hidden"));
        let release = fs::read_to_string(output.join("release"))?;
        assert!(
            release
                .lines()
                .any(|line| line == "DISTRIBUTION=\"Service runtime\"")
        );
    }
    Ok(())
}

#[test]
fn test_split_package_cycle_and_missing_module_errors() -> Result<()> {
    let tmp = create_tempdir()?;

    // Split package
    let split_dir = tmp.path().join("split");
    write_exploded_module(
        &split_dir.join("mod.a"),
        &ModuleSpec {
            name: "mod.a",
            version: None,
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["shared.pkg"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;
    write_exploded_module(
        &split_dir.join("mod.b"),
        &ModuleSpec {
            name: "mod.b",
            version: None,
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["shared.pkg"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;
    let d_split = discover_modules(&[split_dir])?;
    let err = ModuleGraph::resolve(
        &d_split,
        &["mod.a".to_string(), "mod.b".to_string()],
        &[],
        false,
    );
    assert!(matches!(err, Err(Error::SplitPackage { package, .. }) if package == "shared.pkg"));

    // Cycle: cyc.a -> cyc.b -> cyc.a
    let cyc_dir = tmp.path().join("cyc");
    write_exploded_module(
        &cyc_dir.join("cyc.a"),
        &ModuleSpec {
            name: "cyc.a",
            version: None,
            requires: &[("cyc.b", RequiresFlags::empty())],
            uses: &[],
            provides: &[],
            packages: &["cyc.a"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;
    write_exploded_module(
        &cyc_dir.join("cyc.b"),
        &ModuleSpec {
            name: "cyc.b",
            version: None,
            requires: &[("cyc.a", RequiresFlags::empty())],
            uses: &[],
            provides: &[],
            packages: &["cyc.b"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;
    let d_cyc = discover_modules(&[cyc_dir])?;
    let err_cyc = ModuleGraph::resolve(&d_cyc, &["cyc.a".to_string()], &[], false);
    assert!(matches!(err_cyc, Err(Error::ModuleCycle(cycle)) if cycle.len() >= 3));

    // Missing module
    let err_miss = ModuleGraph::resolve(&d_cyc, &["does.not.exist".to_string()], &[], false);
    assert!(
        matches!(err_miss, Err(Error::ModuleNotFound { module, .. }) if module == "does.not.exist")
    );
    Ok(())
}

#[derive(Debug)]
struct MarkerPlugin;

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str for custom owned-name implementations"
)]
impl Plugin for MarkerPlugin {
    fn name(&self) -> &str {
        "marker"
    }
    fn description(&self) -> &str {
        "Adds a custom marker resource"
    }
    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        pool.insert(ResourcePoolEntry::new(
            "app.exploded",
            "/app.exploded/app/exp/marker.txt",
            ResourceKind::ClassOrResource,
            b"custom-plugin-ok".to_vec(),
        ));
        Ok(())
    }
}

#[test]
#[expect(clippy::too_many_lines)]
fn test_full_image_link_across_jmod_jar_and_exploded_sources() -> Result<()> {
    let tmp = create_tempdir()?;
    let mp = tmp.path().join("mp");
    fs::create_dir_all(&mp)?;

    // 1. java.base as a .jmod with full sections (bin, lib, conf, include, man, legal).
    write_jmod_module(
        &mp.join("java.base.jmod"),
        &ModuleSpec {
            name: "java.base",
            version: Some("25.0.3"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["java.lang"],
            main_class: None,
            target_platform: Some("linux-amd64"),
            resolution: None,
        },
        &tmp.path().join("stage_base"),
        true,
    )?;

    // 2. app.jar as a signed modular JAR (testing --ignore-signing-information!).
    let app_cls = build_class_with_debug_info("app/jar/Main")?;
    write_modular_jar(
        &mp.join("app.jar.jar"),
        &ModuleSpec {
            name: "app.jar",
            version: Some("2.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[],
            packages: &["app.jar"],
            main_class: Some("app.jar.Main"),
            target_platform: None,
            resolution: None,
        },
        &[
            ("app/jar/Main.class", &app_cls),
            ("app/jar/drop.jcov", b"coverage"),
            ("META-INF/TEST.SF", b"Signature-Version: 1.0\n"),
            ("META-INF/TEST.RSA", b"FAKE-SIG"),
        ],
    )?;

    // 3. app.exploded as an exploded module directory.
    let exp_cls = build_class_with_debug_info("app/exp/Helper")?;
    write_exploded_module(
        &mp.join("app.exploded"),
        &ModuleSpec {
            name: "app.exploded",
            version: Some("1.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[],
            packages: &["app.exp"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[("app/exp/Helper.class", &exp_cls)],
    )?;

    // Without --ignore-signing-information, linking signed modular JAR must fail.
    let fail_opts = JlinkBuilder::new()
        .module_path(&mp)
        .add_modules(["app.jar"])
        .output(tmp.path().join("img_signed_fail"))
        .build()?;
    assert!(matches!(
        ImageLinker::new(fail_opts).link(),
        Err(Error::SignedModularJar(_))
    ));

    let out_dir = tmp.path().join("custom_image");
    let save_opts_path = tmp.path().join("saved.opts");

    let options = JlinkBuilder::new()
        .module_path(&mp)
        .add_modules(["app.jar", "app.exploded"])
        .strip_debug(true)
        .compression(Compression::Zip(6))
        .endian(Endian::Big)
        .no_header_files(true)
        .no_man_pages(true)
        .strip_native_commands(true)
        .exclude_files(PatternList::parse("**.bak")?)
        .exclude_resources(PatternList::parse("**.jcov")?)
        .add_options("-Xmx64m -Dmode=fast")
        .vendor_version("RistrettoCustom 25")
        .vendor_bug_url("https://example.org/bugs")
        .vendor_vm_bug_url("https://example.org/vm-bugs")
        .ignore_signing_information(true)
        .launcher(LauncherSpec::parse("myapp=app.jar")?)
        .save_opts(&save_opts_path)
        .plugin(MarkerPlugin)
        .output(&out_dir)
        .build()?;

    let report = ImageLinker::new(options).link()?;
    assert_eq!(report.modules, vec!["java.base", "app.exploded", "app.jar"]);
    assert!(report.plugins_applied.iter().any(|p| p == "marker"));
    assert_eq!(report.launchers_created.len(), 1);

    // Check sections copied & filtered cleanly.
    assert!(out_dir.join("lib/modules").is_file());
    assert!(out_dir.join("lib/jvm.cfg").is_file());
    assert!(!out_dir.join("lib/unused.bak").exists());
    assert!(out_dir.join("lib/options").is_file());
    assert!(out_dir.join("conf/net.properties").is_file());
    assert!(out_dir.join("legal/java.base/LICENSE").is_file());
    assert!(!out_dir.join("include").exists());
    assert!(!out_dir.join("man").exists());
    // strip-native-commands removed JMOD bin/java, while --launcher created bin/myapp!
    assert!(!out_dir.join("bin/java").exists());
    let launcher_text = fs::read_to_string(out_dir.join("bin/myapp"))?;
    assert!(launcher_text.contains("JLINK_VM_OPTIONS=\"-Xmx64m -Dmode=fast\""));
    assert!(launcher_text.contains("-m app.jar/app.jar.Main"));

    // Verify release file metadata.
    let release = fs::read_to_string(out_dir.join("release"))?;
    assert!(release.contains("JAVA_VERSION=\"25.0.3\""));
    assert!(release.contains("OS_NAME=\"Linux\""));
    assert!(release.contains("OS_ARCH=\"x86_64\""));
    assert!(release.contains("MODULES=\"java.base app.exploded app.jar\""));
    assert!(release.contains("VENDOR_VERSION=\"RistrettoCustom 25\""));
    assert!(release.contains("VENDOR_URL_BUG=\"https://example.org/bugs\""));
    assert!(release.contains("VENDOR_URL_VM_BUG=\"https://example.org/vm-bugs\""));

    // Verify saved options file.
    let saved = fs::read_to_string(&save_opts_path)?;
    assert!(saved.contains("--strip-debug"));
    assert!(saved.contains("--compress=zip-6"));
    assert!(saved.contains("--launcher"));

    // Verify JImage endianness, custom plugin marker, signature stripping, resource exclusion,
    // debug stripping, and vm options embedding.
    let image = Image::from_file(&out_dir.join("lib/modules"))?;
    assert_eq!(image.endian(), Endian::Big);
    assert_eq!(
        image
            .get_resource("/app.exploded/app/exp/marker.txt")?
            .data(),
        b"custom-plugin-ok"
    );
    assert_eq!(
        image
            .get_resource("/java.base/jdk/internal/vm/options")?
            .data(),
        b"-Xmx64m -Dmode=fast"
    );
    assert!(image.get_resource("/app.jar/app/jar/drop.jcov").is_err());
    assert!(image.get_resource("/app.jar/META-INF/TEST.SF").is_err());
    assert!(image.get_resource("/app.jar/META-INF/TEST.RSA").is_err());

    // Stripped class in JImage passes verification and has no LineNumberTable.
    let main_res = image.get_resource("/app.jar/app/jar/Main.class")?;
    let main_cf = ClassFile::from_slice(main_res.data())?;
    main_cf.verify()?;
    assert!(
        !main_cf
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::SourceFile { .. }))
    );

    // Verify output-already-exists check.
    let dup_opts = JlinkBuilder::new()
        .module_path(&mp)
        .add_modules(["java.base"])
        .output(&out_dir)
        .build()?;
    assert!(matches!(
        ImageLinker::new(dup_opts).link(),
        Err(Error::OutputExists(_))
    ));
    #[cfg(feature = "cli")]
    {
        drop(image);
        let original = tmp.path().join("original image");
        fs::rename(&out_dir, &original)?;
        let mut stderr = Vec::new();
        assert_eq!(
            cli::run(
                &[format!("@{}", save_opts_path.display())],
                &mut Vec::new(),
                &mut stderr
            ),
            0,
            "{}",
            String::from_utf8_lossy(&stderr)
        );
        let replay = Image::from_file(&out_dir.join("lib/modules"))?;
        assert_eq!(replay.endian(), Endian::Big);
        assert!(replay.get_resource("/app.jar/app/jar/drop.jcov").is_err());
        assert!(replay.get_resource("/app.jar/META-INF/TEST.SF").is_err());
        assert!(!out_dir.join("lib/unused.bak").exists());
        assert_eq!(
            fs::read(out_dir.join("bin/myapp"))?,
            fs::read(original.join("bin/myapp"))?
        );
        assert_eq!(
            fs::read(out_dir.join("release"))?,
            fs::read(original.join("release"))?
        );
    }
    Ok(())
}

#[test]
fn test_disable_plugin_and_compression_specs() -> Result<()> {
    assert_eq!(
        CompressionSpec::parse("zip-0")?.compression,
        Compression::None
    );
    assert_eq!(
        CompressionSpec::parse("zip-6")?.compression,
        Compression::Zip(6)
    );
    assert_eq!(
        CompressionSpec::parse("zip-9")?.compression,
        Compression::Zip(9)
    );
    assert_eq!(CompressionSpec::parse("0")?.compression, Compression::None);
    assert_eq!(
        CompressionSpec::parse("1")?.compression,
        Compression::Zip(1)
    );
    assert_eq!(
        CompressionSpec::parse("2")?.compression,
        Compression::Zip(6)
    );
    assert!(CompressionSpec::parse("2")?.legacy);
    let filtered = CompressionSpec::parse("zip-6:filter=**.class")?;
    assert!(filtered.filter.is_some());
    assert!(CompressionSpec::parse("zip-10").is_err());
    assert!(CompressionSpec::parse("3").is_err());

    let tmp = create_tempdir()?;
    let mp = tmp.path().join("mp");
    write_exploded_module(
        &mp.join("java.base"),
        &ModuleSpec {
            name: "java.base",
            version: Some("25.0.0"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["java.lang"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[(
            "java/lang/Sample.class",
            &build_class_with_debug_info("java/lang/Sample")?,
        )],
    )?;

    // Request strip-debug AND disable strip-debug -> SourceFile must remain!
    let out = tmp.path().join("disabled_img");
    let opts = JlinkBuilder::new()
        .module_path(&mp)
        .add_module("java.base")
        .strip_debug(true)
        .disable_plugin("strip-debug")
        .output(&out)
        .build()?;
    let report = ImageLinker::new(opts).link()?;
    assert!(!report.plugins_applied.iter().any(|p| p == "strip-debug"));

    let image = Image::from_file(&out.join("lib/modules"))?;
    let res = image.get_resource("/java.base/java/lang/Sample.class")?;
    let cf = ClassFile::from_slice(res.data())?;
    assert!(
        cf.attributes
            .iter()
            .any(|a| matches!(a, Attribute::SourceFile { .. }))
    );
    Ok(())
}

#[test]
#[expect(clippy::too_many_lines)]
fn test_duplicate_shadowing_automatic_jar_launcher_errors_and_mr_jar() -> Result<()> {
    let tmp = create_tempdir()?;

    // 1. Duplicate module in SAME directory -> Error::DuplicateModule
    let dup_dir = tmp.path().join("dup");
    fs::create_dir_all(&dup_dir)?;
    let dup_spec = ModuleSpec {
        name: "dup.mod",
        version: Some("1.0"),
        requires: &[],
        uses: &[],
        provides: &[],
        packages: &["dup.mod"],
        main_class: None,
        target_platform: None,
        resolution: None,
    };
    write_modular_jar(&dup_dir.join("dup-a.jar"), &dup_spec, &[])?;
    write_modular_jar(&dup_dir.join("dup-b.jar"), &dup_spec, &[])?;
    assert!(matches!(
        discover_modules(&[dup_dir]),
        Err(Error::DuplicateModule { module, .. }) if module == "dup.mod"
    ));

    // 2. Shadowing across TWO module-path directories (earlier wins)
    let mp1 = tmp.path().join("mp1");
    let mp2 = tmp.path().join("mp2");
    write_exploded_module(
        &mp1.join("shadow.mod"),
        &ModuleSpec {
            name: "shadow.mod",
            version: Some("1.0"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["shadow.pkg"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[("shadow/pkg/ver.txt", b"first")],
    )?;
    write_exploded_module(
        &mp2.join("shadow.mod"),
        &ModuleSpec {
            name: "shadow.mod",
            version: Some("2.0"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["shadow.pkg"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[("shadow/pkg/ver.txt", b"second")],
    )?;
    let d_shadow = discover_modules(&[mp1, mp2])?;
    assert_eq!(
        d_shadow
            .modules
            .get("shadow.mod")
            .and_then(|src| src.description.version.as_deref()),
        Some("1.0")
    );

    // 3. Automatic (non-modular) JAR rejected when requested as root
    let auto_dir = tmp.path().join("auto");
    fs::create_dir_all(&auto_dir)?;
    {
        let file = File::create(auto_dir.join("legacy-lib-1.2.jar"))?;
        let mut zip = ZipWriter::new(file);
        zip.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())?;
        zip.write_all(b"Manifest-Version: 1.0\r\nAutomatic-Module-Name: com.legacy\r\n")?;
        zip.finish()?;
    }
    let d_auto = discover_modules(&[auto_dir])?;
    assert!(matches!(
        ModuleGraph::resolve(&d_auto, &["com.legacy".to_string()], &[], false),
        Err(Error::AutomaticModule { module, .. }) if module == "com.legacy"
    ));

    // 4. Multi-release modular JAR overrides base resource with highest release <= 25
    let mr_dir = tmp.path().join("mr");
    fs::create_dir_all(&mr_dir)?;
    let mr_spec = ModuleSpec {
        name: "mr.mod",
        version: Some("1.0"),
        requires: &[],
        uses: &[],
        provides: &[],
        packages: &["mr.pkg"],
        main_class: None,
        target_platform: None,
        resolution: None,
    };
    write_modular_jar(
        &mr_dir.join("mr.mod.jar"),
        &mr_spec,
        &[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n",
            ),
            ("mr/pkg/info.txt", b"base"),
            ("META-INF/versions/21/mr/pkg/info.txt", b"java21"),
            ("META-INF/versions/99/mr/pkg/info.txt", b"future99"),
        ],
    )?;

    // Launcher error: missing main-class
    let bad_launcher_opts = JlinkBuilder::new()
        .module_path(&mr_dir)
        .add_module("mr.mod")
        .launcher(LauncherSpec::parse("runmr=mr.mod")?)
        .output(tmp.path().join("mr_fail_mc"))
        .build()?;
    assert!(matches!(
        ImageLinker::new(bad_launcher_opts).link(),
        Err(Error::MissingMainClass { module }) if module == "mr.mod"
    ));

    // Launcher error: module not in resolved graph
    let bad_mod_opts = JlinkBuilder::new()
        .module_path(&mr_dir)
        .add_module("mr.mod")
        .launcher(LauncherSpec::parse("runother=other.mod/other.Main")?)
        .output(tmp.path().join("mr_fail_mod"))
        .build()?;
    assert!(matches!(
        ImageLinker::new(bad_mod_opts).link(),
        Err(Error::LauncherModuleNotResolved { .. })
    ));

    // Successful MR-JAR link selects version 21 over base, ignoring version 99
    let mr_out = tmp.path().join("mr_out");
    let mr_opts = JlinkBuilder::new()
        .module_path(&mr_dir)
        .add_module("mr.mod")
        .output(&mr_out)
        .build()?;
    let _ = ImageLinker::new(mr_opts).link()?;
    let img = Image::from_file(&mr_out.join("lib/modules"))?;
    assert_eq!(
        img.get_resource("/mr.mod/mr/pkg/info.txt")?.data(),
        b"java21"
    );
    Ok(())
}

#[test]
fn test_error_display_and_options_validation_and_debug() -> Result<()> {
    let not_found = Error::ModuleNotFound {
        module: "com.missing".to_string(),
        required_by: None,
    };
    assert_eq!(not_found.to_string(), "Module com.missing not found");

    let not_found_req = Error::ModuleNotFound {
        module: "com.missing".to_string(),
        required_by: Some("com.app".to_string()),
    };
    assert_eq!(
        not_found_req.to_string(),
        "Module com.missing not found, required by com.app"
    );

    // LauncherSpec validation & FromStr
    assert!(LauncherSpec::new("app", "", None).is_err());
    assert!(LauncherSpec::new("app", "demo.mod", Some(String::new())).is_err());
    assert!(LauncherSpec::parse("no-equals-sign").is_err());
    for bad_name in ["", ".", "..", "a/b", r"a\b", "a\0b"] {
        assert!(LauncherSpec::new(bad_name, "demo.mod", None).is_err());
    }
    let parsed: LauncherSpec = "run=demo.mod/demo.Main".parse()?;
    assert_eq!(parsed.name, "run");
    assert_eq!(parsed.module, "demo.mod");
    assert_eq!(parsed.main_class.as_deref(), Some("demo.Main"));

    // CompressionSpec::default & invalid filter syntax
    let def = CompressionSpec::default();
    assert_eq!(def.compression, Compression::None);
    assert_eq!(def.raw, "zip-0");
    assert!(!def.legacy);
    assert!(CompressionSpec::parse("zip-6:invalid=foo").is_err());

    // parse_endian
    assert_eq!(parse_endian("little")?, Endian::Little);
    assert_eq!(parse_endian("big")?, Endian::Big);
    assert!(parse_endian("middle").is_err());

    // JlinkBuilder::build errors, compression(None), dedup_legal_notices, Debug impls
    assert!(matches!(
        JlinkBuilder::new().build(),
        Err(Error::MissingOutput)
    ));
    assert!(matches!(
        JlinkBuilder::new()
            .compression(Compression::Zip(10))
            .output("out")
            .build(),
        Err(Error::InvalidOption(_))
    ));

    let builder = JlinkBuilder::new()
        .compression(Compression::None)
        .dedup_legal_notices(true, false)
        .output("out");
    let builder_dbg = format!("{builder:?}");
    assert!(builder_dbg.contains("JlinkBuilder"));

    let options = builder.build()?;
    let options_dbg = format!("{options:?}");
    assert!(options_dbg.contains("JlinkOptions"));

    let linker = ImageLinker::new(options);
    let linker_dbg = format!("{linker:?}");
    assert!(linker_dbg.contains("ImageLinker"));
    Ok(())
}

#[test]
fn test_discover_direct_sources_and_jmod_dir_entries() -> Result<()> {
    let tmp = create_tempdir()?;

    // Direct exploded module dir, direct .jmod file, direct modular .jar file, ignored non-module file, and nonexistent path.
    let exp_dir = tmp.path().join("direct.exploded");
    write_exploded_module(
        &exp_dir,
        &ModuleSpec {
            name: "direct.exploded",
            version: Some("1.0"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["direct.exp"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;

    let direct_jar = tmp.path().join("direct.jar");
    write_modular_jar(
        &direct_jar,
        &ModuleSpec {
            name: "direct.jar",
            version: Some("1.0"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["direct.jar"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;

    // Build a synthetic JMOD containing an explicit directory entry to exercise `entry.is_dir`.
    let direct_jmod = tmp.path().join("direct.jmod");
    {
        let mut zip_buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut zip_buf);
            let opts = SimpleFileOptions::default();
            zip.add_directory("classes/direct/jmod/", opts)?;
            zip.start_file("classes/module-info.class", opts)?;
            zip.write_all(&build_module_info(&ModuleSpec {
                name: "direct.jmod",
                version: Some("1.0"),
                requires: &[],
                uses: &[],
                provides: &[],
                packages: &["direct.jmod"],
                main_class: None,
                target_platform: None,
                resolution: None,
            })?)?;
            zip.finish()?;
        }
        let mut raw_jmod = b"JM\x01\x00".to_vec();
        raw_jmod.extend_from_slice(&zip_buf.into_inner());
        fs::write(&direct_jmod, raw_jmod)?;
    }

    // Container directory with ignored regular file & non-module subdir.
    let misc_dir = tmp.path().join("misc");
    fs::create_dir_all(misc_dir.join("not_a_module"))?;
    let ignored_file = misc_dir.join("README.txt");
    fs::write(&ignored_file, b"hello")?;

    let missing_path = tmp.path().join("does_not_exist");
    let discovery = discover_modules(&[
        missing_path,
        exp_dir,
        direct_jmod.clone(),
        direct_jar,
        ignored_file,
        misc_dir,
    ])?;
    assert!(discovery.modules.contains_key("direct.exploded"));
    assert!(discovery.modules.contains_key("direct.jmod"));
    assert!(discovery.modules.contains_key("direct.jar"));

    // Link direct.jmod so read_jmod_entries exercises `entry.is_dir`.
    let jmod_out = tmp.path().join("jmod_dir_out");
    let opts = JlinkBuilder::new()
        .module_path(&direct_jmod)
        .add_module("direct.jmod")
        .output(&jmod_out)
        .build()?;
    let _ = ImageLinker::new(opts).link()?;
    assert!(jmod_out.join("lib/modules").is_file());
    Ok(())
}

#[test]
fn test_mr_jar_version_order_and_invalid_auto_jar_errors() -> Result<()> {
    let tmp = create_tempdir()?;

    // Multi-release modular JAR with higher version entry appearing BEFORE lower version entry.
    let mr_jar = tmp.path().join("mr-order.jar");
    write_modular_jar(
        &mr_jar,
        &ModuleSpec {
            name: "mr.order",
            version: Some("1.0"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["mr.order"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n",
            ),
            ("META-INF/versions/21/mr/order/data.txt", b"v21"),
            ("META-INF/versions/17/mr/order/data.txt", b"v17"),
        ],
    )?;
    let mr_out = tmp.path().join("mr_order_out");
    let opts = JlinkBuilder::new()
        .module_path(&mr_jar)
        .add_module("mr.order")
        .output(&mr_out)
        .build()?;
    let _ = ImageLinker::new(opts).link()?;
    let img = Image::from_file(&mr_out.join("lib/modules"))?;
    assert_eq!(
        img.get_resource("/mr.order/mr/order/data.txt")?.data(),
        b"v21"
    );

    // Non-modular JAR with invalid UTF-8 MANIFEST.MF -> InvalidModule.
    let bad_mf_jar = tmp.path().join("bad-mf.jar");
    {
        let mut zip = ZipWriter::new(File::create(&bad_mf_jar)?);
        zip.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())?;
        zip.write_all(&[0xFF, 0xFE, 0x00])?;
        zip.finish()?;
    }
    assert!(matches!(
        ModuleSource::from_path(&bad_mf_jar),
        Err(Error::InvalidModule(_))
    ));

    // Non-modular JAR with invalid Automatic-Module-Name -> InvalidModule.
    let bad_auto_jar = tmp.path().join("bad-auto.jar");
    {
        let mut zip = ZipWriter::new(File::create(&bad_auto_jar)?);
        zip.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())?;
        zip.write_all(b"Manifest-Version: 1.0\r\nAutomatic-Module-Name: 123.invalid\r\n")?;
        zip.finish()?;
    }
    assert!(matches!(
        ModuleSource::from_path(&bad_auto_jar),
        Err(Error::InvalidModule(_))
    ));
    Ok(())
}

fn build_service_warning_discovery(mp: &Path) -> Result<ModuleDiscovery> {
    fs::create_dir_all(mp)?;
    write_exploded_module(
        &mp.join("java.base"),
        &ModuleSpec {
            name: "java.base",
            version: Some("25.0.0"),
            requires: &[],
            uses: &["com.svc.Alpha"],
            provides: &[],
            packages: &["java.lang"],
            main_class: None,
            target_platform: Some("linux-amd64"),
            resolution: None,
        },
        &[],
    )?;
    write_exploded_module(
        &mp.join("com.multi"),
        &ModuleSpec {
            name: "com.multi",
            version: Some("1.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[
                ("com.svc.Beta", &["com.multi.BetaImpl"]),
                ("com.svc.Alpha", &["com.multi.AlphaImpl"]),
            ],
            packages: &["com.multi"],
            main_class: None,
            target_platform: None,
            resolution: Some(ModuleResolution::new(
                false,
                Some(WarnIfResolved::DeprecatedForRemoval),
            )),
        },
        &[],
    )?;
    write_exploded_module(
        &mp.join("com.incubator"),
        &ModuleSpec {
            name: "com.incubator",
            version: Some("1.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[],
            packages: &["com.incubator"],
            main_class: None,
            target_platform: None,
            resolution: Some(ModuleResolution::new(
                false,
                Some(WarnIfResolved::Incubating),
            )),
        },
        &[],
    )?;
    {
        let mut zip = ZipWriter::new(File::create(mp.join("auto-helper-1.0.jar"))?);
        zip.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())?;
        zip.write_all(b"Manifest-Version: 1.0\r\n")?;
        zip.finish()?;
    }
    discover_modules(&[mp.to_path_buf()])
}

#[test]
fn test_resolver_edge_cases_and_warnings() -> Result<()> {
    let empty_disc = ModuleDiscovery::default();
    assert!(matches!(
        ModuleGraph::resolve(&empty_disc, &[], &[], false),
        Err(Error::NoRootModules)
    ));
    assert!(matches!(
        ModuleGraph::resolve(&empty_disc, &[ALL_MODULE_PATH.to_string()], &[], false),
        Err(Error::NoRootModules)
    ));

    let tmp = create_tempdir()?;
    let disc = build_service_warning_discovery(&tmp.path().join("mods"))?;

    // Duplicate explicit root, ALL-MODULE-PATH + explicit root, provider already resolved,
    // unused provided service (Beta), DeprecatedForRemoval + Incubating warnings.
    let g1 = ModuleGraph::resolve(
        &disc,
        &[
            ALL_MODULE_PATH.to_string(),
            "com.multi".to_string(),
            "com.multi".to_string(),
        ],
        &[],
        true,
    )?;
    assert!(g1.warnings.iter().any(|w| w.contains("slated for removal")));
    assert!(g1.warnings.iter().any(|w| w.contains("incubator module")));
    assert_eq!(g1.service_bindings.len(), 1);

    // limit_modules referencing missing module and automatic module (hits ensure_module_exists errors).
    assert!(matches!(
        ModuleGraph::resolve(
            &disc,
            &["java.base".to_string()],
            &["no.such.mod".to_string()],
            false
        ),
        Err(Error::ModuleNotFound { module, .. }) if module == "no.such.mod"
    ));
    assert!(matches!(
        ModuleGraph::resolve(
            &disc,
            &["java.base".to_string()],
            &["auto.helper".to_string()],
            false
        ),
        Err(Error::AutomaticModule { module, .. }) if module == "auto.helper"
    ));
    Ok(())
}

#[test]
fn test_resolver_self_cycle_and_suggest_providers() -> Result<()> {
    let tmp = create_tempdir()?;
    let disc = build_service_warning_discovery(&tmp.path().join("mods"))?;

    // suggest_providers: empty services, valid root_modules, invalid limit/root fallback, and multi-service sort tiebreaker.
    let s1 = suggest_providers(&disc, &[], &["java.base".to_string()], &[]);
    assert_eq!(s1.len(), 1);
    let s2 = suggest_providers(
        &disc,
        &["com.svc.Beta".to_string(), "com.svc.Alpha".to_string()],
        &["missing.root".to_string()],
        &["missing.limit".to_string()],
    );
    assert_eq!(s2.len(), 2);
    assert_eq!(
        s2.first().map(|s| s.service.as_str()),
        Some("com.svc.Alpha")
    );
    assert_eq!(s2.get(1).map(|s| s.service.as_str()), Some("com.svc.Beta"));

    // Self-cycle: mod.self requires mod.self.
    let self_dir = tmp.path().join("self_cyc");
    write_exploded_module(
        &self_dir.join("mod.self"),
        &ModuleSpec {
            name: "mod.self",
            version: None,
            requires: &[("mod.self", RequiresFlags::empty())],
            uses: &[],
            provides: &[],
            packages: &["mod.self"],
            main_class: None,
            target_platform: None,
            resolution: None,
        },
        &[],
    )?;
    let d_self = discover_modules(&[self_dir])?;
    assert!(matches!(
        ModuleGraph::resolve(&d_self, &["mod.self".to_string()], &[], false),
        Err(Error::ModuleCycle(cyc)) if cyc == vec!["mod.self", "mod.self"]
    ));
    Ok(())
}

#[derive(Debug)]
struct TopFilePlugin;

#[expect(
    clippy::unnecessary_literal_bound,
    reason = "Plugin trait returns &str for custom owned-name implementations"
)]
impl Plugin for TopFilePlugin {
    fn name(&self) -> &str {
        "top-file"
    }
    fn description(&self) -> &str {
        "Writes a top-level file into the image root"
    }
    fn transform(&self, pool: &mut ResourcePool) -> Result<()> {
        pool.insert(ResourcePoolEntry::new(
            "",
            "CUSTOM_TOP.txt",
            ResourceKind::Top,
            b"top-level-ok".to_vec(),
        ));
        Ok(())
    }
}

#[test]
fn test_linker_disabled_vendor_custom_plugins_dedup_and_top_entry() -> Result<()> {
    let tmp = create_tempdir()?;
    let mp = tmp.path().join("mp");
    fs::create_dir_all(&mp)?;

    write_jmod_module(
        &mp.join("java.base.jmod"),
        &ModuleSpec {
            name: "java.base",
            version: Some("25.0.0"),
            requires: &[],
            uses: &[],
            provides: &[],
            packages: &["java.lang"],
            main_class: None,
            target_platform: Some("linux-amd64"),
            resolution: None,
        },
        &tmp.path().join("stage_base"),
        true,
    )?;
    write_jmod_module(
        &mp.join("java.extra.jmod"),
        &ModuleSpec {
            name: "java.extra",
            version: Some("25.0.0"),
            requires: &[("java.base", RequiresFlags::MANDATED)],
            uses: &[],
            provides: &[],
            packages: &["java.extra"],
            main_class: None,
            target_platform: Some("linux-amd64"),
            resolution: None,
        },
        &tmp.path().join("stage_extra"),
        true,
    )?;

    let out_dir = tmp.path().join("out");
    let opts = JlinkBuilder::new()
        .module_path(&mp)
        .add_modules(["java.base", "java.extra"])
        .vendor_version("DisabledVer")
        .vendor_bug_url("https://disabled.bug")
        .vendor_vm_bug_url("https://disabled.vm.bug")
        .disable_plugin("vendor-version")
        .disable_plugin("vendor-bug-url")
        .disable_plugin("vendor-vm-bug-url")
        .disable_plugin("marker")
        .dedup_legal_notices(true, true)
        .plugin(MarkerPlugin)
        .plugin(TopFilePlugin)
        .output(&out_dir)
        .build()?;

    let report = ImageLinker::new(opts).link()?;
    assert!(
        report
            .plugins_applied
            .iter()
            .any(|p| p == "dedup-legal-notices")
    );
    assert!(report.plugins_applied.iter().any(|p| p == "top-file"));
    assert!(!report.plugins_applied.iter().any(|p| p == "marker"));
    assert!(!report.plugins_applied.iter().any(|p| p == "vendor-version"));
    assert_eq!(
        fs::read_to_string(out_dir.join("CUSTOM_TOP.txt"))?,
        "top-level-ok"
    );

    // Identical legal/LICENSE deduplicated to one copy.
    assert!(out_dir.join("legal/java.base/LICENSE").is_file());
    assert!(!out_dir.join("legal/java.extra/LICENSE").exists());
    Ok(())
}
