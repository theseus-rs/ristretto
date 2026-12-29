use super::kind::{
    VERSION_45_3, VERSION_49_0, VERSION_50_0, VERSION_51_0, VERSION_52_0, VERSION_53_0,
    VERSION_55_0, VERSION_60_0, VERSION_61_0,
};
use super::{Attribute, ModuleAttribute};
use crate::JAVA_1_0_2;
use crate::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, BootstrapMethod, ExceptionTableEntry,
    Exports, ExportsFlags, InnerClass, Instruction, LineNumber, LocalVariableTable,
    LocalVariableTypeTable, LookupSwitch, MethodParameter, MethodParameterAccessFlags,
    ModuleAccessFlags, NestedClassAccessFlags, Opens, OpensFlags, ParameterAnnotation, Provides,
    Record, Requires, RequiresFlags, StackFrame, TableSwitch, TargetPath, TargetType,
    TypeAnnotation, VerificationType,
};
use crate::byte_reader::ByteReader;
use crate::constant_pool::ConstantPool;
use crate::error::Error::InvalidAttributeNameIndex;
use crate::error::Result;
use crate::version::Version;
use indoc::indoc;

const VERSION_45_0: Version = JAVA_1_0_2;

#[test]
fn module_payload_does_not_determine_attribute_size() {
    assert!(size_of::<Attribute>() < size_of::<ModuleAttribute>());
}

#[test]
fn test_invalid_attribute_name_index_error() {
    let expected_bytes = [0, 1, 0, 0, 0, 0];

    assert_eq!(
        Err(InvalidAttributeNameIndex(1)),
        Attribute::from_bytes(
            &ConstantPool::default(),
            &mut ByteReader::new(&expected_bytes)
        )
    );
}

fn test_invalid_attribute_from_bytes_error(attribute: &str) -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    constant_pool.add_utf8(attribute)?;
    let expected_bytes = [0, 1, 0, 0, 0, 64];

    assert_eq!(
        Err(crate::Error::UnexpectedEof),
        Attribute::from_bytes(&constant_pool, &mut ByteReader::new(&expected_bytes))
    );
    Ok(())
}

fn test_attribute(
    attribute: &Attribute,
    expected_bytes: &[u8],
    supported_versions: Version,
) -> Result<()> {
    let name = attribute.name();
    let mut constant_pool = ConstantPool::default();
    constant_pool.add_utf8(name)?;

    assert!(attribute.valid_for_version(&supported_versions));
    assert!(!attribute.valid_for_version(&VERSION_45_0));

    let mut bytes = Vec::new();
    attribute.to_bytes(&mut bytes)?;
    assert_eq!(expected_bytes, &*bytes);
    let mut reader = ByteReader::new(expected_bytes);
    assert_eq!(
        *attribute,
        Attribute::from_bytes(&constant_pool, &mut reader)?
    );
    Ok(())
}

#[test]
fn test_constant_value_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("ConstantValue")
}

