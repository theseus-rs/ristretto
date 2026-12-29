//! Unit and library-level integration tests for `ristretto_jdeps`.
//!
//! Runs under both `--all-features` and `--no-default-features` (including WebAssembly).

#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use standard assert! macros inside Result-returning test functions"
)]

use ristretto_classfile::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, Attribute, BootstrapMethod,
    ExceptionTableEntry, Exports, ExportsFlags, InnerClass, LocalVariableTable,
    LocalVariableTypeTable, ModuleAccessFlags, ModuleAttribute, NestedClassAccessFlags,
    ParameterAnnotation, Record, Requires, RequiresFlags, StackFrame, TargetPath, TargetType,
    TypeAnnotation, VerificationType,
};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, Constant, ConstantPool, Field, FieldAccessFlags,
    FieldType, JAVA_25, Method, MethodAccessFlags, ReferenceKind,
};
use ristretto_jdeps::{
    AnalysisMode, AnalysisOptions, Analyzer, ArchiveInput, FilterScope, ModuleDescriptor,
    ModuleExport, ModuleIndex, ModuleRequires, TargetKind, Verbosity, analyze_and_format_classes,
    analyze_bytes, analyze_class_file, analyze_classes, analyze_classes_with_index, extract_bytes,
    extract_class, format_dot_archive, format_dot_summary, format_report,
};
use std::collections::{BTreeMap, BTreeSet};

#[expect(
    clippy::too_many_lines,
    reason = "constructs one comprehensive synthetic ClassFile exercising every JVMS reference source"
)]
fn build_synthetic_feature_class() -> ristretto_classfile::Result<ClassFile<'static>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("com/demo/FullFeatures")?;
    let super_class = cp.add_class("java/util/AbstractList")?;
    let iface_serializable = cp.add_class("java/io/Serializable")?;

    // Class generic signature
    let sig_attr_name = cp.add_utf8("Signature")?;
    let class_sig =
        cp.add_utf8("<T:Ljava/lang/Number;>Ljava/util/AbstractList<TT;>;Ljava/io/Serializable;")?;

    // Constant pool entries: array Class, FieldRef, MethodRef, InterfaceMethodRef, MethodType,
    // MethodHandle, Dynamic, InvokeDynamic + BootstrapMethods
    let _arr_class = cp.add_class("[Ljava/time/Instant;")?;
    let _prim_arr_class = cp.add_class("[[I")?;
    let system_class = cp.add_class("java/lang/System")?;
    let _field_ref = cp.add_field_ref(system_class, "out", "Ljava/io/PrintStream;")?;
    let math_class = cp.add_class("java/lang/Math")?;
    let _method_ref = cp.add_method_ref(math_class, "max", "(II)I")?;
    let comparable_class = cp.add_class("java/lang/Comparable")?;
    let _iface_method_ref =
        cp.add_interface_method_ref(comparable_class, "compareTo", "(Ljava/lang/Object;)I")?;
    let metafactory_class = cp.add_class("java/lang/invoke/LambdaMetafactory")?;
    let bsm_target = cp.add_method_ref(
        metafactory_class,
        "metafactory",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
    )?;
    let bsm_mh = cp.add_method_handle(ReferenceKind::InvokeStatic, bsm_target)?;
    let bsm_arg_mt = cp.add_method_type("(Ljava/math/BigDecimal;)Ljava/util/UUID;")?;
    let _indy = cp.add_invoke_dynamic(0, "apply", "()Ljava/util/function/Function;")?;
    let _dyn = cp.add_dynamic(0, "constVal", "Ljava/nio/charset/Charset;")?;

    // Field: public List<URI>
    let pub_field_name = cp.add_utf8("uris")?;
    let pub_field_desc = cp.add_utf8("Ljava/util/List;")?;
    let pub_field_sig = cp.add_utf8("Ljava/util/List<Ljava/net/URI;>;")?;

    // Field: private Pattern (should be skipped in -apionly)
    let priv_field_name = cp.add_utf8("secretPattern")?;
    let priv_field_desc = cp.add_utf8("Ljava/util/regex/Pattern;")?;

    // Annotations
    let visible_anno_attr = cp.add_utf8("RuntimeVisibleAnnotations")?;
    let invisible_anno_attr = cp.add_utf8("RuntimeInvisibleAnnotations")?;
    let param_anno_attr = cp.add_utf8("RuntimeVisibleParameterAnnotations")?;
    let type_anno_attr = cp.add_utf8("RuntimeVisibleTypeAnnotations")?;
    let anno_default_name = cp.add_utf8("AnnotationDefault")?;

    let anno_deprecated = cp.add_utf8("Ljava/lang/Deprecated;")?;
    let anno_retention = cp.add_utf8("Ljava/lang/annotation/Retention;")?;
    let anno_elem_value = cp.add_utf8("value")?;
    let enum_type = cp.add_utf8("Ljava/lang/annotation/RetentionPolicy;")?;
    let enum_const = cp.add_utf8("RUNTIME")?;
    let class_lit_desc = cp.add_utf8("Ljava/time/Duration;")?;
    let type_anno_desc = cp.add_utf8("Ljava/lang/SafeVarargs;")?;
    let param_anno_desc = cp.add_utf8("Ljava/lang/FunctionalInterface;")?;
    let default_enum_type = cp.add_utf8("Ljava/time/DayOfWeek;")?;
    let default_enum_name = cp.add_utf8("FRIDAY")?;

    // Method: public Optional<Path> compute(String) throws IOException
    let pub_method_name = cp.add_utf8("compute")?;
    let pub_method_desc = cp.add_utf8("(Ljava/lang/String;)Ljava/util/Optional;")?;
    let pub_method_sig =
        cp.add_utf8("(Ljava/lang/String;)Ljava/util/Optional<Ljava/nio/file/Path;>;")?;
    let exc_attr_name = cp.add_utf8("Exceptions")?;
    let io_exc_class = cp.add_class("java/io/IOException")?;
    let code_attr_name = cp.add_utf8("Code")?;
    let catch_exc_class = cp.add_class("java/sql/SQLException")?;
    let local_var_table_attr = cp.add_utf8("LocalVariableTable")?;
    let local_var_symbol = cp.add_utf8("localDate")?;
    let lv_desc = cp.add_utf8("Ljava/time/LocalDate;")?;
    let local_var_type_attr = cp.add_utf8("LocalVariableTypeTable")?;
    let lvtt_sig = cp.add_utf8("Ljava/util/Set<Ljava/time/ZoneId;>;")?;
    let smt_name = cp.add_utf8("StackMapTable")?;
    let smt_class = cp.add_class("java/util/logging/Logger")?;

    // Private method (must be excluded by -apionly)
    let priv_method_name = cp.add_utf8("hidden")?;
    let priv_method_desc = cp.add_utf8("(Ljava/util/BitSet;)V")?;

    // Class attributes: BootstrapMethods, Record, PermittedSubclasses, NestHost, NestMembers,
    // EnclosingMethod, InnerClasses
    let bsm_attr_name = cp.add_utf8("BootstrapMethods")?;
    let record_attr_name = cp.add_utf8("Record")?;
    let rec_comp_name = cp.add_utf8("label")?;
    let rec_comp_desc = cp.add_utf8("Ljava/util/Locale;")?;
    let rec_comp_sig =
        cp.add_utf8("Ljava/util/concurrent/atomic/AtomicReference<Ljava/util/Currency;>;")?;
    let permitted_attr_name = cp.add_utf8("PermittedSubclasses")?;
    let permitted_child = cp.add_class("com/demo/SubFeature")?;
    let nest_host_attr_name = cp.add_utf8("NestHost")?;
    let nest_host_cls = cp.add_class("com/demo/OuterHost")?;
    let nest_members_attr_name = cp.add_utf8("NestMembers")?;
    let nest_member_cls = cp.add_class("com/demo/FullFeatures$Nested")?;
    let enclosing_attr_name = cp.add_utf8("EnclosingMethod")?;
    let enclosing_cls = cp.add_class("com/demo/EnclosingOwner")?;
    let enclosing_nat = cp.add_name_and_type("enclose", "(Ljava/util/Random;)V")?;
    let inner_classes_attr_name = cp.add_utf8("InnerClasses")?;
    let inner_cls = cp.add_class("java/util/Map$Entry")?;
    let outer_cls = cp.add_class("java/util/Map")?;
    let inner_simple = cp.add_utf8("Entry")?;

    Ok(ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: vec![iface_serializable],
        fields: vec![
            Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: pub_field_name,
                descriptor_index: pub_field_desc,
                field_type: FieldType::Object("java/util/List".into()),
                attributes: vec![Attribute::Signature {
                    name_index: sig_attr_name,
                    signature_index: pub_field_sig,
                }],
            },
            Field {
                access_flags: FieldAccessFlags::PRIVATE,
                name_index: priv_field_name,
                descriptor_index: priv_field_desc,
                field_type: FieldType::Object("java/util/regex/Pattern".into()),
                attributes: Vec::new(),
            },
        ],
        methods: vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: pub_method_name,
                descriptor_index: pub_method_desc,
                attributes: vec![
                    Attribute::Signature {
                        name_index: sig_attr_name,
                        signature_index: pub_method_sig,
                    },
                    Attribute::Exceptions {
                        name_index: exc_attr_name,
                        exception_indexes: vec![io_exc_class],
                    },
                    Attribute::RuntimeVisibleParameterAnnotations {
                        name_index: param_anno_attr,
                        parameter_annotations: vec![ParameterAnnotation {
                            annotations: vec![Annotation {
                                type_index: param_anno_desc,
                                elements: Vec::new(),
                            }],
                        }],
                    },
                    Attribute::AnnotationDefault {
                        name_index: anno_default_name,
                        element: AnnotationElement::Array {
                            values: vec![
                                AnnotationElement::Enum {
                                    type_name_index: default_enum_type,
                                    const_name_index: default_enum_name,
                                },
                                AnnotationElement::Class {
                                    class_info_index: class_lit_desc,
                                },
                            ],
                        },
                    },
                    Attribute::Code {
                        name_index: code_attr_name,
                        max_stack: 1,
                        max_locals: 2,
                        code: Vec::new(),
                        exception_table: vec![
                            ExceptionTableEntry {
                                range_pc: 0..2,
                                handler_pc: 2,
                                catch_type: catch_exc_class,
                            },
                            ExceptionTableEntry {
                                range_pc: 0..2,
                                handler_pc: 4,
                                catch_type: 0,
                            },
                        ],
                        attributes: vec![
                            Attribute::LocalVariableTable {
                                name_index: local_var_table_attr,
                                variables: vec![LocalVariableTable {
                                    start_pc: 0,
                                    length: 2,
                                    name_index: local_var_symbol,
                                    descriptor_index: lv_desc,
                                    index: 1,
                                }],
                            },
                            Attribute::LocalVariableTypeTable {
                                name_index: local_var_type_attr,
                                variable_types: vec![LocalVariableTypeTable {
                                    start_pc: 0,
                                    length: 2,
                                    name_index: local_var_symbol,
                                    signature_index: lvtt_sig,
                                    index: 1,
                                }],
                            },
                            Attribute::StackMapTable {
                                name_index: smt_name,
                                frames: vec![StackFrame::SameLocals1StackItemFrame {
                                    frame_type: 64,
                                    stack: [VerificationType::Object {
                                        cpool_index: smt_class,
                                    }],
                                }],
                            },
                        ],
                    },
                ],
            },
            Method {
                access_flags: MethodAccessFlags::PRIVATE,
                name_index: priv_method_name,
                descriptor_index: priv_method_desc,
                attributes: Vec::new(),
            },
        ],
        attributes: vec![
            Attribute::Signature {
                name_index: sig_attr_name,
                signature_index: class_sig,
            },
            Attribute::RuntimeVisibleAnnotations {
                name_index: visible_anno_attr,
                annotations: vec![Annotation {
                    type_index: anno_retention,
                    elements: vec![AnnotationValuePair {
                        name_index: anno_elem_value,
                        value: AnnotationElement::Enum {
                            type_name_index: enum_type,
                            const_name_index: enum_const,
                        },
                    }],
                }],
            },
            Attribute::RuntimeInvisibleAnnotations {
                name_index: invisible_anno_attr,
                annotations: vec![Annotation {
                    type_index: anno_deprecated,
                    elements: Vec::new(),
                }],
            },
            Attribute::RuntimeVisibleTypeAnnotations {
                name_index: type_anno_attr,
                type_annotations: vec![TypeAnnotation {
                    target_type: TargetType::Empty { target_type: 0x13 },
                    type_path: vec![TargetPath {
                        type_path_kind: 0,
                        type_argument_index: 0,
                    }],
                    type_index: type_anno_desc,
                    elements: Vec::new(),
                }],
            },
            Attribute::BootstrapMethods {
                name_index: bsm_attr_name,
                methods: vec![BootstrapMethod {
                    bootstrap_method_ref: bsm_mh,
                    arguments: vec![bsm_arg_mt],
                }],
            },
            Attribute::Record {
                name_index: record_attr_name,
                records: vec![Record {
                    name_index: rec_comp_name,
                    descriptor_index: rec_comp_desc,
                    attributes: vec![Attribute::Signature {
                        name_index: sig_attr_name,
                        signature_index: rec_comp_sig,
                    }],
                }],
            },
            Attribute::PermittedSubclasses {
                name_index: permitted_attr_name,
                class_indexes: vec![permitted_child],
            },
            Attribute::NestHost {
                name_index: nest_host_attr_name,
                host_class_index: nest_host_cls,
            },
            Attribute::NestMembers {
                name_index: nest_members_attr_name,
                class_indexes: vec![nest_member_cls],
            },
            Attribute::EnclosingMethod {
                name_index: enclosing_attr_name,
                class_index: enclosing_cls,
                method_index: enclosing_nat,
            },
            Attribute::InnerClasses {
                name_index: inner_classes_attr_name,
                classes: vec![InnerClass {
                    class_info_index: inner_cls,
                    outer_class_info_index: outer_cls,
                    name_index: inner_simple,
                    access_flags: NestedClassAccessFlags::PUBLIC | NestedClassAccessFlags::STATIC,
                }],
            },
        ],
        code_source_url: None,
    })
}

