//! Pure-Rust in-memory library tests for `ristretto_jdeprscan`.
//!
//! Runs cleanly both with `--all-features` and `--no-default-features`, including on
//! `wasm32-wasip3`.

use ristretto_classfile::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, Attribute, Record,
};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, Constant, ConstantPool, Field, FieldAccessFlags,
    FieldType, JAVA_21, Method, MethodAccessFlags,
};
use ristretto_jdeprscan::{
    DeprecatedCatalog, DeprecatedEntry, DeprecatedKind, ScanOptions, TypeKind, UsageKind,
    format_list, format_report, format_usage, list_deprecated, scan_bytes, scan_class_file,
    scan_classes, scan_classes_with_catalog,
};

fn build_class_bytes(class_file: &ClassFile<'_>) -> ristretto_classfile::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    class_file.to_bytes(&mut bytes)?;
    Ok(bytes)
}

/// Build a synthetic class exercising superclass, interface, constant pool class/method/iface/field
/// refs, field types, method param/return types, overrides, annotations, generic signatures,
/// `MethodType`, `Record` components, and `PermittedSubclasses`.
#[expect(
    clippy::too_many_lines,
    reason = "constructs a complete synthetic class file exercising every deprecation path"
)]
fn build_comprehensive_fixture() -> ristretto_classfile::Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_cls = cp.add_class("com/example/Synthetic")?;
    let super_cls = cp.add_class("java/util/Observable")?;
    let iface_cls = cp.add_class("java/util/Observer")?;

    // Array CONSTANT_Class referencing deprecated type
    let _arr_cls = cp.add_class("[Ljava/util/Observable;")?;
    // Direct MethodRef: java/lang/Integer.<init>(I)V
    let int_cls = cp.add_class("java/lang/Integer")?;
    let _int_ctor = cp.add_method_ref(int_cls, "<init>", "(I)V")?;
    // Direct MethodRef: java/lang/System.getSecurityManager()Ljava/lang/SecurityManager;
    let sys_cls = cp.add_class("java/lang/System")?;
    let _sm_call = cp.add_method_ref(
        sys_cls,
        "getSecurityManager",
        "()Ljava/lang/SecurityManager;",
    )?;
    // InterfaceMethodRef: javax/net/ssl/SSLSession.getPeerCertificateChain()
    let ssl_cls = cp.add_class("javax/net/ssl/SSLSession")?;
    let _ssl_call = cp.add_interface_method_ref(
        ssl_cls,
        "getPeerCertificateChain",
        "()[Ljavax/security/cert/X509Certificate;",
    )?;
    // FieldRef: javax/management/openmbean/OpenType.ALLOWED_CLASSNAMES
    let ot_cls = cp.add_class("javax/management/openmbean/OpenType")?;
    let _field_ref = cp.add_field_ref(ot_cls, "ALLOWED_CLASSNAMES", "[Ljava/lang/String;")?;
    // MethodType referencing deprecated class for extended mode
    let method_type_desc =
        cp.add_utf8("(Ljava/io/LineNumberInputStream;)Ljava/io/StringBufferInputStream;")?;
    let _mt = cp.add(Constant::MethodType(method_type_desc))?;

    // Field of deprecated type
    let f_name = cp.add_utf8("oldStream")?;
    let f_desc = cp.add_utf8("Ljava/io/LineNumberInputStream;")?;
    // Generic signature field (erased to List, generic arg is SecurityManager)
    let gf_name = cp.add_utf8("genericList")?;
    let gf_desc = cp.add_utf8("Ljava/util/List;")?;
    let sig_attr_name = cp.add_utf8("Signature")?;
    let gf_sig = cp.add_utf8("Ljava/util/List<Ljava/lang/SecurityManager;>;")?;

    // Method with deprecated param & return
    let m_name = cp.add_utf8("transform")?;
    let m_desc =
        cp.add_utf8("(Ljava/io/LineNumberInputStream;)Ljava/io/StringBufferInputStream;")?;
    // Override of java/lang/Object::finalize()V (forRemoval=true)
    let fin_name = cp.add_utf8("finalize")?;
    let fin_desc = cp.add_utf8("()V")?;

    // Annotation on class (extended mode): @javax.jws.soap.SOAPMessageHandlers (deprecated in 8)
    let rva_name = cp.add_utf8("RuntimeVisibleAnnotations")?;
    let anno_desc = cp.add_utf8("Ljavax/jws/soap/SOAPMessageHandlers;")?;

    // Record attribute (extended mode)
    let rec_attr_name = cp.add_utf8("Record")?;
    let rec_comp_name = cp.add_utf8("comp")?;
    let rec_comp_desc = cp.add_utf8("Ljava/util/Observable;")?;

    // PermittedSubclasses attribute (extended mode)
    let ps_attr_name = cp.add_utf8("PermittedSubclasses")?;
    let ps_cls = cp.add_class("java/applet/Applet")?;

    let cf = ClassFile {
        version: JAVA_21,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class: this_cls,
        super_class: super_cls,
        interfaces: vec![iface_cls],
        fields: vec![
            Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: f_name,
                descriptor_index: f_desc,
                field_type: FieldType::Object("java/io/LineNumberInputStream".into()),
                attributes: Vec::new(),
            },
            Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: gf_name,
                descriptor_index: gf_desc,
                field_type: FieldType::Object("java/util/List".into()),
                attributes: vec![Attribute::Signature {
                    name_index: sig_attr_name,
                    signature_index: gf_sig,
                }],
            },
        ],
        methods: vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: Vec::new(),
            },
            Method {
                access_flags: MethodAccessFlags::PROTECTED,
                name_index: fin_name,
                descriptor_index: fin_desc,
                attributes: Vec::new(),
            },
        ],
        attributes: vec![
            Attribute::RuntimeVisibleAnnotations {
                name_index: rva_name,
                annotations: vec![Annotation {
                    type_index: anno_desc,
                    elements: Vec::new(),
                }],
            },
            Attribute::Record {
                name_index: rec_attr_name,
                records: vec![Record {
                    name_index: rec_comp_name,
                    descriptor_index: rec_comp_desc,
                    attributes: Vec::new(),
                }],
            },
            Attribute::PermittedSubclasses {
                name_index: ps_attr_name,
                class_indexes: vec![ps_cls],
            },
        ],
        code_source_url: None,
    };

    build_class_bytes(&cf)
}

