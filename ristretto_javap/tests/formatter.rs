//! Unit and integration tests for the `ristretto_javap` library API.

use indoc::indoc;
use ristretto_classfile::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, ArrayType, Attribute, BootstrapMethod,
    ExceptionTableEntry, Exports, ExportsFlags, InnerClass, Instruction, LineNumber,
    LocalVariableTable, LocalVariableTarget, LocalVariableTypeTable, LookupSwitch, MethodParameter,
    MethodParameterAccessFlags, ModuleAccessFlags, ModuleAttribute, NestedClassAccessFlags, Opens,
    OpensFlags, ParameterAnnotation, Provides, Record, Requires, RequiresFlags, StackFrame,
    TableSwitch, TargetPath, TargetType, TypeAnnotation, VerificationType,
};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, Constant, ConstantPool, Field, FieldAccessFlags,
    FieldType, JAVA_25, Method, MethodAccessFlags, ReferenceKind,
};
use ristretto_javap::{
    ClassMetadata, Disassembler, Error, Options, Visibility, format_bytes,
    format_bytes_with_metadata, format_class_file, format_class_file_with_metadata,
};

#[test]
fn format_minimum_class_default_and_verbose() {
    let bytes = include_bytes!("../../classes/Minimum.class");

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
#[expect(
    clippy::too_many_lines,
    reason = "constructs fields covering every Java visibility level and constant type"
)]
fn format_visibility_filters_and_constants() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("demo/Demo").unwrap();
    let super_class = cp.add_class("java/lang/Object").unwrap();
    let source_attr_name = cp.add_utf8("SourceFile").unwrap();
    let source_file = cp.add_utf8("Demo.java").unwrap();
    let cv_attr_name = cp.add_utf8("ConstantValue").unwrap();

    let pub_name = cp.add_utf8("PUB_STR").unwrap();
    let str_desc = cp.add_utf8("Ljava/lang/String;").unwrap();
    let str_val = cp.add_string("hi\t\"x\"\n\u{00ff}").unwrap();

    let prot_name = cp.add_utf8("PROT_CHAR").unwrap();
    let char_desc = cp.add_utf8("C").unwrap();
    let char_val = cp.add_integer(i32::from(b'\n')).unwrap();

    let pkg_name = cp.add_utf8("PKG_BOOL").unwrap();
    let bool_desc = cp.add_utf8("Z").unwrap();
    let bool_val = cp.add_integer(1).unwrap();

    let priv_name = cp.add_utf8("privFloat").unwrap();
    let float_desc = cp.add_utf8("F").unwrap();
    let float_val = cp.add_float(f32::NAN).unwrap();

    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: vec![],
        fields: vec![
            Field {
                access_flags: FieldAccessFlags::PUBLIC
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: pub_name,
                descriptor_index: str_desc,
                field_type: FieldType::Object("java/lang/String".into()),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: str_val,
                }],
            },
            Field {
                access_flags: FieldAccessFlags::PROTECTED
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: prot_name,
                descriptor_index: char_desc,
                field_type: FieldType::Base(BaseType::Char),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: char_val,
                }],
            },
            Field {
                access_flags: FieldAccessFlags::STATIC | FieldAccessFlags::FINAL,
                name_index: pkg_name,
                descriptor_index: bool_desc,
                field_type: FieldType::Base(BaseType::Boolean),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: bool_val,
                }],
            },
            Field {
                access_flags: FieldAccessFlags::PRIVATE
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: priv_name,
                descriptor_index: float_desc,
                field_type: FieldType::Base(BaseType::Float),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: float_val,
                }],
            },
        ],
        methods: vec![],
        attributes: vec![Attribute::SourceFile {
            name_index: source_attr_name,
            source_file_index: source_file,
        }],
        code_source_url: None,
    };

    let pub_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Public)
            .with_constants(true),
    )
    .unwrap();
    assert!(
        pub_out.contains(
            "public static final java.lang.String PUB_STR = \"hi\\t\\\"x\\\"\\n\\u00ff\";"
        )
    );
    assert!(!pub_out.contains("PROT_CHAR"));
    assert!(!pub_out.contains("PKG_BOOL"));
    assert!(!pub_out.contains("privFloat"));

    let prot_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Protected)
            .with_constants(true),
    )
    .unwrap();
    assert!(prot_out.contains("protected static final char PROT_CHAR = '\\n';"));
    assert!(!prot_out.contains("PKG_BOOL"));

    let pkg_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Package)
            .with_constants(true),
    )
    .unwrap();
    assert!(pkg_out.contains("static final boolean PKG_BOOL = true;"));
    assert!(!pkg_out.contains("privFloat"));

    let priv_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Private)
            .with_constants(true),
    )
    .unwrap();
    assert!(priv_out.contains("private static final float privFloat = NaNf;"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises all Java 25 attributes, instructions, annotations, and stack frames together"
)]
fn format_all_java25_attributes_instructions_and_annotations() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("demo/Full").unwrap();
    let super_class = cp.add_class("java/lang/Record").unwrap();
    let iface = cp.add_class("java/io/Serializable").unwrap();
    let host_class = cp.add_class("demo/Outer").unwrap();
    let permitted = cp.add_class("demo/Child").unwrap();
    let exc_class = cp.add_class("java/io/IOException").unwrap();

    let method_name = cp.add_utf8("run").unwrap();
    let method_desc = cp.add_utf8("(I[Ljava/lang/String;)V").unwrap();
    let method_sig_val = cp
        .add_utf8("<T:Ljava/lang/Object;>(I[Ljava/lang/String;)V^Ljava/io/IOException;")
        .unwrap();
    let class_sig_val = cp
        .add_utf8("<K::Ljava/lang/Comparable<TK;>;>Ljava/lang/Record;Ljava/io/Serializable;")
        .unwrap();

    let code_attr_name = cp.add_utf8("Code").unwrap();
    let line_table_name = cp.add_utf8("LineNumberTable").unwrap();
    let local_var_name = cp.add_utf8("LocalVariableTable").unwrap();
    let local_var_type_name = cp.add_utf8("LocalVariableTypeTable").unwrap();
    let smt_name = cp.add_utf8("StackMapTable").unwrap();
    let exc_attr_name = cp.add_utf8("Exceptions").unwrap();
    let sig_attr_name = cp.add_utf8("Signature").unwrap();
    let dep_attr_name = cp.add_utf8("Deprecated").unwrap();
    let syn_attr_name = cp.add_utf8("Synthetic").unwrap();
    let mp_attr_name = cp.add_utf8("MethodParameters").unwrap();
    let vis_ann_name = cp.add_utf8("RuntimeVisibleAnnotations").unwrap();
    let vis_param_ann_name = cp.add_utf8("RuntimeVisibleParameterAnnotations").unwrap();
    let vis_type_ann_name = cp.add_utf8("RuntimeVisibleTypeAnnotations").unwrap();
    let ad_name = cp.add_utf8("AnnotationDefault").unwrap();
    let bsm_name = cp.add_utf8("BootstrapMethods").unwrap();
    let ic_name = cp.add_utf8("InnerClasses").unwrap();
    let em_name = cp.add_utf8("EnclosingMethod").unwrap();
    let sde_name = cp.add_utf8("SourceDebugExtension").unwrap();
    let nest_host_name = cp.add_utf8("NestHost").unwrap();
    let nest_members_name = cp.add_utf8("NestMembers").unwrap();
    let ps_name = cp.add_utf8("PermittedSubclasses").unwrap();
    let rec_name = cp.add_utf8("Record").unwrap();
    let unk_name = cp.add_utf8("CustomVendorAttr").unwrap();

    let ann_type = cp.add_utf8("Ldemo/Ann;").unwrap();
    let ann_key = cp.add_utf8("v").unwrap();
    let ann_enum_type = cp.add_utf8("Ldemo/Mode;").unwrap();
    let ann_enum_val = cp.add_utf8("FAST").unwrap();
    let ann_cls_desc = cp.add_utf8("Ljava/lang/String;").unwrap();
    let int_val = cp.add_integer(7).unwrap();
    let long_val = cp.add_long(99).unwrap();
    let float_val = cp.add_float(1.5).unwrap();
    let double_val = cp.add_double(2.5).unwrap();
    let str_utf8 = cp.add_utf8("hello").unwrap();
    let rec_comp_name = cp.add_utf8("x").unwrap();
    let rec_comp_desc = cp.add_utf8("I").unwrap();
    let inner_simple = cp.add_utf8("Full").unwrap();
    let this_var = cp.add_utf8("this").unwrap();
    let this_desc = cp.add_utf8("Ldemo/Full;").unwrap();
    let this_gen_sig = cp.add_utf8("Ldemo/Full<TK;>;").unwrap();
    let param_name = cp.add_utf8("count").unwrap();
    let bsm_cls = cp.add_class("java/lang/invoke/LambdaMetafactory").unwrap();
    let bsm_mref = cp.add_method_ref(bsm_cls, "metafactory", "()V").unwrap();
    let bsm_handle = cp
        .add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)
        .unwrap();
    let bsm_method_type = cp.add_method_type("()V").unwrap();
    let cd_nat = cp.add_name_and_type("dyn", "Ljava/lang/Object;").unwrap();
    let cd_idx = cp
        .add(Constant::Dynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: cd_nat,
        })
        .unwrap();
    let enclosing_nat = cp.add_name_and_type("make", "()V").unwrap();

    let mut pairs = indexmap::IndexMap::new();
    pairs.insert(10, 12);
    let code = vec![
        Instruction::Bipush(5),
        Instruction::Sipush(300),
        Instruction::Newarray(ArrayType::Int),
        Instruction::Multianewarray(this_class, 2),
        Instruction::Iinc(1, 2),
        Instruction::Iinc_w(300, 10),
        Instruction::Iload_w(300),
        Instruction::Tableswitch(Box::new(TableSwitch {
            default: 16,
            low: 0,
            high: 0,
            offsets: vec![16],
        })),
        Instruction::Lookupswitch(Box::new(LookupSwitch { default: 12, pairs })),
        Instruction::Ldc_w(cd_idx),
        Instruction::Return,
    ];

    let sample_annotation = Annotation {
        type_index: ann_type,
        elements: vec![AnnotationValuePair {
            name_index: ann_key,
            value: AnnotationElement::Array {
                values: vec![
                    AnnotationElement::Byte {
                        const_value_index: int_val,
                    },
                    AnnotationElement::Short {
                        const_value_index: int_val,
                    },
                    AnnotationElement::Char {
                        const_value_index: int_val,
                    },
                    AnnotationElement::Int {
                        const_value_index: int_val,
                    },
                    AnnotationElement::Long {
                        const_value_index: long_val,
                    },
                    AnnotationElement::Float {
                        const_value_index: float_val,
                    },
                    AnnotationElement::Double {
                        const_value_index: double_val,
                    },
                    AnnotationElement::Boolean {
                        const_value_index: int_val,
                    },
                    AnnotationElement::String {
                        const_value_index: str_utf8,
                    },
                    AnnotationElement::Enum {
                        type_name_index: ann_enum_type,
                        const_name_index: ann_enum_val,
                    },
                    AnnotationElement::Class {
                        class_info_index: ann_cls_desc,
                    },
                    AnnotationElement::Annotation {
                        annotation: Annotation {
                            type_index: ann_type,
                            elements: vec![],
                        },
                    },
                ],
            },
        }],
    };

    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC
            | MethodAccessFlags::VARARGS
            | MethodAccessFlags::STRICT,
        name_index: method_name,
        descriptor_index: method_desc,
        attributes: vec![
            Attribute::Code {
                name_index: code_attr_name,
                max_stack: 4,
                max_locals: 301,
                code,
                exception_table: vec![
                    ExceptionTableEntry {
                        range_pc: 0..4,
                        handler_pc: 4,
                        catch_type: exc_class,
                    },
                    ExceptionTableEntry {
                        range_pc: 0..4,
                        handler_pc: 4,
                        catch_type: 0,
                    },
                ],
                attributes: vec![
                    Attribute::LineNumberTable {
                        name_index: line_table_name,
                        line_numbers: vec![LineNumber {
                            start_pc: 0,
                            line_number: 10,
                        }],
                    },
                    Attribute::LocalVariableTable {
                        name_index: local_var_name,
                        variables: vec![LocalVariableTable {
                            start_pc: 0,
                            length: 10,
                            name_index: this_var,
                            descriptor_index: this_desc,
                            index: 0,
                        }],
                    },
                    Attribute::LocalVariableTypeTable {
                        name_index: local_var_type_name,
                        variable_types: vec![LocalVariableTypeTable {
                            start_pc: 0,
                            length: 10,
                            name_index: this_var,
                            signature_index: this_gen_sig,
                            index: 0,
                        }],
                    },
                    Attribute::StackMapTable {
                        name_index: smt_name,
                        frames: vec![
                            StackFrame::SameFrame { frame_type: 1 },
                            StackFrame::SameLocals1StackItemFrame {
                                frame_type: 65,
                                stack: [VerificationType::Integer],
                            },
                            StackFrame::SameLocals1StackItemFrameExtended {
                                frame_type: 247,
                                offset_delta: 2,
                                stack: [VerificationType::Uninitialized { offset: 0 }],
                            },
                            StackFrame::ChopFrame {
                                frame_type: 250,
                                offset_delta: 3,
                            },
                            StackFrame::SameFrameExtended {
                                frame_type: 251,
                                offset_delta: 4,
                            },
                            StackFrame::AppendFrame {
                                frame_type: 252,
                                offset_delta: 5,
                                locals: vec![VerificationType::Float],
                            },
                            StackFrame::FullFrame {
                                frame_type: 255,
                                offset_delta: 6,
                                locals: vec![
                                    VerificationType::Top,
                                    VerificationType::Double,
                                    VerificationType::Long,
                                    VerificationType::Null,
                                    VerificationType::UninitializedThis,
                                    VerificationType::Object {
                                        cpool_index: this_class,
                                    },
                                ],
                                stack: vec![],
                            },
                        ],
                    },
                    Attribute::RuntimeVisibleTypeAnnotations {
                        name_index: vis_type_ann_name,
                        type_annotations: vec![
                            TypeAnnotation {
                                target_type: TargetType::LocalVar {
                                    target_type: 0x40,
                                    local_variable_targets: vec![LocalVariableTarget {
                                        start_pc: 0,
                                        length: 5,
                                        index: 1,
                                    }],
                                },
                                type_path: vec![
                                    TargetPath {
                                        type_path_kind: 0,
                                        type_argument_index: 0,
                                    },
                                    TargetPath {
                                        type_path_kind: 1,
                                        type_argument_index: 0,
                                    },
                                    TargetPath {
                                        type_path_kind: 2,
                                        type_argument_index: 0,
                                    },
                                    TargetPath {
                                        type_path_kind: 3,
                                        type_argument_index: 0,
                                    },
                                ],
                                type_index: ann_type,
                                elements: vec![],
                            },
                            TypeAnnotation {
                                target_type: TargetType::Catch {
                                    target_type: 0x42,
                                    exception_table_index: 0,
                                },
                                type_path: vec![],
                                type_index: ann_type,
                                elements: vec![],
                            },
                            TypeAnnotation {
                                target_type: TargetType::Offset {
                                    target_type: 0x44,
                                    offset: 0,
                                },
                                type_path: vec![],
                                type_index: ann_type,
                                elements: vec![],
                            },
                            TypeAnnotation {
                                target_type: TargetType::TypeArgument {
                                    target_type: 0x47,
                                    offset: 0,
                                    type_argument_index: 0,
                                },
                                type_path: vec![],
                                type_index: ann_type,
                                elements: vec![],
                            },
                        ],
                    },
                ],
            },
            Attribute::Exceptions {
                name_index: exc_attr_name,
                exception_indexes: vec![exc_class],
            },
            Attribute::Signature {
                name_index: sig_attr_name,
                signature_index: method_sig_val,
            },
            Attribute::Deprecated {
                name_index: dep_attr_name,
            },
            Attribute::Synthetic {
                name_index: syn_attr_name,
            },
            Attribute::MethodParameters {
                name_index: mp_attr_name,
                parameters: vec![
                    MethodParameter {
                        name_index: param_name,
                        access_flags: MethodParameterAccessFlags::FINAL,
                    },
                    MethodParameter {
                        name_index: 0,
                        access_flags: MethodParameterAccessFlags::MANDATED
                            | MethodParameterAccessFlags::SYNTHETIC,
                    },
                ],
            },
            Attribute::RuntimeVisibleAnnotations {
                name_index: vis_ann_name,
                annotations: vec![sample_annotation.clone()],
            },
            Attribute::RuntimeVisibleParameterAnnotations {
                name_index: vis_param_ann_name,
                parameter_annotations: vec![ParameterAnnotation {
                    annotations: vec![sample_annotation],
                }],
            },
            Attribute::AnnotationDefault {
                name_index: ad_name,
                element: AnnotationElement::String {
                    const_value_index: str_utf8,
                },
            },
        ],
    };

    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: vec![iface],
        fields: vec![],
        methods: vec![method],
        attributes: vec![
            Attribute::Signature {
                name_index: sig_attr_name,
                signature_index: class_sig_val,
            },
            Attribute::EnclosingMethod {
                name_index: em_name,
                class_index: host_class,
                method_index: enclosing_nat,
            },
            Attribute::SourceDebugExtension {
                name_index: sde_name,
                debug_extension: "SMAP\nFull.kt\nKotlin\n".to_string(),
            },
            Attribute::NestHost {
                name_index: nest_host_name,
                host_class_index: host_class,
            },
            Attribute::NestMembers {
                name_index: nest_members_name,
                class_indexes: vec![permitted],
            },
            Attribute::PermittedSubclasses {
                name_index: ps_name,
                class_indexes: vec![permitted],
            },
            Attribute::Record {
                name_index: rec_name,
                records: vec![Record {
                    name_index: rec_comp_name,
                    descriptor_index: rec_comp_desc,
                    attributes: vec![],
                }],
            },
            Attribute::BootstrapMethods {
                name_index: bsm_name,
                methods: vec![BootstrapMethod {
                    bootstrap_method_ref: bsm_handle,
                    arguments: vec![bsm_method_type],
                }],
            },
            Attribute::InnerClasses {
                name_index: ic_name,
                classes: vec![InnerClass {
                    class_info_index: this_class,
                    outer_class_info_index: host_class,
                    name_index: inner_simple,
                    access_flags: NestedClassAccessFlags::PUBLIC
                        | NestedClassAccessFlags::STATIC
                        | NestedClassAccessFlags::FINAL,
                }],
            },
            Attribute::Unknown {
                name_index: unk_name,
                info: vec![0x01, 0xAB, 0xFF],
            },
        ],
        code_source_url: None,
    };

    let output = format_class_file(&class_file, &Options::verbose()).unwrap();
    for expected in [
        "public final class demo.Full<K extends java.lang.Comparable<K>> extends java.lang.Record implements java.io.Serializable",
        "public strictfp <T extends java.lang.Object> void run(int, java.lang.String...) throws java.io.IOException;",
        "stack=4, locals=301, args_size=3",
        "newarray       int",
        "multianewarray",
        "iinc_w        300, 10",
        "iload_w       300",
        "tableswitch   { // 0 to 0",
        "lookupswitch  { // 1",
        "Exception table:",
        "Class java/io/IOException",
        "any",
        "LineNumberTable:",
        "LocalVariableTable:",
        "LocalVariableTypeTable:",
        "StackMapTable: number_of_entries = 7",
        "/* same */",
        "/* same_locals_1_stack_item */",
        "/* same_locals_1_stack_item_frame_extended */",
        "/* chop */",
        "/* same_frame_extended */",
        "/* append */",
        "/* full_frame */",
        "LOCAL_VARIABLE, {start_pc=0, length=5, index=1}, location=[ARRAY, INNER_TYPE, WILDCARD, TYPE_ARGUMENT(0)]",
        "EXCEPTION_PARAMETER, exception_index=0",
        "NEW, offset=0",
        "CAST, offset=0, type_index=0",
        "Deprecated: true",
        "Synthetic: true",
        "MethodParameters:",
        "count                          final",
        "<no name>                      mandated synthetic",
        "AnnotationDefault:",
        "EnclosingMethod:",
        "// demo.Outer.make",
        "SourceDebugExtension:",
        "  SMAP",
        "NestHost: class demo/Outer",
        "NestMembers:",
        "PermittedSubclasses:",
        "Record:",
        "  int x;",
        "BootstrapMethods:",
        "InnerClasses:",
        "CustomVendorAttr: length = 0x3 (unknown attribute)",
        "01 AB FF",
    ] {
        assert!(
            output.contains(expected),
            "expected output to contain `{expected}`, got:\n{output}"
        );
    }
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
#[expect(
    clippy::too_many_lines,
    reason = "exercises all 200+ JVMS bytecode instruction mnemonics and operand forms"
)]
fn format_all_bytecode_instructions_and_array_types() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("demo/Ops").unwrap();
    let other_class = cp.add_class("demo/Other").unwrap();
    let super_class = cp.add_class("java/lang/Object").unwrap();
    let method_name = cp.add_utf8("allOps").unwrap();
    let method_desc = cp
        .add_utf8("([I[Ljava/lang/String;JDLjava/lang/Object;)V")
        .unwrap();
    let code_attr_name = cp.add_utf8("Code").unwrap();
    let line_table_name = cp.add_utf8("LineNumberTable").unwrap();
    let local_var_name = cp.add_utf8("LocalVariableTable").unwrap();
    let var_name = cp.add_utf8("x").unwrap();
    let var_desc = cp.add_utf8("I").unwrap();

    let field_ref = cp.add_field_ref(this_class, "f", "I").unwrap();
    let ext_field_ref = cp.add_field_ref(other_class, "g", "J").unwrap();
    let method_ref = cp.add_method_ref(other_class, "m", "()V").unwrap();
    let iface_mref = cp
        .add_interface_method_ref(other_class, "im", "(I)V")
        .unwrap();
    let indy_nat = cp.add_name_and_type("call", "()V").unwrap();
    let indy_idx = cp
        .add(Constant::InvokeDynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: indy_nat,
        })
        .unwrap();
    let int_const = cp.add_integer(42).unwrap();
    let long_const = cp.add_long(123_456_789).unwrap();

    let code = vec![
        Instruction::Nop,
        Instruction::Aconst_null,
        Instruction::Iconst_m1,
        Instruction::Iconst_0,
        Instruction::Iconst_1,
        Instruction::Iconst_2,
        Instruction::Iconst_3,
        Instruction::Iconst_4,
        Instruction::Iconst_5,
        Instruction::Lconst_0,
        Instruction::Lconst_1,
        Instruction::Fconst_0,
        Instruction::Fconst_1,
        Instruction::Fconst_2,
        Instruction::Dconst_0,
        Instruction::Dconst_1,
        Instruction::Ldc(u8::try_from(int_const).unwrap()),
        Instruction::Ldc_w(int_const),
        Instruction::Ldc2_w(long_const),
        Instruction::Iload(4),
        Instruction::Lload(5),
        Instruction::Fload(6),
        Instruction::Dload(7),
        Instruction::Aload(8),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::Iload_2,
        Instruction::Iload_3,
        Instruction::Lload_0,
        Instruction::Lload_1,
        Instruction::Lload_2,
        Instruction::Lload_3,
        Instruction::Fload_0,
        Instruction::Fload_1,
        Instruction::Fload_2,
        Instruction::Fload_3,
        Instruction::Dload_0,
        Instruction::Dload_1,
        Instruction::Dload_2,
        Instruction::Dload_3,
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Aload_2,
        Instruction::Aload_3,
        Instruction::Iaload,
        Instruction::Laload,
        Instruction::Faload,
        Instruction::Daload,
        Instruction::Aaload,
        Instruction::Baload,
        Instruction::Caload,
        Instruction::Saload,
        Instruction::Istore(4),
        Instruction::Lstore(5),
        Instruction::Fstore(6),
        Instruction::Dstore(7),
        Instruction::Astore(8),
        Instruction::Ret(9),
        Instruction::Iload_w(300),
        Instruction::Lload_w(301),
        Instruction::Fload_w(302),
        Instruction::Dload_w(303),
        Instruction::Aload_w(304),
        Instruction::Istore_w(305),
        Instruction::Lstore_w(306),
        Instruction::Fstore_w(307),
        Instruction::Dstore_w(308),
        Instruction::Astore_w(309),
        Instruction::Ret_w(310),
        Instruction::Istore_0,
        Instruction::Istore_1,
        Instruction::Istore_2,
        Instruction::Istore_3,
        Instruction::Lstore_0,
        Instruction::Lstore_1,
        Instruction::Lstore_2,
        Instruction::Lstore_3,
        Instruction::Fstore_0,
        Instruction::Fstore_1,
        Instruction::Fstore_2,
        Instruction::Fstore_3,
        Instruction::Dstore_0,
        Instruction::Dstore_1,
        Instruction::Dstore_2,
        Instruction::Dstore_3,
        Instruction::Astore_0,
        Instruction::Astore_1,
        Instruction::Astore_2,
        Instruction::Astore_3,
        Instruction::Iastore,
        Instruction::Lastore,
        Instruction::Fastore,
        Instruction::Dastore,
        Instruction::Aastore,
        Instruction::Bastore,
        Instruction::Castore,
        Instruction::Sastore,
        Instruction::Pop,
        Instruction::Pop2,
        Instruction::Dup,
        Instruction::Dup_x1,
        Instruction::Dup_x2,
        Instruction::Dup2,
        Instruction::Dup2_x1,
        Instruction::Dup2_x2,
        Instruction::Swap,
        Instruction::Iadd,
        Instruction::Ladd,
        Instruction::Fadd,
        Instruction::Dadd,
        Instruction::Isub,
        Instruction::Lsub,
        Instruction::Fsub,
        Instruction::Dsub,
        Instruction::Imul,
        Instruction::Lmul,
        Instruction::Fmul,
        Instruction::Dmul,
        Instruction::Idiv,
        Instruction::Ldiv,
        Instruction::Fdiv,
        Instruction::Ddiv,
        Instruction::Irem,
        Instruction::Lrem,
        Instruction::Frem,
        Instruction::Drem,
        Instruction::Ineg,
        Instruction::Lneg,
        Instruction::Fneg,
        Instruction::Dneg,
        Instruction::Ishl,
        Instruction::Lshl,
        Instruction::Ishr,
        Instruction::Lshr,
        Instruction::Iushr,
        Instruction::Lushr,
        Instruction::Iand,
        Instruction::Land,
        Instruction::Ior,
        Instruction::Lor,
        Instruction::Ixor,
        Instruction::Lxor,
        Instruction::I2l,
        Instruction::I2f,
        Instruction::I2d,
        Instruction::L2i,
        Instruction::L2f,
        Instruction::L2d,
        Instruction::F2i,
        Instruction::F2l,
        Instruction::F2d,
        Instruction::D2i,
        Instruction::D2l,
        Instruction::D2f,
        Instruction::I2b,
        Instruction::I2c,
        Instruction::I2s,
        Instruction::Lcmp,
        Instruction::Fcmpl,
        Instruction::Fcmpg,
        Instruction::Dcmpl,
        Instruction::Dcmpg,
        Instruction::Ifeq(3),
        Instruction::Ifne(3),
        Instruction::Iflt(3),
        Instruction::Ifge(3),
        Instruction::Ifgt(3),
        Instruction::Ifle(3),
        Instruction::If_icmpeq(3),
        Instruction::If_icmpne(3),
        Instruction::If_icmplt(3),
        Instruction::If_icmpge(3),
        Instruction::If_icmpgt(3),
        Instruction::If_icmple(3),
        Instruction::If_acmpeq(3),
        Instruction::If_acmpne(3),
        Instruction::Goto(3),
        Instruction::Jsr(3),
        Instruction::Ifnull(3),
        Instruction::Ifnonnull(3),
        Instruction::Goto_w(5),
        Instruction::Jsr_w(5),
        Instruction::Getstatic(field_ref),
        Instruction::Putstatic(ext_field_ref),
        Instruction::Getfield(field_ref),
        Instruction::Putfield(ext_field_ref),
        Instruction::Invokevirtual(method_ref),
        Instruction::Invokespecial(method_ref),
        Instruction::Invokestatic(method_ref),
        Instruction::Invokeinterface(iface_mref, 2),
        Instruction::Invokedynamic(indy_idx),
        Instruction::New(other_class),
        Instruction::Newarray(ArrayType::Boolean),
        Instruction::Newarray(ArrayType::Char),
        Instruction::Newarray(ArrayType::Float),
        Instruction::Newarray(ArrayType::Double),
        Instruction::Newarray(ArrayType::Byte),
        Instruction::Newarray(ArrayType::Short),
        Instruction::Newarray(ArrayType::Int),
        Instruction::Newarray(ArrayType::Long),
        Instruction::Anewarray(other_class),
        Instruction::Checkcast(other_class),
        Instruction::Instanceof(other_class),
        Instruction::Arraylength,
        Instruction::Athrow,
        Instruction::Monitorenter,
        Instruction::Monitorexit,
        Instruction::Wide,
        Instruction::Breakpoint,
        Instruction::Impdep1,
        Instruction::Impdep2,
        Instruction::Ireturn,
        Instruction::Lreturn,
        Instruction::Freturn,
        Instruction::Dreturn,
        Instruction::Areturn,
        Instruction::Return,
    ];

    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: vec![],
        fields: vec![],
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: method_name,
            descriptor_index: method_desc,
            attributes: vec![Attribute::Code {
                name_index: code_attr_name,
                max_stack: 4,
                max_locals: 320,
                code,
                exception_table: vec![],
                attributes: vec![
                    Attribute::LineNumberTable {
                        name_index: line_table_name,
                        line_numbers: vec![LineNumber {
                            start_pc: 0,
                            line_number: 1,
                        }],
                    },
                    Attribute::LocalVariableTable {
                        name_index: local_var_name,
                        variables: vec![LocalVariableTable {
                            start_pc: 0,
                            length: 4,
                            name_index: var_name,
                            descriptor_index: var_desc,
                            index: 0,
                        }],
                    },
                ],
            }],
        }],
        attributes: vec![],
        code_source_url: None,
    };

    // Exercise `-c -l` (non-verbose disassembly with line & local variable tables).
    let cl_opts = Options::disassemble().with_line_and_local_variable_tables(true);
    let cl_out = format_class_file(&class_file, &cl_opts).unwrap();
    for expected in [
        "nop",
        "aconst_null",
        "ldc           #",
        "ldc2_w        #",
        "iload_w       300",
        "ret_w         310",
        "ifeq          ",
        "goto_w        ",
        "jsr_w         ",
        "getstatic     #",
        "putfield      #",
        "invokeinterface #",
        "invokedynamic #",
        "newarray       boolean",
        "newarray       char",
        "newarray       float",
        "newarray       double",
        "newarray       byte",
        "newarray       short",
        "newarray       int",
        "newarray       long",
        "anewarray     #",
        "checkcast     #",
        "instanceof    #",
        "arraylength",
        "monitorexit",
        "impdep2",
        "LineNumberTable:",
        "LocalVariableTable:",
    ] {
        assert!(cl_out.contains(expected), "missing `{expected}` in output");
    }

    // Exercise verbose mode too (verifies args_size computation with array/primitive/object params).
    let v_out = format_class_file(&class_file, &Options::verbose()).unwrap();
    assert!(v_out.contains("stack=4, locals=320, args_size=6"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises every constant pool tag, reference kind, float/double/string/char literal format"
)]
fn format_all_constant_pool_entries_reference_kinds_and_literals() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("demo/Constants").unwrap();
    let super_class = cp.add_class("java/lang/Object").unwrap();
    let array_class = cp.add_class("[I").unwrap();
    let empty_class = cp.add_class("").unwrap();
    let slash_class = cp.add_class("/bad").unwrap();
    let cv_name = cp.add_utf8("ConstantValue").unwrap();

    // All 9 ReferenceKind variants in MethodHandle entries.
    let fref = cp.add_field_ref(this_class, "x", "I").unwrap();
    let mref = cp.add_method_ref(this_class, "m", "()V").unwrap();
    let imref = cp
        .add_interface_method_ref(this_class, "im", "()V")
        .unwrap();
    for (kind, target) in [
        (ReferenceKind::GetField, fref),
        (ReferenceKind::GetStatic, fref),
        (ReferenceKind::PutField, fref),
        (ReferenceKind::PutStatic, fref),
        (ReferenceKind::InvokeVirtual, mref),
        (ReferenceKind::InvokeStatic, mref),
        (ReferenceKind::InvokeSpecial, mref),
        (ReferenceKind::NewInvokeSpecial, mref),
        (ReferenceKind::InvokeInterface, imref),
    ] {
        cp.add_method_handle(kind, target).unwrap();
    }

    // InvokeDynamic & Dynamic constants
    let nat = cp.add_name_and_type("dyn", "()V").unwrap();
    let indy = cp
        .add(Constant::InvokeDynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: nat,
        })
        .unwrap();
    let _ = indy;
    let _ = (array_class, empty_class, slash_class);

    // Escaped strings & surrogate pair emoji
    let escaped_str = cp
        .add_string("\t\n\r'\"\\\u{0008}\u{000C}\u{0001}\u{007f}\u{1f600}")
        .unwrap();

    // All float and double formatting branches
    let float_cases: &[(&str, f32)] = &[
        ("F_POS_ZERO", 0.0f32),
        ("F_NEG_ZERO", -0.0f32),
        ("F_INF", f32::INFINITY),
        ("F_NEG_INF", f32::NEG_INFINITY),
        ("F_MIN", f32::from_bits(1)),
        ("F_NEG_MIN", f32::from_bits(0x8000_0001)),
        ("F_SCI_SMALL", 1.0e-5f32),
        ("F_SCI_LARGE", 1.0e10f32),
        ("F_INT", 42.0f32),
    ];
    let double_cases: &[(&str, f64)] = &[
        ("D_NAN", f64::NAN),
        ("D_POS_ZERO", 0.0f64),
        ("D_NEG_ZERO", -0.0f64),
        ("D_INF", f64::INFINITY),
        ("D_NEG_INF", f64::NEG_INFINITY),
        ("D_MIN", f64::from_bits(1)),
        ("D_NEG_MIN", f64::from_bits(0x8000_0000_0000_0001)),
        ("D_SCI_SMALL", 1.0e-5f64),
        ("D_SCI_LARGE", 1.0e10f64),
        ("D_INT", 42.0f64),
    ];

    let mut fields = Vec::new();
    let f_desc = cp.add_utf8("F").unwrap();
    for (name, val) in float_cases {
        let n = cp.add_utf8(*name).unwrap();
        let idx = cp.add_float(*val).unwrap();
        fields.push(Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL,
            name_index: n,
            descriptor_index: f_desc,
            field_type: FieldType::Base(BaseType::Float),
            attributes: vec![Attribute::ConstantValue {
                name_index: cv_name,
                constant_value_index: idx,
            }],
        });
    }
    let d_desc = cp.add_utf8("D").unwrap();
    for (name, val) in double_cases {
        let n = cp.add_utf8(*name).unwrap();
        let idx = cp.add_double(*val).unwrap();
        fields.push(Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL,
            name_index: n,
            descriptor_index: d_desc,
            field_type: FieldType::Base(BaseType::Double),
            attributes: vec![Attribute::ConstantValue {
                name_index: cv_name,
                constant_value_index: idx,
            }],
        });
    }

    // Inline constants for Z=false, B, S, I, J, C (surrogate + control), String, and invalid CP idx
    let str_desc = cp.add_utf8("Ljava/lang/String;").unwrap();
    let z_desc = cp.add_utf8("Z").unwrap();
    let b_desc = cp.add_utf8("B").unwrap();
    let s_desc = cp.add_utf8("S").unwrap();
    let c_desc = cp.add_utf8("C").unwrap();
    let i_desc = cp.add_utf8("I").unwrap();
    let j_desc = cp.add_utf8("J").unwrap();

    let zero_i = cp.add_integer(0).unwrap();
    let neg_b = cp.add_integer(-5).unwrap();
    let surr_c = cp.add_integer(0xD800).unwrap();
    let long_v = cp.add_long(9_999_999_999).unwrap();

    for (name, desc, ty, val_idx, extra_flags) in [
        (
            "STR_ESC",
            str_desc,
            FieldType::Object("java/lang/String".into()),
            escaped_str,
            FieldAccessFlags::empty(),
        ),
        (
            "BOOL_FALSE",
            z_desc,
            FieldType::Base(BaseType::Boolean),
            zero_i,
            FieldAccessFlags::VOLATILE,
        ),
        (
            "BYTE_V",
            b_desc,
            FieldType::Base(BaseType::Byte),
            neg_b,
            FieldAccessFlags::TRANSIENT,
        ),
        (
            "SHORT_V",
            s_desc,
            FieldType::Base(BaseType::Short),
            neg_b,
            FieldAccessFlags::SYNTHETIC,
        ),
        (
            "CHAR_SURR",
            c_desc,
            FieldType::Base(BaseType::Char),
            surr_c,
            FieldAccessFlags::ENUM,
        ),
        (
            "INT_V",
            i_desc,
            FieldType::Base(BaseType::Int),
            zero_i,
            FieldAccessFlags::empty(),
        ),
        (
            "LONG_V",
            j_desc,
            FieldType::Base(BaseType::Long),
            long_v,
            FieldAccessFlags::empty(),
        ),
        (
            "BAD_CV",
            i_desc,
            FieldType::Base(BaseType::Int),
            u16::MAX,
            FieldAccessFlags::empty(),
        ),
        (
            "NON_LIT_CV",
            i_desc,
            FieldType::Base(BaseType::Int),
            this_class,
            FieldAccessFlags::empty(),
        ),
    ] {
        let n = cp.add_utf8(name).unwrap();
        fields.push(Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL
                | extra_flags,
            name_index: n,
            descriptor_index: desc,
            field_type: ty,
            attributes: vec![Attribute::ConstantValue {
                name_index: cv_name,
                constant_value_index: val_idx,
            }],
        });
    }

    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: vec![],
        fields,
        methods: vec![],
        attributes: vec![],
        code_source_url: None,
    };

    let out = format_class_file(&class_file, &Options::verbose().with_constants(true)).unwrap();
    for expected in [
        "REF_getField",
        "REF_getStatic",
        "REF_putField",
        "REF_putStatic",
        "REF_invokeVirtual",
        "REF_invokeStatic",
        "REF_invokeSpecial",
        "REF_newInvokeSpecial",
        "REF_invokeInterface",
        "InvokeDynamic",
        "InterfaceMethodref",
        "= 0.0f;",
        "= -0.0f;",
        "= Infinityf;",
        "= -Infinityf;",
        "= 1.4E-45f;",
        "= -1.4E-45f;",
        "= 42.0f;",
        "= NaNd;",
        "= 0.0d;",
        "= -0.0d;",
        "= Infinityd;",
        "= -Infinityd;",
        "= 4.9E-324d;",
        "= -4.9E-324d;",
        "= 42.0d;",
        "= false;",
        "= -5;",
        "= '\\ud800';",
        "= 9999999999l;",
        "\\ud83d\\ude00",
        "ConstantValue: #65535",
        "ACC_VOLATILE",
        "ACC_TRANSIENT",
        "ACC_SYNTHETIC",
        "ACC_ENUM",
    ] {
        assert!(out.contains(expected), "missing `{expected}` in:\n{out}");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers invisible annotations, all 22 type annotation targets, module attributes, and signatures"
)]
fn format_all_attributes_annotations_signatures_and_flags() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("demo/Api").unwrap();
    let iface1 = cp.add_class("java/io/Serializable").unwrap();
    let iface2 = cp.add_class("java/lang/Cloneable").unwrap();
    let exc1 = cp.add_class("java/io/IOException").unwrap();
    let exc2 = cp.add_class("java/sql/SQLException").unwrap();

    let inv_ann_name = cp.add_utf8("RuntimeInvisibleAnnotations").unwrap();
    let inv_param_ann_name = cp.add_utf8("RuntimeInvisibleParameterAnnotations").unwrap();
    let inv_type_ann_name = cp.add_utf8("RuntimeInvisibleTypeAnnotations").unwrap();
    let exc_attr_name = cp.add_utf8("Exceptions").unwrap();
    let sig_attr_name = cp.add_utf8("Signature").unwrap();
    let ic_attr_name = cp.add_utf8("InnerClasses").unwrap();
    let em_attr_name = cp.add_utf8("EnclosingMethod").unwrap();
    let mod_target_name = cp.add_utf8("ModuleTarget").unwrap();
    let mod_res_name = cp.add_utf8("ModuleResolution").unwrap();
    let mod_hashes_name = cp.add_utf8("ModuleHashes").unwrap();

    let target_platform = cp.add_utf8("linux-amd64").unwrap();
    let hash_algo = cp.add_utf8("SHA-256").unwrap();
    let hash_mod = cp.add_utf8("java.xml").unwrap();
    let ann_type = cp.add_utf8("Ldemo/Tag;").unwrap();
    let key_name = cp.add_utf8("k").unwrap();
    let surr_char_idx = cp.add_integer(0xD800).unwrap();

    // Annotation with fallback indices & surrogate char
    let fallback_ann = Annotation {
        type_index: ann_type,
        elements: vec![AnnotationValuePair {
            name_index: key_name,
            value: AnnotationElement::Array {
                values: vec![
                    AnnotationElement::Byte {
                        const_value_index: u16::MAX,
                    },
                    AnnotationElement::Short {
                        const_value_index: u16::MAX,
                    },
                    AnnotationElement::Char {
                        const_value_index: surr_char_idx,
                    },
                    AnnotationElement::Char {
                        const_value_index: u16::MAX,
                    },
                    AnnotationElement::Int {
                        const_value_index: u16::MAX,
                    },
                    AnnotationElement::Long {
                        const_value_index: u16::MAX,
                    },
                    AnnotationElement::Float {
                        const_value_index: u16::MAX,
                    },
                    AnnotationElement::Double {
                        const_value_index: u16::MAX,
                    },
                    AnnotationElement::Boolean {
                        const_value_index: u16::MAX,
                    },
                ],
            },
        }],
    };

    // Exercise all 22 TargetType tags plus an unknown tag and unknown TargetPath kind.
    let type_annotations = vec![
        TypeAnnotation {
            target_type: TargetType::TypeParameter {
                target_type: 0x00,
                type_parameter_index: 0,
            },
            type_path: vec![TargetPath {
                type_path_kind: 99,
                type_argument_index: 0,
            }],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::TypeParameter {
                target_type: 0x01,
                type_parameter_index: 1,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::SuperType {
                target_type: 0x10,
                supertype_index: 0,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::TypeParameterBound {
                target_type: 0x11,
                type_parameter_index: 0,
                bound_index: 1,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::TypeParameterBound {
                target_type: 0x12,
                type_parameter_index: 0,
                bound_index: 0,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Empty { target_type: 0x13 },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Empty { target_type: 0x14 },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Empty { target_type: 0x15 },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::FormalParameter {
                target_type: 0x16,
                formal_parameter_index: 0,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Throws {
                target_type: 0x17,
                throws_type_index: 0,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::LocalVar {
                target_type: 0x41,
                local_variable_targets: vec![],
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Offset {
                target_type: 0x43,
                offset: 1,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Offset {
                target_type: 0x45,
                offset: 2,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Offset {
                target_type: 0x46,
                offset: 3,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::TypeArgument {
                target_type: 0x48,
                offset: 4,
                type_argument_index: 0,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::TypeArgument {
                target_type: 0x49,
                offset: 5,
                type_argument_index: 1,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::TypeArgument {
                target_type: 0x4A,
                offset: 6,
                type_argument_index: 0,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::TypeArgument {
                target_type: 0x4B,
                offset: 7,
                type_argument_index: 0,
            },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
        TypeAnnotation {
            target_type: TargetType::Empty { target_type: 0xFE },
            type_path: vec![],
            type_index: ann_type,
            elements: vec![],
        },
    ];

    // Valid ModuleHashes payload + truncated/extra-bytes invalid ModuleHashes payloads
    let mut valid_hashes = Vec::new();
    valid_hashes.extend_from_slice(&hash_algo.to_be_bytes());
    valid_hashes.extend_from_slice(&1u16.to_be_bytes());
    valid_hashes.extend_from_slice(&hash_mod.to_be_bytes());
    valid_hashes.extend_from_slice(&2u16.to_be_bytes());
    valid_hashes.extend_from_slice(&[0xAB, 0xCD]);

    let m1_name = cp.add_utf8("defMethod").unwrap();
    let m1_desc = cp.add_utf8("(Ljava/lang/Object;)V").unwrap();
    let m1_sig = cp
        .add_utf8("<T:Ljava/lang/Number;:Ljava/io/Serializable;U:Ljava/lang/Object;>(Ldemo/Outer<TT;>.Inner<*+Ljava/lang/Number;-Ljava/lang/Integer;>;)V^Ljava/io/IOException;^Ljava/sql/SQLException;")
        .unwrap();
    let m2_name = cp.add_utf8("rawThrows").unwrap();
    let m2_desc = cp.add_utf8("()V").unwrap();
    let m3_name = cp.add_utf8("badDesc").unwrap();
    let m3_desc = cp.add_utf8("NOT_A_VALID_DESC").unwrap();
    let clinit_name = cp.add_utf8("<clinit>").unwrap();
    let class_sig = cp
        .add_utf8(
            "<A:Ljava/lang/Object;>Ljava/lang/Object;Ljava/io/Serializable;Ljava/lang/Cloneable;",
        )
        .unwrap();

    let iface_cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp.clone(),
        access_flags: ClassAccessFlags::PUBLIC
            | ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT
            | ClassAccessFlags::ANNOTATION
            | ClassAccessFlags::SYNTHETIC
            | ClassAccessFlags::ENUM,
        this_class,
        super_class: 0,
        interfaces: vec![iface1, iface2],
        fields: vec![],
        methods: vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m1_name,
                descriptor_index: m1_desc,
                attributes: vec![
                    Attribute::Signature {
                        name_index: sig_attr_name,
                        signature_index: m1_sig,
                    },
                    Attribute::Exceptions {
                        name_index: exc_attr_name,
                        exception_indexes: vec![exc1, exc2],
                    },
                    Attribute::RuntimeInvisibleAnnotations {
                        name_index: inv_ann_name,
                        annotations: vec![fallback_ann.clone()],
                    },
                    Attribute::RuntimeInvisibleParameterAnnotations {
                        name_index: inv_param_ann_name,
                        parameter_annotations: vec![ParameterAnnotation {
                            annotations: vec![fallback_ann],
                        }],
                    },
                    Attribute::RuntimeInvisibleTypeAnnotations {
                        name_index: inv_type_ann_name,
                        type_annotations,
                    },
                ],
            },
            Method {
                access_flags: MethodAccessFlags::PRIVATE
                    | MethodAccessFlags::STATIC
                    | MethodAccessFlags::FINAL
                    | MethodAccessFlags::SYNCHRONIZED
                    | MethodAccessFlags::NATIVE
                    | MethodAccessFlags::BRIDGE
                    | MethodAccessFlags::SYNTHETIC,
                name_index: m2_name,
                descriptor_index: m2_desc,
                attributes: vec![Attribute::Exceptions {
                    name_index: exc_attr_name,
                    exception_indexes: vec![exc1, exc2],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PROTECTED | MethodAccessFlags::ABSTRACT,
                name_index: m3_name,
                descriptor_index: m3_desc,
                attributes: vec![],
            },
            Method {
                access_flags: MethodAccessFlags::empty(),
                name_index: clinit_name,
                descriptor_index: m2_desc,
                attributes: vec![],
            },
        ],
        attributes: vec![
            Attribute::Signature {
                name_index: sig_attr_name,
                signature_index: class_sig,
            },
            Attribute::EnclosingMethod {
                name_index: em_attr_name,
                class_index: iface1,
                method_index: 0,
            },
            Attribute::InnerClasses {
                name_index: ic_attr_name,
                classes: vec![
                    InnerClass {
                        class_info_index: this_class,
                        outer_class_info_index: 0,
                        name_index: 0,
                        access_flags: NestedClassAccessFlags::PRIVATE
                            | NestedClassAccessFlags::PROTECTED
                            | NestedClassAccessFlags::ABSTRACT,
                    },
                    InnerClass {
                        class_info_index: iface1,
                        outer_class_info_index: 0,
                        name_index: 0,
                        access_flags: NestedClassAccessFlags::INTERFACE
                            | NestedClassAccessFlags::ABSTRACT,
                    },
                ],
            },
            Attribute::Unknown {
                name_index: mod_target_name,
                info: target_platform.to_be_bytes().to_vec(),
            },
            Attribute::Unknown {
                name_index: mod_res_name,
                info: 0x000Fu16.to_be_bytes().to_vec(),
            },
            Attribute::Unknown {
                name_index: mod_res_name,
                info: 0x0000u16.to_be_bytes().to_vec(),
            },
            Attribute::Unknown {
                name_index: mod_hashes_name,
                info: valid_hashes,
            },
            Attribute::Unknown {
                name_index: mod_hashes_name,
                info: vec![0x00],
            },
            Attribute::Unknown {
                name_index: mod_hashes_name,
                info: vec![0x00, 0x01],
            },
            Attribute::Unknown {
                name_index: mod_hashes_name,
                info: vec![0x00, 0x01, 0x00, 0x01],
            },
            Attribute::Unknown {
                name_index: mod_hashes_name,
                info: vec![0x00, 0x01, 0x00, 0x01, 0x00, 0x01],
            },
            Attribute::Unknown {
                name_index: mod_hashes_name,
                info: vec![0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x00, 0x05, 0xAA],
            },
            Attribute::Unknown {
                name_index: mod_hashes_name,
                info: vec![0x00, 0x01, 0x00, 0x00, 0xFF],
            },
        ],
        code_source_url: None,
    };

    let v_out = format_class_file(
        &iface_cf,
        &Options::verbose().with_visibility(Visibility::Private),
    )
    .unwrap();
    for expected in [
        "public interface demo.Api<A extends java.lang.Object> extends java.io.Serializable, java.lang.Cloneable",
        "public default <T extends java.lang.Number & java.io.Serializable, U extends java.lang.Object> void defMethod(demo.Outer<T>.Inner<?, ? extends java.lang.Number, ? super java.lang.Integer>) throws java.io.IOException, java.sql.SQLException;",
        "private static final synchronized native void rawThrows() throws java.io.IOException, java.sql.SQLException;",
        "protected abstract badDescNOT_A_VALID_DESC;",
        "static {};",
        "ACC_INTERFACE, ACC_ABSTRACT, ACC_SYNTHETIC, ACC_ANNOTATION, ACC_ENUM",
        "ACC_BRIDGE",
        "RuntimeInvisibleAnnotations:",
        "RuntimeInvisibleParameterAnnotations:",
        "RuntimeInvisibleTypeAnnotations:",
        "CLASS_TYPE_PARAMETER, param_index=0, location=[UNKNOWN(99)]",
        "METHOD_TYPE_PARAMETER, param_index=1",
        "CLASS_EXTENDS, type_index=0",
        "CLASS_TYPE_PARAMETER_BOUND, param_index=0, bound_index=1",
        "METHOD_TYPE_PARAMETER_BOUND, param_index=0, bound_index=0",
        "FIELD",
        "METHOD_RETURN",
        "METHOD_RECEIVER",
        "METHOD_FORMAL_PARAMETER, param_index=0",
        "THROWS, type_index=0",
        "RESOURCE_VARIABLE",
        "INSTANCEOF, offset=1",
        "CONSTRUCTOR_REFERENCE, offset=2",
        "METHOD_REFERENCE, offset=3",
        "CONSTRUCTOR_INVOCATION_TYPE_ARGUMENT, offset=4, type_index=0",
        "METHOD_INVOCATION_TYPE_ARGUMENT, offset=5, type_index=1",
        "CONSTRUCTOR_REFERENCE_TYPE_ARGUMENT, offset=6, type_index=0",
        "METHOD_REFERENCE_TYPE_ARGUMENT, offset=7, type_index=0",
        "UNKNOWN",
        "ModuleTarget:",
        "// linux-amd64",
        "DO_NOT_RESOLVE_BY_DEFAULT WARN_DEPRECATED WARN_DEPRECATED_FOR_REMOVAL WARN_INCUBATING",
        "ModuleHashes:",
        "hash: [abcd]",
        "ModuleHashes: length = 0x1 (unknown attribute)",
        "// java.io.Serializable",
        "private protected abstract",
    ] {
        assert!(
            v_out.contains(expected),
            "missing `{expected}` in:\n{v_out}"
        );
    }

    // Non-verbose omits `extends java.lang.Object` on unbounded type params
    let non_v = format_class_file(
        &iface_cf,
        &Options::new().with_visibility(Visibility::Protected),
    )
    .unwrap();
    assert!(non_v.contains(
        "public interface demo.Api<A> extends java.io.Serializable, java.lang.Cloneable"
    ));
    assert!(!non_v.contains("rawThrows"));

    // Raw interface without Signature + raw abstract class extending non-Object
    let raw_iface = ClassFile {
        version: JAVA_25,
        constant_pool: cp.clone(),
        access_flags: ClassAccessFlags::PUBLIC
            | ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT,
        this_class,
        super_class: 0,
        interfaces: vec![iface1, iface2],
        ..ClassFile::default()
    };
    let raw_iface_out = format_class_file(&raw_iface, &Options::default()).unwrap();
    assert!(
        raw_iface_out
            .contains("public interface demo.Api extends java.io.Serializable,java.lang.Cloneable")
    );

    let raw_abs_class = ClassFile {
        version: JAVA_25,
        constant_pool: cp.clone(),
        access_flags: ClassAccessFlags::ABSTRACT,
        this_class,
        super_class: iface1,
        interfaces: vec![iface1, iface2],
        ..ClassFile::default()
    };
    let raw_abs_out = format_class_file(&raw_abs_class, &Options::default()).unwrap();
    assert!(
        raw_abs_out.contains(
            "abstract class demo.Api extends java.io.Serializable implements java.io.Serializable,java.lang.Cloneable"
        )
    );

    // Module flags (SYNTHETIC/MANDATED) and module classfile without Module attribute fallback
    let mod_no_attr = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        ..ClassFile::default()
    };
    let mod_no_attr_out = format_class_file(&mod_no_attr, &Options::default()).unwrap();
    assert!(mod_no_attr_out.contains("module demo.Api {"));

    let mut mcp = ConstantPool::default();
    let mthis = mcp.add_class("module-info").unwrap();
    let mname = mcp.add_module("demo.mod").unwrap();
    let rmod = mcp.add_module("java.base").unwrap();
    let mpkg = mcp.add_package("demo/p").unwrap();
    let mattr = mcp.add_utf8("Module").unwrap();
    let flagged_mod = ClassFile {
        version: JAVA_25,
        constant_pool: mcp,
        access_flags: ClassAccessFlags::MODULE,
        this_class: mthis,
        attributes: vec![Attribute::Module {
            name_index: mattr,
            module: Box::new(ModuleAttribute {
                module_name_index: mname,
                flags: ModuleAccessFlags::SYNTHETIC | ModuleAccessFlags::MANDATED,
                version_index: 0,
                requires: vec![Requires {
                    index: rmod,
                    flags: RequiresFlags::STATIC_PHASE | RequiresFlags::SYNTHETIC,
                    version_index: 0,
                }],
                exports: vec![Exports {
                    index: mpkg,
                    flags: ExportsFlags::SYNTHETIC | ExportsFlags::MANDATED,
                    to_index: vec![],
                }],
                opens: vec![Opens {
                    index: mpkg,
                    flags: OpensFlags::SYNTHETIC | OpensFlags::MANDATED,
                    to_index: vec![rmod],
                }],
                uses: vec![],
                provides: vec![],
            }),
        }],
        ..ClassFile::default()
    };
    let fm_def = format_class_file(&flagged_mod, &Options::default()).unwrap();
    assert!(fm_def.contains("requires static java.base;"));
    let fm_v = format_class_file(&flagged_mod, &Options::verbose()).unwrap();
    assert!(fm_v.contains("ACC_SYNTHETIC"));
    assert!(fm_v.contains("ACC_MANDATED"));
    assert!(fm_v.contains("ACC_STATIC_PHASE"));
    assert!(fm_v.contains("#0"));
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
    let min_bytes = include_bytes!("../../classes/Minimum.class");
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
    let min_bytes = include_bytes!("../../classes/Minimum.class");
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

    let min_bytes = include_bytes!("../../classes/Minimum.class");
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