#[test]
fn extracts_all_jvms_bytecode_reference_sources_and_apionly_subset()
-> Result<(), Box<dyn std::error::Error>> {
    let cf = build_synthetic_feature_class()?;
    let extracted = extract_class(&cf)?;

    assert_eq!(extracted.class_name, "com.demo.FullFeatures");
    assert_eq!(extracted.package_name, "com.demo");
    assert!(extracted.is_public_api);
    assert!(!extracted.dependencies.contains("com.demo.FullFeatures"));

    // Verify EVERY single reference source was extracted in full mode:
    for expected in [
        "java.util.AbstractList",               // superclass
        "java.io.Serializable",                 // interface
        "java.lang.Number",                     // class generic signature
        "java.time.Instant",                    // array CONSTANT_Class
        "java.lang.System",                     // FieldRef owner
        "java.io.PrintStream",                  // FieldRef descriptor
        "java.lang.Math",                       // MethodRef owner
        "java.lang.Comparable",                 // InterfaceMethodRef owner
        "java.lang.invoke.LambdaMetafactory",   // BootstrapMethod MethodHandle
        "java.math.BigDecimal",                 // BootstrapMethod MethodType arg
        "java.util.UUID",                       // BootstrapMethod MethodType return
        "java.util.function.Function",          // InvokeDynamic descriptor
        "java.nio.charset.Charset",             // Dynamic descriptor
        "java.util.List",                       // public field descriptor
        "java.net.URI",                         // public field Signature
        "java.util.regex.Pattern",              // private field descriptor
        "java.util.Optional",                   // public method descriptor
        "java.nio.file.Path",                   // public method Signature
        "java.io.IOException",                  // Exceptions attribute
        "java.sql.SQLException",                // Code exception_table catch_type
        "java.time.LocalDate",                  // LocalVariableTable
        "java.time.ZoneId",                     // LocalVariableTypeTable
        "java.util.logging.Logger",             // StackMapTable Object frame
        "java.util.BitSet",                     // private method descriptor
        "java.lang.annotation.Retention",       // RuntimeVisibleAnnotations
        "java.lang.annotation.RetentionPolicy", // annotation enum value
        "java.lang.Deprecated",                 // RuntimeInvisibleAnnotations
        "java.lang.SafeVarargs",                // RuntimeVisibleTypeAnnotations
        "java.lang.FunctionalInterface",        // RuntimeVisibleParameterAnnotations
        "java.time.DayOfWeek",                  // AnnotationDefault enum value
        "java.time.Duration",                   // AnnotationDefault class literal
        "java.util.Locale",                     // Record component descriptor
        "java.util.Currency",                   // Record component Signature
        "com.demo.SubFeature",                  // PermittedSubclasses
        "com.demo.OuterHost",                   // NestHost
        "com.demo.FullFeatures$Nested",         // NestMembers
        "com.demo.EnclosingOwner",              // EnclosingMethod class
        "java.util.Random",                     // EnclosingMethod descriptor
        "java.util.Map",                        // InnerClasses outer
        "java.util.Map$Entry",                  // InnerClasses inner
    ] {
        assert!(
            extracted.dependencies.contains(expected),
            "missing expected full dependency: {expected}"
        );
    }

    // Verify `-apionly` keeps API references and excludes method bodies & private members:
    for expected_api in [
        "java.util.AbstractList",
        "java.io.Serializable",
        "java.lang.Number",
        "java.util.List",
        "java.net.URI",
        "java.util.Optional",
        "java.nio.file.Path",
        "java.io.IOException",
        "java.lang.annotation.Retention",
        "java.lang.annotation.RetentionPolicy",
        "java.lang.Deprecated",
        "java.lang.SafeVarargs",
        "java.lang.FunctionalInterface",
        "java.time.DayOfWeek",
        "java.time.Duration",
        "java.util.Locale",
        "java.util.Currency",
        "com.demo.SubFeature",
    ] {
        assert!(
            extracted.api_dependencies.contains(expected_api),
            "missing expected -apionly dependency: {expected_api}"
        );
    }

    for excluded_from_api in [
        "java.util.regex.Pattern",            // private field
        "java.util.BitSet",                   // private method
        "java.sql.SQLException",              // method body catch handler
        "java.time.LocalDate",                // method body LocalVariableTable
        "java.time.ZoneId",                   // method body LocalVariableTypeTable
        "java.util.logging.Logger",           // method body StackMapTable
        "java.lang.Math",                     // constant pool method call
        "java.lang.invoke.LambdaMetafactory", // bootstrap method
        "java.util.Random",                   // EnclosingMethod
        "com.demo.OuterHost",                 // NestHost
    ] {
        assert!(
            !extracted.api_dependencies.contains(excluded_from_api),
            "unexpected non-API dependency leaked into -apionly: {excluded_from_api}"
        );
    }

    Ok(())
}

