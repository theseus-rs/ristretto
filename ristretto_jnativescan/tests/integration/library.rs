//! Pure-Rust library integration tests for `ristretto_jnativescan`.
//!
//! These tests use zero filesystem or subprocess dependencies (except the optional host JDK 25
//! `lib/modules` verification test gated behind `#[cfg(not(target_family = "wasm"))]`) so they
//! run cleanly under `--no-default-features`, `--all-features`, and `wasm32-wasip3`.

use ristretto_classfile::attributes::{Annotation, Attribute, Instruction};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, JAVA_25, Method, MethodAccessFlags,
};
use ristretto_jnativescan::{
    ALL_UNNAMED, CT_SYM_RESTRICTED_ANNOTATION_DESCRIPTOR, MethodRef, NativeAccessKind,
    RESTRICTED_ANNOTATION_DESCRIPTOR, ReleaseVersion, RestrictedMethods, ScanDiagnostic,
    ScanOptions, ScanReport, Scanner, SourceInput, format_diagnostics, format_native_access,
    format_report, scan_and_format_classes, scan_bytes, scan_class_file, scan_classes,
};

#[derive(Clone, Copy)]
struct CallSpec<'a> {
    kind: InvokeKind,
    owner: &'a str,
    name: &'a str,
    descriptor: &'a str,
}

impl<'a> CallSpec<'a> {
    const fn new(kind: InvokeKind, owner: &'a str, name: &'a str, descriptor: &'a str) -> Self {
        Self {
            kind,
            owner,
            name,
            descriptor,
        }
    }
}

struct MethodSpec<'a> {
    name: &'a str,
    descriptor: &'a str,
    calls: &'a [CallSpec<'a>],
}

fn build_class_bytes(
    class_internal: &str,
    native_methods: &[(&str, &str)],
    calling_methods: &[MethodSpec<'_>],
) -> ristretto_classfile::Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(class_internal)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let code_attr_name = cp.add_utf8("Code")?;

    let mut methods = Vec::new();

    for &(name, desc) in native_methods {
        let name_index = cp.add_utf8(name)?;
        let descriptor_index = cp.add_utf8(desc)?;
        methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
            name_index,
            descriptor_index,
            attributes: Vec::new(),
        });
    }

    for spec in calling_methods {
        let name_index = cp.add_utf8(spec.name)?;
        let descriptor_index = cp.add_utf8(spec.descriptor)?;
        let mut code = Vec::new();
        for call in spec.calls {
            let owner_idx = cp.add_class(call.owner)?;
            let instruction = match call.kind {
                InvokeKind::Static => {
                    let idx = cp.add_method_ref(owner_idx, call.name, call.descriptor)?;
                    Instruction::Invokestatic(idx)
                }
                InvokeKind::Virtual => {
                    let idx = cp.add_method_ref(owner_idx, call.name, call.descriptor)?;
                    Instruction::Invokevirtual(idx)
                }
                InvokeKind::Special => {
                    let idx = cp.add_method_ref(owner_idx, call.name, call.descriptor)?;
                    Instruction::Invokespecial(idx)
                }
                InvokeKind::Interface => {
                    let idx = cp.add_interface_method_ref(owner_idx, call.name, call.descriptor)?;
                    Instruction::Invokeinterface(idx, 1)
                }
                InvokeKind::StaticInterface => {
                    let idx = cp.add_interface_method_ref(owner_idx, call.name, call.descriptor)?;
                    Instruction::Invokestatic(idx)
                }
            };
            code.push(instruction);
        }
        code.push(Instruction::Return);

        methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_attr_name,
                max_stack: 8,
                max_locals: 8,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        });
    }

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods,
        attributes: Vec::new(),
        ..ClassFile::default()
    };

    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[derive(Clone, Copy)]