#[test]
fn test_scan_bytes_standard_and_for_removal() {
    let bytes = build_comprehensive_fixture().unwrap();

    let opts25 = ScanOptions::default().with_release(25);
    let report = scan_bytes(&bytes, &opts25).unwrap();
    assert!(!report.is_empty());

    let lines: Vec<String> = report.usages().map(format_usage).collect();
    assert!(lines.contains(
        &"class com/example/Synthetic extends deprecated class java/util/Observable ".to_string()
    ));
    assert!(
        lines.contains(
            &"class com/example/Synthetic implements deprecated interface java/util/Observer "
                .to_string()
        )
    );
    assert!(
        lines.contains(
            &"class com/example/Synthetic uses deprecated method java/lang/Integer::<init>(I)V "
                .to_string()
        )
    );
    assert!(lines.contains(
        &"class com/example/Synthetic uses deprecated method java/lang/System::getSecurityManager()Ljava/lang/SecurityManager; (forRemoval=true)".to_string()
    ));
    assert!(lines.contains(
        &"class com/example/Synthetic uses deprecated method javax/net/ssl/SSLSession::getPeerCertificateChain()[Ljavax/security/cert/X509Certificate; (forRemoval=true)".to_string()
    ));
    assert!(lines.contains(
        &"class com/example/Synthetic uses deprecated field javax/management/openmbean/OpenType::ALLOWED_CLASSNAMES ".to_string()
    ));
    assert!(lines.contains(
        &"class com/example/Synthetic has field named oldStream of deprecated type java/io/LineNumberInputStream ".to_string()
    ));
    assert!(lines.contains(
        &"class com/example/Synthetic has method named transform having deprecated parameter type java/io/LineNumberInputStream ".to_string()
    ));
    assert!(lines.contains(
        &"class com/example/Synthetic has method named transform having deprecated return type java/io/StringBufferInputStream ".to_string()
    ));
    assert!(lines.contains(
        &"class com/example/Synthetic overrides deprecated method java/lang/Object::finalize()V (forRemoval=true)".to_string()
    ));

    // `--for-removal` on release 25 filters strictly to forRemoval=true entries
    let opts_rem = ScanOptions::default()
        .with_release(25)
        .with_for_removal(true);
    let rem_report = scan_bytes(&bytes, &opts_rem).unwrap();
    assert!(rem_report.usages().all(|u| u.target.for_removal));
    assert!(
        rem_report
            .usages()
            .any(|u| { u.usage_kind == UsageKind::OverridesMethod && u.target.name == "finalize" })
    );
    assert!(
        !rem_report
            .usages()
            .any(|u| u.target.owner == "java/util/Observable")
    );

    // Release 21 has Integer(int) as forRemoval=true; release 11 has it as forRemoval=false
    let r21 = scan_bytes(
        &bytes,
        &ScanOptions::default()
            .with_release(21)
            .with_for_removal(true),
    )
    .unwrap();
    assert!(
        r21.usages()
            .any(|u| u.target.owner == "java/lang/Integer" && u.target.name == "<init>")
    );

    let r11 = scan_bytes(
        &bytes,
        &ScanOptions::default()
            .with_release(11)
            .with_for_removal(true),
    )
    .unwrap();
    assert!(
        !r11.usages()
            .any(|u| u.target.owner == "java/lang/Integer" && u.target.name == "<init>")
    );

    // Release 8 rejects --for-removal
    assert!(
        scan_bytes(
            &bytes,
            &ScanOptions::default()
                .with_release(8)
                .with_for_removal(true)
        )
        .is_err()
    );
}