#[test]
fn apionly_includes_protected_nested_class_and_excludes_package_private_class()
-> Result<(), Box<dyn std::error::Error>> {
    // 1. Package-private top-level class -> not public API
    let mut pkg_pool = ConstantPool::default();
    let this_pkg = pkg_pool.add_class("com/demo/PkgLocal")?;
    let obj_pkg = pkg_pool.add_class("java/lang/Object")?;
    let pkg_class = ClassFile {
        version: JAVA_25,
        constant_pool: pkg_pool,
        access_flags: ClassAccessFlags::SUPER,
        this_class: this_pkg,
        super_class: obj_pkg,
        ..Default::default()
    };
    let extracted_pkg = extract_class(&pkg_class)?;
    assert!(!extracted_pkg.is_public_api);
    assert!(extracted_pkg.api_dependencies.is_empty());

    // 2. Protected nested class (ACC_PROTECTED stored in InnerClasses) -> IS public API
    let mut prot_pool = ConstantPool::default();
    let this_prot = prot_pool.add_class("com/demo/Outer$ProtInner")?;
    let outer_prot = prot_pool.add_class("com/demo/Outer")?;
    let obj_prot = prot_pool.add_class("java/lang/Object")?;
    let inner_attr = prot_pool.add_utf8("InnerClasses")?;
    let inner_name = prot_pool.add_utf8("ProtInner")?;
    let prot_class = ClassFile {
        version: JAVA_25,
        constant_pool: prot_pool,
        access_flags: ClassAccessFlags::SUPER,
        this_class: this_prot,
        super_class: obj_prot,
        attributes: vec![Attribute::InnerClasses {
            name_index: inner_attr,
            classes: vec![InnerClass {
                class_info_index: this_prot,
                outer_class_info_index: outer_prot,
                name_index: inner_name,
                access_flags: NestedClassAccessFlags::PROTECTED,
            }],
        }],
        ..Default::default()
    };
    let extracted_prot = extract_class(&prot_class)?;
    assert!(extracted_prot.is_public_api);
    assert!(extracted_prot.api_dependencies.contains("java.lang.Object"));
    Ok(())
}

#[test]
fn jdk_internals_detection_and_replacement_table() -> Result<(), Box<dyn std::error::Error>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("com/example/UnsafeUser")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let _unsafe_cls = cp.add_class("sun/misc/Unsafe")?;
    let _x500_cls = cp.add_class("sun/security/x509/X500Name")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        ..Default::default()
    };

    let options = AnalysisOptions::default().with_mode(AnalysisMode::JdkInternals);
    let report = analyze_class_file(&cf, &options)?;
    assert_eq!(report.jdk_internal_warnings().len(), 2);

    let text = format_report(&report, &options);
    assert!(text.contains("UnsafeUser.class -> java.base"));
    assert!(text.contains("UnsafeUser.class -> jdk.unsupported"));
    assert!(text.contains("JDK internal API (jdk.unsupported)"));
    assert!(text.contains("JDK internal API (java.base)"));
    assert!(text.contains("See https://openjdk.org/jeps/260"));
    assert!(text.contains("Use javax.security.auth.x500.X500Principal @since 1.4"));

    // `-q` suppresses the warning footer
    let quiet_options = options.with_quiet(true);
    let quiet_text = format_report(&report, &quiet_options);
    assert!(!quiet_text.contains("Suggested Replacement"));

    // `--list-deps` vs `--print-module-deps`
    let list_opts = AnalysisOptions::default().with_mode(AnalysisMode::ListDeps);
    let list_report = analyze_class_file(&cf, &list_opts)?;
    assert_eq!(
        list_report.module_deps,
        vec![
            "java.base/sun.security.x509".to_string(),
            "jdk.unsupported".to_string()
        ]
    );
    assert_eq!(
        list_report.module_names,
        vec!["java.base".to_string(), "jdk.unsupported".to_string()]
    );
    Ok(())
}