#[test]
fn test_constant_value() -> Result<()> {
    let attribute = Attribute::ConstantValue {
        name_index: 1,
        constant_value_index: 42,
    };
    let expected_bytes = [0, 1, 0, 0, 0, 2, 0, 42];

    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[expect(clippy::too_many_lines)]
#[test]
fn test_code() -> Result<()> {
    let constant = Attribute::Unknown {
        name_index: 2,
        info: vec![0, 42],
    };
    let line_number_table = Attribute::LineNumberTable {
        name_index: 3,
        line_numbers: vec![LineNumber {
            start_pc: 0,
            line_number: 1,
        }],
    };
    let frames = vec![
        StackFrame::SameFrame { frame_type: 0 },
        StackFrame::SameLocals1StackItemFrame {
            frame_type: 65,
            stack: [VerificationType::Null],
        },
        StackFrame::SameLocals1StackItemFrameExtended {
            frame_type: 247,
            offset_delta: 0,
            stack: [VerificationType::Null],
        },
        StackFrame::ChopFrame {
            frame_type: 248,
            offset_delta: 0,
        },
        StackFrame::SameFrameExtended {
            frame_type: 251,
            offset_delta: 0,
        },
        StackFrame::AppendFrame {
            frame_type: 252,
            offset_delta: 0,
            locals: vec![VerificationType::Null],
        },
        StackFrame::FullFrame {
            frame_type: 255,
            offset_delta: 0,
            locals: vec![VerificationType::Null],
            stack: vec![VerificationType::Integer],
        },
    ];
    let stack_map_table = Attribute::StackMapTable {
        name_index: 4,
        frames,
    };
    let exception_table_entry = ExceptionTableEntry {
        range_pc: 0..1,
        handler_pc: 0,
        catch_type: 4,
    };
    let attribute = Attribute::Code {
        name_index: 1,
        max_stack: 2,
        max_locals: 3,
        code: vec![
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Return,
        ],
        exception_table: vec![exception_table_entry],
        attributes: vec![
            constant.clone(),
            line_number_table.clone(),
            stack_map_table.clone(),
        ],
    };
    let expected_bytes = [
        0, 1, 0, 0, 0, 83, 0, 2, 0, 3, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 177, 0, 1, 0, 0, 0, 1,
        0, 0, 0, 4, 0, 3, 0, 2, 0, 0, 0, 2, 0, 42, 0, 3, 0, 0, 0, 6, 0, 1, 0, 0, 0, 1, 0, 4, 0, 0,
        0, 28, 0, 7, 0, 65, 5, 247, 0, 0, 5, 248, 0, 0, 251, 0, 0, 252, 0, 0, 5, 255, 0, 0, 0, 1,
        5, 0, 1, 1,
    ];
    let expected = indoc! {"\
        Code:
          stack=2, locals=3
             0: nop
             1: nop
             2: nop
             3: nop
             4: nop
             5: nop
             6: nop
             7: nop
             8: return
          [ExceptionTableEntry { range_pc: 0..1, handler_pc: 0, catch_type: 4 }]
          Unknown { name_index: 2, info: [0, 42] }
          LineNumberTable:
            line 1: 0
          StackMapTable: number_of_entries = 7
            frame_type = 0 /* same */
            frame_type = 65 /* same_locals_1_stack_item */
              stack = [ null ]
            frame_type = 247 /* same_locals_1_stack_item_frame_extended */
              offset_delta = 0
              stack = [ null ]
            frame_type = 248 /* chop */
              offset_delta = 0
            frame_type = 251 /* same_frame_extended */
              offset_delta = 0
            frame_type = 252 /* append */
              offset_delta = 0
              locals = [ null ]
            frame_type = 255 /* full_frame */
              offset_delta = 0
              locals = [ null ]
              stack = [ int ]
    "};

    assert_eq!(expected, attribute.to_string());

    let mut constant_pool = ConstantPool::default();
    constant_pool.add_utf8(attribute.name())?;
    constant_pool.add_utf8(constant.name())?;
    constant_pool.add_utf8(line_number_table.name())?;
    constant_pool.add_utf8(stack_map_table.name())?;

    assert!(attribute.valid_for_version(&VERSION_50_0)); // Update to VERSION_50_0 since StackMapTable requires it
    assert!(!attribute.valid_for_version(&VERSION_45_0));

    let mut bytes = Vec::new();
    attribute.to_bytes(&mut bytes)?;
    assert_eq!(expected_bytes, &*bytes);
    let mut reader = ByteReader::new(&expected_bytes);

    let code_attribute = Attribute::from_bytes(&constant_pool, &mut reader)?;
    assert_eq!(attribute, code_attribute);
    Ok(())
}

#[test]
fn test_code_disassembly_resolves_signed_branches() -> Result<()> {
    let short_branches: [fn(i16) -> Instruction; 18] = [
        Instruction::Ifeq,
        Instruction::Ifne,
        Instruction::Iflt,
        Instruction::Ifge,
        Instruction::Ifgt,
        Instruction::Ifle,
        Instruction::If_icmpeq,
        Instruction::If_icmpne,
        Instruction::If_icmplt,
        Instruction::If_icmpge,
        Instruction::If_icmpgt,
        Instruction::If_icmple,
        Instruction::If_acmpeq,
        Instruction::If_acmpne,
        Instruction::Goto,
        Instruction::Jsr,
        Instruction::Ifnull,
        Instruction::Ifnonnull,
    ];
    let mut branches = Vec::new();
    for constructor in short_branches {
        for offset in [-3, 3, i16::MIN, i16::MAX] {
            branches.push((constructor(offset), i64::from(offset)));
        }
    }
    for constructor in [Instruction::Goto_w, Instruction::Jsr_w] {
        for offset in [-3, 5, i32::MIN, i32::MAX] {
            branches.push((constructor(offset), i64::from(offset)));
        }
    }
    for (branch, offset) in branches {
        let mnemonic = branch.to_string();
        let (mnemonic, _) = mnemonic.split_once(' ').expect("branch operand");
        let attribute = Attribute::Code {
            name_index: 1,
            max_stack: 1,
            max_locals: 1,
            code: vec![
                Instruction::Bipush(0),
                Instruction::Pop,
                branch,
                Instruction::Return,
            ],
            exception_table: vec![],
            attributes: vec![],
        };
        let mut before = Vec::new();
        attribute.to_bytes(&mut before)?;
        let display = attribute.to_string();
        assert!(
            display.contains(&format!("     3: {mnemonic:<13} {}", 3 + offset)),
            "{display}"
        );
        let mut after = Vec::new();
        attribute.to_bytes(&mut after)?;
        assert_eq!(before, after);
    }
    Ok(())
}

#[test]
fn test_code_to_string_tableswitch_offsets() {
    let attribute = Attribute::Code {
        name_index: 1,
        max_stack: 1,
        max_locals: 1,
        code: vec![
            Instruction::Bipush(0),
            Instruction::Pop,
            Instruction::Tableswitch(Box::new(TableSwitch {
                default: 23,
                low: 3,
                high: 4,
                offsets: vec![-3, 21],
            })),
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Return,
        ],
        exception_table: vec![],
        attributes: vec![],
    };
    assert_eq!(
        indoc! {"
        Code:
          stack=1, locals=1
             0: bipush        0
             2: pop
             3: tableswitch   { // 3 to 4
                           3: 0
                           4: 24
                     default: 26
                }
            24: nop
            25: nop
            26: return
    "},
        attribute.to_string()
    );
}

#[test]
fn test_code_to_string_lookupswitch_offsets() {
    let attribute = Attribute::Code {
        name_index: 1,
        max_stack: 1,
        max_locals: 1,
        code: vec![
            Instruction::Bipush(0),
            Instruction::Pop,
            Instruction::Lookupswitch(Box::new(LookupSwitch {
                default: 27,
                pairs: [(7, -3), (9, 25)].into_iter().collect(),
            })),
            Instruction::Nop,
            Instruction::Nop,
            Instruction::Return,
        ],
        exception_table: vec![],
        attributes: vec![],
    };
    assert_eq!(
        indoc! {"
        Code:
          stack=1, locals=1
             0: bipush        0
             2: pop
             3: lookupswitch  { // 2
                           7: 0
                           9: 28
                     default: 30
                }
            28: nop
            29: nop
            30: return
    "},
        attribute.to_string()
    );
}

#[test]
fn test_stack_map_table() -> Result<()> {
    let attribute = Attribute::StackMapTable {
        name_index: 1,
        frames: vec![StackFrame::SameFrame { frame_type: 0 }],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 3, 0, 1, 0];

    assert_eq!(
        indoc! {"
            StackMapTable: number_of_entries = 1
              frame_type = 0 /* same */
        "},
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_50_0)
}

#[test]
fn test_exceptions() -> Result<()> {
    let attribute = Attribute::Exceptions {
        name_index: 1,
        exception_indexes: vec![42],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 4, 0, 1, 0, 42];

    assert_eq!(
        "Exceptions { name_index: 1, exception_indexes: [42] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[test]
fn test_inner_classes() -> Result<()> {
    let inner_class = InnerClass {
        class_info_index: 1,
        outer_class_info_index: 2,
        name_index: 3,
        access_flags: NestedClassAccessFlags::PUBLIC,
    };
    let attribute = Attribute::InnerClasses {
        name_index: 1,
        classes: vec![inner_class],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 10, 0, 1, 0, 1, 0, 2, 0, 3, 0, 1];

    assert_eq!(
        "InnerClasses { name_index: 1, classes: [InnerClass { class_info_index: 1, outer_class_info_index: 2, name_index: 3, access_flags: NestedClassAccessFlags(PUBLIC) }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[test]
fn test_enclosing_method_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("EnclosingMethod")
}

#[test]
fn test_enclosing_method() -> Result<()> {
    let attribute = Attribute::EnclosingMethod {
        name_index: 1,
        class_index: 42,
        method_index: 3,
    };
    let expected_bytes = [0, 1, 0, 0, 0, 4, 0, 42, 0, 3];

    assert_eq!(
        "EnclosingMethod { name_index: 1, class_index: 42, method_index: 3 }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_synthetic_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("Synthetic")
}

#[test]
fn test_synthetic() -> Result<()> {
    let attribute = Attribute::Synthetic { name_index: 1 };
    let expected_bytes = [0, 1, 0, 0, 0, 0];

    assert_eq!("Synthetic { name_index: 1 }", attribute.to_string());
    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[test]
fn test_signature_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("Signature")
}

#[test]
fn test_signature() -> Result<()> {
    let attribute = Attribute::Signature {
        name_index: 1,
        signature_index: 42,
    };
    let expected_bytes = [0, 1, 0, 0, 0, 2, 0, 42];

    assert_eq!(
        "Signature { name_index: 1, signature_index: 42 }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_source_file_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("SourceFile")
}

#[test]
fn test_source_file() -> Result<()> {
    let attribute = Attribute::SourceFile {
        name_index: 1,
        source_file_index: 42,
    };
    let expected_bytes = [0, 1, 0, 0, 0, 2, 0, 42];

    assert_eq!(
        "SourceFile { name_index: 1, source_file_index: 42 }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[test]
fn test_source_debug_extension() -> Result<()> {
    let attribute = Attribute::SourceDebugExtension {
        name_index: 1,
        debug_extension: "foo".to_string(),
    };
    let expected_bytes = [0, 1, 0, 0, 0, 3, 102, 111, 111];

    assert_eq!(
        "SourceDebugExtension { name_index: 1, debug_extension: \"foo\" }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_line_number_table() -> Result<()> {
    let attribute = Attribute::LineNumberTable {
        name_index: 1,
        line_numbers: vec![LineNumber {
            start_pc: 2,
            line_number: 42,
        }],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 6, 0, 1, 0, 2, 0, 42];
    let expected = "LineNumberTable { name_index: 1, line_numbers: [LineNumber { start_pc: 2, line_number: 42 }] }";

    assert_eq!(expected, attribute.to_string());
    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[test]
fn test_locale_variable_table() -> Result<()> {
    let variable = LocalVariableTable {
        start_pc: 1,
        length: 2,
        name_index: 3,
        descriptor_index: 4,
        index: 5,
    };
    let attribute = Attribute::LocalVariableTable {
        name_index: 1,
        variables: vec![variable],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 12, 0, 1, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5];

    assert_eq!(
        "LocalVariableTable { name_index: 1, variables: [LocalVariableTable { start_pc: 1, length: 2, name_index: 3, descriptor_index: 4, index: 5 }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_local_variable_type_table() -> Result<()> {
    let variable_type = LocalVariableTypeTable {
        start_pc: 1,
        length: 2,
        name_index: 3,
        signature_index: 4,
        index: 5,
    };
    let attribute = Attribute::LocalVariableTypeTable {
        name_index: 1,
        variable_types: vec![variable_type],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 12, 0, 1, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5];

    assert_eq!(
        "LocalVariableTypeTable { name_index: 1, variable_types: [LocalVariableTypeTable { start_pc: 1, length: 2, name_index: 3, signature_index: 4, index: 5 }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_deprecated_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("Deprecated")
}

#[test]
fn test_deprecated() -> Result<()> {
    let attribute = Attribute::Deprecated { name_index: 1 };
    let expected_bytes = [0, 1, 0, 0, 0, 0];

    assert_eq!("Deprecated { name_index: 1 }", attribute.to_string());
    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[test]
fn test_runtime_visible_annotations() -> Result<()> {
    let attribute = Attribute::RuntimeVisibleAnnotations {
        name_index: 1,
        annotations: vec![Annotation {
            type_index: 1,
            elements: vec![AnnotationValuePair {
                name_index: 3,
                value: AnnotationElement::Byte {
                    const_value_index: 42,
                },
            }],
        }],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 11, 0, 1, 0, 1, 0, 1, 0, 3, 66, 0, 42];

    assert_eq!(
        "RuntimeVisibleAnnotations { name_index: 1, annotations: [Annotation { type_index: 1, elements: [AnnotationValuePair { name_index: 3, value: Byte { const_value_index: 42 } }] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_runtime_invisible_annotations() -> Result<()> {
    let attribute = Attribute::RuntimeInvisibleAnnotations {
        name_index: 1,
        annotations: vec![Annotation {
            type_index: 1,
            elements: vec![AnnotationValuePair {
                name_index: 3,
                value: AnnotationElement::Byte {
                    const_value_index: 42,
                },
            }],
        }],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 11, 0, 1, 0, 1, 0, 1, 0, 3, 66, 0, 42];

    assert_eq!(
        "RuntimeInvisibleAnnotations { name_index: 1, annotations: [Annotation { type_index: 1, elements: [AnnotationValuePair { name_index: 3, value: Byte { const_value_index: 42 } }] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_runtime_visible_parameter_annotations() -> Result<()> {
    let annotation_value_pair = AnnotationValuePair {
        name_index: 1,
        value: AnnotationElement::Byte {
            const_value_index: 42,
        },
    };
    let annotation = Annotation {
        type_index: 3,
        elements: vec![annotation_value_pair],
    };
    let parameter_annotation = ParameterAnnotation {
        annotations: vec![annotation],
    };
    let attribute = Attribute::RuntimeVisibleParameterAnnotations {
        name_index: 1,
        parameter_annotations: vec![parameter_annotation],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 12, 1, 0, 1, 0, 3, 0, 1, 0, 1, 66, 0, 42];

    assert_eq!(
        "RuntimeVisibleParameterAnnotations { name_index: 1, parameter_annotations: [ParameterAnnotation { annotations: [Annotation { type_index: 3, elements: [AnnotationValuePair { name_index: 1, value: Byte { const_value_index: 42 } }] }] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_runtime_invisible_parameter_annotations() -> Result<()> {
    let annotation_value_pair = AnnotationValuePair {
        name_index: 1,
        value: AnnotationElement::Byte {
            const_value_index: 42,
        },
    };
    let annotation = Annotation {
        type_index: 3,
        elements: vec![annotation_value_pair],
    };
    let parameter_annotation = ParameterAnnotation {
        annotations: vec![annotation],
    };
    let attribute = Attribute::RuntimeInvisibleParameterAnnotations {
        name_index: 1,
        parameter_annotations: vec![parameter_annotation],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 12, 1, 0, 1, 0, 3, 0, 1, 0, 1, 66, 0, 42];

    assert_eq!(
        "RuntimeInvisibleParameterAnnotations { name_index: 1, parameter_annotations: [ParameterAnnotation { annotations: [Annotation { type_index: 3, elements: [AnnotationValuePair { name_index: 1, value: Byte { const_value_index: 42 } }] }] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_runtime_visible_type_annotations() -> Result<()> {
    let element = AnnotationValuePair {
        name_index: 1,
        value: AnnotationElement::Byte {
            const_value_index: 42,
        },
    };
    let type_annotation = TypeAnnotation {
        target_type: TargetType::Empty { target_type: 19 },
        type_path: vec![TargetPath {
            type_path_kind: 3,
            type_argument_index: 2,
        }],
        type_index: 42,
        elements: vec![element],
    };
    let attribute = Attribute::RuntimeVisibleTypeAnnotations {
        name_index: 1,
        type_annotations: vec![type_annotation],
    };
    let expected_bytes = [
        0, 1, 0, 0, 0, 15, 0, 1, 19, 1, 3, 2, 0, 42, 0, 1, 0, 1, 66, 0, 42,
    ];

    assert_eq!(
        "RuntimeVisibleTypeAnnotations { name_index: 1, type_annotations: [TypeAnnotation { target_type: Empty { target_type: 19 }, type_path: [TargetPath { type_path_kind: 3, type_argument_index: 2 }], type_index: 42, elements: [AnnotationValuePair { name_index: 1, value: Byte { const_value_index: 42 } }] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_52_0)
}

#[test]
fn test_runtime_invisible_type_annotations() -> Result<()> {
    let element = AnnotationValuePair {
        name_index: 1,
        value: AnnotationElement::Byte {
            const_value_index: 42,
        },
    };
    let type_annotation = TypeAnnotation {
        target_type: TargetType::Empty { target_type: 19 },
        type_path: vec![TargetPath {
            type_path_kind: 3,
            type_argument_index: 2,
        }],
        type_index: 42,
        elements: vec![element],
    };
    let attribute = Attribute::RuntimeInvisibleTypeAnnotations {
        name_index: 1,
        type_annotations: vec![type_annotation],
    };
    let expected_bytes = [
        0, 1, 0, 0, 0, 15, 0, 1, 19, 1, 3, 2, 0, 42, 0, 1, 0, 1, 66, 0, 42,
    ];

    assert_eq!(
        "RuntimeInvisibleTypeAnnotations { name_index: 1, type_annotations: [TypeAnnotation { target_type: Empty { target_type: 19 }, type_path: [TargetPath { type_path_kind: 3, type_argument_index: 2 }], type_index: 42, elements: [AnnotationValuePair { name_index: 1, value: Byte { const_value_index: 42 } }] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_52_0)
}

#[test]
fn test_annotation_default() -> Result<()> {
    let attribute = Attribute::AnnotationDefault {
        name_index: 1,
        element: AnnotationElement::Byte {
            const_value_index: 42,
        },
    };
    let expected_bytes = [0, 1, 0, 0, 0, 3, 66, 0, 42];

    assert_eq!(
        "AnnotationDefault { name_index: 1, element: Byte { const_value_index: 42 } }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_49_0)
}

#[test]
fn test_bootstrap_methods() -> Result<()> {
    let method = BootstrapMethod {
        bootstrap_method_ref: 3,
        arguments: vec![42],
    };
    let attribute = Attribute::BootstrapMethods {
        name_index: 1,
        methods: vec![method],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 8, 0, 1, 0, 3, 0, 1, 0, 42];

    assert_eq!(
        "BootstrapMethods { name_index: 1, methods: [BootstrapMethod { bootstrap_method_ref: 3, arguments: [42] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_51_0)
}

#[test]
fn test_method_parameters() -> Result<()> {
    let parameter = MethodParameter {
        name_index: 2,
        access_flags: MethodParameterAccessFlags::FINAL,
    };
    let attribute = Attribute::MethodParameters {
        name_index: 1,
        parameters: vec![parameter],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 5, 1, 0, 2, 0, 16];

    assert_eq!(
        "MethodParameters { name_index: 1, parameters: [MethodParameter { name_index: 2, access_flags: MethodParameterAccessFlags(FINAL) }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_52_0)
}

#[test]
fn test_module() -> Result<()> {
    let attribute = Attribute::Module {
        name_index: 1,
        module: Box::new(ModuleAttribute {
            module_name_index: 2,
            flags: ModuleAccessFlags::OPEN,
            version_index: 4,
            requires: vec![Requires {
                index: 5,
                flags: RequiresFlags::MANDATED,
                version_index: 7,
            }],
            exports: vec![Exports {
                index: 8,
                flags: ExportsFlags::MANDATED,
                to_index: vec![10],
            }],
            opens: vec![Opens {
                index: 11,
                flags: OpensFlags::MANDATED,
                to_index: vec![13],
            }],
            uses: vec![14],
            provides: vec![Provides {
                index: 15,
                with_index: vec![16],
            }],
        }),
    };
    let expected_bytes = [
        0, 1, 0, 0, 0, 46, 0, 2, 0, 32, 0, 4, 0, 1, 0, 5, 128, 0, 0, 7, 0, 1, 0, 8, 128, 0, 0, 1,
        0, 10, 0, 1, 0, 11, 128, 0, 0, 1, 0, 13, 0, 1, 0, 14, 0, 1, 0, 15, 0, 1, 0, 16,
    ];

    assert_eq!(
        "Module { name_index: 1, module_name_index: 2, flags: ModuleAccessFlags(OPEN), version_index: 4, requires: [Requires { index: 5, flags: RequiresFlags(MANDATED), version_index: 7 }], exports: [Exports { index: 8, flags: ExportsFlags(MANDATED), to_index: [10] }], opens: [Opens { index: 11, flags: OpensFlags(MANDATED), to_index: [13] }], uses: [14], provides: [Provides { index: 15, with_index: [16] }] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_53_0)
}

#[test]
fn test_module_packages() -> Result<()> {
    let attribute = Attribute::ModulePackages {
        name_index: 1,
        package_indexes: vec![42],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 4, 0, 1, 0, 42];

    assert_eq!(
        "ModulePackages { name_index: 1, package_indexes: [42] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_53_0)
}

#[test]
fn test_module_main_class_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("ModuleMainClass")
}

#[test]
fn test_module_main_class() -> Result<()> {
    let attribute = Attribute::ModuleMainClass {
        name_index: 1,
        main_class_index: 42,
    };
    let expected_bytes = [0, 1, 0, 0, 0, 2, 0, 42];

    assert_eq!(
        "ModuleMainClass { name_index: 1, main_class_index: 42 }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_53_0)
}

#[test]
fn test_nest_host_from_bytes_error() -> Result<()> {
    test_invalid_attribute_from_bytes_error("NestHost")
}

#[test]
fn test_nest_host() -> Result<()> {
    let attribute = Attribute::NestHost {
        name_index: 1,
        host_class_index: 42,
    };
    let expected_bytes = [0, 1, 0, 0, 0, 2, 0, 42];

    assert_eq!(
        "NestHost { name_index: 1, host_class_index: 42 }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_55_0)
}

#[test]
fn test_nest_members() -> Result<()> {
    let attribute = Attribute::NestMembers {
        name_index: 1,
        class_indexes: vec![42],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 4, 0, 1, 0, 42];

    assert_eq!(
        "NestMembers { name_index: 1, class_indexes: [42] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_55_0)
}

#[test]
fn test_record() -> Result<()> {
    let constant = Attribute::Unknown {
        name_index: 1,
        info: vec![0, 42],
    };
    let record = Record {
        name_index: 2,
        descriptor_index: 3,
        attributes: vec![constant.clone()],
    };
    let attribute = Attribute::Record {
        name_index: 4,
        records: vec![record],
    };
    let expected_bytes = [
        0, 4, 0, 0, 0, 16, 0, 1, 0, 2, 0, 3, 0, 1, 0, 1, 0, 0, 0, 2, 0, 42,
    ];

    let mut constant_pool = ConstantPool::default();
    constant_pool.add_utf8(constant.name())?;
    constant_pool.add_utf8("bar")?;
    constant_pool.add_utf8("test")?;
    constant_pool.add_utf8(attribute.name())?;

    assert!(attribute.valid_for_version(&VERSION_60_0));
    assert!(!attribute.valid_for_version(&VERSION_45_0));

    assert_eq!(
        "Record { name_index: 4, records: [Record { name_index: 2, descriptor_index: 3, attributes: [Unknown { name_index: 1, info: [0, 42] }] }] }",
        attribute.to_string()
    );

    let mut bytes = Vec::new();
    attribute.to_bytes(&mut bytes)?;
    assert_eq!(expected_bytes, &*bytes);
    let mut reader = ByteReader::new(&expected_bytes);
    assert_eq!(
        attribute,
        Attribute::from_bytes(&constant_pool, &mut reader)?
    );
    Ok(())
}

#[test]
fn test_permitted_subclasses() -> Result<()> {
    let attribute = Attribute::PermittedSubclasses {
        name_index: 1,
        class_indexes: vec![42],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 4, 0, 1, 0, 42];

    assert_eq!(
        "PermittedSubclasses { name_index: 1, class_indexes: [42] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_61_0)
}

#[test]
fn test_unknown() -> Result<()> {
    let attribute = Attribute::Unknown {
        name_index: 1,
        info: vec![0, 42],
    };
    let expected_bytes = [0, 1, 0, 0, 0, 2, 0, 42];

    assert_eq!(
        "Unknown { name_index: 1, info: [0, 42] }",
        attribute.to_string()
    );
    test_attribute(&attribute, &expected_bytes, VERSION_45_3)
}

#[test]
fn failed_attribute_write_rolls_back_the_entire_payload() {
    let attribute = Attribute::Code {
        name_index: 1,
        max_stack: 0,
        max_locals: 0,
        code: vec![],
        exception_table: vec![],
        attributes: vec![],
    };
    let mut bytes = vec![1, 2, 3];
    assert!(attribute.to_bytes(&mut bytes).is_err());
    assert_eq!(bytes, [1, 2, 3]);
}

#[test]
fn nested_attribute_failure_rolls_back_parent() {
    let parameter = MethodParameter::from_bytes(&mut ByteReader::new(&[0; 4])).unwrap();
    let attribute = Attribute::Code {
        name_index: 1,
        max_stack: 0,
        max_locals: 0,
        code: vec![Instruction::Return],
        exception_table: vec![],
        attributes: vec![Attribute::MethodParameters {
            name_index: 2,
            parameters: vec![parameter; 256],
        }],
    };
    let mut bytes = vec![42];
    assert!(attribute.to_bytes(&mut bytes).is_err());
    assert_eq!(bytes, [42]);
}

#[test]
fn truncated_attribute_tables_with_maximum_counts_fail() {
    let mut pool = ConstantPool::new();
    let index = pool.add_utf8("StackMapTable").unwrap();
    let [high, low] = index.to_be_bytes();
    let data = [high, low, 0, 0, 0, 2, 255, 255];
    assert!(Attribute::from_bytes(&pool, &mut ByteReader::new(&data)).is_err());
}

#[test]
fn covers_codec_heap_bitset_code_errors_java6_smt_and_fixed_lengths() -> Result<()> {
    use byteorder::{BigEndian, WriteBytesExt};

    let mut pool = ConstantPool::new();
    let code_name = pool.add_utf8("Code")?;
    let smt_name = pool.add_utf8("StackMapTable")?;

    // >512 bytes code with exception handler exercises BoundaryBitset::Heap
    let mut big_code = vec![Instruction::Nop; 600];
    big_code.push(Instruction::Return);
    let big_attr = Attribute::Code {
        name_index: code_name,
        max_stack: 1,
        max_locals: 1,
        code: big_code,
        exception_table: vec![ExceptionTableEntry {
            range_pc: 0..600,
            handler_pc: 600,
            catch_type: 0,
        }],
        attributes: vec![],
    };
    let mut big_bytes = Vec::new();
    big_attr.to_bytes(&mut big_bytes)?;
    let decoded = Attribute::from_bytes(&pool, &mut ByteReader::new(&big_bytes))?;
    assert_eq!(decoded, big_attr);

    // Code length == 0 error
    let mut zero_code = Vec::new();
    zero_code.write_u16::<BigEndian>(code_name)?;
    zero_code.write_u32::<BigEndian>(12)?;
    zero_code.write_u16::<BigEndian>(0)?; // max_stack
    zero_code.write_u16::<BigEndian>(0)?; // max_locals
    zero_code.write_u32::<BigEndian>(0)?; // code_length = 0
    zero_code.write_u16::<BigEndian>(0)?;
    zero_code.write_u16::<BigEndian>(0)?;
    assert!(Attribute::from_bytes(&pool, &mut ByteReader::new(&zero_code)).is_err());

    // Exception handler with mid-instruction handler_pc (1) and invalid end_pc (2)
    let code_bytes = Instruction::encode(&[Instruction::Goto(3), Instruction::Return])?;
    for (start, end, handler) in [(0u16, 4u16, 1u16), (0, 2, 3), (3, 3, 3)] {
        let mut buf = Vec::new();
        buf.write_u16::<BigEndian>(code_name)?;
        buf.write_u32::<BigEndian>(u32::try_from(8 + code_bytes.len() + 2 + 8 + 2)?)?;
        buf.write_u16::<BigEndian>(1)?;
        buf.write_u16::<BigEndian>(1)?;
        buf.write_u32::<BigEndian>(u32::try_from(code_bytes.len())?)?;
        buf.extend_from_slice(&code_bytes);
        buf.write_u16::<BigEndian>(1)?; // exception_length
        buf.write_u16::<BigEndian>(start)?;
        buf.write_u16::<BigEndian>(end)?;
        buf.write_u16::<BigEndian>(handler)?;
        buf.write_u16::<BigEndian>(0)?;
        buf.write_u16::<BigEndian>(0)?; // attributes_count
        assert!(Attribute::from_bytes(&pool, &mut ByteReader::new(&buf)).is_err());
    }

    // Java 6 skips StackMapTable offset validation during Attribute::from_bytes
    let stale_smt = Attribute::StackMapTable {
        name_index: smt_name,
        frames: vec![StackFrame::SameFrame { frame_type: 50 }],
    };
    let java6_code = Attribute::Code {
        name_index: code_name,
        max_stack: 1,
        max_locals: 1,
        code: vec![Instruction::Return],
        exception_table: vec![],
        attributes: vec![stale_smt],
    };
    let mut j6_bytes = Vec::new();
    java6_code.to_bytes(&mut j6_bytes)?;
    let mut reader = ByteReader::new(&j6_bytes);
    reader.class_major_version = crate::JAVA_6.major();
    assert!(Attribute::from_bytes(&pool, &mut reader).is_ok());

    // Wrong lengths for fixed-length attributes
    for (attr_name, bad_len, major) in [
        ("EnclosingMethod", 2u32, 49u16),
        ("Synthetic", 1, 45),
        ("Signature", 0, 49),
        ("SourceFile", 0, 45),
        ("Deprecated", 1, 45),
        ("ModuleMainClass", 0, 53),
        ("NestHost", 0, 55),
    ] {
        let name_idx = pool.add_utf8(attr_name)?;
        let mut buf = Vec::new();
        buf.write_u16::<BigEndian>(name_idx)?;
        buf.write_u32::<BigEndian>(bad_len)?;
        buf.extend(std::iter::repeat_n(0u8, bad_len as usize));
        let mut r = ByteReader::new(&buf);
        r.class_major_version = major;
        assert!(
            Attribute::from_bytes(&pool, &mut r).is_err(),
            "{attr_name} with len {bad_len} should fail"
        );
    }

    Ok(())
}