enum InvokeKind {
    Static,
    Virtual,
    Special,
    Interface,
    StaticInterface,
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies native declarations and all invoke opcodes across releases 21, 23, and 25"
)]
fn scan_native_declarations_and_all_restricted_invoke_kinds() {
    let calls = [
        CallSpec::new(
            InvokeKind::Static,
            "java/lang/System",
            "loadLibrary",
            "(Ljava/lang/String;)V",
        ),
        // Duplicate call should be deduplicated
        CallSpec::new(
            InvokeKind::Static,
            "java/lang/System",
            "loadLibrary",
            "(Ljava/lang/String;)V",
        ),
        CallSpec::new(
            InvokeKind::Virtual,
            "java/lang/Runtime",
            "load",
            "(Ljava/lang/String;)V",
        ),
        CallSpec::new(
            InvokeKind::Interface,
            "java/lang/foreign/MemorySegment",
            "reinterpret",
            "(J)Ljava/lang/foreign/MemorySegment;",
        ),
        CallSpec::new(
            InvokeKind::Interface,
            "java/lang/foreign/MemorySegment",
            "reinterpret",
            "(Ljava/lang/foreign/Arena;Ljava/util/function/Consumer;)Ljava/lang/foreign/MemorySegment;",
        ),
        CallSpec::new(
            InvokeKind::StaticInterface,
            "java/lang/foreign/SymbolLookup",
            "libraryLookup",
            "(Ljava/lang/String;Ljava/lang/foreign/Arena;)Ljava/lang/foreign/SymbolLookup;",
        ),
        CallSpec::new(
            InvokeKind::Special,
            "java/lang/ModuleLayer$Controller",
            "enableNativeAccess",
            "(Ljava/lang/Module;)Ljava/lang/ModuleLayer$Controller;",
        ),
        // Non-restricted calls including array clone should be ignored
        CallSpec::new(InvokeKind::Virtual, "[I", "clone", "()Ljava/lang/Object;"),
        CallSpec::new(
            InvokeKind::Virtual,
            "java/lang/Object",
            "toString",
            "()Ljava/lang/String;",
        ),
    ];
    let clean_calls = [CallSpec::new(
        InvokeKind::Virtual,
        "java/lang/Object",
        "hashCode",
        "()I",
    )];
    let bytes = build_class_bytes(
        "com/example/Demo",
        &[("nativeCompute", "(Ljava/lang/String;[[IJ)[I")],
        &[
            MethodSpec {
                name: "loadAll",
                descriptor: "()V",
                calls: &calls,
            },
            MethodSpec {
                name: "cleanMethod",
                descriptor: "()V",
                calls: &clean_calls,
            },
        ],
    )
    .unwrap();

    // Release 25: detects native + all 6 distinct restricted calls sorted by display string
    let report = scan_bytes(&bytes, &ScanOptions::default()).unwrap();
    assert!(report.has_native_access());
    assert_eq!(report.native_access_modules(), vec![ALL_UNNAMED]);
    assert_eq!(report.modules.len(), 1);
    let module = report.modules.first().unwrap();
    assert_eq!(module.path, "Demo.class");
    assert_eq!(module.classes.len(), 1);

    let cls = module.classes.first().unwrap();
    assert_eq!(cls.class_name, "com.example.Demo");
    let [first_method, second_method] = cls.methods.as_slice() else {
        panic!("expected 2 methods, found {}", cls.methods.len());
    };
    assert_eq!(first_method.kind, NativeAccessKind::NativeMethodDeclaration);
    assert_eq!(
        first_method.method.display_string(),
        "com.example.Demo::nativeCompute(String,int[][],long)int[]"
    );

    let NativeAccessKind::RestrictedMethodReferences(refs) = &second_method.kind else {
        panic!("expected restricted method references");
    };
    let displayed: Vec<String> = refs.iter().map(MethodRef::display_string).collect();
    assert_eq!(
        displayed,
        vec![
            "java.lang.ModuleLayer$Controller::enableNativeAccess(Module)ModuleLayer$Controller",
            "java.lang.Runtime::load(String)void",
            "java.lang.System::loadLibrary(String)void",
            "java.lang.foreign.MemorySegment::reinterpret(Arena,Consumer)MemorySegment",
            "java.lang.foreign.MemorySegment::reinterpret(long)MemorySegment",
            "java.lang.foreign.SymbolLookup::libraryLookup(String,Arena)SymbolLookup",
        ]
    );

    // Release 23: excludes Runtime.load and System.loadLibrary, keeps FFM + ModuleLayer$Controller
    let cf = ClassFile::from_slice(&bytes).unwrap();
    let report_23 = scan_class_file(&cf, &ScanOptions::for_release(23)).unwrap();
    let methods_23 = &report_23
        .modules
        .first()
        .unwrap()
        .classes
        .first()
        .unwrap()
        .methods;
    let [_, second_23] = methods_23.as_slice() else {
        panic!("expected 2 methods in release 23");
    };
    let NativeAccessKind::RestrictedMethodReferences(refs_23) = &second_23.kind else {
        panic!("expected restricted method references in release 23");
    };
    assert_eq!(refs_23.len(), 4);

    // Release 21: only the native declaration remains
    let report_21 = scan_class_file(&cf, &ScanOptions::for_release(21)).unwrap();
    let methods_21 = &report_21
        .modules
        .first()
        .unwrap()
        .classes
        .first()
        .unwrap()
        .methods;
    assert_eq!(methods_21.len(), 1);
    assert_eq!(
        methods_21.first().unwrap().kind,
        NativeAccessKind::NativeMethodDeclaration
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "tests custom @Restricted extraction, formatting helpers, and multi-source sorting"
)]
fn scan_classes_and_format_helpers_and_custom_restricted_registry() {
    let custom_calls = [CallSpec::new(
        InvokeKind::Static,
        "com/custom/NativeGate",
        "enter",
        "()V",
    )];
    let clean_bytes = build_class_bytes(
        "com/example/Clean",
        &[],
        &[MethodSpec {
            name: "hello",
            descriptor: "()V",
            calls: &custom_calls,
        }],
    )
    .unwrap();

    // Under default JDK 25 rules, com.custom.NativeGate::enter is not restricted
    let (empty_report, formatted) = scan_and_format_classes(
        "app.jar",
        ALL_UNNAMED,
        &[&clean_bytes],
        &ScanOptions::default(),
    )
    .unwrap();
    assert!(empty_report.is_empty());
    assert_eq!(formatted, "  <no restricted methods>\n");
    assert_eq!(format_native_access(&empty_report), "\n");

    // Extract custom @Restricted annotations from a synthetic class file (both runtime & ct.sym forms)
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("com/custom/NativeGate").unwrap();
    let super_class = cp.add_class("java/lang/Object").unwrap();
    let rva_name = cp.add_utf8("RuntimeVisibleAnnotations").unwrap();
    let restricted_desc = cp.add_utf8(RESTRICTED_ANNOTATION_DESCRIPTOR).unwrap();
    let ct_sym_desc = cp
        .add_utf8(CT_SYM_RESTRICTED_ANNOTATION_DESCRIPTOR)
        .unwrap();
    let m1_name = cp.add_utf8("enter").unwrap();
    let m2_name = cp.add_utf8("enterCtSym").unwrap();
    let void_desc = cp.add_utf8("()V").unwrap();

    let annotated_cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: m1_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::RuntimeVisibleAnnotations {
                    name_index: rva_name,
                    annotations: vec![Annotation {
                        type_index: restricted_desc,
                        elements: Vec::new(),
                    }],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: m2_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::RuntimeVisibleAnnotations {
                    name_index: rva_name,
                    annotations: vec![Annotation {
                        type_index: ct_sym_desc,
                        elements: Vec::new(),
                    }],
                }],
            },
        ],
        attributes: Vec::new(),
        ..ClassFile::default()
    };

    let mut custom_registry = RestrictedMethods::empty();
    let added = custom_registry.add_from_class_file(&annotated_cf).unwrap();
    assert_eq!(added, 2);

    let custom_opts = ScanOptions::default()
        .with_restricted_methods(custom_registry)
        .with_print_native_access(true);
    let (custom_report, access_str) = scan_and_format_classes(
        "custom.jar",
        "com.custom.mod",
        &[&clean_bytes],
        &custom_opts,
    )
    .unwrap();
    assert_eq!(access_str, "com.custom.mod\n");
    assert_eq!(
        format_report(&custom_report),
        "\
custom.jar (com.custom.mod):
  com.example.Clean:
    com.example.Clean::hello()void references restricted methods:
      com.custom.NativeGate::enter()void
"
    );

    // Multi-source path sorting & Scanner::scan_sources
    let scanner = Scanner::new(ScanOptions::default()).unwrap();
    let native_a = build_class_bytes("pkg/A", &[("opA", "()V")], &[]).unwrap();
    let native_b = build_class_bytes("pkg/B", &[("opB", "()V")], &[]).unwrap();
    let report = scanner
        .scan_sources(&[
            SourceInput::unnamed("z.jar", vec![native_b]),
            SourceInput::new("a.jar", "mod.a", vec![native_a]),
        ])
        .unwrap();
    assert_eq!(report.native_access_modules(), vec!["mod.a", ALL_UNNAMED]);
    assert!(
        scan_classes("a.jar", "mod.a", &[], &ScanOptions::default())
            .unwrap()
            .is_empty()
    );

    // Diagnostics formatting & ReleaseVersion validation
    let diag_report = ScanReport {
        modules: Vec::new(),
        diagnostics: vec![ScanDiagnostic {
            method: MethodRef::new("Test", "f", "()V"),
            message: "System class can not be found: java.lang.ScopedValue".to_string(),
        }],
    };
    assert!(format_diagnostics(&diag_report).contains("Error(s) while processing classes:"));
    assert_eq!(
        ReleaseVersion::parse_supported("25.0.3").unwrap().feature(),
        25
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn builtin_jdk25_restricted_methods_match_host_openjdk25_jimage() {
    let Some(jdk_home) =
        ristretto_test_util::jdk::find_openjdk_25_home(&["jnativescan"], &["lib/modules"])
    else {
        return;
    };

    let modules_path = jdk_home.join("lib").join("modules");
    let image = ristretto_jimage::Image::from_file(&modules_path).unwrap();
    let mut extracted = RestrictedMethods::empty();

    for resource_res in &image {
        let Ok(resource) = resource_res else {
            continue;
        };
        if resource.extension() != "class" || resource.base() == "module-info" {
            continue;
        }
        let data = resource.data();
        if !data
            .windows(b"jdk/internal/javac/Restricted".len())
            .any(|w| w == b"jdk/internal/javac/Restricted")
        {
            continue;
        }
        if let Ok(cf) = ClassFile::from_slice(data) {
            let _ = extracted.add_from_class_file(&cf);
        }
    }

    assert_eq!(
        extracted,
        RestrictedMethods::jdk25(),
        "Built-in JDK 25 restricted method table must match every @Restricted method in OpenJDK 25 lib/modules"
    );
}

#[test]
fn model_scanner_and_clean_class_helpers() {
    // MethodRef helpers & ScanOptions::with_release
    let mref = MethodRef::new("java.lang.System", "loadLibrary", "(Ljava/lang/String;)V");
    assert_eq!(mref.owner_internal(), "java/lang/System");
    assert_eq!(mref.display_descriptor(), "(String)void");

    let opts = ScanOptions::default().with_release(24);
    assert_eq!(opts.release, 24);

    let scanner = Scanner::new(opts.clone()).unwrap();
    assert_eq!(scanner.options(), &opts);
    assert_eq!(scanner.restricted_methods().len(), 14);

    // Clean class with non-Code attribute (Deprecated) and Invoke pointing at non-MethodRef CP entry
    let mut cp = ConstantPool::default();
    let this_cls = cp.add_class("com/example/CleanEdge").unwrap();
    let super_cls = cp.add_class("java/lang/Object").unwrap();
    let dep_attr = cp.add_utf8("Deprecated").unwrap();
    let code_attr = cp.add_utf8("Code").unwrap();
    let m_name = cp.add_utf8("noop").unwrap();
    let m_desc = cp.add_utf8("()V").unwrap();
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class: this_cls,
        super_class: super_cls,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: m_name,
            descriptor_index: m_desc,
            attributes: vec![
                Attribute::Deprecated {
                    name_index: dep_attr,
                },
                Attribute::Code {
                    name_index: code_attr,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![Instruction::Invokestatic(dep_attr), Instruction::Return],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                },
            ],
        }],
        ..ClassFile::default()
    };

    let report = scan_class_file(&cf, &ScanOptions::default()).unwrap();
    assert!(report.is_empty());
}