#[test]
fn module_transitive_reduction_dot_output_and_generate_module_info()
-> Result<(), Box<dyn std::error::Error>> {
    // Class using java.sql.Connection (public API) and java.util.logging.Logger (private impl)
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("com/acme/DbClient")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let conn_name = cp.add_utf8("conn")?;
    let conn_desc = cp.add_utf8("Ljava/sql/Connection;")?;
    let log_name = cp.add_utf8("logger")?;
    let log_desc = cp.add_utf8("Ljava/util/logging/Logger;")?;

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        fields: vec![
            Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: conn_name,
                descriptor_index: conn_desc,
                field_type: FieldType::Object("java/sql/Connection".into()),
                attributes: Vec::new(),
            },
            Field {
                access_flags: FieldAccessFlags::PRIVATE,
                name_index: log_name,
                descriptor_index: log_desc,
                field_type: FieldType::Object("java/util/logging/Logger".into()),
                attributes: Vec::new(),
            },
        ],
        ..Default::default()
    };

    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;

    let mut input =
        ArchiveInput::from_class_bytes("acme-db-1.2.jar", &[("com.acme.DbClient", &bytes)])?;
    input.service_providers.insert(
        "com.acme.Driver".to_string(),
        vec!["com.acme.DbClient".to_string()],
    );

    // 1. Reduced module deps removes `java.logging` (implied by `java.sql` requires transitive)
    let list_opts = AnalysisOptions::default().with_mode(AnalysisMode::PrintModuleDeps);
    let list_report = Analyzer::new(list_opts.clone()).analyze(std::slice::from_ref(&input))?;
    assert_eq!(
        list_report.module_deps,
        vec![
            "java.base".to_string(),
            "java.logging".to_string(),
            "java.sql".to_string()
        ]
    );
    assert_eq!(
        list_report.reduced_module_deps,
        vec!["java.base".to_string(), "java.sql".to_string()]
    );
    assert_eq!(
        format_report(&list_report, &list_opts),
        "java.base,java.sql\n"
    );

    // 2. DOT output
    let dot_opts = AnalysisOptions::default();
    let dot_report = Analyzer::new(dot_opts.clone()).analyze(std::slice::from_ref(&input))?;
    let archive = dot_report.archives.first().ok_or("missing archive")?;
    let archive_dot = format_dot_archive(archive, &dot_opts);
    assert!(archive_dot.contains("digraph \"acme-db-1.2.jar\" {"));
    assert!(archive_dot.contains("\"com.acme\""));
    assert!(archive_dot.contains("\"java.sql (java.sql)\";"));
    let summary_dot = format_dot_summary(&dot_report);
    assert!(summary_dot.contains("digraph \"summary\" {"));
    assert!(summary_dot.contains("\"java.sql (java.sql)\";"));

    // 3. `--generate-module-info`: derives `acme.db`, marks `requires transitive java.sql;`,
    // omits implied `java.logging`, emits `exports com.acme;` and `provides`.
    let gen_opts = AnalysisOptions::default().with_mode(AnalysisMode::GenerateModuleInfo);
    let gen_report = Analyzer::new(gen_opts).analyze(std::slice::from_ref(&input))?;
    assert_eq!(gen_report.module_suggestions.len(), 1);
    let src = gen_report
        .module_suggestions
        .first()
        .ok_or("missing suggestion")?
        .to_java_source();
    assert!(src.contains("module acme.db {"));
    assert!(src.contains("requires transitive java.sql;"));
    assert!(!src.contains("java.logging"));
    assert!(src.contains("exports com.acme;"));
    assert!(src.contains("provides com.acme.Driver with"));
    assert!(src.contains("com.acme.DbClient;"));

    // 4. `--generate-open-module`: emits `open module` and omits `exports`
    let open_opts = AnalysisOptions::default().with_mode(AnalysisMode::GenerateOpenModule);
    let open_report = Analyzer::new(open_opts).analyze(&[input])?;
    let open_src = open_report
        .module_suggestions
        .first()
        .ok_or("missing open suggestion")?
        .to_java_source();
    assert!(open_src.contains("open module acme.db {"));
    assert!(!open_src.contains("exports "));

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "constructs synthetic module-info and API classfiles to verify --check diagnostics"
)]
fn module_check_detects_redundant_requires_and_unused_qualified_exports()
-> Result<(), Box<dyn std::error::Error>> {
    // Build module-info.class for module `demo.mod` declaring:
    //   requires mandated java.base;
    //   requires java.logging;   // unused!
    //   requires java.sql;       // exposed in API -> should be `requires transitive`
    //   exports demo.internal to demo.friend;  // unused by demo.friend!
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info")?;
    let mod_attr_name = cp.add_utf8("Module")?;
    let mod_name = cp.add_module("demo.mod")?;
    let req_base = cp.add_module("java.base")?;
    let req_log = cp.add_module("java.logging")?;
    let req_sql = cp.add_module("java.sql")?;
    let exp_api = cp.add_package("demo/api")?;
    let exp_internal = cp.add_package("demo/internal")?;
    let friend_mod = cp.add_module("demo.friend")?;

    let mod_info_cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        super_class: 0,
        attributes: vec![Attribute::Module {
            name_index: mod_attr_name,
            module: Box::new(ModuleAttribute {
                module_name_index: mod_name,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![
                    Requires {
                        index: req_base,
                        flags: RequiresFlags::MANDATED,
                        version_index: 0,
                    },
                    Requires {
                        index: req_log,
                        flags: RequiresFlags::empty(),
                        version_index: 0,
                    },
                    Requires {
                        index: req_sql,
                        flags: RequiresFlags::empty(),
                        version_index: 0,
                    },
                ],
                exports: vec![
                    Exports {
                        index: exp_api,
                        flags: ExportsFlags::empty(),
                        to_index: Vec::new(),
                    },
                    Exports {
                        index: exp_internal,
                        flags: ExportsFlags::empty(),
                        to_index: vec![friend_mod],
                    },
                ],
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            }),
        }],
        ..Default::default()
    };

    // Class in `demo.api` exposing `java.sql.Connection`
    let mut api_pool = ConstantPool::default();
    let api_this = api_pool.add_class("demo/api/Api")?;
    let api_super = api_pool.add_class("java/lang/Object")?;
    let f_name = api_pool.add_utf8("c")?;
    let f_desc = api_pool.add_utf8("Ljava/sql/Connection;")?;
    let api_class = ClassFile {
        version: JAVA_25,
        constant_pool: api_pool,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class: api_this,
        super_class: api_super,
        fields: vec![Field {
            access_flags: FieldAccessFlags::PUBLIC,
            name_index: f_name,
            descriptor_index: f_desc,
            field_type: FieldType::Object("java/sql/Connection".into()),
            attributes: Vec::new(),
        }],
        ..Default::default()
    };

    let mod_input = ArchiveInput::from_class_files("demo.mod", &[&mod_info_cf, &api_class])?;

    // Target module `demo.friend` that does NOT reference `demo.internal`
    let friend_desc = ModuleDescriptor {
        name: "demo.friend".to_string(),
        requires: vec![ModuleRequires {
            module: "java.base".to_string(),
            is_transitive: false,
            is_static: false,
            is_mandated: true,
            is_synthetic: false,
            version: None,
        }],
        exports: vec![ModuleExport {
            package: "friend".to_string(),
            targets: Vec::new(),
        }],
        packages: BTreeSet::from(["friend".to_string()]),
        ..Default::default()
    };
    let friend_input = ArchiveInput {
        name: "demo.friend".to_string(),
        path: None,
        is_root: false,
        is_module: true,
        automatic_module_name: None,
        classes: Vec::new(),
        service_providers: BTreeMap::new(),
        module_descriptor: Some(friend_desc),
    };

    let check_opts = AnalysisOptions::default().with_mode(AnalysisMode::Check);
    let report = Analyzer::new(check_opts.clone()).analyze(&[mod_input, friend_input])?;
    assert_eq!(report.module_checks.len(), 1);
    let check = report.module_checks.first().ok_or("missing module check")?;
    assert!(check.has_differences());
    assert_eq!(
        check.unused_qualified_exports,
        vec![("demo.internal".to_string(), vec!["demo.friend".to_string()])]
    );

    let output = format_report(&report, &check_opts);
    assert!(output.contains("[Module descriptor]"));
    assert!(output.contains("[Suggested module descriptor for demo.mod]"));
    assert!(output.contains("requires transitive java.sql;"));
    assert!(output.contains("[Unused qualified exports in demo.mod]"));
    assert!(output.contains("exports demo.internal to demo.friend"));
    Ok(())
}

