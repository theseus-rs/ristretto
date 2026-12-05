use ristretto_classfile::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, ArrayType, Attribute, BootstrapMethod,
    ExceptionTableEntry, Exports, ExportsFlags, InnerClass, Instruction, LineNumber,
    LocalVariableTable, LocalVariableTarget, LocalVariableTypeTable, LookupSwitch, MethodParameter,
    MethodParameterAccessFlags, ModuleAccessFlags, ModuleAttribute, NestedClassAccessFlags, Opens,
    OpensFlags, ParameterAnnotation, Record, Requires, RequiresFlags, StackFrame, TableSwitch,
    TargetPath, TargetType, TypeAnnotation, VerificationType,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Constant, ConstantPool, JAVA_25, Method, MethodAccessFlags,
    ReferenceKind,
};
use ristretto_javap::{Options, Visibility, format_class_file};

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