#[test]
fn test_extended_references_mode() {
    let bytes = build_comprehensive_fixture().unwrap();

    let opts = ScanOptions::default()
        .with_release(25)
        .with_extended_references(true);
    let report = scan_bytes(&bytes, &opts).unwrap();
    assert!(report.usages().any(|u| {
        u.usage_kind == UsageKind::GenericSignature && u.target.owner == "java/lang/SecurityManager"
    }));
    assert!(report.usages().any(|u| {
        u.usage_kind == UsageKind::MethodType && u.target.owner == "java/io/LineNumberInputStream"
    }));
    assert!(report.usages().any(|u| {
        matches!(&u.usage_kind, UsageKind::RecordComponent { component_name } if component_name == "comp")
            && u.target.owner == "java/util/Observable"
    }));
    assert!(report.usages().any(|u| {
        u.usage_kind == UsageKind::PermittedSubclass && u.target.owner == "java/applet/Applet"
    }));

    // Release 8 with extended references catches @SOAPMessageHandlers annotation
    let opts8 = ScanOptions::default()
        .with_release(8)
        .with_extended_references(true);
    let report8 = scan_bytes(&bytes, &opts8).unwrap();
    assert!(report8.usages().any(|u| {
        u.usage_kind == UsageKind::Annotation
            && u.target.owner == "javax/jws/soap/SOAPMessageHandlers"
    }));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "builds both a custom annotated library class and a consumer subclass to test end-to-end catalog scanning"
)]
fn test_custom_deprecated_annotation_catalog_and_cross_class_scan() {
    let lib_bytes = {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("com/acme/LegacyApi").unwrap();
        let super_cls = cp.add_class("java/lang/Object").unwrap();
        let rva_name = cp.add_utf8("RuntimeVisibleAnnotations").unwrap();
        let dep_type = cp.add_utf8("Ljava/lang/Deprecated;").unwrap();
        let since_key = cp.add_utf8("since").unwrap();
        let since_val = cp.add_utf8("2.0").unwrap();
        let rem_key = cp.add_utf8("forRemoval").unwrap();
        let true_val = cp.add_integer(1).unwrap();
        let false_val = cp.add_integer(0).unwrap();

        let fld_name = cp.add_utf8("OLD_FLAG").unwrap();
        let fld_desc = cp.add_utf8("I").unwrap();
        let mth_name = cp.add_utf8("oldOp").unwrap();
        let mth_desc = cp.add_utf8("()V").unwrap();

        let dep_for_removal = Annotation {
            type_index: dep_type,
            elements: vec![
                AnnotationValuePair {
                    name_index: since_key,
                    value: AnnotationElement::String {
                        const_value_index: since_val,
                    },
                },
                AnnotationValuePair {
                    name_index: rem_key,
                    value: AnnotationElement::Boolean {
                        const_value_index: true_val,
                    },
                },
            ],
        };
        let dep_normal = Annotation {
            type_index: dep_type,
            elements: vec![AnnotationValuePair {
                name_index: rem_key,
                value: AnnotationElement::Boolean {
                    const_value_index: false_val,
                },
            }],
        };

        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: fld_name,
                descriptor_index: fld_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![Attribute::RuntimeVisibleAnnotations {
                    name_index: rva_name,
                    annotations: vec![dep_normal],
                }],
            }],
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: mth_name,
                descriptor_index: mth_desc,
                attributes: vec![Attribute::RuntimeVisibleAnnotations {
                    name_index: rva_name,
                    annotations: vec![dep_for_removal.clone()],
                }],
            }],
            attributes: vec![Attribute::RuntimeVisibleAnnotations {
                name_index: rva_name,
                annotations: vec![dep_for_removal],
            }],
            code_source_url: None,
        };
        build_class_bytes(&cf).unwrap()
    };

    let custom_catalog = DeprecatedCatalog::from_classes(&[lib_bytes.as_slice()]).unwrap();
    assert_eq!(custom_catalog.len(), 3);
    let cls_entry = custom_catalog
        .find_type("com/acme/LegacyApi", true)
        .unwrap();
    assert_eq!(cls_entry.kind, DeprecatedKind::Class);
    assert_eq!(cls_entry.since, "2.0");
    assert!(cls_entry.for_removal);
    assert!(
        custom_catalog
            .find_field("com/acme/LegacyApi", "OLD_FLAG", false)
            .is_some()
    );
    assert!(
        custom_catalog
            .find_field("com/acme/LegacyApi", "OLD_FLAG", true)
            .is_none()
    );
    assert!(
        custom_catalog
            .find_method("com/acme/LegacyApi", "oldOp", "()V", true)
            .is_some()
    );

    let consumer_bytes = {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("com/acme/Consumer").unwrap();
        let super_cls = cp.add_class("com/acme/LegacyApi").unwrap();
        let _fref = cp.add_field_ref(this_cls, "OLD_FLAG", "I").unwrap();
        let m_name = cp.add_utf8("oldOp").unwrap();
        let m_desc = cp.add_utf8("()V").unwrap();
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: Vec::new(),
            }],
            attributes: Vec::new(),
            code_source_url: None,
        };
        build_class_bytes(&cf).unwrap()
    };

    let report = scan_classes_with_catalog(
        &[lib_bytes.as_slice(), consumer_bytes.as_slice()],
        &custom_catalog,
        &ScanOptions::default(),
    )
    .unwrap();
    let text = format_report(&report, false);
    assert!(text.contains(
        "class com/acme/Consumer extends deprecated class com/acme/LegacyApi (forRemoval=true)"
    ));
    assert!(
        text.contains(
            "class com/acme/Consumer uses deprecated field com/acme/LegacyApi::OLD_FLAG "
        )
    );
    assert!(text.contains(
        "class com/acme/Consumer overrides deprecated method com/acme/LegacyApi::oldOp()V (forRemoval=true)"
    ));

    let verbose = format_report(&report, true);
    assert!(verbose.contains("Processing class com/acme/LegacyApi...\n"));
    assert!(verbose.contains("Processing class com/acme/Consumer...\n"));
}