#[test]
fn fixture_classes_and_in_memory_helpers() -> Result<(), Box<dyn std::error::Error>> {
    let min_bytes = include_bytes!("../../../classes/Minimum.class");
    let simple_bytes = include_bytes!("../../../classes/Simple.class");
    let jdbc_bytes = include_bytes!("../../../classes/JDBC.class");

    // Single-bytes helper
    let min_opts = AnalysisOptions::default().with_verbosity(Verbosity::Verbose);
    let min_report = analyze_bytes(min_bytes, &min_opts)?;
    assert_eq!(min_report.archives.len(), 1);
    let min_text = format_report(&min_report, &min_opts);
    assert!(min_text.contains("Minimum.class -> java.base"));
    assert!(min_text.contains("java.lang.Object"));

    // Multi-class in-memory helper with `-P` profile and custom ModuleIndex
    let classes: Vec<(&str, &[u8])> = vec![
        ("Minimum", min_bytes.as_slice()),
        ("Simple", simple_bytes.as_slice()),
        ("JDBC", jdbc_bytes.as_slice()),
    ];
    let opts = AnalysisOptions::default()
        .with_verbosity(Verbosity::Class)
        .with_filter_scope(FilterScope::None)
        .with_show_profile(true);
    let (report, formatted) = analyze_and_format_classes("fixtures", &classes, &opts)?;
    assert!(formatted.contains("fixtures -> java.base"));
    assert!(formatted.contains("fixtures -> java.sql"));
    assert!(formatted.contains("(compact1)"));
    assert!(formatted.contains("(compact2)"));
    assert!(report.module_names.contains(&"java.sql".to_string()));

    // Verify `analyze_classes` and `analyze_classes_with_index`
    let empty_index = ModuleIndex::empty();
    let unresolved = analyze_classes_with_index("fixtures", &classes, &empty_index, &opts)?;
    assert!(unresolved.has_missing_dependencies());
    let unresolved_archive = unresolved
        .archives
        .first()
        .ok_or("missing unresolved archive")?;
    assert!(
        unresolved_archive
            .class_dependencies
            .iter()
            .any(|d| d.target.kind == TargetKind::NotFound)
    );

    let extracted = extract_bytes(jdbc_bytes)?;
    assert_eq!(extracted.class_name, "JDBC");
    assert!(extracted.dependencies.contains("java.sql.Connection"));

    // Standard `analyze_classes` resolves JDBC against built-in JDK 25
    let std_report = analyze_classes(
        "fixtures",
        &[("JDBC", jdbc_bytes.as_slice())],
        &AnalysisOptions::default(),
    )?;
    assert!(!std_report.has_missing_dependencies());
    assert!(std_report.module_names.contains(&"java.sql".to_string()));

    // Verify `BaseType` usage for completeness (no unused import warning)
    let _ = BaseType::Int;
    let _ = Constant::Integer(0);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "constructs one comprehensive ClassFile exercising all defensive extractor branches"
)]
fn extractor_handles_defensive_invalid_indices_type_annotations_and_frames() {
    // 1. MODULE class with invalid this_class (0) hits lib.rs:68 and extractor.rs:77
    let bare_module = ClassFile {
        version: JAVA_25,
        access_flags: ClassAccessFlags::MODULE,
        this_class: 0,
        ..ClassFile::default()
    };
    let extracted_mod = extract_class(&bare_module).unwrap();
    assert_eq!(extracted_mod.class_name, "module-info");
    assert!(extracted_mod.is_module_info);
    assert!(analyze_class_file(&bare_module, &AnalysisOptions::default()).is_ok());
    assert!(analyze_class_file(&ClassFile::default(), &AnalysisOptions::default()).is_err());

    // 2. Non-public class with invalid indices, member/code type annotations, nested annotations,
    //    all StackFrame variants, and BootstrapMethods covering every CP kind
    let mut cp = ConstantPool::default();
    let this_cls = cp.add_class("com/demo/EdgeCases").unwrap();
    let super_cls = cp.add_class("java/lang/Object").unwrap();
    let iface_cls = cp.add_class("java/lang/Runnable").unwrap();
    let bsm_cls = cp.add_class("java/time/Clock").unwrap();
    let bsm_arr_cls = cp.add_class("[I").unwrap();
    let bsm_dyn = cp.add_dynamic(0, "d", "Ljava/time/Instant;").unwrap();
    let bad_mt = cp.add(Constant::MethodType(0)).unwrap();
    let next_idx = u16::try_from(cp.len() + 1).unwrap();
    let self_mh = cp
        .add(Constant::MethodHandle {
            reference_kind: ReferenceKind::InvokeStatic,
            reference_index: next_idx,
        })
        .unwrap();

    let sig_name = cp.add_utf8("Signature").unwrap();
    let type_anno_attr = cp.add_utf8("RuntimeVisibleTypeAnnotations").unwrap();
    let visible_anno_attr = cp.add_utf8("RuntimeVisibleAnnotations").unwrap();
    let code_name = cp.add_utf8("Code").unwrap();
    let local_var_attr = cp.add_utf8("LocalVariableTable").unwrap();
    let local_type_attr = cp.add_utf8("LocalVariableTypeTable").unwrap();
    let smt_name = cp.add_utf8("StackMapTable").unwrap();
    let bsm_name = cp.add_utf8("BootstrapMethods").unwrap();
    let rec_name = cp.add_utf8("Record").unwrap();
    let perm_name = cp.add_utf8("PermittedSubclasses").unwrap();
    let encl_name = cp.add_utf8("EnclosingMethod").unwrap();
    let inner_name = cp.add_utf8("InnerClasses").unwrap();
    let anno_type_desc = cp.add_utf8("Ljava/lang/Deprecated;").unwrap();
    let nested_anno_desc = cp.add_utf8("Ljava/lang/Override;").unwrap();
    let elem_name = cp.add_utf8("v").unwrap();
    let field_name = cp.add_utf8("f").unwrap();
    let method_name = cp.add_utf8("m").unwrap();
    let queue_cls = cp.add_class("java/util/Queue").unwrap();
    let deque_cls = cp.add_class("java/util/Deque").unwrap();
    let stack_cls = cp.add_class("java/util/Stack").unwrap();
    let vector_cls = cp.add_class("java/util/Vector").unwrap();

    let sample_type_anno = TypeAnnotation {
        target_type: TargetType::Empty { target_type: 0x13 },
        type_path: Vec::new(),
        type_index: anno_type_desc,
        elements: vec![AnnotationValuePair {
            name_index: elem_name,
            value: AnnotationElement::Annotation {
                annotation: Annotation {
                    type_index: nested_anno_desc,
                    elements: Vec::new(),
                },
            },
        }],
    };
    let bad_type_anno = TypeAnnotation {
        target_type: TargetType::Empty { target_type: 0x13 },
        type_path: Vec::new(),
        type_index: 0,
        elements: vec![
            AnnotationValuePair {
                name_index: elem_name,
                value: AnnotationElement::Enum {
                    type_name_index: 0,
                    const_name_index: 0,
                },
            },
            AnnotationValuePair {
                name_index: elem_name,
                value: AnnotationElement::Class {
                    class_info_index: 0,
                },
            },
        ],
    };

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::SUPER,
        this_class: this_cls,
        super_class: super_cls,
        interfaces: vec![iface_cls, 0],
        fields: vec![Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: field_name,
            descriptor_index: 0,
            field_type: FieldType::Base(BaseType::Int),
            attributes: vec![
                Attribute::Signature {
                    name_index: sig_name,
                    signature_index: 0,
                },
                Attribute::RuntimeVisibleTypeAnnotations {
                    name_index: type_anno_attr,
                    type_annotations: vec![sample_type_anno.clone(), bad_type_anno],
                },
                Attribute::RuntimeVisibleAnnotations {
                    name_index: visible_anno_attr,
                    annotations: vec![Annotation {
                        type_index: 0,
                        elements: Vec::new(),
                    }],
                },
            ],
        }],
        methods: vec![Method {
            access_flags: MethodAccessFlags::PRIVATE,
            name_index: method_name,
            descriptor_index: 0,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: Vec::new(),
                exception_table: Vec::new(),
                attributes: vec![
                    Attribute::LocalVariableTable {
                        name_index: local_var_attr,
                        variables: vec![LocalVariableTable {
                            start_pc: 0,
                            length: 1,
                            name_index: field_name,
                            descriptor_index: 0,
                            index: 0,
                        }],
                    },
                    Attribute::LocalVariableTypeTable {
                        name_index: local_type_attr,
                        variable_types: vec![LocalVariableTypeTable {
                            start_pc: 0,
                            length: 1,
                            name_index: field_name,
                            signature_index: 0,
                            index: 0,
                        }],
                    },
                    Attribute::RuntimeVisibleTypeAnnotations {
                        name_index: type_anno_attr,
                        type_annotations: vec![sample_type_anno],
                    },
                    Attribute::StackMapTable {
                        name_index: smt_name,
                        frames: vec![
                            StackFrame::SameLocals1StackItemFrameExtended {
                                frame_type: 247,
                                offset_delta: 1,
                                stack: [VerificationType::Object {
                                    cpool_index: queue_cls,
                                }],
                            },
                            StackFrame::AppendFrame {
                                frame_type: 252,
                                offset_delta: 2,
                                locals: vec![VerificationType::Object {
                                    cpool_index: deque_cls,
                                }],
                            },
                            StackFrame::FullFrame {
                                frame_type: 255,
                                offset_delta: 3,
                                locals: vec![VerificationType::Object {
                                    cpool_index: stack_cls,
                                }],
                                stack: vec![VerificationType::Object {
                                    cpool_index: vector_cls,
                                }],
                            },
                        ],
                    },
                ],
            }],
        }],
        attributes: vec![
            Attribute::Signature {
                name_index: sig_name,
                signature_index: 0,
            },
            Attribute::Record {
                name_index: rec_name,
                records: vec![Record {
                    name_index: field_name,
                    descriptor_index: 0,
                    attributes: Vec::new(),
                }],
            },
            Attribute::PermittedSubclasses {
                name_index: perm_name,
                class_indexes: vec![0],
            },
            Attribute::EnclosingMethod {
                name_index: encl_name,
                class_index: super_cls,
                method_index: 999,
            },
            Attribute::InnerClasses {
                name_index: inner_name,
                classes: vec![InnerClass {
                    class_info_index: this_cls,
                    outer_class_info_index: 0,
                    name_index: 0,
                    access_flags: NestedClassAccessFlags::empty(),
                }],
            },
            Attribute::BootstrapMethods {
                name_index: bsm_name,
                methods: vec![BootstrapMethod {
                    bootstrap_method_ref: self_mh,
                    arguments: vec![999, bsm_cls, bsm_arr_cls, bad_mt, bsm_dyn],
                }],
            },
        ],
        code_source_url: None,
    };

    let extracted = extract_class(&cf).unwrap();
    assert!(!extracted.is_public_api);
    for expected in [
        "java.lang.Runnable",
        "java.lang.Deprecated",
        "java.lang.Override",
        "java.time.Clock",
        "java.time.Instant",
        "java.util.Queue",
        "java.util.Deque",
        "java.util.Stack",
        "java.util.Vector",
    ] {
        assert!(
            extracted.dependencies.contains(expected),
            "missing {expected}"
        );
    }
}

#[test]
fn model_builders_and_suggestion_formatting() {
    use ristretto_jdeps::{ModuleInfoSuggestion, SuggestedRequires};

    let opts = AnalysisOptions::default()
        .with_api_only(true)
        .with_recursive(true)
        .with_ignore_missing_deps(true);
    assert!(opts.api_only);
    assert!(opts.recursive);
    assert_eq!(opts.filter_scope, FilterScope::None);
    assert!(opts.ignore_missing_deps);
    assert!(opts.is_effectively_recursive());

    let non_rec = opts.with_recursive(false);
    assert!(!non_rec.recursive);
    let disabled_recursive = AnalysisOptions {
        mode: AnalysisMode::ListDeps,
        no_recursive: true,
        ..AnalysisOptions::default()
    };
    assert!(!disabled_recursive.is_effectively_recursive());

    let internal_kind = TargetKind::JdkInternal {
        module: "java.base".to_string(),
    };
    assert_eq!(internal_kind.summary_label(), "java.base");
    assert_eq!(internal_kind.sort_key(), "java.base");

    let static_req = SuggestedRequires {
        module: "opt.mod".to_string(),
        is_transitive: false,
        is_static: true,
        is_mandated: false,
    };
    assert_eq!(static_req.to_directive(), "requires static opt.mod;");

    let minimal_suggestion = ModuleInfoSuggestion {
        module_name: "empty.mod".to_string(),
        is_open: false,
        requires: Vec::new(),
        exports: Vec::new(),
        provides: vec![
            ("com.example.Empty".to_string(), Vec::new()),
            (
                "com.example.Multi".to_string(),
                vec![
                    "com.example.ImplOne".to_string(),
                    "com.example.ImplTwo".to_string(),
                ],
            ),
        ],
    };
    let java_src = minimal_suggestion.to_java_source();
    assert!(java_src.contains("module empty.mod {"));
    assert!(java_src.contains("com.example.ImplOne,"));
    assert!(java_src.contains("com.example.ImplTwo;"));
    assert!(!java_src.contains("com.example.Empty"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies all formatter modes, DOT variants, and fmt::Write error propagation"
)]
fn formatter_modes_dot_variants_and_write_errors() {
    use ristretto_jdeps::{
        ArchiveAnalysis, ClassDependency, DependencyReport, DependencyTarget, ModuleCheckResult,
        ModuleInfoSuggestion, PackageDependency, SuggestedRequires, format_missing_deps_error,
        write_report,
    };
    use std::fmt;

    struct FailAfter {
        remaining: usize,
    }
    impl fmt::Write for FailAfter {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            if self.remaining == 0 {
                return Err(fmt::Error);
            }
            self.remaining -= 1;
            Ok(())
        }
    }

    let empty_report = DependencyReport::default();
    for mode in [
        AnalysisMode::PrintModuleDeps,
        AnalysisMode::JdkInternals,
        AnalysisMode::Inverse,
    ] {
        assert_eq!(
            format_report(&empty_report, &AnalysisOptions::default().with_mode(mode)),
            ""
        );
    }

    let gen_report = DependencyReport {
        module_suggestions: vec![ModuleInfoSuggestion {
            module_name: "empty.mod".to_string(),
            is_open: false,
            requires: Vec::new(),
            exports: Vec::new(),
            provides: Vec::new(),
        }],
        ..DependencyReport::default()
    };
    assert!(
        format_report(
            &gen_report,
            &AnalysisOptions::default().with_mode(AnalysisMode::GenerateModuleInfo)
        )
        .contains("module empty.mod {")
    );

    let missing_report = DependencyReport {
        archives: vec![
            ArchiveAnalysis {
                name: "clean.jar".to_string(),
                ..ArchiveAnalysis::default()
            },
            ArchiveAnalysis {
                name: "broken.jar".to_string(),
                path: None,
                summary_targets: vec![
                    TargetKind::JdkInternal {
                        module: "jdk.unsupported".to_string(),
                    },
                    TargetKind::NotFound,
                    TargetKind::Archive {
                        name: "lib.jar".to_string(),
                        path: None,
                    },
                ],
                class_dependencies: vec![ClassDependency {
                    origin_class: "a.A".to_string(),
                    origin_package: "a".to_string(),
                    target_class: "b.B".to_string(),
                    target_package: "b".to_string(),
                    target: DependencyTarget {
                        kind: TargetKind::NotFound,
                        profile: None,
                    },
                    is_api: true,
                }],
                package_dependencies: vec![PackageDependency {
                    origin_package: "a".to_string(),
                    target_package: "b".to_string(),
                    target: DependencyTarget {
                        kind: TargetKind::NotFound,
                        profile: None,
                    },
                }],
                missing_dependencies: vec![ClassDependency {
                    origin_class: "a.A".to_string(),
                    origin_package: "a".to_string(),
                    target_class: "b.B".to_string(),
                    target_package: "b".to_string(),
                    target: DependencyTarget {
                        kind: TargetKind::NotFound,
                        profile: None,
                    },
                    is_api: true,
                }],
                ..ArchiveAnalysis::default()
            },
        ],
        ..DependencyReport::default()
    };
    let err_txt = format_missing_deps_error(&missing_report);
    assert!(err_txt.contains("broken.jar"));
    assert!(!err_txt.contains("clean.jar"));

    let class_dot = format_dot_archive(
        missing_report.archives.last().unwrap(),
        &AnalysisOptions::default().with_verbosity(Verbosity::Class),
    );
    assert!(class_dot.contains("\"a.A\""));
    let summary_dot = format_dot_summary(&missing_report);
    assert!(summary_dot.contains("jdk.unsupported (jdk.unsupported)"));
    assert!(summary_dot.contains("\"not found\""));
    assert!(summary_dot.contains("\"lib.jar\""));

    let check_report = DependencyReport {
        module_checks: vec![ModuleCheckResult {
            module_name: "m.test".to_string(),
            location: "jrt:/m.test".to_string(),
            declared_requires: vec![
                ModuleRequires {
                    module: "synth.mod".to_string(),
                    is_transitive: false,
                    is_static: false,
                    is_mandated: false,
                    is_synthetic: true,
                    version: None,
                },
                ModuleRequires {
                    module: "static.mod".to_string(),
                    is_transitive: false,
                    is_static: true,
                    is_mandated: false,
                    is_synthetic: false,
                    version: Some("1.0".to_string()),
                },
            ],
            suggested_requires: vec![SuggestedRequires {
                module: "opt.mod".to_string(),
                is_transitive: false,
                is_static: true,
                is_mandated: false,
            }],
            reduced_requires: Vec::new(),
            unused_qualified_exports: vec![("p.int".to_string(), vec!["m.other".to_string()])],
        }],
        ..DependencyReport::default()
    };
    let check_opts = AnalysisOptions::default().with_mode(AnalysisMode::Check);
    let check_txt = format_report(&check_report, &check_opts);
    assert!(!check_txt.contains("synth.mod"));
    assert!(check_txt.contains("requires static static.mod (@1.0);"));

    for limit in 0..30 {
        let mut pkg_writer = FailAfter { remaining: limit };
        let _ = write_report(
            &mut pkg_writer,
            &missing_report,
            &AnalysisOptions::default().with_verbosity(Verbosity::Package),
        );
        let mut cls_writer = FailAfter { remaining: limit };
        let _ = write_report(
            &mut cls_writer,
            &missing_report,
            &AnalysisOptions::default().with_verbosity(Verbosity::Class),
        );
        let mut chk_writer = FailAfter { remaining: limit };
        let _ = write_report(&mut chk_writer, &check_report, &check_opts);
    }
}