#[test]
fn test_enum_interface_annotation_and_module_info_handling() {
    let mod_bytes = {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("module-info").unwrap();
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class: this_cls,
            super_class: 0,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        build_class_bytes(&cf).unwrap()
    };
    let cf = ClassFile::from_slice(&mod_bytes).unwrap();
    let mod_report = scan_class_file(&cf, &ScanOptions::default()).unwrap();
    assert!(mod_report.is_empty());

    let enum_bytes = {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("com/example/MyEnum").unwrap();
        let super_cls = cp.add_class("java/lang/Enum").unwrap();
        let date_cls = cp.add_class("java/util/Date").unwrap();
        let _mref = cp.add_method_ref(date_cls, "getYear", "()I").unwrap();
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::FINAL
                | ClassAccessFlags::SUPER
                | ClassAccessFlags::ENUM,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        build_class_bytes(&cf).unwrap()
    };
    let report = scan_classes(&[enum_bytes.as_slice()], &ScanOptions::default()).unwrap();
    assert_eq!(report.total_usages(), 1);
    let usage = report.usages().next().unwrap();
    assert_eq!(usage.source_kind, TypeKind::Enum);
    assert_eq!(
        format_usage(usage),
        "enum com/example/MyEnum uses deprecated method java/util/Date::getYear()I "
    );
}

#[test]
fn test_list_deprecated_and_format_list() {
    let entries_25 = list_deprecated(25, false).unwrap();
    assert_eq!(entries_25.len(), 720);
    let refs: Vec<&DeprecatedEntry> = entries_25.iter().collect();
    let formatted = format_list(&refs);
    assert!(
        formatted
            .contains("@Deprecated(since=\"25\", forRemoval=true) class java.net.URLPermission\n")
    );
    assert!(
        formatted.contains(
            "@Deprecated(since=\"9\", forRemoval=true) void java.lang.Object.finalize()\n"
        )
    );

    let rem_25 = list_deprecated(25, true).unwrap();
    assert_eq!(rem_25.len(), 132);
    assert!(rem_25.iter().all(|e| e.for_removal));

    assert!(list_deprecated(8, true).is_err());
    assert!(list_deprecated(7, false).is_err());
    assert!(list_deprecated(26, false).is_err());
}