fn make_extracted(
    name: &str,
    pkg: &str,
    pub_api: bool,
    deps: &[&str],
    api: &[&str],
) -> ristretto_jdeps::ExtractedClass {
    ristretto_jdeps::ExtractedClass {
        class_name: name.to_string(),
        package_name: pkg.to_string(),
        is_public_api: pub_api,
        is_module_info: false,
        dependencies: deps.iter().map(|s| (*s).to_string()).collect(),
        api_dependencies: api.iter().map(|s| (*s).to_string()).collect(),
        module_descriptor: None,
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises recursive traversal, compile-time recursion, scopes, and --require"
)]
fn analyzer_recursion_scopes_and_module_bytes() {
    let default_analyzer = Analyzer::default();
    assert_eq!(default_analyzer.options(), &AnalysisOptions::default());
    assert!(
        default_analyzer
            .module_index()
            .get_module("java.base")
            .is_some()
    );

    let synthetic_mod_input = ArchiveInput {
        name: "synthetic.mod".to_string(),
        is_module: true,
        ..ArchiveInput::default()
    };
    assert_eq!(synthetic_mod_input.module_name(), Some("synthetic.mod"));

    // ArchiveInput::from_class_bytes with module-info.class bytes
    let mut mod_pool = ConstantPool::default();
    let mi_this = mod_pool.add_class("module-info").unwrap();
    let mi_attr = mod_pool.add_utf8("Module").unwrap();
    let mi_name = mod_pool.add_module("bytes.mod").unwrap();
    let mod_class = ClassFile {
        version: JAVA_25,
        constant_pool: mod_pool,
        access_flags: ClassAccessFlags::MODULE,
        this_class: mi_this,
        attributes: vec![Attribute::Module {
            name_index: mi_attr,
            module: Box::new(ModuleAttribute {
                module_name_index: mi_name,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: Vec::new(),
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            }),
        }],
        ..ClassFile::default()
    };
    let mut mi_bytes = Vec::new();
    mod_class.to_bytes(&mut mi_bytes).unwrap();
    let from_bytes_mod =
        ArchiveInput::from_class_bytes("fallback.jar", &[("module-info", &mi_bytes)]).unwrap();
    assert_eq!(from_bytes_mod.name, "bytes.mod");
    assert!(from_bytes_mod.is_module);

    let app = ArchiveInput {
        name: "app.jar".to_string(),
        is_root: true,
        classes: vec![
            make_extracted(
                "app.Main",
                "app",
                true,
                &[
                    "app.Main",
                    "app.Peer",
                    "lib.A",
                    "lib.C",
                    "filt.Skip",
                    "sys.Helper",
                    "sun.misc.Unsafe",
                    "missing.Ghost",
                ],
                &["lib.A", "filt.Skip", "sun.misc.Unsafe"],
            ),
            make_extracted("app.Peer", "app", false, &["lib.Unused"], &[]),
            make_extracted("TopLevel", "", true, &["java.lang.Object"], &[]),
        ],
        ..ArchiveInput::default()
    };
    let lib = ArchiveInput {
        name: "lib-1.0.jar".to_string(),
        is_root: false,
        automatic_module_name: Some("custom.lib".to_string()),
        classes: vec![
            make_extracted(
                "lib.A",
                "lib",
                true,
                &["lib.B", "app.Main", "java.sql.Connection"],
                &["lib.B"],
            ),
            make_extracted("lib.B", "lib", true, &["java.lang.String"], &[]),
            make_extracted("lib.C", "lib", true, &["java.lang.Object"], &[]),
            make_extracted("lib.Unused", "lib", true, &["java.util.List"], &[]),
        ],
        ..ArchiveInput::default()
    };
    let filt = ArchiveInput {
        name: "filt.jar".to_string(),
        is_root: false,
        classes: vec![make_extracted(
            "filt.Skip",
            "filt",
            true,
            &["java.lang.Object"],
            &[],
        )],
        ..ArchiveInput::default()
    };
    let sys_mod = ArchiveInput {
        name: "sys.mod".to_string(),
        is_root: false,
        is_module: true,
        classes: vec![make_extracted(
            "sys.Helper",
            "sys",
            true,
            &["java.lang.Object"],
            &[],
        )],
        module_descriptor: Some(ModuleDescriptor {
            name: "sys.mod".to_string(),
            is_system: true,
            packages: BTreeSet::from(["sys".to_string()]),
            ..ModuleDescriptor::default()
        }),
        ..ArchiveInput::default()
    };

    let all_inputs = [app.clone(), lib.clone(), filt, sys_mod];

    // -R subset recursion + -apionly + -include + -f excluding non-root archive `filt.jar`
    let rec_report = Analyzer::new(AnalysisOptions::default().with_recursive(true))
        .analyze(&all_inputs)
        .unwrap();
    assert_eq!(rec_report.archives.len(), 3);

    let rec_api_opts = AnalysisOptions {
        recursive: true,
        api_only: true,
        filter_scope: FilterScope::None,
        include_regex: Some("app\\.Main|lib\\..*".to_string()),
        exclude_regex: Some("filt\\..*".to_string()),
        ..AnalysisOptions::default()
    };
    let rec_api_report = Analyzer::new(rec_api_opts).analyze(&all_inputs).unwrap();
    assert_eq!(rec_api_report.archives.len(), 2);

    // --compile-time full archive recursion with cycle back to root
    let ct_opts = AnalysisOptions {
        compile_time: true,
        ..AnalysisOptions::default()
    };
    let ct_report = Analyzer::new(ct_opts).analyze(&all_inputs).unwrap();
    assert_eq!(ct_report.archives.len(), 3);

    // FilterScope::Archive and FilterScope::Module (both unnamed & modular) + --require
    let _ = Analyzer::new(AnalysisOptions::default().with_filter_scope(FilterScope::Archive))
        .analyze(&[app.clone(), lib.clone()])
        .unwrap();
    let _ = Analyzer::new(AnalysisOptions::default().with_filter_scope(FilterScope::Module))
        .analyze(&[app, lib.clone()])
        .unwrap();

    let named_app = ArchiveInput {
        name: "demo.app".to_string(),
        is_root: true,
        is_module: true,
        classes: vec![
            make_extracted(
                "demo.a.One",
                "demo.a",
                true,
                &[
                    "demo.a.One",
                    "demo.b.Two",
                    "java.sql.Connection",
                    "missing.X",
                    "lib.A",
                ],
                &["java.sql.Connection"],
            ),
            make_extracted("demo.b.Two", "demo.b", true, &["java.lang.Object"], &[]),
            make_extracted("UnnamedInMod", "", true, &["java.lang.Object"], &[]),
        ],
        module_descriptor: Some(ModuleDescriptor {
            name: "demo.app".to_string(),
            uses: vec!["demo.a.LocalSvc".to_string(), "unknown.Spi".to_string()],
            packages: BTreeSet::from(["demo.a".to_string(), "demo.b".to_string()]),
            ..ModuleDescriptor::default()
        }),
        ..ArchiveInput::default()
    };
    let _ = Analyzer::new(AnalysisOptions::default().with_filter_scope(FilterScope::Module))
        .analyze(&[named_app.clone(), lib])
        .unwrap();

    let require_filter_opts = AnalysisOptions {
        filter_requires: vec!["java.sql".to_string()],
        ..AnalysisOptions::default()
    };
    let require_filter_report = Analyzer::new(require_filter_opts)
        .analyze(&[named_app])
        .unwrap();
    assert_eq!(require_filter_report.archives.len(), 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises generate-module-info, check mode, and inverse mode edge cases"
)]
fn analyzer_generate_check_and_inverse_edge_cases() {
    let app = ArchiveInput {
        name: "app.jar".to_string(),
        is_root: true,
        classes: vec![
            make_extracted(
                "app.Main",
                "app",
                true,
                &["app.Main", "lib.A", "sun.misc.Unsafe", "missing.Ghost"],
                &["lib.A", "sun.misc.Unsafe"],
            ),
            make_extracted("app.Peer", "app", false, &["java.lang.Object"], &[]),
            make_extracted("TopLevel", "", true, &["java.lang.Object"], &[]),
        ],
        ..ArchiveInput::default()
    };
    let lib = ArchiveInput {
        name: "lib-1.0.jar".to_string(),
        is_root: false,
        automatic_module_name: Some("custom.lib".to_string()),
        classes: vec![make_extracted(
            "lib.A",
            "lib",
            true,
            &["java.sql.Connection"],
            &[],
        )],
        ..ArchiveInput::default()
    };
    let named_app = ArchiveInput {
        name: "demo.app".to_string(),
        is_root: true,
        is_module: true,
        classes: vec![make_extracted(
            "demo.a.One",
            "demo.a",
            true,
            &["demo.a.One", "java.sql.Connection"],
            &["java.sql.Connection"],
        )],
        module_descriptor: Some(ModuleDescriptor {
            name: "demo.app".to_string(),
            packages: BTreeSet::from(["demo.a".to_string()]),
            ..ModuleDescriptor::default()
        }),
        ..ArchiveInput::default()
    };

    // GenerateModuleInfo: modular root + non-root classpath lib + JdkInternal + unnamed class
    let gen_report =
        Analyzer::new(AnalysisOptions::default().with_mode(AnalysisMode::GenerateModuleInfo))
            .analyze(&[app.clone(), named_app.clone(), lib.clone()])
            .unwrap();
    assert_eq!(gen_report.module_suggestions.len(), 2);
    assert!(
        gen_report
            .module_suggestions
            .iter()
            .any(|s| s.requires.iter().any(|r| r.module == "custom.lib"))
    );
    assert!(
        gen_report
            .module_suggestions
            .iter()
            .any(|s| s.requires.iter().any(|r| r.module == "jdk.unsupported"))
    );

    // Check mode: non-modular root skipped, self-dep, aggregator module, java.base, qualified export
    let agg_mod = ArchiveInput {
        name: "demo.agg".to_string(),
        is_root: true,
        is_module: true,
        classes: Vec::new(),
        module_descriptor: Some(ModuleDescriptor {
            name: "demo.agg".to_string(),
            requires: vec![
                ModuleRequires {
                    module: "java.base".to_string(),
                    is_transitive: false,
                    is_static: false,
                    is_mandated: true,
                    is_synthetic: false,
                    version: None,
                },
                ModuleRequires {
                    module: "java.sql".to_string(),
                    is_transitive: true,
                    is_static: false,
                    is_mandated: false,
                    is_synthetic: false,
                    version: None,
                },
                ModuleRequires {
                    module: "java.logging".to_string(),
                    is_transitive: false,
                    is_static: false,
                    is_mandated: false,
                    is_synthetic: false,
                    version: None,
                },
            ],
            exports: vec![ModuleExport {
                package: "agg.internal".to_string(),
                targets: vec!["not.loaded".to_string(), "demo.user".to_string()],
            }],
            ..ModuleDescriptor::default()
        }),
        ..ArchiveInput::default()
    };
    let user_mod = ArchiveInput {
        name: "demo.user".to_string(),
        is_root: false,
        is_module: true,
        classes: vec![make_extracted(
            "user.U",
            "user",
            true,
            &["agg.internal.Secret"],
            &[],
        )],
        module_descriptor: Some(ModuleDescriptor {
            name: "demo.user".to_string(),
            packages: BTreeSet::from(["user".to_string()]),
            ..ModuleDescriptor::default()
        }),
        ..ArchiveInput::default()
    };
    let java_base_mod = ArchiveInput {
        name: "java.base".to_string(),
        is_root: true,
        is_module: true,
        classes: Vec::new(),
        module_descriptor: Some(ModuleDescriptor {
            name: "java.base".to_string(),
            ..ModuleDescriptor::default()
        }),
        ..ArchiveInput::default()
    };
    let check_report = Analyzer::new(AnalysisOptions::default().with_mode(AnalysisMode::Check))
        .analyze(&[app.clone(), named_app, agg_mod, user_mod, java_base_mod])
        .unwrap();
    assert_eq!(check_report.module_checks.len(), 3);

    // Inverse mode: --require, no-filter fallback, -include, -apionly, self-dep, NotFound, isolated root
    let inv_req = AnalysisOptions {
        mode: AnalysisMode::Inverse,
        filter_requires: vec!["java.logging".to_string(), "isolated.root".to_string()],
        include_regex: Some("app\\..*".to_string()),
        api_only: true,
        ..AnalysisOptions::default()
    };
    let inv_req_report = Analyzer::new(inv_req)
        .analyze(&[app.clone(), lib.clone()])
        .unwrap();
    assert!(
        inv_req_report
            .inverse_header
            .as_deref()
            .is_some_and(|h| h.contains("java.logging"))
    );

    let inv_plain = AnalysisOptions::default().with_mode(AnalysisMode::Inverse);
    let inv_plain_report = Analyzer::new(inv_plain).analyze(&[app, lib]).unwrap();
    assert_eq!(
        inv_plain_report.inverse_header.as_deref(),
        Some("Inverse transitive dependences")
    );
}
